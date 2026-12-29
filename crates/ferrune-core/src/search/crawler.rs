//! Fills the search index with the history of encrypted rooms, which only this device can read.
//!
//! The SDK indexes what sync and the timeline load. This reads the rest: each room's history
//! backwards from its live end, and later whatever sync skipped while Ferrune was closed. Rooms
//! take turns, one request at a time with a pause between, so it stays out of the way. Where
//! each room got to is saved with the account, so a restart carries on from there.
//!
//! Pages come from `/messages` and go into the event store and the index directly, not through
//! the room's event cache, which would grow the open timeline and memory with every page.

use std::{
    collections::{HashMap, VecDeque},
    error::Error,
    sync::Arc,
    time::Duration,
};

use futures_util::StreamExt;
use matrix_sdk::{
    Client, Room, RoomState,
    deserialized_responses::TimelineEvent,
    encryption::backups::BackupState,
    event_cache::RoomEventCache,
    room::MessagesOptions,
    ruma::{OwnedEventId, OwnedRoomId, events::relation::RelationType, uint},
    sync::{JoinedRoomUpdate, RoomUpdates},
};
use matrix_sdk_base::{
    apply_redaction, cross_process_lock::MappedCrossProcessLockState, serde_helpers::extract_redaction_target,
    event_cache::store::extract_event_relation,
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{broadcast, watch},
    time::Instant,
};
use tracing::{debug, warn};

use super::{Indexing, SearchUpdate};
use crate::{Event, engine::Ctx};

/// Between pages, so reading history doesn't compete with the user.
const PAUSE: Duration = Duration::from_secs(1);
/// Between pages of the room the user is searching.
const PAUSE_WANTED: Duration = Duration::from_millis(100);
/// After a failed page, offline say.
const RETRY: Duration = Duration::from_secs(30);

/// How long one page may take.
const PAGE_TIMEOUT: Duration = Duration::from_secs(60);

/// The index can't be kept on disk on Windows (see [`super::index_store`]), so each start
/// builds it again from the event store.
const REBUILD: bool = cfg!(windows);

type Result<T, E = Box<dyn Error + Send + Sync>> = std::result::Result<T, E>;

/// A stretch of a room's history still to be read, newest event first.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Gap {
    /// The next page's token; the live end of the room if `None`.
    from: Option<String>,
    /// The newest event already indexed when the gap opened; the start of the room if `None`.
    until: Option<OwnedEventId>,
}

/// How far a room has been indexed, saved in the state store.
#[derive(Debug, Default, Deserialize, Serialize)]
struct Progress {
    /// Oldest first.
    gaps: Vec<Gap>,
    /// The newest event sync brought, where the next gap would end.
    newest: Option<OwnedEventId>,
    /// Some messages couldn't be decrypted while this device had no access to the key backup.
    missing_keys: bool,
}

pub(super) struct Crawler {
    ctx: Arc<Ctx>,
    client: Client,
    rooms: HashMap<OwnedRoomId, Progress>,
    /// Rooms with gaps, in the order they take turns.
    queue: VecDeque<OwnedRoomId>,
    /// The room the user is searching, read before all others.
    wanted: watch::Receiver<Option<OwnedRoomId>>,
    /// Counts the pages that added to the index.
    grown: watch::Sender<u64>,
}

fn key(room: &OwnedRoomId) -> Vec<u8> {
    format!("ferrune.search.{room}").into_bytes()
}

/// Rooms the server can't search for us. Spaces have no messages.
fn needs_index(room: &Room) -> bool {
    room.state() == RoomState::Joined && !room.is_space() && room.encryption_state().is_encrypted()
}

/// Whether the index takes text from events of this type, or, for redactions, removes it.
fn is_indexed(event_type: &str) -> bool {
    matches!(
        event_type,
        "m.room.message" | "m.room.encrypted" | "m.room.redaction" | "m.sticker" | "m.poll.start" | "org.matrix.msc3381.poll.start"
    )
}

impl Crawler {
    pub fn new(
        ctx: Arc<Ctx>,
        client: Client,
        wanted: watch::Receiver<Option<OwnedRoomId>>,
        grown: watch::Sender<u64>,
    ) -> Self {
        Self { ctx, client, rooms: HashMap::new(), queue: VecDeque::new(), wanted, grown }
    }

    /// Runs until the session ends. `updates` must have been subscribed before sync started.
    pub async fn run(mut self, mut updates: broadcast::Receiver<RoomUpdates>) {
        let mut rooms = self.client.joined_rooms();
        rooms.sort_by_key(|room| std::cmp::Reverse(room.recency_stamp()));
        for room in rooms.iter().filter(|room| needs_index(room)) {
            self.load(room).await;
        }
        self.report();

        let backups = self.client.encryption().backups();
        let mut backup_states = Box::pin(backups.state_stream());
        if backups.state() == BackupState::Enabled {
            self.fetch_keys().await;
        }
        let mut next = Instant::now();
        loop {
            tokio::select! {
                update = updates.recv() => match update {
                    Ok(update) => self.synced(update).await,
                    Err(broadcast::error::RecvError::Lagged(_)) => self.missed_updates().await,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                // Takes every state: a branch whose pattern doesn't match sleeps until another
                // one runs, and would miss the next state.
                Some(state) = backup_states.next() => if matches!(state, Ok(BackupState::Enabled)) {
                    self.fetch_keys().await;
                },
                () = tokio::time::sleep_until(next), if !self.queue.is_empty() => {
                    next = Instant::now() + self.step().await;
                }
            }
        }
    }

    /// Starts tracking `room` from its saved progress, or from the beginning.
    async fn load(&mut self, room: &Room) {
        let id = room.room_id().to_owned();
        let saved = match self.client.state_store().get_custom_value(&key(&id)).await {
            Ok(saved) => saved.and_then(|bytes| serde_json::from_slice::<Progress>(&bytes).ok()),
            Err(err) => {
                warn!("couldn't load the search progress of {id}: {err}");
                None
            }
        };
        let saved = match saved {
            Some(saved) if REBUILD => match self.rebuild(room).await {
                Ok(true) => Some(saved),
                Ok(false) => None,
                Err(err) => {
                    warn!("couldn't rebuild the search index of {id}: {err}");
                    None
                }
            },
            saved => saved,
        };
        let progress = saved.unwrap_or_else(|| Progress { gaps: vec![Gap { from: None, until: None }], ..Progress::default() });
        if !progress.gaps.is_empty() {
            self.queue.push_back(id.clone());
        }
        self.rooms.insert(id, progress);
    }

    async fn save(&self, id: &OwnedRoomId) {
        let Some(progress) = self.rooms.get(id) else { return };
        let bytes = serde_json::to_vec(progress).expect("plain data serializes");
        if let Err(err) = self.client.state_store().set_custom_value(&key(id), bytes).await {
            warn!("couldn't save the search progress of {id}: {err}");
        }
    }

    fn report(&self) {
        let rooms = self.queue.iter().map(|id| Arc::from(id.as_str())).collect();
        let total = self.rooms.len() as u32;
        self.ctx.emit(Event::Search(SearchUpdate::Indexing(Indexing { rooms, total })));
    }

    fn enqueue(&mut self, id: OwnedRoomId) {
        if !self.queue.contains(&id) {
            self.queue.push_back(id);
        }
    }

    /// Follows the live end of every room, opening a gap where sync skipped events.
    async fn synced(&mut self, updates: RoomUpdates) {
        let (pending, total) = (self.queue.len(), self.rooms.len());
        for (id, update) in updates.joined {
            let Some(room) = self.client.get_room(&id).filter(needs_index) else { continue };
            if !self.rooms.contains_key(&id) {
                self.load(&room).await;
            }
            if self.follow(&id, &update) {
                self.save(&id).await;
            }
        }
        if (pending, total) != (self.queue.len(), self.rooms.len()) {
            self.report();
        }
    }

    /// Returns whether the room's progress changed.
    fn follow(&mut self, id: &OwnedRoomId, update: &JoinedRoomUpdate) -> bool {
        let Some(progress) = self.rooms.get_mut(id) else { return false };
        let timeline = &update.timeline;
        let Some(newest) = timeline.events.iter().rev().find_map(|event| event.event_id()) else { return false };
        // A sync that starts over repeats events we have; there's only a gap if none is known.
        let continues = match &progress.newest {
            Some(known) => timeline.events.iter().any(|event| event.event_id() == Some(known)),
            // The room's first gap starts at the live end, so it covers this update.
            None => true,
        };
        let skipped = timeline.limited && !continues;
        if skipped {
            progress.gaps.push(Gap { from: timeline.prev_batch.clone(), until: progress.newest.clone() });
        }
        progress.newest = Some(newest.to_owned());
        if skipped {
            self.enqueue(id.clone());
        }
        true
    }

    /// Updates came faster than they were followed: reads every room again from its live end
    /// down to the newest event known in it.
    async fn missed_updates(&mut self) {
        let ids: Vec<OwnedRoomId> = self.rooms.keys().cloned().collect();
        for id in ids {
            if let Some(progress) = self.rooms.get_mut(&id) {
                let until = progress.newest.clone();
                progress.gaps.push(Gap { from: None, until });
            }
            self.save(&id).await;
            self.enqueue(id);
        }
        self.report();
    }

    /// Reads one page of the next room, and returns how long to rest.
    async fn step(&mut self) -> Duration {
        let wanted = self.wanted.borrow().clone();
        let first = wanted.and_then(|wanted| self.queue.iter().position(|id| *id == wanted));
        let Some(id) = self.queue.remove(first.unwrap_or(0)) else { return PAUSE };
        let pause = if first.is_some() { PAUSE_WANTED } else { PAUSE };
        let Some(room) = self.client.get_room(&id).filter(needs_index) else {
            // Left since; joining again brings an update, which loads it anew.
            self.rooms.remove(&id);
            self.report();
            return Duration::ZERO;
        };
        match self.read_page(&room).await {
            Ok(()) => {
                self.save(&id).await;
                if self.rooms.get(&id).is_some_and(|progress| !progress.gaps.is_empty()) {
                    self.queue.push_back(id);
                } else {
                    debug!("indexed all of {id}");
                    self.report();
                }
                pause
            }
            Err(err) => {
                warn!("couldn't index more of {id}: {err}");
                self.queue.push_back(id);
                RETRY
            }
        }
    }

    /// Indexes the next page of `room`'s newest gap, closing the gap when it was the last.
    async fn read_page(&mut self, room: &Room) -> Result<()> {
        let Some(gap) = self.rooms.get(room.room_id()).and_then(|progress| progress.gaps.last()).cloned() else { return Ok(()) };
        let mut options = MessagesOptions::backward().from(gap.from.as_deref());
        options.limit = uint!(100);
        // The SDK retries without end, which would keep the other rooms waiting.
        let messages = tokio::time::timeout(PAGE_TIMEOUT, room.messages(options)).await??;

        let mut events = messages.chunk;
        let reached = gap.until.as_ref().and_then(|until| events.iter().position(|event| event.event_id() == Some(until)));
        if let Some(reached) = reached {
            events.truncate(reached);
        }
        // A server may repeat the token instead of leaving it out at the start of the room.
        let last = reached.is_some() || messages.end.is_none() || messages.end == gap.from;
        let newest = events.first().and_then(|event| event.event_id()).map(ToOwned::to_owned);
        let missing_keys = events.iter().any(|event| event.kind.is_utd())
            && self.client.encryption().backups().state() != BackupState::Enabled;
        let grew = index(&self.client, room, events).await?;

        // Only now, so a page that failed is read again.
        let Some(progress) = self.rooms.get_mut(room.room_id()) else { return Ok(()) };
        progress.missing_keys |= missing_keys;
        if gap.from.is_none() && progress.newest.is_none() {
            progress.newest = newest;
        }
        if last {
            progress.gaps.pop();
        } else if let Some(gap) = progress.gaps.last_mut() {
            gap.from = messages.end;
        }
        if grew {
            self.grown.send_modify(|pages| *pages += 1);
        }
        Ok(())
    }

    /// Now that the key backup is open, gets the keys of messages read without them. The SDK
    /// then decrypts and indexes those from the event store.
    async fn fetch_keys(&mut self) {
        let ids: Vec<OwnedRoomId> =
            self.rooms.iter().filter(|(_, progress)| progress.missing_keys).map(|(id, _)| id.clone()).collect();
        for id in ids {
            if let Err(err) = self.client.encryption().backups().download_room_keys_for_room(&id).await {
                warn!("couldn't get the backed up keys of {id}: {err}");
                continue;
            }
            if let Some(progress) = self.rooms.get_mut(&id) {
                progress.missing_keys = false;
            }
            self.save(&id).await;
        }
    }

    /// Indexes what the event store has of `room`. Returns whether it had anything.
    async fn rebuild(&self, room: &Room) -> Result<bool> {
        let events = {
            let store = store(&self.client).await?;
            store.get_room_events(room.room_id(), None, None).await?
        };
        index_events(&self.client, room, &room_cache(&self.client, room).await?, events).await
    }
}

async fn store(client: &Client) -> Result<impl std::ops::Deref<Target = matrix_sdk_base::event_cache::store::DynEventCacheStore>> {
    // Ferrune is the stores' only process, so what the lock guards is never stale.
    let (MappedCrossProcessLockState::Clean(store) | MappedCrossProcessLockState::Dirty(store)) =
        client.event_cache_store().lock().await?;
    Ok(store)
}

async fn room_cache(client: &Client, room: &Room) -> Result<RoomEventCache> {
    let cache = client.event_cache().ok_or("the event cache is off")?;
    Ok(cache.room(room.room_id()).await?.0)
}

/// Stores and indexes a page of history, newest event first. Returns whether it had anything
/// to index.
async fn index(client: &Client, room: &Room, events: Vec<TimelineEvent>) -> Result<bool> {
    let cache = room_cache(client, room).await?;
    // The index reads messages and their edits from the event store, so they go there first,
    // undecryptable ones too: the SDK indexes those once their keys arrive.
    for event in &events {
        let (Some(id), Some(event_type)) = (event.event_id(), event.kind.event_type()) else { continue };
        if !is_indexed(&event_type) || event_type == "m.room.redaction" {
            continue;
        }
        if cache.find_event(id).await?.is_some_and(|known| !known.kind.is_utd() || event.kind.is_utd()) {
            continue;
        }
        // The index takes any one of the edits stored here as the latest, so only that is stored.
        if let Some((target, relation)) = extract_event_relation(event.raw())
            && relation == "m.replace"
        {
            let edits = cache.find_event_relations(&target, Some(vec![RelationType::Replacement])).await?;
            if edits.iter().any(|edit| edit.timestamp() >= event.timestamp()) {
                continue;
            }
        }
        store(client).await?.save_event(room.room_id(), event.clone()).await?;
    }
    // Gap pages bypass the SDK's sync redaction handling. Replace the stored target
    // before advancing the cursor, or the next in-memory index will resurrect it.
    let rules = room.clone_info().room_version_rules_or_default().redaction;
    for event in &events {
        let Some(id) = extract_redaction_target(event.raw(), &rules) else { continue };
        let store = store(client).await?;
        if let Some(target) = store.find_event(room.room_id(), &id).await? {
            let redacted = apply_redaction(target.raw(), event.raw().cast_ref_unchecked(), &rules)
                .ok_or("couldn't redact a stored search event")?;
            store.save_event(room.room_id(), TimelineEvent::from_plaintext(redacted)).await?;
        }
    }
    index_events(client, room, &cache, events).await
}

async fn index_events(client: &Client, room: &Room, cache: &RoomEventCache, mut events: Vec<TimelineEvent>) -> Result<bool> {
    events.retain(|event| !event.kind.is_utd() && event.kind.event_type().is_some_and(|event_type| is_indexed(&event_type)));
    if events.is_empty() {
        return Ok(false);
    }
    let rules = room.clone_info().room_version_rules_or_default().redaction;
    // A page can contain the old copy after the redaction. Apply removals last.
    events.sort_by_key(|event| event.kind.event_type().as_deref() == Some("m.room.redaction"));
    client.search_index().lock().await.bulk_handle_timeline_event(events.into_iter(), cache, room.room_id(), &rules).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::{config::SyncSettings, ruma::{room_id, serde::Raw}, search_index::SearchIndexStoreKind};
    use serde_json::json;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

    #[tokio::test]
    async fn a_gap_redaction_survives_rebuilding_the_in_memory_index() {
        let server = MockServer::start().await;
        let user = "@ann:x";
        let id = room_id!("!room:x");
        let room = json!({"state":{"events":[
            {"event_id":"$c","type":"m.room.create","state_key":"","sender":user,"origin_server_ts":1,
             "content":{"creator":user,"room_version":"10"}},
            {"event_id":"$m","type":"m.room.member","state_key":user,"sender":user,"origin_server_ts":2,
             "content":{"membership":"join"}}
        ]},"timeline":{"limited":false,"events":[]}});
        for (at, answer) in [
            ("versions", json!({"versions":["v1.11"]})),
            ("v3/login", json!({"user_id":user,"access_token":"token","device_id":"DEVICE"})),
            ("v3/sync", json!({"next_batch":"s","rooms":{"join":{(id.as_str()):room}}})),
        ] {
            Mock::given(path(format!("/_matrix/client/{at}"))).respond_with(ResponseTemplate::new(200).set_body_json(answer)).mount(&server).await;
        }
        let dir = tempfile::tempdir().unwrap();
        crate::init_tls();
        let open = async || {
            let client = Client::builder().homeserver_url(server.uri()).sqlite_store(dir.path(), Some("test"))
                .search_index_store(SearchIndexStoreKind::InMemory).build().await.unwrap();
            client.matrix_auth().login_username("ann", "password").await.unwrap();
            client.sync_once(SyncSettings::default()).await.unwrap();
            let room = client.get_room(id).unwrap();
            (client, room)
        };
        let event = |value| TimelineEvent::from_plaintext(Raw::from_json(serde_json::value::to_raw_value(&value).unwrap()));
        let message = |id: &str, body: &str| event(json!({"type":"m.room.message","event_id":id,"sender":user,
            "origin_server_ts":3,"content":{"msgtype":"m.text","body":body}}));
        {
            let (client, room) = open().await;
            index(&client, &room, vec![message("$old", "vanished"), message("$kept", "surviving")]).await.unwrap();
        }
        {
            let (client, room) = open().await;
            let redaction = event(json!({"type":"m.room.redaction","event_id":"$r","sender":user,
                "origin_server_ts":4,"redacts":"$old","content":{}}));
            index(&client, &room, vec![redaction]).await.unwrap();
        }
        let (client, room) = open().await;
        let crawler = Crawler::new(crate::engine::test_ctx(Arc::new(|_| {})), client, watch::channel(None).1, watch::channel(0).0);
        assert!(crawler.rebuild(&room).await.unwrap());
        for (word, count) in [("vanished", 0), ("surviving", 1)] {
            let pages = room.search_messages(word.to_owned());
            tokio::pin!(pages);
            let mut hits = 0;
            while let Some(page) = pages.next().await { hits += page.unwrap().events.len(); }
            assert_eq!(hits, count, "{word}");
        }
    }
}
