//! Message actions: forward, permalink, view source, report.

use std::{sync::Arc, time::Duration};

use ferrune_l10n::tr;
use matrix_sdk::{
    Room,
    deserialized_responses::TimelineEventKind,
    ruma::{
        EventId, RoomId, UInt,
        api::client::room::get_room_event,
        events::{
            AnyMessageLikeEventContent,
            poll::unstable_start::{
                NewUnstablePollStartEventContent, UnstablePollAnswer, UnstablePollAnswers, UnstablePollStartContentBlock,
                UnstablePollStartEventContent,
            },
            room::message::RoomMessageEventContent,
        },
    },
    send_queue::{RoomSendQueueUpdate, SendQueueUpdate},
};
use matrix_sdk_ui::timeline::{MsgLikeKind, Timeline, TimelineItemContent};

use crate::{Event, engine::Ctx, vm::RoomSummary};

/// How long a forward waits for the send queue before reporting failure.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(30);

/// The original and, for encrypted events, the decrypted JSON of one event.
#[derive(Clone, Debug)]
pub struct EventSource {
    pub original: Arc<str>,
    pub decrypted: Option<Arc<str>>,
    /// Why the decrypted payload couldn't be loaded, when the event is encrypted.
    pub error: Option<String>,
}

/// What the UI asks for.
#[derive(Debug)]
pub enum ActionRequest {
    /// Rooms matching a query in the forward dialog; answered with [`ActionUpdate::Rooms`].
    SearchRooms(String),
    /// A matrix.to permalink to the event; answered with [`ActionUpdate::Permalink`].
    Permalink { event_id: Arc<str> },
    /// The event's source JSON; answered with [`ActionUpdate::Source`].
    Source { event_id: Arc<str> },
    /// Forward the event's content to another room; answered with [`ActionUpdate::Forwarded`].
    Forward { event_id: Arc<str>, target: Arc<str> },
    /// Report the event to the homeserver; answered with [`ActionUpdate::Reported`].
    Report { event_id: Arc<str>, reason: String },
    /// Report the open room to the homeserver; answered with [`ActionUpdate::RoomReported`].
    ReportRoom { reason: String },
}

/// What the engine answers.
#[derive(Debug)]
pub enum ActionUpdate {
    Rooms { query: String, rooms: Box<[Arc<RoomSummary>]> },
    Permalink { event_id: Arc<str>, result: Result<Arc<str>, String> },
    Source { event_id: Arc<str>, room_id: Arc<str>, result: Result<EventSource, String> },
    Forwarded { event_id: Arc<str>, target: Arc<str>, result: Result<(), String> },
    Reported { event_id: Arc<str>, result: Result<(), String> },
    RoomReported { room: Arc<str>, result: Result<(), String> },
}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(ctx: Arc<Ctx>, timeline: Arc<Timeline>, request: ActionRequest) {
    let room = timeline.room().clone();
    match request {
        ActionRequest::SearchRooms(query) => {
            let client = room.client();
            ctx.tasks().spawn(async move {
                let rooms = crate::rooms::search_all(&client, &query).await;
                ctx.emit(Event::MessageAction(ActionUpdate::Rooms { query, rooms }));
            });
        }
        ActionRequest::Permalink { event_id } => {
            ctx.tasks().spawn(async move {
                let result = async {
                    let id = EventId::parse(&*event_id).map_err(|err| tr!("{event} isn't an event ID: {reason}", event = event_id, reason = err))?;
                    let link = room.matrix_to_event_permalink(id).await.map_err(|err| err.to_string())?;
                    Ok::<Arc<str>, String>(Arc::from(link.to_string()))
                }
                .await;
                ctx.emit(Event::MessageAction(ActionUpdate::Permalink { event_id, result }));
            });
        }
        ActionRequest::Source { event_id } => {
            ctx.tasks().spawn(async move {
                let room_id: Arc<str> = Arc::from(room.room_id().as_str());
                let result = match EventId::parse(&*event_id) {
                    Ok(id) => source(&room, &timeline, &id).await,
                    Err(err) => Err(tr!("{event} isn't an event ID: {reason}", event = event_id, reason = err)),
                };
                ctx.emit(Event::MessageAction(ActionUpdate::Source { event_id, room_id, result }));
            });
        }
        ActionRequest::Forward { event_id, target } => {
            ctx.tasks().spawn(async move {
                let result = async {
                    let id = EventId::parse(&*event_id).map_err(|err| tr!("{event} isn't an event ID: {reason}", event = event_id, reason = err))?;
                    let target_id =
                        RoomId::parse(&*target).map_err(|err| tr!("{room} isn't a room ID: {reason}", room = target, reason = err))?;
                    let target_room =
                        room.client().get_room(&target_id).ok_or_else(|| tr!("You're not in that room").to_owned())?;
                    let content = forwardable(&room, &timeline, &id).await?;
                    send_forward(&target_room, content).await
                }
                .await;
                ctx.emit(Event::MessageAction(ActionUpdate::Forwarded { event_id, target, result }));
            });
        }
        ActionRequest::Report { event_id, reason } => {
            ctx.tasks().spawn(async move {
                let result = async {
                    let id = EventId::parse(&*event_id).map_err(|err| tr!("{event} isn't an event ID: {reason}", event = event_id, reason = err))?;
                    let reason = reason.trim();
                    let reason = (!reason.is_empty()).then(|| reason.to_owned());
                    room.report_content(id, reason).await.map(drop).map_err(|err| err.to_string())
                }
                .await;
                ctx.emit(Event::MessageAction(ActionUpdate::Reported { event_id, result }));
            });
        }
        ActionRequest::ReportRoom { reason } => {
            ctx.tasks().spawn(async move {
                let id: Arc<str> = Arc::from(room.room_id().as_str());
                let result = room.report_room(reason.trim().to_owned()).await.map(drop).map_err(|err| err.to_string());
                ctx.emit(Event::MessageAction(ActionUpdate::RoomReported { room: id, result }));
            });
        }
    }
}

/// The event's raw JSON as received and, when encrypted, the decrypted event JSON.
async fn source(room: &Room, timeline: &Timeline, id: &EventId) -> Result<EventSource, String> {
    // Ask the server for the event as stored: in an encrypted room that is the ciphertext, while
    // the timeline item's raw copy may already be decrypted.
    let request = get_room_event::v3::Request::new(room.room_id().to_owned(), id.to_owned());
    let fetched = room.client().send(request).await.ok().map(|response| response.event);
    let item = timeline.item_by_event_id(id).await;
    let raw = fetched.as_ref().map(|event| event.cast_ref())
        .or_else(|| item.as_ref().and_then(|item| item.original_json()))
        .ok_or_else(|| tr!("Couldn't load the event").to_owned())?;
    let encrypted = item.as_ref().is_some_and(|item| item.encryption_info().is_some())
        || raw.get_field::<&str>("type").ok().flatten() == Some("m.room.encrypted");
    let original = pretty(raw.json().get());
    let (decrypted, error) = if encrypted {
        match room.event(id, None).await {
            Ok(event) => match event.kind {
                TimelineEventKind::Decrypted(decrypted) => (Some(pretty(decrypted.event.json().get())), None),
                _ => (None, Some(tr!("This device couldn't decrypt the message.").to_owned())),
            },
            Err(err) => (None, Some(err.to_string())),
        }
    } else {
        (None, None)
    };
    Ok(EventSource { original, decrypted, error })
}

/// Pretty-prints JSON, keeping the text as-is if it doesn't parse.
fn pretty(raw: &str) -> Arc<str> {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|value| serde_json::to_string_pretty(&value).ok())
        .map_or_else(|| Arc::from(raw), Arc::from)
}

/// The content to forward: the latest edited content without relations or mentions.
async fn forwardable(room: &Room, timeline: &Timeline, id: &EventId) -> Result<AnyMessageLikeEventContent, String> {
    let content = match timeline.item_by_event_id(id).await {
        Some(item) => item.content().clone(),
        None => {
            let event = room.event(id, None).await.map_err(|err| err.to_string())?;
            TimelineItemContent::from_event(room, event)
                .await
                .ok_or_else(|| tr!("This message can't be forwarded").to_owned())?
        }
    };
    forward_content(&content).ok_or_else(|| tr!("This message can't be forwarded").to_owned())
}

fn forward_content(content: &TimelineItemContent) -> Option<AnyMessageLikeEventContent> {
    let TimelineItemContent::MsgLike(msglike) = content else { return None };
    match &msglike.kind {
        MsgLikeKind::Message(message) => {
            // `RoomMessageEventContent::new` carries only the msgtype, so reply, thread, edit
            // and `m.mentions` are all dropped.
            Some(AnyMessageLikeEventContent::RoomMessage(RoomMessageEventContent::new(message.msgtype().clone())))
        }
        MsgLikeKind::Sticker(sticker) => {
            let mut content = sticker.content().clone();
            content.relates_to = None;
            Some(AnyMessageLikeEventContent::Sticker(content))
        }
        MsgLikeKind::Poll(poll) => {
            let results = poll.results();
            let answers = results
                .answers
                .iter()
                .map(|answer| UnstablePollAnswer::new(answer.id.clone(), answer.text.clone()))
                .collect::<Vec<_>>();
            let answers = UnstablePollAnswers::try_from(answers).ok()?;
            let mut block = UnstablePollStartContentBlock::new(results.question, answers);
            block.kind = results.kind;
            block.max_selections = UInt::new_saturating(results.max_selections);
            let start = match poll.fallback_text() {
                Some(text) => NewUnstablePollStartEventContent::plain_text(text, block),
                None => NewUnstablePollStartEventContent::new(block),
            };
            Some(AnyMessageLikeEventContent::UnstablePollStart(UnstablePollStartEventContent::New(start)))
        }
        MsgLikeKind::Redacted | MsgLikeKind::UnableToDecrypt(_) | MsgLikeKind::Other(_) | MsgLikeKind::LiveLocation(_) => {
            None
        }
    }
}

/// Queues `content` in `room` and waits until the send queue reports it sent or failed.
async fn send_forward(room: &Room, content: AnyMessageLikeEventContent) -> Result<(), String> {
    let mut updates = room.client().send_queue().subscribe();
    let handle = room.send_queue().send(content).await.map_err(|err| err.to_string())?;
    let transaction = handle.transaction_id().to_owned();
    let room_id = room.room_id().to_owned();
    let wait = async {
        loop {
            match updates.recv().await {
                Ok(SendQueueUpdate { room_id: id, update }) if id == room_id => match update {
                    RoomSendQueueUpdate::SentEvent { transaction_id, .. } if transaction_id == transaction => {
                        return Ok(());
                    }
                    RoomSendQueueUpdate::SendError { transaction_id, error, .. } if transaction_id == transaction => {
                        return Err(error.to_string());
                    }
                    _ => {}
                },
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    return Err(tr!("the send queue stopped").to_owned());
                }
            }
        }
    };
    tokio::time::timeout(FORWARD_TIMEOUT, wait).await.map_err(|_| tr!("Sending timed out").to_owned())?
}

#[tokio::test]
async fn view_source_keeps_ciphertext_and_explains_missing_keys() {
    use matrix_sdk_ui::timeline::RoomExt;
    use ruma::event_id;
    use serde_json::json;
    use wiremock::{Mock, ResponseTemplate, matchers::path_regex};

    let (server, room) = crate::engine::test_room(Vec::new()).await;
    let timeline = room.timeline().await.unwrap();
    let id = event_id!("$secret");
    let encrypted = json!({
        "type": "m.room.encrypted", "sender": "@bob:x", "event_id": id, "room_id": room.room_id(), "origin_server_ts": 1,
        "content": {"algorithm": "m.megolm.v1.aes-sha2", "ciphertext": "ciphertext", "session_id": "missing",
                    "sender_key": "unknown", "device_id": "OTHER"}
    });
    Mock::given(path_regex(".*/event/.*")).respond_with(ResponseTemplate::new(200).set_body_json(&encrypted)).mount(&server).await;
    let source = source(&room, &timeline, id).await.unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&source.original).unwrap(), encrypted);
    assert!(source.decrypted.is_none());
    assert_eq!(source.error.as_deref(), Some("This device couldn't decrypt the message."));
}
