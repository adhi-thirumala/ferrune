//! Room settings for any joined room or space: a live snapshot of what the settings dialog
//! shows, every change it can make, upgrading, leaving, forgetting and deleting.
//!
//! Requests name their room, so the dialog works for rooms that aren't open. Edits run one at
//! a time in the order they were asked for: several of them rewrite the same state event, and
//! each starts from the server's current copy so none undoes the one before it.

mod config;
mod edit;
mod leave;
mod upgrade;

use std::{sync::Arc, time::Duration};

use eyeball::Subscriber;
use matrix_sdk::{
    Client, HttpError, Room, RoomState,
    ruma::{
        OwnedRoomId, RoomId, ServerName,
        api::{client::state::get_state_event_for_key, error::ErrorKind},
        events::StateEventType,
    },
    sync::{JoinedRoomUpdate, State},
};
use matrix_sdk_base::RoomInfo;
use serde_json::{Map, Value};
use tokio::sync::{Notify, broadcast::error::RecvError, mpsc};
use tracing::warn;

pub use self::{
    config::{
        Access, BannedUser, HistoryAccess, Levels, Permission, Power, RoomConfig, RoomUser, RoomVersion, RoomVersions,
        SpaceOption,
    },
    edit::RoomEdit,
    leave::{DeleteCheck, DeleteStep, LeaveCheck, LeftRoom, Rejoin},
    upgrade::{UpgradeStep, Upgraded},
};
use self::config::ServerFacts;
use crate::{
    Event,
    engine::{Ctx, Task},
    members,
    vm::{Member, RoomLink},
};

/// How long after a change to wait for others before reporting the settings again: one sync
/// response touches a room several times.
const SETTLE: Duration = Duration::from_millis(50);

/// How long the sync may lag behind the server refusing someone it removed.
const REMOVED: Duration = Duration::from_secs(2);

/// What the UI asks for.
#[derive(Debug)]
pub enum RoomSettingsRequest {
    /// Report this room's settings, now and whenever they change, instead of the previous
    /// room's; answered with [`RoomSettingsUpdate::Config`].
    Open(Arc<str>),
    /// Stop reporting settings.
    Close,
    /// Answered with [`RoomSettingsUpdate::Saved`].
    Edit { room: Arc<str>, edit: RoomEdit },
    /// Joined members matching a query; answered with [`RoomSettingsUpdate::Found`].
    FindMembers { room: Arc<str>, query: String },
    /// Replace the room with one of another version, set to `access` if given; answered with
    /// [`RoomSettingsUpdate::Upgraded`].
    Upgrade { room: Arc<str>, version: Arc<str>, invite: bool, access: Option<Access> },
    /// Answered with [`RoomSettingsUpdate::Leaving`].
    CheckLeave(Arc<str>),
    /// Answered with [`RoomSettingsUpdate::Left`].
    Leave { room: Arc<str>, reason: Option<String>, forget: bool },
    /// Answered with [`RoomSettingsUpdate::Deleting`].
    CheckDelete(Arc<str>),
    /// Empty the room and leave it for good; reported with [`RoomSettingsUpdate::DeleteStep`],
    /// then [`RoomSettingsUpdate::Deleted`]. Asking again after a failure does what is left.
    Delete { room: Arc<str>, reason: Option<String> },
    /// Remove a left room from this account and device.
    Forget(Arc<str>),
    /// Answered with [`RoomSettingsUpdate::LeftRooms`], again after every [`Self::Forget`].
    LoadLeft,
    /// Show a room this one replaces or is replaced by, joining it if needed; answered with
    /// [`Event::Navigate`] and in any case [`RoomSettingsUpdate::Visited`].
    Visit(RoomLink),
}

impl RoomSettingsRequest {
    /// The room whose settings are on screen from this request on, if it changes that.
    pub(crate) fn watched(&self) -> Option<Option<Arc<str>>> {
        match self {
            Self::Open(room) => Some(Some(room.clone())),
            Self::Close => Some(None),
            _ => None,
        }
    }
}

/// What the engine answers.
#[derive(Debug)]
pub enum RoomSettingsUpdate {
    Config(Box<RoomConfig>),
    /// The user is no longer in the room whose settings were open.
    Gone(Arc<str>),
    /// An edit finished; a failure is also reported with [`Event::Error`].
    Saved { room: Arc<str>, ok: bool },
    Found { room: Arc<str>, query: String, members: Box<[Member]> },
    UpgradeStep { room: Arc<str>, step: UpgradeStep },
    Upgraded { room: Arc<str>, result: Result<Upgraded, String> },
    /// What leaving would mean.
    Leaving(LeaveCheck),
    Left { room: Arc<str>, result: Result<(), String> },
    /// What deleting would take.
    Deleting(DeleteCheck),
    DeleteStep { room: Arc<str>, step: DeleteStep },
    Deleted { room: Arc<str>, result: Result<(), String> },
    LeftRooms(Arc<[LeftRoom]>),
    Visited(Arc<str>),
}

pub(crate) struct RoomSettings {
    ctx: Arc<Ctx>,
    client: Client,
    edits: mpsc::UnboundedSender<(Room, RoomEdit)>,
    /// Asks the watch to fetch again what the server doesn't sync.
    refresh: Arc<Notify>,
    /// Reports the open settings.
    watch: Option<Task>,
    _edits: Task,
}

impl RoomSettings {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let (edits, queue) = mpsc::unbounded_channel();
        let refresh = Arc::new(Notify::new());
        let task = ctx.tasks().task(run_edits(ctx.clone(), queue, refresh.clone()));
        Self { ctx, client, edits, refresh, watch: None, _edits: task }
    }

    pub fn handle(&mut self, request: RoomSettingsRequest) {
        let (ctx, client) = (self.ctx.clone(), self.client.clone());
        match request {
            RoomSettingsRequest::Open(id) => {
                self.watch = None;
                let Some(room) = self.room(&id) else { return };
                self.watch = Some(ctx.tasks().task(watch(ctx.clone(), room, self.refresh.clone())));
            }
            RoomSettingsRequest::Close => self.watch = None,
            RoomSettingsRequest::Edit { room, edit } => {
                if let Some(room) = self.room(&room) {
                    self.edits.send((room, edit)).ok();
                }
            }
            RoomSettingsRequest::FindMembers { room: id, query } => {
                let Some(room) = self.room(&id) else { return };
                ctx.tasks().spawn(async move {
                    match members::find(&room, &query).await {
                        Ok(members) => emit(&ctx, RoomSettingsUpdate::Found { room: id, query, members }),
                        Err(err) => ctx.error("Couldn't load room members", err),
                    }
                });
            }
            RoomSettingsRequest::Upgrade { room: id, version, invite, access } => {
                let Some(room) = self.room(&id) else { return };
                ctx.tasks().spawn(async move {
                    let result = upgrade::upgrade(&ctx, &room, &version, invite, access).await;
                    emit(&ctx, RoomSettingsUpdate::Upgraded { room: id, result });
                });
            }
            RoomSettingsRequest::CheckLeave(id) => {
                let Some(room) = self.room(&id) else { return };
                ctx.tasks().spawn(async move {
                    let check = leave::check_leave(&room).await;
                    emit(&ctx, RoomSettingsUpdate::Leaving(check));
                });
            }
            RoomSettingsRequest::Leave { room: id, reason, forget } => {
                let Some(room) = self.room(&id) else { return };
                ctx.tasks().spawn(async move {
                    let updates = room.subscribe_to_updates();
                    let result = leave::leave(&room, reason).await.map_err(|err| err.to_string());
                    let left = result.is_ok();
                    emit(&ctx, RoomSettingsUpdate::Left { room: id, result });
                    if left
                        && forget
                        && let Err(err) = leave::forget_once_left(&room, updates).await
                    {
                        ctx.error("Couldn't forget the room", err);
                    }
                });
            }
            RoomSettingsRequest::CheckDelete(id) => {
                let Some(room) = self.room(&id) else { return };
                ctx.tasks().spawn(async move {
                    match leave::check_delete(&room).await {
                        Ok(check) => emit(&ctx, RoomSettingsUpdate::Deleting(check)),
                        Err(err) => ctx.error("Couldn't load the room's members", err),
                    }
                });
            }
            RoomSettingsRequest::Delete { room: id, reason } => {
                let Some(room) = self.room(&id) else { return };
                ctx.tasks().spawn(async move {
                    let result = leave::delete(&ctx, &room, reason).await;
                    emit(&ctx, RoomSettingsUpdate::Deleted { room: id, result });
                });
            }
            RoomSettingsRequest::Forget(id) => {
                let Some(room) = self.room(&id) else { return };
                ctx.tasks().spawn(async move {
                    if let Err(err) = room.forget().await {
                        ctx.error("Couldn't forget the room", err);
                    }
                    emit(&ctx, RoomSettingsUpdate::LeftRooms(leave::left_rooms(&client)));
                });
            }
            RoomSettingsRequest::LoadLeft => emit(&ctx, RoomSettingsUpdate::LeftRooms(leave::left_rooms(&client))),
            RoomSettingsRequest::Visit(link) => {
                ctx.tasks().spawn(async move {
                    match visit(&client, &link).await {
                        Ok(room) => ctx.emit(Event::Navigate(Arc::from(room.as_str()))),
                        Err(err) => ctx.error("Couldn't join the room", err),
                    }
                    emit(&ctx, RoomSettingsUpdate::Visited(link.id));
                });
            }
        }
    }

    fn room(&self, id: &str) -> Option<Room> {
        let room = RoomId::parse(id).ok().and_then(|id| self.client.get_room(&id));
        if room.is_none() {
            self.ctx.error("Unknown room", id);
        }
        room
    }
}

fn emit(ctx: &Ctx, update: RoomSettingsUpdate) {
    ctx.emit(Event::RoomSettings(update));
}

/// Applies edits one after the other.
async fn run_edits(ctx: Arc<Ctx>, mut queue: mpsc::UnboundedReceiver<(Room, RoomEdit)>, refresh: Arc<Notify>) {
    while let Some((room, edit)) = queue.recv().await {
        let failed = edit.failed();
        let result = edit::apply(&room, edit).await;
        let ok = result.is_ok();
        if let Err(err) = result {
            ctx.error(failed, err);
        }
        refresh.notify_one();
        emit(&ctx, RoomSettingsUpdate::Saved { room: Arc::from(room.room_id().as_str()), ok });
    }
}

/// Reports `room`'s settings until the task drops or the user is no longer in the room.
async fn watch(ctx: Arc<Ctx>, room: Room, refresh: Arc<Notify>) {
    let id: Arc<str> = Arc::from(room.room_id().as_str());
    // A room just created or joined has no settings to show before its state arrives.
    room.client().await_room_remote_echo(room.room_id()).await;
    let mut info = room.subscribe_info();
    let client = room.client();
    // Every room's: the settings also offer the user's spaces.
    let mut updates = client.subscribe_to_all_room_updates();
    let is_space = |id: &OwnedRoomId| client.get_room(id).is_some_and(|room| room.is_space());
    let mut facts = ServerFacts::default();
    let mut last: Option<RoomConfig> = None;
    // Shows what this device knows first, then what only the server can tell.
    let mut stale = false;
    let mut first = true;
    loop {
        if room.state() != RoomState::Joined {
            return emit(&ctx, RoomSettingsUpdate::Gone(id));
        }
        if stale {
            let failed = facts.fetch(&room).await;
            // The server refuses someone just removed from the room before the sync says so.
            if !failed.is_empty() && left_within(&room, &mut info, REMOVED).await {
                continue;
            }
            for (context, err) in failed {
                ctx.error(context, err);
            }
        }
        let config = RoomConfig::load(&room, &facts).await;
        if last.as_ref() != Some(&config) {
            last = Some(config.clone());
            emit(&ctx, RoomSettingsUpdate::Config(Box::new(config)));
        }
        if std::mem::take(&mut first) {
            stale = true;
            continue;
        }
        stale = loop {
            tokio::select! {
                change = info.next() => match change {
                    Some(_) => break false,
                    None => return,
                },
                update = updates.recv() => match update {
                    Ok(updates) => match updates.joined.get(room.room_id()) {
                        Some(update) => break changes_unsynced_state(update),
                        None if updates.iter_all_room_ids().any(is_space) => break false,
                        None => {}
                    },
                    Err(RecvError::Lagged(_)) => break true,
                    Err(RecvError::Closed) => return,
                },
                () = refresh.notified() => break true,
            }
        };
        tokio::time::sleep(SETTLE).await;
    }
}

/// Whether the user turns out to be out of `room` before `limit` passes.
async fn left_within(room: &Room, info: &mut Subscriber<RoomInfo>, limit: Duration) -> bool {
    let left = async {
        while room.state() == RoomState::Joined {
            if info.next().await.is_none() {
                return;
            }
        }
    };
    tokio::time::timeout(limit, left).await.is_ok()
}

/// Whether `update` touches settings the server doesn't include in the synced room state, or
/// that change with an event it does include.
fn changes_unsynced_state(update: &JoinedRoomUpdate) -> bool {
    let (State::Before(state) | State::After(state)) = &update.state;
    let kinds = state
        .iter()
        .map(|raw| raw.get_field::<StateEventType>("type"))
        .chain(update.timeline.events.iter().map(|event| event.raw().get_field::<StateEventType>("type")));
    kinds
        .filter_map(|kind| kind.ok().flatten())
        .any(|kind| matches!(kind, StateEventType::RoomGuestAccess | StateEventType::RoomCanonicalAlias))
}

/// The content of `room`'s current `kind` state event with an empty state key as the server
/// has it, or `None` if there is none.
async fn server_state(room: &Room, kind: StateEventType) -> Result<Option<Map<String, Value>>, String> {
    let request = get_state_event_for_key::v3::Request::new(room.room_id().to_owned(), kind, String::new());
    match room.client().send(request).await {
        Ok(response) => serde_json::from_str(response.event_or_content.get()).map(Some).map_err(|err| err.to_string()),
        Err(err) if is_not_found(&err) => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

fn is_not_found(err: &HttpError) -> bool {
    matches!(err.client_api_error_kind(), Some(ErrorKind::NotFound))
}

/// The room replacing `room`, and the server of whoever replaced it to join through.
pub(crate) async fn successor(room: &Room) -> Option<RoomLink> {
    use matrix_sdk::ruma::events::room::tombstone::RoomTombstoneEventContent;
    let successor = room.successor_room()?;
    let event = room.get_state_event_static::<RoomTombstoneEventContent>().await.ok().flatten();
    let sender = event.and_then(|event| event.deserialize().ok()).map(|event| event.sender().to_owned());
    Some(link(&successor.room_id, sender.as_deref().map(|user| user.server_name())))
}

/// The room `room` replaces, and its creator's server to join through.
pub(crate) fn predecessor(room: &Room) -> Option<RoomLink> {
    let predecessor = room.predecessor_room()?;
    let creator = room.creators().and_then(|creators| creators.into_iter().next());
    Some(link(&predecessor.room_id, creator.as_deref().map(|user| user.server_name())))
}

fn link(room: &RoomId, via: Option<&ServerName>) -> RoomLink {
    RoomLink { id: Arc::from(room.as_str()), via: via.into_iter().map(|server| Arc::from(server.as_str())).collect() }
}

/// Makes sure the room behind `link` can be shown: joins it, unless the user is in it or it is
/// an archived version they left, which there's no use in joining again.
async fn visit(client: &Client, link: &RoomLink) -> Result<OwnedRoomId, String> {
    let id = RoomId::parse(&*link.id).map_err(|err| err.to_string())?;
    if let Some(room) = client.get_room(&id) {
        let archived = matches!(room.state(), RoomState::Left | RoomState::Banned) && room.is_tombstoned();
        if room.state() == RoomState::Joined || archived {
            return Ok(id);
        }
    }
    let via: Vec<_> = link.via.iter().filter_map(|server| ServerName::parse(&**server).ok()).collect();
    let target: &RoomId = &id;
    match client.join_room_by_id_or_alias(target.into(), &via).await {
        Ok(room) => Ok(room.room_id().to_owned()),
        Err(err) => {
            warn!("couldn't join {id}: {err}");
            Err(err.to_string())
        }
    }
}
