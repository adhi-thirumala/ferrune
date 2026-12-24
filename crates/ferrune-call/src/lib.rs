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

pub use devices::{Device, Devices};
pub use scan::{QrScanner, read_qr_code};
pub use screen::{ScreenSource, ScreenSourceKind, screen_sources};
pub use session::{LocalVideo, MediaEvent, MediaSession, TrackKind, VideoSource};
pub use video::{VideoFeed, VideoFrame, VideoSink};

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("{0}")]
    Room(#[from] livekit::RoomError),
    #[error("no audio device: {0}")]
    Audio(#[from] livekit::AudioError),
    #[error("camera: {0}")]
    Camera(String),
    #[error("no camera is connected")]
    NoCamera,
    #[error("the system doesn't let Ferrune use the camera")]
    CameraDenied,
    #[error("unreadable picture: {0}")]
    Picture(String),
    #[error("screen sharing: {0}")]
    Screen(String),
}
