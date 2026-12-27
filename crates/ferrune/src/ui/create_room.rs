//! Room dialogs: create a room or space, start a chat, invite people, explore public rooms or
//! join by address, and confirm a kick or ban. Also the "+" menu above the room list.

use std::sync::Arc;

use ferrune_core::{
    Command, DirectoryNetwork, Event, JoinRule, Moderation, NewRoom, PublicRoom, RoomNetworkChoice, RoomTypeFilterChoice,
    vm::Member,
};
use ferrune_l10n::{Msg, msg, tr, trn};
use rune::{Cursor, El, ScrollSpec, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::Dialog;

use crate::{
    app::{Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        knocks,
        settings::toggle,
        widgets::{Kind, avatar, button, button_disabled, field, icon_button},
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
    /// Who can join: invite only, by asking to join, or anyone.
    pub join_rule: JoinRule,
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

/// Which dropdown of the explore dialog is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExploreMenu {
    Server,
    Type,
}

pub struct Explore {
    pub query: TextEdit,
    /// The selected directory server; `None` searches our homeserver.
    pub server: Option<String>,
    /// Matrix rooms, all networks, or one third-party network instance.
    pub network: RoomNetworkChoice,
    /// Rooms, spaces or both.
    pub room_type: RoomTypeFilterChoice,
    /// Servers the user added, remembered in preferences.
    pub servers: Vec<String>,
    /// Third-party network instances the homeserver offers.
    pub networks: Box<[DirectoryNetwork]>,
    pub menu: Option<ExploreMenu>,
    /// The add-server input, when the user chose to add one.
    pub add_server: Option<TextEdit>,
    pub add_error: Option<Msg>,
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
        Event::PublicRooms { query, append, rooms, next, server, network, room_type } => {
            if let Some(explore) = explore_mut(s).filter(|explore| {
                explore.query.text.trim() == query.trim()
                    && explore.server == server
                    && explore.network == network
                    && explore.room_type == room_type
            }) {
                if !append {
                    explore.rooms.clear();
                }
                explore.rooms.extend(rooms);
                explore.next = next;
                explore.loading = false;
            }
        }
        Event::DirectoryNetworks { networks } => {
            if let Some(explore) = explore_mut(s) {
                explore.networks = networks;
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
            join_rule: JoinRule::Invite,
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
    let own = s.session().and_then(|session| own_server(&session.account.user_id));
    let servers = s.desktop.prefs.directory_servers.iter()
        .filter(|server| !builtin_server(server, own.as_deref())).cloned().collect();
    set(
        s,
        Some(RoomDialog::Explore(Explore {
            query: TextEdit::default(),
            server: None,
            network: RoomNetworkChoice::Matrix,
            room_type: RoomTypeFilterChoice::All,
            servers,
            networks: Box::new([]),
            menu: None,
            add_server: None,
            add_error: None,
            rooms: Vec::new(),
            next: None,
            loading: true,
            busy: false,
        })),
    );
    s.send(Command::DirectoryNetworks);
    s.send(Command::SearchPublicRooms {
        query: String::new(),
        server: None,
        since: None,
        network: RoomNetworkChoice::Matrix,
        room_type: RoomTypeFilterChoice::All,
    });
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
        .item(item(tr!("Start chat"), &icons::CHAT_NEW).on_select(open_start_chat))
        .item(item(tr!("New room"), &icons::ROOM).on_select(|s: &mut State| open_create(s, s.session().and_then(|s| s.space.clone()))));
    if session.space.is_none() {
        menu = menu.item(item(tr!("New space"), &icons::SPACE).on_select(|s: &mut State| open_create_kind(s, None, true)));
    }
    menu.item(item(tr!("Explore public rooms"), &icons::EXPLORE).on_select(open_explore))
        .build_overlay(&t.kit(), layer);
}

/// The open room dialog; Escape, its close button or a click outside closes it.
pub fn dialog(s: &State, t: &Theme, dialog: &RoomDialog, layer: &mut Vec<El>) {
    let dialog = match dialog {
        RoomDialog::Create(form) => create(t, form),
        RoomDialog::StartChat(search) => people(s, t, "start-chat", tr!("Start chat"), search, None),
        RoomDialog::Invite { room, search } => {
            let name = s.session().and_then(|session| {
                session
                    .room
                    .as_ref()
                    .and_then(|view| view.details.as_ref())
                    .filter(|details| details.id == *room)
                    .map(|details| details.name.clone())
                    .or_else(|| session.space_home.as_ref().filter(|home| home.id == *room).map(|home| home.name.clone()))
            });
            let title = match name {
                Some(name) => tr!("Invite to {name}", name = name.as_ref()),
                None => tr!("Invite to this room").to_owned(),
            };
            people(s, t, "invite", &title, search, Some(room))
        }
        RoomDialog::Explore(explore) => explore_view(s, t, explore),
        RoomDialog::Moderate { user, name, action, reason } => moderate(t, user, name, *action, reason),
    };
    dialog.open(true).body_padded(true).width(520.0).fit().on_close(|s: &mut State| set(s, None)).build(&t.kit(), layer);
}

fn create(t: &Theme, form: &CreateForm) -> Dialog {
    let ready = !form.busy && !form.name.text.trim().is_empty();
    let submit = if ready {
        button(t, "create-room-submit", if form.space { tr!("Create space") } else { tr!("Create room") }, Kind::Primary, true).on_press(|s: &mut State| {
            let Some(form) = create_mut(s) else { return };
            form.busy = true;
            let room = NewRoom {
                name: form.name.text.trim().to_owned(),
                topic: form.topic.text.trim().to_owned(),
                join_rule: form.join_rule,
                encrypted: form.encrypted && form.join_rule != JoinRule::Public,
                space: form.space,
                parent: form.parent.clone(),
                invite: Box::new([]),
            };
            s.send(Command::CreateRoom(room));
        })
    } else {
        button_disabled(
            t,
            "create-room-submit",
            if form.busy { tr!("Creating…") } else if form.space { tr!("Create space") } else { tr!("Create room") },
            true,
        )
    };
    let invite_help = if form.space {
        tr!("People can only join this space if you invite them.")
    } else {
        tr!("People can only join this room if you invite them.")
    };
    let knock_help = if form.space {
        tr!("People can ask to join this space and an admin approves them.")
    } else {
        tr!("People can ask to join this room and an admin approves them.")
    };
    let public_help = if form.space {
        tr!("Anyone can find and join this space.")
    } else {
        tr!("Anyone can find and join this room. Public rooms aren't encrypted.")
    };
    let mut body = col()
        .gap(12.0)
        .child(
            col().gap(6.0).child(text(tr!("Name")).font(font::BODY_SM_MEDIUM).color(t.text_primary)).child(
                field(t, "create-room-name", &form.name, tr!("Name"), font::BODY_MD)
                    .autofocus()
                    .on_edit_opt(|s: &mut State| create_mut(s).map(|f| &mut f.name)),
            ),
        )
        .child(
            col().gap(6.0).child(text(tr!("Topic (optional)")).font(font::BODY_SM_MEDIUM).color(t.text_primary)).child(
                field(t, "create-room-topic", &form.topic, tr!("Topic (optional)"), font::BODY_MD)
                    .on_edit_opt(|s: &mut State| create_mut(s).map(|f| &mut f.topic)),
            ),
        )
        .child(text(tr!("Who can join")).font(font::BODY_SM_MEDIUM).color(t.text_primary))
        .child(
            col().gap(2.0).children([
                join_rule_option(t, "create-room-invite", tr!("Invite only"), Some(invite_help), JoinRule::Invite, form.join_rule, form.busy),
                join_rule_option(t, "create-room-knock", tr!("Ask to join"), Some(knock_help), JoinRule::Knock, form.join_rule, form.busy),
                join_rule_option(t, "create-room-public", tr!("Public"), Some(public_help), JoinRule::Public, form.join_rule, form.busy),
            ]),
        );
    if !form.space {
        body = body.child(toggle(
            t,
            "create-room-encrypted",
            tr!("Enable end-to-end encryption"),
            Some(tr!("Messages can only be read by the people in the room. This can't be turned off later.")),
            form.encrypted && form.join_rule != JoinRule::Public,
            !form.busy && form.join_rule != JoinRule::Public,
            |s, on, _| {
                if let Some(form) = create_mut(s) {
                    form.encrypted = on;
                }
            },
        ));
    }
    if form.parent.is_some() {
        body = body.child(
            row()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::SPACE, 16.0).color(t.icon_secondary))
                .child(text(tr!("It will be added to the current space.")).font(font::BODY_SM).color(t.text_secondary)),
        );
    }
    let title = if form.space { tr!("Create a space") } else { tr!("Create a room") };
    Dialog::new("create-room", title).child(body.child(row().justify_end().pt(8.0).child(submit)))
}

fn join_rule_option(t: &Theme, key: &str, label: &str, help: Option<&str>, rule: JoinRule, current: JoinRule, busy: bool) -> El {
    let selected = current == rule;
    let ring = el()
        .size(20.0, 20.0)
        .radius(10.0)
        .center()
        .border(if selected { 6.0 } else { 1.0 }, if selected { t.bg_accent } else { t.border_interactive_primary });
    let ring = if selected { ring.fill(t.bg_canvas) } else { ring.fill(rune::Color::TRANSPARENT) };
    let mut labels = col().grow(1.0).shrink().gap(2.0).child(text(label).font(font::BODY_MD_MEDIUM).color(t.text_primary));
    if let Some(help) = help {
        labels = labels.child(text(help).font(font::BODY_SM).color(t.text_secondary).wrap());
    }
    let option = row()
        .key(key)
        .role("radio")
        .label(label)
        .checked(selected)
        .gap(12.0)
        .py(8.0)
        .px(8.0)
        .radius(8.0)
        .center_y()
        .child(ring)
        .child(labels);
    if busy {
        option
    } else {
        option.focusable(true).cursor(Cursor::Pointer).hover_fill(t.bg_tertiary_hovered).on_press(move |s: &mut State| {
            if let Some(form) = create_mut(s) {
                form.join_rule = rule;
            }
        })
    }
}

fn people(s: &State, t: &Theme, key: &str, title: &str, search: &UserSearch, room: Option<&Arc<str>>) -> Dialog {
    let input = field(t, "user-search", &search.query, tr!("Name or user ID (@user:server)"), font::BODY_MD)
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
        list = list.child(text(tr!("Opening the chat…")).role("status").font(font::BODY_MD).color(t.text_secondary).py(12.0));
    } else if search.results.is_empty() && !search.query.text.trim().is_empty() {
        list = list.child(
            text(tr!("No one found. Try a full user ID like @user:example.org."))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .py(12.0),
        );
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

fn own_server(user_id: &str) -> Option<String> {
    user_id.split_once(':').map(|(_, server)| server.to_owned())
}

/// The user's homeserver as the explore menu labels it.
fn own_label(own: Option<&str>) -> String {
    match own {
        Some(server) => tr!("{server} (this server)", server = server),
        None => tr!("This server").to_owned(),
    }
}

fn builtin_server(server: &str, own: Option<&str>) -> bool {
    server == "matrix.org" || own.is_some_and(|own| own == server)
}

fn explore_search(s: &mut State, since: Option<String>) {
    let (query, server, network, room_type) = {
        let Some(explore) = explore_mut(s) else { return };
        explore.loading = true;
        (explore.query.text.trim().to_owned(), explore.server.clone(), explore.network.clone(), explore.room_type)
    };
    s.send(Command::SearchPublicRooms { query, server, since, network, room_type });
}

fn select_server(s: &mut State, server: Option<String>) {
    if let Some(explore) = explore_mut(s) {
        explore.server = server;
        explore.network = RoomNetworkChoice::Matrix;
        explore.menu = None;
        explore.add_error = None;
    }
    explore_search(s, None);
}

fn select_network(s: &mut State, network: RoomNetworkChoice) {
    if let Some(explore) = explore_mut(s) {
        explore.network = network;
        explore.server = None;
        explore.menu = None;
        explore.add_error = None;
    }
    explore_search(s, None);
}

fn select_room_type(s: &mut State, room_type: RoomTypeFilterChoice) {
    if let Some(explore) = explore_mut(s) {
        explore.room_type = room_type;
        explore.menu = None;
    }
    explore_search(s, None);
}

fn add_server(s: &mut State, tx: &mut Tx) {
    let own = s.session().and_then(|session| own_server(&session.account.user_id));
    let added = {
        let Some(explore) = explore_mut(s) else { return };
        let Some(input) = &explore.add_server else { return };
        let name = input.text.trim().to_owned();
        let Ok(server) = ruma::ServerName::parse(&name) else {
            explore.add_error = Some(msg!("That isn't a server name, like matrix.org"));
            return;
        };
        let name = server.to_string();
        let save = !builtin_server(&name, own.as_deref()) && !explore.servers.contains(&name);
        if save {
            explore.servers.push(name.clone());
        }
        explore.server = (own.as_deref() != Some(&name)).then(|| name.clone());
        explore.network = RoomNetworkChoice::Matrix;
        explore.menu = None;
        explore.add_server = None;
        explore.add_error = None;
        save.then_some(name)
    };
    if let Some(name) = added {
        s.desktop.update(|prefs| prefs.directory_servers.push(name), tx);
    }
    explore_search(s, None);
}

fn remove_server(s: &mut State, tx: &mut Tx, server: &str) {
    let was_selected = {
        let Some(explore) = explore_mut(s) else { return };
        explore.servers.retain(|saved| saved != server);
        let selected = explore.server.as_deref() == Some(server);
        if selected {
            explore.server = None;
            explore.network = RoomNetworkChoice::Matrix;
        }
        selected
    };
    let server = server.to_owned();
    s.desktop.update(|prefs| prefs.directory_servers.retain(|saved| saved != &server), tx);
    if was_selected {
        explore_search(s, None);
    }
}

fn menu_row(t: &Theme, key: String, label: &str, selected: bool, press: impl Fn(&mut State, &mut Tx) + 'static) -> El {
    row()
        .key(key)
        .role("menuitemradio")
        .label(label)
        .checked(selected)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .px(10.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .hover_fill(t.bg_tertiary_hovered)
        .child(text(label).font(font::BODY_MD).color(t.text_primary).grow(1.0).shrink().truncate())
        .children(selected.then(|| icon(&icons::CHECK, 16.0).color(t.icon_accent)))
        .on_press(move |s: &mut State, tx: &mut Tx| press(s, tx))
}

fn server_menu(t: &Theme, explore: &Explore, own: Option<&str>) -> El {
    let mut panel = col()
        .key("explore-server-panel")
        .role("menu")
        .label(tr!("Room directory"))
        .gap(2.0)
        .padding(6.0)
        .radius(12.0)
        .fill(t.bg_canvas)
        .border(1.0, t.separator);
    let matrix = explore.network == RoomNetworkChoice::Matrix;
    panel = panel
        .child(menu_row(
            t,
            "explore-server-own".into(),
            &own_label(own),
            matrix && explore.server.is_none(),
            |s: &mut State, _: &mut Tx| select_server(s, None),
        ));
    if own != Some("matrix.org") {
        panel = panel.child(menu_row(
            t,
            "explore-server-matrix-org".into(),
            "matrix.org",
            matrix && explore.server.as_deref() == Some("matrix.org"),
            |s: &mut State, _: &mut Tx| select_server(s, Some("matrix.org".into())),
        ));
    }
    for server in &explore.servers {
        let selected = matrix && explore.server.as_deref() == Some(server.as_str());
        let name = server.clone();
        let select = server.clone();
        panel = panel.child(
            menu_row(t, format!("explore-server-{server}"), server, selected, move |s, _| select_server(s, Some(select.clone())))
                .child(
                    icon_button(t, &format!("explore-remove-server-{server}"), &icons::CLOSE, tr!("Remove server"), 24.0)
                        .on_press(move |s: &mut State, tx: &mut Tx| remove_server(s, tx, &name)),
                ),
        );
    }
    panel = panel
        .child(el().h(1.0).w_full().my(4.0).fill(t.separator))
        .child(menu_row(
            t,
            "explore-network-all".into(),
            tr!("All networks"),
            explore.network == RoomNetworkChoice::All,
            |s: &mut State, _: &mut Tx| select_network(s, RoomNetworkChoice::All),
        ));
    for network in &explore.networks {
        let selected = matches!(&explore.network, RoomNetworkChoice::ThirdParty(id) if **id == *network.instance_id);
        let id = network.instance_id.clone();
        panel = panel.child(menu_row(
            t,
            format!("explore-network-{}", network.instance_id),
            &network.description,
            selected,
            move |s: &mut State, _: &mut Tx| select_network(s, RoomNetworkChoice::ThirdParty(id.clone())),
        ));
    }
    panel.child(menu_row(
        t,
        "explore-add-server-toggle".into(),
        tr!("Add server…"),
        false,
        |s: &mut State, _: &mut Tx| {
            if let Some(explore) = explore_mut(s) {
                explore.add_server = Some(TextEdit::default());
                explore.add_error = None;
                explore.menu = None;
            }
        },
    ))
}

fn type_menu(t: &Theme, explore: &Explore) -> El {
    let options = [
        ("explore-type-all", tr!("All rooms and spaces"), RoomTypeFilterChoice::All),
        ("explore-type-rooms", tr!("Rooms"), RoomTypeFilterChoice::Rooms),
        ("explore-type-spaces", tr!("Spaces"), RoomTypeFilterChoice::Spaces),
    ];
    col()
        .key("explore-type-panel")
        .role("menu")
        .label(tr!("Room type"))
        .gap(2.0)
        .padding(6.0)
        .radius(12.0)
        .fill(t.bg_canvas)
        .border(1.0, t.separator)
        .children(options.into_iter().map(|(key, label, room_type)| {
            menu_row(t, key.into(), label, explore.room_type == room_type, move |s: &mut State, _: &mut Tx| select_room_type(s, room_type))
        }))
}

fn explore_view(s: &State, t: &Theme, explore: &Explore) -> Dialog {
    let own = s.session().and_then(|session| own_server(&session.account.user_id));
    let server_label = match &explore.network {
        RoomNetworkChoice::All => tr!("All networks").to_owned(),
        RoomNetworkChoice::ThirdParty(id) => explore
            .networks
            .iter()
            .find(|network| network.instance_id == *id)
            .map(|network| network.description.to_string())
            .unwrap_or_else(|| id.to_string()),
        RoomNetworkChoice::Matrix => explore.server.clone().unwrap_or_else(|| own_label(own.as_deref())),
    };
    let type_label = match explore.room_type {
        RoomTypeFilterChoice::All => tr!("All rooms and spaces"),
        RoomTypeFilterChoice::Rooms => tr!("Rooms"),
        RoomTypeFilterChoice::Spaces => tr!("Spaces"),
    };
    let dropdown = |key: &str, label: String, menu: ExploreMenu| {
        let open = explore.menu == Some(menu);
        row()
            .key(key)
            .role("button")
            .label(tr!("Room directory: {label}", label))
            .a11y_selected(open)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .h(40.0)
            .px(12.0)
            .gap(8.0)
            .center_y()
            .radius(8.0)
            .fill(t.bg_canvas)
            .border(1.0, if open { t.border_focused } else { t.border_interactive_primary })
            .hover_fill(t.bg_tertiary_hovered)
            .child(text(label).font(font::BODY_MD).color(t.text_primary).grow(1.0).shrink().truncate())
            .child(icon(&icons::ARROW_DOWN, 16.0).color(t.icon_secondary))
            .on_press(move |s: &mut State| {
                if let Some(explore) = explore_mut(s) {
                    explore.menu = if explore.menu == Some(menu) { None } else { Some(menu) };
                    explore.add_error = None;
                }
            })
    };
    let mut inputs = col().gap(8.0).child(
        field(t, "explore-search", &explore.query, tr!("Search rooms"), font::BODY_MD)
            .autofocus()
            .on_edit_opt(|s: &mut State| explore_mut(s).map(|e| &mut e.query))
            .on_input_change(|s: &mut State, _: &mut Tx| explore_search(s, None))
            .on_submit(|s: &mut State, _: &mut Tx| explore_search(s, None)),
    );
    inputs = inputs.child(
        row()
            .gap(8.0)
            .child(dropdown("explore-server-menu", server_label, ExploreMenu::Server).grow(1.0).shrink())
            .child(dropdown("explore-type-menu", type_label.to_owned(), ExploreMenu::Type)),
    );
    if explore.menu == Some(ExploreMenu::Server) {
        inputs = inputs.child(server_menu(t, explore, own.as_deref()));
    }
    if explore.menu == Some(ExploreMenu::Type) {
        inputs = inputs.child(type_menu(t, explore));
    }
    if let Some(add) = &explore.add_server {
        inputs = inputs.child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    field(t, "explore-add-server", add, tr!("Server name, like matrix.org"), font::BODY_MD)
                        .autofocus()
                        .on_edit_opt(|s: &mut State| explore_mut(s).and_then(|e| e.add_server.as_mut()))
                        .on_submit(|s: &mut State, tx: &mut Tx| add_server(s, tx))
                        .grow(1.0)
                        .shrink(),
                )
                .child(
                    button(t, "explore-add-server-submit", tr!("Add"), Kind::Primary, false)
                        .on_press(|s: &mut State, tx: &mut Tx| add_server(s, tx)),
                ),
        );
        if let Some(err) = &explore.add_error {
            inputs = inputs.child(text(err.tr()).font(font::BODY_SM).color(t.text_critical));
        }
    }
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
        list = list.child(text(tr!("No public rooms found.")).font(font::BODY_MD).color(t.text_secondary).py(12.0));
    }
    list = list.children(explore.rooms.iter().map(|room| {
        let rule = knocks::join_rule_label(room.join_rule).tr();
        let detail = match room.topic.as_deref().and_then(|topic| topic.lines().next()) {
            Some(topic) => trn!(
                "{n} member · {rule} · {topic}",
                "{n} members · {rule} · {topic}",
                room.members,
                rule,
                topic
            ),
            None => trn!("{n} member · {rule}", "{n} members · {rule}", room.members, rule),
        };
        let mut info = col()
            .grow(1.0)
            .shrink()
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(text(room.name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).shrink().truncate())
                    .children(room.is_space.then(|| icon(&icons::SPACE, 14.0).color(t.icon_tertiary))),
            )
            .child(text(detail).font(font::BODY_SM).color(t.text_secondary).truncate());
        if let Some(alias) = &room.alias {
            info = info.child(text(alias.as_ref()).font(font::BODY_XS).color(t.text_secondary).truncate());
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
            .child(info);
        let id = room.id.clone();
        line = if room.joined {
            line.child(button(t, &format!("explore-view-{}", room.id), tr!("View"), Kind::Secondary, false).on_press(move |s: &mut State, tx: &mut Tx| {
                set(s, None);
                s.open_room(id.clone(), tx);
            }))
        } else if room.join_rule.is_knock() {
            let address = room.alias.clone().unwrap_or_else(|| room.id.clone());
            let name = room.name.clone();
            line.child(button(t, &format!("explore-ask-{}", room.id), tr!("Ask to join"), Kind::Primary, false).on_press(move |s: &mut State| {
                knocks::ask(s, address.clone(), name.clone(), Box::new([]));
            }))
        } else if room.join_rule.can_join() {
            let address = room.alias.as_deref().unwrap_or(&room.id).to_owned();
            line.child(join_button(t, &format!("explore-join-{}", room.id), explore.busy, address))
        } else {
            line
        };
        line
    }));
    if explore.loading {
        list = list.child(text(tr!("Searching…")).role("status").font(font::BODY_SM).color(t.text_secondary).py(12.0));
    } else if let Some(next) = explore.next.clone() {
        list = list.child(
            button(t, "explore-more", tr!("Show more"), Kind::Tertiary, false)
                .self_start()
                .on_press(move |s: &mut State| explore_search(s, Some(next.clone()))),
        );
    }
    Dialog::new("explore", tr!("Explore public rooms")).child(col().gap(12.0).h(520.0).child(inputs).child(list))
}

fn join_button(t: &Theme, key: &str, busy: bool, address: String) -> El {
    if busy {
        return button_disabled(t, key, tr!("Joining…"), false);
    }
    button(t, key, tr!("Join"), Kind::Primary, false).on_press(move |s: &mut State| {
        if let Some(explore) = explore_mut(s) {
            explore.busy = true;
        }
        s.send(Command::JoinByAddress { address: address.clone(), via: Box::new([]) });
    })
}

fn moderate(t: &Theme, user: &Arc<str>, name: &str, action: Moderation, reason: &TextEdit) -> Dialog {
    let (title, body, label) = match action {
        Moderation::Kick => (
            tr!("Remove {name}?", name),
            tr!("They can rejoin if the room is public or they're invited again."),
            tr!(ctx: "a person from a room", "Remove"),
        ),
        _ => (
            tr!("Ban {name}?", name),
            tr!("They won't be able to rejoin until they are unbanned."),
            tr!("Ban"),
        ),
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
        .child(field(t, "moderate-reason", reason, tr!("Reason (optional)"), font::BODY_MD).autofocus().on_edit_opt(|s: &mut State| match dialog_mut(s) {
            Some(RoomDialog::Moderate { reason, .. }) => Some(reason),
            _ => None,
        }))
        .child(
            row()
                .gap(12.0)
                .justify_end()
                .pt(8.0)
                .child(button(t, "moderate-cancel", tr!("Cancel"), Kind::Secondary, true).on_press(|s: &mut State| set(s, None)))
                .child(submit),
        );
    Dialog::new("moderate", title).child(content)
}

#[test]
fn directory_builtins_are_selected_without_saving_duplicate_servers() {
    let mut s = State::new(None, crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into()));
    crate::ui::scenes::home(&mut s);
    open_explore(&mut s);
    for (name, expected) in [("matrix.org", Some("matrix.org")), ("example.org", None), ("other.org", Some("other.org"))] {
        explore_mut(&mut s).unwrap().add_server = Some(TextEdit::new(name));
        add_server(&mut s, &mut Tx::default());
        assert_eq!(explore_mut(&mut s).unwrap().server.as_deref(), expected);
    }
    assert_eq!(s.desktop.prefs.directory_servers, ["other.org"]);
    s.desktop.prefs.directory_servers.extend(["example.org".into(), "matrix.org".into()]);
    open_explore(&mut s);
    assert_eq!(explore_mut(&mut s).unwrap().servers, ["other.org"]);
}
