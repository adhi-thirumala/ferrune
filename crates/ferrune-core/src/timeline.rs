//! The open room: its live timeline, typing users and every message action.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use eyeball_im::VectorDiff;
use futures_util::StreamExt;
use matrix_sdk::{
    Room,
    event_cache::PaginationStatus,
    room::edit::EditedContent,
    ruma::{
        EventId, OwnedUserId,
        api::client::receipt::create_receipt::v3::ReceiptType,
        events::room::message::{RoomMessageEventContent, RoomMessageEventContentWithoutRelation},
    },
};
use matrix_sdk_ui::timeline::{AttachmentConfig, AttachmentSource, RoomExt, SendTarget, Timeline, TimelineItem};
use tracing::warn;

use crate::{
    Command, Event,
    convert::timeline_row,
    engine::{Ctx, Task},
    vm::{Pagination, RoomDetails, TimelineRow, Typing},
};

/// Events requested per back-pagination.
const PAGE: u16 = 40;

pub(crate) struct OpenRoom {
    id: Arc<str>,
    room: Room,
    timeline: Option<Arc<Timeline>>,
    ctx: Arc<Ctx>,
    paginating: Arc<AtomicBool>,
    typing: bool,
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
            _tasks: Vec::new(),
        };
        let timeline = match room.timeline().await {
            Ok(timeline) => Arc::new(timeline),
            Err(err) => {
                ctx.error("Couldn't open the timeline", err);
                return open;
            }
        };
        open._tasks.push(watch_items(ctx.clone(), id.clone(), &timeline, room.own_user_id().to_owned()).await);
        if let Some(task) = watch_pagination(ctx.clone(), id.clone(), &timeline).await {
            open._tasks.push(task);
        }
        open._tasks.push(watch_typing(ctx.clone(), id, &room));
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
                tokio::spawn(async move {
                    if let Err(err) = timeline.paginate_backwards(PAGE).await {
                        ctx.error("Couldn't load older messages", err);
                    }
                    flag.store(false, Ordering::Release);
                });
            }
            Command::Send { body, reply_to } => {
                self.set_typing(false);
                tokio::spawn(async move {
                    let content = RoomMessageEventContentWithoutRelation::text_markdown(body);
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
                tokio::spawn(async move {
                    let content = EditedContent::RoomMessage(RoomMessageEventContentWithoutRelation::text_markdown(body));
                    if let Err(err) = timeline.edit(&item.0, content).await {
                        ctx.error("Couldn't edit the message", err);
                    }
                });
            }
            Command::React { item, key } => {
                tokio::spawn(async move {
                    if let Err(err) = timeline.toggle_reaction(&item.0, &key).await {
                        ctx.error("Couldn't react", err);
                    }
                });
            }
            Command::Redact { item, reason } => {
                tokio::spawn(async move {
                    if let Err(err) = timeline.redact(&item.0, reason.as_deref()).await {
                        ctx.error("Couldn't delete the message", err);
                    }
                });
            }
            Command::RetrySend(item) => {
                tokio::spawn(async move {
                    if let Err(err) = timeline.retry_send(&item.0, SendTarget::Event).await {
                        ctx.error("Couldn't retry sending", err);
                    }
                });
            }
            Command::CancelSend(item) => {
                tokio::spawn(async move {
                    if let Err(err) = timeline.abort_send(&item.0, SendTarget::Event).await {
                        ctx.error("Couldn't cancel sending", err);
                    }
                });
            }
            Command::SendFile(path) => {
                tokio::spawn(send_file(ctx, timeline, path));
            }
            Command::MarkRead => {
                tokio::spawn(async move {
                    if let Err(err) = timeline.mark_as_read(ReceiptType::Read).await {
                        warn!("couldn't send read receipt: {err}");
                    }
                });
            }
            Command::Typing(typing) => self.set_typing(typing),
            command => warn!("not a room command: {command:?}"),
        }
    }

    fn set_typing(&mut self, typing: bool) {
        if self.typing == typing {
            return;
        }
        self.typing = typing;
        let room = self.room.clone();
        tokio::spawn(async move {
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

async fn send_file(ctx: Arc<Ctx>, timeline: Arc<Timeline>, path: PathBuf) {
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    if let Err(err) = timeline.send_attachment(AttachmentSource::File(path), mime, AttachmentConfig::default()).await {
        ctx.error("Couldn't send the file", err);
    }
}

async fn watch_items(ctx: Arc<Ctx>, room: Arc<str>, timeline: &Timeline, own: OwnedUserId) -> Task {
    let (items, mut stream) = timeline.subscribe().await;
    let convert = move |item: Arc<TimelineItem>| Arc::new(timeline_row(&item, &own));
    let values = items.into_iter().map(&convert).collect();
    ctx.emit(Event::Timeline { room: room.clone(), diffs: vec![VectorDiff::Reset { values }] });
    Task::spawn(async move {
        while let Some(diffs) = stream.next().await {
            let diffs: Vec<VectorDiff<Arc<TimelineRow>>> = diffs.into_iter().map(|d| d.map(&convert)).collect();
            ctx.emit(Event::Timeline { room: room.clone(), diffs });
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
    Some(Task::spawn(async move {
        while let Some(status) = stream.next().await {
            ctx.emit(Event::Pagination { room: room.clone(), state: convert(status) });
        }
    }))
}

fn watch_typing(ctx: Arc<Ctx>, id: Arc<str>, room: &Room) -> Task {
    let room = room.clone();
    Task::spawn(async move {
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
    Task::spawn(async move {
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
