//! Stickers: MSC2545 image packs (the user's own, enabled room packs, and the open room's and
//! its parent spaces' packs) and sending from them.
//!
//! The interoperable event names are the `im.ponies.*` ones used by Cinny, FluffyChat and
//! Nheko: `im.ponies.user_emotes` and `im.ponies.emote_rooms` account data, and
//! `im.ponies.room_emotes` room state. Their content is untrusted, so it is parsed as JSON
//! defensively and only the well-formed images are kept.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
};

use ferrune_l10n::{msg, tr};
use matrix_sdk::{
    Client, Room,
    deserialized_responses::RawAnySyncOrStrippedState,
    event_handler::EventHandlerDropGuard,
    ruma::{
        EventId, OwnedMxcUri, OwnedRoomId, RoomId, UInt,
        events::{
            AnyGlobalAccountDataEvent, AnyGlobalAccountDataEventContent, AnyMessageLikeEventContent,
            AnySyncStateEvent, GlobalAccountDataEventType, StateEventType,
            relation::{Reply, Thread},
            room::{ImageInfo, message::Relation},
            sticker::StickerEventContent,
        },
        serde::Raw,
    },
};
use futures_util::StreamExt;
use matrix_sdk_ui::timeline::Timeline;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tracing::warn;

use crate::{
    Event,
    convert::room_name,
    engine::{Ctx, Task},
    problem::{Problem, problem},
    vm::MediaRef,
};

const OWN_PACK_TYPE: &str = "im.ponies.user_emotes";
const ROOM_PACKS_TYPE: &str = "im.ponies.emote_rooms";
const ROOM_PACK_STATE_TYPE: &str = "im.ponies.room_emotes";
/// The stabilized names of the room image pack events (MSC2545); sliding sync requests
/// `m.room.image_pack` already, so reading both keeps packs working with every client.
const STABLE_ROOM_PACKS_TYPE: &str = "m.image_pack.rooms";
const STABLE_ROOM_PACK_STATE_TYPE: &str = "m.room.image_pack";
/// A room's parent space relationship can change the set of packs in scope.
const SPACE_PARENT_TYPE: &str = "m.space.parent";

/// What the UI asks for.
#[derive(Debug)]
pub enum StickerRequest {
    /// Recompute the packs for the open room.
    Load,
    /// Send `sticker` on the timeline this command reaches; `thread_root` names the thread
    /// when sending inside one.
    Send { sticker: Sticker, reply_to: Option<Arc<str>>, thread_root: Option<Arc<str>> },
    /// Upload the image at `path` into the user's pack under `shortcode`.
    AddOwn { path: std::path::PathBuf, shortcode: String, body: String },
    /// Copy a received sticker into the user's pack.
    AddFromSticker {
        shortcode: String,
        body: String,
        url: String,
        width: Option<u32>,
        height: Option<u32>,
        size: Option<u64>,
        mimetype: Option<String>,
    },
    /// Change one of the user's stickers' shortcode and description.
    EditOwn { shortcode: String, new_shortcode: String, body: String },
    /// Delete one of the user's stickers.
    RemoveOwn { shortcode: String },
    /// Rename the user's pack.
    RenamePack { name: String },
    /// Enable or disable a room's pack in every room.
    SetRoomPackEnabled { room: Arc<str>, state_key: Arc<str>, enabled: bool },
}

/// What the engine answers.
#[derive(Debug)]
pub enum StickerUpdate {
    /// The packs available for the open room (`None` once no room is open), own pack first.
    Packs { room: Option<Arc<str>>, packs: Box<[StickerPack]> },
    /// One of the user's stickers was uploaded into their pack.
    Added { shortcode: Arc<str> },
}

/// Which uses a pack declares. An absent or empty `usage` means both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StickerUsage {
    pub sticker: bool,
    pub emoticon: bool,
}

impl StickerUsage {
    pub const BOTH: Self = Self { sticker: true, emoticon: true };
    pub const NONE: Self = Self { sticker: false, emoticon: false };
}

/// One sticker in a pack.
#[derive(Clone, Debug, PartialEq)]
pub struct Sticker {
    pub shortcode: Arc<str>,
    pub body: Arc<str>,
    /// The sticker's `mxc://` media URI.
    pub url: Arc<str>,
    /// The same image, for the UI to download and draw.
    pub media: MediaRef,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub size: Option<u64>,
    pub mimetype: Option<Arc<str>>,
}

/// One image pack as the picker shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct StickerPack {
    /// Stable identity: `own` for the user's pack, `<room>:<state_key>` for room packs.
    pub id: Arc<str>,
    pub name: Arc<str>,
    /// The room defining the pack; `None` for the user's own pack.
    pub room: Option<Arc<str>>,
    pub room_name: Option<Arc<str>>,
    pub state_key: Option<Arc<str>>,
    pub own: bool,
    /// Whether a room pack is enabled in every room through `im.ponies.emote_rooms`.
    pub enabled: bool,
    pub usage: StickerUsage,
    pub attribution: Option<Arc<str>>,
    pub avatar: Option<MediaRef>,
    pub stickers: Box<[Sticker]>,
}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(ctx: Arc<Ctx>, timeline: Arc<Timeline>, request: StickerRequest) {
    // The other requests are session-wide and handled by `Stickers` in the engine actor.
    if let StickerRequest::Send { sticker, reply_to, thread_root } = request {
        ctx.tasks().spawn(async move {
            if let Err(err) = send(&timeline, &sticker, reply_to.as_deref(), thread_root.as_deref()).await {
                ctx.error(msg!("Couldn't send the sticker"), err);
            }
        });
    }
}

async fn send(timeline: &Timeline, sticker: &Sticker, reply_to: Option<&str>, thread_root: Option<&str>) -> Result<(), Problem> {
    let content = sticker_content(sticker, reply_to, thread_root)?;
    let content = AnyMessageLikeEventContent::Sticker(content);
    // `Timeline::send` overwrites a sticker's relation with a thread fallback because ruma's
    // `AnyMessageLikeEventContent::relation` reports `None` for stickers. Send a thread reply
    // through the room's send queue so its `m.thread` reply relation reaches the server intact;
    // the timeline still echoes it from the send queue.
    if thread_root.is_some() && reply_to.is_some() {
        timeline.room().send_queue().send(content).await?;
    } else {
        timeline.send(content).await?;
    }
    Ok(())
}

fn mxc(url: &str) -> Option<&str> {
    let url = url.trim();
    (url.starts_with("mxc://") && url.len() > 6).then_some(url)
}

fn sticker_content(sticker: &Sticker, reply_to: Option<&str>, thread_root: Option<&str>) -> Result<StickerEventContent, Problem> {
    let url = mxc(&sticker.url).ok_or_else(|| problem!(tr!("the sticker has no valid image")))?;
    let mut info = ImageInfo::new();
    info.width = sticker.width.filter(|w| *w > 0).and_then(|w| UInt::new(u64::from(w)));
    info.height = sticker.height.filter(|h| *h > 0).and_then(|h| UInt::new(u64::from(h)));
    info.size = sticker.size.and_then(UInt::new);
    info.mimetype = sticker.mimetype.as_ref().map(|mime| mime.to_string());
    let mut content = StickerEventContent::new(sticker.body.to_string(), info, OwnedMxcUri::from(url));
    let reply = match reply_to.map(EventId::parse) {
        Some(Ok(id)) => Some(id),
        Some(Err(err)) => return Err(err.into()),
        None => None,
    };
    content.relates_to = match (thread_root, reply) {
        (Some(root), Some(reply)) => {
            let root = EventId::parse(root)?;
            Some(Relation::Thread(Thread::reply(root, reply)))
        }
        (None, Some(reply)) => Some(Relation::Reply(Reply::with_event_id(reply))),
        // A plain thread send gets its thread relation from the timeline itself.
        (Some(_), None) | (None, None) => None,
    };
    Ok(content)
}

/// The session's sticker packs: keeps watchers on account data and room state, and handles
/// the requests that change packs.
pub(crate) struct Stickers {
    ctx: Arc<Ctx>,
    client: Client,
    room_tx: watch::Sender<Option<Room>>,
    trigger: mpsc::UnboundedSender<()>,
    lock: Arc<tokio::sync::Mutex<()>>,
    _guards: Vec<EventHandlerDropGuard>,
    _watcher: Task,
}

#[derive(Default)]
struct PackCache {
    legacy: HashMap<OwnedRoomId, BTreeMap<String, Value>>,
    stable: HashMap<OwnedRoomId, BTreeMap<String, Value>>,
}

impl Stickers {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let (trigger, mut trigger_rx) = mpsc::unbounded_channel::<()>();
        let (room_tx, mut room_rx) = watch::channel::<Option<Room>>(None);
        let cache = Arc::new(Mutex::new(PackCache::default()));

        let mut guards = Vec::new();
        {
            let trigger = trigger.clone();
            let handle = client.add_event_handler(move |event: Raw<AnyGlobalAccountDataEvent>| {
                let trigger = trigger.clone();
                async move {
                    let kind = event.get_field::<String>("type").ok().flatten();
                    if matches!(
                        kind.as_deref(),
                        Some(OWN_PACK_TYPE) | Some(ROOM_PACKS_TYPE) | Some(STABLE_ROOM_PACKS_TYPE)
                    ) {
                        trigger.send(()).ok();
                    }
                }
            });
            guards.push(client.event_handler_drop_guard(handle));
        }
        {
            let (cache, trigger) = (cache.clone(), trigger.clone());
            let handle = client.add_event_handler(move |event: Raw<AnySyncStateEvent>, room: Room| {
                let (cache, trigger) = (cache.clone(), trigger.clone());
                async move {
                    let Ok(value) = serde_json::from_str::<Value>(event.json().get()) else { return };
                    let Some(kind) = value.get("type").and_then(Value::as_str) else { return };
                    if kind == ROOM_PACK_STATE_TYPE || kind == STABLE_ROOM_PACK_STATE_TYPE {
                        let Some(state_key) = value.get("state_key").and_then(Value::as_str) else { return };
                        let content = value.get("content").cloned().unwrap_or(Value::Null);
                        let mut cache = cache.lock().unwrap_or_else(|err| err.into_inner());
                        let map = if kind == ROOM_PACK_STATE_TYPE { &mut cache.legacy } else { &mut cache.stable };
                        map.entry(room.room_id().to_owned()).or_default().insert(state_key.to_owned(), content);
                        drop(cache);
                        trigger.send(()).ok();
                    } else if kind == SPACE_PARENT_TYPE {
                        trigger.send(()).ok();
                    }
                }
            });
            guards.push(client.event_handler_drop_guard(handle));
        }

        let watcher = {
            let (ctx, client, cache) = (ctx.clone(), client.clone(), cache.clone());
            ctx.tasks().task(async move {
                let mut current = room_rx.borrow_and_update().clone();
                let mut fetched = HashSet::new();
                let mut language = ctx.language();
                loop {
                    tokio::select! {
                        changed = room_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            current = room_rx.borrow_and_update().clone();
                            refresh(&ctx, &client, current.as_ref(), &cache, &mut fetched).await;
                        }
                        trigger = trigger_rx.recv() => {
                            if trigger.is_none() {
                                break;
                            }
                            // Coalesce a burst of account-data and state events into one reload.
                            while trigger_rx.try_recv().is_ok() {}
                            refresh(&ctx, &client, current.as_ref(), &cache, &mut fetched).await;
                        }
                        // Packs without a name have one of ours.
                        Ok(()) = language.changed() => {
                            refresh(&ctx, &client, current.as_ref(), &cache, &mut fetched).await;
                        }
                    }
                }
            })
        };

        Self {
            ctx,
            client,
            room_tx,
            trigger,
            lock: Arc::new(tokio::sync::Mutex::new(())),
            _guards: guards,
            _watcher: watcher,
        }
    }

    /// Sets the room whose packs the picker offers; `None` when no room is open.
    pub fn set_room(&mut self, room: Option<Room>) {
        self.room_tx.send_replace(room);
    }

    pub fn handle(&mut self, request: StickerRequest) {
        let (ctx, client, trigger, lock) = (self.ctx.clone(), self.client.clone(), self.trigger.clone(), self.lock.clone());
        match request {
            StickerRequest::Load => {
                self.trigger.send(()).ok();
            }
            StickerRequest::Send { .. } => {}
            StickerRequest::AddOwn { path, shortcode, body } => {
                ctx.tasks().spawn(async move {
                    let _guard = lock.lock().await;
                    match add_own(&client, &path, &shortcode, &body).await {
                        Ok(shortcode) => {
                            ctx.emit(Event::Sticker(StickerUpdate::Added { shortcode }));
                            trigger.send(()).ok();
                        }
                        Err(err) => ctx.error(msg!("Couldn't add the sticker"), err),
                    }
                });
            }
            StickerRequest::AddFromSticker { shortcode, body, url, width, height, size, mimetype } => {
                let sticker = Sticker {
                    media: MediaRef::preview(&url),
                    shortcode: Arc::from(shortcode),
                    body: Arc::from(body),
                    url: Arc::from(url),
                    width,
                    height,
                    size,
                    mimetype: mimetype.map(Arc::from),
                };
                ctx.tasks().spawn(async move {
                    let _guard = lock.lock().await;
                    match add_from_sticker(&client, &sticker).await {
                        Ok(_) => {
                            ctx.emit(Event::Notice(tr!("Added to your stickers").into()));
                            trigger.send(()).ok();
                        }
                        Err(err) => ctx.error(msg!("Couldn't add the sticker"), err),
                    }
                });
            }
            StickerRequest::EditOwn { shortcode, new_shortcode, body } => {
                ctx.tasks().spawn(async move {
                    let _guard = lock.lock().await;
                    match edit_own(&client, &shortcode, &new_shortcode, &body).await {
                        Ok(()) => {
                            trigger.send(()).ok();
                        }
                        Err(err) => ctx.error(msg!("Couldn't update the sticker"), err),
                    }
                });
            }
            StickerRequest::RemoveOwn { shortcode } => {
                ctx.tasks().spawn(async move {
                    let _guard = lock.lock().await;
                    match remove_own(&client, &shortcode).await {
                        Ok(()) => {
                            trigger.send(()).ok();
                        }
                        Err(err) => ctx.error(msg!("Couldn't delete the sticker"), err),
                    }
                });
            }
            StickerRequest::RenamePack { name } => {
                ctx.tasks().spawn(async move {
                    let _guard = lock.lock().await;
                    match rename_pack(&client, &name).await {
                        Ok(()) => {
                            trigger.send(()).ok();
                        }
                        Err(err) => ctx.error(msg!("Couldn't rename your sticker pack"), err),
                    }
                });
            }
            StickerRequest::SetRoomPackEnabled { room, state_key, enabled } => {
                ctx.tasks().spawn(async move {
                    let _guard = lock.lock().await;
                    match set_room_pack_enabled(&client, &room, &state_key, enabled).await {
                        Ok(()) => {
                            trigger.send(()).ok();
                        }
                        Err(err) => ctx.error(msg!("Couldn't update the room pack"), err),
                    }
                });
            }
        }
    }
}

async fn refresh(
    ctx: &Ctx,
    client: &Client,
    room: Option<&Room>,
    cache: &Mutex<PackCache>,
    fetched: &mut HashSet<OwnedRoomId>,
) {
    let packs = load_packs(client, room, cache, fetched).await;
    let room = room.map(|room| Arc::from(room.room_id().as_str()));
    ctx.emit(Event::Sticker(StickerUpdate::Packs { room, packs }));
}

async fn load_packs(
    client: &Client,
    room: Option<&Room>,
    cache: &Mutex<PackCache>,
    fetched: &mut HashSet<OwnedRoomId>,
) -> Box<[StickerPack]> {
    let own_value = read_account_data(client, OWN_PACK_TYPE).await;
    let own = parse_pack(own_value.as_ref(), PackOrigin::Own);
    let mut packs = vec![own];

    let enabled_value = read_account_data(client, ROOM_PACKS_TYPE).await;
    let mut enabled = parse_enabled_rooms(enabled_value.as_ref());
    if let Some(stable) = read_account_data(client, STABLE_ROOM_PACKS_TYPE).await {
        for (room, keys) in parse_enabled_rooms(Some(&stable)) {
            enabled.entry(room).or_default().extend(keys);
        }
    }

    let Some(room) = room else {
        return packs.into_boxed_slice();
    };

    // The current room first, then its parent spaces (up the chain), then enabled rooms we
    // know about that aren't already in scope. Packs in the room and its spaces are offered
    // even when not enabled globally; packs from other rooms only when enabled.
    let mut scope = vec![(room.clone(), true)];
    let mut seen = BTreeSet::from([room.room_id().to_owned()]);
    let mut queue = VecDeque::from([room.clone()]);
    while let Some(child) = queue.pop_front() {
        let Ok(mut stream) = child.parent_spaces().await else { continue };
        while let Some(parent) = stream.next().await {
            let Ok(parent) = parent else { continue };
            let parent = match parent {
                matrix_sdk::room::ParentSpace::Reciprocal(room)
                | matrix_sdk::room::ParentSpace::WithPowerlevel(room)
                | matrix_sdk::room::ParentSpace::Illegitimate(room) => Some(room),
                matrix_sdk::room::ParentSpace::Unverifiable(id) => client.get_room(&id),
            };
            if let Some(parent) = parent
                && seen.insert(parent.room_id().to_owned())
            {
                queue.push_back(parent.clone());
                scope.push((parent, true));
            }
        }
    }
    for room_id in enabled.keys() {
        if !seen.contains(room_id)
            && let Some(room) = client.get_room(room_id)
            && seen.insert(room_id.clone())
        {
            scope.push((room, false));
        }
    }

    for (room, include_all) in scope {
        let room_id: Arc<str> = Arc::from(room.room_id().as_str());
        let room_name = room_name(&room);
        let enabled_keys = enabled.get(room.room_id());
        for (state_key, content) in room_pack_contents(&room, cache, fetched).await {
            if !include_all && !enabled_keys.is_some_and(|keys| keys.contains(&state_key)) {
                continue;
            }
            let mut pack = parse_pack(
                Some(&content),
                PackOrigin::Room {
                    room: room_id.clone(),
                    room_name: Some(room_name.clone()),
                    state_key: Arc::from(state_key.as_str()),
                },
            );
            if pack.stickers.is_empty() {
                continue;
            }
            pack.enabled = enabled_keys.is_some_and(|keys| keys.contains(&state_key));
            packs.push(pack);
        }
    }
    packs.into_boxed_slice()
}

enum PackOrigin {
    Own,
    Room { room: Arc<str>, room_name: Option<Arc<str>>, state_key: Arc<str> },
}

fn parse_pack(value: Option<&Value>, origin: PackOrigin) -> StickerPack {
    let empty = Value::Null;
    let value = value.unwrap_or(&empty);
    let meta = value.get("pack");
    let usage = parse_usage(value);
    let display_name = meta
        .and_then(|pack| pack.get("display_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let avatar = meta
        .and_then(|pack| pack.get("avatar_url"))
        .and_then(Value::as_str)
        .and_then(mxc)
        .map(MediaRef::preview);
    let attribution = meta
        .and_then(|pack| pack.get("attribution"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(Arc::from);

    let mut stickers = Vec::new();
    if let Some(images) = value.get("images").and_then(Value::as_object) {
        for (shortcode, image) in images {
            if let Some(sticker) = parse_sticker(shortcode, image) {
                stickers.push(sticker);
            }
        }
    }

    match origin {
        PackOrigin::Own => StickerPack {
            id: Arc::from("own"),
            name: Arc::from(display_name.unwrap_or(tr!("My stickers"))),
            room: None,
            room_name: None,
            state_key: None,
            own: true,
            enabled: true,
            usage,
            attribution,
            avatar,
            stickers: stickers.into_boxed_slice(),
        },
        PackOrigin::Room { room, room_name, state_key } => {
            let name = display_name
                .or(room_name.as_deref())
                .unwrap_or(tr!("Room stickers"));
            let id: Arc<str> = format!("{room}:{state_key}").into();
            StickerPack {
                id,
                name: Arc::from(name),
                room: Some(room),
                room_name,
                state_key: Some(state_key),
                own: false,
                enabled: false,
                usage,
                attribution,
                avatar,
                stickers: stickers.into_boxed_slice(),
            }
        }
    }
}

fn parse_sticker(shortcode: &str, image: &Value) -> Option<Sticker> {
    let shortcode = shortcode.trim();
    if shortcode.is_empty() {
        return None;
    }
    let url = mxc(image.get("url")?.as_str()?)?;
    let body = image
        .get("body")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|body| !body.is_empty())
        .unwrap_or(shortcode);
    let info = image.get("info");
    let width = info.and_then(|info| info.get("w")).and_then(json_u32).filter(|w| *w > 0);
    let height = info.and_then(|info| info.get("h")).and_then(json_u32).filter(|h| *h > 0);
    let size = info.and_then(|info| info.get("size")).and_then(json_u64);
    let mimetype = info
        .and_then(|info| info.get("mimetype"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|mime| !mime.is_empty())
        .map(Arc::from);
    Some(Sticker {
        shortcode: Arc::from(shortcode),
        body: Arc::from(body),
        url: Arc::from(url),
        media: MediaRef::preview(url),
        width,
        height,
        size,
        mimetype,
    })
}

fn parse_usage(value: &Value) -> StickerUsage {
    let Some(usage) = value.get("pack").and_then(|pack| pack.get("usage")) else {
        return StickerUsage::BOTH;
    };
    let Some(list) = usage.as_array() else {
        return StickerUsage::BOTH;
    };
    if list.is_empty() {
        return StickerUsage::BOTH;
    }
    let mut out = StickerUsage::NONE;
    for item in list {
        match item.as_str() {
            Some("sticker") => out.sticker = true,
            Some("emoticon") => out.emoticon = true,
            _ => {}
        }
    }
    out
}

fn parse_enabled_rooms(value: Option<&Value>) -> BTreeMap<OwnedRoomId, BTreeSet<String>> {
    let mut out = BTreeMap::new();
    let Some(rooms) = value.and_then(|value| value.get("rooms")).and_then(Value::as_object) else {
        return out;
    };
    for (room, keys) in rooms {
        let Ok(room_id) = RoomId::parse(room) else { continue };
        let Some(keys) = keys.as_object() else { continue };
        let keys: BTreeSet<String> = keys.keys().cloned().collect();
        if !keys.is_empty() {
            out.insert(room_id.to_owned(), keys);
        }
    }
    out
}

fn json_u32(value: &Value) -> Option<u32> {
    json_u64(value).and_then(|n| u32::try_from(n).ok())
}

fn json_u64(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

async fn room_pack_contents(
    room: &Room,
    cache: &Mutex<PackCache>,
    fetched: &mut HashSet<OwnedRoomId>,
) -> BTreeMap<String, Value> {
    let mut legacy = state_store_pack_contents(room, ROOM_PACK_STATE_TYPE).await;
    let mut stable = state_store_pack_contents(room, STABLE_ROOM_PACK_STATE_TYPE).await;
    // Sliding sync only requests the stabilized `m.room.image_pack` state, so fetch the full
    // state once per room to pick up existing `im.ponies.room_emotes` packs; later changes
    // arrive through the state event handler above.
    if fetched.insert(room.room_id().to_owned()) {
        let request = ruma::api::client::state::get_state_events::v3::Request::new(room.room_id().to_owned());
        match room.client().send(request).await {
            Ok(response) => {
                let mut cache = cache.lock().unwrap_or_else(|err| err.into_inner());
                for raw in &response.room_state {
                    let Ok(event) = serde_json::from_str::<Value>(raw.json().get()) else { continue };
                    let Some(kind) = event.get("type").and_then(Value::as_str) else { continue };
                    if kind != ROOM_PACK_STATE_TYPE && kind != STABLE_ROOM_PACK_STATE_TYPE {
                        continue;
                    }
                    let Some(state_key) = event.get("state_key").and_then(Value::as_str) else { continue };
                    let content = event.get("content").cloned().unwrap_or(Value::Null);
                    let map = if kind == ROOM_PACK_STATE_TYPE { &mut cache.legacy } else { &mut cache.stable };
                    // Sync may already have delivered a newer value, including a removal.
                    map.entry(room.room_id().to_owned()).or_default().entry(state_key.to_owned()).or_insert(content);
                }
            }
            Err(err) => {
                warn!("couldn't fetch sticker packs of {}: {err}", room.room_id());
                fetched.remove(room.room_id());
            }
        }
    }
    let cache = cache.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(entries) = cache.legacy.get(room.room_id()) {
        legacy.extend(entries.clone());
    }
    if let Some(entries) = cache.stable.get(room.room_id()) {
        stable.extend(entries.clone());
    }
    let mut out = stable;
    out.extend(legacy);
    out
}

async fn state_store_pack_contents(room: &Room, event_type: &str) -> BTreeMap<String, Value> {
    let events = match room.get_state_events(StateEventType::from(event_type.to_owned())).await {
        Ok(events) => events,
        Err(err) => {
            warn!("couldn't read {event_type} of {}: {err}", room.room_id());
            return BTreeMap::new();
        }
    };
    let mut out = BTreeMap::new();
    for raw in &events {
        let json = match raw {
            RawAnySyncOrStrippedState::Sync(raw) => raw.json().get(),
            RawAnySyncOrStrippedState::Stripped(raw) => raw.json().get(),
        };
        let Ok(event) = serde_json::from_str::<Value>(json) else { continue };
        let Some(state_key) = event.get("state_key").and_then(Value::as_str) else { continue };
        let Some(content) = event.get("content") else { continue };
        out.insert(state_key.to_owned(), content.clone());
    }
    out
}

async fn read_account_data(client: &Client, event_type: &str) -> Option<Value> {
    let raw = match client.account().account_data_raw(GlobalAccountDataEventType::from(event_type.to_owned())).await {
        Ok(raw) => raw?,
        Err(err) => {
            warn!("couldn't read {event_type}: {err}");
            return None;
        }
    };
    match serde_json::from_str(raw.json().get()) {
        Ok(value) => Some(value),
        Err(err) => {
            warn!("ignoring malformed {event_type}: {err}");
            None
        }
    }
}

async fn write_account_data(client: &Client, event_type: &str, value: &Value) -> Result<(), Problem> {
    let json = serde_json::value::to_raw_value(value)?;
    let raw = Raw::<AnyGlobalAccountDataEventContent>::from_json(json);
    client
        .account()
        .set_account_data_raw(GlobalAccountDataEventType::from(event_type.to_owned()), raw)
        .await?;
    Ok(())
}

// The SDK account-data getter reads the last sync, which can predate our previous PUT.
// Read the server while holding the write lock; only M_NOT_FOUND means a new document.
async fn editable(client: &Client, event_type: &str) -> Result<Value, Problem> {
    use ruma::api::{client::config::get_global_account_data, error::ErrorKind};
    let user = client.user_id().expect("signed in").to_owned();
    let request = get_global_account_data::v3::Request::new(user, event_type.to_owned().into());
    let content: Value = match client.send(request).await {
        Ok(response) => serde_json::from_str(response.account_data.json().get())?,
        Err(err) if matches!(err.client_api_error_kind(), Some(ErrorKind::NotFound)) => return Ok(json!({})),
        Err(err) => return Err(err.into()),
    };
    if !content.is_object() {
        return Err(problem!(tr!("the sticker pack is malformed")));
    }
    Ok(content)
}

fn object<'a>(value: &'a mut Value, key: &str) -> Result<&'a mut serde_json::Map<String, Value>, Problem> {
    value.as_object_mut().expect("checked account data").entry(key).or_insert_with(|| json!({}))
        .as_object_mut().ok_or_else(|| problem!(tr!("the sticker pack is malformed")))
}

async fn check_available(client: &Client, shortcode: &str) -> Result<Value, Problem> {
    let mut content = editable(client, OWN_PACK_TYPE).await?;
    if object(&mut content, "images")?.contains_key(shortcode) {
        return Err(problem!(tr!("the shortcode {shortcode} is already in use", shortcode)));
    }
    Ok(content)
}

fn validate_shortcode(shortcode: &str) -> Result<String, Problem> {
    let shortcode = shortcode.trim();
    if shortcode.is_empty() {
        return Err(problem!(tr!("a sticker needs a shortcode")));
    }
    if shortcode.len() > 100 || !shortcode.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')) {
        return Err(problem!(tr!("shortcodes can use up to 100 ASCII letters, digits, hyphens or underscores")));
    }
    Ok(shortcode.to_owned())
}

fn sanitize_shortcode(input: &str, body: &str) -> String {
    let source = if input.trim().is_empty() { body } else { input };
    let mut out = String::new();
    for c in source.trim().chars() {
        if out.len() >= 32 {
            break;
        }
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            out.extend(c.to_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() { "sticker".into() } else { out.to_owned() }
}

async fn add_own(client: &Client, path: &Path, shortcode: &str, body: &str) -> Result<Arc<str>, Problem> {
    let shortcode = validate_shortcode(shortcode)?;
    check_available(client, &shortcode).await?;
    let bytes = tokio::fs::read(path).await?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    if mime.type_() != mime_guess::mime::IMAGE {
        return Err(problem!(tr!("that file isn't an image")));
    }
    let dimensions = imagesize::blob_size(&bytes).map_err(|_| problem!(tr!("that image format isn't supported")))?;
    let size = u64::try_from(bytes.len()).ok();
    let upload = client.media().upload(&mime, bytes, None).await?;
    let url = upload.content_uri.to_string();

    let mut content = check_available(client, &shortcode).await?;
    let images = object(&mut content, "images")?;
    let body = body.trim();
    let body = if body.is_empty() { shortcode.as_str() } else { body };
    let mut info = serde_json::Map::new();
    if let Ok(width) = u32::try_from(dimensions.width) {
        info.insert("w".into(), json!(width));
    }
    if let Ok(height) = u32::try_from(dimensions.height) {
        info.insert("h".into(), json!(height));
    }
    if let Some(size) = size {
        info.insert("size".into(), json!(size));
    }
    info.insert("mimetype".into(), json!(mime.essence_str()));
    let mut image = serde_json::Map::new();
    image.insert("url".into(), json!(url));
    image.insert("body".into(), json!(body));
    image.insert("info".into(), Value::Object(info));
    images.insert(shortcode.clone(), Value::Object(image));
    write_account_data(client, OWN_PACK_TYPE, &content).await?;
    Ok(Arc::from(shortcode))
}

async fn add_from_sticker(client: &Client, sticker: &Sticker) -> Result<Arc<str>, Problem> {
    let url = mxc(&sticker.url).ok_or_else(|| problem!(tr!("the sticker has no valid image")))?;
    let mut content = editable(client, OWN_PACK_TYPE).await?;
    let images = object(&mut content, "images")?;
    let base = sanitize_shortcode(&sticker.shortcode, &sticker.body);
    let mut shortcode = base.clone();
    let mut suffix = 2;
    while images.contains_key(&shortcode) {
        shortcode = format!("{base}-{suffix}");
        suffix += 1;
    }
    let body = sticker.body.trim();
    let body = if body.is_empty() { shortcode.as_str() } else { body };
    let mut info = serde_json::Map::new();
    if let Some(width) = sticker.width.filter(|width| *width > 0) {
        info.insert("w".into(), json!(width));
    }
    if let Some(height) = sticker.height.filter(|height| *height > 0) {
        info.insert("h".into(), json!(height));
    }
    if let Some(size) = sticker.size {
        info.insert("size".into(), json!(size));
    }
    if let Some(mime) = sticker.mimetype.as_deref().map(str::trim).filter(|mime| !mime.is_empty()) {
        info.insert("mimetype".into(), json!(mime));
    }
    let mut image = serde_json::Map::new();
    image.insert("url".into(), json!(url));
    image.insert("body".into(), json!(body));
    if !info.is_empty() {
        image.insert("info".into(), Value::Object(info));
    }
    images.insert(shortcode.clone(), Value::Object(image));
    write_account_data(client, OWN_PACK_TYPE, &content).await?;
    Ok(Arc::from(shortcode))
}

async fn edit_own(client: &Client, shortcode: &str, new_shortcode: &str, body: &str) -> Result<(), Problem> {
    // Existing packs can contain legacy Unicode shortcodes. A description edit keeps the key.
    let new_shortcode = if shortcode == new_shortcode { shortcode.to_owned() } else { validate_shortcode(new_shortcode)? };
    let mut content = editable(client, OWN_PACK_TYPE).await?;
    let images = object(&mut content, "images")?;
    let Some(mut image) = images.remove(shortcode) else {
        return Err(problem!(tr!("that sticker is no longer in your pack")));
    };
    if new_shortcode != shortcode && images.contains_key(&new_shortcode) {
        return Err(problem!(tr!("the shortcode {shortcode} is already in use", shortcode = new_shortcode)));
    }
    let Some(object) = image.as_object_mut() else {
        return Err(problem!(tr!("that sticker is malformed")));
    };
    let body = body.trim();
    let body = if body.is_empty() { new_shortcode.as_str() } else { body };
    object.insert("body".into(), json!(body));
    images.insert(new_shortcode.clone(), image);
    write_account_data(client, OWN_PACK_TYPE, &content).await?;
    Ok(())
}

async fn remove_own(client: &Client, shortcode: &str) -> Result<(), Problem> {
    let mut content = editable(client, OWN_PACK_TYPE).await?;
    let images = object(&mut content, "images")?;
    if images.remove(shortcode).is_none() {
        return Ok(());
    }
    write_account_data(client, OWN_PACK_TYPE, &content).await
}

async fn rename_pack(client: &Client, name: &str) -> Result<(), Problem> {
    let name = name.trim();
    if name.is_empty() {
        return Err(problem!(tr!("a pack needs a name")));
    }
    let mut content = editable(client, OWN_PACK_TYPE).await?;
    let pack = object(&mut content, "pack")?;
    pack.insert("display_name".into(), json!(name));
    write_account_data(client, OWN_PACK_TYPE, &content).await
}

async fn set_room_pack_enabled(client: &Client, room: &str, state_key: &str, enabled: bool) -> Result<(), Problem> {
    let room_id = RoomId::parse(room).map_err(|_| problem!(tr!("unknown room")))?;
    for event_type in [ROOM_PACKS_TYPE, STABLE_ROOM_PACKS_TYPE] {
        let mut content = editable(client, event_type).await?;
        let rooms = object(&mut content, "rooms")?;
        if enabled {
            let entry = rooms.entry(room_id.as_str().to_owned()).or_insert_with(|| json!({}));
            let keys = entry.as_object_mut().ok_or_else(|| problem!(tr!("the sticker pack is malformed")))?;
            keys.entry(state_key).or_insert_with(|| json!({}));
        } else if let Some(Value::Object(keys)) = rooms.get_mut(room_id.as_str()) {
            keys.remove(state_key);
            if keys.is_empty() {
                rooms.remove(room_id.as_str());
            }
        }
        write_account_data(client, event_type, &content).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_packs_defensively() {
        let content = json!({
            "images": {
                "good": {"url": "mxc://example.org/good", "body": "Good", "info": {"w": 32, "h": 48, "size": 100, "mimetype": "image/png"}},
                "bad-url": {"url": 5},
                "not-mxc": {"url": "https://example.org/x.png"},
                "empty": {},
            },
            "pack": {"display_name": " Test ", "usage": ["sticker"]},
        });
        let pack = parse_pack(Some(&content), PackOrigin::Own);
        assert_eq!(&*pack.name, "Test");
        assert_eq!(pack.stickers.len(), 1);
        let sticker = &pack.stickers[0];
        assert_eq!((&*sticker.shortcode, &*sticker.body), ("good", "Good"));
        assert_eq!((sticker.width, sticker.height, sticker.size), (Some(32), Some(48), Some(100)));
        assert_eq!(sticker.mimetype.as_deref(), Some("image/png"));
        assert_eq!(pack.usage, StickerUsage { sticker: true, emoticon: false });

        let absent = parse_pack(Some(&json!({"images": {"a": {"url": "mxc://example.org/a"}}})), PackOrigin::Own);
        assert_eq!(absent.usage, StickerUsage::BOTH);
        assert_eq!(&*absent.stickers[0].body, "a");

        let emotes = parse_pack(Some(&json!({"pack": {"usage": ["emoticon"]}})), PackOrigin::Own);
        assert_eq!(emotes.usage, StickerUsage { sticker: false, emoticon: true });
        let nonsense = parse_pack(Some(&json!({"images": "nope", "pack": {"usage": "nope"}})), PackOrigin::Own);
        assert_eq!(nonsense.usage, StickerUsage::BOTH);
        assert!(nonsense.stickers.is_empty());
    }

    #[test]
    fn parses_enabled_rooms_defensively() {
        let value = json!({
            "rooms": {
                "!ok:example.org": {"": {}, "pack": null},
                "not-a-room": {"": {}},
                "!empty:example.org": {},
                "!bad:example.org": "nope",
            },
            "unknown": true,
        });
        let rooms = parse_enabled_rooms(Some(&value));
        assert_eq!(rooms.len(), 1);
        let (room, keys) = rooms.iter().next().expect("one room");
        assert_eq!(room.as_str(), "!ok:example.org");
        assert!(keys.contains("") && keys.contains("pack"));
        assert!(parse_enabled_rooms(Some(&json!({"rooms": 42}))).is_empty());
    }

    #[test]
    fn serializes_reply_and_thread_relations() {
        let sticker = Sticker {
            shortcode: "cat".into(),
            body: "Cat".into(),
            url: "mxc://example.org/cat".into(),
            media: MediaRef::preview("mxc://example.org/cat"),
            width: Some(64),
            height: Some(32),
            size: Some(123),
            mimetype: Some("image/png".into()),
        };
        let room_reply = sticker_content(&sticker, Some("$reply"), None).expect("room reply");
        let json = serde_json::to_value(AnyMessageLikeEventContent::Sticker(room_reply)).expect("json");
        assert_eq!(json["m.relates_to"]["m.in_reply_to"]["event_id"], "$reply");
        assert_eq!(json["info"]["w"], 64);
        assert_eq!(json["info"]["h"], 32);
        assert_eq!(json["info"]["size"], 123);
        assert_eq!(json["info"]["mimetype"], "image/png");
        let thread_reply = sticker_content(&sticker, Some("$reply"), Some("$root")).expect("thread reply");
        let json = serde_json::to_value(AnyMessageLikeEventContent::Sticker(thread_reply)).expect("json");
        assert_eq!(json["m.relates_to"]["rel_type"], "m.thread");
        assert_eq!(json["m.relates_to"]["event_id"], "$root");
        assert_eq!(json["m.relates_to"]["m.in_reply_to"]["event_id"], "$reply");
        let thread_plain = sticker_content(&sticker, None, Some("$root")).expect("thread plain");
        assert!(thread_plain.relates_to.is_none());
    }

    #[tokio::test]
    async fn edits_read_the_last_put_without_sync_and_abort_on_read_failure() {
        use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::{method, path, path_regex}};
        let server = MockServer::start().await;
        for (at, answer) in [
            ("versions", json!({ "versions": ["v1.11"] })),
            ("v3/login", json!({ "user_id": "@ann:x", "access_token": "token", "device_id": "DEVICE" })),
        ] {
            Mock::given(path(format!("/_matrix/client/{at}"))).respond_with(ResponseTemplate::new(200).set_body_json(answer)).mount(&server).await;
        }
        crate::init_tls();
        let client = Client::builder().homeserver_url(server.uri()).build().await.unwrap();
        client.matrix_auth().login_username("ann", "password").await.unwrap();
        let doc = Arc::new(Mutex::new(json!({"images": {"cat": {"url":"mxc://x/a"}}})));
        let read = doc.clone();
        Mock::given(method("GET")).and(path_regex(".*/account_data/.*")).respond_with(move |_: &Request| {
            let value = read.lock().unwrap();
            if value.is_null() { ResponseTemplate::new(403).set_body_json(json!({"errcode":"M_FORBIDDEN","error":"denied"})) }
            else { ResponseTemplate::new(200).set_body_json(&*value) }
        }).mount(&server).await;
        let write = doc.clone();
        Mock::given(method("PUT")).and(path_regex(".*/account_data/.*")).respond_with(move |req: &Request| {
            *write.lock().unwrap() = req.body_json().unwrap();
            ResponseTemplate::new(200).set_body_json(json!({}))
        }).expect(2).mount(&server).await;
        rename_pack(&client, "Pets").await.unwrap();
        edit_own(&client, "cat", "kitty", "Cat").await.unwrap();
        assert_eq!(doc.lock().unwrap()["pack"]["display_name"], "Pets");
        let error = add_own(&client, Path::new("absent"), "kitty", "Cat").await.unwrap_err();
        assert!(error.log.contains("already in use"));
        for invalid in [json!([]), json!({"pack":false}), Value::Null] {
            *doc.lock().unwrap() = invalid;
            assert!(rename_pack(&client, "Other").await.is_err());
        }
        server.verify().await;
    }

    #[tokio::test]
    async fn a_slow_initial_state_response_cannot_replace_a_synced_pack() {
        use wiremock::{Mock, Request, ResponseTemplate, matchers::path_regex};

        let (server, room) = crate::engine::test_room(Vec::new()).await;
        let cache = Arc::new(Mutex::new(PackCache::default()));
        let synced = cache.clone();
        let id = room.room_id().to_owned();
        Mock::given(path_regex(".*/state$")).respond_with(move |_: &Request| {
            synced.lock().unwrap().legacy.entry(id.clone()).or_default().insert("cat".into(), json!({"name": "new"}));
            ResponseTemplate::new(200).set_body_json(json!([
                {"type": ROOM_PACK_STATE_TYPE, "state_key": "cat", "content": {"name": "old"}},
                {"type": ROOM_PACK_STATE_TYPE, "state_key": "dog", "content": {"name": "other"}}
            ]))
        }).expect(1).mount(&server).await;
        let mut fetched = HashSet::new();
        for _ in 0..2 {
            let contents = room_pack_contents(&room, &cache, &mut fetched).await;
            assert_eq!(contents["cat"]["name"], "new");
            assert_eq!(contents["dog"]["name"], "other");
        }
    }

    #[test]
    fn sanitizes_shortcodes() {
        assert_eq!(sanitize_shortcode("", "Party Parrot!"), "party-parrot");
        assert_eq!(sanitize_shortcode("Hello World", ""), "hello-world");
        assert_eq!(sanitize_shortcode("", "!!!"), "sticker");
        assert!(validate_shortcode("").is_err());
        assert!(validate_shortcode("a b").is_err());
        assert!(validate_shortcode(&"あ".repeat(22)).is_err());
        assert!(validate_shortcode(&"a".repeat(101)).is_err());
        assert!(validate_shortcode(&"a-9_".repeat(25)).is_ok());
        assert_eq!(validate_shortcode(" ok ").unwrap(), "ok");
    }
}
