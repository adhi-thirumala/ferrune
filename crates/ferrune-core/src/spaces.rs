//! Spaces: the space bar's joined spaces with their unread counts, filtering the room list to
//! a space's rooms, the space home listing a space's children, and managing a space's rooms,
//! membership and leaving.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use futures_util::StreamExt;
use imbl::Vector;
use matrix_sdk::{
    Client, Room, RoomState,
    deserialized_responses::{RawSyncOrStrippedState, SyncOrStrippedState},
    ruma::{
        OwnedRoomId, OwnedServerName, RoomId, SpaceChildOrder,
        api::{client::receipt::create_receipt::v3::ReceiptType, error::ErrorKind},
        events::{
            StateEventType, SyncStateEvent,
            receipt::ReceiptThread,
            space::{child::SpaceChildEventContent, parent::SpaceParentEventContent},
        },
        room::RoomType,
    },
};
use matrix_sdk_ui::spaces::{
    SpaceFilter, SpaceRoom, SpaceRoomList, SpaceService, room_list::SpaceRoomListPaginationState,
};
use tokio::sync::broadcast::error::RecvError;
use tracing::warn;

use crate::{
    Event,
    directory::JoinRule,
    engine::{Ctx, Internal, Task},
    vm::MediaRef,
};

/// One space in the space bar.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceSummary {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
    /// 0 for top-level spaces, 1 for their subspaces.
    pub level: u8,
    /// Rooms in the space and its subspaces.
    pub rooms: u32,
    pub unread: u64,
    pub mentions: u64,
    /// Whether this user can add, remove or reorder the space's children.
    pub can_add_children: bool,
    /// Whether this user can invite people to the space.
    pub can_invite: bool,
}

/// The selected space's landing page.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceHome {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub topic: Option<Arc<str>>,
    pub avatar: Option<MediaRef>,
    pub members: u64,
    pub children: Box<[SpaceChild]>,
    pub loading: bool,
    pub end_reached: bool,
    /// Whether this user can add, remove or reorder the space's children.
    pub can_add_children: bool,
    /// Whether this user can invite people to the space.
    pub can_invite: bool,
    /// Whether this user can change the space's name, topic and avatar.
    pub can_edit_details: bool,
}

/// A room or subspace listed in a space, whether or not the user is in it.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceChild {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub topic: Option<Arc<str>>,
    pub avatar: Option<MediaRef>,
    pub members: u64,
    pub joined: bool,
    pub is_space: bool,
    pub suggested: bool,
    /// How the room can be joined when the user isn't in it.
    pub join_rule: JoinRule,
    /// Servers to join through.
    pub via: Box<[Arc<str>]>,
}

/// A joined room or space the user can add to a space.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceCandidate {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub topic: Option<Arc<str>>,
    pub avatar: Option<MediaRef>,
    pub members: u64,
    pub is_space: bool,
}

/// A joined space that lists a room as its child.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceParent {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
}

/// A room in a space that can be left, with the warning Element shows beside it.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceLeaveRoom {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
    pub is_space: bool,
    /// Leaving would leave the room without an owner or admin.
    pub is_last_owner: bool,
}

/// What the leave dialog lists: the space and every room below it the user is in.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceLeave {
    pub space: Arc<str>,
    pub rooms: Box<[SpaceLeaveRoom]>,
}

/// Progress adding one room to a space.
#[derive(Clone, Debug, PartialEq)]
pub enum SpaceAddState {
    Adding,
    Added,
    Failed(String),
}

/// Answers and progress for space management.
#[derive(Clone, Debug, PartialEq)]
pub enum SpaceUpdate {
    /// Joined rooms and spaces that could be added to `space`.
    Candidates { space: Arc<str>, candidates: Box<[SpaceCandidate]> },
    /// Joined spaces that list `room` as a child.
    Parents { room: Arc<str>, spaces: Box<[SpaceParent]> },
    /// One child's add progress.
    AddProgress { space: Arc<str>, child: Arc<str>, state: SpaceAddState },
    /// The rooms a leave dialog should offer; `None` if the space couldn't be inspected.
    LeavePrepared(Option<SpaceLeave>),
}

/// Changes to a space.
#[derive(Debug)]
pub enum SpaceRequest {
    /// List the joined rooms and spaces that could be added to `space`.
    LoadCandidates { space: Arc<str> },
    /// List the joined spaces that list `room` as a child.
    Parents { room: Arc<str> },
    /// Add existing rooms or spaces to a space, reporting progress for each.
    AddChildren { space: Arc<str>, children: Box<[Arc<str>]> },
    /// Remove a child from a space.
    RemoveChild { space: Arc<str>, child: Arc<str> },
    /// Mark a child as suggested (or not).
    SetSuggested { space: Arc<str>, child: Arc<str>, suggested: bool },
    /// Put a space's children in this order, through their `m.space.child` order field.
    Reorder { space: Arc<str>, children: Box<[Arc<str>]> },
    /// List the rooms the user would leave with the space, with last-admin warnings.
    PrepareLeave { space: Arc<str> },
    /// Leave a space and the chosen rooms in it (the space itself is always left).
    Leave { space: Arc<str>, rooms: Box<[Arc<str>]> },
    /// Mark every room in the space and its subspaces as read.
    MarkAllRead { space: Arc<str> },
}

/// The room set the room list is narrowed to.
pub(crate) type SpaceRooms = Arc<HashSet<OwnedRoomId>>;

#[derive(Default)]
struct Shared {
    filters: Vector<SpaceFilter>,
    selected: Option<OwnedRoomId>,
    rooms: Option<SpaceRooms>,
}

impl Shared {
    /// Recomputes the selected space's rooms and tells the actor when they changed.
    fn update_rooms(&mut self, ctx: &Ctx) {
        let rooms = self.selected.as_deref().map(|space| Arc::new(rooms_of(&self.filters, space)));
        if rooms != self.rooms {
            self.rooms = rooms.clone();
            ctx.internal(Internal::SpaceRooms(rooms));
        }
    }
}

pub(crate) struct Spaces {
    ctx: Arc<Ctx>,
    client: Client,
    service: Arc<SpaceService>,
    shared: Arc<Mutex<Shared>>,
    /// The selected space's home list, with the space it lists.
    home: Option<(OwnedRoomId, Arc<SpaceRoomList>, Task)>,
    _watch: Task,
}

impl Spaces {
    pub async fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let service = Arc::new(SpaceService::new(client.clone()).await);
        let shared = Arc::new(Mutex::new(Shared::default()));
        let watch = ctx.tasks().task(watch(ctx.clone(), client.clone(), service.clone(), shared.clone()));
        Self { ctx, client, service, shared, home: None, _watch: watch }
    }

    pub fn handle(&mut self, request: SpaceRequest) {
        let ctx = self.ctx.clone();
        let client = self.client.clone();
        let service = self.service.clone();
        match request {
            SpaceRequest::LoadCandidates { space } => {
                let Some(space_id) = parse_room(&ctx, &space) else { return };
                ctx.tasks().spawn(async move {
                    let candidates = candidates(&ctx, &client, &service, &space_id).await;
                    let space = Arc::from(space_id.as_str());
                    ctx.emit(Event::Space(SpaceUpdate::Candidates { space, candidates: candidates.into() }));
                });
            }
            SpaceRequest::Parents { room } => {
                let Some(room_id) = parse_room(&ctx, &room) else { return };
                ctx.tasks().spawn(async move {
                    let parents = service.joined_parent_ids_of_child(&room_id).await;
                    let spaces = parents
                        .iter()
                        .filter_map(|id| client.get_room(id))
                        .map(|parent| SpaceParent {
                            id: Arc::from(parent.room_id().as_str()),
                            name: Arc::from(
                                parent
                                    .cached_display_name()
                                    .map(|name| name.to_string())
                                    .unwrap_or_else(|| parent.room_id().to_string()),
                            ),
                            avatar: parent.avatar_url().map(|uri| MediaRef::plain(&uri)),
                        })
                        .collect();
                    ctx.emit(Event::Space(SpaceUpdate::Parents { room: Arc::from(room_id.as_str()), spaces }));
                });
            }
            SpaceRequest::AddChildren { space, children } => {
                let Some(space_id) = parse_room(&ctx, &space) else { return };
                ctx.tasks().spawn(async move {
                    for child in children {
                        let Some(child_id) = parse_room(&ctx, &child) else { continue };
                        let space_name: Arc<str> = Arc::from(space_id.as_str());
                        let child_name: Arc<str> = Arc::from(child_id.as_str());
                        ctx.emit(Event::Space(SpaceUpdate::AddProgress {
                            space: space_name.clone(),
                            child: child_name.clone(),
                            state: SpaceAddState::Adding,
                        }));
                        let state = match add_child(&service, &client, &space_id, &child_id).await {
                            Ok(()) => SpaceAddState::Added,
                            Err(err) => SpaceAddState::Failed(err),
                        };
                        ctx.emit(Event::Space(SpaceUpdate::AddProgress {
                            space: space_name,
                            child: child_name,
                            state,
                        }));
                    }
                });
            }
            SpaceRequest::RemoveChild { space, child } => {
                let Some(space_id) = parse_room(&ctx, &space) else { return };
                let Some(child_id) = parse_room(&ctx, &child) else { return };
                ctx.tasks().spawn(async move {
                    if let Err(err) = service.remove_child_from_space(child_id, space_id).await {
                        ctx.error("Couldn't remove the room from the space", err);
                    }
                });
            }
            SpaceRequest::SetSuggested { space, child, suggested } => {
                let Some(space_id) = parse_room(&ctx, &space) else { return };
                let Some(child_id) = parse_room(&ctx, &child) else { return };
                let Some(space_room) = client.get_room(&space_id) else {
                    ctx.error("Unknown space", "you aren't in this space");
                    return;
                };
                ctx.tasks().spawn(async move {
                    let result = async {
                        let raw = space_room
                            .get_state_event_static_for_key::<SpaceChildEventContent, _>(&child_id)
                            .await
                            .map_err(|err| err.to_string())?
                            .ok_or_else(|| "the room isn't in this space".to_owned())?;
                        let mut content = child_content(raw).ok_or_else(|| "the room's entry couldn't be read".to_owned())?;
                        content.suggested = suggested;
                        space_room
                            .send_state_event_for_key(&child_id, content)
                            .await
                            .map(|_| ())
                            .map_err(|err| err.to_string())
                    }
                    .await;
                    if let Err(err) = result {
                        ctx.error("Couldn't update the suggested rooms", err);
                    }
                });
            }
            SpaceRequest::Reorder { space, children } => {
                let Some(space_id) = parse_room(&ctx, &space) else { return };
                let Some(space_room) = client.get_room(&space_id) else {
                    ctx.error("Unknown space", "you aren't in this space");
                    return;
                };
                ctx.tasks().spawn(async move {
                    for (index, child) in children.iter().enumerate() {
                        let Some(child_id) = parse_room(&ctx, child) else { continue };
                        let order = format!("{:03}", index + 1);
                        let result = async {
                            let raw = space_room
                                .get_state_event_static_for_key::<SpaceChildEventContent, _>(&child_id)
                                .await
                                .map_err(|err| err.to_string())?
                                .ok_or_else(|| "the room isn't in this space".to_owned())?;
                            let mut content =
                                child_content(raw).ok_or_else(|| "the room's entry couldn't be read".to_owned())?;
                            content.order = SpaceChildOrder::parse(&order).ok();
                            space_room
                                .send_state_event_for_key(&child_id, content)
                                .await
                                .map(|_| ())
                                .map_err(|err| err.to_string())
                        }
                        .await;
                        if let Err(err) = result {
                            ctx.error("Couldn't reorder the space's rooms", err);
                            break;
                        }
                    }
                });
            }
            SpaceRequest::PrepareLeave { space } => {
                let Some(space_id) = parse_room(&ctx, &space) else { return };
                ctx.tasks().spawn(async move {
                    match service.leave_space(&space_id).await {
                        Ok(handle) => {
                            let rooms = handle
                                .rooms()
                                .iter()
                                .map(|room| SpaceLeaveRoom {
                                    id: Arc::from(room.space_room.room_id.as_str()),
                                    name: Arc::from(room.space_room.display_name.as_str()),
                                    avatar: room.space_room.avatar_url.as_deref().map(MediaRef::plain),
                                    is_space: room.space_room.room_type == Some(RoomType::Space),
                                    is_last_owner: room.is_last_owner,
                                })
                                .collect();
                            ctx.emit(Event::Space(SpaceUpdate::LeavePrepared(Some(SpaceLeave {
                                space: Arc::from(space_id.as_str()),
                                rooms,
                            }))));
                        }
                        Err(err) => {
                            ctx.error("Couldn't prepare to leave the space", err);
                            ctx.emit(Event::Space(SpaceUpdate::LeavePrepared(None)));
                        }
                    }
                });
            }
            SpaceRequest::Leave { space, rooms } => {
                let Some(space_id) = parse_room(&ctx, &space) else { return };
                {
                    let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                    if shared.selected.as_ref() == Some(&space_id) {
                        shared.selected = None;
                        shared.update_rooms(&ctx);
                        drop(shared);
                        self.home = None;
                        ctx.emit(Event::SpaceHome(None));
                    }
                }
                ctx.tasks().spawn(async move {
                    let mut ids: Vec<OwnedRoomId> = rooms.iter().filter_map(|id| RoomId::parse(&**id).ok()).collect();
                    // Leave rooms first, the space itself last.
                    if let Some(index) = ids.iter().position(|id| *id == space_id) {
                        ids.remove(index);
                    }
                    ids.push(space_id);
                    for id in ids {
                        let Some(room) = client.get_room(&id) else { continue };
                        if let Err(err) = room.leave().await {
                            ctx.error("Couldn't leave the room", err);
                        }
                    }
                });
            }
            SpaceRequest::MarkAllRead { space } => {
                let Some(space_id) = parse_room(&ctx, &space) else { return };
                let rooms = {
                    let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                    rooms_of(&shared.filters, &space_id)
                };
                let receipt = if ctx.privacy().read_receipts { ReceiptType::Read } else { ReceiptType::ReadPrivate };
                ctx.tasks().spawn(async move {
                    for id in rooms {
                        let Some(room) = client.get_room(&id) else { continue };
                        if room.is_space() {
                            continue;
                        }
                        let result = match room.latest_event().event_id() {
                            Some(event_id) => {
                                room.send_single_receipt(receipt.clone(), ReceiptThread::Unthreaded, event_id).await
                            }
                            None => room.set_unread_flag(false).await,
                        };
                        if let Err(err) = result {
                            warn!("couldn't mark {} as read: {err}", room.room_id());
                        }
                    }
                });
            }
        }
    }

    /// Narrows the room list to `space` (or lifts the narrowing) and opens its home.
    pub async fn select(&mut self, space: Option<OwnedRoomId>) {
        {
            let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            shared.selected = space.clone();
            shared.update_rooms(&self.ctx);
        }
        self.home = None;
        match space {
            Some(space) => {
                let list = Arc::new(self.service.space_room_list(space.clone()).await);
                let task = self.ctx.tasks().task(watch_home(
                    self.ctx.clone(),
                    self.client.clone(),
                    space.clone(),
                    list.clone(),
                ));
                self.home = Some((space, list, task));
            }
            None => self.ctx.emit(Event::SpaceHome(None)),
        }
    }

    pub fn paginate(&self) {
        let Some((_, list, _)) = &self.home else { return };
        let (ctx, list) = (self.ctx.clone(), list.clone());
        ctx.tasks().spawn(async move {
            if let Err(err) = list.paginate().await {
                ctx.error("Couldn't load the space's rooms", err);
            }
        });
    }

}

fn parse_room(ctx: &Ctx, room: &str) -> Option<OwnedRoomId> {
    RoomId::parse(room)
        .inspect_err(|err| ctx.error("Unknown room", err))
        .ok()
}

/// Every room of `space`: its direct children, plus everything below its subspaces.
fn rooms_of(filters: &Vector<SpaceFilter>, space: &RoomId) -> HashSet<OwnedRoomId> {
    let mut rooms = HashSet::new();
    let mut inside = false;
    for filter in filters {
        if filter.level == 0 {
            inside = filter.space_room.room_id == space;
        }
        if inside || filter.space_room.room_id == space {
            rooms.extend(filter.descendants.iter().cloned());
        }
    }
    rooms
}

/// The `m.space.child` content behind a raw state event.
fn child_content(raw: RawSyncOrStrippedState<SpaceChildEventContent>) -> Option<SpaceChildEventContent> {
    match raw.deserialize().ok()? {
        SyncOrStrippedState::Sync(SyncStateEvent::Original(event)) => Some(event.content),
        _ => None,
    }
}

/// Adds `child` to `space`, through `SpaceService` when the child's state is already synced and
/// with a fallback that uses the room's default power levels when it isn't (a room just created
/// or joined that the room list hasn't subscribed to yet).
async fn add_child(
    service: &SpaceService,
    client: &Client,
    space_id: &OwnedRoomId,
    child_id: &OwnedRoomId,
) -> Result<(), String> {
    let Some(child) = client.get_room(child_id) else { return Err("you aren't in this room".into()) };
    if !child.are_members_synced() {
        let _ = child.sync_members().await;
    }
    let levels_known = child.power_levels().await.is_ok();
    match service.add_child_to_space(child_id.clone(), space_id.clone()).await {
        Ok(()) => Ok(()),
        Err(err) if levels_known => Err(err.to_string()),
        Err(_) => add_child_without_state(client, space_id, child_id).await,
    }
}

async fn add_child_without_state(client: &Client, space_id: &OwnedRoomId, child_id: &OwnedRoomId) -> Result<(), String> {
    let space_room = client.get_room(space_id).ok_or_else(|| "you aren't in this space".to_owned())?;
    let child_room = client.get_room(child_id).ok_or_else(|| "you aren't in this room".to_owned())?;
    let own = client.user_id().ok_or_else(|| "you aren't signed in".to_owned())?;
    let own_server = own.server_name().to_owned();
    let via = route_or_own(&child_room, &own_server).await;
    space_room
        .send_state_event_for_key(child_id, SpaceChildEventContent::new(via))
        .await
        .map_err(|err| err.to_string())?;
    let known = child_room.power_levels().await.is_ok();
    if !known || child_room.power_levels_or_default().await.user_can_send_state(own, StateEventType::SpaceParent) {
        let via = route_or_own(&space_room, &own_server).await;
        // When the child's state hasn't synced yet, the server decides whether we may set the
        // parent; a refusal just means the child joins the space without an inverse link.
        if let Err(err) = child_room.send_state_event_for_key(space_id, SpaceParentEventContent::new(via)).await
            && !matches!(err.client_api_error_kind(), Some(ErrorKind::Forbidden))
        {
            return Err(err.to_string());
        }
    }
    Ok(())
}

/// The servers to join `room` through, falling back to our own server when the room's members
/// aren't known.
async fn route_or_own(room: &Room, own_server: &OwnedServerName) -> Vec<OwnedServerName> {
    let mut via = room.route().await.unwrap_or_default();
    if via.is_empty() {
        via.push(own_server.clone());
    }
    via
}

/// Re-fetches the hierarchy after the space's children changed; the server caches it, so the
/// list has to be reset before paginating from the start.
async fn refresh(ctx: &Ctx, list: Arc<SpaceRoomList>) {
    list.reset().await;
    if let Err(err) = list.paginate().await {
        ctx.error("Couldn't load the space's rooms", err);
    }
}

/// Joined rooms and spaces that aren't already children of `space` (nor its ancestors).
async fn candidates(ctx: &Ctx, client: &Client, service: &SpaceService, space: &RoomId) -> Vec<SpaceCandidate> {
    let Some(space_room) = client.get_room(space) else {
        ctx.error("Unknown space", "you aren't in this space");
        return Vec::new();
    };
    let mut children: HashSet<OwnedRoomId> = space_room
        .get_state_events_static::<SpaceChildEventContent>()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|raw| match raw.deserialize() {
            Ok(SyncOrStrippedState::Sync(SyncStateEvent::Original(event))) => Some(event.state_key),
            Ok(SyncOrStrippedState::Stripped(event)) => Some(event.state_key),
            _ => None,
        })
        .collect();
    children.extend(service.joined_ancestors_of(space).await);
    children.insert(space.to_owned());
    let mut candidates: Vec<SpaceCandidate> = client
        .joined_rooms()
        .into_iter()
        .filter(|room| !children.contains(room.room_id()))
        .map(|room| SpaceCandidate {
            id: Arc::from(room.room_id().as_str()),
            name: Arc::from(
                room.cached_display_name()
                    .map(|name| name.to_string())
                    .unwrap_or_else(|| room.room_id().to_string()),
            ),
            topic: room.topic().map(Arc::from),
            avatar: room.avatar_url().map(|uri| MediaRef::plain(&uri)),
            members: room.joined_members_count(),
            is_space: room.is_space(),
        })
        .collect();
    candidates.sort_by_cached_key(|candidate| (candidate.is_space, candidate.name.to_lowercase()));
    candidates
}

/// What this user's power level lets them do in the space.
#[derive(Clone, Copy, Default)]
struct SpacePerms {
    add_children: bool,
    invite: bool,
    edit_details: bool,
}

async fn space_perms(client: &Client, space: &RoomId) -> SpacePerms {
    let (Some(room), Some(user)) = (client.get_room(space), client.user_id()) else {
        return SpacePerms::default();
    };
    let Ok(levels) = room.power_levels().await else { return SpacePerms::default() };
    SpacePerms {
        add_children: levels.user_can_send_state(user, StateEventType::SpaceChild),
        invite: levels.user_can_invite(user),
        edit_details: [StateEventType::RoomName, StateEventType::RoomTopic, StateEventType::RoomAvatar]
            .into_iter()
            .all(|kind| levels.user_can_send_state(user, kind)),
    }
}

async fn watch(ctx: Arc<Ctx>, client: Client, service: Arc<SpaceService>, shared: Arc<Mutex<Shared>>) {
    let (initial, mut diffs) = service.subscribe_to_space_filters().await;
    shared.lock().unwrap_or_else(|e| e.into_inner()).filters = initial;
    let mut updates = client.subscribe_to_all_room_updates();
    let mut last: Option<Arc<[SpaceSummary]>> = None;
    let mut perms: HashMap<OwnedRoomId, SpacePerms> = HashMap::new();
    loop {
        let filters = {
            let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
            shared.update_rooms(&ctx);
            shared.filters.clone()
        };
        for filter in &filters {
            let id = &filter.space_room.room_id;
            if !perms.contains_key(id) {
                perms.insert(id.clone(), space_perms(&client, id).await);
            }
        }
        let summaries = summaries(&client, &filters, &perms);
        if last.as_ref() != Some(&summaries) {
            last = Some(summaries.clone());
            ctx.emit(Event::Spaces(summaries));
        }
        tokio::select! {
            batch = diffs.next() => match batch {
                Some(batch) => {
                    let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
                    for diff in batch {
                        diff.apply(&mut shared.filters);
                    }
                }
                None => break,
            },
            update = updates.recv() => match update {
                Ok(batch) => {
                    for id in batch.iter_all_room_ids() {
                        if perms.contains_key(id) {
                            perms.insert(id.clone(), space_perms(&client, id).await);
                        }
                    }
                }
                Err(RecvError::Closed) => break,
                Err(RecvError::Lagged(_)) => perms.clear(),
            },
        }
    }
}

fn summaries(
    client: &Client,
    filters: &Vector<SpaceFilter>,
    perms: &HashMap<OwnedRoomId, SpacePerms>,
) -> Arc<[SpaceSummary]> {
    let mut summaries = Vec::with_capacity(filters.len());
    for filter in filters {
        let room = &filter.space_room;
        let rooms = rooms_of(filters, &room.room_id);
        let (mut unread, mut mentions, mut count) = (0, 0, 0);
        for room in rooms.iter().filter_map(|id| client.get_room(id)).filter(|r| !r.is_space()) {
            count += 1;
            unread += room.num_unread_notifications();
            mentions += room.num_unread_mentions();
        }
        let perms = perms.get(&room.room_id).copied().unwrap_or_default();
        summaries.push(SpaceSummary {
            id: Arc::from(room.room_id.as_str()),
            name: Arc::from(room.display_name.as_str()),
            avatar: room.avatar_url.as_deref().map(MediaRef::plain),
            level: filter.level,
            rooms: count,
            unread,
            mentions,
            can_add_children: perms.add_children,
            can_invite: perms.invite,
        });
    }
    summaries.into()
}

async fn watch_home(ctx: Arc<Ctx>, client: Client, space_id: OwnedRoomId, list: Arc<SpaceRoomList>) {
    let (mut rooms, mut room_updates) = list.subscribe_to_room_updates().await;
    let mut space = list.subscribe_to_space_updates();
    let mut pagination = list.subscribe_to_pagination_state_updates();
    if let Err(err) = list.paginate().await {
        ctx.error("Couldn't load the space's rooms", err);
    }
    let mut updates = client.subscribe_to_all_room_updates();
    loop {
        let perms = space_perms(&client, &space_id).await;
        if let Some(home) = home(space.get(), &rooms, pagination.get(), perms) {
            ctx.emit(Event::SpaceHome(Some(home)));
        }
        tokio::select! {
            batch = room_updates.next() => match batch {
                Some(batch) => batch.into_iter().for_each(|diff| diff.apply(&mut rooms)),
                None => break,
            },
            update = space.next() => if update.is_none() { break },
            update = pagination.next() => if update.is_none() { break },
            update = updates.recv() => match update {
                Ok(batch) => if batch.iter_all_room_ids().any(|id| *id == space_id) {
                    // The space's own state changed (its children, name or topic): the server
                    // caches the hierarchy, so re-fetch it from the start.
                    refresh(&ctx, list.clone()).await;
                },
                Err(RecvError::Closed) => break,
                Err(RecvError::Lagged(_)) => refresh(&ctx, list.clone()).await,
            },
        }
    }
}

fn home(space: Option<SpaceRoom>, rooms: &Vector<SpaceRoom>, state: SpaceRoomListPaginationState, perms: SpacePerms) -> Option<SpaceHome> {
    let space = space?;
    let text = |s: &Option<String>| s.as_deref().map(Arc::from);
    Some(SpaceHome {
        id: Arc::from(space.room_id.as_str()),
        name: Arc::from(space.display_name.as_str()),
        topic: text(&space.topic),
        avatar: space.avatar_url.as_deref().map(MediaRef::plain),
        members: space.num_joined_members,
        children: rooms
            .iter()
            .map(|room| SpaceChild {
                id: Arc::from(room.room_id.as_str()),
                name: Arc::from(room.display_name.as_str()),
                topic: text(&room.topic),
                avatar: room.avatar_url.as_deref().map(MediaRef::plain),
                members: room.num_joined_members,
                joined: room.state == Some(RoomState::Joined),
                is_space: room.room_type == Some(RoomType::Space),
                suggested: room.suggested,
                join_rule: room.join_rule.as_ref().map(JoinRule::from).unwrap_or_default(),
                via: room.via.iter().map(|server| Arc::from(server.as_str())).collect(),
            })
            .collect(),
        loading: state == SpaceRoomListPaginationState::Loading,
        end_reached: state == SpaceRoomListPaginationState::Idle { end_reached: true },
        can_add_children: perms.add_children,
        can_invite: perms.invite,
        can_edit_details: perms.edit_details,
    })
}
