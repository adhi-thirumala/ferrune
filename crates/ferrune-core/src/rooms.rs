//! The room list: sliding-sync backed, filtered and sorted by matrix-sdk-ui, mapped to
//! [`RoomSummary`] rows on the engine workers.

use std::sync::Arc;

use eyeball_im::VectorDiff;
use ferrune_l10n::msg;
use futures_util::{StreamExt, future::join_all};
use matrix_sdk::{
    Client,
    ruma::{OwnedRoomId, RoomId},
};
use matrix_sdk_ui::{
    RoomListService,
    room_list_service::{
        RoomListItem, RoomListLoadingState,
        sorters::new_sorter_recency,
        filters::{
            BoxedFilterFn, ReadReceiptsCategory, RoomCategory, new_filter_all, new_filter_category,
            new_filter_deduplicate_versions, new_filter_favourite, new_filter_identifiers, new_filter_invite,
            new_filter_low_priority, new_filter_non_left, new_filter_normalized_match_room_name, new_filter_not,
            new_filter_read_receipts, new_filter_space,
        },
    },
    sync_service::SyncService,
};
use tokio::sync::mpsc;
use tracing::warn;

use crate::{
    Event,
    convert::room_summary,
    engine::{Ctx, Task, Tasks},
    spaces::SpaceRooms,
    vm::{RoomFilter, RoomSummary},
};

/// Rooms loaded per page; more pages load as the user scrolls.
const PAGE: usize = 100;
/// Most rooms one switcher search answers with.
const SEARCH_LIMIT: usize = 50;

enum ListOp {
    Filter(BoxedFilterFn),
    More,
}

pub(crate) struct RoomList {
    ops: mpsc::UnboundedSender<ListOp>,
    filter: RoomFilter,
    search: String,
    /// The selected space's rooms, which the list is narrowed to.
    space: Option<SpaceRooms>,
    visible: Vec<Arc<str>>,
    /// The open room, subscribed whether or not its row is on screen, so its full state (pins
    /// included) stays live.
    open: Option<Arc<str>>,
    /// The room whose settings are open, subscribed for the same reason.
    configured: Option<Arc<str>>,
    tasks: Tasks,
    _task: Task,
}

impl RoomList {
    pub fn start(ctx: Arc<Ctx>, service: Arc<RoomListService>) -> Self {
        let (ops, rx) = mpsc::unbounded_channel();
        let list = Self {
            ops,
            filter: RoomFilter::All,
            search: String::new(),
            space: None,
            visible: Vec::new(),
            open: None,
            configured: None,
            tasks: ctx.tasks(),
            _task: ctx.tasks().task(run(ctx, service, rx)),
        };
        list.apply_filter();
        list
    }

    pub fn set_filter(&mut self, filter: RoomFilter) {
        if self.filter != filter {
            self.filter = filter;
            self.apply_filter();
        }
    }

    pub fn set_search(&mut self, search: String) {
        if self.search != search {
            self.search = search;
            self.apply_filter();
        }
    }

    pub fn set_space(&mut self, space: Option<SpaceRooms>) {
        self.space = space;
        self.apply_filter();
    }

    /// Reports every row again, which starting the filter over does.
    pub fn language_changed(&self) {
        self.apply_filter();
    }

    pub fn load_more(&self) {
        self.ops.send(ListOp::More).ok();
    }

    /// Subscribes the rooms on screen so their latest events and unread counts stay live.
    pub fn set_visible(&mut self, sync: &SyncService, rooms: Vec<Arc<str>>) {
        if self.visible != rooms {
            self.visible = rooms;
            self.subscribe(sync);
        }
    }

    pub fn set_open(&mut self, sync: &SyncService, room: Option<Arc<str>>) {
        if self.open != room {
            self.open = room;
            self.subscribe(sync);
        }
    }

    pub fn set_configured(&mut self, sync: &SyncService, room: Option<Arc<str>>) {
        if self.configured != room {
            self.configured = room;
            self.subscribe(sync);
        }
    }

    fn subscribe(&self, sync: &SyncService) {
        let ids: Vec<OwnedRoomId> =
            self.visible.iter().chain(&self.open).chain(&self.configured).filter_map(|id| RoomId::parse(&**id).ok()).collect();
        let service = sync.room_list_service();
        self.tasks.spawn(async move {
            let refs: Vec<&RoomId> = ids.iter().map(|id| &**id).collect();
            service.set_room_subscriptions(&refs).await;
        });
    }

    fn apply_filter(&self) {
        let mut all: Vec<BoxedFilterFn> =
            vec![Box::new(new_filter_non_left()), Box::new(new_filter_deduplicate_versions())];
        if self.filter != RoomFilter::Invites {
            all.push(Box::new(new_filter_not(Box::new(new_filter_space()))));
        }
        match self.filter {
            RoomFilter::All => {}
            RoomFilter::Unreads => all.push(Box::new(new_filter_read_receipts(ReadReceiptsCategory::Notifications))),
            RoomFilter::People => all.push(Box::new(new_filter_category(RoomCategory::People))),
            RoomFilter::Rooms => all.push(Box::new(new_filter_category(RoomCategory::Group))),
            RoomFilter::Mentions => all.push(Box::new(new_filter_read_receipts(ReadReceiptsCategory::Mentions))),
            RoomFilter::Invites => all.push(Box::new(new_filter_invite())),
            RoomFilter::Favourites => all.push(Box::new(new_filter_favourite())),
            RoomFilter::LowPriority => all.push(Box::new(new_filter_low_priority())),
        }
        if let Some(space) = &self.space {
            all.push(Box::new(new_filter_identifiers(space.iter().cloned().collect())));
        }
        let search = self.search.trim();
        if !search.is_empty() {
            all.push(Box::new(new_filter_normalized_match_room_name(search)));
        }
        self.ops.send(ListOp::Filter(Box::new(new_filter_all(all)))).ok();
    }
}

async fn run(ctx: Arc<Ctx>, service: Arc<RoomListService>, mut ops: mpsc::UnboundedReceiver<ListOp>) {
    let list = match service.all_rooms().await {
        Ok(list) => list,
        Err(err) => return ctx.error(msg!("Couldn't load the room list"), err),
    };
    let mut loading = list.loading_state();
    let (stream, controller) = list.entries_with_dynamic_adapters(PAGE);
    let mut stream = std::pin::pin!(stream);
    loop {
        tokio::select! {
            Some(op) = ops.recv() => match op {
                ListOp::Filter(filter) => { controller.set_filter(filter); }
                ListOp::More => controller.add_one_page(),
            },
            Some(state) = loading.next() => {
                let count = match state {
                    RoomListLoadingState::NotLoaded => None,
                    RoomListLoadingState::Loaded { maximum_number_of_rooms } => maximum_number_of_rooms,
                };
                ctx.emit(Event::RoomCount(count));
            }
            diffs = stream.next() => match diffs {
                Some(diffs) => {
                    let diffs = join_all(diffs.into_iter().map(map_diff)).await;
                    ctx.emit(Event::RoomList(diffs));
                }
                None => {
                    warn!("room list stream ended");
                    break;
                }
            },
        }
    }
}

/// The quick switcher's search: joined and invited rooms (no spaces) whose name matches
/// `query`, most recent first, whatever the room list is narrowed to.
pub(crate) async fn search_all(client: &Client, query: &str) -> Box<[Arc<RoomSummary>]> {
    let mut all: Vec<BoxedFilterFn> = vec![
        Box::new(new_filter_non_left()),
        Box::new(new_filter_deduplicate_versions()),
        Box::new(new_filter_not(Box::new(new_filter_space()))),
    ];
    let query = query.trim();
    if !query.is_empty() {
        all.push(Box::new(new_filter_normalized_match_room_name(query)));
    }
    let filter = new_filter_all(all);
    let mut items: Vec<RoomListItem> = client.rooms().into_iter().map(RoomListItem::from).filter(|item| filter(item)).collect();
    items.sort_by(new_sorter_recency());
    items.truncate(SEARCH_LIMIT);
    join_all(items.into_iter().map(summary)).await.into()
}

async fn summary(item: RoomListItem) -> Arc<RoomSummary> {
    Arc::new(room_summary(&item).await)
}

async fn summaries(items: impl IntoIterator<Item = RoomListItem>) -> imbl::Vector<Arc<RoomSummary>> {
    join_all(items.into_iter().map(summary)).await.into_iter().collect()
}

async fn map_diff(diff: VectorDiff<RoomListItem>) -> VectorDiff<Arc<RoomSummary>> {
    match diff {
        VectorDiff::Append { values } => VectorDiff::Append { values: summaries(values).await },
        VectorDiff::Clear => VectorDiff::Clear,
        VectorDiff::PushFront { value } => VectorDiff::PushFront { value: summary(value).await },
        VectorDiff::PushBack { value } => VectorDiff::PushBack { value: summary(value).await },
        VectorDiff::PopFront => VectorDiff::PopFront,
        VectorDiff::PopBack => VectorDiff::PopBack,
        VectorDiff::Insert { index, value } => VectorDiff::Insert { index, value: summary(value).await },
        VectorDiff::Set { index, value } => VectorDiff::Set { index, value: summary(value).await },
        VectorDiff::Remove { index } => VectorDiff::Remove { index },
        VectorDiff::Truncate { length } => VectorDiff::Truncate { length },
        VectorDiff::Reset { values } => VectorDiff::Reset { values: summaries(values).await },
    }
}
