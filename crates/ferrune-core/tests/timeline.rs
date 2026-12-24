//! End-to-end tests of the message list: jumping to events, history around them, the way back to
//! the live timeline and the read marker, against the local homeserver.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test timeline -- --ignored
//! ```

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::{sync::Arc, time::Duration};

use ferrune_core::{
    Command, JoinRule, Jump, Landing, NewRoom, SyncStatus,
    vm::{EventRow, Pagination, TimelineRow},
};
use matrix_sdk::ruma::RoomId;
use support::{Device, Model, User, text_of};

/// Alice's device and Bob's, both in a new room.
fn room_of_two(encrypted: bool) -> (Device, Device, User, Arc<str>) {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    a.send(Command::CreateRoom(NewRoom {
        name: "History".into(),
        topic: String::new(),
        join_rule: JoinRule::Invite,
        encrypted,
        space: false,
        parent: None,
        invite: Box::new([bob.id.as_str().into()]),
    }));
    let room = a.wait("new room", |m| m.navigations.first().cloned());
    b.wait("invite", |m| m.summary(&room).filter(|r| r.is_invite).map(drop));
    b.send(Command::JoinRoom(room.clone()));
    b.wait("joined", |m| m.summary(&room).filter(|r| !r.is_invite).map(drop));
    a.send(Command::OpenRoom(room.clone()));
    a.wait("Bob joined", |m| m.room.as_ref().filter(|d| d.joined_members == 2).map(drop));
    (a, b, alice, room)
}

fn say(device: &Device, body: impl Into<ferrune_core::MessageBody>) {
    device.send(Command::Send { body: body.into(), reply_to: None, mentions: Box::new([]) });
}

/// Sends `{word} {n}` for every `n` in `range` and returns their event IDs.
fn say_all(device: &mut Device, room: &str, word: &str, range: std::ops::Range<usize>) -> Vec<Arc<str>> {
    range
        .map(|n| {
            let body = format!("{word} {n}");
            say(device, body.as_str());
            device.wait(&body, |m| m.message(room, &body).and_then(|e| e.event_id.clone()))
        })
        .collect()
}

/// The numbers of the `message {n}` rows, in order.
fn numbers(model: &Model, room: &str) -> Vec<usize> {
    model.events(room).filter_map(|e| text_of(e)?.strip_prefix("message ")?.parse().ok()).collect()
}

/// The loaded messages follow one another without a gap, duplicate or stray; the first and last.
fn contiguous(model: &Model, room: &str) -> (usize, usize) {
    let numbers = numbers(model, room);
    assert!(numbers.windows(2).all(|pair| pair[1] == pair[0] + 1), "messages out of order: {numbers:?}");
    (*numbers.first().expect("messages"), *numbers.last().expect("messages"))
}

/// Shows history around `event` and waits for it.
fn jump(device: &mut Device, room: &Arc<str>, event: &Arc<str>) {
    device.send(Command::JumpTo { room: room.clone(), event: event.clone() });
    let jumps = device.model.jumps.len();
    device.wait("history around the event", |m| {
        assert_eq!(m.jumps.get(jumps), None, "the event isn't in the live timeline");
        let landed = matches!(&m.shown.landing, Some(Landing::Event { event: at, highlight: true }) if at == event);
        (!m.shown.live && landed && m.by_event_id(room, event).is_some()).then_some(())
    });
}

/// Runs `f` while `device` is offline. Back online it learns of the newest messages only, and
/// has to load what it missed before them.
fn offline<T>(device: &mut Device, f: impl FnOnce() -> T) -> T {
    device.restart();
    let out = f();
    device.send(Command::Restore);
    device.wait("sync after being offline", |m| (m.sync == Some(SyncStatus::Running)).then_some(()));
    out
}

fn back_to_live(device: &mut Device) {
    device.send(Command::JumpToLatest);
    device.wait("live timeline", |m| m.shown.live.then_some(()));
}

/// The first unread message: the one by someone else after the event marked as fully read.
fn first_unread(model: &Model, room: &str) -> Option<EventRow> {
    let marker = model.shown.read_marker.as_ref()?;
    model.events(room).skip_while(|e| e.event_id.as_ref() != Some(marker)).skip(1).find(|e| !e.own).cloned()
}

#[test]
#[ignore = "needs local homeserver"]
fn jump_into_history_and_back() {
    let (mut a, mut b, alice, room) = room_of_two(true);
    let ids = offline(&mut b, || say_all(&mut a, &room, "message", 0..120));
    b.wait("the last message in the list", |m| {
        m.summary(&room).filter(|r| r.latest.as_ref().is_some_and(|l| &*l.text == "message 119")).map(drop)
    });

    b.send(Command::OpenRoom(room.clone()));
    b.wait("newest message", |m| m.message(&room, "message 119").map(drop));
    assert!(b.model.shown.live);
    assert!(b.model.by_event_id(&room, &ids[30]).is_none(), "message 30 isn't loaded");

    // Into history, then on in both directions.
    jump(&mut b, &room, &ids[30]);
    let (first, last) = contiguous(&b.model, &room);
    assert!(first < 30 && 30 < last && last < 119, "messages {first} to {last} are around it");
    while b.model.message(&room, "message 0").is_none() {
        let before = contiguous(&b.model, &room).0;
        b.send(Command::Paginate);
        b.wait("older messages", |m| numbers(m, &room).first().filter(|first| **first < before).map(drop));
    }
    b.send(Command::PaginateNewer);
    b.wait("newer messages", |m| numbers(m, &room).last().filter(|now| **now > last).map(drop));
    b.wait("word of the page", |m| (m.shown.pages[1] == 1).then_some(()));
    contiguous(&b.model, &room);

    // What arrives meanwhile stays out of history and is there on return.
    say(&a, "message 120");
    b.wait("the new message in the list", |m| {
        m.summary(&room).filter(|r| r.latest.as_ref().is_some_and(|l| &*l.text == "message 120")).map(drop)
    });
    b.settle(Duration::from_millis(300));
    assert!(b.model.message(&room, "message 120").is_none(), "it isn't next in history");
    back_to_live(&mut b);
    assert_eq!(b.model.shown.landing, Some(Landing::Latest));
    assert!(b.model.message(&room, "message 120").is_some());
    assert_eq!(contiguous(&b.model, &room).1, 120);
    say(&a, "message 121");
    b.wait("live messages go on", |m| m.message(&room, "message 121").map(drop));

    // The later of two jumps wins, and neither's rows mix with the other's.
    b.send(Command::JumpTo { room: room.clone(), event: ids[5].clone() });
    jump(&mut b, &room, &ids[60]);
    b.settle(Duration::from_secs(1));
    assert!(b.model.by_event_id(&room, &ids[60]).is_some());
    contiguous(&b.model, &room);

    // Sending returns to the newest messages.
    say(&b, "I'm back");
    b.wait("own message in the live timeline", |m| m.message(&room, "I'm back").filter(|_| m.shown.live).map(drop));

    // History read to its end goes on in the live timeline, at the message it ended with.
    jump(&mut b, &room, &ids[70]);
    while b.model.shown.newer != Pagination::ReachedStart {
        b.send(Command::PaginateNewer);
        b.wait("a page", |m| (m.shown.newer == Pagination::Loading).then_some(()));
        b.wait("the page's end", |m| (m.shown.newer != Pagination::Loading).then_some(()));
    }
    let end = b.wait("the end of history", |m| m.message(&room, "I'm back").and_then(|e| e.event_id.clone()));
    b.send(Command::ContinueLive);
    b.wait("live timeline", |m| m.shown.live.then_some(()));
    assert_eq!(b.model.shown.landing, Some(Landing::Event { event: end, highlight: false }));

    // An event that doesn't exist leaves the message list alone.
    let shown = b.model.shown.generation;
    b.send(Command::JumpTo { room: room.clone(), event: "$doesnotexist".into() });
    b.wait("failure", |m| matches!(m.jumps.last(), Some(Jump::Failed(_))).then_some(()));
    assert_eq!(b.model.shown.generation, shown);

    // An edit leads to its message. With no room open, the jump opens it.
    let edit = alice.with_client(async |client| {
        client.sync_once(Default::default()).await.expect("helper sync");
        let content = serde_json::json!({
            "msgtype": "m.text", "body": "* message 119",
            "m.new_content": { "msgtype": "m.text", "body": "message 119" },
            "m.relates_to": { "rel_type": "m.replace", "event_id": &*ids[119] },
        });
        let room = client.get_room(&RoomId::parse(&*room).expect("room id")).expect("Alice's room");
        room.send_raw("m.room.message", content).await.expect("edit").response.event_id.to_string()
    });
    b.send(Command::CloseRoom);
    b.wait("closed", |m| m.room.is_none().then_some(()));
    let jumps = b.model.jumps.len();
    b.send(Command::JumpTo { room: room.clone(), event: edit.as_str().into() });
    // Whether the live timeline still has it depends on how the edit synced.
    let message = Landing::Event { event: ids[119].clone(), highlight: true };
    b.wait("the edited message", |m| {
        let landed = m.jumps.get(jumps) == Some(&Jump::Here(message.clone())) || m.shown.landing.as_ref() == Some(&message);
        (landed && m.by_event_id(&room, &ids[119]).is_some()).then_some(())
    });
}

#[test]
#[ignore = "needs local homeserver"]
fn read_marker_shows_where_unread_messages_begin() {
    let (mut a, mut b, _, room) = room_of_two(false);
    let ids = say_all(&mut a, &room, "message", 0..3);
    b.send(Command::OpenRoom(room.clone()));
    b.wait("message 2", |m| m.by_event_id(&room, &ids[2]).map(drop));
    b.send(Command::MarkFullyRead);
    b.wait("read marker", |m| (m.shown.read_marker.as_ref() == Some(&ids[2])).then_some(()));
    assert!(first_unread(&b.model, &room).is_none(), "nothing is unread");
    b.send(Command::CloseRoom);

    // Three messages arrive while the room is closed: it opens with the marker before them.
    let unread = offline(&mut b, || say_all(&mut a, &room, "message", 3..6));
    b.wait("unread messages", |m| m.summary(&room).filter(|r| r.latest.as_ref().is_some_and(|l| &*l.text == "message 5")).map(drop));
    b.send(Command::OpenRoom(room.clone()));
    b.wait("unread messages in the room", |m| m.by_event_id(&room, &unread[2]).map(drop));
    // The sync brought only the newest of them; the UI too loads more of so few rows.
    b.send(Command::Paginate);
    b.wait("the last read message", |m| m.by_event_id(&room, &ids[2]).map(drop));
    b.wait("the first unread message", |m| first_unread(m, &room).filter(|e| e.event_id.as_ref() == Some(&unread[0])).map(drop));
    b.wait("unread count of the open room", |m| m.room.as_ref().filter(|d| d.unread_messages == 3).map(drop));

    // A read receipt clears the count but leaves the marker; marking as fully read moves it.
    b.send(Command::MarkRead);
    b.wait("nothing unread", |m| m.room.as_ref().filter(|d| d.unread_messages == 0).map(drop));
    b.settle(Duration::from_millis(500));
    assert_eq!(first_unread(&b.model, &room).and_then(|e| e.event_id), Some(unread[0].clone()));
    b.send(Command::MarkFullyRead);
    b.wait("moved marker", |m| (m.shown.read_marker.as_ref() == Some(&unread[2]) && first_unread(m, &room).is_none()).then_some(()));
    a.wait("Bob's receipt", |m| m.by_event_id(&room, &unread[2]).filter(|e| !e.receipts.is_empty()).map(drop));
    b.send(Command::CloseRoom);

    // So many that the marker isn't loaded: the way to it leads through history.
    let many = offline(&mut b, || say_all(&mut a, &room, "message", 6..100));
    b.wait("many unread messages", |m| {
        m.summary(&room).filter(|r| r.latest.as_ref().is_some_and(|l| &*l.text == "message 99")).map(drop)
    });
    b.send(Command::OpenRoom(room.clone()));
    b.wait("newest message", |m| m.by_event_id(&room, &many[93]).map(drop));
    assert!(first_unread(&b.model, &room).is_none());
    assert_eq!(b.model.shown.read_marker.as_ref(), Some(&unread[2]));
    b.send(Command::JumpToUnread);
    b.wait("history", |m| (!m.shown.live && m.shown.landing == Some(Landing::FirstUnread)).then_some(()));
    assert_eq!(first_unread(&b.model, &room).and_then(|e| e.event_id), Some(many[0].clone()));
}

#[test]
#[ignore = "needs local homeserver"]
fn thread_replies_and_links() {
    let (mut a, mut b, _, room) = room_of_two(true);
    let root = say_all(&mut a, &room, "message", 0..1).remove(0);
    a.send(Command::OpenThread(root.clone()));
    a.wait("thread", |m| m.thread_timelines.get(&root).map(drop));
    a.send(Command::Thread(Box::new(Command::Send { body: "In the thread".into(), reply_to: None, mentions: Box::new([]) })));
    let reply = a.wait("reply", |m| {
        m.thread_timelines.get(&root)?.iter().find_map(|row| match &**row {
            TimelineRow::Event(e) if text_of(e).as_deref() == Some("In the thread") => e.event_id.clone(),
            _ => None,
        })
    });

    // Opens the room, and names the thread to open.
    b.wait("reply counted", |m| m.summary(&room).filter(|r| r.latest.is_some()).map(drop));
    b.send(Command::JumpTo { room: room.clone(), event: reply.clone() });
    let jump = b.wait("jump", |m| m.jumps.first().cloned());
    assert_eq!(jump, Jump::Thread { root: root.clone(), event: reply });
    assert!(b.model.shown.live);

    b.send(Command::OpenLink(format!("https://matrix.to/#/{room}/{root}?via=localhost")));
    let link = b.wait("link", |m| m.event_links.first().cloned());
    assert_eq!(link, (room.clone(), root.clone()));
    let uri = format!("matrix:roomid/{}/e/{}", room.trim_start_matches('!'), root.trim_start_matches('$'));
    b.send(Command::OpenLink(uri));
    assert_eq!(b.wait("matrix: link", |m| m.event_links.get(1).cloned()), (room, root));
}
