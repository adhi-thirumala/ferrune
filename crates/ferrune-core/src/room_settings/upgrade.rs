//! Replacing a room with one of another version, as Element does it: the server makes the new
//! room and closes the old one; the client brings the members and the parent spaces along.

use std::{collections::HashSet, sync::Arc, time::Duration};

use ferrune_l10n::{tr, trn};
use matrix_sdk::{
    Client, Room, RoomMemberships,
    ruma::{
        OwnedUserId, RoomVersionId,
        api::client::room::upgrade_room,
        events::{
            StateEventType,
            space::{child::SpaceChildEventContent as Child, parent::SpaceParentEventContent},
        },
    },
};
use serde_json::json;
use tracing::warn;

use super::{RoomSettingsUpdate, config::{Access, child_of}, edit, emit};
use crate::{convert::room_name, engine::Ctx, problem::Problem};

/// How long the new room may take to sync.
const NEW_ROOM: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpgradeStep {
    /// The server makes the new room and closes the old one.
    Creating,
    /// Waiting for the new room to arrive.
    Loading,
    Inviting { done: usize, total: usize },
    Spaces { done: usize, total: usize },
}

/// The room that replaced another.
#[derive(Clone, Debug, PartialEq)]
pub struct Upgraded {
    pub room: Arc<str>,
    /// What didn't come along; the new room exists regardless.
    pub problems: Box<[String]>,
}

pub(super) async fn upgrade(ctx: &Ctx, room: &Room, version: &str, invite: bool, access: Option<Access>) -> Result<Upgraded, Problem> {
    let step = |step| emit(ctx, RoomSettingsUpdate::UpgradeStep { room: Arc::from(room.room_id().as_str()), step });
    let version = RoomVersionId::try_from(version)?;
    let client = room.client();
    let own = room.own_user_id();

    // Read before the upgrade: the old room's members may start to leave it afterwards.
    let members = if invite { room.members(RoomMemberships::ACTIVE).await? } else { Vec::new() };
    let mut invitees: Vec<OwnedUserId> = members.iter().map(|member| member.user_id().to_owned()).filter(|user| user != own).collect();
    let parents = parents(&client, room).await;

    step(UpgradeStep::Creating);
    let mut request = upgrade_room::v3::Request::new(room.room_id().to_owned(), version);
    // From version 12 on creators rank above every level, which the levels the server copies
    // can't express.
    request.additional_creators = other_creators(room);
    let id = client.send(request).await?.replacement_room;

    step(UpgradeStep::Loading);
    let mut problems = Vec::new();
    let Ok(new) = tokio::time::timeout(NEW_ROOM, client.await_room_remote_echo(&id)).await else {
        problems.push(tr!("The new room is taking long to load, so nobody was invited to it").to_owned());
        return Ok(Upgraded { room: Arc::from(id.as_str()), problems: problems.into() });
    };

    if let Some(access) = access {
        let changed = match edit::join_rule(&access, new.join_rule().as_ref()) {
            Ok(rule) => new.privacy_settings().update_join_rule(rule).await.map_err(Problem::from),
            Err(err) => Err(err),
        };
        if let Err(err) = changed {
            problems.push(tr!("Couldn't change who can join: {reason}", reason = err.shown));
        }
    }

    if !invitees.is_empty() {
        // Servers may bring some members along themselves.
        if let Ok(present) = new.members(RoomMemberships::ACTIVE | RoomMemberships::BAN).await {
            let present: HashSet<_> = present.iter().map(|member| member.user_id().to_owned()).collect();
            invitees.retain(|user| !present.contains(user));
        }
        let total = invitees.len();
        let mut failed = 0_usize;
        for (done, user) in invitees.iter().enumerate() {
            step(UpgradeStep::Inviting { done, total });
            if let Err(err) = new.invite_user_by_id(user).await {
                warn!("couldn't invite {user} to the upgraded room: {err}");
                failed += 1;
            }
        }
        if failed > 0 {
            problems.push(trn!(
                "{n} of {total} people couldn't be invited to the new room",
                "{n} of {total} people couldn't be invited to the new room",
                failed,
                total,
            ));
        }
    }

    let total = parents.len();
    for (done, (space, child)) in parents.into_iter().enumerate() {
        step(UpgradeStep::Spaces { done, total });
        if let Err(err) = replace_child(&space, room, &new, child).await {
            problems.push(tr!("Couldn't replace the room in {space}: {reason}", space = room_name(&space), reason = err));
        }
    }
    Ok(Upgraded { room: Arc::from(id.as_str()), problems: problems.into() })
}

/// The creators of `room` besides the user, when its version ranks them above everyone.
fn other_creators(room: &Room) -> Vec<OwnedUserId> {
    if !room.clone_info().room_version_rules_or_default().authorization.explicitly_privilege_room_creators {
        return Vec::new();
    }
    room.creators().unwrap_or_default().into_iter().filter(|user| user != room.own_user_id()).collect()
}

/// The joined spaces listing `room` that the user may change.
async fn parents(client: &Client, room: &Room) -> Vec<(Room, Child)> {
    let mut parents = Vec::new();
    for space in client.joined_space_rooms() {
        let Some(child) = child_of(room, &space).await else { continue };
        let allowed = space
            .power_levels()
            .await
            .is_ok_and(|power| power.user_can_send_state(space.own_user_id(), StateEventType::SpaceChild));
        if allowed {
            parents.push((space, child));
        }
    }
    parents
}

/// Lists `new` in `space` in the place of `old`.
async fn replace_child(space: &Room, old: &Room, new: &Room, mut child: Child) -> matrix_sdk::Result<()> {
    // Our own server is in the new room for sure.
    let via = vec![new.own_user_id().server_name().to_owned()];
    child.via = via.clone();
    space.send_state_event_for_key(new.room_id(), child).await?;
    space.send_state_event_raw("m.space.child", old.room_id().as_str(), json!({})).await?;
    let mut parent = SpaceParentEventContent::new(via);
    let previous = old.get_state_event_static_for_key::<SpaceParentEventContent, _>(space.room_id()).await?;
    if let Some(previous) = previous.and_then(|event| event.deserialize().ok())
        && let Some(previous) = previous.as_sync().and_then(|event| event.as_original())
    {
        parent.canonical = previous.content.canonical;
        new.send_state_event_for_key(space.room_id(), parent).await?;
    }
    Ok(())
}
