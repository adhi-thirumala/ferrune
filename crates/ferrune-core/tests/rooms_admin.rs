//! End-to-end tests of threads, spaces and room management against the local homeserver.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test rooms_admin -- --ignored
//! ```

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::sync::Arc;

use ferrune_core::{
    Command, JoinRule, Moderation, NewRoom, Role, RoomEdit, RoomNetworkChoice, RoomSettingsRequest, RoomTypeFilterChoice,
    vm::NotifyMode,
};
use support::{Device, User, text_of};

fn new_room(name: &str) -> NewRoom {
    NewRoom {
        name: name.into(),
        topic: String::new(),
        join_rule: JoinRule::Invite,
        encrypted: true,
        space: false,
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
fn create_invite_join_moderate_and_configure() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);

    let room = navigate(&mut a, Command::CreateRoom(NewRoom { topic: "Plans".into(), ..new_room("Team") }));
    a.send(Command::OpenRoom(room.clone()));
    // Details refresh as the new room's state syncs in.
    let details = a.wait("created room details", |m| {
        m.room.clone().filter(|d| d.id == room && &*d.name == "Team" && d.topic.as_deref() == Some("Plans") && d.encrypted)
    });
    assert!(!details.public);
    assert!(details.perms.invite && details.perms.kick && details.perms.ban && details.perms.edit_details && details.perms.pin);

    a.send(Command::Invite { room: room.clone(), user: bob.id.as_str().into() });
    b.wait("invite", |m| m.summary(&room).filter(|r| r.is_invite).map(drop));
    b.send(Command::JoinRoom(room.clone()));
    b.wait("joined", |m| m.summary(&room).filter(|r| !r.is_invite).map(drop));

    a.send(Command::LoadMembers);
    let members = a.wait("both members", |m| m.members.get(&room).filter(|list| list.len() == 2 && !list[1].invited).cloned());
    assert_eq!(&*members[0].user_id, alice.id, "the admin sorts first");
    assert_eq!(members[0].role, Role::Owner, "the creator of a room version 12 room");
    assert_eq!((&*members[1].user_id, members[1].role), (bob.id.as_str(), Role::User));

    a.send(Command::LoadUser(bob.id.as_str().into()));
    let info = a.wait("Bob's info", |m| m.user_info.clone().filter(|u| *u.user_id == *bob.id));
    assert!(info.member && info.can_kick && info.can_ban && !info.is_self && !info.ignored);

    // Room settings.
    let edit = |edit| Command::RoomSettings(RoomSettingsRequest::Edit { room: room.clone(), edit });
    a.send(edit(RoomEdit::Name("Team room".into())));
    a.send(edit(RoomEdit::Topic("New plans".into())));
    a.wait("renamed", |m| m.room.as_ref().filter(|d| &*d.name == "Team room" && d.topic.as_deref() == Some("New plans")).map(drop));
    b.wait("Bob sees the new name", |m| m.summary(&room).filter(|r| &*r.name == "Team room").map(drop));
    a.send(Command::SetNotifyMode { room: room.clone(), mode: NotifyMode::Mute });
    a.wait("muted", |m| m.room.as_ref().filter(|d| d.notify == NotifyMode::Mute).map(drop));
    a.send(Command::SetNotifyMode { room: room.clone(), mode: NotifyMode::Default });
    a.wait("default notifications", |m| m.room.as_ref().filter(|d| d.notify == NotifyMode::Default).map(drop));
    a.send(Command::SetLowPriority { room: room.clone(), low_priority: true });
    a.wait("low priority", |m| m.room.as_ref().filter(|d| d.low_priority).map(drop));

    a.send(Command::Moderate { user: bob.id.as_str().into(), action: Moderation::Ban, reason: Some("test".into()) });
    a.wait("Bob banned", |m| m.user_info.as_ref().filter(|u| *u.user_id == *bob.id && u.banned && !u.member).map(drop));
    a.wait("member list without Bob", |m| m.members.get(&room).filter(|list| list.len() == 1).map(drop));
    a.send(Command::Moderate { user: bob.id.as_str().into(), action: Moderation::Unban, reason: None });
    a.wait("Bob unbanned", |m| m.user_info.as_ref().filter(|u| *u.user_id == *bob.id && !u.banned).map(drop));
}

#[test]
#[ignore = "needs local homeserver"]
fn threads_and_pins() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);

    let room = navigate(&mut a, Command::CreateRoom(NewRoom { invite: Box::new([bob.id.as_str().into()]), ..new_room("Threads") }));
    b.wait("invite", |m| m.summary(&room).filter(|r| r.is_invite).map(drop));
    b.send(Command::JoinRoom(room.clone()));
    b.wait("joined", |m| m.summary(&room).filter(|r| !r.is_invite).map(drop));

    a.send(Command::OpenRoom(room.clone()));
    a.send(Command::Send { body: "Thread root".into(), reply_to: None, mentions: Box::new([]) });
    let root = a.wait("root sent", |m| m.message(&room, "Thread root").and_then(|e| e.event_id.clone()));

    a.send(Command::OpenThread(root.clone()));
    a.wait("thread timeline", |m| m.thread_timelines.get(&root).map(drop));
    a.send(Command::Thread(Box::new(Command::Send { body: "First reply".into(), reply_to: None, mentions: Box::new([]) })));
    a.wait("reply in thread", |m| {
        m.thread_timelines.get(&root)?.iter().find(|row| match &***row {
            ferrune_core::vm::TimelineRow::Event(e) => e.event_id.is_some() && text_of(e).as_deref() == Some("First reply"),
            _ => false,
        })
        .map(drop)
    });
    // The room timeline keeps only the root, with its summary.
    a.wait("thread summary on the root", |m| m.message(&room, "Thread root").and_then(|e| e.thread.as_ref()).filter(|t| t.replies == 1).map(drop));
    assert!(a.model.message(&room, "First reply").is_none(), "replies stay out of the room timeline");

    b.send(Command::OpenRoom(room.clone()));
    b.send(Command::LoadThreads);
    let thread = b.wait("Bob's thread list", |m| m.threads.get(&room).and_then(|list| list.iter().find(|t| t.root == root).cloned()));
    assert_eq!(&*thread.text, "Thread root");
    b.wait("thread reply count", |m| {
        m.threads.get(&room)?.iter().find(|t| t.root == root && t.replies == 1 && t.latest.as_ref().is_some_and(|l| &*l.text == "First reply")).map(drop)
    });

    a.send(Command::Pin { event: root.clone(), pinned: true });
    a.wait("pinned in details", |m| m.room.as_ref().filter(|d| d.pinned.contains(&root)).map(drop));
    a.send(Command::LoadPinned);
    a.wait("pinned timeline", |m| {
        m.pinned.get(&room)?.iter().find(|row| matches!(&***row, ferrune_core::vm::TimelineRow::Event(e) if e.event_id.as_ref() == Some(&root))).map(drop)
    });
    a.send(Command::Pin { event: root.clone(), pinned: false });
    a.wait("unpinned", |m| m.room.as_ref().filter(|d| d.pinned.is_empty()).map(drop));
}

#[test]
#[ignore = "needs local homeserver"]
fn spaces_directory_and_direct_chats() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);

    // A name of its own: the directory lists the public spaces of earlier runs too, by page.
    let guild = format!("Guild of {}", alice.id.trim_start_matches('@').split(':').next().unwrap());
    let space = navigate(&mut a, Command::CreateRoom(NewRoom { space: true, join_rule: JoinRule::Public, ..new_room(&guild) }));
    let child = navigate(&mut a, Command::CreateRoom(NewRoom { parent: Some(space.clone()), ..new_room("General") }));
    let outside = navigate(&mut a, Command::CreateRoom(new_room("Elsewhere")));
    a.wait("space in the space bar", |m| m.spaces.iter().find(|s| s.id == space && *s.name == *guild && s.rooms == 1).map(drop));

    a.send(Command::SelectSpace(Some(space.clone())));
    let home = a.wait("space home with its child", |m| m.space_home.clone().filter(|h| h.id == space && h.children.iter().any(|c| c.id == child)));
    assert_eq!(*home.name, *guild);
    assert!(home.children.iter().all(|c| c.joined));
    a.wait("room list narrowed to the space", |m| {
        (m.summary(&child).is_some() && m.summary(&outside).is_none()).then_some(())
    });
    a.send(Command::SelectSpace(None));
    a.wait("space home closed", |m| m.space_home.is_none().then_some(()));
    a.wait("all rooms again", |m| m.summary(&outside).map(drop));

    // Bob finds the public space in the directory and joins it, then its child by ID.
    b.send(Command::SearchPublicRooms {
        query: guild.clone(),
        server: None,
        since: None,
        network: RoomNetworkChoice::Matrix,
        room_type: RoomTypeFilterChoice::All,
    });
    let found = b.wait("public room search", |m| m.public_rooms.as_ref().filter(|(q, _)| *q == guild).map(|(_, rooms)| rooms.clone()));
    let listed = found.iter().find(|r| r.id == space).expect("the space is listed");
    assert!(listed.is_space && !listed.joined);
    assert_eq!(navigate(&mut b, Command::JoinByAddress { address: format!("https://matrix.to/#/{space}?via=localhost"), via: Box::new([]) }), space);

    // Direct chats: the user directory finds Bob, and starting a chat twice reuses the room.
    let localpart = bob.id.trim_start_matches('@').split(':').next().unwrap().to_owned();
    a.send(Command::SearchUsers(localpart.clone()));
    a.wait("user directory", |m| m.user_directory.as_ref().filter(|(q, users)| *q == localpart && users.iter().any(|u| *u.user_id == *bob.id)).map(drop));
    let dm = navigate(&mut a, Command::StartDm(bob.id.as_str().into()));
    a.wait("DM in the list", |m| m.summary(&dm).filter(|r| r.is_dm).map(drop));
    assert_eq!(navigate(&mut a, Command::StartDm(bob.id.as_str().into())), dm);
}
