//! End-to-end tests of the privacy switches (read receipts and typing notices) against the
//! local homeserver. They need Tuwunel at http://localhost:6167:
//!
//! ```sh
//! cargo test -p ferrune-core --test appearance -- --ignored
//! ```

#[allow(dead_code, reason = "shared with the other live test binaries")]
mod support;

use std::{sync::Arc, time::Duration};

use ferrune_core::{Command, Privacy, Zeroizing};
use support::{Device, User};

#[test]
#[ignore = "needs local homeserver"]
fn privacy_switches_keep_receipts_and_typing_private() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let room = bob.create_dm(&alice);
    let room_ref = room.as_str();

    a.wait("invite", |m| m.summary(room_ref).filter(|r| r.is_invite).map(drop));
    a.send(Command::JoinRoom(Arc::from(room_ref)));
    a.wait("joined", |m| m.summary(room_ref).filter(|r| !r.is_invite).map(drop));
    b.wait("Bob's own room", |m| m.summary(room_ref).map(drop));
    b.send(Command::OpenRoom(Arc::from(room_ref)));
    b.wait("Bob sees Alice joined", |m| m.room.as_ref().filter(|d| d.joined_members == 2).map(drop));

    // Bob writes while Alice's room is closed: her room list counts it unread.
    b.send(Command::Send { body: "Secret plan".into(), reply_to: None, mentions: Box::new([]) });
    a.wait("unread message", |m| m.summary(room_ref).filter(|r| r.unread_messages > 0).map(drop));

    // Alice turns receipts and typing off before opening the room.
    a.send(Command::SetPrivacy(Privacy { read_receipts: false, typing_notifications: false }));
    a.send(Command::OpenRoom(Arc::from(room_ref)));
    a.wait("Alice's room", |m| m.room.as_ref().filter(|d| d.joined_members == 2).map(drop));
    a.wait("decrypted message", |m| m.message(room_ref, "Secret plan").map(drop));

    // Marking the room read sends a private receipt: Alice's unread count clears, but Bob
    // never learns that she read it.
    // Neither does marking it as fully read, as the UI does.
    a.send(Command::MarkRead);
    a.send(Command::MarkFullyRead);
    a.wait("own unread count cleared", |m| m.summary(room_ref).filter(|r| r.unread_messages == 0).map(drop));
    b.settle(Duration::from_secs(2));
    let seen = b.model.message(room_ref, "Secret plan").expect("Bob has his message");
    assert!(
        seen.receipts.iter().all(|receipt| receipt.user.as_ref() != alice.id.as_str()),
        "Bob sees no public receipt from Alice: {:?}",
        seen.receipts
    );

    // Typing off sends nothing at all.
    a.send(Command::Typing(true));
    b.settle(Duration::from_secs(2));
    assert!(
        b.model.typing.get(room_ref).is_none_or(|typing| typing.names.is_empty()),
        "Bob sees no typing notice: {:?}",
        b.model.typing.get(room_ref)
    );

    // Toggling back on: typing shows again, and a read receipt becomes public.
    a.send(Command::SetPrivacy(Privacy { read_receipts: true, typing_notifications: true }));
    a.send(Command::Typing(true));
    b.wait("Alice typing", |m| {
        m.typing.get(room_ref).filter(|typing| typing.names.iter().any(|name| name.contains("alice"))).map(drop)
    });

    // Turning typing off while a notice is showing sends the stop.
    a.send(Command::SetPrivacy(Privacy { read_receipts: true, typing_notifications: false }));
    b.wait("typing stopped", |m| m.typing.get(room_ref).filter(|typing| typing.names.is_empty()).map(drop));
    a.send(Command::SetPrivacy(Privacy { read_receipts: true, typing_notifications: true }));

    b.send(Command::Send { body: "Second message".into(), reply_to: None, mentions: Box::new([]) });
    let second_id = b.wait("Bob's second message", |m| {
        m.message(room_ref, "Second message").and_then(|e| e.event_id.clone())
    });
    a.wait("second message", |m| m.message(room_ref, "Second message").map(drop));
    a.send(Command::MarkRead);
    b.wait("public receipt from Alice", |m| {
        m.by_event_id(room_ref, &second_id)
            .filter(|e| e.receipts.iter().any(|r| r.user.as_ref() == alice.id.as_str()))
            .map(drop)
    });

    // The engine keeps the switches across a re-login of the same engine.
    a.send(Command::SetPrivacy(Privacy { read_receipts: false, typing_notifications: false }));
    a.send(Command::Logout);
    a.wait("logged out", |m| m.logged_out.clone().map(drop));
    a.send(Command::LoginPassword {
        server: support::HOMESERVER.into(),
        user: alice.id.clone(),
        password: Zeroizing::new(alice.password.clone()),
    });
    a.logged_in();
    a.wait("sync running again", |m| (m.sync == Some(ferrune_core::SyncStatus::Running)).then_some(()));
    a.wait("room synced again", |m| m.summary(room_ref).filter(|r| !r.is_invite).map(drop));
    a.send(Command::OpenRoom(Arc::from(room_ref)));
    a.wait("room reopened", |m| m.room.as_ref().filter(|d| &*d.id == room_ref && d.joined_members == 2).map(drop));
    a.send(Command::Typing(true));
    b.settle(Duration::from_secs(2));
    assert!(
        b.model.typing.get(room_ref).is_none_or(|typing| typing.names.is_empty()),
        "typing stays off after re-login: {:?}",
        b.model.typing.get(room_ref)
    );
}
