//! Call sounds: what should be playing, and the audio worker that plays it.
//!
//! Incoming rings are visual only; the sound follows from [`tone`], a pure function of the call
//! state and the desktop preferences. One worker thread owns the Rune [`AudioClipPlayer`]s, so
//! synthesizing clips and opening audio devices never runs on the UI thread, and a computer with
//! no output device only logs once and stays silent.

use std::{
    collections::HashMap,
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

use ferrune_core::{IncomingCall, vm::NotifyMode};
use rune::{AudioClip, AudioClipPlayer};
use tracing::warn;

use crate::app::State;

const SAMPLE_RATE: u32 = 48_000;
/// Ceiling after normalizing each clip, leaving headroom for the player's volume.
const PEAK: f32 = 0.8;

/// What the call state asks to hear.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tone {
    #[default]
    Silent,
    /// The looping ringtone for one or more incoming calls (one loop however many ring).
    Ringtone,
    /// A single soft tone for a call coming in while already in a call.
    CallWaiting,
    /// The looping ringback while a direct call waits for the other side.
    Ringback,
    /// A short tone when a call we were in ends.
    EndOfCall,
}

/// The call facts the sound decision depends on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallSignals {
    pub in_call: bool,
    /// The call we are in is a direct call nobody else has joined yet.
    pub waiting: bool,
    /// At least one incoming ring is present that may sound: its room isn't muted and it isn't
    /// the call we are already in.
    pub incoming: bool,
}

/// The preferences that gate and scale call sounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoundSettings {
    /// "Play a ringtone for incoming calls".
    pub ringtone: bool,
    /// Desktop notifications, the app's Do-not-disturb switch.
    pub notifications: bool,
    /// Ringtone volume, `0..=100`.
    pub volume: u8,
}

/// What should be playing now, given the previous call state, the current one and preferences.
///
/// Incoming-call sounds (the ringtone and the call-waiting tone) honour the ringtone toggle,
/// notifications off and muted rooms (the caller folds muted rooms into `incoming`). The sounds
/// of a call you are already in (ringback and the end-of-call tone) play regardless of
/// notifications, and the end-of-call tone plays once, on the transition out of a call.
pub fn tone(last: CallSignals, now: CallSignals, settings: &SoundSettings) -> Tone {
    if now.in_call {
        if now.incoming && settings.ringtone && settings.notifications {
            Tone::CallWaiting
        } else if now.waiting {
            Tone::Ringback
        } else {
            Tone::Silent
        }
    } else if now.incoming && settings.ringtone && settings.notifications {
        Tone::Ringtone
    } else if last.in_call {
        Tone::EndOfCall
    } else {
        Tone::Silent
    }
}

/// The call-sound player owned by [`State`].
#[derive(Default)]
pub struct Sounds {
    worker: Option<Worker>,
    last: CallSignals,
    tone: Tone,
    volume: u8,
}

impl Sounds {
    /// Applies `now` and `settings`, starting, stopping or re-voicing playback as needed.
    pub fn apply(&mut self, now: CallSignals, settings: &SoundSettings) {
        let next = tone(self.last, now, settings);
        self.last = now;
        let changed_volume = settings.volume != self.volume;
        self.volume = settings.volume;
        if next == self.tone {
            if changed_volume && next != Tone::Silent {
                self.send(Action::Volume(gain(settings.volume)));
            }
            return;
        }
        self.tone = next;
        let once = matches!(next, Tone::CallWaiting | Tone::EndOfCall);
        self.send(Action::Play { tone: next, volume: gain(settings.volume), once });
    }

    /// Plays the ringtone once at `volume` for the settings Test button. Ignored while a call
    /// sound is already playing, so it can never cut off a real ring or call.
    pub fn preview(&mut self, volume: u8) {
        if self.tone != Tone::Silent {
            return;
        }
        self.send(Action::Play { tone: Tone::Ringtone, volume: gain(volume), once: true });
    }

    /// Stops everything and forgets the call state: logout or app quit.
    pub fn stop(&mut self) {
        self.last = CallSignals::default();
        self.tone = Tone::Silent;
        if let Some(worker) = self.worker.take() {
            let _ = worker.tx.send(Action::Stop);
        }
    }

    fn send(&mut self, action: Action) {
        if self.worker.is_none() {
            if !matches!(action, Action::Play { tone, .. } if tone != Tone::Silent) {
                return;
            }
            match Worker::start() {
                Some(worker) => self.worker = Some(worker),
                None => return,
            }
        }
        if let Some(worker) = &self.worker
            && worker.tx.send(action).is_err()
        {
            self.worker = None;
        }
    }
}

/// Folds the live rings and the call we're in into the signals [`tone`] reads. A ring from the
/// call we are already in, or from a muted room, doesn't count as an incoming call.
pub fn call_signals(
    rings: &[IncomingCall],
    in_call_room: Option<&str>,
    waiting: bool,
    notify: impl Fn(&str) -> NotifyMode,
) -> CallSignals {
    let incoming = rings.iter().any(|ring| in_call_room != Some(&*ring.room) && notify(&ring.room) != NotifyMode::Mute);
    CallSignals { in_call: in_call_room.is_some(), waiting: in_call_room.is_some() && waiting, incoming }
}

/// Recomputes the call sound from the current calls, rooms and preferences.
pub fn refresh(s: &mut State) {
    let call = s.calls.call.as_deref();
    let session = s.session();
    let waiting = s.calls.waiting
        && call.is_some_and(|call| {
            session.is_some_and(|session| session.rooms.iter().any(|room| *room.id == *call.room && room.is_dm))
        });
    let signals = call_signals(&s.calls.rings, call.map(|call| &*call.room), waiting, |id| {
        session
            .and_then(|session| session.rooms.iter().find(|room| *room.id == *id))
            .map_or(NotifyMode::Default, |room| room.notify)
    });
    let prefs = &s.desktop.prefs;
    let settings = SoundSettings { ringtone: prefs.ringtone, notifications: prefs.notifications, volume: prefs.ringtone_volume };
    s.sounds.apply(signals, &settings);
}

/// Plays the ringtone once for the Test button in Settings.
pub fn preview(s: &mut State) {
    s.sounds.preview(s.desktop.prefs.ringtone_volume);
}

fn gain(volume: u8) -> f32 {
    f32::from(volume.min(100)) / 100.0
}

struct Worker {
    tx: Sender<Action>,
}

enum Action {
    Play { tone: Tone, volume: f32, once: bool },
    Volume(f32),
    Stop,
}

impl Worker {
    fn start() -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        match thread::Builder::new().name("ferrune sounds".into()).spawn(move || run(rx)) {
            Ok(_) => Some(Self { tx }),
            Err(err) => {
                warn!("couldn't start the call sound player: {err}");
                None
            }
        }
    }
}

/// Owns the players and clips on its own thread: messages arrive in order, so a ring that ends
/// before the device opens is never played late.
fn latest(mut action: Action, rx: &Receiver<Action>) -> Action {
    while let Ok(next) = rx.try_recv() {
        match (&mut action, next) {
            (Action::Play { volume, .. }, Action::Volume(value)) => *volume = value,
            (Action::Play { tone: Tone::EndOfCall, .. }, Action::Play { tone: Tone::Silent, .. }) => {}
            (_, next) => action = next,
        }
    }
    action
}

fn run(rx: Receiver<Action>) {
    let mut players: HashMap<Tone, AudioClipPlayer> = HashMap::new();
    let mut playing: Option<(Tone, bool)> = None;
    let mut unavailable = false;
    let mut pending = None;
    while let Some(action) = pending.take().or_else(|| rx.recv().ok()) {
        match action {
            Action::Play { tone: Tone::Silent, .. } => {
                // A looping tone stops at once; a one-shot tone is left to finish.
                if let Some((prev, once)) = playing
                    && !once
                {
                    if let Some(player) = players.get(&prev) {
                        player.stop();
                    }
                    playing = None;
                }
            }
            Action::Play { tone, volume, once } => {
                if let Some((prev, prev_once)) = playing {
                    if prev == tone && !once && !prev_once {
                        if let Some(player) = players.get(&tone) {
                            player.set_volume(volume);
                        }
                        continue;
                    }
                    if let Some(player) = players.get(&prev) {
                        player.stop();
                    }
                    playing = None;
                }
                if unavailable {
                    continue;
                }
                let player = match players.get(&tone) {
                    Some(player) => player.clone(),
                    None => {
                        let Some(clip) = clip(tone) else { continue };
                        match AudioClipPlayer::open(clip) {
                            Ok(player) => {
                                players.insert(tone, player.clone());
                                player
                            }
                            Err(err) => {
                                warn!("call sounds are off: no audio output: {err}");
                                unavailable = true;
                                continue;
                            }
                        }
                    }
                };
                // Opening a device can block. Reconcile changes before starting audio.
                let next = latest(Action::Play { tone, volume, once }, &rx);
                let volume = match next {
                    Action::Play { tone: new, volume, once: single } if new == tone && once == single => volume,
                    _ => {
                        pending = Some(next);
                        continue;
                    }
                };
                player.set_looping(!once);
                player.set_volume(volume);
                player.stop();
                player.play();
                playing = Some((tone, once));
            }
            Action::Volume(volume) => {
                if let Some((tone, _)) = playing
                    && let Some(player) = players.get(&tone)
                {
                    player.set_volume(volume);
                }
            }
            Action::Stop => {
                for player in players.values() {
                    player.stop();
                }
                playing = None;
            }
        }
    }
}

fn clip(tone: Tone) -> Option<AudioClip> {
    let samples = match tone {
        Tone::Ringtone => ringtone(),
        Tone::CallWaiting => call_waiting(),
        Tone::Ringback => ringback(),
        Tone::EndOfCall => end_of_call(),
        Tone::Silent => return None,
    };
    match AudioClip::from_pcm_f32(SAMPLE_RATE, 1, samples) {
        Ok(clip) => Some(clip),
        Err(err) => {
            warn!("couldn't build the {tone:?} call sound: {err}");
            None
        }
    }
}

fn buffer(seconds: f32) -> Vec<f32> {
    vec![0.0; (seconds * SAMPLE_RATE as f32).round() as usize]
}

/// Mixes a decaying harmonic note, with a short attack and release so it never clicks.
fn note(out: &mut [f32], start: f32, duration: f32, freq: f32, amp: f32) {
    let sr = SAMPLE_RATE as f32;
    let first = (start * sr).round() as usize;
    let end = (first + (duration * sr).round() as usize).min(out.len());
    if first >= end {
        return;
    }
    let slice = &mut out[first..end];
    let frames = slice.len();
    let len = frames as f32;
    let attack = (0.006 * sr).min(len * 0.25).max(1.0);
    let release = (0.05 * sr).min(len * 0.4).max(1.0);
    for (i, sample) in slice.iter_mut().enumerate() {
        let t = i as f32 / sr;
        let phase = std::f32::consts::TAU * freq * t;
        let body = phase.sin() + 0.30 * (2.0 * phase).sin() + 0.10 * (3.0 * phase).sin();
        let fade_in = (i as f32 / attack).min(1.0);
        let fade_out = ((frames - i) as f32 / release).min(1.0);
        let decay = (-t * 3.0).exp();
        *sample += body * amp * fade_in * fade_out * decay;
    }
}

/// Mixes a steady pair of tones with soft edges, as telephone ringback.
fn steady(out: &mut [f32], start: f32, duration: f32, freqs: [f32; 2], amp: f32) {
    let sr = SAMPLE_RATE as f32;
    let first = (start * sr).round() as usize;
    let end = (first + (duration * sr).round() as usize).min(out.len());
    if first >= end {
        return;
    }
    let slice = &mut out[first..end];
    let frames = slice.len();
    let len = frames as f32;
    let attack = (0.03 * sr).min(len * 0.25).max(1.0);
    let release = (0.03 * sr).min(len * 0.25).max(1.0);
    for (i, sample) in slice.iter_mut().enumerate() {
        let t = i as f32 / sr;
        let phase = std::f32::consts::TAU * t;
        let body = (phase * freqs[0]).sin() + (phase * freqs[1]).sin();
        let fade_in = (i as f32 / attack).min(1.0);
        let fade_out = ((frames - i) as f32 / release).min(1.0);
        *sample += body * amp * fade_in * fade_out;
    }
}

fn normalize(samples: &mut [f32]) {
    let peak = samples.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
    if peak > PEAK {
        let scale = PEAK / peak;
        for s in samples {
            *s *= scale;
        }
    }
}

/// A gentle rising two-phrase chime that loops cleanly from its trailing silence.
fn ringtone() -> Vec<f32> {
    let mut out = buffer(2.4);
    for (start, duration, freq, amp) in [
        (0.00, 0.55, 1318.51, 0.40),
        (0.16, 0.55, 1108.73, 0.42),
        (0.32, 0.75, 880.0, 0.46),
        (1.20, 0.55, 1318.51, 0.36),
        (1.36, 0.55, 1108.73, 0.38),
        (1.52, 0.75, 880.0, 0.42),
    ] {
        note(&mut out, start, duration, freq, amp);
    }
    normalize(&mut out);
    out
}

/// Two soft descending notes, short enough to stay out of the way of a call.
fn call_waiting() -> Vec<f32> {
    let mut out = buffer(0.55);
    note(&mut out, 0.00, 0.20, 783.99, 0.30);
    note(&mut out, 0.16, 0.26, 659.25, 0.26);
    normalize(&mut out);
    out
}

/// A soft 440 + 480 Hz ringback: a little over a second on, then silence before the loop.
fn ringback() -> Vec<f32> {
    let mut out = buffer(2.4);
    steady(&mut out, 0.0, 1.1, [440.0, 480.0], 0.16);
    normalize(&mut out);
    out
}

/// A short descending pair of notes when the call ends.
fn end_of_call() -> Vec<f32> {
    let mut out = buffer(0.55);
    note(&mut out, 0.0, 0.22, 659.25, 0.34);
    note(&mut out, 0.14, 0.32, 523.25, 0.30);
    normalize(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(ringtone: bool, notifications: bool) -> SoundSettings {
        SoundSettings { ringtone, notifications, volume: 70 }
    }

    #[test]
    fn rings_loop_once_and_respect_dnd() {
        let on = settings(true, true);
        let idle = CallSignals::default();
        let ringing = CallSignals { incoming: true, ..idle };
        assert_eq!(tone(idle, idle, &on), Tone::Silent);
        assert_eq!(tone(idle, ringing, &on), Tone::Ringtone);
        // A second simultaneous ring keeps the same single loop.
        assert_eq!(tone(ringing, ringing, &on), Tone::Ringtone);
        assert_eq!(tone(ringing, idle, &on), Tone::Silent);
        // Notifications off and the ringtone toggle both silence incoming rings.
        assert_eq!(tone(idle, ringing, &settings(true, false)), Tone::Silent);
        assert_eq!(tone(idle, ringing, &settings(false, true)), Tone::Silent);
    }

    #[test]
    fn a_delayed_device_does_not_start_obsolete_audio() {
        let (tx, rx) = mpsc::channel();
        let play = |tone| Action::Play { tone, volume: 1.0, once: tone == Tone::CallWaiting };
        tx.send(Action::Volume(0.2)).unwrap();
        tx.send(play(Tone::Silent)).unwrap();
        assert!(matches!(latest(play(Tone::CallWaiting), &rx), Action::Play { tone: Tone::Silent, .. }));
        tx.send(play(Tone::Ringback)).unwrap();
        tx.send(Action::Stop).unwrap();
        assert!(matches!(latest(play(Tone::Ringtone), &rx), Action::Stop));
    }

    #[test]
    fn muted_rooms_and_the_current_call_do_not_ring() {
        let ring = |room: &str| IncomingCall {
            room: room.into(),
            notification: format!("${room}").into(),
            caller: "Bob".into(),
            avatar: None,
            video: false,
        };
        let rooms = [("!a:example.org", NotifyMode::Default), ("!muted:example.org", NotifyMode::Mute)];
        let notify = |id: &str| rooms.iter().find(|(room, _)| *room == id).map_or(NotifyMode::Default, |(_, mode)| *mode);
        let rings = [ring("!a:example.org")];
        let audible = call_signals(&rings, None, false, notify);
        assert!(audible.incoming, "a normal room rings");
        let both = [ring("!a:example.org"), ring("!muted:example.org")];
        assert!(call_signals(&both, None, false, notify).incoming, "one unmuted ring still rings");
        let muted = [ring("!muted:example.org")];
        assert!(!call_signals(&muted, None, false, notify).incoming, "a muted room doesn't ring");
        // A ring for the call we're already in is not a second call.
        assert!(!call_signals(&rings, Some("!a:example.org"), false, notify).incoming);
        // Waiting only counts while in a call.
        assert!(call_signals(&[], Some("!a:example.org"), true, notify).waiting);
        assert!(!call_signals(&[], None, true, notify).waiting);
    }

    #[test]
    fn in_call_uses_call_waiting_and_ringback() {
        let on = settings(true, true);
        let idle = CallSignals::default();
        let in_call = CallSignals { in_call: true, ..idle };
        let waiting = CallSignals { in_call: true, waiting: true, ..idle };
        let ringing_in_call = CallSignals { in_call: true, incoming: true, ..idle };
        let waiting_ring = CallSignals { in_call: true, waiting: true, incoming: true };
        assert_eq!(tone(idle, in_call, &on), Tone::Silent);
        assert_eq!(tone(idle, waiting, &on), Tone::Ringback);
        // The other side joins: ringback stops and never returns for this call.
        assert_eq!(tone(waiting, in_call, &on), Tone::Silent);
        // A ring while busy plays the call-waiting tone instead of the ringtone.
        assert_eq!(tone(in_call, ringing_in_call, &on), Tone::CallWaiting);
        assert_eq!(tone(ringing_in_call, in_call, &on), Tone::Silent);
        // Call waiting takes precedence over ringback; ending it resumes ringback.
        assert_eq!(tone(waiting, waiting_ring, &on), Tone::CallWaiting);
        assert_eq!(tone(waiting_ring, waiting, &on), Tone::Ringback);
        // Call waiting honours notifications and the ringtone toggle; ringback is part of the call.
        assert_eq!(tone(in_call, ringing_in_call, &settings(true, false)), Tone::Silent);
        assert_eq!(tone(in_call, ringing_in_call, &settings(false, true)), Tone::Silent);
        assert_eq!(tone(idle, waiting, &settings(true, false)), Tone::Ringback);
        assert_eq!(tone(idle, waiting, &settings(false, true)), Tone::Ringback);
    }

    #[test]
    fn call_end_plays_once() {
        let on = settings(true, true);
        let idle = CallSignals::default();
        let in_call = CallSignals { in_call: true, ..idle };
        assert_eq!(tone(in_call, idle, &on), Tone::EndOfCall);
        assert_eq!(tone(idle, idle, &on), Tone::Silent);
        // A ring that arrives as the call ends takes over with the ringtone.
        let ringing = CallSignals { incoming: true, ..idle };
        assert_eq!(tone(in_call, ringing, &on), Tone::Ringtone);
        // The end tone is feedback for a call we were in, not a notification.
        assert_eq!(tone(in_call, idle, &settings(true, false)), Tone::EndOfCall);
        assert_eq!(tone(in_call, idle, &settings(false, true)), Tone::EndOfCall);
        // With notifications off, a ring at call end is ignored and the end tone plays.
        assert_eq!(tone(in_call, ringing, &settings(true, false)), Tone::EndOfCall);
    }

    #[test]
    fn clips_are_clean_and_loop_cleanly() {
        for tone in [Tone::Ringtone, Tone::CallWaiting, Tone::Ringback, Tone::EndOfCall] {
            let clip = clip(tone).expect("a synthesized clip");
            assert_eq!(clip.sample_rate(), SAMPLE_RATE);
            assert_eq!(clip.channels(), 1);
            let samples = clip.samples();
            assert!(!samples.is_empty());
            assert!(samples.iter().all(|s| s.is_finite()), "{tone:?} has finite samples");
            let peak = samples.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
            assert!(peak > 0.1 && peak <= PEAK + 1e-4, "{tone:?} peak {peak}");
            let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
            assert!(rms > 0.01, "{tone:?} is audible");
            // Every clip starts and ends in silence, so a loop wrap never clicks.
            assert!(samples[0].abs() < 1e-3, "{tone:?} starts at zero");
            assert!(samples[samples.len() - 1].abs() < 1e-3, "{tone:?} ends at zero");
        }
        let ring = clip(Tone::Ringtone).expect("ringtone").duration();
        assert!(ring.as_millis() >= 1_500, "the ringtone has room for a phrase: {ring:?}");
    }

    #[test]
    fn clips_open_on_a_fake_device() {
        let fake = rune::FakeAudioDevices::new()
            .output(rune::AudioOutputDevice::new("spk", "Speakers", true, 2, 48_000));
        let _guard = fake.install();
        let player = AudioClipPlayer::open(clip(Tone::Ringtone).expect("clip")).expect("fake output");
        player.set_looping(true);
        player.set_volume(0.7);
        player.play();
        assert!(player.is_playing());
        assert!((player.volume() - 0.7).abs() < 1e-3);
        player.stop();
        assert!(!player.is_playing());
    }

    #[test]
    fn clips_play_through_the_silent_output() {
        for tone in [Tone::Ringtone, Tone::Ringback] {
            let player = AudioClipPlayer::open_silent(clip(tone).expect("clip")).expect("silent output");
            player.set_looping(true);
            player.set_volume(0.5);
            player.play();
            assert!(player.is_playing(), "{tone:?} plays");
            assert!((player.volume() - 0.5).abs() < 1e-3, "{tone:?} takes its volume");
            player.stop();
            assert!(!player.is_playing(), "{tone:?} stops");
        }
        let one_shot = AudioClipPlayer::open_silent(clip(Tone::EndOfCall).expect("clip")).expect("silent output");
        one_shot.set_looping(false);
        one_shot.play();
        assert!(one_shot.is_playing());
        one_shot.stop();
        assert!(!one_shot.is_playing());
    }
}
