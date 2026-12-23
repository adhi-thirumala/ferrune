//! Recording voice messages in the composer: record, listen, then send or discard.

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};

use ferrune_core::{Command, VOICE_RATE, VoiceMessage, VoiceRequest};
use rune::{Color, Cursor, El, RecordFormat, Recorder, RecorderConfig, RecorderState, Tx, el, icon, row, text};

use crate::{
    app::{ComposerMode, RoomView, Session, State, event},
    icons,
    theme::{Theme, font},
    ui::{
        player::{self, Place, Track},
        time,
        widgets::icon_button,
    },
};

/// Element's limit on a voice message.
const MAX_LENGTH: Duration = Duration::from_secs(15 * 60);
/// How often the live waveform gets a bar.
const LEVEL_EVERY: Duration = Duration::from_millis(100);
/// Bars of the live waveform.
const LEVELS: usize = 48;

/// Recordings not sent yet, one per view: a room by its ID, a thread by its root's. They wait
/// there while the user looks at other rooms.
#[derive(Default)]
pub struct VoiceState {
    drafts: HashMap<Arc<str>, Draft>,
}

enum Draft {
    Recording(Recording),
    /// Waiting for the engine to encode it.
    Encoding,
    Ready(VoiceMessage),
}

pub struct Recording {
    recorder: Recorder,
    /// The newest input levels, oldest first.
    levels: VecDeque<f32>,
    /// How many levels were taken so far.
    taken: u64,
}

impl VoiceState {
    pub fn is_ready(&self, view: &str) -> bool {
        matches!(self.drafts.get(view), Some(Draft::Ready(_)))
    }

    /// The view being recorded in: there is one microphone, so at most one.
    fn recording(&self) -> Option<Arc<str>> {
        self.drafts.iter().find(|(_, draft)| matches!(draft, Draft::Recording(_))).map(|(view, _)| view.clone())
    }
}

/// The composer's record button; `None` hides it.
pub fn button(t: &Theme, view: &RoomView) -> Option<El> {
    if !Recorder::supported() || matches!(view.mode, ComposerMode::Edit { .. }) {
        return None;
    }
    let id = view.id.clone();
    Some(
        icon_button(t, &format!("{}-record", composer_key(view)), &icons::MIC_ON, "Record a voice message", 32.0)
            .on_press(move |s: &mut State| start(s, id.clone())),
    )
}

fn composer_key(view: &RoomView) -> &'static str {
    if view.is_thread { "thread-composer" } else { "composer" }
}

fn state(s: &mut State) -> Option<&mut VoiceState> {
    s.session_mut().map(|s| &mut s.features.voice)
}

/// Starts recording in `view`. The system may ask for microphone access first.
fn start(s: &mut State, view: Arc<str>) {
    player::stop(s);
    if let Some(other) = state(s).and_then(|s| s.recording()) {
        finish(s, &other);
    }
    let config = RecorderConfig::new(RecordFormat::Wav).sample_rate(VOICE_RATE).max_duration(MAX_LENGTH);
    let recorder = match Recorder::to_memory_with_config(config) {
        Ok(recorder) => recorder,
        Err(err) => return s.toast(format!("Couldn't record a voice message: {err}"), true),
    };
    if let Some(waker) = s.waker.clone() {
        recorder.set_waker(waker);
    }
    recorder.start();
    if let Some(state) = state(s) {
        state.drafts.insert(view, Draft::Recording(Recording { recorder, levels: VecDeque::with_capacity(LEVELS), taken: 0 }));
    }
}

/// Ends the recording in `view` and has it encoded.
fn finish(s: &mut State, view: &Arc<str>) {
    let Some(state) = state(s) else { return };
    let Some(Draft::Recording(recording)) = state.drafts.remove(view) else { return };
    // Still asking for permission or opening the microphone: nothing to keep.
    if recording.recorder.state() == RecorderState::Starting {
        return recording.recorder.cancel();
    }
    // Stopped by itself at the longest length.
    let finished = match recording.recorder.recording() {
        Some(finished) => Ok(finished),
        None => recording.recorder.stop(),
    };
    match finished.map(|recording| recording.bytes) {
        Ok(Some(wav)) => {
            state.drafts.insert(view.clone(), Draft::Encoding);
            s.send(Command::EncodeVoice { id: view.clone(), wav });
        }
        Ok(None) => s.toast("Couldn't record a voice message: nothing was recorded", true),
        Err(err) => s.toast(format!("Couldn't record a voice message: {err}"), true),
    }
}

/// Throws away the recording in `view`, finished or not.
fn discard(s: &mut State, view: &str) {
    let Some(state) = state(s) else { return };
    if let Some(Draft::Recording(recording)) = state.drafts.remove(view) {
        recording.recorder.cancel();
    }
}

/// The engine encoded the recording of view `id`.
pub fn encoded(s: &mut State, id: &str, voice: Result<VoiceMessage, String>) {
    let Some(state) = state(s) else { return };
    let Some(draft @ Draft::Encoding) = state.drafts.get_mut(id) else { return };
    match voice {
        Ok(voice) => *draft = Draft::Ready(voice),
        Err(err) => {
            state.drafts.remove(id);
            s.toast(format!("Couldn't record a voice message: {err}"), true);
        }
    }
}

fn send(s: &mut State, id: &Arc<str>, tx: &mut Tx) {
    let Some(state) = state(s) else { return };
    let Some(Draft::Ready(voice)) = state.drafts.remove(id) else { return };
    let Some(view) = s.view_mut(id) else { return };
    let timeline = if view.is_thread { "thread-timeline" } else { "timeline" };
    let reply_to = match std::mem::replace(&mut view.mode, ComposerMode::Normal) {
        ComposerMode::Reply(row) => event(&row).and_then(|e| e.event_id.clone()),
        mode => {
            view.mode = mode;
            None
        }
    };
    s.send_in(id, Command::Voice(VoiceRequest::Send { voice, reply_to }));
    tx.scroll_to_bottom(timeline);
}

fn is_open(session: &Session, view: &str) -> bool {
    session.room.as_ref().is_some_and(|room| room.view(view).is_some())
}

/// Follows the recording; true when the composer needs drawing again.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let Some(session) = s.session_mut() else { return false };
    let Some(view) = session.features.voice.recording() else { return false };
    let open = is_open(session, &view);
    let Some(Draft::Recording(recording)) = session.features.voice.drafts.get_mut(&view) else { return false };
    let message = match recording.recorder.state() {
        // Leaving the room ends the recording but keeps it, as Element does.
        RecorderState::Starting | RecorderState::Recording if !open => {
            finish(s, &view);
            return true;
        }
        RecorderState::Recording => {
            tx.wake_after(LEVEL_EVERY / 2);
            let due = (recording.recorder.elapsed() / LEVEL_EVERY.as_secs_f64()) as u64;
            if due <= recording.taken {
                return false;
            }
            recording.taken = due;
            if recording.levels.len() == LEVELS {
                recording.levels.pop_front();
            }
            recording.levels.push_back(recording.recorder.level().meter());
            return true;
        }
        RecorderState::Starting | RecorderState::Paused => return false,
        RecorderState::Stopped => {
            finish(s, &view);
            return true;
        }
        RecorderState::Interrupted(reason) => {
            finish(s, &view);
            format!("The recording ended early: {reason}")
        }
        RecorderState::Failed(reason) => {
            discard(s, &view);
            format!("Couldn't record a voice message: {reason}")
        }
        _ => {
            discard(s, &view);
            return true;
        }
    };
    s.toast(message, true);
    true
}

/// What replaces the message box of `view` while it has a recording.
pub fn panel(s: &State, t: &Theme, view: &RoomView) -> Option<El> {
    let session = s.session()?;
    let draft = session.features.voice.drafts.get(&view.id)?;
    let key = composer_key(view);
    let id = view.id.clone();
    let delete = icon_button(t, &format!("{key}-voice-delete"), &icons::DELETE, "Delete the recording", 32.0).on_press({
        let id = id.clone();
        move |s: &mut State| discard(s, &id)
    });
    let bar = row()
        .key(format!("{key}-voice"))
        .role("group")
        .label("Voice message")
        .px(8.0)
        .gap(8.0)
        .center_y()
        .min_h(44.0)
        .radius(12.0)
        .fill(t.bg_canvas)
        .border(1.0, t.border_interactive_secondary)
        .child(delete);
    Some(match draft {
        Draft::Recording(recording) => bar.child(live(t, recording)).child(
            el().key(format!("{key}-voice-stop"))
                .role("button")
                .label("Stop recording")
                .help("Stop recording")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .size(32.0, 32.0)
                .radius(16.0)
                .center()
                .border(1.0, t.border_interactive_secondary)
                .hover_fill(t.bg_tertiary_hovered)
                .child(icon(&icons::STOP_SOLID, 18.0).color(t.icon_critical))
                .on_press(move |s: &mut State| finish(s, &id)),
        ),
        Draft::Encoding => {
            bar.busy(true).child(text("Preparing your voice message…").font(font::BODY_MD).color(t.text_secondary).grow(1.0).shrink())
        }
        Draft::Ready(voice) => {
            let track = Track::recording(format!("draft-{id}").into(), voice);
            let failure = session.features.player.status(&track).failure;
            let controls = player::voice_controls(
                &session.features.player,
                t,
                &format!("{key}-draft"),
                &track,
                &voice.waveform,
                Place::Draft(id.clone()),
            );
            bar.child(el().grow(1.0).shrink().child(controls))
                .children(failure.map(|(message, detail)| text(message).font(font::BODY_SM).color(t.text_critical).help(detail)))
                .child(
                    el().key(format!("{key}-voice-send"))
                        .role("button")
                        .label("Send voice message")
                        .help("Send voice message")
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .size(32.0, 32.0)
                        .radius(16.0)
                        .center()
                        .fill(t.bg_accent)
                        .hover_fill(t.bg_accent_hovered)
                        .child(icon(&icons::SEND_SOLID, 18.0).color(t.icon_on_solid))
                        .on_press(move |s: &mut State, tx: &mut Tx| send(s, &id, tx)),
                )
        }
    })
}

/// The red dot, length and latest levels of a recording in progress.
fn live(t: &Theme, recording: &Recording) -> El {
    let starting = recording.recorder.state() == RecorderState::Starting;
    let line = if starting { "Waiting for the microphone…".to_owned() } else { time::length(recording.recorder.elapsed()) };
    let missing = LEVELS - recording.levels.len();
    let levels = std::iter::repeat_n(0.0, missing).chain(recording.levels.iter().copied()).map(|level| (level, false));
    let mut live = row()
        .grow(1.0)
        .shrink()
        .gap(8.0)
        .center_y()
        .child(el().size(10.0, 10.0).radius(5.0).fill(if starting { Color::TRANSPARENT } else { t.icon_critical }))
        .child(
            text(line)
                .role("timer")
                .label("Recording length")
                .font(font::BODY_MD)
                .font_features([(*b"tnum", 1)])
                .color(t.text_primary)
                .min_w(48.0),
        );
    if !starting {
        live = live.child(player::bars(t, levels));
    }
    live
}

/// A recording in progress in `view`, for UI previews.
pub fn preview(state: &mut VoiceState, view: &Arc<str>, levels: impl IntoIterator<Item = f32>) {
    let recorder = Recorder::to_memory();
    recorder.start();
    let levels: VecDeque<f32> = levels.into_iter().take(LEVELS).collect();
    let taken = levels.len() as u64;
    state.drafts.insert(view.clone(), Draft::Recording(Recording { recorder, levels, taken }));
}

/// A finished recording waiting in `view`, for UI previews.
pub fn preview_ready(state: &mut VoiceState, view: &Arc<str>, voice: VoiceMessage) {
    state.drafts.insert(view.clone(), Draft::Ready(voice));
}
