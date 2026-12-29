//! The space bar and the room list panel: search, filters and the virtualized room rows.

use std::{borrow::Cow, sync::Arc};

use ferrune_core::{
    Command, KnockRequest, SyncStatus,
    vm::{DeviceTrust, Recovery, RoomFilter, RoomSummary},
};
use ferrune_l10n::tr;
use rune::{Cursor, Drag, El, Phase, ScrollPos, Tx, col, el, icon, row, text};

use crate::{
    app::{Dialog, Session, State},
    desktop::{COLLAPSED_ROOM_LIST_WIDTH, DEFAULT_ROOM_LIST_WIDTH, ROOM_LIST_WIDTHS},
    icons,
    theme::{Theme, font},
    ui::{
        location, room_info, search, spaces, time,
        widgets::{avatar, badge, dot, field, icon_button},
    },
};

pub const ROW_H: f32 = 60.0;
const SPACE_BAR_W: f32 = 68.0;
/// What a widened room list leaves of the window for the room.
const ROOM_W: f32 = 400.0;

pub fn space_bar(s: &State, session: &Session, t: &Theme) -> El {
    let account = &session.account;
    let name = account.display_name.as_deref().unwrap_or(&account.user_id);
    let user = el()
        .key("account-trigger")
        .role("button")
        .label(tr!("User menu"))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .child(avatar(s, t, &account.user_id, name, account.avatar.as_ref(), 32.0))
        .on_press(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.account_menu = !session.account_menu;
            }
        });
    col()
        .w(SPACE_BAR_W)
        .h_full()
        .pt(12.0)
        .pb(12.0)
        .gap(8.0)
        .center_y()
        .fill(t.bg_subtle_secondary)
        .child(user)
        .child(el().w(36.0).h(1.0).fill(t.separator))
        .child(spaces::bar(s, session, t))
}

/// The room list's width: the one chosen, or less in a window too narrow for it.
fn panel_width(s: &State) -> f32 {
    let room = s.session().and_then(|session| session.room.as_ref());
    let beside = if room.is_some_and(|room| room.details.is_some() && room.right.open != room_info::Panel::Closed) { room_info::PANEL_W } else { 0.0 };
    let most = (s.window_width.get() - SPACE_BAR_W - ROOM_W - beside).max(DEFAULT_ROOM_LIST_WIDTH.into());
    f32::from(s.desktop.prefs.room_list_width).min(most)
}

fn dragged_width(start: f32, dx: f32) -> u16 {
    const SNAP_DISTANCE: f32 = 24.0;
    let strip = f32::from(COLLAPSED_ROOM_LIST_WIDTH);
    let least = f32::from(*ROOM_LIST_WIDTHS.start());
    let threshold = if start == strip { strip + SNAP_DISTANCE } else { least - SNAP_DISTANCE };
    let width = start + dx;
    if width < threshold { COLLAPSED_ROOM_LIST_WIDTH } else { width.clamp(least, f32::from(*ROOM_LIST_WIDTHS.end())) as u16 }
}

/// The room list's edge, or the entire strip when collapsed.
pub fn resize_handle(s: &State, t: &Theme) -> El {
    let width = panel_width(s);
    let collapsed = s.desktop.prefs.room_list_width == COLLAPSED_ROOM_LIST_WIDTH;
    let inset = if collapsed { width } else { 4.0 };
    let handle = el().key("room-list-resize")
        .role("separator")
        .label(tr!("Resize the room list"))
        .cursor(Cursor::ResizeEw)
        .absolute(SPACE_BAR_W + width - inset, 0.0)
        .w(inset + 4.0)
        .h_full()
        .hover_group()
        .child(el().absolute(inset - 1.0, 0.0).w(2.0).h_full().fill(t.border_interactive_secondary).group_opacity(0.0, 1.0))
        .on_drag(|s: &mut State, drag: &mut Drag, _: &mut Tx| {
            if drag.phase == Phase::Down {
                drag.data_xy = [panel_width(s), f32::from(s.desktop.prefs.room_list_width)];
                return;
            }
            let [start, chosen] = drag.data_xy;
            if drag.cancelled() || drag.dx == 0.0 {
                s.desktop.prefs.room_list_width = chosen as u16;
                return;
            }
            let width = dragged_width(start, drag.dx);
            s.desktop.prefs.room_list_width = width;
            if drag.phase == Phase::Up && width != chosen as u16 {
                s.desktop.save_room_list_width();
            }
        });
    if !collapsed {
        return handle;
    }

    let arrow = icon_button(t, "room-list-chevron", &icons::CHEVRON_RIGHT, tr!("Room list"), 26.0)
        .w(width)
        .expanded(false)
        .on_press(|s: &mut State| {
            s.desktop.prefs.room_list_width = DEFAULT_ROOM_LIST_WIDTH;
            s.desktop.save_room_list_width();
        });
    handle.center().pr(4.0).claims_drag_axis(true).drag_threshold(3.0).child(arrow)
}

pub fn panel(s: &State, session: &Session, t: &Theme) -> El {
    let panel = col()
        .key("room-list-panel")
        .w(panel_width(s))
        .h_full()
        .min_h(0.0)
        .fill(t.bg_canvas)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.separator);
    if s.desktop.prefs.room_list_width == COLLAPSED_ROOM_LIST_WIDTH {
        return panel;
    }

    let search_field = row()
        .px(8.0)
        .gap(8.0)
        .center_y()
        .child(
            field(t, "room-search", &session.search, tr!("Search"), font::BODY_MD)
                .h(36.0)
                .pl(36.0)
                .on_edit_opt(|s: &mut State| s.session_mut().map(|s| &mut s.search))
                .on_input_change(|s: &mut State, _: &mut Tx| {
                    let Some(session) = s.session_mut() else { return };
                    let query = session.search.text.clone();
                    s.send(Command::SetRoomSearch(query));
                })
                .grow(1.0)
                .shrink(),
        )
        .child(icon(&icons::SEARCH, 20.0).color(t.icon_secondary).absolute(18.0, 8.0));
    let header = row()
        .h(48.0)
        .px(16.0)
        .center_y()
        .child(text(spaces::title(session).unwrap_or(tr!("Home"))).font(font::HEADING_SM).color(t.text_primary).grow(1.0).shrink().truncate())
        .child(sync_indicator(t, session.sync))
        .child(icon_button(t, "compose-trigger", &icons::COMPOSE, tr!("Add"), 32.0).on_press(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.compose_menu = !session.compose_menu;
            }
        }));
    let chips = row().px(16.0).pb(8.0).gap(8.0).flex_wrap().children(RoomFilter::CHIPS.into_iter().map(|filter| chip(t, session, filter)));

    let mut panel = panel
        .pt(12.0)
        .gap(4.0)
        .child(search_field)
        .child(header)
        .child(chips)
        .children(search::room_list_entry(t, session));
    if let Some(banner) = security_banner(t, session) {
        panel = panel.child(banner);
    }
    if let Some(reminder) = location::reminder(session, t) {
        panel = panel.child(reminder);
    }
    panel.child(list(s, session, t))
}

fn sync_indicator(t: &Theme, status: SyncStatus) -> El {
    let (label, color) = match status {
        SyncStatus::Running => return el(),
        SyncStatus::Connecting => (tr!("Syncing…"), t.text_secondary),
        SyncStatus::Offline => (tr!("Offline"), t.text_secondary),
        SyncStatus::Error => (tr!("Reconnecting…"), t.text_critical),
    };
    text(label).role("status").font(font::BODY_SM).color(color).mr(8.0)
}

/// The filter's element key part, kept apart from its translated label.
fn filter_key(filter: RoomFilter) -> &'static str {
    match filter {
        RoomFilter::All => "All",
        RoomFilter::Unreads => "Unreads",
        RoomFilter::People => "People",
        RoomFilter::Rooms => "Rooms",
        RoomFilter::Mentions => "Mentions",
        RoomFilter::Invites => "Invites",
        RoomFilter::Favourites => "Favourites",
        RoomFilter::LowPriority => "Low priority",
    }
}

fn chip(t: &Theme, session: &Session, filter: RoomFilter) -> El {
    let selected = session.filter == filter;
    let (fill, color, border) = if selected {
        (t.bg_action_primary, t.text_on_solid, t.bg_action_primary)
    } else {
        (t.bg_canvas, t.text_primary, t.border_interactive_secondary)
    };
    row()
        .key(format!("filter-{}", filter_key(filter)))
        .role("button")
        .a11y_selected(selected)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(28.0)
        .px(12.0)
        .radius(14.0)
        .center()
        .fill(fill)
        .border(1.0, border)
        .hover_fill(if selected { t.bg_action_primary_hovered } else { t.bg_tertiary_hovered })
        .child(text(filter.label()).font(font::BODY_SM_MEDIUM).color(color))
        .on_press(move |s: &mut State| {
            let Some(session) = s.session_mut() else { return };
            let next = if session.filter == filter { RoomFilter::All } else { filter };
            session.filter = next;
            s.send(Command::SetRoomFilter(next));
        })
}

fn security_banner(t: &Theme, session: &Session) -> Option<El> {
    let security = session.security;
    let (title, body, action, open): (&str, &str, &str, fn(&mut State)) = match (security.trust, security.recovery) {
        (DeviceTrust::Unverified, _) => (
            tr!("Verify this device"),
            tr!("Verify to access your encrypted message history and show other users you trust this device."),
            tr!("Verify"),
            |s| set_dialog(s, Dialog::ConfirmIdentity),
        ),
        (DeviceTrust::Verified, Recovery::Disabled) => (
            tr!("Set up recovery"),
            tr!("Generate a recovery key to restore your encrypted history if you lose all your devices."),
            tr!("Set up"),
            |s| s.send(Command::EnableRecovery),
        ),
        (DeviceTrust::Verified, Recovery::Incomplete) => (
            tr!("Your key storage is out of sync"),
            tr!("Enter your recovery key to keep access to your encrypted messages."),
            tr!("Enter recovery key"),
            |s| set_dialog(s, Dialog::EnterRecoveryKey { key: rune::TextEdit::default().secure(), busy: false }),
        ),
        _ => return None,
    };
    Some(
        col()
            .key("security-banner")
            .mx(8.0)
            .my(4.0)
            .padding(12.0)
            .gap(6.0)
            .radius(12.0)
            .fill(t.bg_info_subtle)
            .child(row().gap(8.0).center_y().child(icon(&icons::KEY, 18.0).color(t.icon_primary)).child(text(title).font(font::BODY_MD_SEMI).color(t.text_primary)))
            .child(text(body).font(font::BODY_SM).color(t.text_secondary).wrap())
            .child(
                text(action)
                    .key("security-banner-action")
                    .role("button")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .font(font::BODY_SM_SEMI)
                    .color(t.text_link)
                    .on_press(move |s: &mut State| open(s)),
            ),
    )
}

fn set_dialog(s: &mut State, dialog: Dialog) {
    if let Some(session) = s.session_mut() {
        session.dialog = Some(dialog);
    }
}

fn list(s: &State, session: &Session, t: &Theme) -> El {
    if session.rooms.is_empty() {
        let message = match (session.room_count, session.filter, session.search.text.trim().is_empty()) {
            (None, _, _) => tr!("Loading your rooms…"),
            (_, _, false) => tr!("No rooms match your search"),
            (_, RoomFilter::All, _) => tr!("You're not in any rooms yet"),
            _ => tr!("No rooms match this filter"),
        };
        return col().grow(1.0).center().child(text(message).font(font::BODY_MD).color(t.text_secondary));
    }
    let rows = col()
        .key("room-rows")
        .w_full()
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            session.rooms.len(),
            ROW_H,
            |s: &State, i| match s.session().and_then(|session| session.rooms.get(i)) {
                Some(room) => Cow::Owned(format!("room-row-{}-trigger", room.id)),
                None => Cow::Borrowed("room-missing"),
            },
            |s: &State, i| {
                let t = Theme::get(s.dark.get());
                match s.session().and_then(|session| session.rooms.get(i).map(|room| (session, room))) {
                    Some((session, room)) => room_row(s, session, room, t),
                    None => el().h(ROW_H),
                }
            },
        )
        .virtual_rows_version((session.rooms_version, session.selected.clone(), s.dark.get()));
    col()
        .key("room-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(rune::ScrollSpec::default())
        .on_scroll_offset_state(on_list_scroll)
        .child(rows)
}

fn on_list_scroll(s: &mut State, pos: ScrollPos, _: &mut Tx) {
    let Some(session) = s.session_mut() else { return };
    let first = (pos.offset[1] / ROW_H).floor().max(0.0) as usize;
    let last = ((pos.offset[1] + pos.viewport[1]) / ROW_H).ceil() as usize + 2;
    session.visible_range = (first, last);
    let commands = session.visible_commands();
    for command in commands {
        s.send(command);
    }
}

impl Session {
    /// Commands keeping the engine's room subscriptions and paging in step with what's on screen.
    pub fn visible_commands(&mut self) -> Vec<Command> {
        let (first, last) = self.visible_range;
        let last = last.min(self.rooms.len());
        let ids: Vec<Arc<str>> = (first.min(last)..last).filter_map(|i| self.rooms.get(i)).map(|r| r.id.clone()).collect();
        let mut commands = Vec::new();
        if ids != self.visible_rooms {
            self.visible_rooms = ids.clone();
            commands.push(Command::VisibleRooms(ids));
        }
        let more = self.room_count.is_some_and(|count| (count as usize) > self.rooms.len());
        if more && last + 20 >= self.rooms.len() {
            commands.push(Command::LoadMoreRooms);
        }
        commands
    }
}

fn room_row(s: &State, session: &Session, room: &Arc<RoomSummary>, t: &Theme) -> El {
    let selected = session.selected.as_deref() == Some(&*room.id);
    let unread = room.is_unread();
    let name_font = if unread { font::BODY_MD_SEMI } else { font::BODY_MD_MEDIUM };
    let timestamp = room.latest.as_ref().filter(|l| l.ts > 0).map(|l| time::list(l.ts)).unwrap_or_default();
    let top = row()
        .gap(8.0)
        .center_y()
        .child(text(room.name.as_ref()).font(name_font).color(t.text_primary).grow(1.0).shrink().truncate())
        .child(text(timestamp).font(font::BODY_XS).color(if unread { t.text_accent } else { t.text_secondary }));
    let draft = session.features.composer.drafts.get(&room.id).filter(|_| !selected && !room.is_invite);
    let preview: Cow<'_, str> = match (&room.latest, room.is_invite, room.knocked) {
        _ if let Some(draft) = draft => Cow::Owned(tr!("Draft: {message}", message = draft)),
        (_, true, _) => Cow::Borrowed(tr!("Invitation")),
        (_, _, true) => Cow::Borrowed(tr!("Request to join sent")),
        (Some(latest), _, _) => match &latest.sender {
            Some(sender) => Cow::Owned(tr!("{sender}: {message}", sender, message = latest.text.as_ref())),
            None => Cow::Borrowed(latest.text.as_ref()),
        },
        (None, _, _) => Cow::Borrowed(""),
    };
    let mut bottom = row().gap(8.0).center_y().child(
        text(preview).font(font::BODY_SM).color(if room.latest.as_ref().is_some_and(|l| l.failed) { t.text_critical } else { t.text_secondary }).grow(1.0).shrink().truncate(),
    );
    if room.has_call {
        bottom = bottom.child(icon(&icons::VIDEO_CALL_SOLID, 16.0).color(t.icon_accent));
    }
    if room.notify == ferrune_core::vm::NotifyMode::Mute {
        bottom = bottom.child(icon(&icons::NOTIFICATIONS_OFF, 16.0).color(t.icon_tertiary));
    }
    if room.is_invite {
        bottom = bottom.child(dot(t.bg_accent));
    } else if room.unread_mentions > 0 {
        bottom = bottom.child(badge(t, room.unread_mentions, true));
    } else if room.unread_notifications > 0 {
        bottom = bottom.child(badge(t, room.unread_notifications, room.notify != ferrune_core::vm::NotifyMode::Mute));
    } else if room.marked_unread {
        bottom = bottom.child(dot(t.icon_secondary));
    }
    let id = room.id.clone();
    let row_el = row()
        .role("option")
        .label(room.name.as_ref())
        .a11y_selected(selected)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(ROW_H - 4.0)
        .mx(8.0)
        .my(2.0)
        .px(8.0)
        .gap(12.0)
        .center_y()
        .radius(12.0)
        .fill(if selected { t.bg_tertiary_selected } else { rune::Color::TRANSPARENT })
        .hover_fill(if selected { t.bg_tertiary_selected } else { t.bg_tertiary_hovered })
        .child(avatar(s, t, &room.id, &room.name, room.avatar.as_ref(), 32.0))
        .child(col().grow(1.0).shrink().gap(2.0).child(top).child(bottom))
        .on_press(move |s: &mut State, tx: &mut Tx| s.open_room(id.clone(), tx));
    let id = room.id.clone();
    row_el.on_secondary_press(move |s: &mut State, _, _: &mut Tx| {
        if let Some(session) = s.session_mut() {
            session.room_menu = Some(id.clone());
        }
    })
}

fn close_room_menu(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.room_menu = None;
    }
}

/// The context menu of the room whose row was right-clicked, drawn over the window.
pub fn room_menu(t: &Theme, room: &RoomSummary, layer: &mut Vec<El>) {
    let item = |label: &'static str, glyph: &'static rune::Icon| {
        rune_kit::MenuItem::new(label).icon(glyph).on_select(close_room_menu)
    };
    let id = room.id.clone();
    let mut menu = rune_kit::Menu::new(format!("room-row-{}", room.id))
        .placement(rune_kit::Placement::BottomEnd)
        .gutter(4.0)
        .min_width(200.0)
        .open(true)
        .on_close(close_room_menu);
    if room.is_invite {
        let (a, b) = (id.clone(), id.clone());
        menu = menu
            .item(item(tr!("Accept invite"), &icons::CHECK).on_select(move |s: &mut State| s.send(Command::JoinRoom(a.clone()))))
            .item(item(tr!("Decline invite"), &icons::CLOSE).danger(true).on_select(move |s: &mut State| crate::ui::room_settings::leave_now(s, b.clone())));
    } else if room.knocked {
        menu = menu.item(
            item(tr!("Cancel request"), &icons::LEAVE)
                .on_select(move |s: &mut State| s.send(Command::Knock(KnockRequest::Cancel { room: id.clone() }))),
        );
    } else {
        let unread = room.is_unread();
        let favourite = room.favourite;
        let (a, b, c, d) = (id.clone(), id.clone(), id.clone(), id.clone());
        menu = menu
            .item(
                item(if unread { tr!("Mark as read") } else { tr!("Mark as unread") }, &icons::MARK_AS_UNREAD)
                    .on_select(move |s: &mut State| s.send(Command::SetMarkedUnread { room: a.clone(), unread: !unread })),
            )
            .item(
                item(
                    if favourite { tr!("Remove from favourites") } else { tr!("Favourite") },
                    if favourite { &icons::FAVOURITE_SOLID } else { &icons::FAVOURITE },
                )
                .on_select(move |s: &mut State| s.send(Command::SetFavourite { room: b.clone(), favourite: !favourite })),
            )
            .item({
                let (id, name) = (room.id.clone(), room.name.clone());
                item(tr!("Add to space…"), &icons::SPACE).on_select(move |s: &mut State| spaces::open_add_to_space(s, id.clone(), name.clone()))
            })
            .item({
                let (id, name) = (room.id.clone(), room.name.clone());
                item(tr!("Remove from space"), &icons::MINUS).on_select(move |s: &mut State| spaces::open_remove_from_space(s, id.clone(), name.clone()))
            })
            .item(item(tr!("Settings"), &icons::SETTINGS).on_select(move |s: &mut State| crate::ui::room_settings::open(s, d.clone())))
            .item(item(tr!("Leave room"), &icons::LEAVE).danger(true).on_select(move |s: &mut State| crate::ui::room_settings::open_leave(s, c.clone())));
    }
    menu.build_overlay(&t.kit(), layer);
}

#[cfg(test)]
mod tests {
    use rune::{App, AppSpec, Env, Key, KeyEvent, Mods, Runtime, prefs::Prefs};

    use super::*;
    use crate::{
        desktop::{DEFAULT_FONT_SIZE, Desktop, FONT_SIZES},
        ui,
    };

    fn app(width: f32) -> Runtime<State> {
        let spec = AppSpec {
            on_key: Some(ui::on_key),
            ..AppSpec::new("Ferrune", (width, 820.0), || State::new(None, Desktop::new(Prefs::memory(), "logs".into())), ui::view)
        };
        let mut rt = App::new(spec).headless_runtime((width, 820.0), Env::default());
        ui::scenes::home(&mut rt.state);
        rt.frame(0.0);
        rt
    }

    /// The list's right edge in the window.
    fn edge(rt: &Runtime<State>) -> f32 {
        let [x, _, w, _] = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("room-list-panel")).expect("the room list").rect;
        x + w
    }

    fn drag(rt: &mut Runtime<State>, by: f32) {
        drag_from(rt, (edge(rt), 600.0), by);
    }

    fn drag_from(rt: &mut Runtime<State>, (x, y): (f32, f32), by: f32) {
        rt.pointer_down(x, y);
        rt.frame(0.1);
        for step in 1..=4 {
            rt.pointer_move(x + by * step as f32 / 4.0, y);
            rt.frame(0.1);
        }
        rt.pointer_up(x + by, y);
        rt.frame(0.1);
    }

    fn zoom(rt: &mut Runtime<State>, key: char) -> u8 {
        rt.key(KeyEvent { key: Key::Command(key), mods: Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() } });
        rt.frame(0.1);
        rt.state.desktop.prefs.font_size
    }

    #[test]
    fn the_room_list_follows_its_edge_within_limits() {
        let mut rt = app(1280.0);
        let start = edge(&rt);
        drag(&mut rt, 100.0);
        assert!((edge(&rt) - start - 100.0).abs() < 1.5, "{start} to {}", edge(&rt));
        drag(&mut rt, -40.0);
        assert!((edge(&rt) - start - 60.0).abs() < 1.5, "{start} to {}", edge(&rt));
        drag(&mut rt, 900.0);
        assert_eq!(rt.state.desktop.prefs.room_list_width, *ROOM_LIST_WIDTHS.end());
        drag(&mut rt, -330.0);
        assert_eq!(rt.state.desktop.prefs.room_list_width, *ROOM_LIST_WIDTHS.start());

        // Zoomed, the edge still stays under the pointer.
        while zoom(&mut rt, '=') < 20 {}
        let start = edge(&rt);
        drag(&mut rt, 100.0);
        assert!((edge(&rt) - start - 100.0).abs() < 2.0, "{start} to {}", edge(&rt));
    }

    #[test]
    fn dragging_past_the_minimum_leaves_a_strip_that_drags_back_open() {
        let mut rt = app(1280.0);
        drag(&mut rt, -260.0);
        let strip = edge(&rt) - SPACE_BAR_W;
        assert!(strip > 0.0 && strip <= 24.0, "strip width: {strip}");
        assert!(rt.find("room-search").is_none());
        assert!(rt.find("room-list").is_none());
        assert!(rt.find("composer").is_some());

        let arrow = rt.find("room-list-chevron").expect("the arrow on the collapsed strip");
        drag_from(&mut rt, arrow, 4.0);
        assert_eq!(edge(&rt), SPACE_BAR_W + strip);
        drag_from(&mut rt, arrow, 48.0);
        assert!(rt.find("room-search").is_some());
        assert!(rt.find("room-list").is_some());
        assert_eq!(edge(&rt), SPACE_BAR_W + f32::from(*ROOM_LIST_WIDTHS.start()));
    }

    #[test]
    fn clicking_the_arrow_reopens_the_room_list() {
        let mut rt = app(1280.0);
        let open = edge(&rt);
        drag(&mut rt, -260.0);
        let (x, y) = rt.find("room-list-chevron").expect("the arrow on the collapsed strip");
        rt.pointer_down(x, y);
        rt.frame(0.1);
        assert!(rt.find("room-list").is_none(), "the press can still become a drag");
        rt.pointer_up(x, y);
        ui::settle(&mut rt);
        assert_eq!(edge(&rt), open);
        assert!(rt.find("room-list").is_some());
        assert!(rt.find("room-list-chevron").is_none());
    }

    #[test]
    fn a_saved_strip_reopens_collapsed_but_a_partial_width_is_invalid() {
        for (saved, expected) in [(COLLAPSED_ROOM_LIST_WIDTH, COLLAPSED_ROOM_LIST_WIDTH), (120, DEFAULT_ROOM_LIST_WIDTH)] {
            let mut store = Prefs::memory();
            store.set("window.room_list_width", &saved).expect("memory");
            let desktop = Desktop::new(store, "logs".into());
            assert_eq!(desktop.prefs.room_list_width, expected);
        }
    }

    #[test]
    fn a_wide_room_list_gives_way_in_a_narrow_window() {
        let mut rt = app(800.0);
        rt.state.desktop.prefs.room_list_width = *ROOM_LIST_WIDTHS.end();
        rt.frame(0.1);
        rt.update(|_: &mut State, _| {});
        rt.frame(0.1);
        assert!(edge(&rt) <= 800.0 - ROOM_W, "{}", edge(&rt));
    }

    #[test]
    fn a_wide_room_list_makes_way_for_the_right_panel_and_comes_back() {
        let mut rt = app(1280.0);
        rt.update(|s: &mut State, _| s.desktop.prefs.room_list_width = *ROOM_LIST_WIDTHS.end());
        rt.frame(0.1);
        let wide = edge(&rt);
        rt.update(|s: &mut State, _| s.room_mut().expect("a room").right.open = room_info::Panel::Info);
        rt.frame(0.1);
        assert!(edge(&rt) <= 1280.0 - ROOM_W - room_info::PANEL_W, "{}", edge(&rt));
        // A click on the edge isn't a choice of this narrower width.
        drag(&mut rt, 0.0);
        rt.update(|s: &mut State, _| s.room_mut().expect("a room").right.open = room_info::Panel::Closed);
        rt.frame(0.1);
        assert_eq!(edge(&rt), wide);
    }

    #[test]
    fn plus_and_minus_zoom_even_while_typing() {
        let mut rt = app(1280.0);
        assert!(rt.accessibility_action("composer", rune::a11y::Action::Focus, None));
        rt.frame(0.1);
        assert_eq!(zoom(&mut rt, '='), DEFAULT_FONT_SIZE + 1);
        assert_eq!(zoom(&mut rt, '+'), DEFAULT_FONT_SIZE + 2);
        assert_eq!(zoom(&mut rt, '-'), DEFAULT_FONT_SIZE + 1);
        for _ in 0..20 {
            zoom(&mut rt, '-');
        }
        assert_eq!(rt.state.desktop.prefs.font_size, *FONT_SIZES.start());
    }
}
