//! Named states for headless snapshots (`ferrune --snap out.png --scene home`).

use std::sync::Arc;

use ferrune_core::{
    AccountInfo, CrossSigning, Device, Moderation, PublicRoom, PushSettings, Role, RoomMember, ServerInfo, SpaceChild,
    SpaceHome, SpaceSummary, SyncStatus, ThreadReply, ThreadSummary, UserInfo,
    vm::{
        Account, Content, EventRow, ItemKey, LatestPreview, Media, MediaRef, Member, NotifyMode, Pagination, Reaction,
        ReplyPreview, RichText,
        ReadReceipt, RoomDetails, RoomFilter, RoomSummary, Security, SendState, Shield, TextKind, TimelineRow, Typing, Verification,
        DeviceTrust, Permissions, Recovery, ThreadInfo,
    },
};
use imbl::Vector;
use rune::TextEdit;
use rune_kit::ImageZoom;

use ferrune_core::{
    CallDeviceList, CallDevices, CallParticipant, CallPhase, CallState, IncomingCall, ScreenSource, ScreenSourceKind,
    VideoFeed,
};
use ferrune_core::{
    Access, BannedUser, DeleteCheck, DeleteStep, HistoryAccess, LeaveCheck, LeftRoom, Levels, Permission, Power, Rejoin,
    RoomConfig, RoomEdit, RoomUser, RoomVersion, RoomVersions, SpaceOption, UpgradeStep, vm::RoomLink,
};

use crate::{
    app::{ComposerMode, Dialog, Login, LoginStep, Phase, RoomView, Session, State},
    ui::{
        autocomplete::{Autocomplete, Suggestions},
        call::Picker,
        emoji_picker::{EmojiState, Target},
        lightbox::Lightbox,
        create_room::{CreateForm, Explore, RoomDialog, UserSearch},
        room_info::{Panel, RightPanel},
        room_settings,
        settings::{Form, SettingsData, SettingsView, Tab},
        switcher::Switcher,
    },
};

type Scene = (&'static str, fn(&mut State));

pub const SCENES: &[Scene] = &[
    ("login", |s| s.phase = Phase::Login(Box::new(Login::new(None)))),
    ("restore-failed", |s| {
        s.phase = Phase::RestoreFailed("credential store failed: org.freedesktop.DBus.Error.NoReply: Remote peer disconnected".into())
    }),
    ("credentials", credentials),
    ("home", home),
    ("verify", |s| {
        home(s);
        session(s).dialog = Some(Dialog::ConfirmIdentity);
    }),
    ("emoji", |s| {
        home(s);
        session(s).verification = Some(Verification::Emoji(
            [("🐶", "Dog"), ("🔑", "Key"), ("🎅", "Santa"), ("🚀", "Rocket"), ("🌍", "Globe"), ("⚓", "Anchor"), ("🎸", "Guitar")]
                .into_iter()
                .map(|(a, b)| (Arc::from(a), Arc::from(b)))
                .collect(),
        ));
    }),
    ("receipts", |s| {
        home(s);
        let room = session(s).room.as_mut().expect("home opens a room");
        room.hover = Some("e5".into());
        room.receipts_hover = Some("e5".into());
    }),
    ("receipts-dialog", |s| {
        home(s);
        let room = session(s).room.as_mut().expect("home opens a room");
        let receipts = crate::app::event(&room.items[6]).expect("e5 is an event").receipts.clone();
        room.receipts_dialog = Some(receipts);
    }),
    ("reply", |s| {
        home(s);
        let room = session(s).room.as_mut().expect("home opens a room");
        room.mode = ComposerMode::Reply(room.items[3].clone());
        room.composer = TextEdit::new("Sounds good, see you there");
    }),
    ("emoji-picker", |s| {
        home(s);
        let session = session(s);
        session.emoji.recent = ["🎉", "👍", "❤️", "😂"].into_iter().filter_map(emojis::get).collect();
        session.emoji.show(Target::Composer);
    }),
    ("lightbox", |s| {
        home(s);
        session(s).lightbox = Some(Lightbox {
            media: Media {
                name: "room-list.png".into(),
                source: MediaRef::preview("mxc://example.org/room-list"),
                thumbnail: None,
                mime: Some("image/png".into()),
                size: Some(482_133),
                width: Some(1280),
                height: Some(820),
                duration_ms: None,
                caption: None,
            },
            video: false,
            sender: "@bob:example.org".into(),
            sender_name: "Bob".into(),
            ts: now() - 2 * 60_000,
            zoom: ImageZoom::new(),
        });
    }),
    ("settings-account", |s| settings(s, Tab::Account)),
    ("settings-sessions", |s| settings(s, Tab::Sessions)),
    ("settings-notifications", |s| settings(s, Tab::Notifications)),
    ("settings-appearance", |s| settings(s, Tab::Appearance)),
    ("settings-preferences", |s| settings(s, Tab::Preferences)),
    ("settings-security", |s| settings(s, Tab::Security)),
    ("settings-help", |s| settings(s, Tab::Help)),
    ("settings-password", |s| {
        settings(s, Tab::Account);
        let view = session(s).settings.as_mut().expect("settings scene");
        view.form = Some(Form::Password { old: TextEdit::default().secure(), new: TextEdit::default().secure(), confirm: TextEdit::default().secure() });
        view.error = Some("Your current password is incorrect".into());
    }),
    ("switcher", |s| {
        home(s);
        let session = session(s);
        let rooms = session.rooms.iter().filter(|room| room.name.to_lowercase().contains('o')).cloned().collect();
        session.switcher = Some(Switcher { query: TextEdit::new("o"), rooms, selected: 1 });
    }),
    ("autocomplete", |s| {
        home(s);
        let room = session(s).room.as_mut().expect("home opens a room");
        room.composer = TextEdit::new("Thanks @ca");
        room.autocomplete = Some(Autocomplete::preview(
            "Thanks @ca".find('@').expect("has a mention"),
            "ca",
            Suggestions::Members(Box::new([
                Member { user_id: "@carol:example.org".into(), name: "Carol".into(), avatar: None },
                Member { user_id: "@cassie:example.org".into(), name: "Cassie Lee".into(), avatar: None },
                Member { user_id: "@oscar:example.org".into(), name: "Oscar".into(), avatar: None },
            ])),
        ));
    }),
    // Threads, spaces and room management
    ("spaces", spaces),
    ("room-info", |s| right(s, Panel::Info)),
    ("members", |s| {
        right(s, Panel::Members);
        let room = session(s).room.as_mut().expect("home opens a room");
        room.right.members = Some(members());
        crate::ui::members::refilter(&mut room.right);
    }),
    ("user-info", |s| {
        right(s, Panel::User("@bob:example.org".into()));
        session(s).room.as_mut().expect("home opens a room").right.user = Some(UserInfo {
            room: "!design:example.org".into(),
            user_id: "@bob:example.org".into(),
            name: "Bob".into(),
            avatar: None,
            role: Role::Moderator,
            is_self: false,
            member: true,
            banned: false,
            ignored: false,
            verified: Some(false),
            can_kick: true,
            can_ban: true,
            power: Power::Level(50),
            default_level: 0,
            own_power: Power::Creator,
            can_change_role: true,
        });
    }),
    ("room-settings", |s| room_settings(s, room_settings::Tab::General)),
    ("room-settings-security", |s| room_settings(s, room_settings::Tab::Security)),
    ("room-settings-roles", |s| {
        room_settings(s, room_settings::Tab::Roles);
        session(s).features.room_settings.select = Some("room-role-@bob:example.org".into());
    }),
    ("room-settings-member", |s| {
        // What a member without any role sees.
        room_settings(s, room_settings::Tab::General);
        let config = settings_view(s).config.as_mut().expect("scene settings");
        config.power = Power::Level(0);
    }),
    ("room-settings-permissions", |s| {
        space_settings(s, room_settings::Tab::Roles);
        let config = settings_view(s).config.as_mut().expect("scene settings");
        (config.users, config.banned) = Default::default();
        session(s).features.room_settings.custom = Some(room_settings::CustomLevel {
            key: "room-permission-Invite".into(),
            target: room_settings::roles::Target::Permission(Permission::Invite),
            level: TextEdit::new("120"),
            own: Power::Level(100),
            current: 0,
            default: 0,
        });
    }),
    ("space-settings-security", |s| space_settings(s, room_settings::Tab::Security)),
    ("room-settings-notifications", |s| room_settings(s, room_settings::Tab::Notifications)),
    ("room-settings-advanced", |s| room_settings(s, room_settings::Tab::Advanced)),
    ("room-settings-spaces", |s| {
        room_settings(s, room_settings::Tab::Security);
        settings_view(s).spaces = Some(vec!["!ferrune:example.org".into()]);
    }),
    ("room-settings-upgrade", |s| {
        room_settings(s, room_settings::Tab::Advanced);
        settings_view(s).upgrade = Some(room_settings::UpgradeForm { version: "12".into(), invite: true, access: None, step: None });
    }),
    ("room-settings-upgrading", |s| {
        room_settings(s, room_settings::Tab::Advanced);
        let step = Some(UpgradeStep::Inviting { done: 2, total: 5 });
        settings_view(s).upgrade = Some(room_settings::UpgradeForm { version: "12".into(), invite: true, access: None, step });
    }),
    ("room-settings-demote", |s| {
        room_settings(s, room_settings::Tab::Roles);
        session(s).features.room_settings.confirm = Some(room_settings::Confirm {
            title: "Demote yourself?".into(),
            body: "You will not be able to undo this change as you are demoting yourself. If you are the last privileged user in the room, it will be impossible to regain privileges.".into(),
            action: "Demote",
            room: "!design:example.org".into(),
            edit: RoomEdit::Role { user: "@alice:example.org".into(), level: None },
        });
    }),
    ("leave-room", |s| {
        home(s);
        session(s).features.room_settings.leave = Some(room_settings::LeaveDialog {
            room: "!design:example.org".into(),
            check: Some(LeaveCheck { room: "!design:example.org".into(), name: "Design".into(), is_space: false, alone: false, rejoin: Rejoin::Invite, last_admin: true }),
            reason: TextEdit::new("Moving to another team"),
            forget: false,
            busy: false,
        });
    }),
    ("delete-room", |s| delete_room(s, &[], room_settings::DeleteStage::Explain)),
    ("delete-room-blocked", |s| delete_room(s, &["Bob", "Carol", "Dave"], room_settings::DeleteStage::Explain)),
    ("delete-room-confirm", |s| delete_room(s, &[], room_settings::DeleteStage::Confirm(TextEdit::new("Desi")))),
    ("delete-room-progress", |s| delete_room(s, &[], room_settings::DeleteStage::Running(DeleteStep::Removing { done: 2, total: 5 }))),
    ("delete-room-failed", |s| {
        delete_room(s, &[], room_settings::DeleteStage::Failed("1 of 5 people couldn't be removed (the server returned an error: too many requests)".into()));
    }),
    ("left-rooms", |s| {
        home(s);
        let left = |id: &str, name: &str, is_space, banned| LeftRoom { id: id.into(), name: name.into(), avatar: None, is_space, banned };
        session(s).features.room_settings.left = Some(Some(Arc::new([
            left("!archive:example.org", "Archive", false, false),
            left("!guild:example.org", "Guild", true, false),
            left("!heated:example.org", "Heated debates", false, true),
        ])));
    }),
    ("room-replaced", |s| {
        home(s);
        let details = session(s).room.as_mut().and_then(|room| room.details.as_mut()).expect("home opens a room");
        details.tombstoned = true;
        let link = |id: &str| Some(RoomLink { id: id.into(), via: Box::new(["example.org".into()]) });
        details.successor = link("!design2:example.org");
        details.predecessor = link("!design0:example.org");
    }),
    ("room-left", |s| {
        home(s);
        let details = session(s).room.as_mut().and_then(|room| room.details.as_mut()).expect("home opens a room");
        (details.left, details.can_send) = (true, false);
    }),
    ("pinned", |s| {
        right(s, Panel::Pinned);
        let room = session(s).room.as_mut().expect("home opens a room");
        if let Some(details) = room.details.as_mut() {
            details.pinned = Box::new(["$e3".into(), "$e5".into()]);
        }
        room.right.pinned = room.items.iter().filter(|row| matches!(crate::app::event(row), Some(e) if matches!(e.id.as_ref(), "e3" | "e5"))).cloned().collect();
    }),
    ("threads", |s| {
        right(s, Panel::Threads);
        session(s).room.as_mut().expect("home opens a room").right.threads = threads();
    }),
    ("thread", thread),
    ("compose-menu", |s| {
        home(s);
        session(s).compose_menu = true;
    }),
    ("account-menu", |s| {
        home(s);
        session(s).account_menu = true;
    }),
    ("room-menu", |s| {
        home(s);
        session(s).room_menu = Some("!design:example.org".into());
    }),
    ("create-room", |s| {
        home(s);
        session(s).room_dialog = Some(RoomDialog::Create(CreateForm {
            name: TextEdit::new("Release planning"),
            topic: TextEdit::new("Shipping Ferrune 1.0"),
            public: false,
            encrypted: true,
            space: false,
            parent: None,
            busy: false,
        }));
    }),
    ("start-chat", |s| {
        home(s);
        session(s).room_dialog = Some(RoomDialog::StartChat(UserSearch { query: TextEdit::new("car"), results: directory(), busy: false }));
    }),
    ("invite", |s| {
        home(s);
        session(s).room_dialog = Some(RoomDialog::Invite {
            room: "!design:example.org".into(),
            search: UserSearch { query: TextEdit::new("car"), results: directory(), busy: false },
        });
    }),
    ("explore", |s| {
        home(s);
        let room = |id: &str, name: &str, topic: &str, members: u64, is_space: bool, joined: bool| PublicRoom {
            id: id.into(),
            name: name.into(),
            topic: Some(topic.into()),
            alias: Some(format!("#{}:example.org", name.to_lowercase().replace(' ', "-")).into()),
            avatar: None,
            members,
            is_space,
            joined,
        };
        session(s).room_dialog = Some(RoomDialog::Explore(Explore {
            query: TextEdit::new("rust"),
            server: TextEdit::default(),
            rooms: vec![
                room("!rust:example.org", "Rust", "Everything Rust", 12_408, false, false),
                room("!sdk:example.org", "Matrix Rust SDK", "Development of matrix-rust-sdk", 1_204, false, true),
                room("!rustspace:example.org", "Rust Community", "Rooms of the Rust community", 3_311, true, false),
            ],
            next: Some("next".into()),
            loading: false,
            busy: false,
        }));
    }),
    ("moderate", |s| {
        right(s, Panel::Members);
        let room = session(s).room.as_mut().expect("home opens a room");
        room.right.members = Some(members());
        crate::ui::members::refilter(&mut room.right);
        session(s).room_dialog = Some(RoomDialog::Moderate {
            user: "@bob:example.org".into(),
            name: "Bob".into(),
            action: Moderation::Ban,
            reason: TextEdit::new("Spam"),
        });
    }),
    // Calls
    ("call", |s| call(s, false)),
    ("call-screen-share", |s| call(s, true)),
    ("call-screen-picker", |s| {
        call(s, false);
        let source = |id, title: &str, kind| ScreenSource { id, title: title.into(), kind };
        s.calls.picker = Some(Picker::Screens(Some(vec![
            source(1, "Screen 1", ScreenSourceKind::Screen),
            source(2, "Screen 2", ScreenSourceKind::Screen),
            source(3, "Ferrune", ScreenSourceKind::Window),
            source(4, "Terminal — cargo run", ScreenSourceKind::Window),
        ])));
    }),
    ("call-devices", |s| {
        call(s, false);
        let device = |id: &str, name: &str| ferrune_core::CallDevice { id: id.into(), name: name.into() };
        s.calls.picker = Some(Picker::Devices(Some(CallDeviceList {
            devices: CallDevices {
                microphones: vec![device("mic-1", "Built-in microphone"), device("mic-2", "USB headset")],
                speakers: vec![device("out-1", "Built-in speakers"), device("out-2", "USB headset")],
                cameras: vec![device("0", "Integrated camera")],
            },
            microphone: Some("mic-2".into()),
            speaker: None,
            camera: Some("0".into()),
        })));
    }),
    ("call-return", |s| {
        call(s, false);
        s.calls.expanded = false;
    }),
    ("call-join", |s| {
        home(s);
        let rooms = &mut session(s).rooms;
        rooms.set(0, Arc::new(RoomSummary { has_call: true, ..(*rooms[0]).clone() }));
    }),
    ("call-ring", |s| {
        home(s);
        s.calls.rings.push(IncomingCall {
            room: "!bob:example.org".into(),
            notification: "$ring".into(),
            caller: "Bob".into(),
            avatar: None,
            video: true,
        });
    }),
    ("toasts", |s| {
        home(s);
        s.toast("Link copied", false);
        s.toast("Couldn't open the file chooser: no portal available", true);
    }),
];

/// Alice in the Design room's call with three others, one with the camera on; `presenting`
/// adds Bob's screen share. Video is a synthetic test picture.
fn call(s: &mut State, presenting: bool) {
    home(s);
    let participant = |user: &str, name: &str, local: bool| CallParticipant {
        user_id: user.into(),
        device_id: "DEVICE".into(),
        name: name.into(),
        avatar: None,
        local,
        connected: true,
        muted: false,
        speaking: false,
        undecryptable: false,
        camera: None,
        screen: None,
    };
    let participants = vec![
        CallParticipant { camera: Some(VideoFeed::new()), ..participant("@alice:example.org", "Alice", true) },
        CallParticipant { speaking: true, screen: presenting.then(VideoFeed::new), ..participant("@bob:example.org", "Bob", false) },
        CallParticipant { muted: true, ..participant("@carol:example.org", "Carol", false) },
        CallParticipant { connected: false, ..participant("@dave:example.org", "Dave", false) },
    ];
    crate::ui::call::apply(
        s,
        ferrune_core::Event::Call(Some(Box::new(CallState {
            room: "!design:example.org".into(),
            phase: CallPhase::Connected,
            encrypted: true,
            microphone: true,
            camera: true,
            screen: false,
            participants,
        }))),
    );
    let call = s.calls.call.as_ref().expect("scene call");
    for (n, feed) in call.participants.iter().flat_map(|p| [&p.camera, &p.screen]).flatten().enumerate() {
        let surface = s.calls.surface(feed).expect("a surface per feed");
        surface.push_bytes(rune::native_surface::synthetic(1280, 720, n as u64 * 40), 1).expect("valid picture");
    }
}

/// The settings of the Design room on `tab`, for its admin.
fn room_settings(s: &mut State, tab: room_settings::Tab) {
    home(s);
    let user = |id: &str, name: &str, level, is_self| RoomUser {
        id: id.into(),
        name: name.into(),
        avatar: None,
        power: Power::Level(level),
        is_self,
        can_change: true,
    };
    let space = |id: &str, name: Option<&str>, parent| SpaceOption { id: id.into(), name: name.map(Arc::from), avatar: None, parent };
    let version = |id: &str, stable, spaces| RoomVersion { id: id.into(), stable, knock: true, spaces, knock_spaces: spaces };
    let config = RoomConfig {
        id: "!design:example.org".into(),
        display_name: "Design".into(),
        name: Some("Design".into()),
        topic: Some("Element-style UI for Ferrune".into()),
        avatar: None,
        is_space: false,
        encrypted: true,
        tombstoned: false,
        main_address: Some("#design:example.org".into()),
        alt_addresses: Box::new(["#ferrune-design:example.org".into()]),
        local_addresses: Some(Box::new(["#design:example.org".into(), "#ferrune-design:example.org".into()])),
        listed: Some(false),
        server: "example.org".into(),
        access: Access::Spaces { spaces: Box::new(["!ferrune:example.org".into()]), knock: true },
        spaces: Box::new([
            space("!ferrune:example.org", Some("Ferrune"), true),
            space("!rustlang:example.org", Some("Rust"), false),
            space("!unknown:example.org", None, false),
        ]),
        supports_knock: true,
        supports_spaces: true,
        supports_knock_spaces: true,
        history: HistoryAccess::Shared,
        guests: Some(false),
        power: Power::Level(100),
        levels: Levels::new(|permission| match permission {
            Permission::DefaultRole | Permission::SendMessages | Permission::SendReactions | Permission::RedactOwn | Permission::Invite => 0,
            Permission::PowerLevels | Permission::ServerAcl | Permission::Encryption | Permission::History => 100,
            Permission::Widgets => 75,
            Permission::Upgrade => 150,
            _ => 50,
        }),
        users: Box::new([
            user("@alice:example.org", "Alice", 100, true),
            user("@bob:example.org", "Bob", 50, false),
            user("@carol:example.org", "Carol", 42, false),
            user("@dave:example.org", "Dave", -1, false),
        ]),
        banned: Box::new([BannedUser {
            id: "@spammer:example.org".into(),
            name: "Spammer".into(),
            avatar: None,
            reason: Some("Advertising".into()),
            by: "Bob".into(),
            can_unban: true,
        }]),
        notify: NotifyMode::MentionsAndKeywords,
        favourite: true,
        low_priority: false,
        version: "10".into(),
        versions: Some(RoomVersions { recommended: "12".into(), available: Box::new([version("7", true, false), version("10", true, true), version("11", true, true), version("12", true, true)]) }),
        predecessor: Some(RoomLink { id: "!design0:example.org".into(), via: Box::new(["example.org".into()]) }),
    };
    let mut view = room_settings::SettingsView::new(config.id.clone());
    view.tab = tab;
    view.update(config);
    session(s).features.room_settings.view = Some(Box::new(view));
}

/// The same for a public space.
fn space_settings(s: &mut State, tab: room_settings::Tab) {
    room_settings(s, tab);
    let config = settings_view(s).config.as_mut().expect("scene settings");
    config.is_space = true;
    config.encrypted = false;
    config.display_name = "Ferrune".into();
    config.access = Access::Public;
}

fn settings_view(s: &mut State) -> &mut room_settings::SettingsView {
    session(s).features.room_settings.view.as_mut().expect("scene settings")
}

fn delete_room(s: &mut State, blockers: &[&str], stage: room_settings::DeleteStage) {
    home(s);
    let room: Arc<str> = "!design:example.org".into();
    session(s).features.room_settings.delete = Some(room_settings::DeleteDialog {
        room: room.clone(),
        check: Some(DeleteCheck {
            room,
            name: "Design".into(),
            is_space: false,
            others: 5,
            blockers: blockers.iter().map(|name| Arc::from(*name)).collect(),
            allowed: true,
            server: false,
        }),
        reason: TextEdit::default(),
        stage,
    });
}

fn session(s: &mut State) -> &mut Session {
    s.session_mut().expect("scene has a session")
}

fn right(s: &mut State, panel: Panel) {
    home(s);
    session(s).room.as_mut().expect("home opens a room").right.open = panel;
}

fn members() -> Arc<[RoomMember]> {
    [
        ("@alice:example.org", "Alice", Role::Owner, false),
        ("@bob:example.org", "Bob", Role::Moderator, false),
        ("@carol:example.org", "Carol", Role::User, false),
        ("@dave:example.org", "Dave", Role::User, false),
        ("@erin:example.org", "Erin", Role::User, false),
        ("@frank:example.org", "Frank", Role::User, true),
    ]
    .into_iter()
    .map(|(id, name, role, invited)| RoomMember { user_id: id.into(), name: name.into(), avatar: None, role, invited })
    .collect()
}

fn directory() -> Box<[Member]> {
    Box::new([
        Member { user_id: "@carol:example.org".into(), name: "Carol".into(), avatar: None },
        Member { user_id: "@carlos:example.org".into(), name: "Carlos Diaz".into(), avatar: None },
        Member { user_id: "@caroline:matrix.org".into(), name: "Caroline".into(), avatar: None },
    ])
}

fn threads() -> Vector<Arc<ThreadSummary>> {
    let thread = |root: &str, sender: &str, name: &str, text: &str, replies: u32, latest: Option<(&str, &str, i64)>, minutes_ago: i64| {
        Arc::new(ThreadSummary {
            root: root.into(),
            sender: sender.into(),
            sender_name: name.into(),
            sender_avatar: None,
            text: text.into(),
            ts: now() - minutes_ago * 60_000,
            replies,
            latest: latest.map(|(name, text, ago)| ThreadReply { sender_name: name.into(), text: text.into(), ts: now() - ago * 60_000 }),
        })
    };
    [
        thread("$e3", "@bob:example.org", "Bob", "Can we look at the filter chips together?", 4, Some(("Alice", "Sure, after lunch", 1)), 6),
        thread("$t2", "@carol:example.org", "Carol", "Proposal: dark mode tokens", 12, Some(("Dave", "+1 on the contrast fix", 40)), 300),
        thread("$t3", "@erin:example.org", "Erin", "Release notes draft", 1, Some(("Bob", "Looks good!", 2000)), 3000),
    ]
    .into_iter()
    .collect()
}

/// The thread panel open on Bob's question, with its root's summary in the room.
fn thread(s: &mut State) {
    right(s, Panel::Thread);
    let room = session(s).room.as_mut().expect("home opens a room");
    room.right.threads = threads();
    let root = message("e3", "@bob:example.org", "Bob", 6, "Can we look at the filter chips together?");
    let index = room.items.iter().position(|row| crate::app::event(row).is_some_and(|e| &*e.id == "e3")).expect("e3 in home");
    room.items.set(index, Arc::new(TimelineRow::Event(Box::new(EventRow { thread: Some(ThreadInfo { replies: 3, latest: Some("Alice: Sure, after lunch".into()) }), ..root.clone() }))));
    let mut view = RoomView::new("$e3".into(), true);
    view.items = [
        TimelineRow::Event(Box::new(root)),
        TimelineRow::Event(Box::new(message("t1", "@carol:example.org", "Carol", 5, "I can join too"))),
        TimelineRow::Event(Box::new(message("t2", "@bob:example.org", "Bob", 4, "Great, 2pm then?"))),
        TimelineRow::Event(Box::new(message("t3", "@alice:example.org", "Alice", 1, "Sure, after lunch"))),
    ]
    .into_iter()
    .map(Arc::new)
    .collect();
    view.pagination = Pagination::ReachedStart;
    view.composer = TextEdit::new("See you there");
    room.right.thread = Some(Box::new(view));
}

/// Two spaces in the space bar, the first selected with its home open.
fn spaces(s: &mut State) {
    home(s);
    let session = session(s);
    let space = |id: &str, name: &str, rooms: u32, unread: u64, mentions: u64| SpaceSummary {
        id: id.into(),
        name: name.into(),
        avatar: None,
        level: 0,
        rooms,
        unread,
        mentions,
    };
    session.spaces = Arc::new([space("!ferrune:example.org", "Ferrune", 4, 3, 1), space("!rustlang:example.org", "Rust", 12, 5, 0)]);
    session.space = Some("!ferrune:example.org".into());
    session.room = None;
    session.selected = None;
    let child = |id: &str, name: &str, topic: &str, members: u64, joined: bool, is_space: bool, suggested: bool| SpaceChild {
        id: id.into(),
        name: name.into(),
        topic: Some(topic.into()),
        avatar: None,
        members,
        joined,
        is_space,
        suggested,
        via: Box::new(["example.org".into()]),
    };
    session.space_home = Some(SpaceHome {
        id: "!ferrune:example.org".into(),
        name: "Ferrune".into(),
        topic: Some("A Rust Matrix client in the style of Element".into()),
        avatar: None,
        members: 42,
        children: Box::new([
            child("!design:example.org", "Design", "Element-style UI for Ferrune", 6, true, false, true),
            child("!ops:example.org", "Ops", "Builds and releases", 4, true, false, false),
            child("!announce:example.org", "Announcements", "News about Ferrune", 40, false, false, true),
            child("!contrib:example.org", "Contributors", "Rooms for contributors", 18, false, true, false),
        ]),
        loading: false,
        end_reached: true,
    });
}

fn credentials(s: &mut State) {
    let mut login = Login::new(None);
    login.step = LoginStep::Credentials;
    login.info = Some(ServerInfo { server: "https://matrix.example.org/".into(), password: true, oauth: true });
    login.user = TextEdit::new("alice");
    s.phase = Phase::Login(Box::new(login));
}

fn summary(id: &str, name: &str, preview: &str, sender: Option<&str>, minutes_ago: i64, unread: u64, mentions: u64) -> Arc<RoomSummary> {
    Arc::new(RoomSummary {
        id: id.into(),
        name: name.into(),
        avatar: None,
        is_dm: sender.is_none(),
        is_invite: false,
        is_space: false,
        encrypted: true,
        favourite: false,
        low_priority: false,
        marked_unread: false,
        has_call: false,
        unread_messages: unread,
        unread_mentions: mentions,
        unread_notifications: unread,
        notify: NotifyMode::Default,
        latest: Some(LatestPreview { sender: sender.map(Arc::from), text: ferrune_core::one_line(preview), ts: now() - minutes_ago * 60_000, failed: false }),
    })
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn message(id: &str, sender: &str, name: &str, minutes_ago: i64, body: &str) -> EventRow {
    EventRow {
        id: id.into(),
        item: ItemKey::preview(id),
        event_id: Some(format!("${id}").into()),
        sender: sender.into(),
        sender_name: name.into(),
        sender_avatar: None,
        own: sender == "@alice:example.org",
        ts: now() - minutes_ago * 60_000,
        content: Content::Text { kind: TextKind::Text, body: RichText::plain_text(body), only_emoji: false },
        reply: None,
        thread: None,
        reactions: Box::new([]),
        receipts: Arc::new([]),
        edited: false,
        send: SendState::Remote,
        shield: Shield::None,
        editable: sender == "@alice:example.org",
        can_reply: true,
    }
}

fn home(s: &mut State) {
    let rooms: Vector<Arc<RoomSummary>> = [
        summary("!design:example.org", "Design", "Shipped the new room list 🎉", Some("Bob"), 2, 3, 1),
        summary("!bob:example.org", "Bob", "Lunch at 1?", None, 14, 1, 0),
        summary("!rust:example.org", "Rust Matrix SDK", "Timeline pagination is in", Some("Carol"), 55, 0, 0),
        summary("!ops:example.org", "Ops", "Deploy checklist:\n- migrate database\n- roll web tier\n- flush caches\n- verify health checks\n- announce in #general", Some("Dave"), 180, 0, 0),
        summary("!carol:example.org", "Carol", "Thanks!", None, 60 * 26, 0, 0),
        summary("!random:example.org", "Random", "🐈", Some("Erin"), 60 * 24 * 3, 0, 0),
        summary("!books:example.org", "Book club", "Next pick: Piranesi", Some("Frank"), 60 * 24 * 12, 0, 0),
    ]
    .into_iter()
    .collect();

    let mut reply = message("e4", "@alice:example.org", "Alice", 3, "Yes! Let's review it at the sync tomorrow.");
    reply.reply = Some(ReplyPreview {
        event_id: "$e3".into(),
        sender_name: Some("Bob".into()),
        sender_avatar: None,
        text: Some("Can we look at the filter chips together?".into()),
    });
    let mut reacted = message("e5", "@bob:example.org", "Bob", 2, "Shipped the new room list 🎉");
    reacted.reactions = Box::new([
        Reaction { key: "🎉".into(), count: 3, mine: true, senders: Box::new(["@alice:example.org".into()]) },
        Reaction { key: "👍".into(), count: 1, mine: false, senders: Box::new(["@carol:example.org".into()]) },
    ]);
    reacted.receipts = Arc::new([
        ReadReceipt { user: "@carol:example.org".into(), ts: Some(now() - 60_000) },
        ReadReceipt { user: "@dave:example.org".into(), ts: None },
    ]);
    let items: Vector<Arc<TimelineRow>> = [
        TimelineRow::Start,
        TimelineRow::DateDivider { ts: now() - 60 * 60_000 },
        TimelineRow::Event(Box::new(EventRow {
            content: Content::State("Carol joined the room".into()),
            ..message("e1", "@carol:example.org", "Carol", 50, "")
        })),
        TimelineRow::Event(Box::new(message("e3", "@bob:example.org", "Bob", 6, "Can we look at the filter chips together?"))),
        TimelineRow::Event(Box::new(message("e3b", "@bob:example.org", "Bob", 5, "The unread one feels a bit heavy in dark mode."))),
        TimelineRow::Event(Box::new(reply)),
        TimelineRow::Event(Box::new(reacted)),
    ]
    .into_iter()
    .map(Arc::new)
    .collect();

    s.phase = Phase::Session(Box::new(Session {
        account: Account { user_id: "@alice:example.org".into(), device_id: "FERRUNE".into(), display_name: Some("Alice".into()), avatar: None },
        sync: SyncStatus::Running,
        rooms,
        rooms_version: 1,
        room_count: Some(7),
        filter: RoomFilter::All,
        search: TextEdit::default(),
        visible_rooms: Vec::new(),
        visible_range: (0, 20),
        room_menu: None,
        selected: Some("!design:example.org".into()),
        room: Some(RoomView {
            id: "!design:example.org".into(),
            details: Some(RoomDetails {
                id: "!design:example.org".into(),
                name: "Design".into(),
                topic: Some("Element-style UI for Ferrune".into()),
                avatar: None,
                encrypted: true,
                is_dm: false,
                joined_members: 6,
                can_send: true,
                can_redact_others: false,
                is_invite: false,
                inviter: None,
                tombstoned: false,
                successor: None,
                predecessor: None,
                left: false,
                is_space: false,
                public: false,
                alias: Some("#design:example.org".into()),
                favourite: false,
                low_priority: false,
                notify: NotifyMode::Default,
                pinned: Box::new([]),
                perms: Permissions { invite: true, kick: true, ban: true, edit_details: true, pin: true },
            }),
            items,
            version: 1,
            pagination: Pagination::ReachedStart,
            typing: Typing { names: Box::new(["Carol".into()]) },
            composer: TextEdit::default(),
            mode: ComposerMode::Normal,
            at_bottom: true,
            hover: None,
            menu: None,
            receipts_hover: None,
            receipts_dialog: None,
            profiles: [
                ("@carol:example.org", "Carol"),
                ("@dave:example.org", "Dave"),
            ]
            .into_iter()
            .map(|(id, name)| (Arc::from(id), Some(Member { user_id: id.into(), name: name.into(), avatar: None })))
            .collect(),
            typing_sent: false,
            autocomplete: None,
            drop_hover: false,
            is_thread: false,
            right: RightPanel::default(),
        }),
        security: Security::default(),
        verification: None,
        dialog: None,
        account_menu: false,
        emoji: EmojiState::default(),
        lightbox: None,
        settings: None,
        settings_data: SettingsData::default(),
        spaces: Arc::new([]),
        space: None,
        space_home: None,
        compose_menu: false,
        room_dialog: None,
        switcher: None,
        features: Default::default(),
    }));
}

/// The settings dialog on `tab`, with what the engine reports for a password account.
fn settings(s: &mut State, tab: Tab) {
    home(s);
    let session = session(s);
    session.security = Security { trust: DeviceTrust::Verified, recovery: Recovery::Enabled, backup_enabled: true, has_other_devices: true };
    session.settings_data = SettingsData {
        account: Some(AccountInfo {
            homeserver: "https://matrix.example.org/".into(),
            oauth: false,
            account_page: false,
            can_change_password: true,
            cross_signing: CrossSigning { master: true, self_signing: true, user_signing: true },
        }),
        devices: Some(Arc::from([
            Device { id: "FERRUNE".into(), name: Some("Ferrune (Linux)".into()), last_seen_ts: Some(now()), last_seen_ip: Some("192.0.2.10".into()), verified: true, current: true },
            Device { id: "PHONEXYZ".into(), name: Some("Element X (Android)".into()), last_seen_ts: Some(now() - 3 * 3_600_000), last_seen_ip: Some("198.51.100.4".into()), verified: true, current: false },
            Device { id: "OLDWEB".into(), name: Some("app.element.io: Firefox on Windows".into()), last_seen_ts: Some(now() - 40 * 86_400_000), last_seen_ip: None, verified: false, current: false },
        ])),
        push: Some(PushSettings {
            enabled: true,
            direct_all: true,
            group_all: false,
            user_mentions: true,
            room_mentions: true,
            invites: true,
            calls: true,
            keywords: Arc::from([Arc::from("ferrune"), Arc::from("release")]),
        }),
        ignored: Arc::from([Arc::from("@spammer:example.org")]),
    };
    session.settings = Some(Box::new(SettingsView {
        tab,
        display_name: TextEdit::new("Alice"),
        keyword: TextEdit::default(),
        form: None,
        busy: None,
        error: None,
    }));
}
