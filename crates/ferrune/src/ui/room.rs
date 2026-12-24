//! The open room: header, timeline, typing notice and composer.

use std::borrow::Cow;

use ferrune_core::{
    Command,
    vm::{Pagination, RoomDetails},
};
use rune::{
    Color, Cursor, El, ScrollPos, ScrollSpec, Tx, col, el, icon, row, text,
};

use crate::{
    app::{RoomView, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        call, composer, knocks,
        message::{row_key, timeline_row},
        room_info, search, security, threads,
        widgets::{Kind, avatar, button},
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
        if details.knocked {
            return column.child(knocked(t, details));
        }
        if let Some(banner) = call::banner(s, session, t, details) {
            column = column.child(banner);
        }
        if let Some(banner) = knocks::banner(s, session, t, view) {
            column = column.child(banner);
        }
        if let Some(banner) = room_info::pinned_banner(t, view) {
            column = column.child(banner);
        }
    } else {
        column = column.child(el().h(64.0).border_sides([0.0, 0.0, 1.0, 0.0], t.separator));
    }
    column = column.child(timeline(s, view, t));
    if !view.typing.names.is_empty() && s.desktop.prefs.show_typing {
        column = column.child(typing_line(t, view));
    }
    column = column.children(security::identity_notice(t, session, view));
    let can_send = view.details.as_ref().is_none_or(|d| d.can_send && !d.tombstoned);
    if !can_send {
        return column.child(read_only(t, view.details.as_ref()));
    }
    column = column
        .child(composer::view(s, session, view, t))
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
        .children(search::header_button(t, view))
        .child(threads::header_button(t, view))
        .child(room_info::header_button(t, view))
}

fn knocked(t: &Theme, details: &RoomDetails) -> El {
    let id = details.id.clone();
    col()
        .grow(1.0)
        .center()
        .gap(16.0)
        .padding(32.0)
        .child(icon(&icons::ASK_TO_JOIN, 40.0).color(t.icon_secondary))
        .child(text("Request to join sent").font(font::HEADING_SM).color(t.text_primary))
        .child(
            text(format!("An admin of {} will need to approve your request before you can join.", details.name))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap()
                .align(rune::Align::Center),
        )
        .child(
            button(t, "knock-cancel", "Cancel request", Kind::Secondary, true)
                .on_press(move |s: &mut State| s.send(Command::Knock(ferrune_core::KnockRequest::Cancel { room: id.clone() }))),
        )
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

fn timeline(s: &State, view: &RoomView, t: &Theme) -> El {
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
        .virtual_rows_version((view.version, view.hover.clone(), t.dark, s.desktop.revision));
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
