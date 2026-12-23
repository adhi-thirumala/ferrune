//! The room's composer: message box, attachments and what it sends.

use ferrune_core::{AttachmentUpdate, Command, DraftUpdate};
use rune::{ClipboardContent, Color, Cursor, El, FileDialogOptions, Tx, col, el, icon, row, text, text_input};

use crate::{
    app::{ComposerMode, RoomView, Session, State, event},
    icons,
    theme::{Theme, font},
    ui::{autocomplete, emoji_picker, location, polls, stickers, voice, widgets::icon_button},
};

#[derive(Default)]
pub struct ComposerState {}

pub fn attachments(_s: &mut State, update: AttachmentUpdate, _tx: &mut Tx) {
    match update {}
}

pub fn drafts(_s: &mut State, update: DraftUpdate, _tx: &mut Tx) {
    match update {}
}

pub fn view(s: &State, _: &Session, view: &RoomView, t: &Theme) -> El {
    let encrypted = view.details.as_ref().is_some_and(|d| d.encrypted);
    let placeholder = match (&view.mode, encrypted) {
        (ComposerMode::Edit { .. }, _) => "Edit message",
        (ComposerMode::Reply(_), true) => "Send an encrypted reply…",
        (ComposerMode::Reply(_), false) => "Send a reply…",
        (ComposerMode::Normal, true) => "Send an encrypted message…",
        (ComposerMode::Normal, false) => "Send a message…",
    };
    let mut column = col().px(16.0).pb(16.0).pt(4.0).gap(4.0);
    if let Some(banner) = mode_banner(t, &view.mode) {
        column = column.child(banner);
    }
    if let Some(recording) = voice::panel(s, t, view) {
        return column.child(recording);
    }
    let has_text = !view.composer.text.trim().is_empty();
    let input = text_input(&view.composer, font::MESSAGE)
        .key("composer")
        .label(placeholder)
        .placeholder(placeholder, t.text_secondary)
        .color(t.text_primary)
        .grow(1.0)
        .shrink()
        .min_h(24.0)
        .max_h(240.0)
        .py(9.0)
        .pill_colors(t.bg_accent_subtle, Some(t.text_accent))
        .on_edit_opt(|s: &mut State| s.room_mut().map(|v| &mut v.composer))
        .on_input_change(on_composer_change)
        .on_input_selection(autocomplete::refresh)
        .on_input_paste(paste)
        .on_submit(send);
    let emoji = icon_button(t, "emoji-button", &icons::REACTION, "Emoji", 32.0)
        .on_press(|s: &mut State, tx: &mut Tx| emoji_picker::open(s, emoji_picker::Target::Composer, tx));
    let attach = icon_button(t, "attach", &icons::ATTACHMENT, "Attach files", 32.0).on_press(|_: &mut State, tx: &mut Tx| {
        tx.open_files(FileDialogOptions::default(), |s: &mut State, answer, _: &mut Tx| {
            if let Ok(Some(paths)) = answer {
                for path in paths {
                    s.send(Command::SendFile(path));
                }
            }
        });
    });
    let send_button = el()
        .key("send")
        .role("button")
        .label("Send message")
        .help("Send message")
        .focusable(has_text)
        .disabled(!has_text)
        .size(32.0, 32.0)
        .radius(16.0)
        .center()
        .fill(if has_text { t.bg_accent } else { Color::TRANSPARENT })
        .cursor(if has_text { Cursor::Pointer } else { Cursor::Default })
        .child(icon(if matches!(view.mode, ComposerMode::Edit { .. }) { &icons::CHECK } else { &icons::SEND_SOLID }, 18.0).color(if has_text { t.icon_on_solid } else { t.icon_tertiary }))
        .on_press(send);
    if let Some(ac) = &view.autocomplete {
        column = column.child(autocomplete::popup(s, t, ac));
    }
    column.child(
        row()
            .key("composer-box")
            .on_key_preview(autocomplete::on_key)
            .px(8.0)
            .gap(4.0)
            .items_end()
            .min_h(44.0)
            .radius(12.0)
            .fill(t.bg_canvas)
            .border(1.0, t.border_interactive_secondary)
            .child(attach.mb(6.0))
            .child(input)
            .children([polls::button(t, view), location::button(t, view), stickers::button(t, view), voice::button(t, view)].into_iter().flatten().map(|b| b.mb(6.0)))
            .child(emoji.mb(6.0))
            .child(send_button.mb(6.0)),
    )
}

/// Pasted files upload as attachments, and so does a pasted image that came without text (a
/// screenshot, an image copied from a browser). Anything else is ordinary text.
fn paste(s: &mut State, content: &ClipboardContent, _: &mut Tx) -> bool {
    if !content.files().is_empty() {
        for path in content.files() {
            s.send(Command::SendFile(path.clone()));
        }
        return true;
    }
    match content.image() {
        Some(image) if content.text().trim().is_empty() => {
            s.send(Command::SendData { bytes: image.png().to_vec(), name: "image.png".into() });
            true
        }
        _ => false,
    }
}

fn mode_banner(t: &Theme, mode: &ComposerMode) -> Option<El> {
    let (glyph, title, target) = match mode {
        ComposerMode::Normal => return None,
        ComposerMode::Reply(target) => (&icons::REPLY, "Replying to", target),
        ComposerMode::Edit { row, .. } => (&icons::EDIT, "Editing", row),
    };
    let event = event(target)?;
    Some(
        row()
            .key("composer-mode")
            .gap(8.0)
            .px(12.0)
            .py(6.0)
            .center_y()
            .radius(8.0)
            .fill(t.bg_subtle_secondary)
            .child(icon(glyph, 16.0).color(t.icon_secondary))
            .child(text(format!("{title} {}", event.sender_name)).font(font::BODY_SM_SEMI).color(t.text_primary))
            .child(text(event.content.summary().to_string()).font(font::BODY_SM).color(t.text_secondary).grow(1.0).shrink().truncate())
            .child(icon_button(t, "composer-mode-cancel", &icons::CLOSE, "Cancel", 24.0).on_press(cancel_mode)),
    )
}

pub fn cancel_mode(s: &mut State, _: &mut Tx) {
    if let Some(view) = s.room_mut() {
        if matches!(view.mode, ComposerMode::Edit { .. }) {
            view.composer.replace_text("");
        }
        view.mode = ComposerMode::Normal;
    }
}

fn on_composer_change(s: &mut State, tx: &mut Tx) {
    autocomplete::refresh(s, tx);
    let Some(view) = s.room_mut() else { return };
    let typing = !view.composer.text.trim().is_empty() && !matches!(view.mode, ComposerMode::Edit { .. });
    if typing != view.typing_sent {
        view.typing_sent = typing;
        s.send(Command::Typing(typing));
    }
}

fn send(s: &mut State, tx: &mut Tx) {
    let Some(view) = s.room_mut() else { return };
    let (body, mentions) = autocomplete::compose(&view.composer);
    let body = body.trim().to_owned();
    if body.is_empty() {
        return;
    }
    view.autocomplete = None;
    let command = match std::mem::replace(&mut view.mode, ComposerMode::Normal) {
        ComposerMode::Normal => Command::Send { body, reply_to: None, mentions },
        ComposerMode::Reply(row) => Command::Send { body, reply_to: event(&row).and_then(|e| e.event_id.clone()), mentions },
        ComposerMode::Edit { item, .. } => Command::Edit { item, body },
    };
    view.composer.replace_text("");
    view.typing_sent = false;
    s.send(command);
    tx.scroll_to_bottom("timeline");
}
