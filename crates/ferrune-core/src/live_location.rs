//! Sharing this device's live location (MSC3489): which rooms get it, for how long, and sending
//! them every new position until it ends.
//!
//! The host app reads positions from the OS and hands them over as
//! [`LiveLocationRequest::Position`] while [`LocationUpdate::Sharing`] lists any room. A share
//! belongs to the device that started it: it carries on after a restart, and ends early when it is
//! stopped or replaced from another device.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ferrune_l10n::msg;
use matrix_sdk::{
    BeaconError, Client, Room, RoomState,
    deserialized_responses::SyncOrStrippedState,
    ruma::{
        OwnedEventId, OwnedRoomId, RoomId,
        events::{
            StateEventType, SyncStateEvent,
            beacon_info::{BeaconInfoEventContent, OriginalSyncBeaconInfoEvent},
        },
    },
};
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::{
    Event, LocationUpdate,
    convert::room_name,
    engine::{Ctx, room_id},
    geo::Place,
    problem::{Problem, problem},
};

/// Least time between two positions while moving, as in Element.
const MOVING: Duration = Duration::from_secs(5);
/// A position that stays the same is sent again this often, so others see it is current.
const STILL: Duration = Duration::from_secs(30);
/// Failed updates in a row before the user hears of it.
const FAILURES: u32 = 2;
/// How long signing out waits for running shares to end.
const STOP_ALL: Duration = Duration::from_secs(5);
/// The state store's key for the shares to carry on with after a restart.
const STORE_KEY: &[u8] = b"ferrune.live_location";

/// Live location requests, answered through [`LocationUpdate`].
#[derive(Debug)]
pub enum LiveLocationRequest {
    /// May this user share their live location in the room? Answered with
    /// [`LocationUpdate::LiveAllowed`].
    Check(Arc<str>),
    Start { room: Arc<str>, duration: Duration },
    /// Stop sharing in the room, from whichever device it was started.
    Stop(Arc<str>),
    /// Where this device is now.
    Position(Place),
}

/// A room this device is sharing its live location in.
#[derive(Clone, Debug, PartialEq)]
pub struct Sharing {
    pub room: Arc<str>,
    pub name: Arc<str>,
    /// When it ends by itself, in milliseconds since the epoch.
    pub until: i64,
    /// The latest positions couldn't be sent.
    pub failing: bool,
    /// The user has stopped it, but the server doesn't know yet. No position is sent any more.
    pub stopping: bool,
}

struct Share {
    beacon: OwnedEventId,
    sharing: Sharing,
    stop: CancellationToken,
}

pub(crate) struct LiveLocations {
    inner: Arc<Inner>,
}

struct Inner {
    ctx: Arc<Ctx>,
    client: Client,
    position: watch::Sender<Option<Place>>,
    shares: Mutex<BTreeMap<OwnedRoomId, Share>>,
}

impl LiveLocations {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let inner = Arc::new(Inner { ctx, client, position: watch::Sender::new(None), shares: Mutex::default() });
        inner.ctx.tasks().spawn(inner.clone().resume());
        Self { inner }
    }

    pub fn handle(&self, request: LiveLocationRequest) {
        let inner = self.inner.clone();
        match request {
            LiveLocationRequest::Position(place) => drop(inner.position.send_replace(Some(place))),
            LiveLocationRequest::Check(room) => inner.clone().ctx.tasks().spawn(async move {
                let allowed = match inner.client.get_room(&room_id(&room)) {
                    Some(joined) => allowed(&joined).await,
                    None => false,
                };
                inner.ctx.emit(Event::Location(LocationUpdate::LiveAllowed { room, allowed }));
            }),
            LiveLocationRequest::Start { room, duration } => inner.clone().ctx.tasks().spawn(inner.begin(room, duration)),
            LiveLocationRequest::Stop(room) => {
                let id = room_id(&room);
                if let Some(share) = inner.shares().get_mut(&id) {
                    share.sharing.stopping = true;
                    share.stop.cancel();
                } else {
                    inner.clone().ctx.tasks().spawn(async move {
                        let Some(room) = inner.client.get_room(&id) else { return };
                        if let Err(err) = stop_share(&room).await {
                            inner.ctx.error(msg!("Couldn't stop sharing your live location"), err);
                        }
                    });
                    return;
                }
                inner.report();
            }
        }
    }

    /// Reports the shares again: a room without a name is called after who is in it.
    pub fn language_changed(&self) {
        let mut shares = self.inner.shares();
        if shares.is_empty() {
            return;
        }
        for (id, share) in &mut *shares {
            if let Some(room) = self.inner.client.get_room(id) {
                share.sharing.name = room_name(&room);
            }
        }
        drop(shares);
        self.inner.report();
    }
}

impl Inner {
    fn shares(&self) -> MutexGuard<'_, BTreeMap<OwnedRoomId, Share>> {
        self.shares.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn report(&self) {
        let sharing = self.shares().values().map(|share| share.sharing.clone()).collect();
        self.ctx.emit(Event::Location(LocationUpdate::Sharing(sharing)));
    }

    /// Saves which shares are this device's, for the next run.
    async fn save(&self) {
        let beacons: BTreeMap<OwnedRoomId, OwnedEventId> =
            self.shares().iter().map(|(room, share)| (room.clone(), share.beacon.clone())).collect();
        let saved = serde_json::to_vec(&beacons).expect("IDs are strings");
        if let Err(err) = self.client.state_store().set_custom_value(STORE_KEY, saved).await {
            warn!("couldn't save the live location shares: {err}");
        }
    }

    /// Carries on with the shares an earlier run of this device left running.
    async fn resume(self: Arc<Self>) {
        for (id, beacon) in saved(&self.client).await {
            let Some(room) = self.client.get_room(&id) else { continue };
            if let Some((current, content)) = own_beacon(&room).await
                && current == beacon
                && content.is_live()
            {
                self.ctx.tasks().spawn(self.clone().run(room, beacon, ends(&content)));
            }
        }
    }

    async fn begin(self: Arc<Self>, room: Arc<str>, duration: Duration) {
        let Some(room) = self.client.get_room(&room_id(&room)) else { return };
        let until = SystemTime::now() + duration;
        let started = if allowed(&room).await {
            room.start_live_location_share(duration.as_millis() as u64, None).await.map_err(Problem::from)
        } else {
            Err(problem!(tr!("you don't have permission to share it in this room")))
        };
        match started {
            Ok(response) => self.run(room, response.event_id, until).await,
            Err(err) => {
                self.ctx.error(msg!("Couldn't share your live location"), err);
                // Tells whoever waits for the share that it isn't coming.
                self.report();
            }
        }
    }

    /// Sends positions to `room` until the share ends: its time is up, the user stops it, or
    /// another `beacon_info` of ours takes its place.
    async fn run(self: Arc<Self>, room: Room, beacon: OwnedEventId, until: SystemTime) {
        let stop = CancellationToken::new();
        let sharing = Sharing {
            room: Arc::from(room.room_id().as_str()),
            name: room_name(&room),
            until: until.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64),
            failing: false,
            stopping: false,
        };
        let share = Share { beacon: beacon.clone(), sharing, stop: stop.clone() };
        // A share this one replaces notices by itself that its beacon is no longer ours.
        self.shares().insert(room.room_id().to_owned(), share);
        self.report();
        self.save().await;

        self.send_positions(&room, &beacon, until, &stop).await;

        let ended = {
            let mut shares = self.shares();
            let ours = shares.get(room.room_id()).is_some_and(|share| share.beacon == beacon);
            ours.then(|| shares.remove(room.room_id())).is_some()
        };
        if ended {
            self.report();
            self.save().await;
        }
    }

    async fn send_positions(&self, room: &Room, beacon: &OwnedEventId, until: SystemTime, stop: &CancellationToken) {
        let own = room.own_user_id().to_owned();
        let (changes, mut changed) = mpsc::unbounded_channel();
        let handler = room.add_event_handler(move |event: OriginalSyncBeaconInfoEvent| {
            if event.state_key == own {
                changes.send(()).ok();
            }
            std::future::ready(())
        });
        let _guard = room.client().event_handler_drop_guard(handler);

        let deadline = Instant::now() + until.duration_since(SystemTime::now()).unwrap_or_default();
        let mut position = self.position.subscribe();
        // The SDK refers positions to the beacon in the synced state, so sending starts once ours
        // is there.
        let mut synced = false;
        let mut look = true;
        let mut sent: Option<Instant> = None;
        let mut due = Instant::now();
        let mut failures = 0;
        let mut told = false;
        loop {
            if std::mem::take(&mut look) {
                match own_beacon(room).await {
                    Some((current, _)) if current == *beacon => synced = true,
                    // Another beacon after ours; before ours arrived it is only the last share's.
                    Some(_) if synced => return,
                    _ => {}
                }
            }
            let has_position = position.borrow().is_some();
            let stopping = stop.is_cancelled();
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => return,
                Some(()) = changed.recv() => look = true,
                () = stop.cancelled(), if !stopping => due = Instant::now(),
                Ok(()) = position.changed(), if !stopping => {
                    let soonest = sent.map_or_else(Instant::now, |sent| sent + MOVING);
                    due = due.min(soonest);
                }
                () = tokio::time::sleep_until(due), if synced && (stopping || has_position) => {
                    if stopping {
                        match stop_share(room).await {
                            Ok(()) => return,
                            // Tried until it works or the share runs out; saying so once is enough.
                            Err(err) if !std::mem::replace(&mut told, true) => {
                                self.ctx.error(msg!("Couldn't stop sharing your live location"), err);
                            }
                            Err(err) => warn!("still couldn't stop the live location: {err}"),
                        }
                        due = Instant::now() + MOVING;
                        continue;
                    }
                    let Some(place) = *position.borrow() else { continue };
                    match room.send_location_beacon(place.uri()).await {
                        Ok(_) => {
                            failures = 0;
                            due = Instant::now() + STILL;
                        }
                        Err(BeaconError::NotLive) => return,
                        Err(err) => {
                            warn!("couldn't send the live location: {err}");
                            failures += 1;
                            due = Instant::now() + MOVING;
                        }
                    }
                    sent = Some(Instant::now());
                    self.set_failing(room.room_id(), beacon, failures >= FAILURES);
                }
            }
        }
    }

    fn set_failing(&self, room: &RoomId, beacon: &OwnedEventId, failing: bool) {
        let changed = match self.shares().get_mut(room).filter(|share| share.beacon == *beacon) {
            Some(share) => std::mem::replace(&mut share.sharing.failing, failing) != failing,
            None => false,
        };
        if changed {
            self.report();
        }
    }
}

/// Ends the user's live share in `room`; one that has already ended is fine.
async fn stop_share(room: &Room) -> Result<(), BeaconError> {
    match room.stop_live_location_share().await {
        Ok(_) | Err(BeaconError::NotLive | BeaconError::NotFound | BeaconError::Redacted) => Ok(()),
        Err(err) => Err(err),
    }
}

/// Ends every share of this device before it signs out: nobody could update them after.
pub(crate) async fn stop_all(client: &Client) {
    let stops = saved(client).await.into_iter().filter_map(|(id, beacon)| {
        let room = client.get_room(&id)?;
        Some(async move {
            if own_beacon(&room).await.is_some_and(|(current, _)| current == beacon)
                && let Err(err) = stop_share(&room).await
            {
                warn!("couldn't stop a live location share before signing out: {err}");
            }
        })
    });
    if tokio::time::timeout(STOP_ALL, futures_util::future::join_all(stops)).await.is_err() {
        warn!("signing out without stopping every live location share");
    }
}

async fn saved(client: &Client) -> BTreeMap<OwnedRoomId, OwnedEventId> {
    match client.state_store().get_custom_value(STORE_KEY).await {
        Ok(saved) => saved.and_then(|saved| serde_json::from_slice(&saved).ok()).unwrap_or_default(),
        Err(err) => {
            warn!("couldn't read the live location shares: {err}");
            BTreeMap::new()
        }
    }
}

/// The user's current `beacon_info` in `room`, live or not.
async fn own_beacon(room: &Room) -> Option<(OwnedEventId, BeaconInfoEventContent)> {
    let event = room.get_state_event_static_for_key::<BeaconInfoEventContent, _>(room.own_user_id()).await.ok()??;
    match event.deserialize().ok()? {
        SyncOrStrippedState::Sync(SyncStateEvent::Original(event)) => Some((event.event_id, event.content)),
        _ => None,
    }
}

fn ends(content: &BeaconInfoEventContent) -> SystemTime {
    content.ts.to_system_time().and_then(|start| start.checked_add(content.timeout)).unwrap_or(UNIX_EPOCH)
}

async fn allowed(room: &Room) -> bool {
    room.state() == RoomState::Joined
        && room.power_levels_or_default().await.user_can_send_state(room.own_user_id(), StateEventType::BeaconInfo)
}
