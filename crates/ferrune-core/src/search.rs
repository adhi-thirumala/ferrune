//! Message search in one room or everywhere.
//!
//! Two sources answer a search, as in Element. Encrypted rooms are searched in an index on this
//! device, because the server can't read them; [`crawler`] fills it with their history. The
//! server searches unencrypted rooms, whose whole history it has. It is told only the search
//! and which unencrypted rooms to look in. The index also has what this device has loaded of
//! those, which stands in only when the server can't be reached or doesn't search: it may not
//! know yet of messages deleted while Ferrune was closed. Results of both are merged newest
//! first, each message once.

mod crawler;
mod words;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ops::Range,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{Stream, StreamExt, TryStreamExt, stream};
use matrix_sdk::{
    Client, EncryptionState, Room, RoomState,
    config::RequestConfig,
    deserialized_responses::TimelineEvent,
    event_handler::EventHandlerDropGuard,
    ruma::{
        MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, OwnedUserId, UserId,
        api::client::search::search_events::v3::{Categories, Criteria, OrderBy, Request, SearchKeys},
        events::{
            AnySyncMessageLikeEvent, AnySyncTimelineEvent,
            poll::unstable_start::UnstablePollStartEventContent,
            relation::RelationType,
            room::{
                message::{MessageType, OriginalSyncRoomMessageEvent, Relation, RoomMessageEventContent},
                redaction::SyncRoomRedactionEvent,
            },
        },
        html::{HtmlSanitizerMode, RemoveReplyFallback},
        uint,
    },
    search_index::SearchIndexStoreKind,
};
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};

use crate::{
    Event,
    convert::{message_content, room_name},
    engine::{Ctx, Task, room_id},
    vm::{Content, MediaRef},
};
use crawler::Crawler;
use words::Words;

/// Results per page, enough to fill a tall window.
const PAGE: usize = 40;
/// Results loaded at once: those not stored on this device come from the server.
const LOADS: usize = 8;
/// How long typing must pause before a search starts, as in Element.
const TYPING_PAUSE: Duration = Duration::from_millis(300);

/// How long the server may take to answer.
const SERVER_TIMEOUT: Duration = Duration::from_secs(20);

/// Requests are tried once: results this device has shouldn't wait for a server that is failing
/// or out of reach.
fn once() -> RequestConfig {
    RequestConfig::new().disable_retry().timeout(SERVER_TIMEOUT)
}

/// A search, which also names it in the answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchQuery {
    /// Every joined room if `None`.
    pub room: Option<Arc<str>>,
    pub text: Arc<str>,
}

/// What the UI asks for.
#[derive(Debug)]
pub enum SearchRequest {
    /// Start this search in place of the previous one, once no other follows for a moment.
    Start(SearchQuery),
    /// Load the running search's next page.
    More,
    /// Forget the running search.
    Stop,
}

/// What the engine answers.
#[derive(Debug)]
pub enum SearchUpdate {
    /// Results of `query`, newest first. Once `more` is false, pages still arrive as history
    /// gets indexed.
    Page {
        query: SearchQuery,
        /// These add to the results already sent; otherwise the search just started.
        append: bool,
        hits: Vec<SearchHit>,
        more: bool,
        /// Why unencrypted rooms may be missing results.
        server_error: Option<Arc<str>>,
    },
    Failed { query: SearchQuery, error: String },
    /// A result's message was edited, or deleted if `None`.
    Changed { event: Arc<str>, text: Option<Highlighted> },
    /// Which rooms' history is still being indexed.
    Indexing(Indexing),
}

/// Part of a message with the words that matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Highlighted {
    pub text: Arc<str>,
    /// UTF-8 byte ranges of `text`, in order.
    pub matches: Box<[Range<u32>]>,
}

/// One message a search found.
#[derive(Clone, Debug)]
pub struct SearchHit {
    pub room: Arc<str>,
    pub room_name: Arc<str>,
    pub room_avatar: Option<MediaRef>,
    pub event: Arc<str>,
    pub sender: Arc<str>,
    pub sender_name: Arc<str>,
    pub sender_avatar: Option<MediaRef>,
    pub ts: i64,
    pub text: Highlighted,
}

/// The progress of indexing encrypted rooms.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Indexing {
    /// Rooms whose older messages may be missing from results.
    pub rooms: Arc<[Arc<str>]>,
    /// All indexed rooms.
    pub total: u32,
}

/// Where the index of the account whose stores are in `store` is kept, encrypted like them.
///
/// The SDK names each room's index folder after the room ID, whose colon Windows doesn't allow
/// in file names, so there the index stays in memory.
pub(crate) fn index_store(store: &Path, passphrase: &str) -> SearchIndexStoreKind {
    if cfg!(windows) {
        SearchIndexStoreKind::InMemory
    } else {
        SearchIndexStoreKind::EncryptedDirectory(store.join("search"), passphrase.to_owned())
    }
}

/// What the running search has answered with, to keep it current.
#[derive(Default)]
struct Shown {
    text: Arc<str>,
    /// Who sent each result.
    senders: HashMap<OwnedEventId, OwnedUserId>,
}

pub(crate) struct Search {
    ctx: Arc<Ctx>,
    client: Client,
    /// The running search, what for and where to ask it for more.
    current: Option<(Task, SearchQuery, mpsc::UnboundedSender<()>)>,
    shown: Arc<Mutex<Shown>>,
    /// Tells the crawler which room is being searched.
    wanted: watch::Sender<Option<OwnedRoomId>>,
    grown: watch::Receiver<u64>,
    _crawler: Task,
    _handlers: [EventHandlerDropGuard; 2],
}

impl Search {
    /// Must be called before sync starts, whose first updates tell the crawler what it missed.
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let (wanted, wanted_rx) = watch::channel(None);
        let (grown_tx, grown) = watch::channel(0);
        let updates = client.subscribe_to_all_room_updates();
        let crawler = Crawler::new(ctx.clone(), client.clone(), wanted_rx, grown_tx).run(updates);
        let shown = Arc::<Mutex<Shown>>::default();
        Self {
            _crawler: ctx.tasks().task(crawler),
            _handlers: watch_shown(&ctx, &client, &shown),
            ctx,
            client,
            current: None,
            shown,
            wanted,
            grown,
        }
    }

    /// Runs the search again: a room without a name is called after who is in it.
    pub fn language_changed(&mut self) {
        if let Some((_, query, _)) = &self.current {
            self.handle(SearchRequest::Start(query.clone()));
        }
    }

    pub fn handle(&mut self, request: SearchRequest) {
        match request {
            SearchRequest::Start(query) => {
                self.wanted.send_replace(query.room.as_deref().map(room_id));
                *self.shown.lock().expect("not poisoned") = Shown { text: query.text.clone(), ..Shown::default() };
                let (more, more_rx) = mpsc::unbounded_channel();
                let run = run(self.ctx.clone(), self.client.clone(), query.clone(), self.shown.clone(), more_rx, self.grown.clone());
                self.current = Some((self.ctx.tasks().task(run), query, more));
            }
            SearchRequest::More => {
                if let Some((.., more)) = &self.current {
                    more.send(()).ok();
                }
            }
            SearchRequest::Stop => {
                self.wanted.send_replace(None);
                self.current = None;
                *self.shown.lock().expect("not poisoned") = Shown::default();
            }
        }
    }
}

/// Keeps results in step with their messages: deleted ones go, edited ones show their new text.
fn watch_shown(ctx: &Arc<Ctx>, client: &Client, shown: &Arc<Mutex<Shown>>) -> [EventHandlerDropGuard; 2] {
    let changed = |event: OwnedEventId, text| Event::Search(SearchUpdate::Changed { event: event.as_str().into(), text });
    let deleted = client.add_event_handler({
        let (ctx, shown) = (ctx.clone(), shown.clone());
        move |event: SyncRoomRedactionEvent, room: Room| async move {
            let rules = room.clone_info().room_version_rules_or_default().redaction;
            let Some(event) = event.redacts(&rules) else { return };
            if shown.lock().expect("not poisoned").senders.remove(event).is_some() {
                ctx.emit(changed(event.to_owned(), None));
            }
        }
    });
    let edited = client.add_event_handler({
        let (ctx, shown) = (ctx.clone(), shown.clone());
        move |event: OriginalSyncRoomMessageEvent| async move {
            let Some(Relation::Replacement(edit)) = event.content.relates_to else { return };
            let typed = {
                let shown = shown.lock().expect("not poisoned");
                // Only the sender can edit a message.
                if shown.senders.get(&edit.event_id) != Some(&event.sender) {
                    return;
                }
                shown.text.clone()
            };
            let text = message_text(edit.new_content.into());
            ctx.emit(changed(edit.event_id, Some(Words::parse(&typed).excerpt(&text))));
        }
    });
    [client.event_handler_drop_guard(deleted), client.event_handler_drop_guard(edited)]
}

async fn run(
    ctx: Arc<Ctx>,
    client: Client,
    query: SearchQuery,
    shown: Arc<Mutex<Shown>>,
    mut more: mpsc::UnboundedReceiver<()>,
    mut grown: watch::Receiver<u64>,
) {
    tokio::time::sleep(TYPING_PAUSE).await;
    let mut results = Results::open(&client, &query).await;
    let mut first = true;
    loop {
        grown.mark_unchanged();
        let hits = match results.page().await {
            Ok(hits) => hits,
            Err(error) => {
                warn!("search failed: {error}");
                return ctx.emit(Event::Search(SearchUpdate::Failed { query, error }));
            }
        };
        let complete = hits.len() < PAGE;
        if first || !complete || !hits.is_empty() || results.asked_for_more {
            let senders = hits.iter().filter_map(|hit| Some((hit.event.parse().ok()?, hit.sender.parse().ok()?)));
            shown.lock().expect("not poisoned").senders.extend(senders);
            ctx.emit(Event::Search(SearchUpdate::Page {
                query: query.clone(),
                append: !first,
                hits,
                more: !complete,
                server_error: results.server_error.clone(),
            }));
        }
        first = false;
        results.asked_for_more = !complete;
        let go_on = if complete {
            // The index is searched again, for what the crawler adds to it.
            results.reopen_index(&client);
            grown.changed().await.is_ok()
        } else {
            more.recv().await.is_some()
        };
        if !go_on {
            break;
        }
    }
}

/// A message that matched, before it is loaded.
struct Candidate {
    room: Room,
    event: OwnedEventId,
    ts: MilliSecondsSinceUnixEpoch,
    /// What the server sent along.
    loaded: Option<TimelineEvent>,
}

type IndexPages = Pin<Box<dyn Stream<Item = Result<Vec<Candidate>, String>> + Send>>;

/// The merged results of one search.
struct Results {
    query: SearchQuery,
    words: Words,
    index: IndexPages,
    from_index: VecDeque<Candidate>,
    /// The rooms the server searches.
    on_server: HashSet<OwnedRoomId>,
    /// `None` once the server has no more.
    server: Option<ServerSearch>,
    from_server: VecDeque<Candidate>,
    server_error: Option<Arc<str>>,
    /// Matched and shown events, by the IDs of both an edit and what it edits.
    seen: HashSet<OwnedEventId>,
    /// The UI is waiting for a page, even an empty one.
    asked_for_more: bool,
}

/// The rest of a search in the server's unencrypted rooms.
struct ServerSearch {
    client: Client,
    criteria: Criteria,
    next: Option<String>,
}

impl Results {
    async fn open(client: &Client, query: &SearchQuery) -> Self {
        let words = Words::parse(&query.text);
        let on_server = match &query.room {
            Some(room) => match client.get_room(&room_id(room)) {
                // Only a room known not to be encrypted: a search of any other must not leave
                // this device.
                Some(room) => match tokio::time::timeout(SERVER_TIMEOUT, room.latest_encryption_state()).await {
                    Ok(Ok(EncryptionState::NotEncrypted)) => HashSet::from([room.room_id().to_owned()]),
                    _ => HashSet::new(),
                },
                None => HashSet::new(),
            },
            None => client
                .joined_rooms()
                .iter()
                .filter(|room| !room.is_space() && room.encryption_state() == EncryptionState::NotEncrypted)
                .map(|room| room.room_id().to_owned())
                .collect(),
        };
        let server = (!on_server.is_empty() && !words.is_empty()).then(|| {
            let mut criteria = Criteria::new(query.text.trim().to_owned());
            criteria.keys = Some(vec![SearchKeys::ContentBody]);
            criteria.order_by = Some(OrderBy::Recent);
            criteria.filter.rooms = Some(on_server.iter().cloned().collect());
            criteria.filter.limit = Some(uint!(40));
            criteria.event_context.before_limit = uint!(0);
            criteria.event_context.after_limit = uint!(0);
            ServerSearch { client: client.clone(), criteria, next: None }
        });
        let index = search_index(client, query, &words);
        Self {
            query: query.clone(),
            words,
            index,
            from_index: VecDeque::new(),
            on_server,
            server,
            from_server: VecDeque::new(),
            server_error: None,
            seen: HashSet::new(),
            asked_for_more: false,
        }
    }

    fn reopen_index(&mut self, client: &Client) {
        self.index = search_index(client, &self.query, &self.words);
    }

    /// The next results; fewer than [`PAGE`] once there are no more.
    async fn page(&mut self) -> Result<Vec<SearchHit>, String> {
        let mut hits = Vec::new();
        while hits.len() < PAGE {
            let mut found = Vec::new();
            while found.len() < PAGE - hits.len() {
                let Some(candidate) = self.next().await? else { break };
                if self.seen.insert(candidate.event.clone()) {
                    found.push(candidate);
                }
            }
            if found.is_empty() {
                break;
            }
            let words = &self.words;
            let loaded: Vec<_> = stream::iter(found).map(|candidate| load(candidate, words)).buffered(LOADS).collect().await;
            for (hit, edited) in loaded.into_iter().flatten() {
                // The edited message may have matched itself.
                if edited.is_none_or(|message| self.seen.insert(message)) {
                    hits.push(hit);
                }
            }
        }
        Ok(hits)
    }

    /// The newest match left.
    async fn next(&mut self) -> Result<Option<Candidate>, String> {
        while self.from_server.is_empty()
            && let Some(server) = &mut self.server
        {
            match server.page().await {
                Ok((page, matched)) => {
                    if server.next.is_none() {
                        self.server = None;
                    }
                    self.words.also(&matched);
                    self.from_server.extend(page);
                }
                Err(err) => {
                    warn!("the server couldn't search: {err}");
                    self.server_error = Some(err.to_string().into());
                    self.server = None;
                }
            }
        }
        loop {
            match self.from_index.front() {
                Some(local) if self.server_error.is_none() && self.on_server.contains(local.room.room_id()) => {
                    self.from_index.pop_front();
                }
                Some(_) => break,
                None => match self.index.try_next().await? {
                    Some(page) => self.from_index.extend(page),
                    None => break,
                },
            }
        }
        let from_server = match (self.from_index.front(), self.from_server.front()) {
            (Some(local), Some(remote)) => remote.ts > local.ts,
            (local, _) => local.is_none(),
        };
        Ok(if from_server { self.from_server.pop_front() } else { self.from_index.pop_front() })
    }
}

/// Every match in the index, newest first.
fn search_index(client: &Client, query: &SearchQuery, words: &Words) -> IndexPages {
    if words.is_empty() {
        return Box::pin(stream::empty());
    }
    let text = words.index_query().to_owned();
    let candidate = |room: Room, event, ts| Candidate { room, event, ts, loaded: None };
    match &query.room {
        Some(room) => {
            let Some(room) = client.get_room(&room_id(room)) else { return Box::pin(stream::empty()) };
            Box::pin(room.search_messages(text).map_err(|err| err.to_string()).map_ok(move |page| {
                page.events.into_iter().map(|(ts, event)| candidate(room.clone(), event, ts)).collect()
            }))
        }
        None => {
            let client = client.clone();
            Box::pin(client.search_messages(text).build().map_err(|err| err.to_string()).map_ok(move |page| {
                page.into_iter()
                    .filter_map(|(room, ts, event)| Some(candidate(client.get_room(&room)?, event, ts)))
                    .collect()
            }))
        }
    }
}

impl ServerSearch {
    /// The next page of matches and the words the server matched.
    async fn page(&mut self) -> matrix_sdk::HttpResult<(Vec<Candidate>, Vec<String>)> {
        let mut categories = Categories::new();
        categories.room_events = Some(self.criteria.clone());
        let mut request = Request::new(categories);
        request.next_batch = self.next.take();
        let asked = request.next_batch.clone();
        let response = self.client.send(request).with_request_config(once()).await?.search_categories.room_events;
        // A server that repeats its token or sends nothing has no more.
        self.next = response.next_batch.filter(|next| !response.results.is_empty() && asked.as_ref() != Some(next));
        let found = response
            .results
            .into_iter()
            .filter_map(|result| {
                let raw = result.result?;
                let room = raw.get_field::<OwnedRoomId>("room_id").ok().flatten()?;
                let loaded = TimelineEvent::from_plaintext(raw.cast_unchecked());
                let event = loaded.event_id()?.to_owned();
                Some(Candidate { room: self.client.get_room(&room)?, event, ts: loaded.timestamp()?, loaded: Some(loaded) })
            })
            .collect();
        Ok((found, response.highlights))
    }
}

/// Loads a match as it reads now, with the ID of its message if it was an edit that matched.
/// `None` if the message was deleted, isn't to be shown, or no longer matches.
async fn load(candidate: Candidate, words: &Words) -> Option<(SearchHit, Option<OwnedEventId>)> {
    let Candidate { room, event: matched, loaded, .. } = candidate;
    let matched_event = match loaded {
        Some(event) => event,
        None => fetch(&room, &matched).await?,
    };
    let edited = match message(&matched_event).map(|message| message.content.relates_to) {
        Some(Some(Relation::Replacement(edit))) => Some(edit.event_id),
        _ => None,
    };
    let (event, id) = match &edited {
        Some(target) => (fetch(&room, target).await?, target.clone()),
        None => (matched_event.clone(), matched.clone()),
    };
    let sender = event.sender()?;
    let client = room.client();
    if room.state() != RoomState::Joined || client.is_user_ignored(&sender).await {
        return None;
    }
    let ts = event.timestamp()?;

    let latest = latest_edit(&room, &id, &sender, [&matched_event, &event]).await;
    let text = match latest {
        Some(content) => {
            let text = words.excerpt(&message_text(content));
            // What matched has since been edited away.
            if text.matches.is_empty() {
                return None;
            }
            text
        }
        None => words.excerpt(&event_text(&event)?),
    };
    let member = room.get_member_no_sync(&sender).await.ok().flatten();
    let hit = SearchHit {
        room: room.room_id().as_str().into(),
        room_name: room_name(&room),
        room_avatar: room.avatar_url().map(|uri| MediaRef::plain(&uri)),
        event: id.as_str().into(),
        sender: sender.as_str().into(),
        sender_name: member.as_ref().map_or(sender.localpart(), |member| member.name()).into(),
        sender_avatar: member.as_ref().and_then(|member| member.avatar_url()).map(MediaRef::plain),
        ts: ts.0.into(),
        text,
    };
    Some((hit, edited))
}

async fn fetch(room: &Room, event: &OwnedEventId) -> Option<TimelineEvent> {
    room.load_or_fetch_event(event, Some(once())).await.inspect_err(|err| debug!("couldn't load the result {event}: {err}")).ok()
}

fn message(event: &TimelineEvent) -> Option<OriginalSyncRoomMessageEvent> {
    match event.raw().deserialize().ok()? {
        AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(message)) => message.as_original().cloned(),
        _ => None,
    }
}

/// The newest content `sender` gave the message `id` by editing it, among the edits this device
/// has and those that came with `events`.
async fn latest_edit(
    room: &Room,
    id: &OwnedEventId,
    sender: &UserId,
    events: [&TimelineEvent; 2],
) -> Option<RoomMessageEventContent> {
    let mut edits: Vec<OriginalSyncRoomMessageEvent> = Vec::new();
    for message in events.into_iter().filter_map(message) {
        edits.extend(message.unsigned.relations.replace.clone().map(|edit| *edit));
        edits.push(message);
    }
    if let Some(cache) = room.client().event_cache()
        && let Ok((cache, _)) = cache.room(room.room_id()).await
        && let Ok(stored) = cache.find_event_relations(id, Some(vec![RelationType::Replacement])).await
    {
        edits.extend(stored.iter().filter_map(message));
    }
    edits
        .into_iter()
        .filter(|edit| edit.sender == sender)
        .filter_map(|edit| match edit.content.relates_to {
            Some(Relation::Replacement(replacement)) if replacement.event_id == *id => {
                Some((edit.origin_server_ts, replacement.new_content))
            }
            _ => None,
        })
        .max_by_key(|(ts, _)| *ts)
        .map(|(_, content)| content.into())
}

/// The text the index has of an event, as shown to the user. `None` if deleted or not a message.
fn event_text(event: &TimelineEvent) -> Option<String> {
    let AnySyncTimelineEvent::MessageLike(event) = event.raw().deserialize().ok()? else { return None };
    Some(match event {
        AnySyncMessageLikeEvent::RoomMessage(event) => message_text(event.as_original()?.content.clone()),
        AnySyncMessageLikeEvent::Sticker(event) => event.as_original()?.content.body.clone(),
        AnySyncMessageLikeEvent::UnstablePollStart(event) => match &event.as_original()?.content {
            UnstablePollStartEventContent::New(poll) => {
                let poll = &poll.poll_start;
                join(std::iter::once(&*poll.question.text).chain(poll.answers.iter().map(|answer| &*answer.text)))
            }
            _ => return None,
        },
        AnySyncMessageLikeEvent::PollStart(event) => {
            let poll = &event.as_original()?.content.poll;
            let answers = poll.answers.iter().filter_map(|answer| answer.text.find_plain());
            join(poll.question.text.find_plain().into_iter().chain(answers))
        }
        _ => return None,
    })
}

fn join<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    parts.collect::<Vec<_>>().join(" · ")
}

fn message_text(mut content: RoomMessageEventContent) -> String {
    content.sanitize(HtmlSanitizerMode::Compat, RemoveReplyFallback::Yes);
    if let MessageType::Location(location) = &content.msgtype {
        return location.body.clone();
    }
    match message_content(&content.msgtype) {
        Content::Text { body, .. } => body.plain(),
        Content::Image(media) | Content::Video(media) | Content::Audio(media) | Content::File(media) => match media.caption {
            Some(caption) => format!("{} · {}", media.name, caption.plain()),
            None => media.name.to_string(),
        },
        other => other.summary().to_string(),
    }
}
