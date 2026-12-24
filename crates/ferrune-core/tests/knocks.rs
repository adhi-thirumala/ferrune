//! End-to-end tests of asking to join rooms, answering those requests, previews and the room
//! directory's filters against the local homeserver.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test knocks -- --ignored
//! ```

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::{sync::Arc, time::Duration};

use ferrune_core::{
    Command, JoinRule, KnockRequest, NewRoom, RoomNetworkChoice, RoomSettingsRequest, RoomTypeFilterChoice, vm::Content,
};
use support::{Device, User};

fn knock_room(name: &str) -> NewRoom {
    NewRoom {
        name: name.into(),
        topic: "Ask and see".into(),
        join_rule: JoinRule::Knock,
        encrypted: false,
        space: false,
        parent: None,
        invite: Box::new([]),
    }
}

fn public_room(name: &str, space: bool) -> NewRoom {
    NewRoom {
        name: name.into(),
        topic: String::new(),
        join_rule: JoinRule::Public,
        encrypted: false,
        space,
        parent: None,
        invite: Box::new([]),
    }
}

/// Sends `command` and waits for the room it navigates to.
fn navigate(device: &mut Device, command: Command) -> Arc<str> {
    let seen = device.model.navigations.len();
    device.send(command);
    device.wait("navigation", |m| m.navigations.get(seen).cloned())
}

#[test]
#[ignore = "needs local homeserver"]
fn knock_approve_deny_and_cancel() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let carol = User::register("carol");
    let dave = User::register("dave");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let mut c = Device::login("carol", &carol);
    let mut d = Device::login("dave", &dave);

    let room = navigate(&mut a, Command::CreateRoom(knock_room("Knock Room")));
    a.send(Command::OpenRoom(room.clone()));
    a.wait("created knock room", |m| m.room.as_ref().filter(|details| details.id == room && !details.public).map(drop));

    // Opening the room's link shows a preview that offers asking to join.
    b.send(Command::OpenLink(format!("https://matrix.to/#/{room}?via=localhost")));
    let preview = b.wait("knock room preview", |m| m.knock_previews.iter().rev().find(|preview| preview.id == room).cloned());
    assert_eq!(preview.name.as_ref(), "Knock Room");
    assert_eq!(preview.join_rule, JoinRule::Knock);
    assert!(preview.can_knock, "the preview offers asking to join");
    assert!(!preview.can_join, "a knock room can't be joined directly");
    assert_eq!(preview.topic.as_deref(), Some("Ask and see"));

    // So does a link to a message in it.
    let seen = b.model.knock_previews.len();
    b.send(Command::OpenLink(format!("https://matrix.to/#/{room}/$message?via=localhost")));
    let from_message = b.wait("preview from a message link", |m| m.knock_previews.get(seen).cloned());
    assert_eq!(from_message.id, room);
    assert!(b.model.event_links.is_empty(), "there is no message to show yet");

    // Bob asks to join with a message; the room shows his request.
    b.send(Command::Knock(KnockRequest::Knock {
        room: room.to_string(),
        reason: Some("Let me in, please".into()),
        via: Box::new(["localhost".into()]),
    }));
    b.wait("knocked room in the list", |m| m.summary(&room).filter(|summary| summary.knocked).map(drop));
    let requests = a.wait("Alice sees Bob's request", |m| {
        m.knock_requests.get(&room)?.iter().find(|request| *request.user_id == *bob.id).cloned()
    });
    assert_eq!(requests.reason.as_deref(), Some("Let me in, please"));
    assert!(!requests.seen);
    assert!(requests.ts.is_some(), "the request carries its timestamp");
    a.wait("knock event keeps its state text in the timeline", |m| {
        m.events(&room)
            .any(|event| matches!(&event.content, Content::State { text, .. } if text.contains("requested to join")))
            .then_some(())
    });

    // Marking it seen keeps it listed, marked as seen.
    a.send(Command::Knock(KnockRequest::MarkSeen { room: room.clone(), user: bob.id.as_str().into() }));
    a.wait("request marked seen", |m| {
        m.knock_requests.get(&room)?.iter().find(|request| *request.user_id == *bob.id && request.seen).map(drop)
    });

    // Approving invites Bob; he accepts the invite and joins.
    a.send(Command::Knock(KnockRequest::Approve { room: room.clone(), user: bob.id.as_str().into() }));
    b.wait("invite after approval", |m| m.summary(&room).filter(|summary| summary.is_invite).map(drop));
    b.wait("accepted answer", |m| {
        m.knock_answers.iter().any(|(answered, accepted)| *answered == room && *accepted).then_some(())
    });
    a.wait("request cleared after approval", |m| {
        m.knock_requests.get(&room)?.iter().all(|request| *request.user_id != *bob.id).then_some(())
    });
    b.send(Command::JoinRoom(room.clone()));
    b.wait("Bob joined", |m| m.summary(&room).filter(|summary| !summary.is_invite && !summary.knocked).map(drop));

    // Denying Carol removes her from the room and reports the denial to her.
    c.send(Command::Knock(KnockRequest::Knock { room: room.to_string(), reason: None, via: Box::new(["localhost".into()]) }));
    c.wait("Carol knocked", |m| m.summary(&room).filter(|summary| summary.knocked).map(drop));
    a.wait("Alice sees Carol's request", |m| {
        m.knock_requests.get(&room)?.iter().any(|request| *request.user_id == *carol.id).then_some(())
    });
    a.send(Command::Knock(KnockRequest::Deny { room: room.clone(), user: carol.id.as_str().into(), ban: false }));
    c.wait("denied answer", |m| {
        m.knock_answers.iter().any(|(answered, accepted)| *answered == room && !*accepted).then_some(())
    });
    c.wait("Carol out of the room", |m| m.summary(&room).is_none().then_some(()));

    // Cancelling Dave's request withdraws it without reporting a denial.
    d.send(Command::Knock(KnockRequest::Knock { room: room.to_string(), reason: None, via: Box::new(["localhost".into()]) }));
    d.wait("Dave knocked", |m| m.summary(&room).filter(|summary| summary.knocked).map(drop));
    d.send(Command::Knock(KnockRequest::Cancel { room: room.clone() }));
    d.wait("request cancelled", |m| m.summary(&room).is_none().then_some(()));

    // Nor does leaving the room asked for.
    d.send(Command::Knock(KnockRequest::Knock { room: room.to_string(), reason: None, via: Box::new(["localhost".into()]) }));
    d.wait("Dave knocked again", |m| m.summary(&room).filter(|summary| summary.knocked).map(drop));
    d.send(Command::RoomSettings(RoomSettingsRequest::Leave { room: room.clone(), reason: None, forget: false }));
    d.wait("request withdrawn", |m| m.summary(&room).is_none().then_some(()));
    d.settle(Duration::from_millis(600));
    assert!(
        !d.model.knock_answers.iter().any(|(answered, accepted)| *answered == room && !*accepted),
        "cancelling your own request isn't a denial"
    );
}

#[test]
#[ignore = "needs local homeserver"]
fn directory_filters_rooms_and_spaces() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);

    // Names of their own: the directory lists the rooms of earlier runs too, by page.
    let name = format!("Directory of {}", alice.id.trim_start_matches('@').split(':').next().unwrap());
    let room = navigate(&mut a, Command::CreateRoom(public_room(&format!("{name} Room"), false)));
    let space = navigate(&mut a, Command::CreateRoom(public_room(&format!("{name} Space"), true)));

    b.send(Command::DirectoryNetworks);
    let networks = b.wait("directory networks", |m| m.directory_networks.clone());
    assert!(networks.iter().all(|network| !network.instance_id.is_empty()));

    b.send(Command::SearchPublicRooms {
        query: name.clone(),
        server: None,
        since: None,
        network: RoomNetworkChoice::Matrix,
        room_type: RoomTypeFilterChoice::Rooms,
    });
    let rooms = b.wait("room-only directory search", |m| {
        (m.public_room_type == Some(RoomTypeFilterChoice::Rooms))
            .then(|| m.public_rooms.as_ref().map(|(_, rooms)| rooms.clone()))
            .flatten()
            .filter(|rooms| rooms.iter().any(|listed| listed.id == room))
    });
    assert!(rooms.iter().all(|listed| !listed.is_space), "rooms only");
    assert!(rooms.iter().all(|listed| listed.id != space));
    let listed = rooms.iter().find(|listed| listed.id == room).expect("the public room is listed");
    assert_eq!(listed.join_rule, JoinRule::Public);
    assert_eq!(*listed.name, *format!("{name} Room"));

    b.send(Command::SearchPublicRooms {
        query: name.clone(),
        server: None,
        since: None,
        network: RoomNetworkChoice::Matrix,
        room_type: RoomTypeFilterChoice::Spaces,
    });
    let spaces = b.wait("space-only directory search", |m| {
        (m.public_room_type == Some(RoomTypeFilterChoice::Spaces))
            .then(|| m.public_rooms.as_ref().map(|(_, rooms)| rooms.clone()))
            .flatten()
            .filter(|rooms| rooms.iter().any(|listed| listed.id == space))
    });
    assert!(spaces.iter().all(|listed| listed.is_space), "spaces only");
    assert!(spaces.iter().all(|listed| listed.id != room));

    b.send(Command::SearchPublicRooms {
        query: name.clone(),
        server: None,
        since: None,
        network: RoomNetworkChoice::Matrix,
        room_type: RoomTypeFilterChoice::All,
    });
    let all = b.wait("unfiltered directory search", |m| {
        (m.public_room_type == Some(RoomTypeFilterChoice::All))
            .then(|| m.public_rooms.as_ref().map(|(_, rooms)| rooms.clone()))
            .flatten()
            .filter(|rooms| rooms.iter().any(|listed| listed.id == room) && rooms.iter().any(|listed| listed.id == space))
    });
    assert!(all.iter().any(|listed| listed.id == room && !listed.is_space));
    assert!(all.iter().any(|listed| listed.id == space && listed.is_space));
}
