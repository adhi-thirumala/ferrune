//! The open room: header, timeline, typing notice and composer.

use std::borrow::Cow;

use ferrune_core::{
    Command,
    vm::{Pagination, RoomDetails},
};
use rune::{
    ClipboardContent, Color, Cursor, El, FileDialogOptions, ScrollPos, ScrollSpec, Tx, col, el, icon, row, text, text_input,
};

use crate::{
    app::{ComposerMode, RoomView, Session, State, event},
    icons,
    theme::{Theme, font},
    ui::{
        autocomplete, call, emoji_picker,
        message::{row_key, timeline_row},
        room_info, threads,
        widgets::{Kind, avatar, button, icon_button},
    },
};

/// Start loading older messages this close to the top.
const PAGINATE_MARGIN: f32 = 800.0;

pub fn view(s: &State, session: &Session, view: &RoomView, t: &Theme) -> El {
    let mut column = col().key("room").grow(1.0).shrink().h_full().min_h(0.0).fill(t.bg_canvas);
    if let Some(details) = &view.details {
        column = column.child(header(s, t, view, details));
        if details.is_invite {
            return column.child(invite(t, details));
        }
        if let Some(banner) = call::banner(s, session, t, details) {
            column = column.child(banner);
        }
        if let Some(banner) = room_info::pinned_banner(t, view) {
            column = column.child(banner);
        }
    } else {
        column = column.child(el().h(64.0).border_sides([0.0, 0.0, 1.0, 0.0], t.separator));
    }
    column = column.child(timeline(view, t));
    if !view.typing.names.is_empty() {
        column = column.child(typing_line(t, view));
    }
    let can_send = view.details.as_ref().is_none_or(|d| d.can_send && !d.tombstoned);
    if !can_send {
        return column.child(read_only(t, view.details.as_ref()));
    }
    column = column
        .child(composer(s, session, view, t))
        .on_drop_files(|s: &mut State, paths: &[std::path::PathBuf], _: &mut Tx| {
            if let Some(view) = s.room_mut() {
                view.drop_hover = false;
            }
            for path in paths {
                s.send(Command::SendFile(path.clone()));
            }
        })
        .on_drop_hover(|s: &mut State, over: bool, _: &mut Tx| {
            if let Some(view) = s.room_mut() {
                view.drop_hover = over;
            }
        });
    if view.drop_hover {
        column = column.child(drop_overlay(t));
    }
    column
}

/// Element's "Drop file here to upload" cover while files are dragged over the room.
fn drop_overlay(t: &Theme) -> El {
    col()
        .key("drop-overlay")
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
                .child(text("Drop file here to upload").font(font::HEADING_SM).color(t.text_primary)),
        )
}

fn header(s: &State, t: &Theme, view: &RoomView, details: &RoomDetails) -> El {
    let subtitle: Cow<'_, str> = match &details.topic {
        Some(topic) if !topic.is_empty() => Cow::Borrowed(topic.lines().next().unwrap_or_default()),
        _ if details.is_dm => Cow::Borrowed("Direct message"),
        _ => Cow::Owned(format!("{} {}", details.joined_members, if details.joined_members == 1 { "member" } else { "members" })),
    };
    let mut title = row()
        .gap(6.0)
        .center_y()
        .child(text(details.name.as_ref()).font(font::BODY_LG_SEMI).color(t.text_primary).shrink().truncate());
    if details.encrypted {
        title = title.child(icon(&icons::LOCK_SOLID, 14.0).color(t.icon_tertiary).help("Messages in this room are end-to-end encrypted"));
    }
    row()
        .key("room-header")
        .h(64.0)
        .px(16.0)
        .gap(12.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
        .child(avatar(s, t, &details.id, &details.name, details.avatar.as_ref(), 32.0))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .child(title)
                .child(text(subtitle).font(font::BODY_SM).color(t.text_secondary).truncate()),
        )
        .children(call::header_buttons(s, t, details))
        .child(threads::header_button(t, view))
        .child(room_info::header_button(t, view))
}

fn invite(t: &Theme, details: &RoomDetails) -> El {
    let who = details.inviter.as_deref().unwrap_or("Someone");
    let (accept, decline) = (details.id.clone(), details.id.clone());
    col().grow(1.0).center().gap(16.0).padding(32.0)
        .child(text(format!("{who} invited you to {}", details.name)).font(font::HEADING_SM).color(t.text_primary).wrap())
        .child(text("You can accept the invitation to start chatting, or decline it.").font(font::BODY_MD).color(t.text_secondary))
        .child(
            row()
                .gap(12.0)
                .child(button(t, "invite-decline", "Decline", Kind::Secondary, true).on_press(move |s: &mut State| s.send(Command::LeaveRoom(decline.clone()))))
                .child(button(t, "invite-accept", "Accept", Kind::Primary, true).on_press(move |s: &mut State| s.send(Command::JoinRoom(accept.clone())))),
        )
}

fn timeline(view: &RoomView, t: &Theme) -> El {
    let rows = col()
        .key("timeline-rows")
        .w_full()
        .growth(rune::GrowthSpec::default())
        .pb(12.0)
        .virtual_rows(
            view.items.len(),
            48.0,
            |s: &State, i| match s.session().and_then(|s| s.room.as_ref()).and_then(|v| v.items.get(i)) {
                Some(row) => Cow::Owned(row_key(row).into_owned()),
                None => Cow::Borrowed("missing"),
            },
            |s: &State, i| {
                let t = Theme::get(s.dark.get());
                match s.session().and_then(|s| s.room.as_ref()) {
                    Some(view) => timeline_row(s, view, i, t),
                    None => el(),
                }
            },
        )
        .virtual_rows_version((view.version, view.hover.clone(), t.dark));
    let mut header = col().w_full();
    if view.pagination == Pagination::Loading {
        header = header.child(row().h(40.0).center().child(text("Loading older messages…").font(font::BODY_SM).color(t.text_secondary)));
    }
    let scroller = col()
        .key("timeline")
        .role("log")
        .label("Message list")
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::stick_bottom())
        .scroll_anchor()
        .on_scroll_offset_state(on_timeline_scroll)
        .child(header)
        .child(rows);
    let mut stack = el().grow(1.0).min_h(0.0).child(scroller.w_full().h_full());
    if !view.at_bottom {
        stack = stack.child(
            el().key("jump-to-latest")
                .role("button")
                .label("Jump to latest message")
                .help("Jump to latest message")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .pin(None, None, Some(24.0), Some(16.0))
                .size(40.0, 40.0)
                .radius(20.0)
                .center()
                .fill(t.bg_canvas)
                .border(1.0, t.border_interactive_secondary)
                .shadow(2.0, 8.0, Color::BLACK.alpha(0.12))
                .child(icon(&icons::ARROW_DOWN, 20.0).color(t.icon_primary))
                .on_press(|_: &mut State, tx: &mut Tx| tx.scroll_to_bottom("timeline")),
        );
    }
    stack
}

fn on_timeline_scroll(s: &mut State, pos: ScrollPos, _: &mut Tx) {
    let Some(view) = s.room_mut() else { return };
    let at_bottom = pos.max[1] - pos.offset[1] < 8.0;
    let became_bottom = at_bottom && !view.at_bottom;
    view.at_bottom = at_bottom;
    let paginate = pos.offset[1] < PAGINATE_MARGIN && view.pagination == Pagination::Idle;
    if paginate {
        view.pagination = Pagination::Loading;
        s.send(Command::Paginate);
    }
    if became_bottom {
        s.send(Command::MarkRead);
    }
}

fn typing_line(t: &Theme, view: &RoomView) -> El {
    let names = &view.typing.names;
    let line = match names.len() {
        1 => format!("{} is typing…", names[0]),
        2 => format!("{} and {} are typing…", names[0], names[1]),
        n => format!("{} and {} others are typing…", names[0], n - 1),
    };
    text(line).role("status").font(font::BODY_SM).color(t.text_secondary).px(72.0).py(2.0).truncate()
}

fn read_only(t: &Theme, details: Option<&RoomDetails>) -> El {
    let message = if details.is_some_and(|d| d.tombstoned) {
        "This room has been replaced and is no longer active."
    } else {
        "You do not have permission to post to this room"
    };
    row().h(56.0).center().border_sides([1.0, 0.0, 0.0, 0.0], t.separator).child(text(message).font(font::BODY_MD).color(t.text_secondary))
}

fn composer(s: &State, _: &Session, view: &RoomView, t: &Theme) -> El {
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
