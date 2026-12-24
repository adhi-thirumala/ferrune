//! Leaving, forgetting and deleting rooms.

use std::{sync::Arc, time::Duration};

use ferrune_l10n::trn;
use matrix_sdk::{
    Client, Room, RoomMemberships, RoomState,
    reqwest::{self, Method},
    ruma::{
        OwnedUserId, UserId,
        api::client::{
            membership::{get_member_events, leave_room},
            room::{Visibility, aliases},
        },
        events::{
            StateEventType,
            room::{
                join_rules::{AllowRule, JoinRule},
                member::MembershipState,
                power_levels::RoomPowerLevels,
            },
        },
    },
    sync::RoomUpdate,
};
use matrix_sdk_base::RoomStateFilter;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tracing::warn;

use super::{RoomSettingsUpdate, emit, server_state};
use crate::{
    convert::room_name,
    engine::Ctx,
    problem::{Problem, problem},
    vm::MediaRef,
};

/// How long the sync may take to say we left before forgetting the room anyway.
const LEFT: Duration = Duration::from_secs(5);
/// How often to ask whether the server finished deleting a room.
const POLL: Duration = Duration::from_millis(500);

/// What leaving a room means for the user and the room.
#[derive(Clone, Debug, PartialEq)]
pub struct LeaveCheck {
    pub room: Arc<str>,
    pub name: Arc<str>,
    /// Nobody else is in the room.
    pub alone: bool,
    pub rejoin: Rejoin,
    /// Others stay, but none of them can change the room's roles.
    pub last_admin: bool,
}

/// How the user could come back after leaving.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejoin {
    Freely,
    /// Only by asking to join.
    Ask,
    /// Only when invited.
    Invite,
}

/// What it takes to delete a room.
#[derive(Clone, Debug, PartialEq)]
pub struct DeleteCheck {
    pub room: Arc<str>,
    pub name: Arc<str>,
    pub is_space: bool,
    /// How many people are in the room or invited, besides the user.
    pub others: usize,
    /// Names of those the user can't remove, for having the same or a higher role.
    pub blockers: Box<[Arc<str>]>,
    /// The user's role lets them close the room and remove people.
    pub allowed: bool,
    /// The user administers the server, which can erase the room.
    pub server: bool,
}

impl DeleteCheck {
    /// Whether deleting can succeed.
    pub fn possible(&self) -> bool {
        self.server || (self.allowed && self.blockers.is_empty())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteStep {
    /// Making the room invite only, unlisting it and removing its addresses.
    Closing,
    Removing { done: usize, total: usize },
    /// The server erases the room.
    Erasing,
    Leaving,
}

/// A room the user left or was removed from.
#[derive(Clone, Debug, PartialEq)]
pub struct LeftRoom {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
    pub is_space: bool,
    pub banned: bool,
}

pub(super) async fn check_leave(room: &Room) -> LeaveCheck {
    let client = room.client();
    let own = room.own_user_id();
    let joined = |id| client.get_room(id).is_some_and(|room| room.state() == RoomState::Joined);
    let rejoin = match room.join_rule() {
        Some(JoinRule::Public) => Rejoin::Freely,
        Some(JoinRule::Restricted(rule) | JoinRule::KnockRestricted(rule))
            if rule.allow.iter().any(|rule| matches!(rule, AllowRule::RoomMembership(m) if joined(&m.room_id))) =>
        {
            Rejoin::Freely
        }
        Some(JoinRule::Knock | JoinRule::KnockRestricted(_)) => Rejoin::Ask,
        _ => Rejoin::Invite,
    };
    // The count comes with the sync, so a room just joined may not have it yet.
    let alone = room.joined_members_count() <= 1
        && room.members(RoomMemberships::JOIN).await.is_ok_and(|members| members.len() <= 1);
    LeaveCheck {
        room: Arc::from(room.room_id().as_str()),
        name: room_name(room),
        alone,
        rejoin,
        last_admin: !alone && last_admin(room, own).await,
    }
}

/// Whether `own` is the only one in `room` who can change its roles.
async fn last_admin(room: &Room, own: &UserId) -> bool {
    let power = room.power_levels_or_default().await;
    let admin = |user: &UserId| power.user_can_send_state(user, StateEventType::RoomPowerLevels);
    // Everyone is an admin, or the user isn't one.
    if !admin(own) || power.users_default >= power.for_state(StateEventType::RoomPowerLevels) {
        return false;
    }
    let creators = power.rules.privileged_creators.iter().flatten();
    for user in creators.chain(power.users.keys()).filter(|user| *user != own && admin(user)) {
        if let Ok(Some(member)) = room.get_member(user).await
            && *member.membership() == MembershipState::Join
        {
            return false;
        }
    }
    true
}

/// Leaves `room` and the older versions of it. An invite or a request to join is withdrawn from
/// `room` alone: turning down a room's new version isn't leaving the old one.
pub(crate) async fn leave(room: &Room, reason: Option<String>) -> matrix_sdk::Result<()> {
    if matches!(room.state(), RoomState::Invited | RoomState::Knocked) && replaces_joined(room) {
        // The SDK's leaving takes the older versions along, so this asks the server directly.
        let updates = room.subscribe_to_updates();
        let mut request = leave_room::v3::Request::new(room.room_id().to_owned());
        request.reason = reason;
        room.client().send(request).await?;
        if let Err(err) = forget_once_left(room, updates).await {
            warn!("couldn't forget {}: {err}", room.room_id());
        }
        return Ok(());
    }
    if let Some(reason) = reason {
        let mut request = leave_room::v3::Request::new(room.room_id().to_owned());
        request.reason = Some(reason);
        // The SDK leaves without a reason, so this request brings it; the SDK's then finds us
        // gone already, which it accepts, and updates its store.
        if let Err(err) = room.client().send(request).await {
            warn!("couldn't leave with a reason: {err}");
        }
    }
    room.leave().await
}

/// Whether the user is in the room `room` replaces.
fn replaces_joined(room: &Room) -> bool {
    let older = room.predecessor_room().and_then(|older| room.client().get_room(&older.room_id));
    older.is_some_and(|older| older.state() == RoomState::Joined)
}

/// Forgets a room just left once `updates`, subscribed to before leaving, says the sync knows
/// too: it would bring a forgotten room back.
pub(super) async fn forget_once_left(room: &Room, mut updates: broadcast::Receiver<RoomUpdate>) -> matrix_sdk::Result<()> {
    let left = async {
        loop {
            match updates.recv().await {
                Ok(RoomUpdate::Left { .. }) | Err(broadcast::error::RecvError::Closed) => break,
                _ => {}
            }
        }
    };
    if tokio::time::timeout(LEFT, left).await.is_err() {
        warn!("the sync didn't confirm leaving {} within {LEFT:?}", room.room_id());
    }
    room.forget().await
}

pub(super) fn left_rooms(client: &Client) -> Arc<[LeftRoom]> {
    let mut rooms: Vec<LeftRoom> = client
        .rooms_filtered(RoomStateFilter::LEFT | RoomStateFilter::BANNED)
        .iter()
        .map(|room| LeftRoom {
            id: Arc::from(room.room_id().as_str()),
            name: room_name(room),
            avatar: room.avatar_url().map(|uri| MediaRef::plain(&uri)),
            is_space: room.is_space(),
            banned: room.state() == RoomState::Banned,
        })
        .collect();
    rooms.sort_by_cached_key(|room| (room.name.to_lowercase(), room.id.clone()));
    rooms.into()
}

pub(super) async fn check_delete(room: &Room) -> matrix_sdk::Result<DeleteCheck> {
    let own = room.own_user_id();
    let (power, members, server) = tokio::join!(
        room.power_levels_or_default(),
        room.members(RoomMemberships::ACTIVE | RoomMemberships::KNOCK),
        ServerAdmin::check(room.client()),
    );
    let members = members?;
    let others = members.iter().filter(|member| member.user_id() != own);
    Ok(DeleteCheck {
        room: Arc::from(room.room_id().as_str()),
        name: room_name(room),
        is_space: room.is_space(),
        others: others.clone().count(),
        blockers: others
            .filter(|member| !power.user_can_kick_user(own, member.user_id()))
            .map(|member| Arc::from(member.name()))
            .collect(),
        allowed: can_close(&power, own),
        server: server.is_some(),
    })
}

fn can_close(power: &RoomPowerLevels, own: &UserId) -> bool {
    power.user_can_kick(own)
        && [StateEventType::RoomJoinRules, StateEventType::RoomCanonicalAlias]
            .into_iter()
            .all(|kind| power.user_can_send_state(own, kind))
}

/// Closes and empties `room`, then leaves and forgets it. Every step looks at what the server
/// still has, so running it again after a failure picks up where it stopped.
pub(super) async fn delete(ctx: &Ctx, room: &Room, reason: Option<String>) -> Result<(), Problem> {
    let step = |step| emit(ctx, RoomSettingsUpdate::DeleteStep { room: Arc::from(room.room_id().as_str()), step });
    let updates = room.subscribe_to_updates();
    if room.state() == RoomState::Joined {
        step(DeleteStep::Closing);
        let server = ServerAdmin::check(room.client()).await;
        // A server that erases the room doesn't need the user to be allowed the rest, but the
        // rest is what reaches the members on other servers.
        match empty(room, reason.as_deref(), step).await {
            Err(err) if server.is_none() => return Err(err),
            Err(err) => warn!("couldn't empty the room before erasing it: {}", err.log),
            Ok(()) => {}
        }
        if let Some(server) = server {
            step(DeleteStep::Erasing);
            server.erase(room).await?;
        }
        step(DeleteStep::Leaving);
        // Someone the server removed can still "leave", which tells this device.
        leave(room, reason).await?;
    } else {
        step(DeleteStep::Leaving);
    }
    Ok(forget_once_left(room, updates).await?)
}

async fn empty(room: &Room, reason: Option<&str>, step: impl Fn(DeleteStep)) -> Result<(), Problem> {
    let client = room.client();
    let privacy = room.privacy_settings();
    // First, so nobody comes back while the rest runs.
    let rule = server_state(room, StateEventType::RoomJoinRules).await?;
    if rule.as_ref().and_then(|rule| rule.get("join_rule")).is_some_and(|rule| rule != "invite") {
        privacy.update_join_rule(JoinRule::Invite).await?;
    }
    if privacy.get_room_visibility().await? == Visibility::Public {
        privacy.update_room_visibility(Visibility::Private).await?;
    }
    let published = server_state(room, StateEventType::RoomCanonicalAlias).await?.unwrap_or_default();
    if published.values().any(|value| value.as_str().is_some_and(|v| !v.is_empty()) || value.as_array().is_some_and(|v| !v.is_empty())) {
        privacy.update_canonical_alias(None, Vec::new()).await?;
    }
    let addresses = client.send(aliases::v3::Request::new(room.room_id().to_owned())).await?;
    for alias in &addresses.aliases {
        client.remove_room_alias(alias).await?;
    }

    let others = present(room).await?;
    let total = others.len();
    let mut failed = None;
    let mut failures = 0_usize;
    for (done, user) in others.iter().enumerate() {
        step(DeleteStep::Removing { done, total });
        if let Err(err) = room.kick_user(user, reason).await {
            warn!("couldn't remove {user}: {err}");
            failures += 1;
            failed.get_or_insert(err);
        }
    }
    match failed {
        None => Ok(()),
        Some(reason) => Err(Problem::new(
            trn!(
                "{n} of {total} people couldn't be removed ({reason})",
                "{n} of {total} people couldn't be removed ({reason})",
                failures,
                total,
                reason,
            ),
            format!("{failures} of {total} people couldn't be removed ({reason})"),
        )),
    }
}

/// Everyone in `room` besides the user, invited or asking to join included, as the server has it.
async fn present(room: &Room) -> Result<Vec<OwnedUserId>, Problem> {
    let request = get_member_events::v3::Request::new(room.room_id().to_owned());
    let response = room.client().send(request).await?;
    let own = room.own_user_id();
    Ok(response
        .chunk
        .iter()
        .filter_map(|event| event.deserialize().ok())
        .filter(|event| matches!(event.membership(), MembershipState::Join | MembershipState::Invite | MembershipState::Knock))
        .map(|event| event.state_key().to_owned())
        .filter(|user| user != own)
        .collect())
}

/// The admin API of Synapse, which Tuwunel has too, for a user who administers their server.
struct ServerAdmin {
    client: Client,
    token: String,
}

impl ServerAdmin {
    /// `None` when the server has no such API or the user isn't its admin.
    async fn check(client: Client) -> Option<Self> {
        let user = client.user_id()?.to_owned();
        let token = client.access_token()?;
        let admin = Self { client, token };
        let answer = admin.request(Method::GET, &["v1", "users", user.as_str(), "admin"], None).await.ok()?;
        (answer.get("admin") == Some(&Value::Bool(true))).then_some(admin)
    }

    /// Erases `room` from the server, removing its local members, and waits until it's done.
    async fn erase(&self, room: &Room) -> Result<(), Problem> {
        let id = room.room_id().as_str();
        self.request(Method::DELETE, &["v2", "rooms", id], Some(json!({ "block": false, "purge": true }))).await?;
        loop {
            tokio::time::sleep(POLL).await;
            let answer = self.request(Method::GET, &["v2", "rooms", id, "delete_status"], None).await?;
            // Every deletion of the room is listed, the one just asked for last.
            let status = answer.get("results").and_then(Value::as_array).and_then(|results| results.last());
            match status.and_then(|status| status.get("status")).and_then(Value::as_str) {
                Some("complete") | None => return Ok(()),
                Some("failed") => {
                    let error = status.and_then(|status| status.get("error")).and_then(Value::as_str);
                    return Err(match error {
                        Some(error) => Problem::verbatim(error),
                        None => problem!(tr!("the server couldn't erase the room")),
                    });
                }
                Some(_) => {}
            }
        }
    }

    async fn request(&self, method: Method, path: &[&str], body: Option<Value>) -> Result<Value, Problem> {
        let mut url = self.client.homeserver();
        url.path_segments_mut().map_err(|()| problem!(tr!("the server has no web address")))?.pop_if_empty().extend(["_synapse", "admin"]).extend(path);
        let mut request = self.client.http_client().raw().request(method, url).bearer_auth(&self.token);
        if let Some(body) = body {
            request = request.header("Content-Type", "application/json").body(body.to_string());
        }
        // The address stays out of the message; it names the room or user.
        let response = request.send().await.map_err(reqwest::Error::without_url)?;
        let status = response.status();
        let body = response.bytes().await.map_err(reqwest::Error::without_url)?;
        if !status.is_success() {
            let error = serde_json::from_slice::<Value>(&body).ok();
            let message = error.as_ref().and_then(|error| error.get("error")).and_then(Value::as_str);
            return Err(match message {
                Some(message) => Problem::verbatim(message),
                None => problem!(tr!("the server answered {status}", status)),
            });
        }
        Ok(serde_json::from_slice(&body)?)
    }
}
