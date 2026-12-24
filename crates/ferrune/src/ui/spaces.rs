//! Spaces: the joined spaces in the space bar, the selected space's home with its rooms and
//! subspaces, and managing a space's children, membership and leaving.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use ferrune_core::{
    Command, Event, JoinRule, SpaceAddState, SpaceCandidate, SpaceChild, SpaceHome, SpaceLeaveRoom, SpaceParent,
    SpaceRequest, SpaceSummary, SpaceUpdate,
    vm::MediaRef,
};
use ferrune_l10n::{tr, trn};
use rune::{Color, Cursor, El, ScrollSpec, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{Checkbox, Dialog, Menu, MenuItem, Placement};

use crate::{
    app::{RoomView, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        create_room, knocks, room_info, room_settings,
        widgets::{Kind, avatar, badge, button, button_disabled, dot, field, icon_button},
    },
};

/// The space management state kept on the UI side for the signed-in session.
#[derive(Default)]
pub struct SpacesState {
    /// The space home's manage mode: children get remove checkboxes, suggested toggles and
    /// reorder buttons.
    pub manage: bool,
    /// Children selected for removal in manage mode.
    pub selected: HashSet<Arc<str>>,
    /// The "Add existing rooms" dialog.
    pub add: Option<AddDialog>,
    /// The leave space dialog.
    pub leave: Option<LeaveDialog>,
    /// The space bar context menu's space.
    pub menu: Option<Arc<str>>,
    /// The "Add to space…" dialog opened from a room's context menu.
    pub add_to_space: Option<AddToSpaceDialog>,
    /// The "Remove from space" dialog opened from a room's context menu.
    pub remove_from_space: Option<RemoveFromSpaceDialog>,
}

/// Lists joined rooms and spaces that can be added to a space, with per-room progress.
pub struct AddDialog {
    pub space: Arc<str>,
    pub space_name: Arc<str>,
    pub query: TextEdit,
    /// `None` while the engine looks them up.
    pub candidates: Option<Box<[SpaceCandidate]>>,
    pub selected: HashSet<Arc<str>>,
    pub progress: HashMap<Arc<str>, SpaceAddState>,
    pub busy: bool,
}

/// Which rooms to leave with a space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaveChoice {
    All,
    SpaceOnly,
    Some,
}

/// Offers leaving a space together with none, all or some of its rooms.
pub struct LeaveDialog {
    pub space: Arc<str>,
    pub space_name: Arc<str>,
    pub rooms: Box<[SpaceLeaveRoom]>,
    pub choice: LeaveChoice,
    pub selected: HashSet<Arc<str>>,
    pub loading: bool,
    pub busy: bool,
}

/// Adds a room to any of the joined spaces.
pub struct AddToSpaceDialog {
    pub room: Arc<str>,
    pub room_name: Arc<str>,
    pub selected: HashSet<Arc<str>>,
}

/// Removes a room from the spaces that list it.
pub struct RemoveFromSpaceDialog {
    pub room: Arc<str>,
    pub room_name: Arc<str>,
    /// `None` while the engine looks them up.
    pub spaces: Option<Box<[SpaceParent]>>,
    pub selected: HashSet<Arc<str>>,
    pub busy: bool,
}

pub fn apply(s: &mut State, event: Event) {
    let Some(session) = s.session_mut() else { return };
    match event {
        Event::Spaces(spaces) => {
            let gone = session.space.as_ref().is_some_and(|id| !spaces.iter().any(|space| space.id == *id));
            session.spaces = spaces;
            if gone {
                select(s, None);
            }
        }
        Event::SpaceHome(home) => {
            let state = &mut session.features.spaces;
            if let Some(home) = &home {
                state.selected.retain(|id| home.children.iter().any(|child| child.id == *id));
                if let Some(add) = &mut state.add
                    && add.space == home.id
                {
                    add.selected.retain(|id| !home.children.iter().any(|child| child.id == *id));
                }
            } else {
                state.manage = false;
                state.selected.clear();
            }
            session.space_home = home;
        }
        Event::Space(update) => apply_update(session, update),
        _ => {}
    }
}

fn apply_update(session: &mut Session, update: SpaceUpdate) {
    let state = &mut session.features.spaces;
    match update {
        SpaceUpdate::Candidates { space, candidates } => {
            if let Some(add) = &mut state.add
                && add.space == space
            {
                add.candidates = Some(candidates);
            }
        }
        SpaceUpdate::Parents { room, spaces } => {
            if let Some(dialog) = &mut state.remove_from_space
                && dialog.room == room
            {
                dialog.spaces = Some(spaces);
            }
        }
        SpaceUpdate::AddProgress { space, child, state: progress } => {
            if let Some(add) = &mut state.add
                && add.space == space
            {
                if matches!(progress, SpaceAddState::Added) {
                    add.selected.remove(&child);
                }
                add.progress.insert(child, progress);
                add.busy = add.progress.values().any(|progress| matches!(progress, SpaceAddState::Adding));
            }
        }
        SpaceUpdate::LeavePrepared(leave) => match leave {
            Some(leave) => {
                if let Some(dialog) = &mut state.leave
                    && dialog.space == leave.space
                {
                    dialog.rooms = leave.rooms;
                    dialog.loading = false;
                }
            }
            None => state.leave = None,
        },
    }
}

/// Narrows the room list to `space` and shows its home, or goes back to all rooms.
pub fn select(s: &mut State, space: Option<Arc<str>>) {
    let Some(session) = s.session_mut() else { return };
    if session.space == space {
        return;
    }
    session.space = space.clone();
    session.space_home = None;
    let state = &mut session.features.spaces;
    state.manage = false;
    state.selected.clear();
    state.add = None;
    state.leave = None;
    state.add_to_space = None;
    state.remove_from_space = None;
    if space.is_some() && session.room.take().is_some() {
        session.selected = None;
        s.send(Command::CloseRoom);
    }
    s.send(Command::SelectSpace(space));
}

/// A space's square avatar, as Element draws them.
fn space_avatar(s: &State, t: &Theme, id: &str, name: &str, media: Option<&MediaRef>, size: f32) -> El {
    let radius = (size / 4.0).round();
    avatar(s, t, id, name, media, size).radius(radius).clip_rounded(radius)
}

/// The space bar's buttons: Home, then every top-level space with its unread state.
pub fn bar(s: &State, session: &Session, t: &Theme) -> El {
    let button = |key: String, label: &str, selected: bool, content: El| {
        el().key(key)
            .role("tab")
            .label(label)
            .help(label)
            .a11y_selected(selected)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .size(48.0, 48.0)
            .radius(14.0)
            .center()
            .fill(if selected { t.bg_tertiary_selected } else { Color::TRANSPARENT })
            .hover_fill(if selected { t.bg_tertiary_selected } else { t.bg_tertiary_hovered })
            .child(content)
    };
    let home = button("space-home".into(), tr!("Home"), session.space.is_none(), icon(&icons::HOME_SOLID, 24.0).color(t.icon_primary))
        .on_press(|s: &mut State| select(s, None));
    let spaces = session.spaces.iter().filter(|space| space.level == 0).map(|space| {
        let mut content = el().child(space_avatar(s, t, &space.id, &space.name, space.avatar.as_ref(), 36.0));
        if space.mentions > 0 {
            content = content.child(badge(t, space.mentions, true).absolute(22.0, -6.0));
        } else if space.unread > 0 {
            content = content.child(dot(t.icon_primary).absolute(32.0, -2.0));
        }
        let id = space.id.clone();
        let menu_id = space.id.clone();
        button(format!("space-{}", space.id), &space.name, session.space.as_deref() == Some(&*space.id), content)
            .on_press(move |s: &mut State| select(s, Some(id.clone())))
            .on_secondary_press(move |s: &mut State, _, _: &mut Tx| {
                if let Some(session) = s.session_mut() {
                    session.features.spaces.menu = Some(menu_id.clone());
                }
            })
    });
    col()
        .key("space-list")
        .role("tablist")
        .label(tr!("Spaces"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .center_y()
        .scroll(ScrollSpec::default())
        .child(home)
        .children(spaces)
}

/// The selected space's name for the room list header.
pub fn title(session: &Session) -> Option<&str> {
    let id = session.space.as_deref()?;
    session.spaces.iter().find(|space| *space.id == *id).map(|space| &*space.name)
}

/// Opens the members panel for a space without showing it as a chat room: the space is opened
/// as the engine's room so the existing member list and moderation work unchanged, while the
/// space home stays on screen.
pub fn open_members(s: &mut State, space: Arc<str>) {
    let Some(session) = s.session_mut() else { return };
    if session.room.as_ref().is_none_or(|room| room.id != space) {
        session.selected = Some(space.clone());
        session.room = Some(RoomView::new(space.clone(), false));
        s.send(Command::OpenRoom(space));
    }
    room_info::show(s, room_info::Panel::Members);
}

/// Opens the dialog listing rooms that can be added to `space`.
pub fn open_add(s: &mut State, space: Arc<str>, space_name: Arc<str>) {
    if let Some(session) = s.session_mut() {
        session.features.spaces.add = Some(AddDialog {
            space: space.clone(),
            space_name,
            query: TextEdit::default(),
            candidates: None,
            selected: HashSet::new(),
            progress: HashMap::new(),
            busy: false,
        });
    }
    s.send(Command::Space(SpaceRequest::LoadCandidates { space }));
}

/// Opens the leave dialog for `space` and asks the engine which rooms would be left.
pub fn open_leave(s: &mut State, space: Arc<str>, space_name: Arc<str>) {
    if let Some(session) = s.session_mut() {
        session.features.spaces.leave = Some(LeaveDialog {
            space: space.clone(),
            space_name,
            rooms: Box::new([]),
            choice: LeaveChoice::All,
            selected: HashSet::new(),
            loading: true,
            busy: false,
        });
    }
    s.send(Command::Space(SpaceRequest::PrepareLeave { space }));
}

/// Opens the "Add to space…" dialog for a room.
pub fn open_add_to_space(s: &mut State, room: Arc<str>, room_name: Arc<str>) {
    if let Some(session) = s.session_mut() {
        session.features.spaces.add_to_space = Some(AddToSpaceDialog { room, room_name, selected: HashSet::new() });
    }
}

/// Opens the "Remove from space" dialog for a room and asks the engine which spaces list it.
pub fn open_remove_from_space(s: &mut State, room: Arc<str>, room_name: Arc<str>) {
    if let Some(session) = s.session_mut() {
        session.features.spaces.remove_from_space = Some(RemoveFromSpaceDialog {
            room: room.clone(),
            room_name,
            spaces: None,
            selected: HashSet::new(),
            busy: false,
        });
    }
    s.send(Command::Space(SpaceRequest::Parents { room }));
}

fn close_space_menu(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.features.spaces.menu = None;
    }
}

/// The space home: its name, topic, member count and management buttons, then its rooms.
pub fn home(s: &State, session: &Session, home: &SpaceHome, t: &Theme) -> El {
    let parent = home.id.clone();
    let parent_name = home.name.clone();
    let mut header = col()
        .gap(12.0)
        .child(
            row()
                .gap(16.0)
                .center_y()
                .child(space_avatar(s, t, &home.id, &home.name, home.avatar.as_ref(), 64.0))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .gap(4.0)
                        .child(text(home.name.as_ref()).font(font::HEADING_LG).color(t.text_primary).wrap())
                        .child(
                            row()
                                .gap(6.0)
                                .center_y()
                                .child(icon(&icons::GROUP, 16.0).color(t.icon_secondary))
                                .child(text(members(home.members)).font(font::BODY_MD).color(t.text_secondary)),
                        ),
                ),
        );
    if let Some(topic) = &home.topic {
        header = header.child(text(topic.as_ref()).font(font::BODY_MD).color(t.text_secondary).wrap());
    }

    let manage = session.features.spaces.manage;
    let mut actions = row().gap(8.0).flex_wrap();
    if home.can_add_children {
        actions = actions
            .child({
                let (id, name) = (parent.clone(), parent_name.clone());
                button(t, "space-add-existing", tr!("Add existing rooms"), Kind::Secondary, false)
                    .on_press(move |s: &mut State| open_add(s, id.clone(), name.clone()))
            })
            .child({
                let id = parent.clone();
                button(t, "space-create-room", tr!("Create room"), Kind::Secondary, false)
                    .on_press(move |s: &mut State| create_room::open_create(s, Some(id.clone())))
            })
            .child({
                let id = parent.clone();
                button(t, "space-create-subspace", tr!("Create subspace"), Kind::Secondary, false)
                    .on_press(move |s: &mut State| create_room::open_create_space(s, Some(id.clone())))
            })
            .child(
                button(t, "space-manage", if manage { tr!("Done") } else { tr!("Manage rooms") }, Kind::Secondary, false)
                    .on_press(|s: &mut State| {
                        if let Some(state) = s.session_mut().map(|session| &mut session.features.spaces) {
                            state.manage = !state.manage;
                            state.selected.clear();
                        }
                    }),
            );
    }
    if home.can_invite {
        actions = actions.child({
            let id = parent.clone();
            button(t, "space-invite", tr!("Invite"), Kind::Secondary, false)
                .on_press(move |s: &mut State| create_room::open_invite_room(s, id.clone()))
        });
    }
    actions = actions
        .child({
            let id = parent.clone();
            button(t, "space-members", tr!("Members"), Kind::Secondary, false)
                .on_press(move |s: &mut State| open_members(s, id.clone()))
        })
        .child({
            let id = parent.clone();
            button(t, "space-settings", tr!("Settings"), Kind::Secondary, false)
                .on_press(move |s: &mut State| room_settings::open(s, id.clone()))
        })
        .child({
            let (id, name) = (parent.clone(), parent_name.clone());
            button(t, "space-leave", tr!("Leave space"), Kind::Secondary, false)
                .on_press(move |s: &mut State| open_leave(s, id.clone(), name.clone()))
        });
    header = header.child(actions);

    if manage && home.can_add_children {
        let count = session.features.spaces.selected.len();
        let remove = if count > 0 {
            let id = parent.clone();
            button(t, "space-manage-remove", &trn!("Remove {n} from space", "Remove {n} from space", count), Kind::Destructive, false)
                .on_press(move |s: &mut State| remove_selected(s, id.clone()))
        } else {
            button_disabled(t, "space-manage-remove", tr!("Remove from space"), false)
        };
        header = header.child(
            row()
                .gap(12.0)
                .center_y()
                .padding(12.0)
                .radius(12.0)
                .fill(t.bg_subtle_secondary)
                .child(icon(&icons::EDIT, 18.0).color(t.icon_secondary))
                .child(
                    text(tr!("Select rooms to remove them, mark them suggested, or reorder them."))
                        .font(font::BODY_SM)
                        .color(t.text_secondary)
                        .grow(1.0)
                        .shrink()
                        .wrap(),
                )
                .child(remove),
        );
    }

    let mut list = col().key("space-children").role("list").label(tr!("Rooms in this space")).gap(4.0);
    if home.children.is_empty() && !home.loading {
        list = list.child(text(tr!("This space has no rooms yet.")).font(font::BODY_MD).color(t.text_secondary).py(16.0));
    }
    list = list.children(
        home.children.iter().enumerate().map(|(index, child)| child_row(s, session, t, home, index, child)),
    );
    if home.loading {
        list = list.child(text(tr!("Loading rooms…")).role("status").font(font::BODY_SM).color(t.text_secondary).py(12.0));
    } else if !home.end_reached {
        list = list.child(
            button(t, "space-more", tr!("Show more rooms"), Kind::Tertiary, false)
                .self_start()
                .on_press(|s: &mut State| s.send(Command::PaginateSpace)),
        );
    }
    col()
        .key("space-home")
        .grow(1.0)
        .shrink()
        .h_full()
        .min_h(0.0)
        .fill(t.bg_canvas)
        .scroll(ScrollSpec::default())
        .child(
            col()
                .w_full()
                .max_w(800.0)
                .self_center()
                .px(32.0)
                .py(32.0)
                .gap(24.0)
                .child(header)
                .child(text(tr!("Rooms")).font(font::HEADING_SM).color(t.text_primary))
                .child(list),
        )
}

fn members(count: u64) -> String {
    trn!("{n} member", "{n} members", count)
}

fn remove_selected(s: &mut State, space: Arc<str>) {
    let Some(session) = s.session_mut() else { return };
    let children: Vec<Arc<str>> = session.features.spaces.selected.drain().collect();
    for child in children {
        s.send(Command::Space(SpaceRequest::RemoveChild { space: space.clone(), child }));
    }
}

fn child_row(s: &State, session: &Session, t: &Theme, home: &SpaceHome, index: usize, child: &SpaceChild) -> El {
    let manage = session.features.spaces.manage && home.can_add_children;
    let subtitle = match child.topic.as_deref().and_then(|topic| topic.lines().next()) {
        Some(topic) => trn!("{n} member · {topic}", "{n} members · {topic}", child.members, topic),
        None => members(child.members),
    };
    let mut name = row().gap(6.0).center_y().child(text(child.name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).shrink().truncate());
    if child.is_space {
        name = name.child(icon(&icons::SPACE, 14.0).color(t.icon_tertiary).help(tr!("Space")));
    }
    if child.suggested {
        name = name.child(text(tr!("Suggested")).font(font::BODY_XS).color(t.text_secondary).px(6.0).radius(4.0).fill(t.bg_subtle_secondary));
    }
    let picture = if child.is_space {
        space_avatar(s, t, &child.id, &child.name, child.avatar.as_ref(), 40.0)
    } else {
        avatar(s, t, &child.id, &child.name, child.avatar.as_ref(), 40.0)
    };
    let mut line = row()
        .key(format!("space-child-{}", child.id))
        .role("listitem")
        .label(child.name.as_ref())
        .px(12.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .radius(12.0)
        .hover_fill(t.bg_tertiary_hovered);

    if manage {
        let id = child.id.clone();
        let selected = session.features.spaces.selected.contains(&child.id);
        let checkbox = Checkbox::new(selected)
            .label(child.name.as_ref())
            .hide_label()
            .on_toggle(move |s: &mut State| {
                if let Some(state) = s.session_mut().map(|session| &mut session.features.spaces) {
                    if state.selected.contains(&id) {
                        state.selected.remove(&id);
                    } else {
                        state.selected.insert(id.clone());
                    }
                }
            })
            .build(&t.kit());
        let (space, id, suggested) = (home.id.clone(), child.id.clone(), child.suggested);
        let suggest = button(
            t,
            &format!("space-suggest-{}", child.id),
            if suggested { tr!("Unmark suggested") } else { tr!("Mark suggested") },
            Kind::Tertiary,
            false,
        )
        .on_press(move |s: &mut State| {
            s.send(Command::Space(SpaceRequest::SetSuggested {
                space: space.clone(),
                child: id.clone(),
                suggested: !suggested,
            }));
        });
        let order: Vec<Arc<str>> = home.children.iter().map(|child| child.id.clone()).collect();
        let mut controls = row().gap(4.0).center_y();
        if index > 0 {
            let mut reordered = order.clone();
            reordered.swap(index - 1, index);
            let space = home.id.clone();
            controls = controls.child(
                icon_button(t, &format!("space-up-{}", child.id), &icons::ARROW_UP, tr!("Move up"), 32.0)
                    .on_press(move |s: &mut State| {
                        s.send(Command::Space(SpaceRequest::Reorder { space: space.clone(), children: reordered.clone().into() }));
                    }),
            );
        } else {
            controls = controls.child(el().size(32.0, 32.0));
        }
        if index + 1 < order.len() {
            let mut reordered = order;
            reordered.swap(index, index + 1);
            let space = home.id.clone();
            controls = controls.child(
                icon_button(t, &format!("space-down-{}", child.id), &icons::ARROW_DOWN, tr!("Move down"), 32.0)
                    .on_press(move |s: &mut State| {
                        s.send(Command::Space(SpaceRequest::Reorder { space: space.clone(), children: reordered.clone().into() }));
                    }),
            );
        } else {
            controls = controls.child(el().size(32.0, 32.0));
        }
        return line
            .child(checkbox)
            .child(picture)
            .child(col().grow(1.0).shrink().gap(2.0).child(name).child(text(subtitle).font(font::BODY_SM).color(t.text_secondary).truncate()))
            .child(suggest)
            .child(controls);
    }

    line = line
        .child(picture)
        .child(col().grow(1.0).shrink().gap(2.0).child(name).child(text(subtitle).font(font::BODY_SM).color(t.text_secondary).truncate()));
    let id = child.id.clone();
    if child.joined {
        line = line.focusable(true).cursor(Cursor::Pointer).child(icon(&icons::CHEVRON_RIGHT, 20.0).color(t.icon_tertiary));
        if child.is_space {
            line.on_press(move |s: &mut State| select(s, Some(id.clone())))
        } else {
            line.on_press(move |s: &mut State, tx: &mut Tx| s.open_room(id.clone(), tx))
        }
    } else {
        let via = child.via.clone();
        if child.join_rule.is_knock() {
            let name = child.name.clone();
            line.child(button(t, &format!("space-ask-{}", child.id), tr!("Ask to join"), Kind::Primary, false).on_press(move |s: &mut State| {
                knocks::ask(s, id.clone(), name.clone(), via.clone())
            }))
        } else if child.join_rule == JoinRule::Invite {
            line.child(text(tr!("Invite only")).font(font::BODY_XS).color(t.text_secondary))
        } else {
            line.child(button(t, &format!("space-join-{}", child.id), tr!("Join"), Kind::Primary, false).on_press(move |s: &mut State| {
                s.send(Command::JoinByAddress { address: id.to_string(), via: via.clone() })
            }))
        }
    }
}

/// The feature's menus and dialogs, above the window.
pub fn layer(s: &State, session: &Session, t: &Theme, layer: &mut Vec<El>) {
    let state = &session.features.spaces;
    if let Some(id) = &state.menu
        && let Some(space) = session.spaces.iter().find(|space| space.id == *id)
    {
        space_menu(t, space, layer);
    }
    if let Some(add) = &state.add {
        add_dialog(s, session, t, add, layer);
    }
    if let Some(leave) = &state.leave {
        leave_dialog(s, t, leave, layer);
    }
    if let Some(dialog) = &state.add_to_space {
        add_to_space_dialog(s, session, t, dialog, layer);
    }
    if let Some(dialog) = &state.remove_from_space {
        remove_from_space_dialog(s, t, dialog, layer);
    }
}

fn space_menu(t: &Theme, space: &SpaceSummary, layer: &mut Vec<El>) {
    let item = |label: &'static str, glyph: &'static rune::Icon| {
        MenuItem::new(label).icon(glyph).on_select(close_space_menu)
    };
    let id = space.id.clone();
    let name = space.name.clone();
    let mut menu = Menu::new(format!("space-menu-{}", space.id))
        .placement(Placement::RightStart)
        .gutter(4.0)
        .min_width(200.0)
        .open(true)
        .on_close(close_space_menu)
        .label(tr!("{name} actions", name = space.name.as_ref()))
        .item({
            let id = id.clone();
            item(tr!("Space settings"), &icons::SETTINGS).on_select(move |s: &mut State| room_settings::open(s, id.clone()))
        });
    if space.can_invite {
        let id = id.clone();
        menu = menu.item(
            item(tr!("Invite"), &icons::USER_ADD).on_select(move |s: &mut State| create_room::open_invite_room(s, id.clone())),
        );
    }
    if space.can_add_children {
        let (id, name) = (id.clone(), name.clone());
        menu = menu.item(
            item(tr!("Add rooms"), &icons::PLUS).on_select(move |s: &mut State| open_add(s, id.clone(), name.clone())),
        );
    }
    menu.item({
        let id = id.clone();
        item(tr!("Mark all as read"), &icons::MARK_AS_UNREAD).on_select(move |s: &mut State| {
            s.send(Command::Space(SpaceRequest::MarkAllRead { space: id.clone() }))
        })
    })
    .separator()
    .item({
        let (id, name) = (id.clone(), name.clone());
        item(tr!("Leave space"), &icons::LEAVE)
            .danger(true)
            .on_select(move |s: &mut State| open_leave(s, id.clone(), name.clone()))
    })
    .build_overlay(&t.kit(), layer);
}

fn close_add(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.features.spaces.add = None;
    }
}

fn add_dialog(s: &State, session: &Session, t: &Theme, add: &AddDialog, layer: &mut Vec<El>) {
    let existing: HashSet<&str> = session
        .space_home
        .as_ref()
        .filter(|home| home.id == add.space)
        .map(|home| home.children.iter().map(|child| &*child.id).collect())
        .unwrap_or_default();
    let needle = add.query.text.trim().to_lowercase();
    let visible: Vec<&SpaceCandidate> = add
        .candidates
        .as_deref()
        .map(|candidates| {
            candidates
                .iter()
                .filter(|candidate| !existing.contains(&*candidate.id))
                .filter(|candidate| {
                    needle.is_empty()
                        || candidate.name.to_lowercase().contains(&needle)
                        || candidate.topic.as_deref().is_some_and(|topic| topic.to_lowercase().contains(&needle))
                })
                .collect()
        })
        .unwrap_or_default();
    let search = field(t, "space-add-search", &add.query, tr!("Search rooms"), font::BODY_MD)
        .autofocus()
        .on_edit_opt(|s: &mut State| s.session_mut()?.features.spaces.add.as_mut().map(|add| &mut add.query));
    let mut list = col()
        .key("space-add-list")
        .role("list")
        .label(tr!("Rooms you can add"))
        .gap(2.0)
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default());
    if add.candidates.is_none() {
        list = list.child(text(tr!("Loading your rooms…")).role("status").font(font::BODY_MD).color(t.text_secondary).py(12.0));
    } else if visible.is_empty() {
        let message = if needle.is_empty() {
            tr!("All your rooms and spaces are already in this space.")
        } else {
            tr!("No rooms match your search")
        };
        list = list.child(text(message).font(font::BODY_MD).color(t.text_secondary).py(12.0));
    }
    list = list.children(visible.into_iter().map(|candidate| {
        let id = candidate.id.clone();
        let selected = add.selected.contains(&candidate.id);
        let progress = add.progress.get(&candidate.id);
        let done = matches!(progress, Some(SpaceAddState::Adding | SpaceAddState::Added));
        let checkbox = Checkbox::new(selected)
            .label(candidate.name.as_ref())
            .hide_label()
            .disabled(add.busy || done)
            .on_toggle(move |s: &mut State| {
                if let Some(add) = s.session_mut().and_then(|session| session.features.spaces.add.as_mut()) {
                    if add.selected.contains(&id) {
                        add.selected.remove(&id);
                    } else {
                        add.selected.insert(id.clone());
                    }
                }
            })
            .build(&t.kit());
        let picture = if candidate.is_space {
            space_avatar(s, t, &candidate.id, &candidate.name, candidate.avatar.as_ref(), 40.0)
        } else {
            avatar(s, t, &candidate.id, &candidate.name, candidate.avatar.as_ref(), 40.0)
        };
        let detail = match candidate.topic.as_deref().and_then(|topic| topic.lines().next()) {
            Some(topic) => trn!("{n} member · {topic}", "{n} members · {topic}", candidate.members, topic),
            None => members(candidate.members),
        };
        let mut name = row()
            .gap(6.0)
            .center_y()
            .child(text(candidate.name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).shrink().truncate());
        if candidate.is_space {
            name = name.child(icon(&icons::SPACE, 14.0).color(t.icon_tertiary).help(tr!("Space")));
        }
        let mut line = row()
            .key(format!("space-add-{}", candidate.id))
            .role("listitem")
            .label(candidate.name.as_ref())
            .px(8.0)
            .py(8.0)
            .gap(12.0)
            .center_y()
            .radius(8.0)
            .hover_fill(t.bg_tertiary_hovered)
            .child(checkbox)
            .child(picture)
            .child(col().grow(1.0).shrink().gap(2.0).child(name).child(text(detail).font(font::BODY_SM).color(t.text_secondary).truncate()));
        match progress {
            Some(SpaceAddState::Adding) => {
                line = line.child(text(tr!("Adding…")).role("status").font(font::BODY_SM).color(t.text_secondary));
            }
            Some(SpaceAddState::Added) => {
                line = line.child(text(tr!("Added")).role("status").font(font::BODY_SM_SEMI).color(t.text_success));
            }
            Some(SpaceAddState::Failed(err)) => {
                line = line.child(text(err.as_str()).role("alert").font(font::BODY_SM).color(t.text_critical).max_w(180.0).wrap());
            }
            None => {}
        }
        line
    }));
    let count = add.selected.len();
    let submit = if count > 0 && !add.busy {
        button(t, "space-add-submit", &trn!("Add {n}", "Add {n}", count), Kind::Primary, true).on_press(submit_add)
    } else {
        button_disabled(t, "space-add-submit", if add.busy { tr!("Adding…") } else { tr!("Add") }, true)
    };
    Dialog::new("space-add", tr!("Add rooms to {space}", space = add.space_name.as_ref()))
        .open(true)
        .body_padded(true)
        .width(560.0)
        .fit()
        .on_close(close_add)
        .child(
            col()
                .gap(12.0)
                .h(480.0)
                .child(search)
                .child(list)
                .child(
                    row()
                        .gap(12.0)
                        .justify_end()
                        .pt(8.0)
                        .child(button(t, "space-add-cancel", tr!("Cancel"), Kind::Secondary, true).on_press(close_add))
                        .child(submit),
                ),
        )
        .build(&t.kit(), layer);
}

fn submit_add(s: &mut State) {
    let Some(session) = s.session_mut() else { return };
    let Some(add) = session.features.spaces.add.as_mut() else { return };
    if add.busy || add.selected.is_empty() {
        return;
    }
    let space = add.space.clone();
    let children: Box<[Arc<str>]> = add.selected.iter().cloned().collect();
    add.busy = true;
    for child in children.iter() {
        add.progress.insert(child.clone(), SpaceAddState::Adding);
    }
    s.send(Command::Space(SpaceRequest::AddChildren { space, children }));
}

fn close_leave(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.features.spaces.leave = None;
    }
}

fn leave_dialog(s: &State, t: &Theme, leave: &LeaveDialog, layer: &mut Vec<El>) {
    let space_room = leave.rooms.iter().find(|room| room.id == leave.space);
    let mut body = col().gap(12.0).h(460.0);
    body = body.child(
        text(tr!("Choose which rooms to leave along with {space}.", space = leave.space_name.as_ref()))
            .font(font::BODY_MD)
            .color(t.text_secondary)
            .wrap(),
    );
    if space_room.is_some_and(|room| room.is_last_owner) {
        body = body.child(warning(t, tr!("You're the last admin of this space. Leaving it will leave it without an admin.")));
    }
    if leave.loading {
        body = body.child(text(tr!("Loading the space's rooms…")).role("status").font(font::BODY_MD).color(t.text_secondary).py(12.0));
    } else {
        let choices = [
            (LeaveChoice::All, tr!("Leave all rooms"), tr!("Leave the space and every room in it.")),
            (LeaveChoice::SpaceOnly, tr!("Leave only this space"), tr!("Leave the space but stay in its rooms.")),
            (LeaveChoice::Some, tr!("Choose rooms"), tr!("Leave the space and only the rooms you select.")),
        ];
        let selected = leave.choice;
        body = body.child(col().gap(2.0).children(choices.into_iter().map(|(choice, label, help)| {
            let is_selected = selected == choice;
            let mut line = row()
                .key(format!("space-leave-choice-{choice:?}"))
                .role("radio")
                .label(label)
                .checked(is_selected)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(8.0)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .radius(8.0)
                .hover_fill(t.bg_tertiary_hovered)
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .child(text(label).font(font::BODY_MD_MEDIUM).color(t.text_primary))
                        .child(text(help).font(font::BODY_SM).color(t.text_secondary).wrap()),
                );
            if is_selected {
                line = line.child(icon(&icons::CHECK, 20.0).color(t.icon_accent));
            }
            line.on_press(move |s: &mut State| {
                if let Some(dialog) = s.session_mut().and_then(|session| session.features.spaces.leave.as_mut()) {
                    dialog.choice = choice;
                }
            })
        })));
        let children: Vec<&SpaceLeaveRoom> = leave.rooms.iter().filter(|room| room.id != leave.space).collect();
        if children.is_empty() {
            body = body.child(text(tr!("This space has no rooms to leave.")).font(font::BODY_SM).color(t.text_secondary).py(8.0));
        } else {
            body = body.child(
                col()
                    .key("space-leave-rooms")
                    .role("list")
                    .label(tr!("Rooms to leave"))
                    .gap(2.0)
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .children(children.into_iter().map(|room| {
                        let id = room.id.clone();
                        let checked = leave.selected.contains(&room.id);
                        let checkbox = Checkbox::new(checked)
                            .label(room.name.as_ref())
                            .hide_label()
                            .disabled(leave.choice != LeaveChoice::Some || leave.busy)
                            .on_toggle(move |s: &mut State| {
                                if let Some(dialog) = s.session_mut().and_then(|session| session.features.spaces.leave.as_mut()) {
                                    if dialog.selected.contains(&id) {
                                        dialog.selected.remove(&id);
                                    } else {
                                        dialog.selected.insert(id.clone());
                                    }
                                }
                            })
                            .build(&t.kit());
                        let picture = if room.is_space {
                            space_avatar(s, t, &room.id, &room.name, room.avatar.as_ref(), 32.0)
                        } else {
                            avatar(s, t, &room.id, &room.name, room.avatar.as_ref(), 32.0)
                        };
                        let mut line = row()
                            .key(format!("space-leave-room-{}", room.id))
                            .role("listitem")
                            .label(room.name.as_ref())
                            .px(8.0)
                            .py(6.0)
                            .gap(12.0)
                            .center_y()
                            .radius(8.0)
                            .hover_fill(t.bg_tertiary_hovered)
                            .child(checkbox)
                            .child(picture)
                            .child(
                                col()
                                    .grow(1.0)
                                    .shrink()
                                    .child(text(room.name.as_ref()).font(font::BODY_MD_MEDIUM).color(t.text_primary).truncate())
                                    .children(room.is_space.then(|| text(tr!("Space")).font(font::BODY_XS).color(t.text_secondary))),
                            );
                        if room.is_last_owner {
                            line = line.child(
                                row()
                                    .gap(4.0)
                                    .center_y()
                                    .child(icon(&icons::WARNING, 16.0).color(t.icon_critical))
                                    .child(text(tr!("You're the last admin")).font(font::BODY_XS).color(t.text_critical)),
                            );
                        }
                        line
                    })),
            );
        }
    }
    let ready = !leave.loading && !leave.busy;
    let submit = if ready {
        button(t, "space-leave-submit", tr!("Leave space"), Kind::Destructive, true).on_press(submit_leave)
    } else {
        button_disabled(t, "space-leave-submit", if leave.busy { tr!("Leaving…") } else { tr!("Leave space") }, true)
    };
    Dialog::new("space-leave", tr!("Leave {name}?", name = leave.space_name.as_ref()))
        .open(true)
        .body_padded(true)
        .width(520.0)
        .fit()
        .on_close(close_leave)
        .child(
            body.child(
                row()
                    .gap(12.0)
                    .justify_end()
                    .pt(8.0)
                    .child(button(t, "space-leave-cancel", tr!("Cancel"), Kind::Secondary, true).on_press(close_leave))
                    .child(submit),
            ),
        )
        .build(&t.kit(), layer);
}

fn submit_leave(s: &mut State) {
    let Some(session) = s.session_mut() else { return };
    let Some(dialog) = session.features.spaces.leave.as_mut() else { return };
    if dialog.loading || dialog.busy {
        return;
    }
    let space = dialog.space.clone();
    let rooms: Box<[Arc<str>]> = match dialog.choice {
        LeaveChoice::All => dialog.rooms.iter().map(|room| room.id.clone()).collect(),
        LeaveChoice::SpaceOnly => Box::new([space.clone()]),
        LeaveChoice::Some => {
            let mut ids: Vec<Arc<str>> = dialog
                .rooms
                .iter()
                .filter(|room| room.id != space && dialog.selected.contains(&room.id))
                .map(|room| room.id.clone())
                .collect();
            ids.push(space.clone());
            ids.into()
        }
    };
    dialog.busy = true;
    s.send(Command::Space(SpaceRequest::Leave { space, rooms }));
    if let Some(session) = s.session_mut() {
        session.features.spaces.leave = None;
    }
}

fn close_add_to_space(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.features.spaces.add_to_space = None;
    }
}

fn add_to_space_dialog(s: &State, session: &Session, t: &Theme, dialog: &AddToSpaceDialog, layer: &mut Vec<El>) {
    let mut list =
        col().key("add-to-space-list").role("list").label(tr!("Spaces")).gap(2.0).grow(1.0).min_h(0.0).scroll(ScrollSpec::default());
    if session.spaces.is_empty() {
        list = list.child(text(tr!("You're not in any spaces yet.")).font(font::BODY_MD).color(t.text_secondary).py(12.0));
    }
    list = list.children(session.spaces.iter().map(|space| {
        let id = space.id.clone();
        let checked = dialog.selected.contains(&space.id);
        let checkbox = Checkbox::new(checked)
            .label(space.name.as_ref())
            .hide_label()
            .on_toggle(move |s: &mut State| {
                if let Some(dialog) = s.session_mut().and_then(|session| session.features.spaces.add_to_space.as_mut()) {
                    if dialog.selected.contains(&id) {
                        dialog.selected.remove(&id);
                    } else {
                        dialog.selected.insert(id.clone());
                    }
                }
            })
            .build(&t.kit());
        row()
            .key(format!("add-to-space-{}", space.id))
            .role("listitem")
            .label(space.name.as_ref())
            .px(8.0)
            .py(8.0)
            .gap(12.0)
            .center_y()
            .radius(8.0)
            .hover_fill(t.bg_tertiary_hovered)
            .child(checkbox)
            .child(space_avatar(s, t, &space.id, &space.name, space.avatar.as_ref(), 32.0))
            .child(text(space.name.as_ref()).font(font::BODY_MD_MEDIUM).color(t.text_primary).grow(1.0).shrink().truncate())
    }));
    let count = dialog.selected.len();
    let submit = if count > 0 {
        let room = dialog.room.clone();
        button(t, "add-to-space-submit", &trn!("Add to {n} space", "Add to {n} spaces", count), Kind::Primary, true)
            .on_press(move |s: &mut State| {
                let Some(dialog) = s.session_mut().and_then(|session| session.features.spaces.add_to_space.take()) else { return };
                for space in dialog.selected {
                    s.send(Command::Space(SpaceRequest::AddChildren { space, children: Box::new([room.clone()]) }));
                }
            })
    } else {
        button_disabled(t, "add-to-space-submit", tr!("Add to space"), true)
    };
    Dialog::new("add-to-space", tr!("Add {room} to a space", room = dialog.room_name.as_ref()))
        .open(true)
        .body_padded(true)
        .width(480.0)
        .fit()
        .on_close(close_add_to_space)
        .child(
            col()
                .gap(12.0)
                .h(360.0)
                .child(list)
                .child(
                    row()
                        .gap(12.0)
                        .justify_end()
                        .pt(8.0)
                        .child(button(t, "add-to-space-cancel", tr!("Cancel"), Kind::Secondary, true).on_press(close_add_to_space))
                        .child(submit),
                ),
        )
        .build(&t.kit(), layer);
}

fn close_remove_from_space(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.features.spaces.remove_from_space = None;
    }
}

fn remove_from_space_dialog(s: &State, t: &Theme, dialog: &RemoveFromSpaceDialog, layer: &mut Vec<El>) {
    let mut list =
        col().key("remove-from-space-list").role("list").label(tr!("Spaces")).gap(2.0).grow(1.0).min_h(0.0).scroll(ScrollSpec::default());
    match &dialog.spaces {
        None => {
            list = list.child(text(tr!("Loading spaces…")).role("status").font(font::BODY_MD).color(t.text_secondary).py(12.0));
        }
        Some(spaces) if spaces.is_empty() => {
            list = list.child(text(tr!("This room isn't in any space.")).font(font::BODY_MD).color(t.text_secondary).py(12.0));
        }
        Some(spaces) => {
            list = list.children(spaces.iter().map(|space| {
                let id = space.id.clone();
                let checked = dialog.selected.contains(&space.id);
                let checkbox = Checkbox::new(checked)
                    .label(space.name.as_ref())
                    .hide_label()
                    .on_toggle(move |s: &mut State| {
                        if let Some(dialog) =
                            s.session_mut().and_then(|session| session.features.spaces.remove_from_space.as_mut())
                        {
                            if dialog.selected.contains(&id) {
                                dialog.selected.remove(&id);
                            } else {
                                dialog.selected.insert(id.clone());
                            }
                        }
                    })
                    .build(&t.kit());
                row()
                    .key(format!("remove-from-space-{}", space.id))
                    .role("listitem")
                    .label(space.name.as_ref())
                    .px(8.0)
                    .py(8.0)
                    .gap(12.0)
                    .center_y()
                    .radius(8.0)
                    .hover_fill(t.bg_tertiary_hovered)
                    .child(checkbox)
                    .child(space_avatar(s, t, &space.id, &space.name, space.avatar.as_ref(), 32.0))
                    .child(text(space.name.as_ref()).font(font::BODY_MD_MEDIUM).color(t.text_primary).grow(1.0).shrink().truncate())
            }));
        }
    }
    let ready = dialog.spaces.is_some() && !dialog.selected.is_empty() && !dialog.busy;
    let submit = if ready {
        button(t, "remove-from-space-submit", tr!("Remove"), Kind::Destructive, true).on_press(|s: &mut State| {
            let Some(dialog) = s.session_mut().and_then(|session| session.features.spaces.remove_from_space.take()) else {
                return;
            };
            for space in dialog.selected {
                s.send(Command::Space(SpaceRequest::RemoveChild { space, child: dialog.room.clone() }));
            }
        })
    } else {
        button_disabled(t, "remove-from-space-submit", tr!("Remove"), true)
    };
    Dialog::new("remove-from-space", tr!("Remove {room} from a space", room = dialog.room_name.as_ref()))
        .open(true)
        .body_padded(true)
        .width(480.0)
        .fit()
        .on_close(close_remove_from_space)
        .child(
            col()
                .gap(12.0)
                .h(360.0)
                .child(list)
                .child(
                    row()
                        .gap(12.0)
                        .justify_end()
                        .pt(8.0)
                        .child(button(t, "remove-from-space-cancel", tr!("Cancel"), Kind::Secondary, true).on_press(close_remove_from_space))
                        .child(submit),
                ),
        )
        .build(&t.kit(), layer);
}

fn warning(t: &Theme, message: &str) -> El {
    row()
        .gap(8.0)
        .px(12.0)
        .py(8.0)
        .center_y()
        .radius(8.0)
        .fill(t.bg_critical_subtle)
        .child(icon(&icons::WARNING, 18.0).color(t.icon_critical))
        .child(text(message).font(font::BODY_SM).color(t.text_critical).grow(1.0).shrink().wrap())
}
