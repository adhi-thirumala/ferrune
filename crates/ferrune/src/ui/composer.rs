//! The composer of the open room and of its open thread: the message box with its formatting
//! toolbar, what it sends, and its drafts.
//!
//! Everything here takes the ID of the view it is for, a room's or a thread's (see
//! [`State::view_mut`]). A thread's composer has the room's element keys prefixed `thread-`.

use std::{collections::HashMap, sync::Arc};

use ferrune_core::{
    AttachmentUpdate, Command, Draft, DraftMode, DraftRequest, DraftUpdate, MessageBody, RestoredDraft, RestoredMode, UploadSource,
    vm::{Content, EventRow, TextKind, TimelineRow},
};
use ferrune_l10n::tr;
use rune::{Block, ClipboardContent, Color, Cursor, El, FileDialogOptions, Key, KeyEvent, Mods, RichStyle, TextEdit, Tx, col, el, icon, row, text, text_input};

use crate::{
    app::{ComposerMode, RoomView, Session, State, event},
    icons,
    theme::{Theme, font},
    ui::{
        autocomplete, commands, composer_dialogs, emoji_picker,
        format::{self, Format},
        location, polls, stickers, uploads, voice,
        widgets::icon_button,
    },
};

/// The composer's state beyond single views.
#[derive(Default)]
pub struct ComposerState {
    /// What each room's unsent message says, for the room list.
    pub drafts: HashMap<Arc<str>, Arc<str>>,
    pub dialog: Option<ComposerDialog>,
    /// Images previewed so far, which numbers the next.
    pub previews: u64,
}

#[expect(clippy::large_enum_variant, reason = "at most one dialog exists at a time")]
pub enum ComposerDialog {
    Upload(uploads::Uploads),
    Link { view: Arc<str>, target: format::LinkTarget, text: TextEdit, url: TextEdit },
    /// The message starts with a slash but isn't a command.
    UnknownCommand { view: Arc<str>, name: String },
    Help,
    Topic(Option<Arc<str>>),
}

/// One view's composer, beside its text and mode.
#[derive(Default)]
pub struct ViewComposer {
    /// The stored draft has arrived, so the composer's text is the truth from now on.
    restored: bool,
    /// What was being written when an edit began, to go back to after it.
    set_aside: Option<(TextEdit, ComposerMode)>,
}

/// An element's key in the composer of a room or a thread.
pub fn key(is_thread: bool, name: &str) -> String {
    if is_thread { format!("thread-{name}") } else { name.to_owned() }
}

pub fn open_dialog(s: &mut State, dialog: ComposerDialog) {
    if let Some(session) = s.session_mut() {
        session.features.composer.dialog = Some(dialog);
    }
}

pub fn attachments(s: &mut State, update: AttachmentUpdate, tx: &mut Tx) {
    let AttachmentUpdate::Staged { view, files, limit } = update;
    uploads::staged(s, view, files, limit);
    tx.focus("upload-caption", false);
}

/// The feature's dialogs, above the window.
pub fn layer(s: &State, session: &Session, t: &Theme, layer: &mut Vec<El>) {
    if let Some(dialog) = &session.features.composer.dialog {
        composer_dialogs::build(s, session, t, dialog, layer);
    }
}

/// Puts the caret back in view `id`'s composer, for whatever was opened from it to close with.
pub fn refocus(s: &mut State, id: &str, tx: &mut Tx) {
    if let Some(view) = s.view_mut(id) {
        // Where a recording was in its place, the composer is only being built again.
        tx.focus_when_shown(key(view.is_thread, "composer"), false);
    }
}

// Drafts

pub fn drafts(s: &mut State, update: DraftUpdate, _: &mut Tx) {
    match update {
        DraftUpdate::Stored(stored) => {
            let Some(session) = s.session_mut() else { return };
            for (room, source) in stored {
                let says = ferrune_core::one_line(&format::restore(&source, None, false).text);
                session.features.composer.drafts.entry(room).or_insert(says);
            }
            session.rooms_version += 1;
        }
        DraftUpdate::Restored { view, draft } => {
            let rich = s.desktop.prefs.rich_text;
            let Some(room) = s.view_mut(&view) else { return };
            if room.compose.restored { return; }
            let changed = !room.composer.text.is_empty() || !matches!(room.mode, ComposerMode::Normal);
            room.compose.restored = true;
            if let Some(draft) = draft {
                restore(room, draft, rich);
            }
            if changed {
                save_draft(s, &view);
            }
        }
    }
}

fn restore(view: &mut RoomView, draft: RestoredDraft, rich: bool) {
    let stored = format::restore(&draft.text, draft.html.as_deref(), rich);
    let mode = match draft.mode {
        RestoredMode::New => ComposerMode::Normal,
        RestoredMode::Reply(row) => ComposerMode::Reply(row),
        RestoredMode::Edit(row) => match event(&row) {
            Some(event) => ComposerMode::Edit { item: event.item.clone(), row: row.clone() },
            None => ComposerMode::Normal,
        },
    };
    let (edit, current) = if let Some((written, mode)) = &mut view.compose.set_aside {
        (written, mode)
    } else {
        (&mut view.composer, &mut view.mode)
    };
    if edit.text.is_empty() {
        replace(edit, stored);
    } else if !stored.text.is_empty() {
        // Text typed before restoration belongs after the draft. Keep its selection.
        let (start, end) = (edit.anchor, edit.focus);
        let before = format!("{} ", stored.text.trim_end());
        edit.set_caret(0);
        edit.insert(&before);
        edit.set_selection(start + before.len(), end + before.len());
    }
    if matches!(current, ComposerMode::Normal) {
        *current = mode;
    }
}

/// Puts `with` in place of the editor, which keeps the focus.
fn replace(edit: &mut TextEdit, mut with: TextEdit) {
    with.focused = edit.focused;
    *edit = with;
}

/// Hands what view `id`'s composer holds to the engine to keep.
fn save_draft(s: &mut State, id: &str) {
    let Some(view) = s.view_mut(id) else { return };
    if !view.compose.restored {
        return;
    }
    let mode = match &view.mode {
        ComposerMode::Normal => DraftMode::New,
        ComposerMode::Reply(row) => event(row).and_then(|e| e.event_id.clone()).map_or(DraftMode::New, DraftMode::Reply),
        ComposerMode::Edit { row, .. } => match event(row).and_then(|e| e.event_id.clone()) {
            Some(event) => DraftMode::Edit(event),
            // Not sent yet, so there is nothing to name after a restart.
            None => return,
        },
    };
    let (view_id, is_thread) = (view.id.clone(), view.is_thread);
    let says = (!view.composer.text.trim().is_empty()).then(|| ferrune_core::one_line(&view.composer.text));
    let draft = (says.is_some() || mode != DraftMode::New).then(|| Draft {
        text: format::markdown(&view.composer),
        html: view.composer.is_rich().then(|| format::html(&view.composer)),
        mode,
    });
    if !is_thread && let Some(session) = s.session_mut() {
        let drafts = &mut session.features.composer.drafts;
        match says {
            Some(says) => drafts.insert(view_id.clone(), says),
            None => drafts.remove(&view_id),
        };
    }
    s.send_in(id, Command::Draft(DraftRequest::Save { view: view_id, draft }));
}

// Modes

/// Makes a new view's composer the kind of editor the user prefers.
pub fn prepare(view: &mut RoomView, rich: bool) {
    view.composer = format::convert(std::mem::take(&mut view.composer), rich);
}

pub fn reply(s: &mut State, id: &str, row: Arc<TimelineRow>, tx: &mut Tx) {
    let Some(view) = s.view_mut(id) else { return };
    finish_edit(view);
    view.mode = ComposerMode::Reply(row);
    tx.focus(key(view.is_thread, "composer"), false);
    save_draft(s, id);
}

/// The text to edit a message by, if its text or caption can be.
fn editable_text(event: &EventRow, rich: bool) -> Option<TextEdit> {
    if !event.editable {
        return None;
    }
    let (body, emote) = match &event.content {
        Content::Text { kind: TextKind::Emote, body, .. } => (Some(body), true),
        Content::Text { body, .. } => (Some(body), false),
        Content::Image(media) | Content::Video(media) | Content::Audio(media) | Content::File(media) => (media.caption.as_ref(), false),
        _ => return None,
    };
    let mut edit = body.map_or_else(TextEdit::default, |body| format::edit(body, rich));
    // What it would take to send the message again as it is.
    let prefix = match () {
        () if emote => "/me ",
        () if edit.text.starts_with('/') => "/",
        () => "",
    };
    if !prefix.is_empty() {
        edit.set_caret(0);
        edit.insert(prefix);
    }
    edit.set_caret(edit.text.len());
    edit.clear_history();
    Some(edit)
}

/// Starts editing the message in `row`. What was being written comes back afterwards.
pub fn edit(s: &mut State, id: &str, row: Arc<TimelineRow>, tx: &mut Tx) {
    let rich = s.desktop.prefs.rich_text;
    let Some(event) = event(&row) else { return };
    let Some(edit) = editable_text(event, rich) else { return };
    let item = event.item.clone();
    let Some(view) = s.view_mut(id) else { return };
    let mode = std::mem::replace(&mut view.mode, ComposerMode::Edit { item, row });
    let focused = view.composer.focused;
    let written = std::mem::replace(&mut view.composer, edit);
    view.composer.focused = focused;
    if !matches!(mode, ComposerMode::Edit { .. }) {
        view.compose.set_aside = Some((written, mode));
    }
    view.autocomplete = None;
    tx.focus(key(view.is_thread, "composer"), false);
    save_draft(s, id);
}

/// Goes back from an edit to what was being written before it.
fn finish_edit(view: &mut RoomView) {
    if !matches!(view.mode, ComposerMode::Edit { .. }) {
        return;
    }
    let rich = view.composer.is_rich();
    let (written, mode) = view.compose.set_aside.take().unwrap_or((TextEdit::default(), ComposerMode::Normal));
    replace(&mut view.composer, format::convert(written, rich));
    view.mode = mode;
}

/// Drops the reply or edit view `id` is in.
pub fn cancel_mode(s: &mut State, id: &str) {
    let Some(view) = s.view_mut(id) else { return };
    match view.mode {
        ComposerMode::Edit { .. } => finish_edit(view),
        _ => view.mode = ComposerMode::Normal,
    }
    save_draft(s, id);
}

/// Escape outside a composer: backs out of the room's reply or edit, else the thread's.
pub fn escape(s: &mut State) -> bool {
    let Some(room) = s.session().and_then(|s| s.room.as_ref()) else { return false };
    let views = [Some(room), room.right.thread.as_deref()];
    let Some(id) = views.into_iter().flatten().find(|view| !matches!(view.mode, ComposerMode::Normal)).map(|view| view.id.clone()) else {
        return false;
    };
    cancel_mode(s, &id);
    true
}

/// Switches between Markdown and rich text, here and for every composer opened later.
pub fn set_rich(s: &mut State, rich: bool, tx: &mut Tx) {
    s.desktop.update(|prefs| prefs.rich_text = rich, tx);
    let Some(room) = s.room_mut() else { return };
    let mut ids = vec![room.id.clone()];
    prepare(room, rich);
    if let Some(thread) = room.right.thread.as_deref_mut() {
        prepare(thread, rich);
        ids.push(thread.id.clone());
    }
    for id in ids {
        save_draft(s, &id);
    }
}

// Typing

/// Inserts `with` at the caret, as picking an emoji does.
pub fn insert(s: &mut State, id: &str, with: &str, tx: &mut Tx) {
    let Some(view) = s.view_mut(id) else { return };
    view.composer.insert(with);
    tx.focus(key(view.is_thread, "composer"), false);
    changed(s, id);
}

/// Runs after every change of the text, by typing or otherwise.
pub fn changed(s: &mut State, id: &str) {
    autocomplete::refresh(s, id);
    save_draft(s, id);
    let Some(view) = s.view_mut(id) else { return };
    let typing = !view.composer.text.trim().is_empty() && !matches!(view.mode, ComposerMode::Edit { .. });
    // As in Element, others don't see typing in a thread: the notice would name the room.
    if !view.is_thread && typing != view.typing_sent {
        view.typing_sent = typing;
        s.send(Command::Typing(typing));
    }
}

/// Applies `format`, or opens the link dialog.
pub fn apply_format(s: &mut State, id: &str, format: Format, tx: &mut Tx) {
    let Some(view) = s.view_mut(id) else { return };
    if format == Format::Link {
        let target = format::link_target(&view.composer);
        let dialog = ComposerDialog::Link {
            view: view.id.clone(),
            text: TextEdit::new(target.text.as_str()),
            url: TextEdit::new(target.url.as_deref().unwrap_or_default()),
            target,
        };
        let focus = if matches!(&dialog, ComposerDialog::Link { target, .. } if target.text.is_empty()) { "link-text" } else { "link-url" };
        open_dialog(s, dialog);
        tx.focus(focus, false);
        return;
    }
    format::toggle(&mut view.composer, format);
    tx.focus(key(view.is_thread, "composer"), false);
    changed(s, id);
}

/// Composer keys that come before the text field's own.
fn on_key(s: &mut State, id: &str, key: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(view) = s.view_mut(id) else { return false };
    if !view.composer.focused || view.composer.is_composing() {
        return false;
    }
    if autocomplete::on_key(s, id, key, tx) {
        return true;
    }
    if let Key::Command(typed) = key.key
        && !key.mods.alt
    {
        // Shifted digits and punctuation arrive as either character, by keyboard layout.
        let typed = match typed {
            '&' => '7',
            '*' => '8',
            '.' => '>',
            typed => typed.to_ascii_lowercase(),
        };
        let format = Format::ALL.into_iter().find(|format| format.shortcut() == Some((typed, key.mods.shift)));
        if let Some(format) = format {
            apply_format(s, id, format, tx);
            return true;
        }
    }
    let Some(view) = s.view_mut(id) else { return false };
    let Mods { shift, cmd, alt, ctrl, .. } = key.mods;
    let plain = !(shift || cmd || alt || ctrl);
    match key.key {
        Key::Escape if !matches!(view.mode, ComposerMode::Normal) => {
            cancel_mode(s, id);
            true
        }
        Key::Up if plain && view.composer.text.is_empty() && matches!(view.mode, ComposerMode::Normal) => {
            let last = view.items.iter().rev().find(|row| event(row).is_some_and(|e| e.own && editable_text(e, false).is_some())).cloned();
            let found = last.is_some();
            if let Some(row) = last {
                edit(s, id, row, tx);
            }
            found
        }
        // Return always sends, and Shift+Return is how a list or quote goes on.
        Key::Enter if view.composer.is_rich() && plain => {
            send(s, id, tx);
            true
        }
        Key::Enter if view.composer.is_rich() && shift && !(cmd || alt || ctrl) && view.composer.active_block() != Block::Paragraph => {
            view.composer.key(&KeyEvent { key: Key::Enter, mods: Mods::default() }, None);
            changed(s, id);
            true
        }
        _ => false,
    }
}

/// Pasted files are uploaded, and so is a pasted image that came without text (a screenshot,
/// an image copied from a browser). Anything else is ordinary text.
fn paste(s: &mut State, id: &str, content: &ClipboardContent) -> bool {
    if !content.files().is_empty() {
        uploads::stage(s, id, content.files().iter().cloned().map(UploadSource::File).collect());
        return true;
    }
    match content.image() {
        Some(image) if content.text().trim().is_empty() => {
            uploads::stage(s, id, vec![UploadSource::Data { bytes: image.png().into(), name: "image.png".into() }]);
            true
        }
        _ => false,
    }
}

// Sending

/// Sends what the composer holds, or runs it if it is a slash command.
pub fn send(s: &mut State, id: &str, tx: &mut Tx) {
    let Some(view) = s.view_mut(id) else { return };
    let edit = &view.composer;
    let is_text = !edit.is_rich() || edit.blocks().first() == Some(&Block::Paragraph);
    let (name, rest) = match commands::parse(&edit.text) {
        commands::Input::Command { name, args } if is_text => (name.to_lowercase(), format::without_start(edit, args)),
        commands::Input::Escaped if is_text => {
            let (body, mentions) = format::compose(&format::without_start(edit, 1));
            return deliver(s, id, body, mentions, tx);
        }
        _ => return send_as_message(s, id, tx),
    };
    let Some(command) = commands::find(&name) else {
        let view = view.id.clone();
        return open_dialog(s, ComposerDialog::UnknownCommand { view, name });
    };
    let (body, mentions) = format::compose(&rest);
    match commands::run(s, command, &format::text_with_ids(&rest), body, tx) {
        Ok(commands::Outcome::Send(body)) => deliver(s, id, body, mentions, tx),
        Ok(commands::Outcome::Done) => {
            let Some(view) = s.view_mut(id) else { return };
            view.composer.clear();
            finish_edit(view);
            changed(s, id);
        }
        Err(err) => s.toast(err, true),
    }
}

/// Sends the text as it is, even if it looks like a command.
pub fn send_as_message(s: &mut State, id: &str, tx: &mut Tx) {
    let Some(view) = s.view_mut(id) else { return };
    let (body, mentions) = format::compose(&view.composer);
    deliver(s, id, body, mentions, tx);
}

fn deliver(s: &mut State, id: &str, body: MessageBody, mentions: Box<[Arc<str>]>, tx: &mut Tx) {
    let Some(view) = s.view_mut(id) else { return };
    // Only a file's caption can be edited away.
    let clears_caption = matches!(&view.mode, ComposerMode::Edit { row, .. } if event(row).is_some_and(|e| !matches!(e.content, Content::Text { .. })));
    if body.is_empty() && !clears_caption {
        return;
    }
    let is_thread = view.is_thread;
    let command = match &view.mode {
        ComposerMode::Normal => Command::Send { body, reply_to: None, mentions },
        ComposerMode::Reply(row) => Command::Send { body, reply_to: event(row).and_then(|e| e.event_id.clone()), mentions },
        ComposerMode::Edit { item, .. } => Command::Edit { item: item.clone(), body, mentions },
    };
    if matches!(command, Command::Edit { .. }) {
        finish_edit(view);
    } else {
        view.composer.clear();
        view.mode = ComposerMode::Normal;
        view.typing_sent = false;
        tx.scroll_to_bottom(key(is_thread, "timeline"));
    }
    view.autocomplete = None;
    s.send_in(id, command);
    save_draft(s, id);
}

// View

pub fn view(s: &State, session: &Session, view: &RoomView, t: &Theme) -> El {
    let prefs = &s.desktop.prefs;
    let id = view.id.clone();
    let encrypted = session.room.as_ref().and_then(|room| room.details.as_ref()).is_some_and(|d| d.encrypted);
    let placeholder = match (&view.mode, view.is_thread, encrypted) {
        (ComposerMode::Edit { row, .. }, ..) if event(row).is_some_and(|e| !matches!(e.content, Content::Text { .. })) => tr!("Edit caption"),
        (ComposerMode::Edit { .. }, ..) => tr!("Edit message"),
        (_, true, true) => tr!("Reply to encrypted thread…"),
        (_, true, false) => tr!("Reply to thread…"),
        (ComposerMode::Reply(_), false, true) => tr!("Send an encrypted reply…"),
        (ComposerMode::Reply(_), false, false) => tr!("Send a reply…"),
        (ComposerMode::Normal, false, true) => tr!("Send an encrypted message…"),
        (ComposerMode::Normal, false, false) => tr!("Send a message…"),
    };
    let padding = if view.is_thread { 12.0 } else { 16.0 };
    let mut column = col().px(padding).pb(padding).pt(4.0).gap(4.0);
    if let Some(banner) = mode_banner(t, view) {
        column = column.child(banner);
    }
    if let Some(recording) = voice::panel(s, t, view) {
        return column.child(recording);
    }
    if let Some(ac) = &view.autocomplete {
        column = column.child(autocomplete::popup(s, t, view, ac));
    }

    let (on_edit, on_change, on_select, on_paste, on_submit) = (id.clone(), id.clone(), id.clone(), id.clone(), id.clone());
    let input = text_input(&view.composer, font::MESSAGE)
        .key(key(view.is_thread, "composer"))
        .label(placeholder)
        .placeholder(placeholder, t.text_secondary)
        .color(t.text_primary)
        .grow(1.0)
        .shrink()
        .min_h(24.0)
        .max_h(240.0)
        .py(9.0)
        .pill_colors(t.bg_accent_subtle, Some(t.text_accent))
        .rich_style(RichStyle {
            code_fg: Some(t.text_primary),
            code_bg: t.bg_subtle_secondary,
            code_block_bg: t.bg_subtle_secondary,
            link: t.text_link,
            quote_bar: t.border_interactive_secondary,
            marker: Some(t.text_secondary),
        })
        .spellcheck(prefs.spellcheck)
        .spellcheck_skip(if prefs.spellcheck { format::code_ranges(&view.composer) } else { Vec::new() })
        .on_edit_opt(move |s: &mut State| s.view_mut(&on_edit).map(|v| &mut v.composer))
        .on_input_change(move |s: &mut State, _: &mut Tx| changed(s, &on_change))
        .on_input_selection(move |s: &mut State, _: &mut Tx| autocomplete::refresh(s, &on_select))
        .on_input_paste(move |s: &mut State, content: &ClipboardContent, _: &mut Tx| paste(s, &on_paste, content))
        .on_submit(move |s: &mut State, tx: &mut Tx| send(s, &on_submit, tx));

    let (target, thread) = (id.clone(), view.is_thread);
    let emoji = icon_button(t, &key(thread, "emoji-button"), &icons::REACTION, tr!("Emoji"), 32.0).on_press(move |s: &mut State, tx: &mut Tx| {
        emoji_picker::open(s, emoji_picker::Target::Composer { view: target.clone(), thread }, tx);
    });
    let target = id.clone();
    let attach = icon_button(t, &key(thread, "attach"), &icons::ATTACHMENT, tr!("Attach files"), 32.0).on_press(move |_: &mut State, tx: &mut Tx| {
        let target = target.clone();
        tx.open_files(FileDialogOptions::default(), move |s: &mut State, answer, _: &mut Tx| match answer {
            Ok(Some(paths)) => uploads::stage(s, &target, paths.into_iter().map(UploadSource::File).collect()),
            Ok(None) => {}
            Err(err) => s.toast(tr!("Couldn't open the file chooser: {error}", error = err), true),
        });
    });
    let shown = prefs.format_bar;
    let mut formatting = icon_button(t, &key(thread, "format-toggle"), &icons::TEXT_FORMATTING, if shown { tr!("Hide formatting") } else { tr!("Show formatting") }, 32.0)
        .a11y_selected(shown)
        .on_press(|s: &mut State, tx: &mut Tx| {
            let shown = s.desktop.prefs.format_bar;
            s.desktop.update(|prefs| prefs.format_bar = !shown, tx);
        });
    if shown {
        formatting = formatting.fill(t.bg_tertiary_selected);
    }
    let extras = [polls::button(t, view), location::button(t, view), stickers::button(t, view), voice::button(t, view)];
    let buttons = [formatting].into_iter().chain(extras.into_iter().flatten()).chain([emoji]);

    let on_key_view = id.clone();
    let mut frame = col()
        .key(key(thread, "composer-box"))
        .on_key_preview(move |s: &mut State, key: &KeyEvent, tx: &mut Tx| on_key(s, &on_key_view, key, tx))
        .on_spellcheck(prefs.spellcheck, |s: &mut State, on, tx: &mut Tx| s.desktop.update(|prefs| prefs.spellcheck = on, tx))
        .on_spellcheck_languages(|s: &mut State, languages, tx: &mut Tx| s.desktop.update(|prefs| prefs.spell_languages = languages, tx))
        .min_h(44.0)
        .radius(12.0)
        .fill(t.bg_canvas)
        .border(1.0, t.border_interactive_secondary);
    if shown {
        frame = frame.child(toolbar(t, view));
    }
    let send = send_button(t, view);
    // A thread's panel is too narrow for the buttons to sit beside the text.
    let frame = if thread {
        frame
            .child(row().px(12.0).child(input))
            .child(row().px(6.0).pb(6.0).gap(2.0).center_y().child(attach).children(buttons).child(el().grow(1.0)).child(send))
    } else {
        // In a narrow window the buttons move below the text.
        frame.child(
            row()
                .flex_wrap()
                .px(8.0)
                .gap(4.0)
                .items_end()
                .justify_end()
                .child(attach.mb(6.0))
                .child(input.w(200.0))
                .child(row().flex_wrap().justify_end().max_w_full().gap(4.0).mb(6.0).children(buttons).child(send)),
        )
    };
    column.child(frame)
}

fn send_button(t: &Theme, view: &RoomView) -> El {
    let editing = matches!(view.mode, ComposerMode::Edit { .. });
    let ready = editing || !view.composer.text.trim().is_empty();
    let label = match (editing, view.is_thread) {
        (true, _) => tr!("Save changes"),
        (false, true) => tr!("Send reply"),
        (false, false) => tr!("Send message"),
    };
    let id = view.id.clone();
    el().key(key(view.is_thread, "send"))
        .role("button")
        .label(label)
        .help(label)
        .focusable(ready)
        .disabled(!ready)
        .size(32.0, 32.0)
        .radius(16.0)
        .center()
        .fill(if ready { t.bg_accent } else { Color::TRANSPARENT })
        .cursor(if ready { Cursor::Pointer } else { Cursor::Default })
        .child(icon(if editing { &icons::CHECK } else { &icons::SEND_SOLID }, 18.0).color(if ready { t.icon_on_solid } else { t.icon_tertiary }))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            refocus(s, &id, tx);
            send(s, &id, tx);
        })
}

/// The formatting buttons, and the switch between Markdown and rich text.
fn toolbar(t: &Theme, view: &RoomView) -> El {
    let rich = view.composer.is_rich();
    let buttons = Format::ALL.into_iter().map(|format| {
        let active = format::is_active(&view.composer, format);
        let id = view.id.clone();
        let button = icon_button(t, &key(view.is_thread, &format!("format-{format:?}")), format.icon(), format.label().tr(), 26.0)
            .help(format.help())
            .a11y_selected(active)
            .on_press(move |s: &mut State, tx: &mut Tx| apply_format(s, &id, format, tx));
        if active { button.fill(t.bg_tertiary_selected) } else { button }
    });
    let composer = key(view.is_thread, "composer");
    let switch = el()
        .key(key(view.is_thread, "format-mode"))
        .role("switch")
        .checked(rich)
        .label(tr!("Rich text editor"))
        .help(if rich { tr!("Switch to Markdown") } else { tr!("Switch to the rich text editor") })
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(24.0)
        .px(6.0)
        .radius(6.0)
        .center()
        .hover_fill(t.bg_tertiary_hovered)
        .child(text(if rich { tr!("Rich text") } else { "Markdown" }).font(font::BODY_XS).color(t.text_secondary))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            set_rich(s, !rich, tx);
            tx.focus(composer.clone(), false);
        });
    row()
        .key(key(view.is_thread, "format-bar"))
        .role("toolbar")
        .label(tr!("Formatting"))
        .px(6.0)
        .py(4.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
        .children(buttons)
        .child(el().grow(1.0))
        .child(switch)
}

fn mode_banner(t: &Theme, view: &RoomView) -> Option<El> {
    let (glyph, target) = match &view.mode {
        ComposerMode::Normal => return None,
        ComposerMode::Reply(target) => (&icons::REPLY, target),
        ComposerMode::Edit { row, .. } => (&icons::EDIT, row),
    };
    let event = event(target)?;
    let title = match view.mode {
        ComposerMode::Edit { .. } => tr!("Editing").to_owned(),
        _ => tr!("Replying to {name}", name = event.sender_name),
    };
    let id = view.id.clone();
    Some(
        row()
            .key(key(view.is_thread, "composer-mode"))
            .gap(8.0)
            .px(12.0)
            .py(6.0)
            .center_y()
            .radius(8.0)
            .fill(t.bg_subtle_secondary)
            .child(icon(glyph, 16.0).color(t.icon_secondary))
            .child(text(title).font(font::BODY_SM_SEMI).color(t.text_primary))
            .child(text(event.content.summary().to_string()).font(font::BODY_SM).color(t.text_secondary).grow(1.0).shrink().truncate())
            .child(icon_button(t, &key(view.is_thread, "composer-mode-cancel"), &icons::CLOSE, tr!("Cancel"), 24.0).on_press(move |s: &mut State| cancel_mode(s, &id))),
    )
}

/// Lets files dropped on `column` be uploaded to `view`, with Element's "Drop file here to
/// upload" cover while they are dragged over it.
pub fn drop_target(column: El, t: &Theme, view: &RoomView) -> El {
    let (dropped, hovered) = (view.id.clone(), view.id.clone());
    let column = column
        .on_drop_files(move |s: &mut State, paths: &[std::path::PathBuf], _: &mut Tx| {
            if let Some(view) = s.view_mut(&dropped) {
                view.drop_hover = false;
            }
            uploads::stage(s, &dropped, paths.iter().cloned().map(UploadSource::File).collect());
        })
        .on_drop_hover(move |s: &mut State, over: bool, _: &mut Tx| {
            if let Some(view) = s.view_mut(&hovered) {
                view.drop_hover = over;
            }
        });
    if !view.drop_hover {
        return column;
    }
    column.child(
        col()
            .key(key(view.is_thread, "drop-overlay"))
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .child(
                col()
                    .grow(1.0)
                    .w_full()
                    .center()
                    .gap(12.0)
                    .radius(16.0)
                    .fill(t.bg_canvas.alpha(0.92))
                    .border(2.0, t.border_accent_subtle)
                    .child(el().size(64.0, 64.0).radius(32.0).center().fill(t.bg_accent_subtle).child(icon(&icons::ATTACHMENT, 32.0).color(t.icon_accent)))
                    .child(text(tr!("Drop file here to upload")).font(font::HEADING_SM).color(t.text_primary)),
            ),
    )
}

#[cfg(test)]
mod tests {
    use ferrune_core::StagedFile;
    use rune::{App, AppSpec, Env, Runtime, a11y::Action};

    use super::*;
    use crate::ui::{self, scenes::SCENES};

    const ROOM: &str = "!design:example.org";
    const THREAD: &str = "$e3";

    type Act = fn(&mut Runtime<State>);

    /// `scene` with view `id`'s composer focused and empty.
    fn window(scene: &str, id: &str) -> Runtime<State> {
        let mut state = State::new(None, crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into()));
        SCENES.iter().find(|(name, _)| *name == scene).expect("scene").1(&mut state);
        let view = state.view_mut(id).expect("the view");
        view.composer.clear();
        let composer = key(view.is_thread, "composer");
        let mut rt = Runtime::new(state, ui::view, (1280.0, 820.0), Env { system_dark: false, scale: 1.0 });
        rt.frame(0.0);
        assert!(rt.accessibility_action(&composer, Action::Focus, None));
        rt.frame(0.0);
        rt
    }

    /// Like [`window`], with the app's own hooks, in a window that has the system's focus.
    fn app(scene: &str, id: &str) -> Runtime<State> {
        let spec = AppSpec {
            poll: Some(ui::poll),
            on_key: Some(ui::on_key),
            ..AppSpec::new("Ferrune", (1280.0, 820.0), || unreachable!("`init` makes the state"), ui::view)
        };
        let desktop = crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into());
        let mut rt = App::new(spec)
            .on_focus(crate::desktop::on_focus)
            .on_window_pointer(desktop.watch_pointer())
            .init(move || State::new(None, desktop))
            .headless_runtime((1280.0, 820.0), Env { system_dark: false, scale: 1.0 });
        SCENES.iter().find(|(name, _)| *name == scene).expect("scene").1(&mut rt.state);
        let view = rt.state.view_mut(id).expect("the view");
        view.composer.clear();
        let composer = key(view.is_thread, "composer");
        rt.window_focus(true);
        rt.frame(0.0);
        assert!(rt.accessibility_action(&composer, Action::Focus, None));
        rt.frame(0.0);
        rt
    }

    fn focused(rt: &Runtime<State>) -> Option<String> {
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
    }

    fn press(rt: &mut Runtime<State>, key: Key, mods: Mods) {
        rt.key(KeyEvent { key, mods });
        rt.frame(0.0);
    }

    fn type_text(rt: &mut Runtime<State>, typed: &str) {
        typed.chars().for_each(|c| press(rt, Key::Text(c.to_string()), Mods::default()));
    }

    fn command_key() -> Mods {
        Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() }
    }

    /// Focuses the room's composer once a dialog over it has gone.
    fn focus(rt: &mut Runtime<State>) {
        for _ in 0..60 {
            rt.frame(1.0 / 30.0);
        }
        assert!(rt.accessibility_action("composer", Action::Focus, None));
        rt.frame(0.0);
    }

    fn text(rt: &mut Runtime<State>, id: &str) -> String {
        rt.state.view_mut(id).expect("the view").composer.text.clone()
    }

    #[test]
    fn a_thread_has_the_whole_composer_to_itself() {
        let mut rt = window("thread", THREAD);
        press(&mut rt, Key::Command('b'), command_key());
        type_text(&mut rt, "hi :tada");
        press(&mut rt, Key::Tab, Mods::default());
        assert_eq!(text(&mut rt, THREAD), "**hi 🎉**");
        assert_eq!(text(&mut rt, ROOM), "");
        // Thread drafts don't show in the room list.
        assert!(rt.state.session().is_some_and(|s| s.features.composer.drafts.is_empty()));
        press(&mut rt, Key::Enter, Mods::default());
        assert_eq!(text(&mut rt, THREAD), "");
    }

    #[test]
    fn unknown_commands_are_asked_about_and_known_ones_run() {
        let mut rt = window("home", ROOM);
        let dialog = |rt: &Runtime<State>| rt.state.session().and_then(|s| s.features.composer.dialog.as_ref()).map(std::mem::discriminant);
        type_text(&mut rt, "/dance wildly");
        press(&mut rt, Key::Enter, Mods::default());
        assert_eq!(dialog(&rt), Some(std::mem::discriminant(&ComposerDialog::UnknownCommand { view: ROOM.into(), name: String::new() })));
        assert_eq!(text(&mut rt, ROOM), "/dance wildly", "nothing is lost while asking");
        assert!(rt.accessibility_action("unknown-command-send", Action::Click, None));
        rt.frame(0.0);
        assert_eq!((dialog(&rt), text(&mut rt, ROOM)), (None, String::new()));

        // Return takes the suggestion for a partial name, and runs a whole one.
        focus(&mut rt);
        type_text(&mut rt, "/hel");
        press(&mut rt, Key::Enter, Mods::default());
        assert_eq!((dialog(&rt), text(&mut rt, ROOM)), (None, "/help ".to_owned()));
        press(&mut rt, Key::Enter, Mods::default());
        assert_eq!(dialog(&rt), Some(std::mem::discriminant(&ComposerDialog::Help)));

        // Wrong arguments leave the text to be fixed.
        rt.update(|s: &mut State, _| s.session_mut().expect("session").features.composer.dialog = None);
        focus(&mut rt);
        type_text(&mut rt, "/ban bob");
        press(&mut rt, Key::Enter, Mods::default());
        assert_eq!(text(&mut rt, ROOM), "/ban bob");
        assert!(rt.state.toasts.back().is_some_and(|toast| toast.error && toast.text.contains("bob")));
    }

    #[test]
    fn editing_sets_the_unsent_message_aside() {
        let mut rt = window("home", ROOM);
        let own = rt.state.view_mut(ROOM).expect("room").items.iter().find(|row| event(row).is_some_and(|e| e.own)).cloned().expect("own message");
        type_text(&mut rt, "unsent");
        rt.state.view_mut(ROOM).expect("room").compose.restored = true;
        rt.update(move |s, tx| edit(s, ROOM, own.clone(), tx));
        rt.frame(0.0);
        assert_eq!(text(&mut rt, ROOM), "Yes! Let's review it at the sync tomorrow.");
        press(&mut rt, Key::Escape, Mods::default());
        assert_eq!(text(&mut rt, ROOM), "unsent");
        // With nothing written, Up edits the last message instead.
        rt.state.view_mut(ROOM).expect("room").composer.clear();
        rt.frame(0.0);
        press(&mut rt, Key::Up, Mods::default());
        assert!(matches!(rt.state.view_mut(ROOM).expect("room").mode, ComposerMode::Edit { .. }));
    }

    #[test]
    fn a_draft_restores_only_into_its_own_view_and_keeps_what_was_typed_since() {
        let mut rt = window("home", ROOM);
        let restored = |view: &str| DraftUpdate::Restored {
            view: view.into(),
            draft: Some(RestoredDraft { text: "from **before**".into(), html: None, mode: RestoredMode::New }),
        };
        let (late, own) = (restored("!bob:example.org"), restored(ROOM));
        let mut updates = vec![own, late];
        type_text(&mut rt, "new");
        let late = updates.pop().expect("two");
        let mut tx = Tx::default();
        drafts(&mut rt.state, late, &mut tx);
        assert_eq!(text(&mut rt, ROOM), "new", "another room's draft is ignored");
        drafts(&mut rt.state, updates.pop().expect("one"), &mut tx);
        assert_eq!(text(&mut rt, ROOM), "from **before** new");
    }

    #[test]
    fn a_late_reply_and_an_early_reply_both_keep_their_text() {
        for late_reply in [false, true] {
            let mut rt = window("home", ROOM);
            let room = rt.state.room_mut().unwrap();
            let row = room.items.iter().find(|r| event(r).is_some()).unwrap().clone();
            if late_reply {
                type_text(&mut rt, "new");
            } else {
                reply(&mut rt.state, ROOM, row.clone(), &mut Tx::default());
            }
            let mode = if late_reply { RestoredMode::Reply(row) } else { RestoredMode::New };
            let draft = Some(RestoredDraft { text: "saved".into(), html: None, mode });
            drafts(&mut rt.state, DraftUpdate::Restored { view: ROOM.into(), draft }, &mut Tx::default());
            assert_eq!(text(&mut rt, ROOM), if late_reply { "saved new" } else { "saved" });
            assert!(matches!(rt.state.room_mut().unwrap().mode, ComposerMode::Reply(_)));
        }
    }

    #[test]
    fn rich_text_formats_as_you_type_and_switches_back_to_markdown() {
        let mut rt = window("home", ROOM);
        rt.update(|s, tx| set_rich(s, true, tx));
        rt.frame(0.0);
        type_text(&mut rt, "a ");
        press(&mut rt, Key::Command('b'), command_key());
        type_text(&mut rt, "bold");
        press(&mut rt, Key::Command('b'), command_key());
        type_text(&mut rt, " move");
        assert_eq!(text(&mut rt, ROOM), "a bold move");
        assert!(rt.state.desktop.prefs.rich_text);
        rt.update(|s, tx| set_rich(s, false, tx));
        rt.frame(0.0);
        assert_eq!(text(&mut rt, ROOM), "a **bold** move");
    }

    /// Opens something from the composer of view `id` while writing in it, closes it, and
    /// expects to go on writing at the same place.
    fn writing_goes_on(scene: &str, id: &str, way: &str, open: impl Fn(&mut Runtime<State>), close: impl Fn(&mut Runtime<State>)) {
        let mut rt = app(scene, id);
        type_text(&mut rt, "held");
        press(&mut rt, Key::Left, Mods::default());
        press(&mut rt, Key::Left, Mods::default());
        let composer = key(id == THREAD, "composer");
        open(&mut rt);
        rt.frame(1.0);
        assert_ne!(focused(&rt).as_ref(), Some(&composer), "{way}: something opened");
        close(&mut rt);
        rt.frame(1.0);
        assert_eq!(focused(&rt).as_ref(), Some(&composer), "{way} in {scene}");
        type_text(&mut rt, "!");
        assert_eq!(text(&mut rt, id), "he!ld", "{way} in {scene}");
    }

    fn click_on(rt: &mut Runtime<State>, key: &str) {
        rt.click(key);
        rt.frame(1.0);
    }

    fn escape_key(rt: &mut Runtime<State>) {
        press(rt, Key::Escape, Mods::default());
    }

    #[test]
    fn writing_goes_on_after_uploading() {
        // Files of these sizes, attached with the button, to a server that takes up to 10 bytes.
        let attach = |rt: &mut Runtime<State>, id: &'static str, sizes: &'static [u64]| {
            click_on(rt, &key(id == THREAD, "attach"));
            let file = |size| StagedFile {
                source: UploadSource::Data { bytes: Arc::from([]), name: "cat.png".into() },
                name: "cat.png".into(),
                mime: "image/png".into(),
                size,
                image: None,
            };
            let files = sizes.iter().copied().map(file).collect();
            rt.update(move |s, tx| attachments(s, AttachmentUpdate::Staged { view: id.into(), files, limit: Some(10) }, tx));
        };
        let ways: [(&str, &[u64], Act); 7] = [
            ("sending", &[1], |rt| click_on(rt, "upload-confirm")),
            ("sending with Return", &[1], |rt| press(rt, Key::Enter, Mods::default())),
            ("sending all", &[1, 1], |rt| click_on(rt, "upload-all")),
            ("sending one and skipping the last", &[1, 11], |rt| {
                click_on(rt, "upload-confirm");
                click_on(rt, "upload-skip");
            }),
            ("removing", &[1], |rt| click_on(rt, "upload-remove")),
            ("cancelling", &[1], |rt| click_on(rt, "upload-cancel")),
            ("Escape", &[1], escape_key),
        ];
        for (scene, id) in [("home", ROOM), ("thread", THREAD)] {
            for (way, sizes, close) in ways {
                writing_goes_on(scene, id, way, |rt| attach(rt, id, sizes), close);
            }
        }
    }

    #[test]
    fn writing_goes_on_after_the_composers_other_dialogs() {
        let ways: [(&str, Act, Act); 9] = [
            ("cancelling a link", |rt| rt.update(|s, tx| apply_format(s, ROOM, Format::Link, tx)), |rt| click_on(rt, "link-cancel")),
            ("Escape from a link", |rt| rt.update(|s, tx| apply_format(s, ROOM, Format::Link, tx)), escape_key),
            ("cancelling a poll", |rt| click_on(rt, "poll-button"), |rt| click_on(rt, "poll-cancel")),
            ("Escape from a poll", |rt| click_on(rt, "poll-button"), escape_key),
            ("Escape from a location", |rt| click_on(rt, "location"), escape_key),
            ("Escape from the stickers", |rt| click_on(rt, "sticker-button"), escape_key),
            ("Escape from managing stickers", |rt| {
                click_on(rt, "sticker-button");
                click_on(rt, "stickers-manage-open");
            }, escape_key),
            ("Escape from the emoji", |rt| click_on(rt, "emoji-button"), escape_key),
            ("deleting a voice message", |rt| rt.update(|s, _| {
                let voice = ferrune_core::VoiceMessage { ogg: Arc::new([1]), duration: std::time::Duration::from_secs(2), waveform: Arc::new([1.0]) };
                voice::preview_ready(&mut s.session_mut().expect("session").features.voice, &ROOM.into(), voice);
            }), |rt| click_on(rt, "composer-voice-delete")),
        ];
        for (way, open, close) in ways {
            writing_goes_on("home", ROOM, way, open, close);
        }
    }

    #[test]
    fn writing_goes_on_after_pressing_send() {
        for (scene, id, name) in [("home", ROOM, "composer"), ("thread", THREAD, "thread-composer")] {
            let mut rt = app(scene, id);
            type_text(&mut rt, "one");
            click_on(&mut rt, &key(id == THREAD, "send"));
            assert_eq!((focused(&rt).as_deref(), text(&mut rt, id)), (Some(name), String::new()));
        }
        // What sending asks about first keeps the keyboard.
        let mut rt = app("home", ROOM);
        type_text(&mut rt, "/dance");
        click_on(&mut rt, "send");
        assert_ne!(focused(&rt).as_deref(), Some("composer"));
        escape_key(&mut rt);
        rt.frame(1.0);
        assert_eq!((focused(&rt).as_deref(), text(&mut rt, ROOM)), (Some("composer"), "/dance".to_owned()));
    }

    /// A place in the timeline with nothing in it.
    const BLANK: (f32, f32) = (700.0, 600.0);

    fn click(rt: &mut Runtime<State>, (x, y): (f32, f32)) {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    fn leave(rt: &mut Runtime<State>) {
        rt.window_focus(false);
        rt.frame(1.0);
    }

    fn come_back(rt: &mut Runtime<State>) {
        rt.window_focus(true);
        rt.frame(0.1);
    }

    #[test]
    fn the_caret_is_where_it_was_when_the_window_comes_back() {
        let ways: [(&str, Act); 4] = [
            ("by the keyboard", come_back),
            ("by a click", |rt| {
                come_back(rt);
                click(rt, BLANK);
            }),
            ("by a click that arrives before the focus", |rt| {
                rt.pointer_down(BLANK.0, BLANK.1);
                rt.window_focus(true);
                rt.frame(0.0);
                rt.pointer_up(BLANK.0, BLANK.1);
                rt.frame(0.0);
            }),
            ("by a click within one frame", |rt| {
                rt.window_focus(true);
                rt.pointer_down(BLANK.0, BLANK.1);
                rt.pointer_up(BLANK.0, BLANK.1);
                rt.frame(0.0);
            }),
        ];
        for (scene, id, composer) in [("home", ROOM, "composer"), ("thread", THREAD, "thread-composer")] {
            for (way, come_back) in ways {
                let mut rt = app(scene, id);
                type_text(&mut rt, "held");
                press(&mut rt, Key::Left, Mods::default());
                press(&mut rt, Key::Left, Mods::default());
                leave(&mut rt);
                come_back(&mut rt);
                rt.frame(0.0);
                assert_eq!(focused(&rt).as_deref(), Some(composer), "{way}");
                type_text(&mut rt, "!");
                assert_eq!(text(&mut rt, id), "he!ld", "{way}");
            }
        }
    }

    #[test]
    fn a_click_long_after_coming_back_takes_the_focus_away() {
        let mut rt = app("home", ROOM);
        leave(&mut rt);
        come_back(&mut rt);
        rt.frame(2.0);
        click(&mut rt, BLANK);
        rt.frame(0.0);
        assert_eq!(focused(&rt), None);
        // So the arrows scroll the messages instead of editing the last one.
        press(&mut rt, Key::Up, Mods::default());
        assert!(matches!(rt.state.view_mut(ROOM).expect("room").mode, ComposerMode::Normal));
    }

    #[test]
    fn coming_back_takes_the_focus_from_nothing_else() {
        // A control that is clicked on the way back.
        let mut rt = app("home", ROOM);
        let search = rt.find("room-search").expect("the room search");
        leave(&mut rt);
        come_back(&mut rt);
        click(&mut rt, search);
        rt.frame(0.0);
        assert_eq!(focused(&rt).as_deref(), Some("room-search"));

        // The room search, which had the focus itself.
        leave(&mut rt);
        come_back(&mut rt);
        click(&mut rt, BLANK);
        rt.frame(0.0);
        assert_eq!(focused(&rt).as_deref(), Some("room-search"));

        // Nothing: a click in a window already in front takes the focus away for good.
        click(&mut rt, BLANK);
        rt.frame(0.0);
        assert_eq!(focused(&rt), None);
        leave(&mut rt);
        come_back(&mut rt);
        click(&mut rt, BLANK);
        rt.frame(0.0);
        assert_eq!(focused(&rt), None);
    }

    #[test]
    fn coming_back_to_a_dialog_leaves_the_composer_under_it_alone() {
        let mut rt = app("home", ROOM);
        rt.update(|s, _| ui::settings::open(s, ui::settings::Tab::Account));
        rt.frame(1.0);
        leave(&mut rt);
        come_back(&mut rt);
        assert_ne!(focused(&rt).as_deref(), Some("composer"));
        click(&mut rt, BLANK);
        rt.frame(0.0);
        assert!(rt.state.session().is_some_and(|s| s.settings.is_some()), "the click was inside the settings");
        assert_ne!(focused(&rt).as_deref(), Some("composer"));
        type_text(&mut rt, "x");
        assert_eq!(text(&mut rt, ROOM), "");
    }

    #[test]
    fn text_selected_on_the_way_back_can_be_copied() {
        let mut rt = app("home", ROOM);
        leave(&mut rt);
        come_back(&mut rt);
        let message = rt.elements().into_iter().find(|e| e.text.as_deref().is_some_and(|t| t.starts_with("Yes! Let's"))).expect("the message");
        let (x, y) = (message.rect[0] + 1.0, message.rect[1] + 8.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        rt.pointer_move(x + 120.0, y);
        rt.frame(0.0);
        rt.pointer_up(x + 120.0, y);
        rt.frame(0.0);
        rt.frame(0.0);
        press(&mut rt, Key::Command('c'), command_key());
        assert!(rt.copy_request.as_deref().is_some_and(|copied| copied.starts_with("Yes!")));
    }
}
