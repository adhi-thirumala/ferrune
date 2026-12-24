//! Asking to join rooms, previewing rooms the user isn't in, and answering those who ask.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use ferrune_l10n::msg;
use futures_util::StreamExt;
use matrix_sdk::{
    Client, Room, RoomState,
    room::knock_requests::KnockRequest as SdkKnockRequest,
    ruma::{
        OwnedRoomId, OwnedRoomOrAliasId, OwnedServerName, OwnedUserId, RoomId, RoomOrAliasId, ServerName, UserId,
        room::RoomType,
    },
};
use tokio::task::JoinHandle;
use tracing::warn;

use crate::{
    Event, convert,
    directory::{self, JoinRule},
    engine::{Ctx, Task},
    problem::{Problem, problem},
    room_settings,
    vm::MediaRef,
};

/// What the UI asks for.
#[derive(Debug)]
pub enum KnockRequest {
    /// Preview an unjoined room by room ID, alias or link.
    Preview { address: String, via: Box<[Arc<str>]> },
    /// Ask to join a room whose join rule allows knocking.
    Knock { room: String, reason: Option<String>, via: Box<[Arc<str>]> },
    /// Approve a request by inviting the user.
    Approve { room: Arc<str>, user: Arc<str> },
    /// Deny a request by kicking the user, or banning them when `ban` is set.
    Deny { room: Arc<str>, user: Arc<str>, ban: bool },
    /// Mark a request as seen.
    MarkSeen { room: Arc<str>, user: Arc<str> },
    /// Withdraw a knock the user sent.
    Cancel { room: Arc<str> },
}

/// What the engine answers.
#[derive(Debug)]
pub enum KnockUpdate {
    /// An unjoined room's name, topic, member count and how it can be joined.
    Preview(RoomPreview),
    /// The open room's pending join requests, after every change.
    Requests { room: Arc<str>, requests: Box<[JoinRequest]> },
    /// A knock the user sent went through.
    Knocked { room: Arc<str> },
    /// A knock the user sent was accepted (invited) or denied.
    Answered { room: Arc<str>, name: Arc<str>, accepted: bool },
}

/// A room the user isn't in, as its preview shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomPreview {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub topic: Option<Arc<str>>,
    pub avatar: Option<MediaRef>,
    pub alias: Option<Arc<str>>,
    pub members: u64,
    pub is_space: bool,
    pub join_rule: JoinRule,
    /// Servers to join or knock through.
    pub via: Box<[Arc<str>]>,
    /// The address to join or knock with: the alias when known, else the room ID.
    pub address: Arc<str>,
    /// Joining directly can work.
    pub can_join: bool,
    /// Asking to join is offered.
    pub can_knock: bool,
    pub joined: bool,
    pub invited: bool,
    pub knocked: bool,
    pub banned: bool,
}

/// Someone asking to join the open room.
#[derive(Clone, Debug, PartialEq)]
pub struct JoinRequest {
    pub user_id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
    /// When the request was sent, in milliseconds since the epoch.
    pub ts: Option<i64>,
    /// The message they sent with the request.
    pub reason: Option<Arc<str>>,
    pub seen: bool,
}

pub(crate) struct Knocks {
    ctx: Arc<Ctx>,
    client: Client,
    /// The open room's knock-request subscription, dropped when another room opens.
    watching: Option<(Arc<str>, Task)>,
    /// Rooms we knocked on, to report when the answer arrives.
    pending: Arc<Mutex<HashMap<OwnedRoomId, Arc<str>>>>,
    _watch: Task,
}

impl Knocks {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let watch = watch_answers(ctx.clone(), client.clone(), pending.clone());
        Self { ctx, client, watching: None, pending, _watch: watch }
    }

    pub fn handle(&mut self, request: KnockRequest) {
        let (ctx, client) = (self.ctx.clone(), self.client.clone());
        match request {
            KnockRequest::Preview { address, via } => {
                ctx.tasks().spawn(async move {
                    let (target, mut servers) = match directory::parse_address(address.trim()) {
                        Ok(parsed) => parsed,
                        Err(err) => return ctx.error(msg!("Couldn't open the room"), err),
                    };
                    servers.extend(parse_via(&via));
                    match preview_of(&client, &target, servers).await {
                        Ok(preview) => ctx.emit(Event::Knock(KnockUpdate::Preview(preview))),
                        Err(err) => ctx.error(msg!("Couldn't load the room"), err),
                    }
                });
            }
            KnockRequest::Knock { room, reason, via } => {
                let pending = self.pending.clone();
                ctx.tasks().spawn(async move {
                    let (target, mut servers) = match directory::parse_address(room.trim()) {
                        Ok(parsed) => parsed,
                        Err(err) => return ctx.error(msg!("Couldn't ask to join"), err),
                    };
                    servers.extend(parse_via(&via));
                    let reason = reason.map(|r| r.trim().to_owned()).filter(|r| !r.is_empty());
                    match client.knock(target.clone(), reason, servers).await {
                        Ok(room) => {
                            let id = room.room_id().to_owned();
                            let name = room_name(&room, Some(&target));
                            pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), name);
                            ctx.emit(Event::Knock(KnockUpdate::Knocked { room: Arc::from(id.as_str()) }));
                        }
                        Err(err) => ctx.error(msg!("Couldn't ask to join"), err),
                    }
                });
            }
            KnockRequest::Approve { room, user } => {
                ctx.tasks().spawn(async move {
                    let Some(room) = get_room(&ctx, &client, &room) else { return };
                    let Some(user) = parse_user(&ctx, &user) else { return };
                    if let Err(err) = room.invite_user_by_id(&user).await {
                        ctx.error(msg!("Couldn't approve the request"), err);
                    }
                });
            }
            KnockRequest::Deny { room, user, ban } => {
                ctx.tasks().spawn(async move {
                    let Some(room) = get_room(&ctx, &client, &room) else { return };
                    let Some(user) = parse_user(&ctx, &user) else { return };
                    let result = if ban { room.ban_user(&user, None).await } else { room.kick_user(&user, None).await };
                    if let Err(err) = result {
                        ctx.error(msg!("Couldn't deny the request"), err);
                    }
                });
            }
            KnockRequest::MarkSeen { room, user } => {
                ctx.tasks().spawn(async move {
                    let Some(room) = get_room(&ctx, &client, &room) else { return };
                    let Some(user) = parse_user(&ctx, &user) else { return };
                    if let Err(err) = room.mark_knock_requests_as_seen(&[user]).await {
                        ctx.error(msg!("Couldn't mark the request as seen"), err);
                    }
                });
            }
            KnockRequest::Cancel { room } => {
                self.forget(&room);
                ctx.tasks().spawn(async move {
                    let Some(room) = get_room(&ctx, &client, &room) else { return };
                    if let Err(err) = room_settings::leave(&room, None).await {
                        ctx.error(msg!("Couldn't cancel the request"), err);
                    }
                });
            }
        }
    }

    /// Watches the open room for join requests, when the user may invite people to it.
    pub fn watch_room(&mut self, room: &Room) {
        self.unwatch();
        let (ctx, room) = (self.ctx.clone(), room.clone());
        let id: Arc<str> = Arc::from(room.room_id().as_str());
        let watched = id.clone();
        let task = ctx.tasks().task(async move {
            let own = room.own_user_id().to_owned();
            let power = room.power_levels_or_default().await;
            if !power.user_can_invite(&own) {
                return;
            }
            let (requests, handle) = match room.subscribe_to_knock_requests().await {
                Ok(subscription) => subscription,
                Err(err) => {
                    warn!("couldn't watch join requests: {err}");
                    return;
                }
            };
            let _handle = AbortOnDrop(handle);
            let mut requests = std::pin::pin!(requests);
            while let Some(requests) = requests.next().await {
                let views: Box<[JoinRequest]> = requests.iter().map(join_request).collect();
                ctx.emit(Event::Knock(KnockUpdate::Requests { room: watched.clone(), requests: views }));
            }
        });
        self.watching = Some((id, task));
    }

    /// Stops watching the open room for join requests.
    pub fn unwatch(&mut self) {
        self.watching = None;
    }

    /// Stops treating a room's knock as pending, so leaving it isn't reported as a denial.
    pub fn forget(&self, room: &str) {
        if let Ok(id) = RoomId::parse(room) {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        }
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Joins a room by address, or shows its preview when joining isn't possible directly
/// (knocking, invite-only, banned).
pub(crate) async fn join_address(ctx: Arc<Ctx>, client: Client, address: String, via: Box<[Arc<str>]>) {
    let (target, mut servers) = match directory::parse_address(address.trim()) {
        Ok(parsed) => parsed,
        Err(err) => return ctx.error(msg!("Couldn't join"), err),
    };
    servers.extend(parse_via(&via));
    match client.join_room_by_id_or_alias(&target, &servers).await {
        Ok(room) => ctx.emit(Event::Navigate(Arc::from(room.room_id().as_str()))),
        Err(join_err) => match preview_of(&client, &target, servers).await {
            Ok(preview) => ctx.emit(Event::Knock(KnockUpdate::Preview(preview))),
            Err(_) => ctx.report(problem!(tr!("Couldn't join {room}: {reason}", room = target, reason = join_err))),
        },
    }
}

/// Opens an unjoined room: known rooms open directly, others show their preview.
pub(crate) async fn preview_target(
    ctx: &Arc<Ctx>,
    client: &Client,
    target: OwnedRoomOrAliasId,
    via: Vec<OwnedServerName>,
) {
    match preview_of(client, &target, via).await {
        Ok(preview) if preview.joined || preview.invited || preview.knocked => {
            ctx.emit(Event::Navigate(Arc::from(&*preview.id)))
        }
        Ok(preview) => ctx.emit(Event::Knock(KnockUpdate::Preview(preview))),
        Err(err) => ctx.error(msg!("Couldn't open the room"), err),
    }
}

async fn preview_of(client: &Client, target: &RoomOrAliasId, via: Vec<OwnedServerName>) -> Result<RoomPreview, Problem> {
    let preview = client.get_room_preview(target, via.clone()).await?;
    Ok(room_preview(&preview, target, via))
}

fn room_preview(preview: &matrix_sdk::room_preview::RoomPreview, target: &RoomOrAliasId, via: Vec<OwnedServerName>) -> RoomPreview {
    let join_rule = preview.join_rule.as_ref().map(JoinRule::from).unwrap_or_default();
    let state = preview.state;
    let joined = state == Some(RoomState::Joined);
    let invited = state == Some(RoomState::Invited);
    let knocked = state == Some(RoomState::Knocked);
    let banned = state == Some(RoomState::Banned);
    let settled = joined || invited || knocked || banned;
    let name = preview
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
        .or_else(|| preview.canonical_alias.as_ref().map(|alias| alias.as_str()))
        .unwrap_or(preview.room_id.as_str());
    RoomPreview {
        id: Arc::from(preview.room_id.as_str()),
        name: Arc::from(name),
        topic: preview.topic.as_deref().filter(|topic| !topic.is_empty()).map(Arc::from),
        avatar: preview.avatar_url.as_deref().map(MediaRef::plain),
        alias: preview.canonical_alias.as_ref().map(|alias| Arc::from(alias.as_str())),
        members: preview.num_joined_members,
        is_space: preview.room_type == Some(RoomType::Space),
        join_rule,
        via: via.iter().map(|server| Arc::from(server.as_str())).collect(),
        address: Arc::from(target.as_str()),
        can_join: join_rule.can_join() && !settled,
        can_knock: join_rule.is_knock() && !settled,
        joined,
        invited,
        knocked,
        banned,
    }
}

fn join_request(request: &SdkKnockRequest) -> JoinRequest {
    let info = &request.member_info;
    let name = info
        .display_name
        .as_deref()
        .filter(|name| !name.is_empty())
        .map(Arc::from)
        .unwrap_or_else(|| Arc::from(info.user_id.localpart()));
    JoinRequest {
        user_id: Arc::from(info.user_id.as_str()),
        name,
        avatar: info.avatar_url.as_deref().map(MediaRef::plain),
        ts: request.timestamp.map(|ts| u64::from(ts) as i64),
        reason: info.reason.as_deref().filter(|reason| !reason.trim().is_empty()).map(Arc::from),
        seen: request.is_seen,
    }
}

fn room_name(room: &Room, fallback: Option<&RoomOrAliasId>) -> Arc<str> {
    room.cached_display_name()
        .map(|name| convert::display_name(&name))
        .or_else(|| fallback.map(|target| Arc::from(target.as_str())))
        .unwrap_or_else(|| Arc::from(room.room_id().as_str()))
}

fn parse_via(via: &[Arc<str>]) -> Vec<OwnedServerName> {
    via.iter().filter_map(|server| ServerName::parse(&**server).ok()).collect()
}

fn get_room(ctx: &Ctx, client: &Client, room: &str) -> Option<Room> {
    let room = RoomId::parse(room).ok().and_then(|id| client.get_room(&id));
    if room.is_none() {
        ctx.error(msg!("Unknown room"), problem!(tr!("you aren't in this room")));
    }
    room
}

fn parse_user(ctx: &Ctx, user: &str) -> Option<OwnedUserId> {
    UserId::parse(user).inspect_err(|err| ctx.report(problem!(tr!("{user} isn't a user ID: {reason}", user, reason = err)))).ok()
}

/// Watches the rooms the user knocked on, reporting when the knock is accepted (an invite
/// arrives) or denied (kicked or banned).
fn watch_answers(ctx: Arc<Ctx>, client: Client, pending: Arc<Mutex<HashMap<OwnedRoomId, Arc<str>>>>) -> Task {
    ctx.tasks().task(async move {
        let mut updates = client.subscribe_to_all_room_updates();
        // Rooms knocked on before this session started are tracked too.
        for room in client.rooms() {
            if room.state() == RoomState::Knocked {
                let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
                pending.entry(room.room_id().to_owned()).or_insert_with(|| room_name(&room, None));
            }
        }
        loop {
            let tracked: Vec<(OwnedRoomId, Arc<str>)> = {
                let pending = pending.lock().unwrap_or_else(|e| e.into_inner());
                pending.iter().map(|(id, name)| (id.clone(), name.clone())).collect()
            };
            for (id, name) in tracked {
                let outcome = match client.get_room(&id).map(|room| room.state()) {
                    Some(RoomState::Knocked) => continue,
                    Some(RoomState::Invited | RoomState::Joined) => Some(true),
                    Some(RoomState::Left | RoomState::Banned) => Some(false),
                    None => None,
                };
                pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                if let Some(accepted) = outcome {
                    ctx.emit(Event::Knock(KnockUpdate::Answered { room: Arc::from(id.as_str()), name, accepted }));
                }
            }
            if updates.recv().await.is_err() {
                break;
            }
        }
    })
}
