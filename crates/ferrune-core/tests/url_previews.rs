//! Live tests of link previews' per-room setting against the local homeserver. Fetching and
//! caching are covered with a mock homeserver in the engine module's unit tests; Tuwunel's
//! preview support may be disabled by its configuration.
//!
//! ```sh
//! cargo test -p ferrune-core --test url_previews -- --ignored
//! ```

#[allow(dead_code, reason = "shared with the other live test binaries")]
mod support;

use ferrune_core::{Command, NewRoom, PreviewRequest, SyncStatus};
use support::{Device, User};

#[test]
#[ignore = "needs local homeserver"]
fn per_room_preview_setting_is_room_account_data() {
    let alice = User::register("alice");
    let mut a = Device::login("alice", &alice);

    a.send(Command::CreateRoom(NewRoom {
        name: "Previews".into(),
        topic: String::new(),
        join_rule: ferrune_core::JoinRule::Invite,
        encrypted: true,
        space: false,
        parent: None,
        invite: Box::new([]),
    }));
    let room = a.wait("created room", |m| m.navigations.last().cloned());
    a.send(Command::OpenRoom(room.clone()));
    a.wait("room open", |m| m.room.as_ref().filter(|d| d.id == room && d.encrypted).map(drop));

    // A fresh encrypted room has no per-room override; the UI keeps previews off until one is set.
    a.send(Command::UrlPreview(PreviewRequest::LoadRoom { room: room.clone() }));
    assert_eq!(a.wait("room preview setting", |m| m.preview_rooms.get(&room).copied()), None);

    a.send(Command::UrlPreview(PreviewRequest::SetRoomEnabled { room: room.clone(), enabled: true }));
    assert!(a.wait("opt-in", |m| m.preview_rooms.get(&room).copied().flatten()));

    // A new engine session reads the choice back from the room account data synced from the server.
    a.restart();
    a.send(Command::Restore);
    a.wait("restored", |m| m.account.clone());
    a.wait("sync running", |m| (m.sync == Some(SyncStatus::Running)).then_some(()));
    a.wait("room synced", |m| m.summary(&room).map(drop));
    a.send(Command::UrlPreview(PreviewRequest::LoadRoom { room: room.clone() }));
    assert!(a.wait("stored opt-in", |m| m.preview_rooms.get(&room).copied().flatten()));

    a.send(Command::UrlPreview(PreviewRequest::SetRoomEnabled { room: room.clone(), enabled: false }));
    a.wait("opt-out", |m| (m.preview_rooms.get(&room).copied().flatten() == Some(false)).then_some(()));
}
