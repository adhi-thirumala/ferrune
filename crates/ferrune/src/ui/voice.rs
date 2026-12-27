//! Recording voice messages in the composer: record, listen, then send or discard.

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};

use ferrune_core::{Command, VOICE_RATE, VoiceMessage, VoiceRequest};
use ferrune_l10n::tr;
use rune::{Color, Cursor, El, RecordFormat, Recorder, RecorderConfig, RecorderState, Tx, el, icon, row, text};

use crate::{
    app::{ComposerMode, RoomView, State, event},
    icons,
    theme::{Theme, font},
    ui::{
        composer,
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
    if !Recorder::supported() || !is_shown(view) {
        return None;
    }
    let id = view.id.clone();
    Some(
        icon_button(t, &composer::key(view.is_thread, "record"), &icons::MIC_ON, tr!("Record a voice message"), 32.0)
            .on_press(move |s: &mut State| start(s, id.clone())),
    )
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
        Err(err) => return s.toast(tr!("Couldn't record a voice message: {err}", err), true),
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
        Ok(None) => s.toast(tr!("Couldn't record a voice message: nothing was recorded"), true),
        Err(err) => s.toast(tr!("Couldn't record a voice message: {err}", err), true),
    }
}

/// Throws away the recording in `view`, finished or not.
fn discard(s: &mut State, view: &str) {
    let Some(state) = state(s) else { return };
    if let Some(Draft::Recording(recording)) = state.drafts.remove(view) {
        recording.recorder.cancel();
    }
    player::forget_draft(s, view);
}

/// The engine encoded the recording of view `id`.
pub fn encoded(s: &mut State, id: &str, voice: Result<VoiceMessage, String>) {
    let Some(state) = state(s) else { return };
    let Some(draft @ Draft::Encoding) = state.drafts.get_mut(id) else { return };
    match voice {
        Ok(voice) => *draft = Draft::Ready(voice),
        Err(err) => {
            state.drafts.remove(id);
            s.toast(tr!("Couldn't record a voice message: {err}", err), true);
        }
    }
}

fn send(s: &mut State, id: &Arc<str>, tx: &mut Tx) {
    let Some(state) = state(s) else { return };
    let Some(Draft::Ready(voice)) = state.drafts.remove(id) else { return };
    player::forget_draft(s, id);
    let Some(view) = s.view_mut(id) else { return };
    let timeline = composer::key(view.is_thread, "timeline");
    let reply_to = match &view.mode {
        ComposerMode::Reply(row) => event(row).and_then(|e| e.event_id.clone()),
        _ => None,
    };
    s.send_in(id, Command::Voice(VoiceRequest::Send { voice, reply_to }));
    composer::cancel_mode(s, id);
    composer::refocus(s, id, tx);
    tx.scroll_to_bottom(timeline);
}

/// Whether `view` shows its recording: its room or thread is open, and not editing a message.
fn is_shown(view: &RoomView) -> bool {
    !matches!(view.mode, ComposerMode::Edit { .. })
}

/// Follows the recording; true when the composer needs drawing again.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let Some(session) = s.session_mut() else { return false };
    let Some(view) = session.features.voice.recording() else { return false };
    let shown = session.room.as_ref().and_then(|room| room.view(&view)).is_some_and(is_shown);
    let Some(Draft::Recording(recording)) = session.features.voice.drafts.get_mut(&view) else { return false };
    let message = match recording.recorder.state() {
        // Leaving the room ends the recording but keeps it, as Element does. So does editing.
        RecorderState::Starting | RecorderState::Recording if !shown => {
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
            tr!("The recording ended early: {reason}", reason)
        }
        RecorderState::Failed(reason) => {
            discard(s, &view);
            tr!("Couldn't record a voice message: {err}", err = reason)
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
    if !is_shown(view) {
        return None;
    }
    let session = s.session()?;
    let draft = session.features.voice.drafts.get(&view.id)?;
    let key = composer::key(view.is_thread, "composer");
    let id = view.id.clone();
    let delete = icon_button(t, &format!("{key}-voice-delete"), &icons::DELETE, tr!("Delete the recording"), 32.0).on_press({
        let id = id.clone();
        move |s: &mut State, tx: &mut Tx| {
            discard(s, &id);
            composer::refocus(s, &id, tx);
        }
    });
    let bar = row()
        .key(format!("{key}-voice"))
        .role("group")
        .label(tr!("Voice message"))
        .px(8.0)
        .py(4.0)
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
                .label(tr!("Stop recording"))
                .help(tr!("Stop recording"))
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
            bar.busy(true).child(text(tr!("Preparing your voice message…")).font(font::BODY_MD).color(t.text_secondary).grow(1.0).shrink())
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
                view.is_thread,
            );
            bar.child(el().grow(1.0).shrink().child(controls))
                .children(failure.map(|(message, detail)| text(message.tr()).font(font::BODY_SM).color(t.text_critical).help(detail)))
                .child(
                    el().key(format!("{key}-voice-send"))
                        .role("button")
                        .label(tr!("Send voice message"))
                        .help(tr!("Send voice message"))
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
    let line = if starting { tr!("Waiting for the microphone…").to_owned() } else { time::length(recording.recorder.elapsed()) };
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
                .label(tr!("Recording length"))
                .font(font::BODY_MD)
                .font_features([(*b"tnum", 1)])
                .color(t.text_primary)
                .min_w(48.0),
        );
    if !starting {
        live = live.child(player::bars(t, levels).max_w(player::BARS_WIDTH).shrink().min_w(0.0));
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

#[cfg(test)]
mod tests {
    use rune::{App, AppSpec, Env, FakeMicrophone, MicPermission, Runtime, prefs::Prefs};

    use super::*;
    use crate::{desktop::Desktop, ui::scenes};

    const ROOM: &str = "!design:example.org";

    /// The app without a window in an open room; it records from the fake microphone installed.
    fn app() -> Runtime<State> {
        let spec = AppSpec {
            poll: Some(crate::ui::poll),
            setup: Some(State::setup),
            ..AppSpec::new("Ferrune", (1280.0, 820.0), || State::new(None, Desktop::new(Prefs::memory(), "logs".into())), crate::ui::view)
        };
        let mut app = App::new(spec).headless_runtime((1280.0, 820.0), Env::default());
        let (_, home) = scenes::SCENES.iter().find(|(name, _)| *name == "home").expect("a scene");
        home(&mut app.state);
        app.frame(0.0);
        app
    }

    fn draft(s: &State) -> Option<&Draft> {
        s.session().and_then(|s| s.features.voice.drafts.get(ROOM))
    }

    #[test]
    fn leaving_the_room_ends_a_recording_but_keeps_it() {
        FakeMicrophone::sine(440.0, 0.5).install();
        let mut app = app();
        start(&mut app.state, ROOM.into());
        for _ in 0..20 {
            app.frame(0.1);
        }
        let Some(Draft::Recording(recording)) = draft(&app.state) else { panic!("recording") };
        assert!(recording.levels.len() > 10 && recording.levels.back().is_some_and(|l| *l > 0.5));

        app.state.session_mut().expect("signed in").room = None;
        app.frame(0.1);
        assert!(matches!(draft(&app.state), Some(Draft::Encoding)));
        let voice = VoiceMessage { ogg: Arc::new([]), duration: Duration::from_secs(2), waveform: Arc::new([1.0]) };
        encoded(&mut app.state, ROOM, Ok(voice));
        assert!(matches!(draft(&app.state), Some(Draft::Ready(_))), "waits for the user to come back");
    }

    #[test]
    fn a_denied_microphone_is_reported() {
        FakeMicrophone::sine(440.0, 0.5).permission(MicPermission::Denied).install();
        let mut app = app();
        start(&mut app.state, ROOM.into());
        app.frame(0.1);
        assert!(draft(&app.state).is_none());
        assert!(app.state.toasts.iter().any(|toast| toast.error && toast.text.starts_with("Couldn't record")));
    }

    #[test]
    fn a_cancelled_recording_is_gone() {
        FakeMicrophone::sine(440.0, 0.5).install();
        let mut app = app();
        start(&mut app.state, ROOM.into());
        app.frame(1.0);
        discard(&mut app.state, ROOM);
        app.frame(0.1);
        assert!(draft(&app.state).is_none() && app.state.toasts.is_empty());
    }

    fn finished(s: &mut State) {
        let voice = VoiceMessage { ogg: Arc::new([1]), duration: Duration::from_secs(2), waveform: Arc::new([1.0]) };
        preview_ready(state(s).expect("signed in"), &ROOM.into(), voice);
    }

    #[test]
    fn a_replacement_recording_starts_from_the_beginning() {
        let mut app = app();
        let s = &mut app.state;
        let track = |s: &State| {
            let Some(Draft::Ready(voice)) = draft(s) else { panic!("draft") };
            Track::recording(format!("draft-{ROOM}").into(), voice)
        };
        for send_it in [false, true] {
            finished(s);
            player::seek(s, &track(s), 1.0, true);
            assert_eq!(s.session().unwrap().features.player.status(&track(s)).position, 1.0);
            if send_it {
                send(s, &ROOM.into(), &mut Tx::default());
            } else {
                discard(s, ROOM);
            }
            finished(s);
            assert_eq!(s.session().unwrap().features.player.status(&track(s)).position, 0.0);
        }
    }

    #[test]
    fn sending_leaves_the_reply_and_keeps_the_text() {
        let mut app = app();
        let room = app.state.room_mut().expect("an open room");
        room.mode = ComposerMode::Reply(room.items[3].clone());
        room.composer.insert("Still writing");
        finished(&mut app.state);
        app.frame(0.1);
        app.click("composer-voice-send");
        app.frame(0.1);
        assert!(draft(&app.state).is_none());
        let room = app.state.room_mut().expect("an open room");
        assert!(matches!(room.mode, ComposerMode::Normal));
        assert_eq!(room.composer.text, "Still writing");
    }

    #[test]
    fn editing_a_message_sets_the_recording_aside() {
        FakeMicrophone::sine(440.0, 0.5).install();
        let mut app = app();
        start(&mut app.state, ROOM.into());
        app.frame(1.0);
        assert!(app.find("composer").is_none() && app.find("composer-voice-stop").is_some());
        let room = app.state.room_mut().expect("an open room");
        let row = room.items[5].clone();
        let item = event(&row).expect("a message").item.clone();
        room.mode = ComposerMode::Edit { item, row };
        app.frame(0.1);
        assert!(app.find("composer").is_some(), "the message can be edited");
        assert!(matches!(draft(&app.state), Some(Draft::Encoding)), "the microphone is off");

        finished(&mut app.state);
        composer::cancel_mode(&mut app.state, ROOM);
        app.invalidate();
        app.frame(0.1);
        assert!(app.find("composer-voice-send").is_some(), "the recording is back");
    }
}
