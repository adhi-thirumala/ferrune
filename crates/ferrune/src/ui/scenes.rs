//! Named states for headless snapshots (`ferrune --snap out.png --scene home`).

use std::sync::Arc;

use ferrune_core::{
    ServerInfo, SyncStatus,
    vm::{
        Account, Content, EventRow, ItemKey, LatestPreview, NotifyMode, Pagination, Reaction, ReplyPreview, RichText,
        RoomDetails, RoomFilter, RoomSummary, Security, SendState, Shield, TextKind, TimelineRow, Typing, Verification,
    },
};
use imbl::Vector;
use rune::TextEdit;

use crate::app::{ComposerMode, Dialog, Login, LoginStep, Phase, RoomView, Session, State};

pub const SCENES: &[(&str, fn(&mut State))] = &[
    ("login", |s| s.phase = Phase::Login(Box::new(Login::new(None)))),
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
    ("reply", |s| {
        home(s);
        let room = session(s).room.as_mut().expect("home opens a room");
        room.mode = ComposerMode::Reply(room.items[3].clone());
        room.composer = TextEdit::new("Sounds good, see you there");
    }),
];

fn session(s: &mut State) -> &mut Session {
    s.session_mut().expect("scene has a session")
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
        latest: Some(LatestPreview { sender: sender.map(Arc::from), text: preview.into(), ts: now() - minutes_ago * 60_000, failed: false }),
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
        receipts: Box::new([]),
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
        summary("!ops:example.org", "Ops", "Deploy finished", Some("Dave"), 180, 0, 0),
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
            typing_sent: false,
        }),
        security: Security::default(),
        verification: None,
        dialog: None,
        account_menu: false,
    }));
}
