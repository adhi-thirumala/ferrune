//! The space bar and the room list panel: search, filters and the virtualized room rows.

use std::{borrow::Cow, sync::Arc};

use ferrune_core::{
    Command, KnockRequest, SyncStatus,
    vm::{DeviceTrust, Recovery, RoomFilter, RoomSummary},
};
use ferrune_l10n::tr;
use rune::{Cursor, El, ScrollPos, Tx, col, el, icon, row, text};

use crate::{
    app::{Dialog, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        location, search, spaces, time,
        widgets::{avatar, badge, dot, field, icon_button},
    },
};

pub const ROW_H: f32 = 60.0;
pub const PANEL_W: f32 = 320.0;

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
        .w(68.0)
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

pub fn panel(s: &State, session: &Session, t: &Theme) -> El {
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

    let mut panel = col()
        .key("room-list-panel")
        .w(PANEL_W)
        .h_full()
        .min_h(0.0)
        .pt(12.0)
        .gap(4.0)
        .fill(t.bg_canvas)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.separator)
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

fn filter_label(filter: RoomFilter) -> &'static str {
    match filter {
        RoomFilter::All => tr!("All"),
        RoomFilter::Unreads => tr!("Unreads"),
        RoomFilter::People => tr!("People"),
        RoomFilter::Rooms => tr!("Rooms"),
        RoomFilter::Mentions => tr!("Mentions"),
        RoomFilter::Invites => tr!("Invites"),
        RoomFilter::Favourites => tr!("Favourites"),
        RoomFilter::LowPriority => tr!("Low priority"),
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
        .child(text(filter_label(filter)).font(font::BODY_SM_MEDIUM).color(color))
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
