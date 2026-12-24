//! The open room: its live timeline, typing users and every message action.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use eyeball_im::VectorDiff;
use futures_util::StreamExt;
use matrix_sdk::{
    Room,
    attachment::{AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo, BaseVideoInfo},
    event_cache::PaginationStatus,
    event_handler::EventHandlerDropGuard,
    room::edit::EditedContent,
    ruma::{
        EventId, OwnedUserId, UInt, UserId,
        api::client::receipt::create_receipt::v3::ReceiptType,
        events::{
            Mentions,
            room::message::{RoomMessageEventContent, RoomMessageEventContentWithoutRelation},
        },
    },
};
use matrix_sdk_ui::timeline::{
    AttachmentConfig, AttachmentSource, RoomExt, SendTarget, Timeline, TimelineFocus, TimelineItem,
};
use tracing::warn;

use crate::{
    Command, Event,
    convert::timeline_row,
    attachments, crypto, drafts,
    engine::{Ctx, Task},
    location, members, message_actions, polls, room_admin, stickers,
    threads::{OpenThread, ThreadList},
    vm::{Pagination, RoomDetails, TimelineRow, Typing},
    voice,
};

/// Builds the event reporting diffs of a timeline named by an ID.
pub(crate) type TimelineEvent = fn(Arc<str>, Vec<VectorDiff<Arc<TimelineRow>>>) -> Event;

/// Events requested per back-pagination.
pub(crate) const PAGE: u16 = 40;

pub(crate) struct OpenRoom {
    id: Arc<str>,
    room: Room,
    timeline: Option<Arc<Timeline>>,
    ctx: Arc<Ctx>,
    paginating: Arc<AtomicBool>,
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
            timeline: None,
            ctx: ctx.clone(),
            paginating: Arc::new(AtomicBool::new(false)),
            typing: false,
            thread: None,
            threads: None,
            pinned: None,
            members: None,
            _tasks: Vec::new(),
        };
        // Thread replies live in the thread panel; the room shows their roots' summaries.
        let live = TimelineFocus::Live { hide_threaded_events: true };
        let timeline = match room.timeline_builder().with_focus(live).build().await {
            Ok(timeline) => Arc::new(timeline),
            Err(err) => {
                ctx.error("Couldn't open the timeline", err);
                return open;
            }
        };
        let own = room.own_user_id().to_owned();
        let can_redact_others = can_redact_others(&room, &own).await;
        let event: TimelineEvent = |room, diffs| Event::Timeline { room, diffs };
        open._tasks.push(watch_items(ctx.clone(), id.clone(), &timeline, own, can_redact_others, event).await);
        if let Some(task) = watch_pagination(ctx.clone(), id.clone(), &timeline).await {
            open._tasks.push(task);
        }
        open._tasks.push(watch_typing(ctx.clone(), id, &room));
        open._tasks.push(crypto::watch_identities(ctx.clone(), room.clone()));
        open._tasks.push(watch_details(ctx, room));
        open.timeline = Some(timeline);
        open
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub async fn handle(&mut self, command: Command) {
        let Some(timeline) = self.timeline.clone() else { return };
        let ctx = self.ctx.clone();
        match command {
            Command::Paginate => {
                if self.paginating.swap(true, Ordering::AcqRel) {
                    return;
                }
                let flag = self.paginating.clone();
                ctx.tasks().spawn(async move {
                    if let Err(err) = timeline.paginate_backwards(PAGE).await {
                        ctx.error("Couldn't load older messages", err);
                    }
                    flag.store(false, Ordering::Release);
                });
            }
            Command::SearchMembers(query) => {
                ctx.tasks().spawn(members::search(ctx, self.room.clone(), self.id.clone(), query));
            }
            Command::Profiles(users) => {
                ctx.tasks().spawn(members::profiles(ctx, self.room.clone(), self.id.clone(), users));
            }
            Command::MarkRead => {
                // Private receipts clear our own unread count without telling anyone we read.
                let receipt = if ctx.privacy().read_receipts { ReceiptType::Read } else { ReceiptType::ReadPrivate };
                ctx.tasks().spawn(async move {
                    if let Err(err) = timeline.mark_as_read(receipt).await {
                        warn!("couldn't send read receipt: {err}");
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
    let (items, mut stream) = timeline.subscribe().await;
    let convert = move |item: Arc<TimelineItem>| Arc::new(timeline_row(&item, &own, can_redact_others));
    let values = items.into_iter().map(&convert).collect();
    ctx.emit(event(id.clone(), vec![VectorDiff::Reset { values }]));
    ctx.tasks().task(async move {
        while let Some(diffs) = stream.next().await {
            let diffs: Vec<VectorDiff<Arc<TimelineRow>>> = diffs.into_iter().map(|d| d.map(&convert)).collect();
            ctx.emit(event(id.clone(), diffs));
        }
    })
}

async fn watch_pagination(ctx: Arc<Ctx>, room: Arc<str>, timeline: &Timeline) -> Option<Task> {
    let (initial, mut stream) = timeline.live_back_pagination_status().await?;
    let convert = |status| match status {
        PaginationStatus::Idle { hit_timeline_start: true } => Pagination::ReachedStart,
        PaginationStatus::Idle { hit_timeline_start: false } => Pagination::Idle,
        PaginationStatus::Paginating => Pagination::Loading,
    };
    ctx.emit(Event::Pagination { room: room.clone(), state: convert(initial) });
    Some(ctx.tasks().task(async move {
        while let Some(status) = stream.next().await {
            ctx.emit(Event::Pagination { room: room.clone(), state: convert(status) });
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
