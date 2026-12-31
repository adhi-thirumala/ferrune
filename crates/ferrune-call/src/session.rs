//! A connection to one LiveKit room: what we publish, and the remote media as [`MediaEvent`]s.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use livekit::{
    PlatformAudio, PlayoutDeviceId, RecordingDeviceId,
    e2ee::{
        E2eeOptions, EncryptionType,
        key_provider::{KeyDerivationAlgorithm, KeyProvider, KeyProviderOptions},
        manager::E2eeManager,
    },
    options::{TrackPublishOptions, VideoCodec},
    prelude::{
        LocalAudioTrack, LocalTrack, LocalTrackPublication, LocalVideoTrack, Participant, ParticipantIdentity,
        RemoteTrack, Room, RoomEvent, RoomOptions, TrackSid, TrackSource,
    },
    webrtc::{native::frame_cryptor::EncryptionState, prelude::RtcVideoSource},
};
use tokio::{sync::mpsc, task::JoinHandle};
use tracing::warn;

use crate::{
    CallError, camera,
    capture::{self, Capture, Capturing},
    devices::{self, Devices},
    screen::{Screen, ScreenSource},
    video::VideoFeed,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Microphone,
    Camera,
    Screen,
}

impl TrackKind {
    fn of(source: TrackSource) -> Option<Self> {
        match source {
            TrackSource::Microphone => Some(Self::Microphone),
            TrackSource::Camera => Some(Self::Camera),
            TrackSource::Screenshare => Some(Self::Screen),
            TrackSource::ScreenshareAudio | TrackSource::Unknown => None,
        }
    }
}

/// What happens in the room. Participants are named by their LiveKit identity.
#[derive(Debug)]
pub enum MediaEvent {
    Joined(String),
    Left(String),
    /// A participant's camera or screen started (`Some`) or stopped (`None`).
    Video { identity: String, kind: TrackKind, feed: Option<VideoFeed> },
    Muted { identity: String, kind: TrackKind, muted: bool },
    /// Who is talking now.
    Speaking(Vec<String>),
    /// Whether a participant's media decrypts, or for ourselves, encrypts.
    Encryption { identity: String, ok: bool },
    Reconnecting,
    Reconnected,
    Disconnected(String),
    /// Our camera or screen capture stopped on its own: unplugged, or sharing ended from the
    /// operating system's controls.
    CaptureEnded(TrackKind),
}

/// A task aborted when dropped.
struct Pump(JoinHandle<()>);

impl Drop for Pump {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What to publish as video.
#[derive(Clone, Debug)]
pub enum VideoSource {
    /// The selected device, or the first available camera when no device was chosen.
    Camera(Option<String>),
    Screen(ScreenSource),
}

/// A published camera or screen, ready to [`install`](MediaSession::install).
pub struct LocalVideo {
    kind: TrackKind,
    publication: LocalTrackPublication,
    capture: Capturing,
    feed: VideoFeed,
    _preview: Pump,
}

impl LocalVideo {
    pub fn kind(&self) -> TrackKind {
        self.kind
    }

    /// The local preview.
    pub fn feed(&self) -> &VideoFeed {
        &self.feed
    }
}

/// LiveKit stores keys by participant, but each outgoing track selects its own slot, initially zero.
struct MediaKeys {
    provider: KeyProvider,
    manager: E2eeManager,
    local: ParticipantIdentity,
    // Serialize rotation with new tracks, including those republished by LiveKit on reconnect.
    sending: Mutex<i32>,
}

impl MediaKeys {
    fn rotate(&self, index: i32) {
        let mut sending = self.sending.lock().expect("sender key lock");
        if *sending == index {
            return;
        }
        *sending = index;
        for ((identity, _), cryptor) in self.manager.frame_cryptors() {
            if identity == self.local {
                cryptor.set_key_index(index);
            }
        }
    }

    fn published(&self, sid: TrackSid) {
        let index = self.sending.lock().expect("sender key lock");
        if *index != 0
            && let Some(cryptor) = self.manager.frame_cryptors().get(&(self.local.clone(), sid))
        {
            cryptor.set_key_index(*index);
        }
    }
}

pub struct MediaSession {
    room: Room,
    keys: Option<Arc<MediaKeys>>,
    /// The platform audio module plays the remote audio and records the microphone; `None` on
    /// systems without audio devices.
    audio: Option<PlatformAudio>,
    microphone: Option<LocalTrackPublication>,
    camera: Option<LocalVideo>,
    screen: Option<LocalVideo>,
    events: mpsc::UnboundedSender<MediaEvent>,
    _forward: Pump,
}

impl MediaSession {
    /// Joins the room `token` grants. With `encrypted`, media is end-to-end encrypted with
    /// per-participant keys as Element Call does; feed them with [`set_key`](Self::set_key).
    pub async fn connect(
        url: &str,
        token: &str,
        encrypted: bool,
    ) -> Result<(Self, mpsc::UnboundedReceiver<MediaEvent>), CallError> {
        crate::init_tls();
        // Element Call's key provider: HKDF-derived keys, a ring of 256 indices.
        let keys = encrypted.then(|| {
            KeyProvider::new(KeyProviderOptions {
                ratchet_window_size: 10,
                key_ring_size: 256,
                key_derivation_algorithm: KeyDerivationAlgorithm::HKDF,
                ..KeyProviderOptions::default()
            })
        });
        let mut options = RoomOptions::default();
        options.adaptive_stream = true;
        options.dynacast = true;
        options.encryption =
            keys.clone().map(|key_provider| E2eeOptions { encryption_type: EncryptionType::Gcm, key_provider });
        let (room, room_events) = Room::connect(url, token, options).await?;
        let audio = audio_call(PlatformAudio::new).await.inspect_err(|err| warn!("no call audio: {err}")).ok();
        let (events, receiver) = mpsc::unbounded_channel();
        for identity in room.remote_participants().into_keys() {
            events.send(MediaEvent::Joined(identity.0)).ok();
        }
        let keys = keys.map(|provider| {
            Arc::new(MediaKeys {
                provider,
                manager: room.e2ee_manager().clone(),
                local: room.local_participant().identity(),
                sending: Mutex::new(0),
            })
        });
        let forward = Pump(tokio::spawn(forward(room_events, events.clone(), keys.clone())));
        let session =
            Self { room, keys, audio, microphone: None, camera: None, screen: None, events, _forward: forward };
        Ok((session, receiver))
    }

    /// Our LiveKit identity, as the token assigned it.
    pub fn local_identity(&self) -> String {
        self.room.local_participant().identity().0
    }

    /// Installs a media key: `identity`'s media at `index` encrypts (ours) or decrypts
    /// (theirs) with `key`. No-op for unencrypted calls.
    pub fn set_key(&self, identity: &str, index: u8, key: &[u8]) {
        let Some(keys) = &self.keys else { return };
        let identity = ParticipantIdentity::from(identity);
        let index = i32::from(index);
        if !keys.provider.set_key(&identity, index, key.to_vec()) {
            warn!("couldn't install media key at index {index} for {identity}");
        } else if identity == keys.local {
            keys.rotate(index);
        }
    }

    pub async fn set_microphone(&mut self, enabled: bool) -> Result<(), CallError> {
        match (&self.microphone, enabled) {
            (Some(publication), true) => publication.unmute(),
            (Some(publication), false) => publication.mute(),
            (None, false) => {}
            (None, true) => {
                let audio = match &self.audio {
                    Some(audio) => audio,
                    None => self.audio.insert(audio_call(PlatformAudio::new).await?),
                };
                let track = LocalAudioTrack::create_audio_track("microphone", audio.rtc_source());
                let options =
                    TrackPublishOptions { source: TrackSource::Microphone, dtx: true, red: true, ..Default::default() };
                let publication = self.room.local_participant().publish_track(LocalTrack::Audio(track), options).await?;
                self.microphone = Some(publication);
            }
        }
        Ok(())
    }

    /// Starts capturing `source` and publishes it. The future borrows nothing, so the caller can
    /// keep serving the call while it runs, which for a picker source means until the user
    /// chose what to share. Dropping it cancels the capture.
    pub fn publish(&self, source: VideoSource) -> impl Future<Output = Result<LocalVideo, CallError>> + Send + 'static {
        let participant = self.room.local_participant();
        let events = self.events.clone();
        async move {
            let kind = match &source {
                VideoSource::Camera(_) => TrackKind::Camera,
                VideoSource::Screen(_) => TrackKind::Screen,
            };
            let screencast = kind == TrackKind::Screen;
            let start = |capture: Box<dyn Capture>| {
                let events = events.clone();
                Capturing::start(
                    capture,
                    screencast,
                    move |first| capture::publish(first, screencast),
                    move |_| drop(events.send(MediaEvent::CaptureEnded(kind))),
                )
            };
            let (capture, source) = match source {
                VideoSource::Camera(id) => camera::start(id.as_deref(), start).await?,
                VideoSource::Screen(source) => start(Box::new(Screen { source })).await?,
            };
            let name = if screencast { "screen" } else { "camera" };
            let track = LocalVideoTrack::create_video_track(name, RtcVideoSource::Native(source));
            let (feed, preview) = VideoFeed::pump(track.rtc_track());
            let preview = Pump(preview);
            let options = TrackPublishOptions {
                source: if screencast { TrackSource::Screenshare } else { TrackSource::Camera },
                video_codec: VideoCodec::VP8,
                simulcast: !screencast,
                ..Default::default()
            };
            match participant.publish_track(LocalTrack::Video(track), options).await {
                Ok(publication) => Ok(LocalVideo { kind, publication, capture, feed, _preview: preview }),
                Err(err) => {
                    capture.stop().await;
                    Err(err.into())
                }
            }
        }
    }

    /// Takes over a published video. LiveKit allows one track per source, so unpublish the
    /// previous camera or screen before publishing its replacement.
    pub async fn install(&mut self, video: LocalVideo) {
        let slot = match video.kind {
            TrackKind::Screen => &mut self.screen,
            _ => &mut self.camera,
        };
        if let Some(old) = slot.replace(video) {
            self.discard(old).await;
        }
    }

    /// Stops publishing the camera or screen.
    pub async fn unpublish(&mut self, kind: TrackKind) {
        let video = match kind {
            TrackKind::Screen => self.screen.take(),
            _ => self.camera.take(),
        };
        if let Some(video) = video {
            self.discard(video).await;
        }
    }

    /// Unpublishes a video that was published but is no longer wanted.
    pub async fn discard(&self, video: LocalVideo) {
        if let Err(err) = self.room.local_participant().unpublish_track(&video.publication.sid()).await {
            warn!("couldn't unpublish {}: {err}", video.publication.name());
        }
        video.capture.stop().await;
    }

    /// Like publishing video, listing devices can wait for a system permission prompt.
    pub fn devices(&self) -> impl Future<Output = Devices> + Send + 'static {
        devices::list(self.audio.clone())
    }

    pub async fn select_microphone(&self, id: String) -> Result<(), CallError> {
        let audio = self.audio.clone().ok_or(livekit::AudioError::PlatformInitFailed)?;
        audio_call(move || audio.switch_recording_device(&RecordingDeviceId::from_unchecked_guid(&id))).await
    }

    pub async fn select_speaker(&self, id: String) -> Result<(), CallError> {
        let audio = self.audio.clone().ok_or(livekit::AudioError::PlatformInitFailed)?;
        audio_call(move || audio.switch_playout_device(&PlayoutDeviceId::from_unchecked_guid(&id))).await
    }

    /// Leaves the room and releases the devices.
    pub async fn close(mut self) {
        for video in [self.camera.take(), self.screen.take()].into_iter().flatten() {
            video.capture.stop().await;
        }
        if let Err(err) = self.room.close().await {
            warn!("couldn't leave the media room cleanly: {err}");
        }
    }
}

/// Runs a platform audio call off the async threads: these open and switch audio devices.
async fn audio_call<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, livekit::AudioError> + Send + 'static,
) -> Result<T, CallError> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => Ok(result?),
        Err(err) => std::panic::resume_unwind(err.into_panic()),
    }
}

fn identity(participant: &Participant) -> String {
    match participant {
        Participant::Local(local) => local.identity().0,
        Participant::Remote(remote) => remote.identity().0,
    }
}

/// Turns room events into [`MediaEvent`]s and runs a picture pump per remote video track.
async fn forward(
    mut room_events: mpsc::UnboundedReceiver<RoomEvent>,
    events: mpsc::UnboundedSender<MediaEvent>,
    keys: Option<Arc<MediaKeys>>,
) {
    let mut pumps: HashMap<TrackSid, Pump> = HashMap::new();
    while let Some(event) = room_events.recv().await {
        let event = match event {
            RoomEvent::LocalTrackPublished { publication, .. } => {
                if let Some(keys) = &keys {
                    keys.published(publication.sid());
                }
                continue;
            }
            RoomEvent::ParticipantConnected(participant) => MediaEvent::Joined(participant.identity().0),
            RoomEvent::ParticipantDisconnected(participant) => MediaEvent::Left(participant.identity().0),
            RoomEvent::TrackSubscribed { track, publication, participant } => {
                let Some(kind) = TrackKind::of(publication.source()) else { continue };
                let identity = participant.identity().0;
                match track {
                    RemoteTrack::Video(video) => {
                        let (feed, pump) = VideoFeed::pump(video.rtc_track());
                        pumps.insert(publication.sid(), Pump(pump));
                        MediaEvent::Video { identity, kind, feed: Some(feed) }
                    }
                    // The platform audio module plays remote audio by itself.
                    RemoteTrack::Audio(_) => MediaEvent::Muted { identity, kind, muted: publication.is_muted() },
                }
            }
            RoomEvent::TrackUnsubscribed { publication, participant, .. } => {
                let Some(kind) = TrackKind::of(publication.source()) else { continue };
                pumps.remove(&publication.sid());
                let identity = participant.identity().0;
                match kind {
                    TrackKind::Microphone => MediaEvent::Muted { identity, kind, muted: true },
                    TrackKind::Camera | TrackKind::Screen => MediaEvent::Video { identity, kind, feed: None },
                }
            }
            RoomEvent::TrackMuted { participant, publication } | RoomEvent::TrackUnmuted { participant, publication } => {
                let Some(kind) = TrackKind::of(publication.source()) else { continue };
                MediaEvent::Muted { identity: identity(&participant), kind, muted: publication.is_muted() }
            }
            RoomEvent::ActiveSpeakersChanged { speakers } => {
                MediaEvent::Speaking(speakers.iter().map(identity).collect())
            }
            RoomEvent::E2eeStateChanged { participant, state } => MediaEvent::Encryption {
                identity: identity(&participant),
                ok: matches!(state, EncryptionState::New | EncryptionState::Ok | EncryptionState::KeyRatcheted),
            },
            RoomEvent::Reconnecting => MediaEvent::Reconnecting,
            RoomEvent::Reconnected => MediaEvent::Reconnected,
            RoomEvent::Disconnected { reason } => MediaEvent::Disconnected(format!("{reason:?}")),
            _ => continue,
        };
        if events.send(event).is_err() {
            break;
        }
    }
}
