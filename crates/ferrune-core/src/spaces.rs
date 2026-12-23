//! Spaces: the space bar's joined spaces with their unread counts, filtering the room list to
//! a space's rooms, and the space home listing a space's children (joined or not).

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use futures_util::StreamExt;
use imbl::Vector;
use matrix_sdk::{
    Client, RoomState,
    ruma::{OwnedRoomId, RoomId, room::RoomType},
};
use matrix_sdk_ui::spaces::{
    SpaceFilter, SpaceRoom, SpaceRoomList, SpaceService, room_list::SpaceRoomListPaginationState,
};
use tokio::sync::broadcast::error::RecvError;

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

/// Changes to a space.
#[derive(Debug)]
pub enum SpaceRequest {}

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
    service: Arc<SpaceService>,
    shared: Arc<Mutex<Shared>>,
    home: Option<(Arc<SpaceRoomList>, Task)>,
    _watch: Task,
}

impl Spaces {
    pub async fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let service = Arc::new(SpaceService::new(client.clone()).await);
        let shared = Arc::new(Mutex::new(Shared::default()));
        let watch = ctx.tasks().task(watch(ctx.clone(), client, service.clone(), shared.clone()));
        Self { ctx, service, shared, home: None, _watch: watch }
    }

    pub fn handle(&mut self, request: SpaceRequest) {
        match request {}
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
                let list = Arc::new(self.service.space_room_list(space).await);
                let task = self.ctx.tasks().task(watch_home(self.ctx.clone(), list.clone()));
                self.home = Some((list, task));
            }
            None => self.ctx.emit(Event::SpaceHome(None)),
        }
    }

    pub fn paginate(&self) {
        let Some((list, _)) = &self.home else { return };
        let (ctx, list) = (self.ctx.clone(), list.clone());
        ctx.tasks().spawn(async move {
            if let Err(err) = list.paginate().await {
                ctx.error("Couldn't load the space's rooms", err);
            }
        });
    }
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

async fn watch(ctx: Arc<Ctx>, client: Client, service: Arc<SpaceService>, shared: Arc<Mutex<Shared>>) {
    let (initial, mut diffs) = service.subscribe_to_space_filters().await;
    shared.lock().unwrap_or_else(|e| e.into_inner()).filters = initial;
    let mut updates = client.subscribe_to_all_room_updates();
    let mut last: Option<Arc<[SpaceSummary]>> = None;
    loop {
        let summaries = {
            let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
            shared.update_rooms(&ctx);
            summaries(&client, &shared.filters)
        };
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
            update = updates.recv() => if let Err(RecvError::Closed) = update {
                break;
            },
        }
    }
}

fn summaries(client: &Client, filters: &Vector<SpaceFilter>) -> Arc<[SpaceSummary]> {
    filters
        .iter()
        .map(|filter| {
            let room = &filter.space_room;
            let rooms = rooms_of(filters, &room.room_id);
            let (mut unread, mut mentions, mut count) = (0, 0, 0);
            for room in rooms.iter().filter_map(|id| client.get_room(id)).filter(|r| !r.is_space()) {
                count += 1;
                unread += room.num_unread_notifications();
                mentions += room.num_unread_mentions();
            }
            SpaceSummary {
                id: Arc::from(room.room_id.as_str()),
                name: Arc::from(room.display_name.as_str()),
                avatar: room.avatar_url.as_deref().map(MediaRef::plain),
                level: filter.level,
                rooms: count,
                unread,
                mentions,
            }
        })
        .collect()
}

async fn watch_home(ctx: Arc<Ctx>, list: Arc<SpaceRoomList>) {
    let (mut rooms, mut room_updates) = list.subscribe_to_room_updates().await;
    let mut space = list.subscribe_to_space_updates();
    let mut pagination = list.subscribe_to_pagination_state_updates();
    if let Err(err) = list.paginate().await {
        ctx.error("Couldn't load the space's rooms", err);
    }
    loop {
        if let Some(home) = home(space.get(), &rooms, pagination.get()) {
            ctx.emit(Event::SpaceHome(Some(home)));
        }
        tokio::select! {
            batch = room_updates.next() => match batch {
                Some(batch) => batch.into_iter().for_each(|diff| diff.apply(&mut rooms)),
                None => break,
            },
            Some(_) = space.next() => {}
            Some(_) = pagination.next() => {}
        }
    }
}

fn home(space: Option<SpaceRoom>, rooms: &Vector<SpaceRoom>, state: SpaceRoomListPaginationState) -> Option<SpaceHome> {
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
    })
}
