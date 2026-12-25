//! Shared places: the timeline's map cards, the dialogs showing and sharing a place, and the
//! banners while this device shares its live location.
//!
//! Loading a map tells its server which place is looked at, so no tile is asked for until the
//! user has allowed maps on this computer.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    sync::Arc,
    time::Duration,
};

use ferrune_core::{
    Command, LiveLocationRequest, LocationRequest, LocationUpdate, MapRequest, MapSource, Sharing,
    geo::{Camera, PlacedTile, Place, TileId},
    vm::{Content, EventRow, LiveLocation, Location},
};
use ferrune_l10n::{Msg, msg, tr, trn};
use rune::{
    Color, Cursor, Cx, Drag, El, Key, KeyEvent, MagnifyEvent, Phase, Pixels, TextEdit, Tx, WheelEvent, col, el, icon,
    image::Image, row, text,
};
use rune_kit::Dialog;

use crate::{
    app::{ComposerMode, RoomView, Session, State, event},
    icons,
    locator::Locator,
    theme::{Theme, font},
    ui::{
        composer, time,
        widgets::{self, Kind, avatar, button_disabled, field, icon_button},
    },
};

const CARD_W: f32 = 360.0;
const CARD_MAP_H: f32 = 180.0;
const DIALOG_W: f32 = 600.0;
/// The dialogs' map: their width less Kit's body padding.
const MAP: [f32; 2] = [DIALOG_W - 40.0, 320.0];
/// Close enough to read street names.
const PLACE_ZOOM: f64 = 15.0;
/// Live share lengths: the duration, the English label its element key keeps, and its message.
const DURATIONS: [(Duration, &str, Msg); 3] = [
    (Duration::from_secs(15 * 60), "15 minutes", msg!("15 minutes")),
    (Duration::from_secs(3600), "1 hour", msg!("1 hour")),
    (Duration::from_secs(8 * 3600), "8 hours", msg!("8 hours")),
];

#[derive(Default)]
pub struct LocationState {
    dialog: Option<Open>,
    source: Source,
    /// The engine has been asked for `source`.
    asked: Cell<bool>,
    tiles: Tiles,
    /// The rooms this device is sharing its live location in.
    sharing: Arc<[Sharing]>,
    /// A live share waiting for the first position, or for the engine to start it.
    starting: Option<Starting>,
    locator: Option<Locator>,
    /// The OS has a location service.
    can_locate: bool,
    /// The locator is running.
    locating: bool,
    expiry: RefCell<Option<Expiry>>,
}

/// When the live shares in version `version` of a room's timeline end.
struct Expiry {
    room: Arc<str>,
    version: u64,
    ends: Vec<i64>,
}

#[derive(Default)]
enum Source {
    #[default]
    Unknown,
    Ready(MapSource),
    Failed(String),
}

struct Starting {
    room: Arc<str>,
    duration: Duration,
    sent: bool,
}

#[expect(clippy::large_enum_variant, reason = "at most one dialog exists at a time")]
enum Open {
    /// The place shared by event row `row` of the view `view`.
    Place { view: Arc<str>, row: Arc<str>, map: Map },
    Share(Share),
}

struct Share {
    view: Arc<str>,
    map: Map,
    /// What will be shared, and whether it is where this computer is.
    place: Option<(Place, bool)>,
    entry: TextEdit,
    /// Waiting for this computer's position.
    locating: bool,
    /// Whether the room lets this user share a live location; `None` until the engine answered,
    /// and in threads, which can't hold one.
    live_allowed: Option<bool>,
    duration: Duration,
}

/// An interactive map's view of the world.
struct Map {
    camera: Camera,
    /// The camera when the drag under way began.
    grab: Option<Camera>,
    /// Keep the shown place in the middle until the user moves the map.
    follow: bool,
}

impl Map {
    fn new(camera: Camera) -> Self {
        Self { camera, grab: None, follow: true }
    }

    /// Where the map looks, given the place it follows.
    fn view(&self, place: Option<Place>) -> Camera {
        match place {
            Some(place) if self.follow => Camera::new(place, self.camera.zoom()),
            _ => self.camera,
        }
    }
}

/// Decoded map tiles, least recently drawn first out.
#[derive(Default)]
struct Tiles {
    slots: RefCell<HashMap<TileId, Slot>>,
    /// Counts loaded tiles, as the clock of [`Slot::Ready::used`].
    loaded: Cell<u64>,
}

enum Slot {
    Pending,
    /// `image` is the decode behind `pixels`, which stay blank until it is done.
    Ready { pixels: Pixels, _image: Option<Image>, used: Cell<u64> },
    Failed,
}

/// About 64 MB of pixels, several screens' worth.
const MAX_TILES: usize = 256;
/// How many levels up a stand-in for a loading tile is looked for.
const STAND_INS: u8 = 4;

impl Tiles {
    fn ready(&self, tile: TileId) -> Option<Pixels> {
        match self.slots.borrow().get(&tile)? {
            Slot::Ready { pixels, used, .. } => {
                used.set(self.loaded.get());
                Some(pixels.clone())
            }
            Slot::Pending | Slot::Failed => None,
        }
    }

    /// The tile's pixels, asking the engine for them the first time.
    fn pixels(&self, s: &State, tile: TileId) -> Option<Pixels> {
        let missing = !self.slots.borrow().contains_key(&tile);
        if missing && s.engine.is_some() {
            self.slots.borrow_mut().insert(tile, Slot::Pending);
            s.send(Command::Map(MapRequest::Tile(tile)));
        }
        self.ready(tile)
    }

    /// The nearest loaded tile above `tile`, and which part of it `tile` is: its scale and its
    /// column and row at that scale.
    fn stand_in(&self, tile: TileId) -> Option<(Pixels, u32, [u32; 2])> {
        (1..=STAND_INS.min(tile.z)).find_map(|up| {
            let parent = TileId { z: tile.z - up, x: tile.x >> up, y: tile.y >> up };
            let part = [tile.x - (parent.x << up), tile.y - (parent.y << up)];
            Some((self.ready(parent)?, 1 << up, part))
        })
    }

    fn insert(&mut self, tile: TileId, slot: impl FnOnce(Cell<u64>) -> Slot) {
        let loaded = self.loaded.get() + 1;
        self.loaded.set(loaded);
        let slots = self.slots.get_mut();
        slots.insert(tile, slot(Cell::new(loaded)));
        if slots.len() > MAX_TILES {
            let mut ready: Vec<(u64, TileId)> = slots
                .iter()
                .filter_map(|(tile, slot)| match slot {
                    Slot::Ready { used, .. } => Some((used.get(), *tile)),
                    _ => None,
                })
                .collect();
            ready.sort_unstable_by_key(|(used, _)| *used);
            for (_, tile) in ready.into_iter().take(MAX_TILES / 4) {
                slots.remove(&tile);
            }
        }
    }

    /// Forgets failures, so the tiles are asked for again.
    fn retry(&mut self) {
        self.slots.get_mut().retain(|_, slot| !matches!(slot, Slot::Failed));
    }
}

fn state(s: &mut State) -> Option<&mut LocationState> {
    s.session_mut().map(|session| &mut session.features.location)
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn apply(s: &mut State, update: LocationUpdate, _tx: &mut Tx) {
    let image = match &update {
        LocationUpdate::Tile { image: Ok(bytes), .. } => s.images.cache().map(|cache| cache.load(bytes.clone())),
        _ => None,
    };
    let Some(state) = state(s) else { return };
    match update {
        LocationUpdate::Map(Ok(source)) => state.source = Source::Ready(source),
        LocationUpdate::Map(Err(err)) => state.source = Source::Failed(err),
        LocationUpdate::Tile { tile, image: result } => {
            if let Err(err) = result {
                tracing::debug!("a map tile failed: {err}");
            }
            state.tiles.insert(tile, |used| match image {
                Some(image) => Slot::Ready { pixels: image.pixels().clone(), _image: Some(image), used },
                None => Slot::Failed,
            });
        }
        LocationUpdate::LiveAllowed { room, allowed } => {
            if let Some(Open::Share(share)) = &mut state.dialog
                && share.view == room
            {
                share.live_allowed = Some(allowed);
            }
        }
        LocationUpdate::Sharing(sharing) => {
            state.sharing = sharing;
            if state.starting.as_ref().is_some_and(|starting| starting.sent) {
                state.starting = None;
            }
            run_locator(s);
        }
    }
}

/// The OS has a location service.
pub fn available(s: &mut State) {
    if let Some(state) = state(s) {
        state.can_locate = true;
    }
}

/// This computer is at `place`.
pub fn located(s: &mut State, place: Place) {
    let Some(state) = state(s) else { return };
    if let Some(Open::Share(share)) = &mut state.dialog
        && std::mem::take(&mut share.locating)
    {
        share.place = Some((place, true));
        share.map = Map::new(Camera::new(place, PLACE_ZOOM));
        share.entry.replace_text("");
    }
    let start = match &mut state.starting {
        Some(starting) if !starting.sent => {
            starting.sent = true;
            Some(LiveLocationRequest::Start { room: starting.room.clone(), duration: starting.duration })
        }
        _ => None,
    };
    if start.is_some() || !state.sharing.is_empty() {
        s.send(Command::LiveLocation(LiveLocationRequest::Position(place)));
    }
    if let Some(start) = start {
        s.send(Command::LiveLocation(start));
    }
    run_locator(s);
}

/// This computer's position isn't known; when `fatal`, it won't be without the user's help.
pub fn not_located(s: &mut State, message: &str, fatal: bool) {
    let Some(state) = state(s) else { return };
    let mut waiting = state.starting.take_if(|starting| !starting.sent).is_some();
    if let Some(Open::Share(share)) = &mut state.dialog {
        waiting |= std::mem::take(&mut share.locating);
    }
    let stop = if fatal { state.sharing.clone() } else { Arc::default() };
    for sharing in stop.iter() {
        s.send(Command::LiveLocation(LiveLocationRequest::Stop(sharing.room.clone())));
    }
    if waiting || !stop.is_empty() {
        s.toast(message, true);
    }
    run_locator(s);
}

/// Has the OS measure positions exactly while something needs them.
fn run_locator(s: &mut State) {
    let app = s.desktop.app();
    let Some(state) = state(s) else { return };
    let wanted = state.starting.is_some()
        || state.sharing.iter().any(|sharing| !sharing.stopping)
        || matches!(&state.dialog, Some(Open::Share(share)) if share.locating);
    if wanted == state.locating {
        return;
    }
    if state.locator.is_none() {
        state.locator = app.map(Locator::new);
    }
    if let Some(locator) = &mut state.locator {
        if wanted { locator.start() } else { locator.stop() }
        state.locating = wanted;
    }
}

/// Rebuilds the window when a live share in the open room runs out, which no event tells.
pub fn wake_at_expiry(s: &State, cx: &Cx<State>) {
    let Some(session) = s.session() else { return };
    let Some(room) = &session.room else { return };
    let mut expiry = session.features.location.expiry.borrow_mut();
    if expiry.as_ref().is_none_or(|e| e.room != room.id || e.version != room.version) {
        let ends = room.items.iter().filter_map(|row| match &event(row)?.content {
            Content::LiveLocation(share) if share.live => Some(share.until),
            _ => None,
        });
        *expiry = Some(Expiry { room: room.id.clone(), version: room.version, ends: ends.collect() });
    }
    let now = cx.unix_ms();
    let next = expiry.as_ref().and_then(|e| e.ends.iter().copied().filter(|end| *end > now).min());
    if let Some(next) = next {
        cx.wake_at_unix(next);
    }
}

/// The composer's location button; `None` hides it.
pub fn button(t: &Theme, view: &RoomView) -> Option<El> {
    let id = view.id.clone();
    let key = if view.is_thread { "thread-location" } else { "location" };
    Some(icon_button(t, key, &icons::LOCATION_PIN, tr!("Share location"), 32.0).on_press(move |s: &mut State| open_share(s, id.clone())))
}

fn open_share(s: &mut State, view: Arc<str>) {
    let app = s.desktop.app();
    let Some(session) = s.session_mut() else { return };
    let in_room = session.room.as_ref().is_some_and(|room| room.id == view);
    let state = &mut session.features.location;
    if state.locator.is_none() {
        state.locator = app.map(Locator::new);
    }
    state.tiles.retry();
    state.dialog = Some(Open::Share(Share {
        view: view.clone(),
        map: Map::new(Camera::world()),
        place: None,
        entry: TextEdit::default(),
        locating: false,
        live_allowed: None,
        duration: DURATIONS[0].0,
    }));
    if in_room {
        s.send(Command::LiveLocation(LiveLocationRequest::Check(view)));
    }
}

fn open_place(s: &mut State, view: Arc<str>, row: Arc<str>) {
    let Some(state) = state(s) else { return };
    state.tiles.retry();
    // Following the place, the camera only tells how close to look.
    let camera = Camera::new(Place::from_world([0.5, 0.5]), PLACE_ZOOM);
    state.dialog = Some(Open::Place { view, row, map: Map::new(camera) });
}

fn close(s: &mut State, tx: &mut Tx) {
    let dialog = state(s).and_then(|state| state.dialog.take());
    run_locator(s);
    if let Some(Open::Share(share)) = dialog {
        composer::refocus(s, &share.view, tx);
    }
}

fn share_mut(s: &mut State) -> Option<&mut Share> {
    match &mut state(s)?.dialog {
        Some(Open::Share(share)) => Some(share),
        _ => None,
    }
}

/// The event row the place dialog shows, while it is still there.
fn shown<'a>(session: &'a Session, view: &str, row: &str) -> Option<&'a EventRow> {
    let room = session.room.as_ref()?;
    let view = if *room.id == *view { room } else { room.right.thread.as_deref().filter(|thread| *thread.id == *view)? };
    view.items.iter().rev().find_map(|item| event(item).filter(|event| *event.id == *row))
}

fn place_of(event: &EventRow) -> Option<Place> {
    match &event.content {
        Content::Location(shared) => shared.place,
        Content::LiveLocation(share) => share.place,
        _ => None,
    }
}

// The timeline's cards

/// A shared place in the timeline.
pub fn content(s: &State, t: &Theme, view: &RoomView, event: &EventRow, shared: &Location) -> El {
    let Some(place) = shared.place else {
        let line = if shared.own {
            tr!("Shared their location: {body}", body = shared.body.as_ref())
        } else {
            tr!("Shared a location: {body}", body = shared.body.as_ref())
        };
        return super::message::muted_line(t, &icons::LOCATION_PIN, &line);
    };
    let details = col()
        .grow(1.0)
        .shrink()
        .child(text(title(event)).font(font::BODY_MD_SEMI).color(t.text_primary).truncate())
        .child(text(place.coordinates()).font(font::BODY_SM).color(t.text_secondary).truncate());
    card(t, event).child(card_map(s, t, view, event, place)).child(details_row(t, view, event, details))
}

/// Someone's live location in the timeline, moving with every update until it ends.
pub fn live(s: &State, t: &Theme, view: &RoomView, event: &EventRow, share: &LiveLocation) -> El {
    let is_live = share.is_live(now());
    let updated = share.updated.map(|ts| tr!("Last updated at {time}", time = time::clock(ts)));
    let status = if is_live {
        tr!("Live until {time}", time = time::clock(share.until))
    } else {
        tr!("Live location ended").into()
    };
    let details = col()
        .grow(1.0)
        .shrink()
        .child(text(title(event)).font(font::BODY_MD_SEMI).color(t.text_primary).truncate())
        .child(
            text(status).role("status").font(font::BODY_SM_MEDIUM).color(if is_live { t.text_accent } else { t.text_secondary }).truncate(),
        )
        .children(updated.map(|line| text(line).font(font::BODY_SM).color(t.text_secondary).truncate()));
    let card = card(t, event);
    // Where someone was isn't shown any longer than they agreed to, as in Element.
    if !is_live {
        let badge = el().size(40.0, 40.0).radius(20.0).fill(t.bg_canvas).center().child(icon(&icons::LOCATION_PIN, 22.0).color(t.icon_tertiary));
        return card.child(row().w_full().padding(12.0).gap(12.0).center_y().child(badge).child(details));
    }
    let map = match share.place {
        Some(place) => card_map(s, t, view, event, place),
        None => col()
            .w_full()
            .h(CARD_MAP_H)
            .center()
            .fill(t.bg_subtle_secondary)
            .child(text(tr!("Waiting for the first position…")).font(font::BODY_SM).color(t.text_secondary)),
    };
    let mut footer = if share.place.is_some() { details_row(t, view, event, details) } else { row().w_full().padding(12.0).child(details) };
    if event.own {
        footer = row().w_full().center_y().pr(12.0).child(footer.grow(1.0).shrink()).child(stop_button(t, &format!("{}-stop", event.id), &view.id));
    }
    card.child(map).child(footer)
}

fn title(event: &EventRow) -> String {
    match &event.content {
        Content::Location(Location { description: Some(description), .. })
        | Content::LiveLocation(LiveLocation { description: Some(description), .. }) => description.to_string(),
        Content::Location(Location { own: false, .. }) => tr!("Pinned location").into(),
        Content::LiveLocation(_) => tr!("{name}'s live location", name = event.sender_name.as_ref()),
        _ => tr!("{name}'s location", name = event.sender_name.as_ref()),
    }
}

fn card(t: &Theme, event: &EventRow) -> El {
    col()
        .key(format!("{}-place", event.id))
        .role("group")
        .label(title(event))
        // Its own width where there is room: a message bubble is only as wide as what it holds.
        .w(CARD_W)
        .max_w_full()
        .radius(12.0)
        .clip_rounded(12.0)
        .fill(t.bg_subtle_secondary)
        .border(1.0, t.separator)
}

/// The words below a card's map, which open the place too.
fn details_row(t: &Theme, view: &RoomView, event: &EventRow, details: El) -> El {
    let (view, row_id) = (view.id.clone(), event.id.clone());
    row()
        .key(format!("{}-place-details", event.id))
        .role("button")
        .label(tr!("Open {title}", title = title(event)))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .center_y()
        .hover_fill(t.bg_tertiary_hovered)
        .child(details)
        .on_press(move |s: &mut State| open_place(s, view.clone(), row_id.clone()))
}

fn card_map(s: &State, t: &Theme, view: &RoomView, event: &EventRow, place: Place) -> El {
    let key = format!("{}-map", event.id);
    let camera = Camera::new(place, PLACE_ZOOM);
    let map = canvas(s, t, &key, camera, [CARD_W, CARD_MAP_H], Some((place, marker(s, t, event)))).w_full().h(CARD_MAP_H);
    if !s.desktop.prefs.maps {
        return map;
    }
    let (view, row_id) = (view.id.clone(), event.id.clone());
    // The details below are the same button for the keyboard and screen readers.
    map.cursor(Cursor::Pointer).on_background_press(move |s: &mut State| open_place(s, view.clone(), row_id.clone()))
}

/// What stands at an event's place: a pin, or the face of whoever is there.
fn marker(s: &State, t: &Theme, event: &EventRow) -> El {
    if matches!(&event.content, Content::Location(shared) if !shared.own) {
        return pin(t);
    }
    let ring = if matches!(event.content, Content::LiveLocation(_)) { t.bg_accent } else { t.bg_canvas };
    let face = avatar(s, t, &event.sender, &event.sender_name, event.sender_avatar.as_ref(), 32.0);
    el().absolute(-19.0, -19.0).size(38.0, 38.0).radius(19.0).center().fill(ring).shadow(1.0, 6.0, Color::BLACK.alpha(0.3)).child(face)
}

/// A pin with its tip on the place.
fn pin(t: &Theme) -> El {
    // The glyph's tip is at (12, 21.3) of its 24-point square.
    icon(&icons::LOCATION_PIN_SOLID, 40.0).color(t.icon_accent).absolute(-20.0, -35.5).drop_shadow(0.0, 1.0, 3.0, Color::BLACK.alpha(0.35))
}

// Maps

/// A map looking through `camera`, `size` points at most, with a marker at a place. Until the
/// user allows maps it asks for that instead.
fn canvas(s: &State, t: &Theme, key: &str, camera: Camera, size: [f32; 2], marker: Option<(Place, El)>) -> El {
    let frame = el().key(key).label(tr!("Map")).clip_rounded(0.0).fill(t.bg_subtle_primary);
    let Some(state) = s.session().map(|session| &session.features.location) else { return frame };
    if !s.desktop.prefs.maps {
        return frame.role("group").center().child(consent(t, key));
    }
    let source = match &state.source {
        Source::Ready(source) => source,
        Source::Unknown => {
            if !state.asked.replace(true) {
                s.send(Command::Map(MapRequest::Open));
            }
            return frame.role("group");
        }
        Source::Failed(err) => return frame.role("group").center().child(broken(t, key, err)),
    };
    let tiles = camera.tiles(size[0].into(), size[1].into(), source.tile_size.into(), source.max_level);
    let mut world = el().absolute_frac(0.5, 0.5).size(0.0, 0.0).a11y_hidden().children(tiles.filter_map(|placed| tile(s, state, placed)));
    if let Some((place, marker)) = marker {
        let [x, y] = camera.offset(place);
        world = world.child(el().absolute(x as f32, y as f32).size(0.0, 0.0).child(marker));
    }
    frame.role("group").child(world).child(credit(t, key, source))
}

/// One tile, or the part of a coarser one standing in for it while it loads.
fn tile(s: &State, state: &LocationState, placed: PlacedTile) -> Option<El> {
    let PlacedTile { tile, x, y, size } = placed;
    // Whole points on every edge, so neighbours meet without a seam.
    let (left, top) = (x.round(), y.round());
    let (width, height) = (((x + size).round() - left) as f32, ((y + size).round() - top) as f32);
    let frame = el().absolute(left as f32, top as f32).size(width, height);
    if let Some(pixels) = state.tiles.pixels(s, tile) {
        return Some(frame.pixels(&pixels));
    }
    let (pixels, scale, [column, row]) = state.tiles.stand_in(tile)?;
    let part = el()
        .absolute(-(column as f32) * width, -(row as f32) * height)
        .size(width * scale as f32, height * scale as f32)
        .pixels(&pixels);
    Some(frame.clip_rounded(0.0).child(part))
}

fn consent(t: &Theme, key: &str) -> El {
    col()
        .w_full()
        .center()
        .gap(8.0)
        .px(16.0)
        .child(widgets::button(t, &format!("{key}-show"), tr!("Show map"), Kind::Secondary, false).on_press(|s: &mut State, tx: &mut Tx| {
            s.desktop.update(|prefs| prefs.maps = true, tx);
        }))
        .child(
            text(tr!("The map's server will see which places you look at. You can change this in Settings > Preferences."))
                .font(font::BODY_SM)
                .color(t.text_secondary)
                .align(rune::Align::Center)
                .wrap()
                .max_w(300.0),
        )
}

fn broken(t: &Theme, key: &str, err: &str) -> El {
    col()
        .w_full()
        .center()
        .gap(8.0)
        .px(16.0)
        .child(text(tr!("Couldn't load the map")).role("status").font(font::BODY_SM_SEMI).color(t.text_primary).help(err))
        .child(widgets::button(t, &format!("{key}-retry"), tr!("Try again"), Kind::Secondary, false).on_press(|s: &mut State| {
            if let Some(state) = state(s) {
                state.source = Source::Unknown;
                state.asked.set(false);
                state.tiles.retry();
            }
        }))
}

/// The map makers' credit, which their licences want on every map.
fn credit(t: &Theme, key: &str, source: &MapSource) -> El {
    let label = text(source.attribution.as_ref()).font(font::BODY_XS).color(t.text_primary).truncate();
    let credit = row().key(format!("{key}-credit")).pin(None, None, Some(0.0), Some(0.0)).max_w_full().px(6.0).py(1.0).fill(t.bg_canvas.alpha(0.8)).child(label);
    match source.attribution_url.clone() {
        Some(url) => credit
            .role("link")
            .label(source.attribution.as_ref())
            .focusable(true)
            .cursor(Cursor::Pointer)
            .on_press(move |_: &mut State, tx: &mut Tx| drop(tx.open_url(&url))),
        None => credit,
    }
}

/// The map of the open dialog and the place it follows.
fn dialog_map(s: &mut State) -> Option<(&mut Map, Option<Place>)> {
    let session = s.session_mut()?;
    let followed = match &session.features.location.dialog {
        Some(Open::Place { view, row, .. }) => shown(session, view, row).and_then(place_of),
        _ => None,
    };
    match &mut session.features.location.dialog {
        Some(Open::Place { map, .. }) => Some((map, followed)),
        Some(Open::Share(share)) => Some((&mut share.map, None)),
        None => None,
    }
}

/// Moves the open dialog's map, and with it the pin being placed.
fn look(s: &mut State, change: impl FnOnce(&mut Camera)) {
    let Some((map, followed)) = dialog_map(s) else { return };
    let mut camera = map.view(followed);
    change(&mut camera);
    map.camera = camera;
    map.follow = false;
    if let Some(share) = share_mut(s) {
        share.place = Some((share.map.camera.centre(), false));
        share.locating = false;
        share.entry.replace_text("");
        run_locator(s);
    }
}

/// Zooms the open dialog's map. A map that follows a place or carries a pin keeps its middle;
/// otherwise what is `x`, `y` points from the middle stays under the pointer.
fn zoom(s: &mut State, levels: f64, x: f32, y: f32) {
    let Some((map, followed)) = dialog_map(s) else { return };
    if map.follow {
        map.camera = map.view(followed);
    }
    let sharing = share_mut(s).is_some();
    let Some((map, _)) = dialog_map(s) else { return };
    let (x, y) = if map.follow || sharing { (0.0, 0.0) } else { (x, y) };
    map.camera.zoom_about(levels, x.into(), y.into());
}

/// The dialogs' map: drag, wheel, pinch, double-click, arrow keys and + and −.
fn interactive(s: &State, t: &Theme, camera: Camera, marker: Option<(Place, El)>) -> El {
    let [width, height] = MAP;
    let map = canvas(s, t, "location-map", camera, MAP, marker).w_full().h(height).radius(12.0).clip_rounded(12.0);
    if !s.desktop.prefs.maps {
        return map;
    }
    let step = |key: &str, glyph, label: &str, levels: f64| {
        icon_button(t, key, glyph, label, 32.0)
            .fill(t.bg_canvas)
            .shadow(1.0, 4.0, Color::BLACK.alpha(0.2))
            .on_press(move |s: &mut State| zoom(s, levels, 0.0, 0.0))
    };
    map.focusable(true)
        .cursor(Cursor::Grab)
        .on_drag(|s: &mut State, drag: &mut Drag, _: &mut Tx| {
            let (dx, dy) = (drag.x - drag.start_x, drag.y - drag.start_y);
            match drag.phase {
                Phase::Down => {
                    if let Some((map, followed)) = dialog_map(s) {
                        map.grab = Some(map.view(followed));
                    }
                }
                Phase::Move => {
                    let grab = dialog_map(s).and_then(|(map, _)| map.grab);
                    if let Some(grab) = grab.filter(|_| dx != 0.0 || dy != 0.0) {
                        look(s, |camera| {
                            *camera = grab;
                            camera.pan(dx.into(), dy.into());
                        });
                    }
                }
                Phase::Up => {
                    if let Some((map, _)) = dialog_map(s) {
                        map.grab = None;
                    }
                    if drag.clicks == 2 {
                        zoom(s, 1.0, drag.x - drag.w / 2.0, drag.y - drag.h / 2.0);
                    }
                }
            }
        })
        .on_wheel(move |s: &mut State, wheel: WheelEvent, _: &mut Tx| {
            // A notch is half a level; a trackpad's points add up to about as much.
            let levels = wheel.ticks.map_or(f64::from(wheel.dy) / 120.0, |ticks| f64::from(ticks) / 2.0);
            zoom(s, levels, wheel.x - width / 2.0, wheel.y - height / 2.0);
            true
        })
        .on_magnify(move |s: &mut State, pinch: MagnifyEvent, _: &mut Tx| {
            zoom(s, f64::from(1.0 + pinch.delta).max(0.1).log2(), pinch.x - width / 2.0, pinch.y - height / 2.0);
            true
        })
        .on_key(|s: &mut State, key: &KeyEvent, _: &mut Tx| {
            const STEP: f64 = 60.0;
            match &key.key {
                Key::Left => look(s, |camera| camera.pan(STEP, 0.0)),
                Key::Right => look(s, |camera| camera.pan(-STEP, 0.0)),
                Key::Up => look(s, |camera| camera.pan(0.0, STEP)),
                Key::Down => look(s, |camera| camera.pan(0.0, -STEP)),
                Key::Text(typed) if matches!(typed.as_str(), "+" | "=") => zoom(s, 1.0, 0.0, 0.0),
                Key::Text(typed) if typed == "-" => zoom(s, -1.0, 0.0, 0.0),
                _ => return false,
            }
            true
        })
        .child(
            col()
                .pin(None, Some(12.0), Some(12.0), None)
                .gap(8.0)
                .cursor(Cursor::Default)
                .child(step("location-zoom-in", &icons::ZOOM_IN, tr!("Zoom in"), 1.0))
                .child(step("location-zoom-out", &icons::ZOOM_OUT, tr!("Zoom out"), -1.0)),
        )
}

// Dialogs

/// The feature's dialogs and menus, above the window.
pub fn layer(s: &State, session: &Session, t: &Theme, layer: &mut Vec<El>) {
    let dialog = match &session.features.location.dialog {
        None => return,
        Some(Open::Share(share)) => share_dialog(s, session, t, share),
        Some(Open::Place { view, row, map }) => {
            // A deleted message takes its dialog along.
            let Some(event) = shown(session, view, row) else { return };
            let Some(place) = place_of(event) else { return };
            place_dialog(s, t, event, place, map)
        }
    };
    dialog.open(true).body_padded(true).width(DIALOG_W).fit().on_close_tx(close).build(&t.kit(), layer);
}

fn place_dialog(s: &State, t: &Theme, event: &EventRow, place: Place, map: &Map) -> Dialog {
    let line = match &event.content {
        Content::LiveLocation(share) if share.is_live(now()) => match share.updated {
            Some(ts) => tr!(
                "Live until {until}, last updated at {updated}",
                until = time::clock(share.until),
                updated = time::clock(ts)
            ),
            None => tr!("Live until {time}", time = time::clock(share.until)),
        },
        Content::LiveLocation(_) => tr!("Live location ended").into(),
        Content::Location(shared) => tr!(
            "Shared by {sender}, {time}",
            sender = event.sender_name.as_ref(),
            time = time::seen(shared.ts.unwrap_or(event.ts))
        ),
        _ => String::new(),
    };
    let mut actions = row().gap(8.0).justify_end();
    if !map.follow {
        actions = actions.child(widgets::button(t, "location-recentre", tr!("Back to the place"), Kind::Tertiary, false).on_press(|s: &mut State| {
            if let Some((map, _)) = dialog_map(s) {
                map.follow = true;
            }
        }));
    }
    actions = actions
        .child(widgets::button(t, "location-copy", tr!("Copy coordinates"), Kind::Secondary, false).on_press(move |s: &mut State, tx: &mut Tx| {
            tx.copy(place.coordinates());
            s.toast(tr!("Coordinates copied"), false);
        }))
        .child(widgets::button(t, "location-browser", tr!("Open in browser"), Kind::Primary, false).on_press(move |s: &mut State, tx: &mut Tx| {
            if let Err(err) = tx.open_url(&place.browser_url()) {
                s.toast(tr!("Couldn't open your browser: {error}", error = format!("{err:?}")), true);
            }
        }));
    let body = col()
        .gap(12.0)
        .child(interactive(s, t, map.view(Some(place)), Some((place, marker(s, t, event)))))
        .child(
            col()
                .gap(2.0)
                .child(text(place.coordinates()).font(font::BODY_MD_MEDIUM).color(t.text_primary).selectable(true))
                .child(text(line).font(font::BODY_SM).color(t.text_secondary).wrap()),
        )
        .child(actions);
    Dialog::new("location-place", title(event)).child(body)
}

fn share_dialog(s: &State, session: &Session, t: &Theme, share: &Share) -> Dialog {
    let state = &session.features.location;
    let camera = share.map.camera;
    let mut map = interactive(s, t, camera, None);
    if s.desktop.prefs.maps && matches!(state.source, Source::Ready(_)) {
        // The pin stays put while the map moves below it.
        let mark = match share.place {
            Some((_, true)) => {
                let me = &session.account;
                let face = avatar(s, t, &me.user_id, me.display_name.as_deref().unwrap_or(&me.user_id), me.avatar.as_ref(), 32.0);
                el().absolute(-19.0, -19.0).size(38.0, 38.0).radius(19.0).center().fill(t.bg_canvas).shadow(1.0, 6.0, Color::BLACK.alpha(0.3)).child(face)
            }
            _ => pin(t),
        };
        map = map.child(el().absolute_frac(0.5, 0.5).size(0.0, 0.0).inert().child(mark));
    }

    let typed = !share.entry.text.trim().is_empty();
    let (line, color) = match share.place {
        _ if share.locating => (tr!("Finding this computer…").to_owned(), t.text_secondary),
        Some((place, true)) => (tr!("Your location: {coordinates}", coordinates = place.coordinates()), t.text_primary),
        Some((place, false)) => (place.coordinates(), t.text_primary),
        None if typed => (
            tr!("That names no place. Enter coordinates such as 51.5008, -0.1247, or a map link that contains them.").to_owned(),
            t.text_critical,
        ),
        None if s.desktop.prefs.maps => {
            (tr!("Move the map to put the pin on a place, or enter one below.").to_owned(), t.text_secondary)
        }
        None => (tr!("Enter a place below, or show the map to pick one.").to_owned(), t.text_secondary),
    };
    let mut entry = row().gap(8.0).center_y().child(
        field(t, "location-entry", &share.entry, tr!("Coordinates or a map link"), font::BODY_MD)
            .autofocus()
            .grow(1.0)
            .shrink()
            .on_edit_opt(|s: &mut State| share_mut(s).map(|share| &mut share.entry))
            .on_input_change(|s: &mut State, _: &mut Tx| {
                let Some(share) = share_mut(s) else { return };
                let place = Place::parse(&share.entry.text);
                share.place = place.map(|place| (place, false));
                share.locating = false;
                if let Some(place) = place {
                    share.map = Map::new(Camera::new(place, share.map.camera.zoom().max(PLACE_ZOOM)));
                }
                run_locator(s);
            })
            .on_submit(send_place),
    );
    if state.can_locate {
        entry = entry.child(
            widgets::button(t, "location-mine", tr!("My location"), Kind::Secondary, true).on_press(|s: &mut State| {
                if let Some(share) = share_mut(s) {
                    share.locating = true;
                }
                run_locator(s);
            }),
        );
    }
    let label = if matches!(share.place, Some((_, true))) { tr!("Share my location") } else { tr!("Share this location") };
    let send = match share.place {
        Some(_) if !share.locating => widgets::button(t, "location-send", label, Kind::Primary, true).on_press(send_place),
        _ => button_disabled(t, "location-send", label, true),
    };
    let body = col()
        .gap(12.0)
        .child(map)
        .child(text(line).key("location-status").role("status").font(font::BODY_SM).color(color).wrap())
        .child(entry)
        .child(row().justify_end().child(send))
        .children(live_section(t, state, share));
    Dialog::new("location-share", tr!("Share location")).child(body)
}

/// Sharing the live location, where the OS can tell it and the view is a room.
fn live_section(t: &Theme, state: &LocationState, share: &Share) -> Option<El> {
    if !state.can_locate {
        return None;
    }
    let allowed = share.live_allowed?;
    let section = col()
        .gap(8.0)
        .pt(12.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.separator)
        .child(text(tr!("Live location")).font(font::BODY_LG_SEMI).color(t.text_primary));
    if !allowed {
        let why = tr!("You don't have permission to share your live location in this room.");
        return Some(section.child(text(why).font(font::BODY_SM).color(t.text_secondary).wrap()));
    }
    let chips = row().role("radiogroup").label(tr!("How long")).gap(8.0).children(DURATIONS.into_iter().map(|(duration, key, label)| {
        let selected = share.duration == duration;
        let label = label.tr();
        row()
            .key(format!("location-for-{key}"))
            .role("radio")
            .label(label)
            .checked(selected)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .h(32.0)
            .px(14.0)
            .center()
            .radius(16.0)
            .fill(if selected { t.bg_action_primary } else { t.bg_canvas })
            .border(1.0, if selected { t.bg_action_primary } else { t.border_interactive_secondary })
            .hover_fill(if selected { t.bg_action_primary_hovered } else { t.bg_tertiary_hovered })
            .child(text(label).font(font::BODY_SM_MEDIUM).color(if selected { t.text_on_solid } else { t.text_primary }))
            .on_press(move |s: &mut State| {
                if let Some(share) = share_mut(s) {
                    share.duration = duration;
                }
            })
    }));
    let start = widgets::button(t, "location-live-start", tr!("Share live location"), Kind::Secondary, false).on_press(start_live);
    Some(
        section
            .child(
                text(tr!("Everyone in this room can follow you, and can still see where you have been after it ends."))
                    .font(font::BODY_SM)
                    .color(t.text_secondary)
                    .wrap(),
            )
            .child(row().gap(12.0).center_y().justify_between().child(chips).child(start)),
    )
}

fn send_place(s: &mut State, tx: &mut Tx) {
    let Some(share) = share_mut(s) else { return };
    let (Some((place, own)), view, false) = (share.place, share.view.clone(), share.locating) else { return };
    close(s, tx);
    let Some(target) = s.view_mut(&view) else { return };
    let reply_to = match &target.mode {
        ComposerMode::Reply(row) => event(row).and_then(|event| event.event_id.clone()),
        _ => None,
    };
    let timeline = if target.is_thread { "thread-timeline" } else { "timeline" };
    if reply_to.is_some() {
        composer::cancel_mode(s, &view);
    }
    s.send_in(&view, Command::Location(LocationRequest::Send { place, own, reply_to }));
    tx.scroll_to_bottom(timeline);
}

fn start_live(s: &mut State, tx: &mut Tx) {
    let Some(share) = share_mut(s) else { return };
    let starting = Starting { room: share.view.clone(), duration: share.duration, sent: false };
    if let Some(state) = state(s) {
        state.starting = Some(starting);
    }
    close(s, tx);
}

// Banners while sharing

fn stop_button(t: &Theme, key: &str, room: &Arc<str>) -> El {
    let room = room.clone();
    widgets::button(t, key, tr!("Stop"), Kind::Destructive, false)
        .label(tr!("Stop sharing your live location"))
        .on_press(move |s: &mut State| s.send(Command::LiveLocation(LiveLocationRequest::Stop(room.clone()))))
}

/// The banner above the timeline of a room that is getting this device's live location.
pub fn banner(session: &Session, t: &Theme, view: &RoomView) -> Option<El> {
    let state = &session.features.location;
    let bar = row()
        .key("live-location-banner")
        .role("status")
        .min_h(48.0)
        .px(16.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .fill(t.bg_accent_subtle)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.separator);
    let glyph = |color| icon(&icons::LOCATION_NAVIGATOR_CENTRED, 20.0).color(color);
    let line = |line: String| text(line).font(font::BODY_MD_MEDIUM).color(t.text_primary).grow(1.0).shrink().wrap();
    if state.starting.as_ref().is_some_and(|starting| starting.room == view.id) {
        let cancel = widgets::button(t, "live-location-cancel", tr!("Cancel"), Kind::Secondary, false).on_press(|s: &mut State| {
            if let Some(state) = self::state(s) {
                state.starting = None;
            }
            run_locator(s);
        });
        let pending = state.starting.as_ref().is_some_and(|starting| !starting.sent);
        let bar = bar.child(glyph(t.icon_secondary)).child(line(tr!("Finding this computer to share your live location…").into()));
        return Some(if pending { bar.child(cancel) } else { bar });
    }
    let sharing = state.sharing.iter().find(|sharing| sharing.room == view.id)?;
    let status = if sharing.stopping {
        tr!("Stopping your live location…").into()
    } else if sharing.failing {
        tr!("Your live location isn't reaching this room. Ferrune keeps trying.").into()
    } else {
        tr!("You're sharing your live location until {time}", time = time::clock(sharing.until))
    };
    let bar = bar.child(glyph(if sharing.failing { t.icon_critical } else { t.icon_accent })).child(line(status));
    Some(if sharing.stopping { bar } else { bar.child(stop_button(t, "live-location-stop", &sharing.room)) })
}

/// The room list's reminder that this device is sharing its live location, wherever the user is.
pub fn reminder(session: &Session, t: &Theme) -> Option<El> {
    let sharing = &session.features.location.sharing;
    let first = sharing.first()?;
    let label = match sharing.len() {
        1 => tr!("Sharing your live location in {room}", room = first.name.as_ref()),
        n => trn!("Sharing your live location in {n} rooms", "Sharing your live location in {n} rooms", n),
    };
    let room = first.room.clone();
    Some(
        row()
            .key("live-location-reminder")
            .role("button")
            .label(label.clone())
            .focusable(true)
            .cursor(Cursor::Pointer)
            .mx(8.0)
            .my(4.0)
            .px(12.0)
            .py(8.0)
            .gap(8.0)
            .center_y()
            .radius(12.0)
            .fill(t.bg_accent)
            .hover_fill(t.bg_accent_hovered)
            .child(icon(&icons::LOCATION_NAVIGATOR_CENTRED, 18.0).color(t.icon_on_solid))
            .child(text(label).font(font::BODY_SM_SEMI).color(t.text_on_solid).grow(1.0).shrink().wrap())
            .on_press(move |s: &mut State, tx: &mut Tx| s.open_room(room.clone(), tx)),
    )
}

// Scenes

/// Allows maps and fills them around `places` with pictures drawn by `draw`, 256 pixels a side,
/// instead of a server's tiles.
pub fn preview_maps(s: &mut State, places: &[Place], draw: impl Fn(TileId) -> Vec<u8>) {
    s.desktop.prefs.maps = true;
    let source = MapSource {
        tile_size: 256,
        max_level: 19,
        attribution: "© OpenStreetMap contributors".into(),
        attribution_url: Some("https://www.openstreetmap.org/copyright".into()),
    };
    let tiles: Vec<TileId> = places
        .iter()
        .flat_map(|place| Camera::new(*place, PLACE_ZOOM).tiles(MAP[0].into(), MAP[1].into(), source.tile_size.into(), source.max_level))
        .map(|placed| placed.tile)
        .collect();
    let Some(state) = state(s) else { return };
    state.source = Source::Ready(source);
    for tile in tiles {
        let pixels = Pixels::from_rgba(256, 256, draw(tile));
        state.tiles.insert(tile, |used| Slot::Ready { pixels, _image: None, used });
    }
}

/// The share dialog of the open room with a location service, and `place` picked.
pub fn preview_share(s: &mut State, place: Option<Place>) {
    let Some(room) = s.session().and_then(|session| session.selected.clone()) else { return };
    open_share(s, room);
    available(s);
    if let Some(share) = share_mut(s) {
        share.live_allowed = Some(true);
        if let Some(place) = place {
            share.place = Some((place, false));
            share.map = Map::new(Camera::new(place, PLACE_ZOOM));
        }
    }
}

/// The dialog of the place shared by row `row` of the open room.
pub fn preview_place(s: &mut State, row: &str) {
    if let Some(room) = s.session().and_then(|session| session.selected.clone()) {
        open_place(s, room, row.into());
    }
}

/// This device sharing its live location in the open room.
pub fn preview_sharing(s: &mut State, until: i64) {
    let Some(room) = s.session().and_then(|session| session.selected.clone()) else { return };
    if let Some(state) = state(s) {
        state.sharing = Arc::new([Sharing { room, name: "Design".into(), until, failing: false, stopping: false }]);
    }
}

#[cfg(test)]
mod tests {
    use rune::{Env, Mods, Runtime, a11y::Action};

    use super::*;
    use crate::ui::{self, scenes::SCENES};

    const ROOM: &str = "!design:example.org";

    fn window(scene: &str) -> Runtime<State> {
        let mut state = State::new(None, crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into()));
        SCENES.iter().find(|(name, _)| *name == scene).expect("scene").1(&mut state);
        let mut rt = Runtime::new(state, ui::view, (1280.0, 820.0), Env { system_dark: false, scale: 1.0 });
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..60 {
            rt.frame(1.0 / 30.0);
        }
    }

    fn rect(rt: &Runtime<State>, key: &str) -> Option<[f32; 4]> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect)
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        assert!(rt.accessibility_action(key, Action::Click, None), "{key} can be pressed");
        settle(rt);
    }

    fn enter(rt: &mut Runtime<State>, typed: &str) {
        assert!(rt.accessibility_action("location-entry", Action::Focus, None));
        for c in typed.chars() {
            rt.key(KeyEvent { key: Key::Text(c.to_string()), mods: Mods::default() });
        }
        settle(rt);
    }

    fn picked(rt: &mut Runtime<State>) -> Option<Place> {
        share_mut(&mut rt.state).expect("the share dialog").place.map(|(place, _)| place)
    }

    fn banner_shown(rt: &Runtime<State>) -> bool {
        rect(rt, "live-location-banner").is_some()
    }

    #[test]
    fn no_map_loads_before_it_is_allowed_and_once_is_enough() {
        let mut rt = window("location-ask");
        assert!(rect(&rt, "pin-map-show").is_some() && rect(&rt, "own-map-show").is_some());
        assert!(!rt.state.session().expect("signed in").features.location.asked.get(), "nothing asks where tiles come from");
        press(&mut rt, "pin-map-show");
        assert!(rt.state.desktop.prefs.maps);
        assert!(rect(&rt, "own-map-show").is_none(), "every card shows its map");
        assert!(rt.state.session().expect("signed in").features.location.asked.get());
    }

    #[test]
    fn typing_a_place_and_sharing_it_answers_the_message() {
        let mut rt = window("location-share-ask");
        let view = rt.state.view_mut(ROOM).expect("the room");
        view.mode = ComposerMode::Reply(view.items[2].clone());
        enter(&mut rt, "nowhere");
        assert_eq!(picked(&mut rt), None);
        assert!(!rt.accessibility_action("location-send", Action::Click, None), "there is nothing to share yet");
        share_mut(&mut rt.state).expect("the share dialog").entry.clear();
        enter(&mut rt, "https://www.openstreetmap.org/#map=17/48.8584/2.2945");
        assert_eq!(picked(&mut rt), Place::new(48.8584, 2.2945));
        press(&mut rt, "location-send");
        assert!(rect(&rt, "location-entry").is_none(), "the dialog closes");
        assert!(matches!(rt.state.view_mut(ROOM).expect("the room").mode, ComposerMode::Normal), "the reply is sent");
    }

    #[test]
    fn moving_the_map_moves_the_pin_and_zooming_does_not() {
        let mut rt = window("location-share");
        let start = picked(&mut rt).expect("the scene picks a place");
        let [x, y, w, h] = rect(&rt, "location-map").expect("the map");
        let (x, y) = (x + w / 2.0, y + h / 2.0);
        rt.pointer_down(x, y);
        rt.pointer_move(x - 60.0, y + 40.0);
        rt.pointer_up(x - 60.0, y + 40.0);
        settle(&mut rt);
        let moved = picked(&mut rt).expect("still a place");
        assert!(moved.longitude() > start.longitude() && moved.latitude() > start.latitude(), "{moved:?}");
        press(&mut rt, "location-zoom-in");
        let map = &share_mut(&mut rt.state).expect("the share dialog").map;
        assert_eq!(map.camera.zoom(), PLACE_ZOOM + 1.0);
        let centre = map.camera.centre();
        assert!((centre.latitude() - moved.latitude()).abs() < 1e-9 && (centre.longitude() - moved.longitude()).abs() < 1e-9);
    }

    #[test]
    fn a_live_share_waits_for_a_position_and_never_gets_stuck() {
        let mut rt = window("location-share");
        press(&mut rt, "location-live-start");
        assert!(banner_shown(&rt), "the room says it is looking for this computer");
        press(&mut rt, "live-location-cancel");
        assert!(!banner_shown(&rt));

        let wait = |rt: &mut Runtime<State>| {
            rt.update(|s, _| preview_share(s, None));
            settle(rt);
            press(rt, "location-live-start");
        };
        wait(&mut rt);
        rt.update(|s, _| not_located(s, "denied", true));
        settle(&mut rt);
        assert!(!banner_shown(&rt) && rt.state.toasts.iter().any(|toast| toast.text == "denied"));

        wait(&mut rt);
        rt.update(|s, _| located(s, Place::new(1.0, 2.0).expect("on Earth")));
        settle(&mut rt);
        assert!(banner_shown(&rt), "the server hasn't answered yet");
        // The server refused.
        rt.update(|s, tx| apply(s, LocationUpdate::Sharing(Arc::new([])), tx));
        settle(&mut rt);
        assert!(!banner_shown(&rt));

        let until = now() + 60_000;
        rt.update(|s, _| preview_sharing(s, until));
        settle(&mut rt);
        assert!(banner_shown(&rt) && rect(&rt, "live-location-stop").is_some() && rect(&rt, "live-location-reminder").is_some());
    }

    #[test]
    fn cards_keep_their_width_in_message_bubbles() {
        let rt = window("location-bubbles");
        for key in ["pin-place", "own-place"] {
            assert_eq!(rect(&rt, key).expect("a card")[2], CARD_W, "{key}");
        }
        let thread = window("location-thread");
        let [_, _, width, _] = rect(&thread, "pin-place").expect("a card");
        assert!(width < ui::room_info::PANEL_W, "a thread's card fits its panel: {width}");
    }

    #[test]
    fn a_live_location_disappears_from_the_map_when_it_ends() {
        let rt = window("location-live");
        assert!(rect(&rt, "live-map").is_some());
        assert!(rect(&rt, "ended-map").is_none(), "nobody sees where someone was after they stopped");
    }
}
