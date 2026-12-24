//! End-to-end tests of the room settings, upgrades, leaving and deleting against the local
//! homeserver.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test room_settings -- --ignored
//! ```
//!
//! `deleting_a_room` also covers erasing it from the server when run against a homeserver whose
//! first account it registers; see `HOMESERVER` in the harness.

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::sync::Arc;

use ferrune_core::{
    Access, Command, HistoryAccess, JoinRule, NewRoom, Permission, Power, Rejoin, RoomConfig, RoomEdit, RoomNetworkChoice,
    RoomSettingsRequest, RoomSettingsUpdate, RoomTypeFilterChoice,
};
use matrix_sdk::{
    Client, RoomState,
    ruma::{
        RoomAliasId, RoomId, UserId,
        api::client::{membership::get_member_events, room::create_room, state::send_state_event},
        events::{
            EmptyStateKey, StateEventType,
            room::{
                guest_access::{GuestAccess, RoomGuestAccessEventContent},
                member::MembershipState,
                name::RoomNameEventContent,
            },
        },
        serde::Raw,
    },
};
use support::{Device, User};

fn new_room(name: &str) -> NewRoom {
    NewRoom {
        name: name.into(),
        topic: String::new(),
        join_rule: JoinRule::Invite,
        encrypted: false,
        space: false,
        parent: None,
        invite: Box::new([]),
    }
}

fn request(device: &Device, request: RoomSettingsRequest) {
    device.send(Command::RoomSettings(request));
}

fn edit(device: &Device, room: &Arc<str>, edit: RoomEdit) {
    request(device, RoomSettingsRequest::Edit { room: room.clone(), edit });
}

fn create(device: &mut Device, room: NewRoom) -> Arc<str> {
    let seen = device.model.navigations.len();
    device.send(Command::CreateRoom(room));
    device.wait("created room", |m| m.navigations.get(seen).cloned())
}

fn join(device: &mut Device, room: &Arc<str>) {
    device.wait("invite", |m| m.summary(room).filter(|r| r.is_invite).map(drop));
    device.send(Command::JoinRoom(room.clone()));
    device.wait("joined", |m| m.summary(room).filter(|r| !r.is_invite).map(drop));
}

/// Opens the settings of `room` and waits until everything in them is loaded.
fn open_settings(device: &mut Device, room: &Arc<str>) -> RoomConfig {
    request(device, RoomSettingsRequest::Open(room.clone()));
    config(device, room, "loaded settings", |c| {
        c.local_addresses.is_some() && c.listed.is_some() && c.guests.is_some() && c.versions.is_some()
    })
}

fn config(device: &mut Device, room: &Arc<str>, what: &str, check: impl Fn(&RoomConfig) -> bool) -> RoomConfig {
    device.wait(what, |m| m.configs.get(room).filter(|c| check(c)).cloned())
}

/// The first update since `seen` that `pick` picks.
fn update<T>(device: &mut Device, seen: usize, what: &str, pick: impl Fn(&RoomSettingsUpdate) -> Option<T>) -> T {
    device.wait(what, |m| m.room_updates[seen..].iter().find_map(&pick))
}

/// Creates a room of `version` through a throwaway client.
fn create_version(user: &User, version: &str, name: &str, invite: &[&User]) -> Arc<str> {
    user.with_client(async |client: &Client| {
        let mut request = create_room::v3::Request::new();
        request.room_version = Some(version.try_into().expect("room version"));
        request.name = Some(name.to_owned());
        request.preset = Some(create_room::v3::RoomPreset::PrivateChat);
        request.invite = invite.iter().map(|user| UserId::parse(&user.id).expect("user ID")).collect();
        Arc::from(client.create_room(request).await.expect("create room").room_id().as_str())
    })
}

#[test]
#[ignore = "needs local homeserver"]
fn access_history_and_addresses_of_a_room_that_is_not_open() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);

    let space = create(&mut a, NewRoom { space: true, join_rule: JoinRule::Public, ..new_room("Guild") });
    let room = create(&mut a, NewRoom { parent: Some(space.clone()), ..new_room("Workshop") });
    let loaded = open_settings(&mut a, &room);
    assert_eq!((loaded.name.as_deref(), loaded.power), (Some("Workshop"), Power::Creator));
    assert_eq!(loaded.access, Access::Invite);
    assert_eq!(loaded.listed, Some(false));
    assert!(loaded.supports_knock && loaded.supports_spaces && loaded.supports_knock_spaces);
    // The space may hear of its new room after the room itself is there.
    config(&mut a, &room, "the room's own space among those offered", |c| c.spaces.iter().any(|s| s.id == space && s.parent));

    // Bob, a member of the space, gets in without an invite once its members may.
    let restricted = Access::Spaces { spaces: Box::new([space.clone()]), knock: false };
    edit(&a, &room, RoomEdit::Access(restricted.clone()));
    config(&mut a, &room, "access for the space", |c| c.access == restricted);
    for target in [&space, &room] {
        b.send(Command::JoinByAddress { address: target.to_string(), via: Box::new(["localhost".into()]) });
        b.wait("joined without an invite", |m| m.navigations.iter().find(|id| *id == target).map(drop));
    }

    for access in [Access::Spaces { spaces: Box::new([space.clone()]), knock: true }, Access::Knock, Access::Public] {
        edit(&a, &room, RoomEdit::Access(access.clone()));
        config(&mut a, &room, "changed access", |c| c.access == access);
    }
    for history in [HistoryAccess::Joined, HistoryAccess::Invited, HistoryAccess::Anyone, HistoryAccess::Shared] {
        edit(&a, &room, RoomEdit::History(history));
        config(&mut a, &room, "changed history visibility", |c| c.history == history);
    }

    // Someone else's change arrives too, even for what the sync leaves out of the room state.
    let guests = a.model.configs[&room].guests.expect("loaded");
    alice.with_client(async |client: &Client| {
        let id = RoomId::parse(&*room).expect("room ID");
        let access = if guests { GuestAccess::Forbidden } else { GuestAccess::CanJoin };
        let content = RoomGuestAccessEventContent::new(access);
        client.send(send_state_event::v3::Request::new(id, &EmptyStateKey, &content).expect("request")).await.expect("guest access");
    });
    config(&mut a, &room, "guest access changed elsewhere", |c| c.guests == Some(!guests));
    edit(&a, &room, RoomEdit::Guests(guests));
    config(&mut a, &room, "guest access changed back", |c| c.guests == Some(guests));

    // Addresses: two local ones, one the main address and one published beside it.
    let unique = alice.id.trim_start_matches('@').split(':').next().unwrap().to_owned();
    let (main, other): (Arc<str>, Arc<str>) = (format!("#{unique}:localhost").into(), format!("#{unique}-2:localhost").into());
    edit(&a, &room, RoomEdit::AddAddress(unique.clone()));
    edit(&a, &room, RoomEdit::AddAddress(other.to_string()));
    config(&mut a, &room, "local addresses", |c| c.local_addresses.as_deref() == Some(&[other.clone(), main.clone()][..]) || c.local_addresses.as_deref() == Some(&[main.clone(), other.clone()][..]));
    edit(&a, &room, RoomEdit::MainAddress(Some(main.clone())));
    edit(&a, &room, RoomEdit::PublishAddress(other.to_string()));
    config(&mut a, &room, "published addresses", |c| c.main_address.as_ref() == Some(&main) && *c.alt_addresses == [other.clone()]);

    edit(&a, &room, RoomEdit::Listed(true));
    config(&mut a, &room, "listed", |c| c.listed == Some(true));
    b.send(Command::SearchPublicRooms {
        query: "Workshop".into(),
        server: None,
        since: None,
        network: RoomNetworkChoice::Matrix,
        room_type: RoomTypeFilterChoice::All,
    });
    b.wait("the room in the directory", |m| m.public_rooms.as_ref()?.1.iter().find(|r| r.id == room).map(drop));
    edit(&a, &room, RoomEdit::Listed(false));
    config(&mut a, &room, "unlisted", |c| c.listed == Some(false));

    // Removing an address also stops the room from claiming it.
    edit(&a, &room, RoomEdit::RemoveAddress(main.clone()));
    edit(&a, &room, RoomEdit::UnpublishAddress(other.clone()));
    config(&mut a, &room, "one unpublished address left", |c| {
        c.main_address.is_none() && c.alt_addresses.is_empty() && c.local_addresses.as_deref() == Some(&[other.clone()][..])
    });
}

#[test]
#[ignore = "needs local homeserver"]
fn roles_decide_what_people_may_do() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let bob_id: Arc<str> = bob.id.as_str().into();

    let room = create(&mut a, NewRoom { invite: Box::new([bob_id.clone()]), ..new_room("Crew") });
    join(&mut b, &room);
    open_settings(&mut a, &room);
    let before = open_settings(&mut b, &room);
    assert!(!before.can(Permission::Name) && !before.can_set(Permission::Name));
    assert_eq!(before.power, Power::Level(0));

    request(&a, RoomSettingsRequest::FindMembers { room: room.clone(), query: "bob".into() });
    let found = update(&mut a, 0, "Bob among the members", |u| match u {
        RoomSettingsUpdate::Found { members, .. } => Some(members.clone()),
        _ => None,
    });
    assert_eq!(found.iter().map(|m| &m.user_id).collect::<Vec<_>>(), [&bob_id]);

    // Edits in quick succession all rewrite one event; none may undo another.
    edit(&a, &room, RoomEdit::Role { user: bob_id.clone(), level: Some(50) });
    edit(&a, &room, RoomEdit::Level { permission: Permission::NotifyRoom, level: 100 });
    edit(&a, &room, RoomEdit::Level { permission: Permission::Pins, level: 0 });
    let after = config(&mut a, &room, "all three changes", |c| {
        c.levels.get(Permission::NotifyRoom) == 100 && c.levels.get(Permission::Pins) == 0 && c.users.len() == 2
    });
    assert_eq!((&after.users[0].power, after.users[0].can_change), (&Power::Creator, false), "nobody can change a creator");
    assert_eq!((&after.users[1].id, after.users[1].power, after.users[1].can_change), (&bob_id, Power::Level(50), true));

    config(&mut b, &room, "Bob the moderator", |c| c.can(Permission::Name) && !c.can(Permission::PowerLevels));
    edit(&b, &room, RoomEdit::Name("Bob's crew".into()));
    config(&mut a, &room, "Bob's new name", |c| c.name.as_deref() == Some("Bob's crew"));

    // The user info panel offers the role to whoever may change it, and follows the change.
    a.send(Command::OpenRoom(room.clone()));
    a.send(Command::LoadMembers);
    a.send(Command::LoadUser(bob_id.clone()));
    let info = a.wait("Bob's info", |m| m.user_info.clone().filter(|u| u.user_id == bob_id));
    assert_eq!((info.power, info.own_power, info.can_change_role), (Power::Level(50), Power::Creator, true));

    edit(&a, &room, RoomEdit::Role { user: bob_id.clone(), level: None });
    config(&mut b, &room, "Bob demoted", |c| c.power == Power::Level(0) && !c.can(Permission::Name));
    a.wait("the member list without a moderator", |m| {
        m.members.get(&room)?.iter().find(|m| m.user_id == bob_id && m.role == ferrune_core::Role::User).map(drop)
    });
    let refused = bob.with_client(async |client: &Client| {
        let id = RoomId::parse(&*room).expect("room ID");
        let content = RoomNameEventContent::new("Still mine".into());
        client.send(send_state_event::v3::Request::new(id, &EmptyStateKey, &content).expect("request")).await.is_err()
    });
    assert!(refused, "the server refuses what the settings no longer offer");

    // Banned people are listed with the reason, and can come back.
    a.send(Command::Moderate { user: bob_id.clone(), action: ferrune_core::Moderation::Ban, reason: Some("Spam".into()) });
    let banned = config(&mut a, &room, "Bob banned", |c| c.banned.len() == 1).banned[0].clone();
    assert_eq!((&banned.id, banned.reason.as_deref(), banned.can_unban), (&bob_id, Some("Spam"), true));
    b.wait("Bob's settings close", |m| m.room_updates.iter().find(|u| matches!(u, RoomSettingsUpdate::Gone(_))).map(drop));
    edit(&a, &room, RoomEdit::Unban(bob_id.clone()));
    config(&mut a, &room, "nobody banned", |c| c.banned.is_empty());
}

#[test]
#[ignore = "needs local homeserver"]
fn turning_on_encryption() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let room = create(&mut a, NewRoom { invite: Box::new([bob.id.as_str().into()]), ..new_room("Diary") });
    join(&mut b, &room);
    assert!(!open_settings(&mut a, &room).encrypted);
    edit(&a, &room, RoomEdit::Encrypt);
    config(&mut a, &room, "encryption on", |c| c.encrypted);

    b.send(Command::OpenRoom(room.clone()));
    b.wait("Bob sees it too", |m| m.room.as_ref().filter(|d| d.id == room && d.encrypted).map(drop));
    a.send(Command::OpenRoom(room.clone()));
    a.send(Command::Send { body: "Secret".into(), reply_to: None, mentions: Box::new([]) });
    b.wait("a decrypted message", |m| m.message(&room, "Secret").map(drop));
}

#[test]
#[ignore = "needs local homeserver"]
fn upgrading_moves_people_and_spaces_to_the_new_room() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let carol = User::register("carol");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let mut c = Device::login("carol", &carol);

    let old = create_version(&alice, "6", "Harbour", &[&bob, &carol]);
    join(&mut b, &old);
    join(&mut c, &old);
    let space = create(&mut a, NewRoom { space: true, ..new_room("Port") });
    alice.with_client(async |client: &Client| {
        let content = serde_json::json!({ "via": ["localhost"], "suggested": true, "order": "a" });
        client
            .send(send_state_event::v3::Request::new_raw(
                RoomId::parse(&*space).expect("room ID"),
                StateEventType::SpaceChild,
                old.to_string(),
                Raw::new(&content).expect("content").cast_unchecked(),
            ))
            .await
            .expect("space child");
    });

    a.wait("the old room", |m| m.summary(&old).map(drop));
    let before = open_settings(&mut a, &old);
    assert_eq!(&*before.version, "6");
    assert!(!before.supports_knock && !before.supports_spaces, "version 6 rooms can't be asked to join");
    let version = before.version_for(|v| v.spaces).expect("a version with space access").clone();
    assert!(version.stable && version.spaces);
    a.wait("the room in the space", |m| m.spaces.iter().find(|s| s.id == space && s.rooms == 1).map(drop));

    let access = Access::Spaces { spaces: Box::new([space.clone()]), knock: false };
    request(&a, RoomSettingsRequest::Upgrade { room: old.clone(), version: version.id.clone(), invite: true, access: Some(access.clone()) });
    let upgraded = update(&mut a, 0, "the upgrade", |u| match u {
        RoomSettingsUpdate::Upgraded { result, .. } => Some(result.clone()),
        _ => None,
    })
    .expect("upgraded");
    assert!(upgraded.problems.is_empty(), "{:?}", upgraded.problems);
    let new = upgraded.room;

    open_settings(&mut a, &new);
    // The upgrade is done once the server has the access; the sync brings it a moment later.
    let settings = config(&mut a, &new, "the access asked for", |c| c.access == access);
    assert_eq!((&settings.version, settings.name.as_deref()), (&version.id, Some("Harbour")));
    assert_eq!(settings.predecessor.as_ref().map(|link| &link.id), Some(&old));

    // The space lists the new room where the old one was.
    a.send(Command::SelectSpace(Some(space.clone())));
    let child = a.wait("the new room in the space", |m| {
        let home = m.space_home.as_ref().filter(|h| h.id == space)?;
        (home.children.len() == 1 && home.children[0].id == new).then(|| home.children[0].clone())
    });
    assert!(child.suggested, "it's still suggested");

    // Bob finds the closed room, follows it, and can look back.
    b.wait("Bob's invite", |m| m.summary(&new).filter(|r| r.is_invite).map(drop));
    b.send(Command::OpenRoom(old.clone()));
    let successor = b.wait("the way to the new room", |m| m.room.as_ref().filter(|d| d.id == old && d.tombstoned)?.successor.clone());
    assert_eq!(successor.id, new);
    assert_eq!(*successor.via, ["localhost".into()]);
    request(&b, RoomSettingsRequest::Visit(successor));
    b.wait("Bob in the new room", |m| m.navigations.iter().find(|id| **id == new).map(drop));
    b.send(Command::OpenRoom(new.clone()));
    let predecessor = b.wait("the way back", |m| m.room.as_ref().filter(|d| d.id == new && !d.is_invite)?.predecessor.clone());
    assert_eq!(predecessor.id, old);
    request(&b, RoomSettingsRequest::Visit(predecessor));
    b.wait("Bob back in the old room", |m| m.navigations.iter().find(|id| **id == old).map(drop));

    // Carol turns the new room down, which keeps her in the old one.
    c.wait("Carol's invite", |m| m.summary(&new).filter(|r| r.is_invite).map(drop));
    let seen = c.model.room_updates.len();
    request(&c, RoomSettingsRequest::Leave { room: new.clone(), reason: None, forget: false });
    update(&mut c, seen, "declined", |u| match u {
        RoomSettingsUpdate::Left { room, result } if *room == new => Some(result.clone()),
        _ => None,
    })
    .expect("declined");
    c.wait("the invite gone", |m| m.summary(&new).is_none().then_some(()));
    assert_eq!(membership(&alice, &new, &carol.id).map(|m| m.0), Some(MembershipState::Leave));
    assert_eq!(membership(&alice, &old, &carol.id).map(|m| m.0), Some(MembershipState::Join));
    assert!(left_rooms(&mut c).is_empty(), "a declined invite isn't a room she left");
}

fn left_rooms(device: &mut Device) -> Vec<Arc<str>> {
    let seen = device.model.room_updates.len();
    request(device, RoomSettingsRequest::LoadLeft);
    update(device, seen, "left rooms", |u| match u {
        RoomSettingsUpdate::LeftRooms(rooms) => Some(rooms.iter().map(|r| r.id.clone()).collect()),
        _ => None,
    })
}

/// How the server records `user` in `room`, and why.
fn membership(as_user: &User, room: &str, user: &str) -> Option<(MembershipState, Option<String>)> {
    as_user.with_client(async |client: &Client| {
        let request = get_member_events::v3::Request::new(RoomId::parse(room).expect("room ID"));
        let events = client.send(request).await.expect("members").chunk;
        let event = events.iter().filter_map(|e| e.deserialize().ok()).find(|e| e.state_key().as_str() == user)?;
        let event = event.as_original()?.clone();
        Some((event.content.membership, event.content.reason))
    })
}

#[test]
#[ignore = "needs local homeserver"]
fn leaving_with_a_reason_and_forgetting() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let invite: Box<[Arc<str>]> = Box::new([bob.id.as_str().into()]);
    let kept = create(&mut a, NewRoom { invite: invite.clone(), ..new_room("Kept") });
    let forgotten = create(&mut a, NewRoom { invite, join_rule: JoinRule::Public, ..new_room("Forgotten") });
    join(&mut b, &kept);
    join(&mut b, &forgotten);

    let check = |device: &mut Device, room: &Arc<str>| {
        let seen = device.model.room_updates.len();
        request(device, RoomSettingsRequest::CheckLeave(room.clone()));
        update(device, seen, "leave check", |u| match u {
            RoomSettingsUpdate::Leaving(check) => Some(check.clone()),
            _ => None,
        })
    };
    let admin = check(&mut a, &kept);
    assert_eq!((admin.last_admin, admin.alone, admin.rejoin), (true, false, Rejoin::Invite));
    let member = check(&mut b, &forgotten);
    assert_eq!((member.last_admin, member.alone, member.rejoin), (false, false, Rejoin::Freely));

    let leave = |device: &mut Device, room: &Arc<str>, reason: Option<&str>, forget| {
        let seen = device.model.room_updates.len();
        request(device, RoomSettingsRequest::Leave { room: room.clone(), reason: reason.map(str::to_owned), forget });
        update(device, seen, "left", |u| match u {
            RoomSettingsUpdate::Left { room: left, result } if left == room => Some(result.clone()),
            _ => None,
        })
        .expect("left");
        device.wait("the room gone from the list", |m| m.summary(room).is_none().then_some(()));
    };
    leave(&mut b, &kept, Some("Moving on"), false);
    assert_eq!(membership(&alice, &kept, &bob.id), Some((MembershipState::Leave, Some("Moving on".into()))));
    assert_eq!(left_rooms(&mut b), std::slice::from_ref(&kept));

    leave(&mut b, &forgotten, None, true);
    assert_eq!(membership(&alice, &forgotten, &bob.id), Some((MembershipState::Leave, None)));
    let forgotten_from_the_list = |b: &mut Device, room: &Arc<str>| {
        for _ in 0..50 {
            if !left_rooms(b).contains(room) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        panic!("{room} is still remembered");
    };
    forgotten_from_the_list(&mut b, &forgotten);

    // A room left earlier can be looked at, then forgotten; the next sync doesn't revive it.
    b.send(Command::OpenRoom(kept.clone()));
    b.wait("the left room", |m| m.room.as_ref().filter(|d| d.id == kept && d.left && !d.can_send).map(drop));
    b.send(Command::CloseRoom);
    request(&b, RoomSettingsRequest::Forget(kept.clone()));
    forgotten_from_the_list(&mut b, &kept);
    b.settle(std::time::Duration::from_secs(1));
    assert!(left_rooms(&mut b).is_empty());
}

#[test]
#[ignore = "needs local homeserver"]
fn deleting_a_room() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let carol = User::register("carol");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let mut c = Device::login("carol", &carol);
    let bob_id: Arc<str> = bob.id.as_str().into();

    let room = create_version(&alice, "11", "Doomed", &[&bob, &carol]);
    join(&mut b, &room);
    c.wait("Carol's invite", |m| m.summary(&room).filter(|r| r.is_invite).map(drop));
    a.wait("the room", |m| m.summary(&room).map(drop));
    let alias = format!("#{}:localhost", alice.id.trim_start_matches('@').split(':').next().unwrap());
    open_settings(&mut a, &room);
    edit(&a, &room, RoomEdit::AddAddress(alias.clone()));
    edit(&a, &room, RoomEdit::MainAddress(Some(alias.as_str().into())));
    edit(&a, &room, RoomEdit::Access(Access::Public));
    edit(&a, &room, RoomEdit::Listed(true));
    edit(&a, &room, RoomEdit::Role { user: bob_id.clone(), level: Some(100) });
    config(&mut a, &room, "a public room with two admins", |c| {
        c.listed == Some(true) && c.main_address.is_some() && c.access == Access::Public && c.users.len() == 2
    });

    let check = |a: &mut Device| {
        let seen = a.model.room_updates.len();
        request(a, RoomSettingsRequest::CheckDelete(room.clone()));
        update(a, seen, "delete check", |u| match u {
            RoomSettingsUpdate::Deleting(check) => Some(check.clone()),
            _ => None,
        })
    };
    let delete = |a: &mut Device| {
        let seen = a.model.room_updates.len();
        request(a, RoomSettingsRequest::Delete { room: room.clone(), reason: Some("Closing down".into()) });
        update(a, seen, "the outcome of deleting", |u| match u {
            RoomSettingsUpdate::Deleted { result, .. } => Some(result.clone()),
            _ => None,
        })
    };

    // Another admin can't be removed: that is known beforehand, and stops a deletion short of
    // leaving. The server's admin needs no such permission.
    let first = check(&mut a);
    assert_eq!((first.others, first.blockers.len(), first.allowed), (2, 1, true));
    assert_eq!(first.possible(), first.server);
    if !first.server {
        delete(&mut a).expect_err("Bob can't be removed");
        config(&mut a, &room, "closed, unlisted and without addresses, but still ours", |c| {
            c.access == Access::Invite && c.listed == Some(false) && c.main_address.is_none() && c.local_addresses.as_deref() == Some(&[])
        });
        assert_eq!(membership(&alice, &room, &carol.id).map(|m| m.0), Some(MembershipState::Leave), "the others were removed");
        edit(&b, &room, RoomEdit::Role { user: bob_id.clone(), level: None });
        config(&mut a, &room, "Bob without his role", |c| c.users.len() == 1);
        assert!(check(&mut a).possible());
    }

    // Asking again does the rest.
    delete(&mut a).expect("deleted");
    b.wait("Bob is out", |m| m.summary(&room).is_none().then_some(()));
    c.wait("Carol's invite is gone", |m| m.summary(&room).is_none().then_some(()));
    a.wait("Alice is out", |m| m.summary(&room).is_none().then_some(()));
    assert!(left_rooms(&mut a).is_empty(), "deleted rooms aren't remembered");
    alice.with_client(async |client: &Client| {
        assert!(client.resolve_room_alias(&RoomAliasId::parse(&alias).expect("alias")).await.is_err(), "the address is free again");
        let id = RoomId::parse(&*room).expect("room ID");
        assert!(client.get_room(&id).is_none_or(|room| room.state() != RoomState::Joined));
    });
}
