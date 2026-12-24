//! Live tests of desktop notifications, push rule settings and session management against the
//! local homeserver (see `live.rs` for the setup). Run them with
//!
//! ```sh
//! cargo test -p ferrune-core --test settings -- --ignored
//! ```

#[allow(dead_code, reason = "shared with the other live test binaries")]
mod support;

use std::sync::Arc;

use ferrune_core::{Command, PushChange, SettingsOp, SettingsRequest, Zeroizing};
use support::{Device, User};

#[test]
#[ignore = "needs local homeserver"]
fn new_message_raises_a_notification() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);

    let room = bob.create_dm(&alice);
    let room_ref = room.as_str();
    let invite = a.wait("invite notification", |m| {
        m.notifications.iter().find(|n| &*n.room == room_ref && n.event.is_none()).cloned()
    });
    assert_eq!(&*invite.body, "invited you");

    a.send(Command::JoinRoom(Arc::from(room_ref)));
    a.wait("joined DM", |m| m.summary(room_ref).filter(|r| !r.is_invite && r.is_dm).map(drop));
    b.wait("Bob's own room", |m| m.summary(room_ref).map(drop));
    b.send(Command::OpenRoom(Arc::from(room_ref)));
    b.wait("Alice joined, as Bob sees it", |m| m.room.as_ref().filter(|d| d.joined_members == 2).map(drop));
    b.send(Command::Send { body: "Ping from Bob".into(), reply_to: None, mentions: Box::new([]) });

    let notify = a.wait("message notification", |m| {
        m.notifications.iter().find(|n| &*n.room == room_ref && n.event.is_some()).cloned()
    });
    assert!(notify.is_dm, "{notify:?}");
    assert!(notify.encrypted, "{notify:?}");
    assert!(notify.sound, "DM messages ask for a sound by default: {notify:?}");
    assert!(
        matches!(&*notify.body, "Ping from Bob" | "Encrypted message"),
        "the body is the message or, before its keys arrive, a placeholder: {notify:?}"
    );
    assert!(notify.sender.contains("bob"), "{notify:?}");
    a.wait("taskbar badge", |m| m.badge.filter(|&count| count >= 1));
    assert!(
        b.model.notifications.iter().all(|n| n.event.is_none() || &*n.room != room_ref),
        "Bob isn't notified of his own message"
    );
}

#[test]
#[ignore = "needs local homeserver"]
fn push_rules_and_sessions() {
    let alice = User::register("alice");
    let mut a = Device::login("alice", &alice);

    let push = a.wait("push settings", |m| m.push.clone());
    assert!(push.enabled && push.user_mentions, "server defaults: {push:?}");
    let group_all = !push.group_all;
    a.send(Command::Settings(SettingsRequest::SetPush(PushChange::GroupAll(group_all))));
    a.wait("group chat default switched", |m| m.push.as_ref().filter(|p| p.group_all == group_all).map(drop));
    a.send(Command::Settings(SettingsRequest::AddKeyword("ferrune".into())));
    a.wait("keyword added", |m| m.push.as_ref().filter(|p| p.keywords.iter().any(|k| &**k == "ferrune")).map(drop));

    let mut other = Device::login("alice-2", &alice);
    let other_id = other.device_id();
    a.send(Command::Settings(SettingsRequest::Load));
    let devices = a.wait("both sessions listed", |m| m.devices.clone().filter(|d| d.len() == 2));
    assert!(devices[0].current, "this session comes first");
    assert_eq!(&*devices[1].id, other_id);

    a.send(Command::Settings(SettingsRequest::RenameDevice { device: Arc::from(other_id.as_str()), name: "Old laptop".into() }));
    a.wait("renamed", |m| {
        m.devices.as_ref().and_then(|d| d.iter().find(|d| *d.id == other_id)).filter(|d| d.name.as_deref() == Some("Old laptop")).map(drop)
    });

    a.send(Command::Settings(SettingsRequest::SignOutDevices {
        devices: Box::new([Arc::from(other_id.as_str())]),
        password: Some(Zeroizing::new(alice.password.clone())),
    }));
    a.wait("signed out", |m| m.settings_done.iter().find(|(op, _)| *op == SettingsOp::SignOut).cloned()).1.expect("sign-out succeeds");
    // The server may hold the other session's in-flight long poll open, so make a fresh request
    // that meets the revoked token at once.
    other.send(Command::Settings(SettingsRequest::Load));
    other.wait("the other session ends", |m| m.logged_out.clone().map(drop));
    a.wait("one session left", |m| m.devices.as_ref().filter(|d| d.len() == 1).map(drop));
}
