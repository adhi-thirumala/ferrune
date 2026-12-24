//! The room's right panel, as Element's "Room info": name, topic and avatar, the way into
//! people, threads, pinned messages and settings, and the room settings themselves.

use std::sync::Arc;

use ferrune_core::{
    Command, Event, RoomEdit, RoomMember, ThreadSummary, UserInfo,
    vm::{NotifyMode, Pagination, RoomDetails, TimelineRow},
};
use imbl::Vector;
use rune::{Cursor, El, FileDialogOptions, Icon, ScrollSpec, TextEdit, Tx, col, el, icon, row, text};

use crate::{
    app::{RoomView, Session, State, event},
    icons,
    theme::{Theme, font},
    ui::{
        create_room, members, navigate, settings::toggle, threads, time, url_preview,
        widgets::{Kind, avatar, button, field, icon_button},
    },
};

/// Width of the right panel, as in Element.
pub const PANEL_W: f32 = 360.0;

/// What the right panel shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Panel {
    #[default]
    Closed,
    Info,
    Members,
    /// A member's user info, by user ID.
    User(Arc<str>),
    Settings,
    Pinned,
    Threads,
    Thread,
    Files,
    Search,
}

/// The right panel's state for the open room.
#[derive(Default)]
pub struct RightPanel {
    pub open: Panel,
    /// The thread opened from a summary or the thread list.
    pub thread: Option<Box<RoomView>>,
    pub threads: Vector<Arc<ThreadSummary>>,
    pub threads_version: u64,
    pub threads_pagination: Pagination,
    pub threads_requested: bool,
    pub pinned: Vector<Arc<TimelineRow>>,
    pub pinned_version: u64,
    pinned_requested: bool,
    /// The pin the banner shows, counted from the newest.
    pub banner_pin: usize,
    pub members: Option<Arc<[RoomMember]>>,
    /// Indices into `members` matching `member_search`.
    pub matches: Vec<u32>,
    pub members_version: u64,
    pub member_search: TextEdit,
    pub user: Option<UserInfo>,
    /// The settings panel's name and topic fields.
    pub name: TextEdit,
    pub topic: TextEdit,
}

pub fn apply(s: &mut State, event: Event) {
    let Some(room) = s.room_mut() else { return };
    let right = &mut room.right;
    match event {
        Event::PinnedTimeline { room: id, diffs } if id == room.id => {
            diffs.into_iter().for_each(|diff| diff.apply(&mut right.pinned));
            right.pinned_version += 1;
        }
        Event::RoomMembers { room: id, members } if id == room.id => {
            right.members = Some(members);
            members::refilter(right);
        }
        Event::UserInfo(info) if info.room == room.id && right.open == Panel::User(info.user_id.clone()) => {
            right.user = Some(info);
        }
        _ => {}
    }
}

/// Switches the right panel, loading what the new panel shows the first time it opens.
pub fn show(s: &mut State, panel: Panel) {
    let Some(room) = s.room_mut() else { return };
    let (id, is_space) = (room.id.clone(), room.details.as_ref().is_some_and(|details| details.is_space));
    let right = &mut room.right;
    let closing = matches!(panel, Panel::Closed);
    let mut commands = Vec::new();
    match &panel {
        Panel::Closed => {
            if right.thread.take().is_some() {
                commands.push(Command::CloseThread);
            }
        }
        Panel::Members if right.members.is_none() => commands.push(Command::LoadMembers),
        Panel::Pinned if !right.pinned_requested => {
            right.pinned_requested = true;
            commands.push(Command::LoadPinned);
        }
        Panel::Files => commands.push(Command::History(ferrune_core::HistoryRequest::OpenFiles(room.id.clone()))),
        Panel::User(user) => {
            right.user = None;
            commands.push(Command::LoadUser(user.clone()));
        }
        Panel::Settings => {
            if let Some(details) = &room.details {
                right.name = TextEdit::new(details.name.as_ref());
                right.topic = TextEdit::new(details.topic.as_deref().unwrap_or_default());
            }
        }
        _ => {}
    }
    room.right.open = panel;
    // A space is opened as the engine's room only to serve its panels; closing the panel
    // returns to its home with no room open.
    if closing && is_space && s.session().is_some_and(|session| session.space.as_deref() == Some(&*id)) {
        commands.push(Command::CloseRoom);
        if let Some(session) = s.session_mut() {
            session.room = None;
            session.selected = None;
        }
    }
    for command in commands {
        s.send(command);
    }
}

/// A panel's title bar: an optional back arrow, the title and a close button.
pub fn panel_header(t: &Theme, title: &str, back: Option<Panel>) -> El {
    let mut bar = row().key("right-panel-header").h(64.0).px(12.0).gap(8.0).center_y().border_sides([0.0, 0.0, 1.0, 0.0], t.separator);
    if let Some(back) = back {
        bar = bar.child(icon_button(t, "right-panel-back", &icons::ARROW_LEFT, "Back", 32.0).on_press(move |s: &mut State| show(s, back.clone())));
    } else {
        bar = bar.pl(20.0);
    }
    bar.child(text(title).role("heading").font(font::HEADING_SM).color(t.text_primary).grow(1.0).shrink().truncate())
        .child(icon_button(t, "right-panel-close", &icons::CLOSE, "Close", 32.0).on_press(|s: &mut State| show(s, Panel::Closed)))
}

/// The panel beside the open room, if one is open.
pub fn panel(s: &State, session: &Session, t: &Theme) -> Option<El> {
    let room = session.room.as_ref()?;
    let details = room.details.as_ref()?;
    let body = match &room.right.open {
        Panel::Closed => return None,
        Panel::Info => info(s, t, details),
        Panel::Members => members::list_panel(t, room, details),
        Panel::User(_) => members::user_panel(s, t, room, details),
        Panel::Settings => settings(s, t, room, details),
        Panel::Pinned => pinned(s, t, room, details),
        Panel::Files => super::history::panel(s, session, t),
        Panel::Search => super::search::panel(s, session, t),
        Panel::Threads => threads::list_panel(room, t),
        Panel::Thread => match &room.right.thread {
            Some(thread) => threads::thread_panel(s, session, room, thread, t),
            None => threads::list_panel(room, t),
        },
    };
    Some(
        col()
            .key("right-panel")
            .role("complementary")
            .w(PANEL_W)
            .h_full()
            .min_h(0.0)
            .fill(t.bg_canvas)
            .border_sides([0.0, 0.0, 0.0, 1.0], t.separator)
            .child(body),
    )
}

/// The room header's "Room info" button.
pub fn header_button(t: &Theme, room: &RoomView) -> El {
    let open = !matches!(room.right.open, Panel::Closed | Panel::Threads | Panel::Thread | Panel::Search);
    let mut b = icon_button(t, "room-info", &icons::INFO, "Room info", 32.0).a11y_selected(open).on_press(move |s: &mut State| {
        show(s, if open { Panel::Closed } else { Panel::Info });
    });
    if open {
        b = b.fill(t.bg_tertiary_selected);
    }
    b
}

/// One navigation row of the info panel.
fn entry(t: &Theme, key: &str, glyph: &'static Icon, label: &str, detail: Option<String>, critical: bool) -> El {
    let color = if critical { t.text_critical } else { t.text_primary };
    let mut line = row()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(48.0)
        .px(16.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .hover_fill(if critical { t.bg_critical_subtle } else { t.bg_tertiary_hovered })
        .child(icon(glyph, 22.0).color(if critical { t.icon_critical } else { t.icon_secondary }))
        .child(text(label).font(font::BODY_MD_MEDIUM).color(color).grow(1.0).shrink().truncate());
    if let Some(detail) = detail {
        line = line.child(text(detail).font(font::BODY_SM).color(t.text_secondary));
    }
    if !critical {
        line = line.child(icon(&icons::CHEVRON_RIGHT, 18.0).color(t.icon_tertiary));
    }
    line
}

fn badge_line(t: &Theme, glyph: &'static Icon, label: &str) -> El {
    row()
        .gap(4.0)
        .px(8.0)
        .py(2.0)
        .center_y()
        .radius(10.0)
        .fill(t.bg_subtle_secondary)
        .child(icon(glyph, 14.0).color(t.icon_secondary))
        .child(text(label).font(font::BODY_SM_MEDIUM).color(t.text_secondary))
}

fn info(s: &State, t: &Theme, details: &RoomDetails) -> El {
    let address = details.alias.as_deref().unwrap_or(&details.id);
    let mut badges = row().gap(8.0).center();
    if details.encrypted {
        badges = badges.child(badge_line(t, &icons::LOCK_SOLID, "Encrypted"));
    }
    badges = badges.child(if details.public { badge_line(t, &icons::PUBLIC, "Public room") } else { badge_line(t, &icons::LOCK, "Invite only") });
    let mut summary = col()
        .px(24.0)
        .py(24.0)
        .gap(8.0)
        .center_y()
        .child(avatar(s, t, &details.id, &details.name, details.avatar.as_ref(), 88.0))
        .child(text(details.name.as_ref()).font(font::HEADING_MD).color(t.text_primary).align(rune::Align::Center).wrap())
        .child(text(address).font(font::BODY_SM).color(t.text_secondary).align(rune::Align::Center).wrap())
        .child(badges);
    if let Some(topic) = details.topic.as_deref().filter(|topic| !topic.is_empty()) {
        summary = summary.child(text(topic).font(font::BODY_MD).color(t.text_secondary).align(rune::Align::Center).wrap().pt(4.0));
    }

    let favourite = details.favourite;
    let room_id = details.id.clone();
    let mut entries = col().px(8.0).gap(2.0).child(toggle(t, "room-info-favourite", "Favourite", None, favourite, true, |s, on, _| {
        if let Some(room) = s.session().and_then(|s| s.room.as_ref()) {
            s.send(Command::SetFavourite { room: room.id.clone(), favourite: on });
        }
    }).px(16.0));
    if details.perms.invite {
        entries = entries.child(entry(t, "room-info-invite", &icons::USER_ADD, "Invite", None, false).on_press(create_room::open_invite));
    }
    entries = entries
        .child(entry(t, "room-info-people", &icons::USER_PROFILE, "People", Some(details.joined_members.to_string()), false).on_press(|s: &mut State| show(s, Panel::Members)))
        .child(entry(t, "room-info-threads", &icons::THREADS, "Threads", None, false).on_press(threads::open_list))
        .child(
            entry(t, "room-info-pinned", &icons::PIN, "Pinned messages", Some(details.pinned.len().to_string()), false)
                .on_press(|s: &mut State| show(s, Panel::Pinned)),
        )
        .child(entry(t, "room-info-files", &icons::FILES, "Files", None, false).on_press(|s: &mut State| show(s, Panel::Files)))
        .child(entry(t, "room-info-export", &icons::EXPORT_ARCHIVE, "Export chat", None, false).on_press(super::history::open_export))
        .child(entry(t, "room-info-settings", &icons::SETTINGS, "Settings", None, false).on_press(|s: &mut State| show(s, Panel::Settings)))
        .child(entry(t, "room-info-copy-link", &icons::LINK, "Copy link", None, false).on_press({
            let link = match &details.alias {
                Some(alias) => <&ruma::RoomAliasId>::try_from(&**alias).map(|a| a.matrix_to_uri().to_string()),
                None => <&ruma::RoomId>::try_from(&*details.id).map(|id| id.matrix_to_uri().to_string()),
            }
            .unwrap_or_default();
            move |s: &mut State, tx: &mut Tx| {
                tx.copy(link.clone());
                s.toast("Link copied", false);
            }
        }))
        .child(el().h(1.0).mx(16.0).my(8.0).fill(t.separator))
        .child(
            entry(t, "room-info-report", &icons::WARNING, "Report room", None, true)
                .on_press(|s: &mut State| super::message_menu::open_report_room(s)),
        )
        .child({
            let (name, is_space) = (details.name.clone(), details.is_space);
            entry(t, "room-info-leave", &icons::LEAVE, if is_space { "Leave space" } else { "Leave room" }, None, true).on_press(
                move |s: &mut State| {
                    if is_space {
                        super::spaces::open_leave(s, room_id.clone(), name.clone());
                    } else {
                        s.send(Command::LeaveRoom(room_id.clone()));
                    }
                },
            )
        });
    col()
        .w_full()
        .h_full()
        .child(panel_header(t, "Room info", None))
        .child(col().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).pb(16.0).child(summary).child(entries))
}

fn section(t: &Theme, title: &str) -> El {
    text(title).role("heading").font(font::BODY_SM_SEMI).color(t.text_secondary).px(16.0).pt(16.0).pb(4.0)
}

fn settings(s: &State, t: &Theme, room: &RoomView, details: &RoomDetails) -> El {
    let right = &room.right;
    let mut body = col().w_full().px(8.0).pb(24.0).gap(4.0);

    if details.perms.edit_details {
        let changed = right.name.text.trim() != &*details.name || right.topic.text.trim() != details.topic.as_deref().unwrap_or_default();
        let can_save = changed && !right.name.text.trim().is_empty();
        let save = if can_save {
            button(t, "room-settings-save", "Save", Kind::Primary, false).on_press(|s: &mut State| {
                let Some(room) = s.room_mut() else { return };
                let Some(details) = &room.details else { return };
                let (name, topic) = (room.right.name.text.trim().to_owned(), room.right.topic.text.trim().to_owned());
                let mut edits = Vec::new();
                if name != *details.name {
                    edits.push(RoomEdit::Name(name));
                }
                if topic != details.topic.as_deref().unwrap_or_default() {
                    edits.push(RoomEdit::Topic(topic));
                }
                for edit in edits {
                    s.send(Command::EditRoom(edit));
                }
            })
        } else {
            crate::ui::widgets::button_disabled(t, "room-settings-save", "Save", false)
        };
        let mut picture = row()
            .gap(16.0)
            .center_y()
            .child(avatar(s, t, &details.id, &details.name, details.avatar.as_ref(), 64.0))
            .child(button(t, "room-settings-avatar", "Upload", Kind::Secondary, false).on_press(|_: &mut State, tx: &mut Tx| {
                let options = FileDialogOptions { title: "Choose a room picture".into(), ..FileDialogOptions::default() }
                    .filter("Images", &["png", "jpg", "jpeg", "gif", "webp"]);
                tx.open_file(options, |s: &mut State, result, _: &mut Tx| match result {
                    Ok(Some(path)) => s.send(Command::EditRoom(RoomEdit::Avatar(path))),
                    Ok(None) => {}
                    Err(err) => s.toast(format!("Couldn't open the file chooser: {err}"), true),
                });
            }));
        if details.avatar.is_some() {
            picture = picture.child(
                button(t, "room-settings-avatar-remove", "Remove", Kind::Tertiary, false)
                    .on_press(|s: &mut State| s.send(Command::EditRoom(RoomEdit::RemoveAvatar))),
            );
        }
        body = body.child(section(t, "General")).child(
            col()
                .px(16.0)
                .gap(12.0)
                .child(picture)
                .child(
                    col().gap(6.0).child(text("Room name").font(font::BODY_SM_MEDIUM).color(t.text_primary)).child(
                        field(t, "room-settings-name", &right.name, "Room name", font::BODY_MD)
                            .on_edit_opt(|s: &mut State| s.room_mut().map(|r| &mut r.right.name)),
                    ),
                )
                .child(
                    col().gap(6.0).child(text("Topic").font(font::BODY_SM_MEDIUM).color(t.text_primary)).child(
                        field(t, "room-settings-topic", &right.topic, "Topic", font::BODY_MD)
                            .on_edit_opt(|s: &mut State| s.room_mut().map(|r| &mut r.right.topic)),
                    ),
                )
                .child(row().justify_end().child(save)),
        );
    }

    body = body.child(section(t, "Notifications")).children(
        [
            (NotifyMode::Default, "Match default setting"),
            (NotifyMode::AllMessages, "All messages"),
            (NotifyMode::MentionsAndKeywords, "Mentions and keywords"),
            (NotifyMode::Mute, "Off"),
        ]
        .into_iter()
        .map(|(mode, label)| {
            let selected = details.notify == mode;
            let mut line = row()
                .key(format!("room-notify-{mode:?}"))
                .role("radio")
                .label(label)
                .checked(selected)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .h(40.0)
                .px(16.0)
                .gap(12.0)
                .center_y()
                .radius(8.0)
                .hover_fill(t.bg_tertiary_hovered)
                .child(text(label).font(font::BODY_MD).color(t.text_primary).grow(1.0));
            if selected {
                line = line.child(icon(&icons::CHECK, 20.0).color(t.icon_accent));
            }
            line.on_press(move |s: &mut State| {
                if let Some(room) = s.session().and_then(|s| s.room.as_ref()) {
                    s.send(Command::SetNotifyMode { room: room.id.clone(), mode });
                }
            })
        }),
    );

    body = body.child(section(t, "Room list")).child(
        col()
            .px(16.0)
            .child(toggle(t, "room-settings-favourite", "Favourite", None, details.favourite, true, |s, on, _| {
                if let Some(room) = s.session().and_then(|s| s.room.as_ref()) {
                    s.send(Command::SetFavourite { room: room.id.clone(), favourite: on });
                }
            }))
            .child(toggle(
                t,
                "room-settings-low-priority",
                "Low priority",
                Some("Show this room at the bottom of the list, under the Low priority filter."),
                details.low_priority,
                true,
                |s, on, _| {
                    if let Some(room) = s.session().and_then(|s| s.room.as_ref()) {
                        s.send(Command::SetLowPriority { room: room.id.clone(), low_priority: on });
                    }
                },
            )),
    );
    body = body
        .child(section(t, "Link previews"))
        .child(col().px(16.0).child(url_preview::room_toggle(s, t, room, details)));

    col()
        .w_full()
        .h_full()
        .child(panel_header(t, "Settings", Some(Panel::Info)))
        .child(col().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

fn pinned(s: &State, t: &Theme, room: &RoomView, details: &RoomDetails) -> El {
    let rows: Vec<El> = room
        .right
        .pinned
        .iter()
        .filter_map(|row| event(row))
        .map(|pin| {
            let mut card = row()
                .key(format!("pinned-{}", pin.id))
                .role("listitem")
                .label(format!("{}: {}", pin.sender_name, pin.content.summary()))
                .mx(8.0)
                .px(12.0)
                .py(10.0)
                .gap(12.0)
                .items_start()
                .radius(12.0)
                .hover_fill(t.bg_tertiary_hovered)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .child(avatar(s, t, &pin.sender, &pin.sender_name, pin.sender_avatar.as_ref(), 32.0))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .gap(2.0)
                        .child(
                            row()
                                .gap(8.0)
                                .child(text(pin.sender_name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).grow(1.0).shrink().truncate())
                                .child(text(time::list(pin.ts)).font(font::BODY_XS).color(t.text_secondary)),
                        )
                        .child(text(pin.content.summary().to_string()).font(font::BODY_MD).color(t.text_primary).wrap()),
                );
            if let Some(event_id) = pin.event_id.clone() {
                let room = room.id.clone();
                card = card.on_press(move |s: &mut State, tx: &mut Tx| navigate::to_event(s, room.clone(), event_id.clone(), tx));
            }
            if details.perms.pin
                && let Some(event_id) = pin.event_id.clone()
            {
                card = card.child(
                    icon_button(t, &format!("unpin-{}", pin.id), &icons::UNPIN, "Unpin", 28.0)
                        .on_press(move |s: &mut State| s.send(Command::Pin { event: event_id.clone(), pinned: false })),
                );
            }
            card
        })
        .collect();
    let body = if rows.is_empty() {
        let message = if details.pinned.is_empty() { "No pinned messages. Pin important messages from their action bar." } else { "Loading pinned messages…" };
        col().grow(1.0).center().padding(24.0).child(text(message).font(font::BODY_MD).color(t.text_secondary).wrap().align(rune::Align::Center))
    } else {
        col().key("pinned-list").role("list").label("Pinned messages").w_full().grow(1.0).min_h(0.0).py(8.0).gap(4.0).scroll(ScrollSpec::default()).children(rows)
    };
    col().w_full().h_full().child(panel_header(t, "Pinned messages", Some(Panel::Info))).child(body)
}

/// Element's banner under the room header: pressing it goes to the pinned message it names, then
/// names the one pinned before, so pressing again walks through them.
pub fn pinned_banner(t: &Theme, room: &RoomView) -> Option<El> {
    let count = room.details.as_ref()?.pinned.len();
    if count == 0 {
        return None;
    }
    let loaded = room.right.pinned.iter().filter(|row| event(row).is_some()).count();
    let shown = if room.right.banner_pin < loaded { room.right.banner_pin } else { 0 };
    let pin = room.right.pinned.iter().rev().filter_map(|row| event(row)).nth(shown);
    let title = match (count, pin) {
        (1, _) => "Pinned message".to_owned(),
        (_, Some(_)) => format!("Pinned message {} of {loaded}", loaded - shown),
        (_, None) => format!("{count} pinned messages"),
    };
    let target = pin.and_then(|pin| Some((room.id.clone(), pin.event_id.clone()?)));
    let line = match pin {
        Some(pin) => format!("{}: {}", pin.sender_name, pin.content.summary()),
        None => format!("{count} pinned {}", if count == 1 { "message" } else { "messages" }),
    };
    Some(
        row()
            .key("pinned-banner")
            .role("button")
            .label(if pin.is_some() { format!("Go to pinned message by {line}") } else { "Pinned messages".to_owned() })
            .focusable(true)
            .cursor(Cursor::Pointer)
            .h(48.0)
            .px(16.0)
            .gap(12.0)
            .center_y()
            .fill(t.bg_canvas)
            .hover_fill(t.bg_subtle_secondary)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
            .child(icon(&icons::PIN, 18.0).color(t.icon_secondary))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .child(text(title).font(font::BODY_SM_SEMI).color(t.text_accent))
                    .child(text(line).font(font::BODY_SM).color(t.text_secondary).truncate()),
            )
            .child(button(t, "pinned-view-all", "View all", Kind::Tertiary, false).on_press(|s: &mut State| show(s, Panel::Pinned)))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let Some((id, event)) = target.clone() else { return show(s, Panel::Pinned) };
                if let Some(room) = s.room_mut() {
                    room.right.banner_pin = (shown + 1) % loaded;
                }
                navigate::to_event(s, id, event, tx);
            }),
    )
}

/// Asks for the pinned messages the banner shows once the room has some.
pub fn want_pins(s: &mut State) {
    let Some(room) = s.room_mut() else { return };
    let has_pins = room.details.as_ref().is_some_and(|d| !d.pinned.is_empty());
    if has_pins && !room.right.pinned_requested {
        room.right.pinned_requested = true;
        s.send(Command::LoadPinned);
    }
}
