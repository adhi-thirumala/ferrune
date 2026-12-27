//! Audio and voice message playback in the timeline and the composer, and the player behind the
//! video viewer. At most one file plays; its [`Player`] lives here rather than in the row that
//! shows it, so scrolling the row away doesn't stop it. Files play from memory: decrypted media
//! never touches the disk.

use std::{collections::HashMap, sync::Arc, time::Duration};

use ferrune_core::{
    Command,
    vm::{Content, EventRow, Media, MediaRef},
};
use ferrune_l10n::{Msg, msg, tr};
#[cfg(not(target_os = "linux"))]
use rune::MediaStream;
use rune::{Cursor, El, MediaSource, Player, Tx, col, el, icon, row, text};
use rune_kit::{Spinner, headless};

use crate::{
    app::{RoomView, Session, State, event},
    icons,
    theme::{Theme, font},
    ui::{message, time},
};

/// How often the position is checked while something plays. The view only rebuilds when what it
/// shows changes.
const TICK: Duration = Duration::from_millis(50);
/// Bars drawn for a voice message, whatever its waveform's length.
const BARS: usize = 48;
const BAR_GAP: f32 = 1.5;
/// The controls of a message in the thread panel.
const NARROW_WIDTH: f32 = 176.0;
/// Four points a bar, where there is room.
pub const BARS_WIDTH: f32 = BARS as f32 * (2.5 + BAR_GAP);
const BAR_HEIGHT: f32 = 28.0;
/// The height of a silent bar.
const BAR_MIN: f32 = 2.0;
/// Steps a seek bar visibly moves in.
const SLIDER_STEPS: f64 = 400.0;
/// Seeks stop this many seconds short of the end: past a video's last picture, which may come
/// before its sound ends, there is nothing to land on and the seek would never finish.
const END_MARGIN: f64 = 0.25;
/// What one arrow key press skips, in seconds.
pub const SKIP: f64 = 5.0;
const SPEEDS: [f32; 4] = [1.0, 1.5, 2.0, 0.5];

pub struct PlayerState {
    current: Option<Playback>,
    /// Where files stopped before their end continue, in seconds, by media key.
    positions: HashMap<Arc<str>, f64>,
    failed: HashMap<Arc<str>, Failure>,
    /// For voice messages.
    speed: f32,
    /// For videos.
    pub volume: f32,
    pub muted: bool,
}

impl Default for PlayerState {
    fn default() -> Self {
        Self { current: None, positions: HashMap::new(), failed: HashMap::new(), speed: SPEEDS[0], volume: 1.0, muted: false }
    }
}

struct Failure {
    message: Msg,
    detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Voice,
    Audio,
    Video,
}

/// Where the controls of a file are. It stops once they are gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// A message of `view`, the open room or its open thread, by its event ID or, until it is
    /// sent, its row's.
    Message { view: Arc<str>, id: Arc<str> },
    /// The unsent recording of a view.
    Draft(Arc<str>),
    Lightbox,
}

/// A file's contents, held in memory for the platform's decoder to read.
#[derive(Clone)]
pub struct Clip {
    #[cfg(not(target_os = "linux"))]
    bytes: Arc<[u8]>,
    /// Rune's in-memory streams answer GStreamer's reads with other lengths than asked for, which
    /// its MP4 demuxer rejects. An anonymous memory file is read like any other, off the disk.
    #[cfg(target_os = "linux")]
    file: Arc<std::fs::File>,
}

impl Clip {
    /// Copies the bytes on Linux, so large files are best prepared off the UI thread.
    pub fn new(bytes: Arc<[u8]>) -> Result<Self, String> {
        #[cfg(not(target_os = "linux"))]
        return Ok(Self { bytes });
        #[cfg(target_os = "linux")]
        {
            use std::io::Write;
            let fd = rustix::fs::memfd_create("ferrune-media", rustix::fs::MemfdFlags::CLOEXEC).map_err(|err| err.to_string())?;
            let mut file = std::fs::File::from(fd);
            file.write_all(&bytes).map_err(|err| err.to_string())?;
            Ok(Self { file: Arc::new(file) })
        }
    }

    /// Valid while `self` lives.
    fn source(&self, _track: &Track) -> MediaSource {
        #[cfg(not(target_os = "linux"))]
        return MediaStream::from_bytes(self.bytes.clone(), _track.mime.as_ref(), _track.extension.as_ref()).into();
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            MediaSource::File(format!("/proc/self/fd/{}", self.file.as_raw_fd()).into())
        }
    }
}

/// Something playable.
#[derive(Clone)]
pub struct Track {
    pub key: Arc<str>,
    pub kind: Kind,
    source: Source,
    mime: Arc<str>,
    /// Some platforms' decoders go by it.
    #[cfg_attr(target_os = "linux", expect(dead_code, reason = "GStreamer looks at the contents"))]
    extension: Arc<str>,
    /// As its event claims, until it is loaded.
    duration: Option<f64>,
}

#[derive(Clone)]
enum Source {
    Remote(MediaRef),
    Bytes(Arc<[u8]>),
}

impl Place {
    pub fn message(view: &RoomView, event: &EventRow) -> Self {
        Self::Message { view: view.id.clone(), id: event.event_id.as_ref().unwrap_or(&event.id).clone() }
    }
}

impl Track {
    pub fn remote(media: &Media, kind: Kind) -> Self {
        let mime = media.mime.clone().unwrap_or_default();
        Self {
            key: media.source.key().clone(),
            kind,
            source: Source::Remote(media.source.clone()),
            extension: extension(&media.name, &mime).into(),
            mime,
            duration: media.duration_ms.map(|ms| ms as f64 / 1000.0),
        }
    }

    /// An encoded recording that wasn't sent yet.
    pub fn recording(key: Arc<str>, voice: &ferrune_core::VoiceMessage) -> Self {
        Self {
            key,
            kind: Kind::Voice,
            source: Source::Bytes(voice.ogg.clone()),
            mime: "audio/ogg".into(),
            extension: "ogg".into(),
            duration: Some(voice.duration.as_secs_f64()),
        }
    }
}

/// The container a file name or MIME type stands for, which some platforms' decoders go by.
fn extension(name: &str, mime: &str) -> String {
    if let Some((_, extension)) = name.rsplit_once('.').filter(|(_, e)| (1..=4).contains(&e.len()) && e.is_ascii()) {
        return extension.to_ascii_lowercase();
    }
    let subtype = mime.split(';').next().and_then(|m| m.split_once('/'));
    match subtype {
        Some((_, "mpeg" | "mp3")) => "mp3",
        Some(("audio", "mp4" | "x-m4a" | "aac")) => "m4a",
        Some((_, "x-wav" | "wave" | "vnd.wave")) => "wav",
        Some((_, "opus")) => "ogg",
        Some((_, "quicktime")) => "mov",
        Some((_, "x-matroska")) => "mkv",
        Some((_, other)) => other,
        None => "",
    }
    .to_owned()
}

struct Playback {
    track: Track,
    place: Place,
    /// `None` while the file downloads.
    player: Option<Player>,
    /// What the player reads, which may open it again after a pause.
    clip: Option<Clip>,
    /// Whether it plays, or will once loaded.
    playing: bool,
    /// Where a drag of the seek bar is, which shows instead of the position.
    scrub: Option<f64>,
    shown: Option<Shown>,
    /// The version of the view the controls were last found in.
    version: u64,
}

/// What the controls show of a playback, to rebuild them only when it changes.
#[derive(Clone, Copy, PartialEq)]
struct Shown {
    playing: bool,
    second: u64,
    step: u64,
}

impl Playback {
    fn duration(&self) -> Option<f64> {
        self.player.as_ref().and_then(Player::duration).or(self.track.duration).filter(|d| *d > 0.0)
    }

    fn position(&self) -> Option<f64> {
        self.scrub.or_else(|| self.player.as_ref().map(Player::time))
    }

    fn shown(&self) -> Shown {
        let position = self.position().unwrap_or_default();
        let steps = if self.track.kind == Kind::Voice { BARS as f64 } else { SLIDER_STEPS };
        let step = self.duration().map_or(0.0, |d| position / d * steps);
        Shown { playing: self.playing, second: position as u64, step: step as u64 }
    }
}

/// What to draw for one file.
pub struct Status<'a> {
    pub playing: bool,
    pub loading: bool,
    pub position: f64,
    pub duration: Option<f64>,
    /// Set once loaded, for a video to draw.
    pub player: Option<&'a Player>,
    /// Why it can't play, and the details.
    pub failure: Option<(Msg, &'a str)>,
}

impl PlayerState {
    pub fn status(&self, track: &Track) -> Status<'_> {
        let current = self.current.as_ref().filter(|c| c.track.key == track.key);
        let stored = self.positions.get(&track.key).copied();
        Status {
            playing: current.is_some_and(|c| c.playing),
            loading: current.is_some_and(|c| c.player.is_none()),
            position: current.and_then(Playback::position).or(stored).unwrap_or_default(),
            duration: current.and_then(Playback::duration).or(track.duration),
            player: current.and_then(|c| c.player.as_ref()),
            failure: self.failed.get(&track.key).map(|f| (f.message, f.detail.as_str())),
        }
    }

    /// Takes the current playback, remembering where it was; reports whether it was still
    /// downloading.
    fn take(&mut self) -> bool {
        let Some(current) = self.current.take() else { return false };
        match current.position().filter(|p| *p > 0.0 && !ended(&current)) {
            Some(position) => self.positions.insert(current.track.key.clone(), position),
            None if current.player.is_some() => self.positions.remove(&current.track.key),
            None => None,
        };
        current.player.is_none()
    }

    fn fail(&mut self, message: Msg, detail: String) {
        if let Some(current) = self.current.take() {
            tracing::info!("couldn't play a file ({}): {detail}", current.track.mime);
            self.failed.insert(current.track.key, Failure { message, detail });
        }
    }
}

fn ended(playback: &Playback) -> bool {
    playback.player.as_ref().is_some_and(|p| p.state() == rune::PlayerState::Ended)
}

fn state(s: &mut State) -> Option<&mut PlayerState> {
    s.session_mut().map(|s| &mut s.features.player)
}

/// Plays `track`, or pauses it if it plays. Whatever else played stops, and continues from
/// there when it is played again.
pub fn toggle(s: &mut State, track: &Track, place: Place) {
    let Some(state) = state(s) else { return };
    match state.current.as_mut().filter(|c| c.track.key == track.key) {
        Some(current) => {
            current.playing = !current.playing;
            match &current.player {
                Some(player) if current.playing => player.play(),
                Some(player) => player.pause(),
                None => {}
            }
            refresh(s);
        }
        None => start(s, track, place),
    }
}

fn start(s: &mut State, track: &Track, place: Place) {
    stop(s);
    let Some(state) = state(s) else { return };
    state.failed.remove(&track.key);
    state.current = Some(Playback {
        track: track.clone(),
        place,
        player: None,
        clip: None,
        playing: true,
        scrub: None,
        shown: None,
        version: 0,
    });
    match &track.source {
        Source::Remote(media) => s.send(Command::LoadPlayback(Some(media.clone()))),
        Source::Bytes(bytes) => loaded(s, &track.key, Clip::new(bytes.clone())),
    }
    refresh(s);
}

/// Draft keys are scoped to a view; no position belongs to the next recording there.
pub fn forget_draft(s: &mut State, view: &str) {
    let Some(player) = state(s) else { return };
    let key = format!("draft-{view}");
    if player.current.as_ref().is_some_and(|current| *current.track.key == key) {
        player.current = None;
    }
    player.positions.remove(key.as_str());
    player.failed.remove(key.as_str());
}

/// Stops whatever plays; it continues from there when played again.
pub fn stop(s: &mut State) {
    refresh(s);
    if state(s).is_some_and(PlayerState::take) {
        s.send(Command::LoadPlayback(None));
    }
}

/// Moves `track` to `seconds`; `done` ends a drag. What doesn't play yet will start there.
pub fn seek(s: &mut State, track: &Track, seconds: f64, done: bool) {
    let Some(state) = state(s) else { return };
    match state.current.as_mut().filter(|c| c.track.key == track.key) {
        Some(Playback { player: Some(player), scrub, playing, .. }) => {
            let seconds = player.duration().map_or(seconds, |d| seconds.min(d - END_MARGIN).max(0.0));
            *scrub = (!done).then_some(seconds);
            match (done, track.kind) {
                // Moving away from the end carries on playing, or stays paused there.
                (true, _) => {
                    player.seek(seconds);
                    if *playing { player.play() } else { player.pause() }
                }
                (false, Kind::Video) => player.seek_fast(seconds),
                (false, _) => {}
            }
        }
        _ => drop(state.positions.insert(track.key.clone(), seconds)),
    }
    refresh(s);
    redraw_rows(s);
}

/// Skips `delta` seconds in what plays now.
pub fn skip(s: &mut State, delta: f64) {
    let Some(current) = state(s).and_then(|s| s.current.as_ref()) else { return };
    if let Some(position) = current.position() {
        let track = current.track.clone();
        seek(s, &track, (position + delta).max(0.0), true);
    }
}

pub fn set_volume(s: &mut State, volume: f32, muted: bool) {
    let Some(state) = state(s) else { return };
    (state.volume, state.muted) = (volume, muted);
    if let Some(player) = state.current.as_ref().filter(|c| c.track.kind == Kind::Video).and_then(|c| c.player.as_ref()) {
        player.set_volume(volume);
        player.set_muted(muted);
    }
}

fn next_speed(s: &mut State) {
    let Some(state) = state(s) else { return };
    let at = SPEEDS.iter().position(|speed| *speed == state.speed).unwrap_or_default();
    state.speed = SPEEDS[(at + 1) % SPEEDS.len()];
    if let Some(player) = state.current.as_ref().filter(|c| c.track.kind == Kind::Voice).and_then(|c| c.player.as_ref()) {
        player.set_rate(state.speed);
    }
    redraw_rows(s);
}

/// The file asked for with [`Command::LoadPlayback`] arrived.
pub fn loaded(s: &mut State, key: &str, clip: Result<Clip, String>) {
    let waker = s.waker.clone();
    let Some(state) = state(s) else { return };
    let Some(current) = state.current.as_mut().filter(|c| *c.track.key == *key && c.player.is_none()) else { return };
    match clip {
        Ok(clip) => {
            let track = &current.track;
            let source = clip.source(track);
            let player = if track.kind == Kind::Video { Player::new(source) } else { Player::audio(source) };
            match track.kind {
                Kind::Voice => player.set_rate(state.speed),
                Kind::Video => {
                    player.set_volume(state.volume);
                    player.set_muted(state.muted);
                }
                Kind::Audio => {}
            }
            if let Some(position) = state.positions.get(&track.key) {
                player.seek(*position);
            }
            if current.playing {
                player.play();
            }
            if let Some(waker) = waker {
                player.set_waker(waker);
            }
            current.player = Some(player);
            current.clip = Some(clip);
        }
        Err(err) => state.fail(msg!("This file couldn't be downloaded. Play it again to retry."), err),
    }
    redraw_rows(s);
}

/// Follows the playback; true when its controls need drawing again.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let Some(session) = s.session_mut() else { return false };
    if session.features.player.current.is_none() {
        return false;
    }
    if !controls_shown(session) {
        stop(s);
        return true;
    }
    let state = &mut session.features.player;
    let current = state.current.as_mut().expect("checked above");
    let Some(player) = &current.player else { return false };
    let next = match player.state() {
        rune::PlayerState::Failed(err) => {
            state.fail(msg!("This file can't be played here. Download it to open it in another app."), err);
            redraw_rows(s);
            return true;
        }
        rune::PlayerState::Ended if current.playing => {
            current.playing = false;
            next_voice(session)
        }
        _ => None,
    };
    if let Some((track, place)) = next {
        start(s, &track, place);
        return true;
    }
    let current = session.features.player.current.as_mut().expect("still there");
    if current.playing {
        tx.wake_after(TICK);
    }
    let shown = Some(current.shown());
    if current.shown == shown {
        return false;
    }
    current.shown = shown;
    redraw_rows(s);
    true
}

/// Whether the current playback still has controls: its message may have been deleted or its
/// room, thread or viewer closed.
fn controls_shown(session: &mut Session) -> bool {
    let Some(current) = &mut session.features.player.current else { return false };
    match &current.place {
        Place::Lightbox => session.lightbox.is_some(),
        Place::Draft(view) => session.features.voice.is_ready(view),
        Place::Message { view, id } => {
            let Some(view) = session.room.as_ref().and_then(|room| room.view(view)) else { return false };
            if view.version == current.version {
                return true;
            }
            current.version = view.version;
            // A message that isn't loaded, after a jump or a gap in the timeline, plays on.
            let row = view.items.iter().rev().filter_map(|row| event(row)).find(|e| e.id == *id || e.event_id.as_ref() == Some(&*id));
            row.is_none_or(|event| matches!(&event.content, Content::Audio(media) if *media.source.key() == current.track.key))
        }
    }
}

/// The voice message right after the one that ended, which Element plays next.
fn next_voice(session: &Session) -> Option<(Track, Place)> {
    let current = session.features.player.current.as_ref()?;
    let Place::Message { view, .. } = &current.place else { return None };
    let view = session.room.as_ref()?.view(view)?;
    let voice = |event: &EventRow| match &event.content {
        Content::Audio(media) if media.voice.is_some() => Some(Track::remote(media, Kind::Voice)),
        _ => None,
    };
    let mut messages = view.items.iter().filter_map(|row| event(row)).filter(|event| event.is_message());
    messages.find(|event| voice(event).is_some_and(|track| track.key == current.track.key))?;
    let next = messages.next()?;
    voice(next).map(|track| (track, Place::message(view, next)))
}

/// Draws the controls again on the next poll.
fn refresh(s: &mut State) {
    if let Some(current) = state(s).and_then(|s| s.current.as_mut()) {
        current.shown = None;
    }
}

/// Timeline rows are only rebuilt when their view's version changes.
fn redraw_rows(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.redraw_rows();
    }
}

/// An audio file or voice message in the timeline.
pub fn audio(s: &State, t: &Theme, view: &RoomView, event: &EventRow, media: &Media) -> El {
    let Some(session) = s.session() else { return el() };
    let place = Place::message(view, event);
    let (track, controls) = match &media.voice {
        Some(waveform) => {
            let track = Track::remote(media, Kind::Voice);
            let controls = voice_controls(&session.features.player, t, &event.id, &track, waveform, place, view.is_thread);
            (track, controls)
        }
        None => {
            let track = Track::remote(media, Kind::Audio);
            let controls = audio_controls(&session.features.player, t, &event.id, &track, media, place, view.is_thread);
            (track, controls)
        }
    };
    let mut column = col().gap(4.0).child(
        controls.padding(12.0).max_w_full().radius(12.0).fill(t.bg_subtle_secondary).self_start(),
    );
    if let Some((message, detail)) = session.features.player.status(&track).failure {
        column = column.child(
            row()
                .role("alert")
                .gap(6.0)
                .center_y()
                .help(detail)
                .child(icon(&icons::ERROR, 16.0).color(t.icon_critical))
                .child(text(message.tr()).font(font::BODY_SM).color(t.text_critical).shrink().wrap())
                // Audio files always have one.
                .children(media.voice.is_some().then(|| message::download_button(t, &format!("{}-save", event.id), media, 28.0))),
        );
    }
    column
}

/// Play or pause, the time, the waveform to seek in and the speed; on two lines where it is
/// `narrow`, as in the thread panel.
pub fn voice_controls(state: &PlayerState, t: &Theme, id: &str, track: &Track, waveform: &[f32], place: Place, narrow: bool) -> El {
    let status = state.status(track);
    let label = format!("{}×", state.speed);
    let speed = el()
        .key(format!("{id}-speed"))
        .role("button")
        .label(tr!("Playback speed {speed}", speed = label))
        .help(tr!("Playback speed"))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w(40.0)
        .h(24.0)
        .radius(12.0)
        .center()
        .fill(t.bg_canvas)
        .hover_fill(t.bg_tertiary_hovered)
        .child(text(label).font(font::BODY_XS).color(t.text_secondary))
        .on_press(next_speed);
    let play = play_button(t, id, track, &status, place);
    let bars = waveform_bar(t, id, track, &status, waveform);
    let controls = if narrow {
        let line = || row().gap(8.0).center_y();
        col()
            .w(NARROW_WIDTH)
            .gap(4.0)
            .child(line().child(play).child(bars.grow(1.0).min_w(0.0)))
            .child(line().child(clock(t, &status, 76.0).grow(1.0)).child(speed))
    } else {
        row().gap(12.0).center_y().child(play).child(clock(t, &status, 76.0)).child(bars.w(BARS_WIDTH).shrink().min_w(0.0)).child(speed)
    };
    controls.key(format!("{id}-voice")).role("group").label(tr!("Voice message"))
}

fn audio_controls(state: &PlayerState, t: &Theme, id: &str, track: &Track, media: &Media, place: Place, narrow: bool) -> El {
    let status = state.status(track);
    let mut about = col().grow(1.0).shrink().child(text(media.name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).truncate());
    if let Some(size) = media.size {
        about = about.child(text(ferrune_core::file_size(size)).font(font::BODY_SM).color(t.text_secondary));
    }
    col()
        .key(format!("{id}-audio"))
        .role("group")
        .label(tr!("Audio file {name}", name = media.name))
        .w(if narrow { NARROW_WIDTH } else { 360.0 })
        .gap(4.0)
        .child(
            row()
                .gap(12.0)
                .center_y()
                .child(play_button(t, id, track, &status, place))
                .child(about)
                .child(message::download_button(t, &format!("{id}-download"), media, 32.0)),
        )
        .child(row().gap(12.0).center_y().child(seek_bar(&t.kit(), id, track, &status)).child(clock(t, &status, 76.0)))
}

fn play_button(t: &Theme, id: &str, track: &Track, status: &Status, place: Place) -> El {
    let (glyph, label) = if status.playing { (&icons::PAUSE_SOLID, tr!("Pause")) } else { (&icons::PLAY_SOLID, tr!("Play")) };
    let track = track.clone();
    el().key(format!("{id}-play"))
        .role("button")
        .label(label)
        .help(label)
        .busy(status.loading)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(32.0, 32.0)
        .radius(16.0)
        .center()
        .fill(t.bg_canvas)
        .hover_fill(t.bg_tertiary_hovered)
        .child(if status.loading { Spinner::new().size(16.0).build(&t.kit()) } else { icon(glyph, 20.0).color(t.icon_primary) })
        .on_press(move |s: &mut State| toggle(s, &track, place.clone()))
}

/// The length, and once started the position too.
pub fn clock_text(status: &Status) -> String {
    match status.duration.map(time::length) {
        Some(total) if status.position > 0.0 || status.playing => format!("{} / {total}", time::length(status.position)),
        Some(total) => total,
        None => time::length(status.position),
    }
}

fn clock(t: &Theme, status: &Status, width: f32) -> El {
    text(clock_text(status)).font(font::BODY_SM).font_features([(*b"tnum", 1)]).color(t.text_secondary).w(width)
}

/// A slider over the length of `track`, filling its parent.
pub fn seek_bar(kit: &rune_kit::Kit, id: &str, track: &Track, status: &Status) -> El {
    let duration = status.duration.unwrap_or_default() as f32;
    let track = track.clone();
    rune_kit::Slider::new(format!("{id}-seek"), (status.position as f32).min(duration))
        .range(0.0..=duration.max(0.001))
        .keyboard_step(SKIP as f32)
        .label(tr!(ctx: "playback", "Position"))
        .hide_label()
        .value_text(clock_text(status))
        .control_size(rune_kit::ControlSize::Mini)
        .fill()
        .disabled(duration == 0.0)
        .on_change(move |s: &mut State, value, done| seek(s, &track, f64::from(value), done))
        .build(kit)
}

/// The waveform as bars, filled up to the position; a slider like [`seek_bar`].
fn waveform_bar(t: &Theme, id: &str, track: &Track, status: &Status, waveform: &[f32]) -> El {
    let duration = status.duration.unwrap_or_default();
    let played = if duration > 0.0 { (status.position / duration * BARS as f64) as usize } else { 0 };
    let track = track.clone();
    headless::Slider::new(format!("{id}-waveform"), status.position.min(duration) as f32)
        .range(0.0..=duration.max(0.001) as f32)
        .keyboard_step(SKIP as f32)
        .label(tr!(ctx: "playback", "Position"))
        .disabled(duration == 0.0)
        .on_change(move |s: &mut State, value, done| seek(s, &track, f64::from(value), done))
        .content(bars(t, bar_levels(waveform, BARS).into_iter().enumerate().map(|(i, level)| (level, i < played))))
        .build()
        .a11y_value(clock_text(status))
}

/// Level bars from the left, highlighted where the flag is set, sharing the given width.
pub fn bars(t: &Theme, levels: impl Iterator<Item = (f32, bool)>) -> El {
    row().w_full().h(BAR_HEIGHT).gap(BAR_GAP).center_y().children(levels.map(|(level, highlighted)| {
        el().grow(1.0)
            .min_w(0.0)
            .h(BAR_MIN + level.clamp(0.0, 1.0) * (BAR_HEIGHT - BAR_MIN))
            .radius(1.0)
            .fill(if highlighted { t.icon_accent } else { t.icon_tertiary })
            .a11y_hidden()
    }))
}

/// `count` bars for a waveform of any length: averaged down, or stretched when it is shorter.
fn bar_levels(waveform: &[f32], count: usize) -> Vec<f32> {
    if waveform.is_empty() {
        return vec![0.0; count];
    }
    let len = waveform.len();
    (0..count)
        .map(|bar| {
            let start = bar * len / count;
            let end = ((bar + 1) * len / count).max(start + 1);
            waveform[start..end].iter().sum::<f32>() / (end - start) as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use rune::{App, AppSpec, Env, Key, Runtime, prefs::Prefs};

    use ferrune_core::vm::TimelineRow;

    use super::*;
    use crate::{desktop::Desktop, ui::scenes};

    // The ignored tests may, rarely and under load, fail with "timed out waiting for GStreamer
    // preroll": that is Rune's decoder for windowless runs, which the app's window doesn't use.

    /// The app without a window, on a scene, with playback following the seconds given to `frame`.
    fn app(scene: &str) -> Runtime<State> {
        let spec = AppSpec {
            poll: Some(crate::ui::poll),
            on_key: Some(crate::ui::on_key),
            setup: Some(State::setup),
            ..AppSpec::new("Ferrune", (1280.0, 820.0), || State::new(None, Desktop::new(Prefs::memory(), "logs".into())), crate::ui::view)
        };
        let mut app = App::new(spec).headless_runtime((1280.0, 820.0), Env::default());
        let (_, setup) = scenes::SCENES.iter().find(|(name, _)| *name == scene).expect("a scene");
        setup(&mut app.state);
        app.frame(0.0);
        app
    }

    /// The voice messages of the open room.
    fn voices(s: &State) -> Vec<Track> {
        let room = s.session().and_then(|s| s.room.as_ref()).expect("an open room");
        let media = room.items.iter().filter_map(|row| event(row)).filter_map(|event| match &event.content {
            Content::Audio(media) => Some(media),
            _ => None,
        });
        media.map(|media| Track::remote(media, Kind::Voice)).collect()
    }

    fn place(id: &str) -> Place {
        Place::Message { view: "!design:example.org".into(), id: id.into() }
    }

    fn playing(s: &State, track: &Track) -> (bool, u64) {
        let status = s.session().expect("signed in").features.player.status(track);
        (status.playing, status.position as u64)
    }

    #[test]
    #[ignore = "needs GStreamer"]
    fn one_file_plays_at_a_time_and_continues_where_it_was() {
        let mut app = app("voice-message");
        let [first, second] = &voices(&app.state)[..] else { panic!("two voice messages") };
        app.frame(2.5);
        assert_eq!(playing(&app.state, first), (true, 13));

        scenes::play(&mut app.state, second, "$v2", 0.0);
        app.frame(2.1);
        assert_eq!(playing(&app.state, first), (false, 13));
        assert!(playing(&app.state, second).0);

        toggle(&mut app.state, first, place("$v1"));
        assert_eq!(playing(&app.state, first), (true, 13), "it is loading, and will continue there");
        assert!(!playing(&app.state, second).0);
    }

    #[test]
    #[ignore = "needs GStreamer"]
    fn the_next_voice_message_plays_after_one_ends() {
        let mut app = app("voice-message");
        let [first, second] = &voices(&app.state)[..] else { panic!("two voice messages") };
        app.frame(18.0);
        assert!(playing(&app.state, first).0);
        // Started at 11 of its 30 seconds.
        app.frame(1.5);
        app.frame(0.1);
        assert_eq!(playing(&app.state, first), (false, 0));
        assert!(playing(&app.state, second).0);
    }

    #[test]
    #[ignore = "needs GStreamer"]
    fn playback_stops_with_its_room_or_message() {
        let deleted = |s: &mut State| {
            let room = s.room_mut().expect("an open room");
            let index = room.items.iter().position(|row| event(row).is_some_and(|e| *e.id == *"v1")).expect("the message");
            let deleted = EventRow { content: Content::Redacted, ..event(&room.items[index]).expect("a message").clone() };
            room.items.set(index, Arc::new(TimelineRow::Event(Box::new(deleted))));
            room.version += 1;
        };
        let closed = |s: &mut State| s.session_mut().expect("signed in").room = None;
        for gone in [deleted as fn(&mut State), closed] {
            let mut app = app("voice-message");
            app.frame(1.0);
            assert!(app.state.session().is_some_and(|s| s.features.player.current.is_some()));
            gone(&mut app.state);
            app.frame(0.1);
            assert!(app.state.session().is_some_and(|s| s.features.player.current.is_none()));
        }
    }

    #[test]
    #[ignore = "needs GStreamer"]
    fn a_file_that_cannot_be_decoded_says_so() {
        let mut app = app("voice-message");
        let second = voices(&app.state).remove(1);
        toggle(&mut app.state, &second, place("$v2"));
        loaded(&mut app.state, &second.key, Clip::new((*b"not audio").into()));
        app.frame(0.1);
        app.frame(0.1);
        let status = app.state.session().expect("signed in").features.player.status(&second);
        assert!(status.failure.is_some() && !status.playing);
    }

    #[test]
    fn waveforms_of_any_length_fill_the_bars() {
        assert_eq!(bar_levels(&[], 3), [0.0; 3]);
        assert_eq!(bar_levels(&[0.2, 0.8], 4), [0.2, 0.2, 0.8, 0.8]);
        assert_eq!(bar_levels(&[0.0, 1.0, 0.5, 0.5, 1.0, 1.0], 3), [0.5, 0.5, 1.0]);
        assert_eq!(bar_levels(&[0.5; 1000], 48), [0.5; 48]);
    }

    #[test]
    fn containers_come_from_the_name_or_the_type() {
        assert_eq!(extension("Clip.MOV", "video/mp4"), "mov");
        assert_eq!(extension("Voice message", "audio/ogg; codecs=opus"), "ogg");
        assert_eq!(extension("Voice message", "audio/mp4"), "m4a");
        assert_eq!(extension("Voice message", ""), "");
    }

    // Advancing the clock here would decode more pictures, and Rune's decoder for windowless runs
    // pauses GStreamer after each, which can deadlock. The one for windows drops pictures instead.
    #[test]
    #[ignore = "needs GStreamer"]
    fn a_video_plays_in_the_viewer_until_it_closes() {
        let mut app = app("lightbox-video");
        let state = &app.state.session().expect("signed in").features.player;
        let player = state.current.as_ref().and_then(|c| c.player.as_ref()).expect("a player");
        assert_eq!(player.state(), rune::PlayerState::Playing);
        assert_eq!(player.natural_size(), Some((480, 270)));
        assert_eq!(player.has_sound(), Some(true));

        app.state.session_mut().expect("signed in").lightbox = None;
        app.frame(0.0);
        assert!(app.state.session().is_some_and(|s| s.features.player.current.is_none()));
    }

    #[test]
    fn keys_control_the_open_video() {
        let mut app = app("home");
        scenes::open_video(&mut app.state);
        app.frame(0.1);
        let mut press = |key: Key| {
            app.key(key.into());
            app.frame(0.1);
            let session = app.state.session().expect("signed in");
            let state = &session.features.player;
            (session.lightbox.as_ref().map(|l| l.full_screen), state.current.as_ref().is_some_and(|c| c.playing), state.muted, state.volume)
        };
        // Opening it plays it.
        assert_eq!(press(Key::Text(" ".into())), (Some(false), false, false, 1.0));
        assert_eq!(press(Key::Text(" ".into())), (Some(false), true, false, 1.0));
        assert_eq!(press(Key::Text("m".into())), (Some(false), true, true, 1.0));
        assert_eq!(press(Key::Down), (Some(false), true, false, 0.9));
        assert_eq!(press(Key::Text("f".into())), (Some(true), true, false, 0.9));
        assert_eq!(press(Key::Escape), (Some(false), true, false, 0.9), "Escape leaves full screen first");
        assert_eq!(press(Key::Escape), (None, false, false, 0.9));
    }

    #[test]
    #[ignore = "needs GStreamer"]
    fn skipping_stays_within_the_file() {
        let mut app = app("voice-message");
        let first = voices(&app.state).remove(0);
        skip(&mut app.state, SKIP);
        assert_eq!(playing(&app.state, &first), (true, 16));
        for _ in 0..4 {
            skip(&mut app.state, SKIP);
        }
        assert_eq!(playing(&app.state, &first), (true, 29), "short of the end, so it still ends by itself");
        for _ in 0..7 {
            skip(&mut app.state, -SKIP);
        }
        assert_eq!(playing(&app.state, &first), (true, 0));
    }

    #[test]
    #[ignore = "needs GStreamer"]
    fn playback_survives_scrolling_away() {
        let mut app = app("voice-message");
        let first = voices(&app.state).remove(0);
        let room = app.state.room_mut().expect("an open room");
        let filler = event(&room.items[3]).expect("a message").clone();
        let later = |i| Arc::new(TimelineRow::Event(Box::new(EventRow { id: format!("later-{i}").into(), ..filler.clone() })));
        room.items.extend((0..200).map(later));
        room.version += 1;
        assert!(app.find("v1-play").is_some());
        // The timeline stays at its end.
        app.frame(0.1);
        app.frame(3.0);
        assert!(app.find("v1-play").is_none(), "the row is no longer mounted");
        assert_eq!(playing(&app.state, &first), (true, 14));

        // Jumping elsewhere in the timeline unloads the message.
        let room = app.state.room_mut().expect("an open room");
        room.items.clear();
        room.version += 1;
        app.frame(1.0);
        assert_eq!(playing(&app.state, &first), (true, 15));
    }
}
