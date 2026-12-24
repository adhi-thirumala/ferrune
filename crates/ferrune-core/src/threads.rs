//! Threads: the thread panel's thread-focused timeline and the open room's thread list.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use eyeball_im::VectorDiff;
use ferrune_l10n::{msg, tr};
use futures_util::StreamExt;
use matrix_sdk::{
    Room,
    ruma::{EventId, api::client::receipt::create_receipt::v3::ReceiptType},
};
use matrix_sdk_ui::timeline::{
    RoomExt, Timeline, TimelineFocus,
    thread_list_service::{ThreadListItem, ThreadListItemEvent, ThreadListPaginationState, ThreadListService},
};
use tracing::warn;

use crate::{
    Command, Event,
    convert::{convert_content, one_line, profile_avatar, profile_name},
    engine::{Ctx, Task},
    language::converted,
    timeline::{PAGE, TimelineEvent, can_redact_others, message_command, next_generation, watch_items},
    vm::{MediaRef, Pagination},
};

/// One thread in the room's thread list.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadSummary {
    /// The root event's ID, which also names the thread.
    pub root: Arc<str>,
    pub sender: Arc<str>,
    pub sender_name: Arc<str>,
    pub sender_avatar: Option<MediaRef>,
    pub text: Arc<str>,
    pub ts: i64,
    pub replies: u32,
    pub latest: Option<ThreadReply>,
}

/// The newest reply of a thread.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadReply {
    pub sender_name: Arc<str>,
    pub text: Arc<str>,
    pub ts: i64,
}

/// The thread open in the thread panel. Its timeline reports as [`Event::ThreadTimeline`] and
/// [`Event::ThreadPagination`] named by the root event ID; sending to it adds the thread
/// relation.
pub(crate) struct OpenThread {
    ctx: Arc<Ctx>,
    root: Arc<str>,
    timeline: Arc<Timeline>,
    paginating: Arc<AtomicBool>,
    _items: Task,
}

impl OpenThread {
    pub async fn open(ctx: Arc<Ctx>, room: &Room, root: Arc<str>) -> Option<Self> {
        let thread_id = match EventId::parse(&*root) {
            Ok(id) => id,
            Err(err) => {
                ctx.error(msg!("Couldn't open the thread"), err);
                return None;
            }
        };
        let timeline = room
            .timeline_builder()
            .with_focus(TimelineFocus::Thread { thread_id })
            // Distinct item IDs from the room's timeline, which shows the root too. They key the
            // UI's rows, where a slash (as in some event IDs) would separate a path.
            .with_internal_id_prefix(format!("{}-", next_generation()))
            .build()
            .await;
        let timeline = match timeline {
            Ok(timeline) => Arc::new(timeline),
            Err(err) => {
                ctx.error(msg!("Couldn't open the thread"), err);
                return None;
            }
        };
        let event: TimelineEvent = |root, diffs| Event::ThreadTimeline { root, diffs };
        let own = room.own_user_id().to_owned();
        let can_redact = can_redact_others(room, &own).await;
        let items = watch_items(ctx.clone(), root.clone(), &timeline, own, can_redact, event).await;
        crate::drafts::restore(ctx.clone(), timeline.clone(), root.clone());
        let thread = Self { ctx, root, timeline, paginating: Arc::new(AtomicBool::new(false)), _items: items };
        thread.paginate();
        Some(thread)
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    pub fn handle(&self, command: Command) {
        match command {
            Command::Paginate => self.paginate(),
            Command::MarkRead => {
                let timeline = self.timeline.clone();
                // Private receipts clear our own unread count without telling anyone we read.
                let receipt = if self.ctx.privacy().read_receipts { ReceiptType::Read } else { ReceiptType::ReadPrivate };
                self.ctx.tasks().spawn(async move {
                    if let Err(err) = timeline.mark_as_read(receipt).await {
                        warn!("couldn't send thread read receipt: {err}");
                    }
                });
            }
            command => {
                if let Some(command) = message_command(self.ctx.clone(), self.timeline.clone(), command) {
                    warn!("not a thread command: {command:?}");
                }
            }
        }
    }

    fn paginate(&self) {
        if self.paginating.swap(true, Ordering::AcqRel) {
            return;
        }
        let (ctx, timeline, root, flag) = (self.ctx.clone(), self.timeline.clone(), self.root.clone(), self.paginating.clone());
        ctx.emit(Event::ThreadPagination { root: root.clone(), state: Pagination::Loading });
        ctx.tasks().spawn(async move {
            let state = match timeline.paginate_backwards(PAGE).await {
                Ok(true) => Pagination::ReachedStart,
                Ok(false) => Pagination::Idle,
                Err(err) => {
                    ctx.error(msg!("Couldn't load the thread"), err);
                    Pagination::Idle
                }
            };
            flag.store(false, Ordering::Release);
            ctx.emit(Event::ThreadPagination { root, state });
        });
    }
}

/// The open room's threads, newest activity first, paged from the server and kept live.
pub(crate) struct ThreadList {
    ctx: Arc<Ctx>,
    service: Arc<ThreadListService>,
    _task: Task,
}

impl ThreadList {
    pub fn open(ctx: Arc<Ctx>, room: Room) -> Self {
        let id: Arc<str> = Arc::from(room.room_id().as_str());
        let service = Arc::new(ThreadListService::new(room));
        let task = ctx.tasks().task(watch_list(ctx.clone(), id, service.clone()));
        let list = Self { ctx, service, _task: task };
        list.paginate();
        list
    }

    pub fn paginate(&self) {
        let (ctx, service) = (self.ctx.clone(), self.service.clone());
        ctx.tasks().spawn(async move {
            if let Err(err) = service.paginate().await {
                ctx.error(msg!("Couldn't load the threads"), err);
            }
        });
    }
}

async fn watch_list(ctx: Arc<Ctx>, room: Arc<str>, service: Arc<ThreadListService>) {
    let (items, diffs) = service.subscribe_to_items_updates();
    let (values, diffs) = converted(items, diffs, ctx.language(), |item| summary(&item));
    let mut diffs = std::pin::pin!(diffs);
    let mut pagination = service.subscribe_to_pagination_state_updates();
    ctx.emit(Event::Threads { room: room.clone(), diffs: vec![VectorDiff::Reset { values }] });
    loop {
        tokio::select! {
            diffs = diffs.next() => match diffs {
                Some(diffs) => ctx.emit(Event::Threads { room: room.clone(), diffs }),
                None => break,
            },
            Some(state) = pagination.next() => {
                let state = match state {
                    ThreadListPaginationState::Loading => Pagination::Loading,
                    ThreadListPaginationState::Idle { end_reached: true } => Pagination::ReachedStart,
                    ThreadListPaginationState::Idle { end_reached: false } => Pagination::Idle,
                };
                ctx.emit(Event::ThreadsPagination { room: room.clone(), state });
            }
        }
    }
}

fn summary(item: &ThreadListItem) -> Arc<ThreadSummary> {
    let root = &item.root_event;
    Arc::new(ThreadSummary {
        root: Arc::from(root.event_id.as_str()),
        sender: Arc::from(root.sender.as_str()),
        sender_name: profile_name(&root.sender_profile, &root.sender),
        sender_avatar: profile_avatar(&root.sender_profile),
        text: event_text(root),
        ts: root.timestamp.0.into(),
        replies: item.num_replies,
        latest: item.latest_event.as_ref().map(|latest| ThreadReply {
            sender_name: profile_name(&latest.sender_profile, &latest.sender),
            text: event_text(latest),
            ts: latest.timestamp.0.into(),
        }),
    })
}

fn event_text(event: &ThreadListItemEvent) -> Arc<str> {
    match &event.content {
        Some(content) => one_line(&convert_content(content, &event.sender, &event.sender_profile).summary()),
        None => Arc::from(tr!("Unsupported message")),
    }
}
