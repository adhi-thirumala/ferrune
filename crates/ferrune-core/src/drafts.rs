//! Unsent composer drafts, kept in the encrypted store.
//!
//! Each room and thread has one draft. Saves are written at most every [`WRITE_EVERY`]; what
//! hasn't been written yet is kept in memory, where opening the room again finds it, and is
//! written before the session ends.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use matrix_sdk::{
    Client, ComposerDraft, ComposerDraftType, Room, RoomState,
    ruma::{EventId, OwnedEventId, OwnedRoomId},
};
use matrix_sdk_ui::timeline::{EmbeddedEvent, Timeline};
use tracing::warn;

use crate::{
    Event,
    convert::{convert_content, event_row, profile_avatar, profile_name},
    engine::Ctx,
    timeline::can_redact_others,
    vm::{EventRow, ItemKey, SendState, Shield, TimelineRow},
};

/// How long typing goes unsaved at most.
const WRITE_EVERY: Duration = Duration::from_millis(500);

/// An unsent message as it is stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    /// The message as Markdown.
    pub text: String,
    /// The message as HTML, when it was written in the rich text editor.
    pub html: Option<String>,
    pub mode: DraftMode,
}

/// What sending a draft does, naming the event it is about.
#[derive(Clone, Debug, PartialEq)]
pub enum DraftMode {
    New,
    Reply(Arc<str>),
    Edit(Arc<str>),
}

/// What the UI asks for.
#[derive(Debug)]
pub enum DraftRequest {
    /// Keep this draft for `view`, the open room or its open thread by ID, replacing the one
    /// before; `None` forgets it.
    Save { view: Arc<str>, draft: Option<Draft> },
}

/// What the engine answers.
#[derive(Debug)]
pub enum DraftUpdate {
    /// Every joined room's stored draft, by room ID and as Markdown; reported once.
    Stored(Box<[(Arc<str>, String)]>),
    /// The draft of the room or thread that was just opened. Always reported, so the UI knows
    /// from when on the composer holds the truth.
    Restored { view: Arc<str>, draft: Option<RestoredDraft> },
}

#[derive(Debug)]
pub struct RestoredDraft {
    pub text: String,
    pub html: Option<String>,
    pub mode: RestoredMode,
}

/// [`DraftMode`] with the message it is about.
#[derive(Debug)]
pub enum RestoredMode {
    New,
    Reply(Arc<TimelineRow>),
    Edit(Arc<TimelineRow>),
}

/// A room, or one of its threads by root event.
type Key = (OwnedRoomId, Option<OwnedEventId>);

/// The session's drafts on their way to the store.
#[derive(Default)]
pub(crate) struct Drafts {
    /// The newest draft of each key that isn't written yet. An entry has a writer running.
    unwritten: Mutex<HashMap<Key, Option<Draft>>>,
}

impl Drafts {
    fn unwritten(&self) -> MutexGuard<'_, HashMap<Key, Option<Draft>>> {
        self.unwritten.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(ctx: Arc<Ctx>, timeline: Arc<Timeline>, request: DraftRequest) {
    let DraftRequest::Save { view, draft } = request;
    let Some(key) = key(&timeline, &view) else {
        return warn!("dropping a draft for {view}, which isn't open");
    };
    let room = timeline.room().clone();
    if ctx.drafts.unwritten().insert(key.clone(), draft).is_none() {
        let tasks = ctx.tasks();
        tasks.spawn_to_end(async move { write(&ctx, &room, key).await });
    }
}

/// The key of `view` if `timeline` is its timeline.
fn key(timeline: &Timeline, view: &str) -> Option<Key> {
    let room = timeline.room().room_id();
    match timeline.is_threaded() {
        true => EventId::parse(view).ok().map(|root| (room.to_owned(), Some(root))),
        false => (room == view).then(|| (room.to_owned(), None)),
    }
}

/// Writes `key`'s newest draft until none is newer than the one in the store.
async fn write(ctx: &Ctx, room: &Room, key: Key) {
    let tasks = ctx.tasks();
    loop {
        tokio::select! {
            () = tokio::time::sleep(WRITE_EVERY) => {}
            () = tasks.ended() => {}
        }
        let Some(draft) = ctx.drafts.unwritten().get(&key).cloned() else { return };
        let thread = key.1.as_deref();
        let result = match draft.clone().and_then(into_sdk) {
            Some(draft) => room.save_composer_draft(draft, thread).await,
            None => room.clear_composer_draft(thread).await,
        };
        if let Err(err) = result {
            warn!("couldn't save a draft: {err}");
        }
        let mut unwritten = ctx.drafts.unwritten();
        if unwritten.get(&key) == Some(&draft) {
            unwritten.remove(&key);
            return;
        }
    }
}

fn into_sdk(draft: Draft) -> Option<ComposerDraft> {
    let draft_type = match draft.mode {
        DraftMode::New => ComposerDraftType::NewMessage,
        DraftMode::Reply(event) => ComposerDraftType::Reply { event_id: EventId::parse(&*event).ok()? },
        DraftMode::Edit(event) => ComposerDraftType::Edit { event_id: EventId::parse(&*event).ok()? },
    };
    Some(ComposerDraft { plain_text: draft.text, html_text: draft.html, draft_type, attachments: Vec::new() })
}

async fn load(ctx: &Ctx, room: &Room, key: &Key) -> Option<Draft> {
    if let Some(draft) = ctx.drafts.unwritten().get(key) {
        return draft.clone();
    }
    let draft = match room.load_composer_draft(key.1.as_deref()).await {
        Ok(draft) => draft?,
        Err(err) => {
            warn!("couldn't load a draft: {err}");
            return None;
        }
    };
    let mode = match draft.draft_type {
        ComposerDraftType::NewMessage => DraftMode::New,
        ComposerDraftType::Reply { event_id } => DraftMode::Reply(event_id.as_str().into()),
        ComposerDraftType::Edit { event_id } => DraftMode::Edit(event_id.as_str().into()),
    };
    Some(Draft { text: draft.plain_text, html: draft.html_text, mode })
}

/// Reports the stored draft of `view`, whose timeline just opened.
pub(crate) fn restore(ctx: Arc<Ctx>, timeline: Arc<Timeline>, view: Arc<str>) {
    let tasks = ctx.tasks();
    tasks.spawn(async move {
        let draft = match key(&timeline, &view) {
            Some(key) => load(&ctx, timeline.room(), &key).await,
            None => None,
        };
        let draft = match draft {
            Some(Draft { text, html, mode }) => match mode {
                DraftMode::New => Some(RestoredDraft { text, html, mode: RestoredMode::New }),
                // Without the message it answers, a reply is still worth sending.
                DraftMode::Reply(event) => {
                    let mode = find(&timeline, &event).await.map_or(RestoredMode::New, RestoredMode::Reply);
                    Some(RestoredDraft { text, html, mode })
                }
                // An edit isn't: it would repeat the whole message.
                DraftMode::Edit(event) => {
                    find(&timeline, &event).await.map(|row| RestoredDraft { text, html, mode: RestoredMode::Edit(row) })
                }
            },
            None => None,
        };
        ctx.emit(Event::Draft(DraftUpdate::Restored { view, draft }));
    });
}

/// The row of `event`, which may be older than what the timeline has loaded.
async fn find(timeline: &Timeline, event: &str) -> Option<Arc<TimelineRow>> {
    let id = EventId::parse(event).ok()?;
    let own = timeline.room().own_user_id();
    if let Some(item) = timeline.item_by_event_id(&id).await {
        let can_redact = can_redact_others(timeline.room(), &own.to_owned()).await;
        return Some(Arc::new(TimelineRow::Event(Box::new(event_row(event, &item, own, can_redact)))));
    }
    let event = match timeline.room().load_or_fetch_event(&id, None).await {
        Ok(event) => event,
        Err(err) => {
            warn!("couldn't load the message a draft is about: {err}");
            return None;
        }
    };
    let embedded = timeline.make_replied_to(event).await.ok().flatten()?;
    Some(Arc::new(TimelineRow::Event(Box::new(embedded_row(&id, embedded, own.as_str())))))
}

fn embedded_row(id: &EventId, event: EmbeddedEvent, own: &str) -> EventRow {
    let own = event.sender == own;
    EventRow {
        id: id.as_str().into(),
        item: ItemKey(event.identifier),
        event_id: Some(id.as_str().into()),
        sender: event.sender.as_str().into(),
        sender_name: profile_name(&event.sender_profile, &event.sender),
        sender_avatar: profile_avatar(&event.sender_profile),
        own,
        ts: event.timestamp.0.into(),
        content: convert_content(&event.content, &event.sender, &event.sender_profile),
        reply: None,
        thread: None,
        reactions: Box::default(),
        receipts: Arc::new([]),
        edited: false,
        send: SendState::Remote,
        shield: Shield::None,
        editable: own,
        can_reply: true,
    }
}

/// Reports which joined rooms have a draft, for the room list.
pub(crate) async fn announce(ctx: Arc<Ctx>, client: Client) {
    let mut stored = Vec::new();
    for room in client.rooms() {
        if room.state() != RoomState::Joined {
            continue;
        }
        if let Some(draft) = load(&ctx, &room, &(room.room_id().to_owned(), None)).await
            && !draft.text.trim().is_empty()
        {
            stored.push((Arc::from(room.room_id().as_str()), draft.text));
        }
    }
    ctx.emit(Event::Draft(DraftUpdate::Stored(stored.into())));
}
