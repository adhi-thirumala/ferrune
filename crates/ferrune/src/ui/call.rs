//! Calls as Element shows them: the call view (participant grid, screen-share stage and
//! controls), the screen and device pickers, the incoming-call ring, the room header's call
//! buttons and "join" banner, and the card that leads back to a call from other rooms.
//!
//! Remote and local video reaches the window through one [`NativeSurface`] per video feed;
//! pictures are copied into recycled NV12 planes on the media thread, so a running call
//! allocates nothing per frame.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use ferrune_core::{
    CallDeviceList, CallParticipant, CallPhase, CallState, Command, DeviceKind, Event, IncomingCall, ScreenSource,
    ScreenSourceKind, VideoFeed, VideoFrame, VideoSink,
    vm::{RoomDetails, RoomSummary},
};
use ferrune_l10n::{tr, trn};
use rune::{
    Color, Cursor, El, Icon, NativeSurface, SurfaceFit, Tx, Waker, col, el, icon,
    native_surface::{ByteFrame, ColorInfo, Format, Matrix, PlaneRecycler},
    row, text,
};
use tracing::warn;

use crate::{
    app::{Session, State},
    icons,
    theme::{Theme, font},
    ui::widgets::{Kind, avatar, button, icon_button},
};

/// The call we are in and everything around it.
#[derive(Default)]
pub struct Calls {
    pub call: Option<Box<CallState>>,
    pub rings: Vec<IncomingCall>,
    /// Show the call in place of its room's timeline.
    pub expanded: bool,
    /// A direct call we started is still waiting for the other side: they haven't joined yet.
    pub waiting: bool,
    pub picker: Option<Picker>,
    /// A surface per live video feed, by feed ID.
    surfaces: HashMap<u64, (VideoFeed, NativeSurface)>,
    waker: Option<Waker>,
}

/// The dialogs the call controls open; `None` while the engine is still answering.
pub enum Picker {
    Screens(Option<Vec<ScreenSource>>),
    Devices(Option<CallDeviceList>),
}

impl Calls {
    pub fn setup(&mut self, waker: Waker) {
        for (_, surface) in self.surfaces.values() {
            surface.set_waker(waker.clone());
        }
        self.waker = Some(waker);
    }

    pub fn surface(&self, feed: &VideoFeed) -> Option<&NativeSurface> {
        self.surfaces.get(&feed.id()).map(|(_, surface)| surface)
    }

    /// Forgets the call: it ended, or the session did.
    pub fn end(&mut self) {
        self.call = None;
        self.rings.clear();
        self.picker = None;
        self.expanded = false;
        self.waiting = false;
        for (feed, _) in self.surfaces.drain().map(|(_, entry)| entry) {
            feed.detach();
        }
    }

    /// Gives every video feed of `call` a surface, and lets go of the ones that ended.
    fn sync_surfaces(&mut self, call: &CallState) {
        let feeds = || {
            call.participants.iter().flat_map(|p| {
                [p.camera.as_ref().map(|feed| (feed, p.local)), p.screen.as_ref().map(|feed| (feed, false))]
                    .into_iter()
                    .flatten()
            })
        };
        self.surfaces.retain(|id, (feed, _)| {
            let live = feeds().any(|(f, _)| f.id() == *id);
            if !live {
                feed.detach();
            }
            live
        });
        for (feed, mirrored) in feeds() {
            if self.surfaces.contains_key(&feed.id()) {
                continue;
            }
            self.surfaces.insert(feed.id(), (feed.clone(), self.new_surface(feed, mirrored)));
        }
    }

    /// A new surface showing `feed` until the feed is detached.
    pub fn new_surface(&self, feed: &VideoFeed, mirrored: bool) -> NativeSurface {
        let surface = NativeSurface::new();
        if let Some(waker) = &self.waker {
            surface.set_waker(waker.clone());
        }
        // Our own camera reads as a mirror, as every call app shows it.
        surface.set_mirrored(mirrored);
        feed.attach(Arc::new(Sink { surface: surface.clone(), planes: Arc::default(), frame: AtomicU64::new(1) }));
        surface
    }
}

/// Copies a feed's pictures into a surface.
struct Sink {
    surface: NativeSurface,
    planes: Arc<Planes>,
    frame: AtomicU64,
}

/// NV12 planes the surface handed back, for the next pictures.
#[derive(Default)]
struct Planes(Mutex<Vec<[Vec<u8>; 2]>>);

impl PlaneRecycler for Planes {
    fn recycle(&self, planes: [Vec<u8>; 2]) {
        let mut free = self.0.lock().expect("plane pool lock");
        // One picture on screen, one uploading and one being written is all a feed ever needs.
        if free.len() < 3 {
            free.push(planes);
        }
    }
}

impl VideoSink for Sink {
    fn frame(&self, frame: &VideoFrame<'_>) {
        let (width, height) = (frame.width(), frame.height());
        if width == 0 || height == 0 {
            return;
        }
        let luma = width as usize * height as usize;
        let [mut y, mut uv] = self.planes.0.lock().expect("plane pool lock").pop().unwrap_or_default();
        y.resize(luma, 0);
        uv.resize(luma / 2, 0);
        frame.write_nv12(&mut y, &mut uv);
        let color = ColorInfo { matrix: Matrix::Bt601, ..ColorInfo::default() };
        let frame = ByteFrame::new(width, height, Format::Nv12Video, color, [y, uv]);
        let id = self.frame.fetch_add(1, Ordering::Relaxed);
        if let Err(err) = self.surface.push_bytes_with_recycler(frame, id, self.planes.clone()) {
            warn!("dropped a video picture: {err}");
        }
    }
}

pub fn apply(s: &mut State, event: Event) {
    let calls = &mut s.calls;
    match event {
        Event::Call(Some(call)) => {
            if calls.call.is_none() {
                calls.expanded = true;
            }
            if calls.call.as_ref().is_some_and(|old| old.room != call.room) {
                calls.waiting = false;
            }
            if calls.waiting && call.participants.iter().any(|p| !p.local) {
                calls.waiting = false;
            }
            calls.rings.retain(|ring| ring.room != call.room);
            calls.sync_surfaces(&call);
            calls.call = Some(call);
        }
        Event::Call(None) => {
            let rings = std::mem::take(&mut calls.rings);
            calls.end();
            calls.rings = rings;
        }
        Event::Ring(ring) => {
            let in_it = calls.call.as_ref().is_some_and(|call| call.room == ring.room);
            if !in_it && !calls.rings.iter().any(|r| r.notification == ring.notification) {
                calls.rings.push(ring);
            }
        }
        Event::RingEnded(notification) => calls.rings.retain(|ring| ring.notification != notification),
        Event::ScreenSources(sources) => {
            let Some(Picker::Screens(list)) = &mut calls.picker else { return };
            // Where the system asks the user itself (the Wayland portal), there is nothing to
            // choose here.
            if let [source] = sources.as_slice()
                && source.kind == ScreenSourceKind::Picker
            {
                calls.picker = None;
                s.send(Command::ShareScreen(Some(sources.into_iter().next().expect("one source"))));
                return;
            }
            *list = Some(sources);
        }
        Event::CallDevices(devices) => {
            if let Some(Picker::Devices(list)) = &mut calls.picker {
                *list = Some(devices);
            }
        }
        _ => {}
    }
    crate::sounds::refresh(s);
}

fn room<'a>(session: &'a Session, id: &str) -> Option<&'a RoomSummary> {
    session.rooms.iter().find(|room| *room.id == *id).map(|room| &**room)
}

fn join(s: &mut State, room: Arc<str>, camera: bool, tx: &mut Tx, answered: bool) {
    let ongoing = s.session().and_then(|session| self::room(session, &room)).is_some_and(|summary| summary.has_call);
    s.calls.waiting = !answered && !ongoing;
    s.send(Command::JoinCall { room: room.clone(), camera });
    s.calls.expanded = true;
    s.open_room(room, tx);
}

/// The call view, when it takes the open room's place.
pub fn view(s: &State, session: &Session) -> Option<El> {
    let call = s.calls.call.as_ref().filter(|call| s.calls.expanded && session.selected.as_deref() == Some(&*call.room))?;
    // Calls are dark, as in Element Call.
    let t = Theme::get(true);
    let summary = room(session, &call.room);
    let status = match call.phase {
        CallPhase::Connecting => tr!("Connecting…").to_owned(),
        CallPhase::Reconnecting => tr!("Reconnecting…").to_owned(),
        CallPhase::Connected => match call.participants.len() {
            1 => tr!("Waiting for others to join").to_owned(),
            n => trn!("{n} person", "{n} people", n),
        },
    };
    let mut title = row()
        .gap(6.0)
        .center_y()
        .child(text(summary.map_or(tr!(ctx: "noun", "Call"), |room| &*room.name)).font(font::BODY_LG_SEMI).color(t.text_primary).shrink().truncate());
    if call.encrypted {
        title = title.child(icon(&icons::LOCK_SOLID, 14.0).color(t.icon_tertiary).help(tr!("This call is end-to-end encrypted")));
    }
    let header = row()
        .h(64.0)
        .px(16.0)
        .gap(12.0)
        .center_y()
        .child(col().grow(1.0).shrink().child(title).child(text(status).font(font::BODY_SM).color(t.text_secondary)))
        .child(icon_button(t, "call-chat", &icons::THREADS, tr!("Show the chat"), 36.0).on_press(|s: &mut State| s.calls.expanded = false));
    Some(
        col()
            .key("call")
            .grow(1.0)
            .shrink()
            .h_full()
            .min_h(0.0)
            .fill(t.bg_canvas)
            .child(header)
            .child(stage(s, t, call))
            .child(controls(t, call)),
    )
}

/// The participant grid, or the shared screen with everyone beside it.
fn stage(s: &State, t: &Theme, call: &CallState) -> El {
    let shared = call
        .participants
        .iter()
        .filter(|p| p.screen.is_some())
        .min_by_key(|p| p.local)
        .and_then(|p| Some((p, p.screen.as_ref()?)));
    let mut tiles: Vec<El> = Vec::with_capacity(call.participants.len() + 1);
    let compact = shared.is_some();
    for p in &call.participants {
        tiles.push(tile(s, t, p, p.camera.as_ref(), false, compact));
        if let Some(screen) = p.screen.as_ref().filter(|screen| shared.is_none_or(|(_, shown)| shown != *screen)) {
            tiles.push(tile(s, t, p, Some(screen), true, compact));
        }
    }
    let area = row().key("call-stage").grow(1.0).min_h(0.0).px(16.0).gap(12.0);
    if let Some((presenter, screen)) = shared {
        let side = col()
            .key("call-strip")
            .w(240.0)
            .gap(12.0)
            .scroll(rune::ScrollSpec::default())
            .children(tiles.into_iter().map(|tile| tile.w_full().h(135.0)));
        return area.child(tile(s, t, presenter, Some(screen), true, false).grow(1.0).shrink()).child(side);
    }
    let columns = (tiles.len() as f32).sqrt().ceil() as usize;
    let mut tiles = tiles.into_iter().map(|tile| tile.grow(1.0).shrink());
    let mut grid = col().grow(1.0).gap(12.0);
    while tiles.len() > 0 {
        grid = grid.child(row().grow(1.0).min_h(0.0).gap(12.0).children(tiles.by_ref().take(columns)));
    }
    area.child(grid)
}

/// One participant's camera (or avatar), or a shared screen.
/// `compact` tiles sit in the narrow strip beside a shared screen.
fn tile(s: &State, t: &Theme, p: &CallParticipant, feed: Option<&VideoFeed>, screen: bool, compact: bool) -> El {
    let key = format!("call-tile-{}-{}{}", p.user_id, p.device_id, if screen { "-screen" } else { "" });
    let mut tile = el().key(key).min_w(0.0).min_h(0.0).radius(12.0).clip_rounded(12.0).fill(t.bg_subtle_secondary);
    match feed.and_then(|feed| s.calls.surface(feed)) {
        Some(surface) => tile = tile.native_surface(surface, if screen { SurfaceFit::Fit } else { SurfaceFit::Fill }),
        None => tile = tile.center().child(avatar(s, t, &p.user_id, &p.name, p.avatar.as_ref(), if compact { 56.0 } else { 96.0 })),
    }
    if p.speaking && !screen {
        tile = tile.border(2.0, t.bg_accent);
    }
    let mut label = row()
        .pin(Some(8.0), None, None, Some(8.0))
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .radius(8.0)
        .center_y()
        .fill(t.bg_canvas.alpha(0.75));
    if p.muted && !screen {
        label = label.child(icon(&icons::MIC_OFF_SOLID, 14.0).color(t.icon_secondary).help(tr!(ctx: "microphone", "Muted")));
    }
    let name = match (screen, p.local) {
        (true, true) => tr!("You are presenting").to_owned(),
        (true, false) => tr!("{name} is presenting", name = p.name),
        (false, true) => tr!("{name} (you)", name = p.name),
        (false, false) => p.name.to_string(),
    };
    label = label.child(text(name).font(font::BODY_SM_MEDIUM).color(t.text_primary).truncate().shrink());
    if p.undecryptable {
        label = label.child(icon(&icons::WARNING, 14.0).color(t.icon_critical).help(tr!("Their media can't be decrypted")));
    } else if !p.connected {
        label = label.child(text(tr!("Connecting…")).font(font::BODY_SM).color(t.text_secondary));
    }
    tile.child(label)
}

/// A round call control: subdued while `on`, solid while off, as Element Call draws them.
fn control(t: &Theme, key: &str, glyph: &'static Icon, label: &str, on: bool) -> El {
    let (fill, hover, color) = if on {
        (t.bg_subtle_secondary, t.bg_tertiary_hovered, t.icon_primary)
    } else {
        (t.bg_action_primary, t.bg_action_primary_hovered, t.icon_on_solid)
    };
    el().key(key)
        .role("button")
        .label(label)
        .help(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(56.0, 56.0)
        .radius(28.0)
        .center()
        .fill(fill)
        .hover_fill(hover)
        .child(icon(glyph, 24.0).color(color))
}

fn controls(t: &Theme, call: &CallState) -> El {
    let (microphone_on, camera_on, sharing) = (call.microphone, call.camera, call.screen);
    let microphone = if microphone_on {
        control(t, "call-mic", &icons::MIC_ON_SOLID, tr!("Mute microphone"), true)
    } else {
        control(t, "call-mic", &icons::MIC_OFF_SOLID, tr!("Unmute microphone"), false)
    };
    let camera = if camera_on {
        control(t, "call-camera", &icons::VIDEO_CALL_SOLID, tr!("Stop camera"), true)
    } else {
        control(t, "call-camera", &icons::VIDEO_CALL_OFF_SOLID, tr!("Start camera"), false)
    };
    let share = if sharing {
        control(t, "call-screen", &icons::SHARE_SCREEN_SOLID, tr!("Stop sharing"), true).fill(t.bg_accent).hover_fill(t.bg_accent_hovered)
    } else {
        control(t, "call-screen", &icons::SHARE_SCREEN_SOLID, tr!("Share screen"), true)
    };
    row()
        .key("call-controls")
        .h(96.0)
        .gap(16.0)
        .center()
        .child(microphone.on_press(move |s: &mut State| s.send(Command::CallMicrophone(!microphone_on))))
        .child(camera.on_press(move |s: &mut State| s.send(Command::CallCamera(!camera_on))))
        .child(share.on_press(move |s: &mut State| {
            if sharing {
                s.send(Command::ShareScreen(None));
            } else {
                s.calls.picker = Some(Picker::Screens(None));
                s.send(Command::ListScreenSources);
            }
        }))
        .child(control(t, "call-settings", &icons::SETTINGS, tr!("Audio and video settings"), true).on_press(|s: &mut State| {
            s.calls.picker = Some(Picker::Devices(None));
            s.send(Command::ListCallDevices);
        }))
        .child(hang_up(t, "call-hangup", 56.0))
}

fn hang_up(t: &Theme, key: &str, size: f32) -> El {
    el().key(key)
        .role("button")
        .label(tr!("Leave call"))
        .help(tr!("Leave call"))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(size, size)
        .radius(size / 2.0)
        .center()
        .fill(t.bg_critical)
        .hover_fill(t.bg_critical.mix(t.bg_canvas, 0.15))
        .child(icon(&icons::END_CALL, (size * 0.45).round()).color(t.icon_on_solid))
        .on_press(|s: &mut State| s.send(Command::LeaveCall))
}

/// The voice and video call buttons of a room header; nothing while in that room's call.
pub fn header_buttons(s: &State, t: &Theme, details: &RoomDetails) -> Option<El> {
    if details.is_invite || s.calls.call.as_ref().is_some_and(|call| call.room == details.id) {
        return None;
    }
    let (voice, video) = (details.id.clone(), details.id.clone());
    Some(
        row()
            .gap(4.0)
            .child(icon_button(t, "room-voice-call", &icons::VOICE_CALL_SOLID, tr!("Voice call"), 36.0).on_press(move |s: &mut State, tx: &mut Tx| join(s, voice.clone(), false, tx, false)))
            .child(icon_button(t, "room-video-call", &icons::VIDEO_CALL_SOLID, tr!("Video call"), 36.0).on_press(move |s: &mut State, tx: &mut Tx| join(s, video.clone(), true, tx, false))),
    )
}

/// "Join" for a call going on in the open room that we are not in.
pub fn banner(s: &State, session: &Session, t: &Theme, details: &RoomDetails) -> Option<El> {
    let active = room(session, &details.id).is_some_and(|room| room.has_call);
    if !active || s.calls.call.as_ref().is_some_and(|call| call.room == details.id) {
        return None;
    }
    let id = details.id.clone();
    Some(
        row()
            .key("call-banner")
            .h(56.0)
            .px(16.0)
            .gap(12.0)
            .center_y()
            .fill(t.bg_subtle_secondary)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
            .child(icon(&icons::VIDEO_CALL_SOLID, 20.0).color(t.icon_accent))
            .child(text(tr!("A call is in progress")).font(font::BODY_MD_SEMI).color(t.text_primary).grow(1.0).shrink().truncate())
            .child(button(t, "call-banner-join", tr!("Join"), Kind::Primary, false).on_press(move |s: &mut State, tx: &mut Tx| join(s, id.clone(), false, tx, false))),
    )
}

/// The card that leads back to the call while another room (or the chat) is shown.
pub fn return_card(s: &State, session: &Session, t: &Theme) -> Option<El> {
    let call = s.calls.call.as_ref()?;
    if s.calls.expanded && session.selected.as_deref() == Some(&*call.room) {
        return None;
    }
    let summary = room(session, &call.room);
    let name = summary.map_or(tr!(ctx: "noun", "Call"), |room| &*room.name);
    let microphone = call.microphone;
    let (glyph, label) = if microphone { (&icons::MIC_ON_SOLID, tr!("Mute microphone")) } else { (&icons::MIC_OFF_SOLID, tr!("Unmute microphone")) };
    let back = call.room.clone();
    Some(
        row()
            .key("call-return")
            .role("region")
            .label(tr!("Ongoing call"))
            .pin(None, Some(76.0), Some(24.0), None)
            .w(320.0)
            .padding(12.0)
            .gap(12.0)
            .center_y()
            .radius(12.0)
            .fill(t.bg_canvas_level1)
            .border(1.0, t.separator)
            .shadow(4.0, 24.0, Color::BLACK.alpha(if t.dark { 0.5 } else { 0.15 }))
            .child(avatar(s, t, &call.room, name, summary.and_then(|room| room.avatar.as_ref()), 32.0))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .child(text(tr!("In call")).font(font::BODY_SM).color(t.text_secondary))
                    .child(text(name).font(font::BODY_MD_SEMI).color(t.text_primary).truncate()),
            )
            .child(icon_button(t, "call-return-mic", glyph, label, 32.0).on_press(move |s: &mut State| s.send(Command::CallMicrophone(!microphone))))
            .child(icon_button(t, "call-return-show", &icons::ARROW_UP_RIGHT, tr!("Return to call"), 32.0).on_press(move |s: &mut State, tx: &mut Tx| {
                s.calls.expanded = true;
                s.open_room(back.clone(), tx);
            }))
            .child(hang_up(t, "call-return-hangup", 32.0)),
    )
}

/// Incoming calls, newest last, in the window's top right corner.
pub fn rings(s: &State, session: &Session, t: &Theme) -> Option<El> {
    if s.calls.rings.is_empty() {
        return None;
    }
    Some(
        col()
            .key("call-rings")
            .role("alertdialog")
            .pin(None, Some(16.0), Some(16.0), None)
            .w(340.0)
            .gap(8.0)
            .children(s.calls.rings.iter().map(|ring| {
                let kind = match room(session, &ring.room).filter(|room| !room.is_dm) {
                    Some(room) if ring.video => tr!("Video call in {room}", room = room.name),
                    Some(room) => tr!("Voice call in {room}", room = room.name),
                    None if ring.video => tr!("Incoming video call").to_owned(),
                    None => tr!("Incoming voice call").to_owned(),
                };
                let (accept, decline) = (ring.clone(), ring.clone());
                col()
                    .key(format!("call-ring-{}", ring.notification))
                    .padding(16.0)
                    .gap(16.0)
                    .radius(16.0)
                    .fill(t.bg_canvas_level1)
                    .border(1.0, t.separator)
                    .shadow(4.0, 24.0, Color::BLACK.alpha(if t.dark { 0.5 } else { 0.15 }))
                    .child(
                        row()
                            .gap(12.0)
                            .center_y()
                            .child(avatar(s, t, &ring.room, &ring.caller, ring.avatar.as_ref(), 40.0))
                            .child(
                                col()
                                    .grow(1.0)
                                    .shrink()
                                    .child(text(ring.caller.as_ref()).font(font::BODY_LG_SEMI).color(t.text_primary).truncate())
                                    .child(text(kind).font(font::BODY_SM).color(t.text_secondary).truncate()),
                            ),
                    )
                    .child(
                        row()
                            .gap(8.0)
                            .child(
                                button(t, &format!("call-ring-decline-{}", ring.notification), tr!("Decline"), Kind::Destructive, false)
                                    .grow(1.0)
                                    .on_press(move |s: &mut State| {
                                        s.calls.rings.retain(|r| r.notification != decline.notification);
                                        s.send(Command::DeclineCall { room: decline.room.clone(), notification: decline.notification.clone() });
                                        crate::sounds::refresh(s);
                                    }),
                            )
                            .child(
                                button(t, &format!("call-ring-accept-{}", ring.notification), tr!(ctx: "a call", "Accept"), Kind::Primary, false)
                                    .grow(1.0)
                                    .on_press(move |s: &mut State, tx: &mut Tx| {
                                        s.calls.rings.retain(|r| r.notification != accept.notification);
                                        join(s, accept.room.clone(), accept.video, tx, true);
                                        crate::sounds::refresh(s);
                                    }),
                            ),
                    )
            })),
    )
}

/// The screen or device picker over the window.
pub fn picker(t: &Theme, calls: &Calls, layer: &mut Vec<El>) {
    let Some(picker) = &calls.picker else { return };
    let (key, title, body) = match picker {
        Picker::Screens(sources) => ("call-screens", tr!("Share your screen"), screens(t, sources.as_deref())),
        Picker::Devices(devices) => ("call-devices", tr!("Audio and video"), device_lists(t, devices.as_ref())),
    };
    rune_kit::Dialog::new(key, title)
        .open(true)
        .width(480.0)
        .fit()
        .body_padded(true)
        .body_scrollable(true)
        .on_close(|s: &mut State| s.calls.picker = None)
        .child(col().gap(16.0).child(body))
        .build(&t.kit(), layer);
}

fn section(t: &Theme, title: &str) -> El {
    text(title).font(font::BODY_SM_SEMI).color(t.text_secondary)
}

/// A pickable row; `selected` shows a check.
fn choice(t: &Theme, key: String, glyph: &'static Icon, label: &str, selected: bool) -> El {
    let mut choice = row()
        .key(key)
        .role("radio")
        .checked(selected)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(44.0)
        .px(12.0)
        .gap(12.0)
        .radius(8.0)
        .center_y()
        .hover_fill(t.bg_tertiary_hovered)
        .child(icon(glyph, 20.0).color(t.icon_secondary))
        .child(text(label).font(font::BODY_MD).color(t.text_primary).grow(1.0).shrink().truncate());
    if selected {
        choice = choice.fill(t.bg_tertiary_selected).child(icon(&icons::CHECK, 20.0).color(t.icon_accent));
    }
    choice
}

fn note(t: &Theme, body: &str) -> El {
    text(body).font(font::BODY_MD).color(t.text_secondary).wrap()
}

fn screens(t: &Theme, sources: Option<&[ScreenSource]>) -> El {
    let Some(sources) = sources else { return note(t, tr!("Looking for screens and windows…")) };
    if sources.is_empty() {
        return note(t, tr!("There is no screen or window to share."));
    }
    let mut list = col().gap(4.0);
    for (kind, title) in [
        (ScreenSourceKind::Picker, None),
        (ScreenSourceKind::Screen, Some(tr!(ctx: "screen sharing", "Screens"))),
        (ScreenSourceKind::Window, Some(tr!(ctx: "screen sharing", "Windows"))),
    ] {
        let mut of_kind = sources.iter().filter(|source| source.kind == kind).peekable();
        if of_kind.peek().is_none() {
            continue;
        }
        if let Some(title) = title {
            list = list.child(section(t, title).pt(8.0));
        }
        list = list.children(of_kind.map(|source| {
            let glyph = match kind {
                ScreenSourceKind::Window => &icons::DOCUMENT,
                ScreenSourceKind::Screen | ScreenSourceKind::Picker => &icons::COMPUTER,
            };
            let chosen = source.clone();
            choice(t, format!("call-screen-{:?}-{}", kind, source.id), glyph, &source.title, false).on_press(move |s: &mut State| {
                s.calls.picker = None;
                s.send(Command::ShareScreen(Some(chosen.clone())));
            })
        }));
    }
    list
}

fn device_lists(t: &Theme, devices: Option<&CallDeviceList>) -> El {
    let Some(list) = devices else { return note(t, tr!("Looking for devices…")) };
    let mut body = col().gap(4.0);
    for (kind, title, glyph, devices, chosen) in [
        (DeviceKind::Microphone, tr!(ctx: "device", "Microphone"), &icons::MIC_ON_SOLID, Ok(&list.devices.microphones), &list.microphone),
        (DeviceKind::Speaker, tr!(ctx: "device", "Speaker"), &icons::VOICE_CALL_SOLID, Ok(&list.devices.speakers), &list.speaker),
        (DeviceKind::Camera, tr!(ctx: "device", "Camera"), &icons::VIDEO_CALL_SOLID, list.devices.cameras.as_ref(), &list.camera),
    ] {
        body = body.child(section(t, title).pt(8.0));
        let devices = match devices {
            Ok(devices) => devices,
            Err(reason) => {
                body = body.child(note(t, reason));
                continue;
            }
        };
        if devices.is_empty() {
            body = body.child(note(t, tr!("None found")));
            continue;
        }
        body = body.children(devices.iter().enumerate().map(|(n, device)| {
            // Until one is picked, the system's default is in use and none is checked.
            let selected = chosen.as_ref().is_some_and(|id| *id == device.id);
            let id = device.id.clone();
            choice(t, format!("call-device-{kind:?}-{n}"), glyph, &device.name, selected).on_press(move |s: &mut State| {
                if let Some(Picker::Devices(Some(list))) = &mut s.calls.picker {
                    let chosen = match kind {
                        DeviceKind::Microphone => &mut list.microphone,
                        DeviceKind::Speaker => &mut list.speaker,
                        DeviceKind::Camera => &mut list.camera,
                    };
                    *chosen = Some(id.clone());
                }
                s.send(Command::SelectCallDevice { kind, id: id.clone() });
            })
        }));
    }
    body
}
