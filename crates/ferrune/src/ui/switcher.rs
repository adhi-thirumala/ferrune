//! The quick switcher (⌘/Ctrl+K): type part of a room's name, pick it with the arrows and
//! Enter, and land in its composer. Searches every room, whatever the room list is narrowed to.

use std::sync::Arc;

use ferrune_core::{Command, vm::RoomSummary};
use ferrune_l10n::tr;
use rune::{Color, Cursor, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, row, text};

use crate::{
    app::State,
    theme::{Theme, font},
    ui::widgets::{avatar, badge, field},
};

const RESULTS: &str = "switcher-results";

pub struct Switcher {
    pub query: TextEdit,
    pub rooms: Box<[Arc<RoomSummary>]>,
    pub selected: usize,
}

fn switcher_mut(s: &mut State) -> Option<&mut Switcher> {
    s.session_mut()?.switcher.as_mut()
}

fn row_key(i: usize) -> String {
    format!("switcher-room-{i}")
}

/// Opens the switcher, or closes it when it's already open.
pub fn toggle(s: &mut State) {
    let Some(session) = s.session_mut() else { return };
    if session.switcher.take().is_some() {
        return;
    }
    session.switcher = Some(Switcher { query: TextEdit::default(), rooms: Box::default(), selected: 0 });
    s.send(Command::SearchAllRooms(String::new()));
}

/// Takes the engine's answer, if it's still for what the user typed.
pub fn apply(s: &mut State, query: &str, rooms: Box<[Arc<RoomSummary>]>) {
    if let Some(switcher) = switcher_mut(s).filter(|switcher| switcher.query.text.trim() == query) {
        switcher.rooms = rooms;
        switcher.selected = 0;
    }
}

fn close(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.switcher = None;
    }
}

fn pick(s: &mut State, index: usize, tx: &mut Tx) {
    let Some(id) = s.session_mut().and_then(|session| {
        let id = session.switcher.as_ref()?.rooms.get(index)?.id.clone();
        session.switcher = None;
        Some(id)
    }) else {
        return;
    };
    s.open_room(id, tx);
}

/// Up and Down move through the results and Enter opens the selected one, before the search
/// field sees them.
fn on_key(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(switcher) = switcher_mut(s) else { return false };
    if key.mods.shift || key.mods.cmd || key.mods.alt || key.mods.ctrl {
        return false;
    }
    let count = switcher.rooms.len();
    match key.key {
        Key::Up | Key::Down if count > 0 => {
            switcher.selected =
                if key.key == Key::Up { (switcher.selected + count - 1) % count } else { (switcher.selected + 1) % count };
            tx.scroll_into_view(row_key(switcher.selected));
            true
        }
        Key::Enter => {
            let selected = switcher.selected;
            pick(s, selected, tx);
            true
        }
        _ => false,
    }
}

pub fn view(s: &State, t: &Theme, switcher: &Switcher, layer: &mut Vec<El>) {
    let input = field(t, "switcher-search", &switcher.query, tr!("Search for rooms and people"), font::BODY_MD)
        .autofocus()
        .on_edit_opt(|s: &mut State| switcher_mut(s).map(|switcher| &mut switcher.query))
        .on_input_change(|s: &mut State, _: &mut Tx| {
            let Some(switcher) = switcher_mut(s) else { return };
            let query = switcher.query.text.trim().to_owned();
            s.send(Command::SearchAllRooms(query));
        });
    let mut list = col().key(RESULTS).role("listbox").gap(2.0).grow(1.0).min_h(0.0).scroll(ScrollSpec::default());
    if switcher.rooms.is_empty() && !switcher.query.text.trim().is_empty() {
        list = list.child(text(tr!("No rooms match your search")).font(font::BODY_MD).color(t.text_secondary).py(12.0));
    }
    list = list.children(switcher.rooms.iter().enumerate().map(|(i, room)| result(s, t, i, room, i == switcher.selected)));
    rune_kit::Dialog::new("switcher", tr!("Switch to"))
        .open(true)
        .body_padded(true)
        .width(520.0)
        .fit()
        .on_close(close)
        .child(col().key("switcher-box").on_key_preview(on_key).gap(12.0).h(420.0).child(input).child(list))
        .build(&t.kit(), layer);
}

fn result(s: &State, t: &Theme, i: usize, room: &RoomSummary, selected: bool) -> El {
    let mut line = row()
        .key(row_key(i))
        .role("option")
        .label(room.name.as_ref())
        .a11y_selected(selected)
        .cursor(Cursor::Pointer)
        .h(44.0)
        .px(8.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .fill(if selected { t.bg_tertiary_selected } else { Color::TRANSPARENT })
        .hover_fill(if selected { t.bg_tertiary_selected } else { t.bg_tertiary_hovered })
        .child(avatar(s, t, &room.id, &room.name, room.avatar.as_ref(), 28.0))
        .child(text(room.name.as_ref()).font(font::BODY_MD_MEDIUM).color(t.text_primary).grow(1.0).shrink().truncate());
    if room.is_invite {
        line = line.child(text(tr!(ctx: "invited room", "Invite")).font(font::BODY_SM).color(t.text_secondary));
    } else if room.unread_mentions > 0 {
        line = line.child(badge(t, room.unread_mentions, true));
    } else if room.unread_notifications > 0 {
        line = line.child(badge(t, room.unread_notifications, room.notify != ferrune_core::vm::NotifyMode::Mute));
    }
    line.on_press(move |s: &mut State, tx: &mut Tx| pick(s, i, tx))
}
