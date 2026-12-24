//! Walks a room's history from its newest event back to its start.
//!
//! It starts with the server's newest page, as what was just sent may not have synced yet. From
//! there events come from the SDK's event cache as far as it reaches, and from the server for the
//! gaps in it and everything older. The cache is only read: paginating it instead would load the
//! whole history into the room's open timeline.

use std::{
    collections::{HashSet, hash_map::RandomState},
    hash::BuildHasher,
};

use matrix_sdk::{
    Room,
    deserialized_responses::{TimelineEvent, TimelineEventKind},
    room::MessagesOptions,
    ruma::{
        OwnedEventId, UInt,
        api::client::filter::{LazyLoadOptions, RoomEventFilter, UrlFilter},
        events::room::encrypted::OriginalSyncRoomEncryptedEvent,
    },
};
use matrix_sdk_base::{
    cross_process_lock::MappedCrossProcessLockState,
    event_cache::{Event, Gap},
    linked_chunk::{ChunkContent, ChunkIdentifier, LinkedChunkId, RawChunk},
};
use tracing::warn;

type Chunk = RawChunk<Event, Gap>;
type Error = matrix_sdk::Error;

/// Events asked of the server at a time; servers cap pages around here.
const PAGE: u32 = 100;

/// Which events to walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    Everything,
    /// Only messages the server sees a file in, which it can't in encrypted rooms.
    ServerFiles,
}

/// Where the next page comes from.
enum Next {
    /// The server's newest events, down to the newest cached chunk.
    Newest,
    Cached(Box<Chunk>),
    /// The server, from this token, until it reaches the cached chunk `older`.
    Server { from: Option<String>, older: Option<Box<Chunk>> },
    /// The server, before this event, the oldest one cached.
    Before(OwnedEventId),
    End,
}

pub(super) struct Walker {
    room: Room,
    scope: Scope,
    next: Next,
    /// Hashes of the IDs handed out, to skip events both cached and served: 8 bytes each, so a
    /// million-event room costs megabytes, with odds of a collision around one in 10⁷.
    seen: HashSet<u64>,
    hasher: RandomState,
    /// The oldest event handed out, and whether it created the room.
    oldest: Option<(OwnedEventId, bool)>,
    /// The server has nothing older.
    exhausted: bool,
    /// Whether the room's keys were fetched from the backup, once an event needed one.
    keys_fetched: bool,
}

impl Walker {
    pub fn new(room: Room, scope: Scope) -> Self {
        let next = match scope {
            Scope::Everything => Next::Newest,
            Scope::ServerFiles => Next::Server { from: None, older: None },
        };
        Self {
            room,
            scope,
            next,
            seen: HashSet::new(),
            hasher: RandomState::new(),
            oldest: None,
            exhausted: false,
            keys_fetched: false,
        }
    }

    /// The next older events, newest first and decrypted where possible; `None` past the start.
    /// After an error, calling again tries the same page again.
    pub async fn next(&mut self) -> Result<Option<Vec<TimelineEvent>>, Error> {
        loop {
            let mut oldest = self.oldest.clone();
            let mut exhausted = self.exhausted;
            let (events, next) = match &self.next {
                Next::End => return Ok(None),
                Next::Newest => (Vec::new(), Next::Server { from: None, older: self.cached(None).await? }),
                Next::Cached(chunk) => {
                    let older = match chunk.previous {
                        Some(_) => self.cached(Some(chunk.identifier)).await?,
                        None => None,
                    };
                    match &chunk.content {
                        ChunkContent::Gap(gap) => (Vec::new(), Next::Server { from: Some(gap.token.clone()), older }),
                        ChunkContent::Items(events) => {
                            let events: Vec<_> = events.iter().rev().cloned().collect();
                            oldest = last(&events).or(oldest);
                            (events, after(older, &oldest, exhausted))
                        }
                    }
                }
                Next::Server { from, older } => {
                    let page = match (self.room.messages(self.options(from.as_deref())).await, older) {
                        (Ok(page), _) => page,
                        // Offline, what is cached will do for a start.
                        (Err(err), Some(older)) if from.is_none() => {
                            warn!("history starts at the newest cached event: {err}");
                            self.next = Next::Cached(older.clone());
                            continue;
                        }
                        (Err(err), _) => return Err(err),
                    };
                    oldest = last(&page.chunk).or(oldest);
                    exhausted = page.end.is_none() || page.end == *from;
                    let bridged = older.as_ref().is_some_and(|chunk| overlaps(chunk, &page.chunk));
                    let next = match older {
                        Some(older) if bridged || exhausted => Next::Cached(older.clone()),
                        None if exhausted => Next::End,
                        older => Next::Server { from: page.end, older: older.clone() },
                    };
                    (page.chunk, next)
                }
                Next::Before(event) => {
                    let next = match self.room.event_with_context(event, true, UInt::from(0u32), None).await {
                        Ok(context) => context
                            .prev_batch_token
                            .map_or(Next::End, |token| Next::Server { from: Some(token), older: None }),
                        // The server won't show it any more, so nor what came before.
                        Err(err) if err.as_client_api_error().is_some() => {
                            warn!("history ends at the cached {event}: {err}");
                            Next::End
                        }
                        Err(err) => return Err(err),
                    };
                    (Vec::new(), next)
                }
            };
            let mut events: Vec<_> = events.into_iter().filter(|event| self.unseen(event)).collect();
            self.decrypt(&mut events).await;
            // Only now that nothing can fail or be cancelled any more.
            self.seen.extend(events.iter().filter_map(|event| event.event_id()).map(|id| self.hasher.hash_one(id)));
            (self.oldest, self.exhausted, self.next) = (oldest, exhausted, next);
            if !events.is_empty() {
                return Ok(Some(events));
            }
        }
    }

    fn unseen(&self, event: &TimelineEvent) -> bool {
        event.event_id().is_some_and(|id| !self.seen.contains(&self.hasher.hash_one(id)))
    }

    /// The cached chunk before `chunk`, or the newest one.
    async fn cached(&self, chunk: Option<ChunkIdentifier>) -> Result<Option<Box<Chunk>>, Error> {
        let store = match self.room.client().event_cache_store().lock().await? {
            MappedCrossProcessLockState::Clean(store) | MappedCrossProcessLockState::Dirty(store) => store,
        };
        let id = LinkedChunkId::Room(self.room.room_id());
        let chunk = match chunk {
            None => store.load_last_chunk(id).await?.0,
            Some(chunk) => store.load_previous_chunk(id, chunk).await?,
        };
        Ok(chunk.map(Box::new))
    }

    fn options(&self, from: Option<&str>) -> MessagesOptions {
        let mut options = MessagesOptions::backward().from(from);
        options.limit = PAGE.into();
        options.filter = RoomEventFilter::default();
        options.filter.lazy_load_options = LazyLoadOptions::Enabled { include_redundant_members: false };
        if self.scope == Scope::ServerFiles {
            options.filter.types = Some(vec!["m.room.message".into()]);
            options.filter.url_filter = Some(UrlFilter::EventsWithUrl);
        }
        options
    }

    /// Tries again to decrypt what couldn't be when it was cached or served, with the key backup's
    /// keys if this device has access to them.
    async fn decrypt(&mut self, events: &mut [TimelineEvent]) {
        for event in events.iter_mut() {
            let TimelineEventKind::UnableToDecrypt { event: raw, .. } = &event.kind else { continue };
            if !self.keys_fetched {
                self.keys_fetched = true;
                let backups = self.room.client().encryption().backups();
                if let Err(err) = backups.download_room_keys_for_room(self.room.room_id()).await {
                    warn!("couldn't fetch the room's keys from the backup: {err}");
                }
            }
            let raw = raw.cast_ref_unchecked::<OriginalSyncRoomEncryptedEvent>();
            if let Ok(decrypted) = self.room.decrypt_event(raw, None).await {
                *event = decrypted;
            }
        }
    }
}

/// Where to go from the oldest event so far, given the cached chunk before it, if any.
fn after(older: Option<Box<Chunk>>, oldest: &Option<(OwnedEventId, bool)>, exhausted: bool) -> Next {
    match (older, oldest) {
        (Some(chunk), _) => Next::Cached(chunk),
        (None, _) if exhausted => Next::End,
        (None, Some((_, true))) => Next::End,
        (None, Some((id, false))) => Next::Before(id.clone()),
        (None, None) => Next::Server { from: None, older: None },
    }
}

/// The last of these events, and whether it created the room.
fn last(events: &[TimelineEvent]) -> Option<(OwnedEventId, bool)> {
    let event = events.last()?;
    let creates = event.raw().get_field::<String>("type").is_ok_and(|kind| kind.as_deref() == Some("m.room.create"));
    Some((event.event_id()?.to_owned(), creates))
}

/// Whether a server page has got to the events of `chunk`.
fn overlaps(chunk: &Chunk, page: &[TimelineEvent]) -> bool {
    let ChunkContent::Items(cached) = &chunk.content else { return false };
    let cached: HashSet<_> = cached.iter().filter_map(|event| event.event_id()).collect();
    page.iter().filter_map(|event| event.event_id()).any(|id| cached.contains(id))
}
