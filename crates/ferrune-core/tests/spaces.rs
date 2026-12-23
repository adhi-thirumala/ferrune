//! End-to-end tests of space management against the local homeserver.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test spaces -- --ignored
//! ```

#[allow(dead_code)]
mod support;

use std::sync::Arc;

use ferrune_core::{Command, Moderation, NewRoom, SpaceAddState, SpaceRequest, SpaceUpdate};
use matrix_sdk::{Client, config::SyncSettings, ruma::{RoomId, events::space::parent::SpaceParentEventContent}};
use support::{Device, User};

fn new_room(name: &str) -> NewRoom {
    NewRoom {
        name: name.into(),
        topic: String::new(),
        join_rule: ferrune_core::JoinRule::Invite,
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
fn manage_members_and_leave_space() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);

    let space = navigate(&mut a, Command::CreateRoom(NewRoom { space: true, ..new_room("Guild") }));
    let room_a = navigate(&mut a, Command::CreateRoom(new_room("Alpha")));
    let room_b = navigate(&mut a, Command::CreateRoom(new_room("Beta")));
    let room_c = navigate(&mut a, Command::CreateRoom(new_room("Gamma")));

    a.send(Command::SelectSpace(Some(space.clone())));
    let home = a.wait("space home", |m| m.space_home.clone().filter(|h| h.id == space));
    assert!(home.can_add_children && home.can_invite && home.can_edit_details, "the creator can manage the space");
    assert!(home.children.is_empty());

    // Candidates are the joined rooms and spaces not already in the space.
    a.send(Command::Space(SpaceRequest::LoadCandidates { space: space.clone() }));
    let candidates = a.wait("candidates", |m| {
        m.space_updates.iter().rev().find_map(|update| match update {
            SpaceUpdate::Candidates { space: s, candidates } if *s == space => Some(candidates.clone()),
            _ => None,
        })
    });
    let ids: Vec<&str> = candidates.iter().map(|candidate| &*candidate.id).collect();
    assert!(ids.contains(&room_a.as_ref()) && ids.contains(&room_b.as_ref()) && ids.contains(&room_c.as_ref()));
    assert!(!ids.contains(&space.as_ref()), "the space itself isn't a candidate");

    // Add two existing rooms; both report progress and appear in the home.
    a.send(Command::Space(SpaceRequest::AddChildren {
        space: space.clone(),
        children: Box::new([room_a.clone(), room_b.clone()]),
    }));
    let progress = a.wait("add progress", |m| {
        let results: Vec<(Arc<str>, SpaceAddState)> = m
            .space_updates
            .iter()
            .filter_map(|update| match update {
                SpaceUpdate::AddProgress { space: s, child, state }
                    if *s == space && !matches!(state, SpaceAddState::Adding) =>
                {
                    Some((child.clone(), state.clone()))
                }
                _ => None,
            })
            .collect();
        (results.len() >= 2).then_some(results)
    });
    assert!(progress.iter().all(|(_, state)| *state == SpaceAddState::Added), "add results: {progress:?}");
    a.wait("home lists both rooms", |m| {
        let home = m.space_home.as_ref()?;
        (home.id == space && home.children.len() == 2 && home.children.iter().all(|child| child.joined)).then_some(())
    });
    a.wait("space bar counts two rooms", |m| m.spaces.iter().find(|s| s.id == space && s.rooms == 2).map(drop));

    // The child's m.space.parent is written when the user may send it.
    let space_id = RoomId::parse(&*space).expect("space id");
    let room_a_id = RoomId::parse(&*room_a).expect("room id");
    let has_parent = alice.with_client(async |client: &Client| {
        client.sync_once(SyncSettings::default()).await.expect("sync");
        let room = client.get_room(&room_a_id).expect("room synced");
        room.get_state_event_static_for_key::<SpaceParentEventContent, _>(&space_id)
            .await
            .expect("state read")
            .is_some()
    });
    assert!(has_parent, "m.space.parent is set on the child");

    // Marking a child suggested shows in the home.
    a.send(Command::Space(SpaceRequest::SetSuggested {
        space: space.clone(),
        child: room_a.clone(),
        suggested: true,
    }));
    a.wait("Alpha suggested", |m| {
        m.space_home.as_ref().filter(|home| home.id == space && home.children.iter().any(|c| c.id == room_a && c.suggested)).map(drop)
    });

    // Removing a child drops it from the home.
    a.send(Command::Space(SpaceRequest::RemoveChild { space: space.clone(), child: room_b.clone() }));
    a.wait("Beta removed", |m| {
        let home = m.space_home.as_ref()?;
        (home.id == space && home.children.len() == 1 && home.children[0].id == room_a).then_some(())
    });

    // A subspace created in the space shows up in its home.
    let subspace = navigate(&mut a, Command::CreateRoom(NewRoom { space: true, parent: Some(space.clone()), ..new_room("Wing") }));
    a.wait("subspace in the home", |m| {
        m.space_home.as_ref().filter(|home| home.id == space && home.children.iter().any(|c| c.id == subspace && c.is_space)).map(drop)
    });

    // Reordering through the order field puts the subspace first.
    a.send(Command::Space(SpaceRequest::Reorder {
        space: space.clone(),
        children: Box::new([subspace.clone(), room_a.clone()]),
    }));
    a.wait("reordered", |m| {
        let home = m.space_home.as_ref()?;
        (home.id == space && home.children.len() == 2 && home.children[0].id == subspace && home.children[1].id == room_a)
            .then_some(())
    });

    // The room's parents are the spaces that list it.
    a.send(Command::Space(SpaceRequest::Parents { room: room_a.clone() }));
    let parents = a.wait("room parents", |m| {
        m.space_updates.iter().rev().find_map(|update| match update {
            SpaceUpdate::Parents { room: r, spaces } if *r == room_a => Some(spaces.clone()),
            _ => None,
        })
    });
    assert!(parents.iter().any(|parent| parent.id == space), "the room's parent space is listed");

    // Bob joins the space and gets the permission flags his power level allows.
    a.send(Command::Invite { room: space.clone(), user: bob.id.as_str().into() });
    b.wait("invite", |m| m.summary(&space).filter(|r| r.is_invite).map(drop));
    b.send(Command::JoinRoom(space.clone()));
    b.wait("joined the space", |m| m.spaces.iter().any(|s| s.id == space).then_some(()));

    b.send(Command::SelectSpace(Some(space.clone())));
    let bob_home = b.wait("Bob's space home", |m| m.space_home.clone().filter(|h| h.id == space));
    assert!(!bob_home.can_add_children, "a member without power can't change the space's children");
    assert!(!bob_home.can_edit_details, "a member without power can't edit the space");

    // Space members are listed and moderated through the space opened as the engine's room.
    a.send(Command::OpenRoom(space.clone()));
    a.send(Command::LoadMembers);
    let members = a.wait("space members", |m| {
        m.members.get(&space).filter(|list| list.len() == 2 && list.iter().any(|member| &*member.user_id == bob.id.as_str())).cloned()
    });
    assert_eq!(&*members[0].user_id, alice.id, "the creator sorts first");
    a.send(Command::Moderate { user: bob.id.as_str().into(), action: Moderation::Kick, reason: None });
    a.wait("Bob kicked from the space", |m| {
        m.members.get(&space).filter(|list| list.len() == 1 && &*list[0].user_id == alice.id.as_str()).map(drop)
    });

    // Leaving the space offers its rooms with the last-admin warning.
    a.send(Command::Space(SpaceRequest::PrepareLeave { space: space.clone() }));
    let leave = a.wait("leave plan", |m| {
        m.space_updates.iter().rev().find_map(|update| match update {
            SpaceUpdate::LeavePrepared(Some(leave)) if leave.space == space => Some(leave.clone()),
            _ => None,
        })
    });
    let ids: Vec<&str> = leave.rooms.iter().map(|room| &*room.id).collect();
    assert!(
        ids.contains(&space.as_ref()) && ids.contains(&room_a.as_ref()) && ids.contains(&subspace.as_ref()),
        "leave lists the space and its rooms: {ids:?}"
    );
    assert!(
        leave.rooms.iter().any(|room| room.id == space && room.is_last_owner),
        "the creator is warned as the last admin"
    );
    let all: Box<[Arc<str>]> = leave.rooms.iter().map(|room| room.id.clone()).collect();
    a.send(Command::Space(SpaceRequest::Leave { space: space.clone(), rooms: all }));
    a.wait("space gone from the space bar", |m| m.spaces.iter().all(|s| s.id != space).then_some(()));
    a.wait("space home closed", |m| m.space_home.is_none().then_some(()));
    a.wait("Alpha left too", |m| m.summary(&room_a).is_none().then_some(()));
}
