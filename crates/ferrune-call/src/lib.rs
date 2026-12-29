//! Media for Ferrune calls: a LiveKit room with per-participant end-to-end encryption, the
//! platform's microphones and speakers, camera capture, screen capture on Linux (PipeWire
//! portal or X11), macOS (ScreenCaptureKit) and Windows (Windows.Graphics.Capture / DXGI), and
//! remote video handed to the UI without per-frame allocation. The same camera capture also
//! reads the QR codes of device verification.
//!
//! Who is in a call, the LiveKit token and the media keys are Matrix's business and live in
//! `ferrune-core`; this crate only moves media.

mod camera;
mod capture;
mod devices;
mod scan;
mod screen;
mod session;
mod video;

use std::fmt;

use ferrune_l10n::tr;

pub use devices::{Device, Devices};
pub use scan::{QrScanner, read_qr_code};
pub use screen::{ScreenSource, ScreenSourceKind, screen_sources};
pub use session::{LocalVideo, MediaEvent, MediaSession, TrackKind, VideoSource};
pub use video::{VideoFeed, VideoFrame, VideoSink};

/// Select the same TLS provider for Matrix HTTPS and LiveKit WebSockets before either connects.
/// LiveKit also enables ring, so rustls cannot infer a provider from its features.
pub fn init_tls() {
    use rustls::crypto::{CryptoProvider, aws_lc_rs::{self, kx_group}};

    if CryptoProvider::get_default().is_some() {
        return;
    }
    let mut provider = aws_lc_rs::default_provider();
    // Keep X25519MLKEM768 first and offer the other hybrids before classical groups.
    provider.kx_groups.splice(1..1, [kx_group::SECP256R1MLKEM768, kx_group::SECP384R1MLKEM1024]);
    let _ = provider.install_default();
}

/// What went wrong with a call's media. It displays in English, for the log; [`CallError::text`]
/// is for the person. Not a [`std::error::Error`], which `ferrune-core` would show as it displays.
#[derive(Debug)]
pub enum CallError {
    Room(livekit::RoomError),
    Audio(livekit::AudioError),
    /// The camera failed, in the system's words.
    Camera(String),
    NoCamera,
    CameraDenied,
    /// The chosen camera was unplugged.
    CameraGone,
    /// The camera ended by itself while scanning.
    CameraStopped,
    /// The camera with this name is on but shows nothing.
    CameraBlank(String),
    /// The camera ended without a picture.
    CameraEnded,
    Picture(String),
    /// Capturing the screen failed, in the system's words.
    Screen(String),
    ScreenUnsupported,
    /// The screen or window with this title was closed before it could be shared.
    ScreenGone(String),
    /// Sharing the screen or window with this title ended by itself.
    ScreenStopped(String),
    /// Sharing ended without a picture.
    ScreenEnded,
}

impl CallError {
    /// The error in the app's language.
    pub fn text(&self) -> String {
        match self {
            Self::Room(reason) => reason.to_string(),
            Self::Audio(reason) => tr!("no audio device: {reason}", reason),
            Self::Camera(reason) => tr!("camera: {reason}", reason),
            Self::NoCamera => tr!("no camera is connected").into(),
            Self::CameraDenied => {
                tr!("Ferrune isn't allowed to use the camera. You can allow it in your system's privacy settings.").into()
            }
            Self::CameraGone => tr!("camera: the camera is no longer connected").into(),
            Self::CameraStopped => tr!("camera: the camera stopped").into(),
            Self::CameraBlank(name) => tr!("camera: {name} sends no picture", name),
            Self::CameraEnded => tr!("camera: the capture ended before its first picture").into(),
            Self::Picture(reason) => tr!("unreadable picture: {reason}", reason),
            Self::Screen(reason) => tr!("screen sharing: {reason}", reason),
            Self::ScreenUnsupported => tr!("screen sharing: this system offers no screen capture").into(),
            Self::ScreenGone(title) => tr!("screen sharing: “{title}” is no longer available", title),
            Self::ScreenStopped(title) => tr!("screen sharing: sharing “{title}” stopped", title),
            Self::ScreenEnded => tr!("screen sharing: the capture ended before its first picture").into(),
        }
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Room(reason) => write!(f, "{reason}"),
            Self::Audio(reason) => write!(f, "no audio device: {reason}"),
            Self::Camera(reason) => write!(f, "camera: {reason}"),
            Self::NoCamera => f.write_str("no camera is connected"),
            Self::CameraDenied => f.write_str("the system doesn't let Ferrune use the camera"),
            Self::CameraGone => f.write_str("camera: the camera is no longer connected"),
            Self::CameraStopped => f.write_str("camera: the camera stopped"),
            Self::CameraBlank(name) => write!(f, "camera: {name} sends no picture"),
            Self::CameraEnded => f.write_str("camera: the capture ended before its first picture"),
            Self::Picture(reason) => write!(f, "unreadable picture: {reason}"),
            Self::Screen(reason) => write!(f, "screen sharing: {reason}"),
            Self::ScreenUnsupported => f.write_str("screen sharing: this system offers no screen capture"),
            Self::ScreenGone(title) => write!(f, "screen sharing: “{title}” is no longer available"),
            Self::ScreenStopped(title) => write!(f, "screen sharing: sharing “{title}” stopped"),
            Self::ScreenEnded => f.write_str("screen sharing: the capture ended before its first picture"),
        }
    }
}

impl From<livekit::RoomError> for CallError {
    fn from(err: livekit::RoomError) -> Self {
        Self::Room(err)
    }
}

impl From<livekit::AudioError> for CallError {
    fn from(err: livekit::AudioError) -> Self {
        Self::Audio(err)
    }
}
