//! Room dialogs: create a room or space, start a chat, invite people, explore public rooms or
//! join by address, and confirm a kick or ban. Also the "+" menu above the room list.

use std::sync::Arc;

use ferrune_core::{Command, Event, Moderation, NewRoom, PublicRoom, vm::Member};
use rune::{Cursor, El, ScrollSpec, TextEdit, Tx, col, icon, row, text};
use rune_kit::Dialog;

use crate::{
    app::{Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        settings::toggle,
        widgets::{Kind, avatar, button, button_disabled, field},
    },
};

pub enum RoomDialog {
    Create(CreateForm),
    /// Find someone in the user directory to chat with.
    StartChat(UserSearch),
    Invite { room: Arc<str>, search: UserSearch },
    Explore(Explore),
    Moderate { user: Arc<str>, name: Arc<str>, action: Moderation, reason: TextEdit },
}

pub struct CreateForm {
    pub name: TextEdit,
    pub topic: TextEdit,
    pub public: bool,
    pub encrypted: bool,
    pub space: bool,
    /// File the new room under this space.
    pub parent: Option<Arc<str>>,
    pub busy: bool,
}

pub struct UserSearch {
    pub query: TextEdit,
    pub results: Box<[Member]>,
    pub busy: bool,
}

pub struct Explore {
    pub query: TextEdit,
    /// Another server's directory to search; empty for ours.
    pub server: TextEdit,
    pub rooms: Vec<PublicRoom>,
    pub next: Option<String>,
    pub loading: bool,
    pub busy: bool,
}

fn dialog_mut(s: &mut State) -> Option<&mut RoomDialog> {
    s.session_mut()?.room_dialog.as_mut()
}

fn set(s: &mut State, dialog: Option<RoomDialog>) {
    if let Some(session) = s.session_mut() {
        session.room_dialog = dialog;
    }
}

fn search_mut(s: &mut State) -> Option<&mut UserSearch> {
    match dialog_mut(s)? {
        RoomDialog::StartChat(search) | RoomDialog::Invite { search, .. } => Some(search),
        _ => None,
    }
}

fn create_mut(s: &mut State) -> Option<&mut CreateForm> {
    match dialog_mut(s)? {
        RoomDialog::Create(form) => Some(form),
        _ => None,
    }
}

fn explore_mut(s: &mut State) -> Option<&mut Explore> {
    match dialog_mut(s)? {
        RoomDialog::Explore(explore) => Some(explore),
        _ => None,
    }
}

pub fn apply(s: &mut State, event: Event) {
    match event {
        Event::UserDirectory { query, users } => {
            if let Some(search) = search_mut(s).filter(|search| search.query.text.trim() == query.trim()) {
                search.results = users;
            }
        }
        Event::PublicRooms { query, append, rooms, next } => {
            if let Some(explore) = explore_mut(s).filter(|explore| explore.query.text.trim() == query.trim()) {
                if !append {
                    explore.rooms.clear();
                }
                explore.rooms.extend(rooms);
                explore.next = next;
                explore.loading = false;
            }
        }
        _ => {}
    }
}

/// The engine opened a room this dialog asked for.
pub fn navigated(s: &mut State) {
    let busy = match s.session().and_then(|s| s.room_dialog.as_ref()) {
        Some(RoomDialog::Create(form)) => form.busy,
        Some(RoomDialog::StartChat(search)) => search.busy,
        Some(RoomDialog::Explore(explore)) => explore.busy,
        _ => false,
    };
    if busy {
        set(s, None);
    }
}

/// The engine reported an error; let the dialog be retried.
pub fn failed(s: &mut State) {
    match dialog_mut(s) {
        Some(RoomDialog::Create(form)) => form.busy = false,
        Some(RoomDialog::StartChat(search)) => search.busy = false,
        Some(RoomDialog::Explore(explore)) => {
            explore.busy = false;
            explore.loading = false;
        }
        _ => {}
    }
}

pub fn open_create(s: &mut State, parent: Option<Arc<str>>) {
    open_create_kind(s, parent, false);
}

/// Opens the create dialog for a subspace filed under `parent`.
pub fn open_create_space(s: &mut State, parent: Option<Arc<str>>) {
    open_create_kind(s, parent, true);
}

fn open_create_kind(s: &mut State, parent: Option<Arc<str>>, space: bool) {
    set(
        s,
        Some(RoomDialog::Create(CreateForm {
            name: TextEdit::default(),
            topic: TextEdit::default(),
            public: false,
            encrypted: true,
            space,
            parent,
            busy: false,
        })),
    );
}

fn empty_search() -> UserSearch {
    UserSearch { query: TextEdit::default(), results: Box::new([]), busy: false }
}

pub fn open_start_chat(s: &mut State) {
    set(s, Some(RoomDialog::StartChat(empty_search())));
}

pub fn open_invite(s: &mut State) {
    let Some(room) = s.session().and_then(|s| s.room.as_ref()).map(|room| room.id.clone()) else { return };
    open_invite_room(s, room);
}

/// Opens the invite dialog for any joined room or space, open or not.
pub fn open_invite_room(s: &mut State, room: Arc<str>) {
    set(s, Some(RoomDialog::Invite { room, search: empty_search() }));
}

pub fn open_explore(s: &mut State) {
    set(
        s,
        Some(RoomDialog::Explore(Explore {
            query: TextEdit::default(),
            server: TextEdit::default(),
            rooms: Vec::new(),
            next: None,
            loading: true,
            busy: false,
        })),
    );
    s.send(Command::SearchPublicRooms { query: String::new(), server: None, since: None });
}

pub fn open_moderate(s: &mut State, user: Arc<str>, name: Arc<str>, action: Moderation) {
    if action == Moderation::Unban {
        s.send(Command::Moderate { user, action, reason: None });
        return;
    }
    set(s, Some(RoomDialog::Moderate { user, name, action, reason: TextEdit::default() }));
}

fn close_compose_menu(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.compose_menu = false;
    }
}

/// The "+" menu above the room list.
pub fn compose_menu(t: &Theme, session: &Session, layer: &mut Vec<El>) {
    let item = |label: &'static str, glyph: &'static rune::Icon| {
        rune_kit::MenuItem::new(label).icon(glyph).on_select(close_compose_menu)
    };
    let mut menu = rune_kit::Menu::new("compose")
        .placement(rune_kit::Placement::BottomEnd)
        .gutter(4.0)
        .min_width(200.0)
        .open(true)
        .on_close(close_compose_menu)
        .item(item("Start chat", &icons::CHAT_NEW).on_select(open_start_chat))
        .item(item("New room", &icons::ROOM).on_select(|s: &mut State| open_create(s, s.session().and_then(|s| s.space.clone()))));
    if session.space.is_none() {
        menu = menu.item(item("New space", &icons::SPACE).on_select(|s: &mut State| open_create_kind(s, None, true)));
    }
    menu.item(item("Explore public rooms", &icons::EXPLORE).on_select(open_explore))
        .build_overlay(&t.kit(), layer);
}

/// The open room dialog; Escape, its close button or a click outside closes it.
pub fn dialog(s: &State, t: &Theme, dialog: &RoomDialog, layer: &mut Vec<El>) {
    let dialog = match dialog {
        RoomDialog::Create(form) => create(t, form),
        RoomDialog::StartChat(search) => people(s, t, "start-chat", "Start chat", search, None),
        RoomDialog::Invite { room, search } => {
            let name = s
                .session()
                .and_then(|session| {
                    session
                        .room
                        .as_ref()
                        .and_then(|view| view.details.as_ref())
                        .filter(|details| details.id == *room)
                        .map(|details| details.name.clone())
                        .or_else(|| session.space_home.as_ref().filter(|home| home.id == *room).map(|home| home.name.clone()))
                })
                .unwrap_or_else(|| Arc::from("this room"));
            people(s, t, "invite", &format!("Invite to {name}"), search, Some(room))
        }
        RoomDialog::Explore(explore) => explore_view(s, t, explore),
        RoomDialog::Moderate { user, name, action, reason } => moderate(t, user, name, *action, reason),
    };
    dialog.open(true).body_padded(true).width(520.0).fit().on_close(|s: &mut State| set(s, None)).build(&t.kit(), layer);
}

fn create(t: &Theme, form: &CreateForm) -> Dialog {
    let kind = if form.space { "space" } else { "room" };
    let ready = !form.busy && !form.name.text.trim().is_empty();
    let submit = if ready {
        button(t, "create-room-submit", if form.space { "Create space" } else { "Create room" }, Kind::Primary, true).on_press(|s: &mut State| {
            let Some(form) = create_mut(s) else { return };
            form.busy = true;
            let room = NewRoom {
                name: form.name.text.trim().to_owned(),
                topic: form.topic.text.trim().to_owned(),
                public: form.public,
                encrypted: form.encrypted && !form.public,
                space: form.space,
                parent: form.parent.clone(),
                invite: Box::new([]),
            };
            s.send(Command::CreateRoom(room));
        })
    } else {
        button_disabled(t, "create-room-submit", if form.busy { "Creating…" } else if form.space { "Create space" } else { "Create room" }, true)
    };
    let mut body = col()
        .gap(12.0)
        .child(
            col().gap(6.0).child(text("Name").font(font::BODY_SM_MEDIUM).color(t.text_primary)).child(
                field(t, "create-room-name", &form.name, "Name", font::BODY_MD)
                    .autofocus()
                    .on_edit_opt(|s: &mut State| create_mut(s).map(|f| &mut f.name)),
            ),
        )
        .child(
            col().gap(6.0).child(text("Topic (optional)").font(font::BODY_SM_MEDIUM).color(t.text_primary)).child(
                field(t, "create-room-topic", &form.topic, "Topic (optional)", font::BODY_MD)
                    .on_edit_opt(|s: &mut State| create_mut(s).map(|f| &mut f.topic)),
            ),
        )
        .child(toggle(
            t,
            "create-room-public",
            &format!("Public {kind}"),
            Some(if form.space { "Anyone can find and join this space." } else { "Anyone can find and join this room. Public rooms aren't encrypted." }),
            form.public,
            !form.busy,
            |s, on, _| {
                if let Some(form) = create_mut(s) {
                    form.public = on;
                }
            },
        ));
    if !form.space {
        body = body.child(toggle(
            t,
            "create-room-encrypted",
            "Enable end-to-end encryption",
            Some("Messages can only be read by the people in the room. This can't be turned off later."),
            form.encrypted && !form.public,
            !form.busy && !form.public,
            |s, on, _| {
                if let Some(form) = create_mut(s) {
                    form.encrypted = on;
                }
            },
        ));
    }
    if form.parent.is_some() {
        body = body.child(row().gap(8.0).center_y().child(icon(&icons::SPACE, 16.0).color(t.icon_secondary)).child(text("It will be added to the current space.").font(font::BODY_SM).color(t.text_secondary)));
    }
    let title = if form.space { "Create a space" } else { "Create a room" };
    Dialog::new("create-room", title).child(body.child(row().justify_end().pt(8.0).child(submit)))
}

fn people(s: &State, t: &Theme, key: &str, title: &str, search: &UserSearch, room: Option<&Arc<str>>) -> Dialog {
    let input = field(t, "user-search", &search.query, "Name or user ID (@user:server)", font::BODY_MD)
        .autofocus()
        .on_edit_opt(|s: &mut State| search_mut(s).map(|search| &mut search.query))
        .on_input_change(|s: &mut State, _: &mut Tx| {
            let Some(search) = search_mut(s) else { return };
            let query = search.query.text.trim().to_owned();
            if query.is_empty() {
                search.results = Box::new([]);
            } else {
                s.send(Command::SearchUsers(query));
            }
        });
    let mut list = col().key(format!("{key}-results")).role("list").gap(2.0).grow(1.0).min_h(0.0).scroll(ScrollSpec::default());
    if search.busy {
        list = list.child(text("Opening the chat…").role("status").font(font::BODY_MD).color(t.text_secondary).py(12.0));
    } else if search.results.is_empty() && !search.query.text.trim().is_empty() {
        list = list.child(text("No one found. Try a full user ID like @user:example.org.").font(font::BODY_MD).color(t.text_secondary).py(12.0));
    }
    list = list.children(search.results.iter().filter(|_| !search.busy).map(|user| {
        let id = user.user_id.clone();
        let room = room.cloned();
        row()
            .key(format!("{key}-user-{}", user.user_id))
            .role("listitem")
            .label(user.name.as_ref())
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(8.0)
            .py(8.0)
            .gap(12.0)
            .center_y()
            .radius(8.0)
            .hover_fill(t.bg_tertiary_hovered)
            .child(avatar(s, t, &user.user_id, &user.name, user.avatar.as_ref(), 32.0))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .child(text(user.name.as_ref()).font(font::BODY_MD_MEDIUM).color(t.text_primary).truncate())
                    .child(text(user.user_id.as_ref()).font(font::BODY_SM).color(t.text_secondary).truncate()),
            )
            .on_press(move |s: &mut State| match &room {
                Some(room) => {
                    s.send(Command::Invite { room: room.clone(), user: id.clone() });
                    set(s, None);
                }
                None => {
                    if let Some(search) = search_mut(s) {
                        search.busy = true;
                    }
                    s.send(Command::StartDm(id.clone()));
                }
            })
    }));
    Dialog::new(key, title).child(col().gap(12.0).h(420.0).child(input).child(list))
}

fn explore_view(s: &State, t: &Theme, explore: &Explore) -> Dialog {
    let search = |s: &mut State, since: Option<String>| {
        let Some(explore) = explore_mut(s) else { return };
        explore.loading = true;
        let (query, server) = (explore.query.text.trim().to_owned(), explore.server.text.trim().to_owned());
        s.send(Command::SearchPublicRooms { query, server: Some(server).filter(|s| !s.is_empty()), since });
    };
    let inputs = row()
        .gap(8.0)
        .child(
            field(t, "explore-search", &explore.query, "Search rooms", font::BODY_MD)
                .autofocus()
                .on_edit_opt(|s: &mut State| explore_mut(s).map(|e| &mut e.query))
                .on_input_change(move |s: &mut State, _: &mut Tx| search(s, None))
                .grow(1.0)
                .shrink(),
        )
        .child(
            field(t, "explore-server", &explore.server, "Server (optional)", font::BODY_MD)
                .w(170.0)
                .on_edit_opt(|s: &mut State| explore_mut(s).map(|e| &mut e.server))
                .on_submit(move |s: &mut State, _: &mut Tx| search(s, None)),
        );
    let typed = explore.query.text.trim();
    let mut list = col().key("explore-results").role("list").gap(2.0).grow(1.0).min_h(0.0).scroll(ScrollSpec::default());
    if typed.starts_with('#') || typed.starts_with('!') || typed.contains("matrix.to/") || typed.starts_with("matrix:") {
        let address = typed.to_owned();
        list = list.child(
            row()
                .key("explore-join-address")
                .gap(12.0)
                .px(8.0)
                .py(8.0)
                .center_y()
                .radius(8.0)
                .fill(t.bg_subtle_secondary)
                .child(icon(&icons::LINK, 20.0).color(t.icon_secondary))
                .child(text(address.clone()).font(font::BODY_MD_MEDIUM).color(t.text_primary).grow(1.0).shrink().truncate())
                .child(join_button(t, "explore-join-address-button", explore.busy, address)),
        );
    }
    if !explore.loading && explore.rooms.is_empty() {
        list = list.child(text("No public rooms found.").font(font::BODY_MD).color(t.text_secondary).py(12.0));
    }
    list = list.children(explore.rooms.iter().map(|room| {
        let mut detail = format!("{} {}", room.members, if room.members == 1 { "member" } else { "members" });
        if let Some(topic) = room.topic.as_deref().and_then(|topic| topic.lines().next()) {
            detail.push_str(" · ");
            detail.push_str(topic);
        }
        let mut line = row()
            .key(format!("explore-room-{}", room.id))
            .role("listitem")
            .label(room.name.as_ref())
            .px(8.0)
            .py(8.0)
            .gap(12.0)
            .center_y()
            .radius(8.0)
            .hover_fill(t.bg_tertiary_hovered)
            .child(avatar(s, t, &room.id, &room.name, room.avatar.as_ref(), 40.0))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(text(room.name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).shrink().truncate())
                            .children(room.is_space.then(|| icon(&icons::SPACE, 14.0).color(t.icon_tertiary))),
                    )
                    .child(text(detail).font(font::BODY_SM).color(t.text_secondary).truncate()),
            );
        let id = room.id.clone();
        line = if room.joined {
            line.child(button(t, &format!("explore-view-{}", room.id), "View", Kind::Secondary, false).on_press(move |s: &mut State, tx: &mut Tx| {
                set(s, None);
                s.open_room(id.clone(), tx);
            }))
        } else {
            let address = room.alias.as_deref().unwrap_or(&room.id).to_owned();
            line.child(join_button(t, &format!("explore-join-{}", room.id), explore.busy, address))
        };
        line
    }));
    if explore.loading {
        list = list.child(text("Searching…").role("status").font(font::BODY_SM).color(t.text_secondary).py(12.0));
    } else if let Some(next) = explore.next.clone() {
        list = list.child(
            button(t, "explore-more", "Show more", Kind::Tertiary, false).self_start().on_press(move |s: &mut State| search(s, Some(next.clone()))),
        );
    }
    Dialog::new("explore", "Explore public rooms").child(col().gap(12.0).h(480.0).child(inputs).child(list))
}

fn join_button(t: &Theme, key: &str, busy: bool, address: String) -> El {
    if busy {
        return button_disabled(t, key, "Joining…", false);
    }
    button(t, key, "Join", Kind::Primary, false).on_press(move |s: &mut State| {
        if let Some(explore) = explore_mut(s) {
            explore.busy = true;
        }
        s.send(Command::JoinByAddress { address: address.clone(), via: Box::new([]) });
    })
}

fn moderate(t: &Theme, user: &Arc<str>, name: &str, action: Moderation, reason: &TextEdit) -> Dialog {
    let (title, body, label) = match action {
        Moderation::Kick => (format!("Remove {name}?"), "They can rejoin if the room is public or they're invited again.", "Remove"),
        _ => (format!("Ban {name}?"), "They won't be able to rejoin until they are unbanned.", "Ban"),
    };
    let user = user.clone();
    let submit = button(t, "moderate-submit", label, Kind::Destructive, true).on_press(move |s: &mut State| {
        let Some(RoomDialog::Moderate { reason, .. }) = dialog_mut(s) else { return };
        let reason = Some(reason.text.trim().to_owned()).filter(|r| !r.is_empty());
        s.send(Command::Moderate { user: user.clone(), action, reason });
        set(s, None);
    });
    let content = col()
        .gap(12.0)
        .child(text(body).font(font::BODY_MD).color(t.text_secondary).wrap())
        .child(field(t, "moderate-reason", reason, "Reason (optional)", font::BODY_MD).autofocus().on_edit_opt(|s: &mut State| match dialog_mut(s) {
            Some(RoomDialog::Moderate { reason, .. }) => Some(reason),
            _ => None,
        }))
        .child(
            row()
                .gap(12.0)
                .justify_end()
                .pt(8.0)
                .child(button(t, "moderate-cancel", "Cancel", Kind::Secondary, true).on_press(|s: &mut State| set(s, None)))
                .child(submit),
        );
    Dialog::new("moderate", title).child(content)
}
