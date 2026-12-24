//! The open room: its live timeline, typing users and every message action.
//!
//! The room's message list shows one timeline at a time: the live one, or history around an
//! event the user jumped to. Each time it shows another it gets a new generation, which tags
//! every event about its rows, so nothing late from an earlier timeline can mix with them. The
//! live timeline keeps running unseen while the user reads history.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use eyeball_im::{Vector, VectorDiff};
use futures_util::{Stream, StreamExt};
use matrix_sdk::{
    Room,
    attachment::{AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo, BaseVideoInfo},
    event_cache::PaginationStatus,
    event_handler::EventHandlerDropGuard,
    room::edit::EditedContent,
    ruma::{
        EventId, OwnedEventId, OwnedUserId, UInt, UserId,
        api::client::receipt::create_receipt::v3::ReceiptType,
        events::{
            Mentions,
            room::message::{RoomMessageEventContent, RoomMessageEventContentWithoutRelation},
        },
    },
};
use matrix_sdk_ui::timeline::{
    AttachmentConfig, AttachmentSource, RoomExt, SendTarget, Timeline, TimelineEventFocusThreadMode, TimelineFocus,
    TimelineItem, TimelineReadReceiptTracking,
};
use serde::Deserialize;
use tracing::warn;

use crate::{
    Command, Event,
    convert::timeline_row,
    attachments, drafts,
    engine::{Ctx, Internal, Task},
    location, members, message_actions, polls, room_admin, stickers,
    threads::{OpenThread, ThreadList},
    vm::{Pagination, RoomDetails, TimelineRow, Typing},
    voice,
};

/// Builds the event reporting diffs of a timeline named by an ID.
pub(crate) type TimelineEvent = fn(Arc<str>, Vec<VectorDiff<Arc<TimelineRow>>>) -> Event;

/// Events requested per back-pagination.
pub(crate) const PAGE: u16 = 40;

/// How long a jump may take; the SDK itself retries requests forever.
const JUMP_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the message list goes once the rows it needs are there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Landing {
    /// The newest message.
    Latest,
    /// `highlight` marks the event as the one the user asked for.
    Event { event: Arc<str>, highlight: bool },
    /// The first unread message.
    FirstUnread,
}

/// How a [`Command::JumpTo`] or [`Command::JumpToUnread`] ended without showing another timeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Jump {
    /// The timeline on show has it, or gets it with the rows on their way.
    Here(Landing),
    /// The event is a reply in the thread of `root`.
    Thread { root: Arc<str>, event: Arc<str> },
    /// Why the event can't be shown; the message list stays where it is.
    Failed(String),
}

/// What a task of the open room found out, tagged with the generation it worked for.
pub(crate) enum Report {
    Jump(Result<Found, String>),
    /// The user sent a message while reading history.
    Sent,
}

/// Where a jump's event is.
pub(crate) enum Found {
    Live(OwnedEventId),
    Around { target: OwnedEventId, timeline: Arc<Timeline> },
    Thread { root: OwnedEventId, event: OwnedEventId },
}

/// A generation no timeline had before, in any room.
pub(crate) fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The timeline in the message list; dropping it ends its reports.
struct Shown {
    generation: u64,
    timeline: Arc<Timeline>,
    /// The event it shows the history around; `None` for the live timeline.
    target: Option<OwnedEventId>,
    /// Loading older (0) and newer (1) messages.
    paginating: [Arc<AtomicBool>; 2],
    _tasks: Vec<Task>,
}

/// A jump whose event is being looked up. Its generation becomes that of the timeline it loads.
struct Pending {
    generation: u64,
    landing: Landing,
    _task: Task,
}

pub(crate) struct OpenRoom {
    id: Arc<str>,
    room: Room,
    live: Option<Arc<Timeline>>,
    shown: Option<Shown>,
    jump: Option<Pending>,
    ctx: Arc<Ctx>,
    typing: bool,
    /// The thread in the thread panel.
    thread: Option<OpenThread>,
    /// The thread list, once the UI has asked for it.
    threads: Option<ThreadList>,
    /// The pinned messages timeline, once the UI has asked for it.
    pinned: Option<(Arc<Timeline>, Task)>,
    /// Keeps the member list live once the UI has asked for it.
    members: Option<EventHandlerDropGuard>,
    _tasks: Vec<Task>,
}

impl OpenRoom {
    pub async fn open(ctx: Arc<Ctx>, room: Room) -> Self {
        let id: Arc<str> = Arc::from(room.room_id().as_str());
        ctx.emit(Event::Room(Some(RoomDetails::load(&room).await)));
        let mut open = Self {
            id: id.clone(),
            room: room.clone(),
            live: None,
            shown: None,
            jump: None,
            ctx: ctx.clone(),
            typing: false,
            thread: None,
            threads: None,
            pinned: None,
            members: None,
            _tasks: Vec::new(),
        };
        // Thread replies live in the thread panel; the room shows their roots' summaries.
        let live = TimelineFocus::Live { hide_threaded_events: true };
        let builder = room.timeline_builder().with_focus(live).track_read_marker_and_receipts(RECEIPTS);
        match builder.build().await {
            Ok(timeline) => open.live = Some(Arc::new(timeline)),
            Err(err) => {
                ctx.error("Couldn't open the timeline", err);
                return open;
            }
        }
        open.show_live(Landing::Latest).await;
        open._tasks.push(watch_typing(ctx.clone(), id, &room));
        open._tasks.push(watch_details(ctx, room));
        open
    }

    /// Shows the live timeline and drops any jump under way.
    async fn show_live(&mut self, landing: Landing) {
        self.jump = None;
        if let Some(live) = self.live.clone() {
            self.show(next_generation(), live, None, landing).await;
        }
    }

    /// Puts `timeline` in the message list: the history around `target`, or the live timeline.
    async fn show(&mut self, generation: u64, timeline: Arc<Timeline>, target: Option<OwnedEventId>, landing: Landing) {
        self.shown = None;
        let (ctx, id) = (self.ctx.clone(), self.id.clone());
        let own = self.room.own_user_id().to_owned();
        let can_redact_others = can_redact_others(&self.room, &own).await;
        let (rows, mut diffs) = rows(&timeline, own, can_redact_others).await;
        let mut marker = timeline.subscribe_fully_read_event_id();
        ctx.emit(Event::TimelineOpened {
            room: id.clone(),
            generation,
            live: target.is_none(),
            landing,
            read_marker: marker.next_now().map(|event| Arc::from(event.as_str())),
            rows,
        });
        let mut tasks = Vec::with_capacity(3);
        tasks.push(ctx.tasks().task({
            let (ctx, room) = (ctx.clone(), id.clone());
            async move {
                while let Some(diffs) = diffs.next().await {
                    ctx.emit(Event::Timeline { room: room.clone(), generation, diffs });
                }
            }
        }));
        tasks.push(ctx.tasks().task({
            let (ctx, room) = (ctx.clone(), id.clone());
            async move {
                while let Some(event) = marker.next().await {
                    let event = event.map(|event| Arc::from(event.as_str()));
                    ctx.emit(Event::ReadMarker { room: room.clone(), generation, event });
                }
            }
        }));
        if target.is_none() {
            tasks.extend(watch_pagination(ctx, id, generation, &timeline).await);
        } else if let Some(live) = &self.live {
            tasks.push(watch_sends(ctx, generation, live).await);
        }
        self.shown = Some(Shown { generation, timeline, target, paginating: Default::default(), _tasks: tasks });
    }

    /// Looks `target` up and takes the message list to it, replacing any jump under way.
    fn jump(&mut self, target: OwnedEventId, landing: Landing) {
        let Some(live) = self.live.clone() else { return };
        let (ctx, room, generation) = (self.ctx.clone(), self.room.clone(), next_generation());
        let unread = landing == Landing::FirstUnread;
        let task = self.ctx.tasks().task(async move {
            let find = async {
                // The read marker is where it is, even on a reaction or an edit.
                if unread { around_unread(&room, &live, target, generation).await } else { find(&room, &live, target, generation).await }
            };
            let found = tokio::time::timeout(JUMP_TIMEOUT, find).await;
            let found = found.unwrap_or_else(|_| Err("The server took too long to answer.".into()));
            ctx.internal(Internal::Timeline { generation, report: Report::Jump(found) });
        });
        self.jump = Some(Pending { generation, landing, _task: task });
    }

    /// Takes in what one of this room's tasks reported, unless it has been overtaken since.
    pub async fn report(&mut self, generation: u64, report: Report) {
        match report {
            Report::Jump(found) => {
                let Some(Pending { landing, .. }) = self.jump.take_if(|jump| jump.generation == generation) else { return };
                // An edit or a reaction leads to its message, so the event found may be another.
                let land = |found: &EventId| match landing {
                    Landing::Event { highlight, .. } => Landing::Event { event: Arc::from(found.as_str()), highlight },
                    other => other,
                };
                let jump = match found {
                    Ok(Found::Live(event)) if self.shown.as_ref().is_some_and(|shown| shown.target.is_some()) => {
                        return self.show_live(land(&event)).await;
                    }
                    Ok(Found::Live(event)) => Jump::Here(land(&event)),
                    Ok(Found::Around { target, timeline }) => {
                        let landing = land(&target);
                        return self.show(generation, timeline, Some(target), landing).await;
                    }
                    Ok(Found::Thread { root, event }) => {
                        Jump::Thread { root: Arc::from(root.as_str()), event: Arc::from(event.as_str()) }
                    }
                    Err(err) => Jump::Failed(err),
                };
                self.ctx.emit(Event::Jumped { room: self.id.clone(), jump });
            }
            Report::Sent => {
                if self.shown.as_ref().is_some_and(|shown| shown.generation == generation) {
                    self.show_live(Landing::Latest).await;
                }
            }
        }
    }

    /// Goes on in the live timeline from the end of the history on show. History loaded a while
    /// ago may end before the live timeline begins; then it continues from its last message.
    async fn continue_live(&mut self) {
        let (Some(live), Some(shown)) = (&self.live, &self.shown) else { return };
        let Some(target) = &shown.target else { return };
        let (items, _) = shown.timeline.subscribe().await;
        let Some(last) = items.iter().rev().find_map(|item| item.as_event()?.event_id()).map(ToOwned::to_owned) else {
            return self.show_live(Landing::Latest).await;
        };
        let landing = Landing::Event { event: Arc::from(last.as_str()), highlight: false };
        if reveal(live, &last).await {
            self.show_live(landing).await;
        } else if last == *target {
            self.show_live(Landing::Latest).await;
        } else {
            self.jump(last, landing);
        }
    }

    /// Loads older messages into the timeline on show, or newer ones into history.
    fn paginate(&self, shown: &Shown, newer: bool) {
        let flag = shown.paginating[usize::from(newer)].clone();
        if flag.swap(true, Ordering::AcqRel) {
            return;
        }
        let (ctx, room, generation) = (self.ctx.clone(), self.id.clone(), shown.generation);
        let (timeline, history, id) = (shown.timeline.clone(), shown.target.is_some(), room.clone());
        // The live timeline reports its own pagination.
        let state = move |ctx: &Ctx, state| {
            if history {
                let room = room.clone();
                ctx.emit(if newer { Event::PaginationNewer { room, generation, state } } else { Event::Pagination { room, generation, state } });
            }
        };
        state(&ctx, Pagination::Loading);
        ctx.tasks().spawn(async move {
            let result = if newer { timeline.paginate_forwards(PAGE).await } else { timeline.paginate_backwards(PAGE).await };
            flag.store(false, Ordering::Release);
            state(&ctx, if matches!(result, Ok(true)) { Pagination::ReachedStart } else { Pagination::Idle });
            match result {
                Ok(true) => {}
                Ok(false) => ctx.emit(Event::PageLoaded { room: id, generation, newer }),
                Err(err) => ctx.error(if newer { "Couldn't load newer messages" } else { "Couldn't load older messages" }, err),
            }
        });
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub async fn handle(&mut self, command: Command) {
        let (Some(live), Some(shown)) = (&self.live, &self.shown) else { return };
        let (ctx, timeline) = (self.ctx.clone(), shown.timeline.clone());
        match command {
            Command::Paginate => self.paginate(shown, false),
            Command::PaginateNewer => self.paginate(shown, true),
            Command::JumpTo { event, .. } => match EventId::parse(&*event) {
                Ok(target) => self.jump(target, Landing::Event { event, highlight: true }),
                Err(err) => ctx.emit(Event::Jumped { room: self.id.clone(), jump: Jump::Failed(err.to_string()) }),
            },
            Command::JumpToUnread => match live.fully_read_event_id() {
                Some(marker) => self.jump(marker, Landing::FirstUnread),
                None => {
                    let jump = Jump::Failed("You haven't read any messages in this room yet.".into());
                    ctx.emit(Event::Jumped { room: self.id.clone(), jump });
                }
            },
            Command::JumpToLatest if shown.target.is_some() => self.show_live(Landing::Latest).await,
            Command::JumpToLatest => self.jump = None,
            Command::ContinueLive => self.continue_live().await,
            Command::SearchMembers(query) => {
                ctx.tasks().spawn(members::search(ctx, self.room.clone(), self.id.clone(), query));
            }
            Command::Profiles(users) => {
                ctx.tasks().spawn(members::profiles(ctx, self.room.clone(), self.id.clone(), users));
            }
            command @ (Command::MarkRead | Command::MarkFullyRead) => {
                // Private receipts clear our own unread count without telling anyone we read. The
                // read marker is account data only we can see.
                let receipt = if ctx.privacy().read_receipts { ReceiptType::Read } else { ReceiptType::ReadPrivate };
                let live = live.clone();
                ctx.tasks().spawn(async move {
                    if let Err(err) = live.mark_as_read(receipt).await {
                        warn!("couldn't send read receipt: {err}");
                    }
                    if matches!(command, Command::MarkFullyRead)
                        && let Err(err) = live.mark_as_read(ReceiptType::FullyRead).await
                    {
                        warn!("couldn't move the read marker: {err}");
                    }
                });
            }
            Command::Typing(typing) => self.set_typing(typing),
            Command::OpenThread(root) => {
                if self.thread.as_ref().is_none_or(|thread| thread.root() != &*root) {
                    self.thread = None;
                    self.thread = OpenThread::open(ctx, &self.room, root).await;
                }
            }
            Command::CloseThread => self.thread = None,
            Command::Thread(command) => match &self.thread {
                Some(thread) => thread.handle(*command),
                None => warn!("dropping {command:?}: no open thread"),
            },
            Command::LoadThreads => match &self.threads {
                Some(threads) => threads.paginate(),
                None => self.threads = Some(ThreadList::open(ctx, self.room.clone())),
            },
            Command::LoadMembers => {
                if self.members.is_none() {
                    self.members = Some(room_admin::watch_members(ctx, &self.room));
                }
            }
            Command::LoadPinned => {
                if self.pinned.is_none() {
                    self.pinned = open_pinned(ctx, &self.room, self.id.clone()).await;
                }
            }
            command => {
                if matches!(command, Command::Send { .. }) {
                    self.set_typing(false);
                }
                let Some(command) = message_command(ctx.clone(), timeline, command) else { return };
                if let Some(command) = room_admin::room_command(&ctx, &self.room, command) {
                    warn!("not a room command: {command:?}");
                }
            }
        }
    }

    /// The person changed whether typing notices are sent; stop one that's still showing.
    pub fn privacy_changed(&mut self) {
        if !self.ctx.privacy().typing_notifications {
            self.set_typing(false);
        }
    }

    fn set_typing(&mut self, typing: bool) {
        // With typing notices off, never start one, and still send the stop for an active one.
        let typing = typing && self.ctx.privacy().typing_notifications;
        if self.typing == typing {
            return;
        }
        self.typing = typing;
        let room = self.room.clone();
        self.ctx.tasks().spawn(async move {
            if let Err(err) = room.typing_notice(typing).await {
                warn!("couldn't send typing notice: {err}");
            }
        });
    }
}

impl Drop for OpenRoom {
    fn drop(&mut self) {
        self.set_typing(false);
    }
}

/// State events don't show who has read them; their receipts count for the message before.
const RECEIPTS: TimelineReadReceiptTracking = TimelineReadReceiptTracking::MessageLikeEvents;

/// Finds the message `event` belongs to: in the live timeline, in a thread, or in a new timeline
/// of the history around it, whose item IDs `generation` sets apart.
async fn find(room: &Room, live: &Timeline, mut event: OwnedEventId, generation: u64) -> Result<Found, String> {
    // An edit in a thread leads to its message, which leads to the thread.
    for _ in 0..3 {
        if reveal(live, &event).await {
            return Ok(Found::Live(event));
        }
        let loaded = room.load_or_fetch_event(&event, None).await.map_err(|err| err.to_string())?;
        let content = loaded.raw().get_field::<Related>("content").ok().flatten();
        match content.and_then(|content| content.relates_to) {
            Some(Relation { rel_type: Some(kind), event_id: Some(root) }) if kind == "m.thread" => {
                return Ok(Found::Thread { root, event });
            }
            Some(Relation { rel_type: Some(_), event_id: Some(message) }) => event = message,
            _ => break,
        }
    }
    let timeline = around(room, event.clone(), generation).await?;
    if timeline.item_by_event_id(&event).await.is_none() {
        return Err("This event isn't a message.".into());
    }
    Ok(Found::Around { target: event, timeline })
}

/// Like [`find`] for the read marker, which may be on an event that has no row of its own.
async fn around_unread(room: &Room, live: &Timeline, marker: OwnedEventId, generation: u64) -> Result<Found, String> {
    if reveal(live, &marker).await {
        return Ok(Found::Live(marker));
    }
    let timeline = around(room, marker.clone(), generation).await?;
    if timeline.is_threaded() {
        return Err("The last message you read is in a thread.".into());
    }
    Ok(Found::Around { target: marker, timeline })
}

/// The parts of an event's content that tie it to another event.
#[derive(Deserialize)]
struct Related {
    #[serde(rename = "m.relates_to")]
    relates_to: Option<Relation>,
}

#[derive(Deserialize)]
struct Relation {
    rel_type: Option<String>,
    event_id: Option<OwnedEventId>,
}

/// A timeline of the history around `target`.
async fn around(room: &Room, target: OwnedEventId, generation: u64) -> Result<Arc<Timeline>, String> {
    let thread_mode = TimelineEventFocusThreadMode::Automatic { hide_threaded_events: true };
    let timeline = room
        .timeline_builder()
        .with_focus(TimelineFocus::Event { target, num_context_events: PAGE, thread_mode })
        .with_internal_id_prefix(format!("{generation}-"))
        .track_read_marker_and_receipts(RECEIPTS)
        .build()
        .await;
    timeline.map(Arc::new).map_err(|err| err.to_string())
}

/// Whether the live timeline has `event`; if so, makes sure it is among the rows it reports. The
/// SDK holds the oldest loaded items back until they are paged in.
async fn reveal(live: &Timeline, event: &EventId) -> bool {
    if live.item_by_event_id(event).await.is_none() {
        return false;
    }
    loop {
        let (items, _) = live.subscribe().await;
        if items.iter().any(|item| item.as_event().is_some_and(|item| item.event_id() == Some(event))) {
            return true;
        }
        if live.paginate_backwards(PAGE).await.is_err() {
            return false;
        }
    }
}

/// The room's pinned messages as a live timeline, reported as [`Event::PinnedTimeline`].
async fn open_pinned(ctx: Arc<Ctx>, room: &Room, id: Arc<str>) -> Option<(Arc<Timeline>, Task)> {
    let timeline = match room.timeline_builder().with_focus(TimelineFocus::PinnedEvents).build().await {
        Ok(timeline) => Arc::new(timeline),
        Err(err) => {
            ctx.error("Couldn't load the pinned messages", err);
            return None;
        }
    };
    let event: TimelineEvent = |room, diffs| Event::PinnedTimeline { room, diffs };
    let own = room.own_user_id().to_owned();
    let can_redact_others = can_redact_others(room, &own).await;
    let task = watch_items(ctx, id, &timeline, own, can_redact_others, event).await;
    Some((timeline, task))
}

/// Starts a message command (send, edit, react, redact, retry, cancel, upload) on `timeline`,
/// the room's or a thread's; hands back any other command.
pub(crate) fn message_command(ctx: Arc<Ctx>, timeline: Arc<Timeline>, command: Command) -> Option<Command> {
    match command {
        Command::Send { body, reply_to, mentions } => {
            ctx.tasks().spawn(async move {
                let mentions = Mentions::with_user_ids(mentions.iter().filter_map(|id| UserId::parse(&**id).ok()));
                let content = RoomMessageEventContentWithoutRelation::text_markdown(body).add_mentions(mentions);
                let result = match reply_to.as_deref().map(EventId::parse) {
                    Some(Ok(event_id)) => timeline.send_reply(content, event_id).await.map(drop),
                    _ => timeline.send(RoomMessageEventContent::from(content).into()).await.map(drop),
                };
                if let Err(err) = result {
                    ctx.error("Couldn't send the message", err);
                }
            });
        }
        Command::Edit { item, body } => {
            ctx.tasks().spawn(async move {
                let content = EditedContent::RoomMessage(RoomMessageEventContentWithoutRelation::text_markdown(body));
                if let Err(err) = timeline.edit(&item.0, content).await {
                    ctx.error("Couldn't edit the message", err);
                }
            });
        }
        Command::React { item, key } => {
            ctx.tasks().spawn(async move {
                if let Err(err) = timeline.toggle_reaction(&item.0, &key).await {
                    ctx.error("Couldn't react", err);
                }
            });
        }
        Command::Redact { item, reason } => {
            ctx.tasks().spawn(async move {
                if let Err(err) = timeline.redact(&item.0, reason.as_deref()).await {
                    ctx.error("Couldn't delete the message", err);
                }
            });
        }
        Command::RetrySend(item) => {
            ctx.tasks().spawn(async move {
                if let Err(err) = timeline.retry_send(&item.0, SendTarget::Event).await {
                    ctx.error("Couldn't retry sending", err);
                }
            });
        }
        Command::CancelSend(item) => {
            ctx.tasks().spawn(async move {
                if let Err(err) = timeline.abort_send(&item.0, SendTarget::Event).await {
                    ctx.error("Couldn't cancel sending", err);
                }
            });
        }
        Command::SendFile(path) => {
            let mime = mime_guess::from_path(&path).first_or_octet_stream();
            ctx.tasks().spawn(send_file(ctx, timeline, AttachmentSource::File(path), mime));
        }
        Command::SendData { bytes, name } => {
            let mime = mime_guess::from_path(&name).first_or_octet_stream();
            ctx.tasks().spawn(send_file(ctx, timeline, AttachmentSource::Data { bytes, filename: name }, mime));
        }
        Command::Poll(request) => polls::handle(ctx, timeline, request),
        Command::Sticker(request) => stickers::handle(ctx, timeline, request),
        Command::Location(request) => location::handle(ctx, timeline, request),
        Command::Attachment(request) => attachments::handle(ctx, timeline, request),
        Command::Voice(request) => voice::handle(ctx, timeline, request),
        Command::Draft(request) => drafts::handle(ctx, timeline, request),
        Command::MessageAction(request) => message_actions::handle(ctx, timeline, request),
        command => return Some(command),
    }
    None
}

async fn send_file(ctx: Arc<Ctx>, timeline: Arc<Timeline>, mut source: AttachmentSource, mime: mime_guess::Mime) {
    // The SDK only puts the size into the event when told, in the info variant matching the
    // MIME type; receivers show it next to the file and lay images out at their real aspect
    // ratio before downloading them, so images also carry their dimensions (read from the header).
    // An image file is read up front: its bytes give the dimensions and are what gets uploaded.
    let is_image = mime.type_() == mime_guess::mime::IMAGE;
    if is_image && let AttachmentSource::File(path) = &source {
        match tokio::fs::read(path).await {
            Ok(bytes) => {
                let filename = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                source = AttachmentSource::Data { bytes, filename };
            }
            Err(err) => return ctx.error("Couldn't send the file", err),
        }
    }
    let size = match &source {
        AttachmentSource::Data { bytes, .. } => Some(bytes.len() as u64),
        AttachmentSource::File(path) => tokio::fs::metadata(path).await.ok().map(|meta| meta.len()),
    }
    .and_then(UInt::new);
    let info = match mime.type_() {
        mime_guess::mime::IMAGE => {
            let dimensions = match &source {
                AttachmentSource::Data { bytes, .. } => imagesize::blob_size(bytes).ok(),
                AttachmentSource::File(_) => None,
            };
            let (width, height) = dimensions
                .map_or((None, None), |d| (UInt::new(d.width as u64), UInt::new(d.height as u64)));
            AttachmentInfo::Image(BaseImageInfo { width, height, size, ..Default::default() })
        }
        mime_guess::mime::VIDEO => AttachmentInfo::Video(BaseVideoInfo { size, ..Default::default() }),
        mime_guess::mime::AUDIO => AttachmentInfo::Audio(BaseAudioInfo { size, ..Default::default() }),
        _ => AttachmentInfo::File(BaseFileInfo { size }),
    };
    let config = AttachmentConfig { info: Some(info), ..Default::default() };
    if let Err(err) = timeline.send_attachment(source, mime, config).await {
        ctx.error("Couldn't send the file", err);
    }
}

/// Whether this user may act on other people's events in `room`, as a moderator can.
pub(crate) async fn can_redact_others(room: &Room, own: &OwnedUserId) -> bool {
    room.power_levels().await.ok().is_some_and(|power| power.user_can_redact_event_of_other(own))
}

/// Reports `timeline`'s items as view-model diffs, named `id`, through `event`.
pub(crate) async fn watch_items(
    ctx: Arc<Ctx>,
    id: Arc<str>,
    timeline: &Timeline,
    own: OwnedUserId,
    can_redact_others: bool,
    event: TimelineEvent,
) -> Task {
    let (values, mut diffs) = rows(timeline, own, can_redact_others).await;
    ctx.emit(event(id.clone(), vec![VectorDiff::Reset { values }]));
    ctx.tasks().task(async move {
        while let Some(diffs) = diffs.next().await {
            ctx.emit(event(id.clone(), diffs));
        }
    })
}

/// `timeline`'s items as view models, and their changes from then on.
async fn rows(
    timeline: &Timeline,
    own: OwnedUserId,
    can_redact_others: bool,
) -> (Vector<Arc<TimelineRow>>, impl Stream<Item = Vec<VectorDiff<Arc<TimelineRow>>>> + Send + Unpin + use<>) {
    let (items, stream) = timeline.subscribe().await;
    let convert = move |item: Arc<TimelineItem>| Arc::new(timeline_row(&item, &own, can_redact_others));
    let rows = items.into_iter().map(&convert).collect();
    (rows, stream.map(move |diffs| diffs.into_iter().map(|diff| diff.map(&convert)).collect()))
}

/// Reports once a message of the user's own is on its way in the live timeline, whatever sent
/// it, while the message list shows history of `generation`.
async fn watch_sends(ctx: Arc<Ctx>, generation: u64, live: &Timeline) -> Task {
    let (_, mut stream) = live.subscribe().await;
    let echo = |item: &Arc<TimelineItem>| item.as_event().is_some_and(|event| event.is_local_echo());
    ctx.clone().tasks().task(async move {
        while let Some(diffs) = stream.next().await {
            let sent = diffs.iter().any(|diff| match diff {
                VectorDiff::PushBack { value } | VectorDiff::Insert { value, .. } => echo(value),
                VectorDiff::Append { values } => values.iter().any(echo),
                _ => false,
            });
            if sent {
                return ctx.internal(Internal::Timeline { generation, report: Report::Sent });
            }
        }
    })
}

async fn watch_pagination(ctx: Arc<Ctx>, room: Arc<str>, generation: u64, timeline: &Timeline) -> Option<Task> {
    let (initial, mut stream) = timeline.live_back_pagination_status().await?;
    let convert = |status| match status {
        PaginationStatus::Idle { hit_timeline_start: true } => Pagination::ReachedStart,
        PaginationStatus::Idle { hit_timeline_start: false } => Pagination::Idle,
        PaginationStatus::Paginating => Pagination::Loading,
    };
    ctx.emit(Event::Pagination { room: room.clone(), generation, state: convert(initial) });
    Some(ctx.tasks().task(async move {
        while let Some(status) = stream.next().await {
            ctx.emit(Event::Pagination { room: room.clone(), generation, state: convert(status) });
        }
    }))
}

fn watch_typing(ctx: Arc<Ctx>, id: Arc<str>, room: &Room) -> Task {
    let room = room.clone();
    ctx.tasks().task(async move {
        let (_guard, mut users) = room.subscribe_to_typing_notifications();
        while let Ok(users) = users.recv().await {
            let mut names = Vec::with_capacity(users.len());
            for user in &users {
                let name = match room.get_member_no_sync(user).await {
                    Ok(Some(member)) => Arc::from(member.name()),
                    _ => Arc::from(user.localpart()),
                };
                names.push(name);
            }
            ctx.emit(Event::Typing { room: id.clone(), typing: Typing { names: names.into() } });
        }
    })
}

/// Refreshes the header when the room's name, topic, avatar or power levels change.
fn watch_details(ctx: Arc<Ctx>, room: Room) -> Task {
    ctx.tasks().task(async move {
        let mut info = room.subscribe_info();
        let mut last = None;
        while info.next().await.is_some() {
            let details = RoomDetails::load(&room).await;
            if last.as_ref() != Some(&details) {
                last = Some(details.clone());
                ctx.emit(Event::Room(Some(details)));
            }
        }
    })
}
