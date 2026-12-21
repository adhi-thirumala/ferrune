//! Screen and window capture through WebRTC's desktop capturer: the xdg-desktop-portal
//! ScreenCast portal over PipeWire on Wayland, XRandR/XComposite on X11, ScreenCaptureKit on
//! macOS, and Windows.Graphics.Capture (DXGI duplication as fallback) on Windows.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use livekit::webrtc::{
    desktop_capturer::{CaptureError, DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions},
    native::yuv_helper,
};

use crate::{
    CallError,
    capture::{Capture, FrameOut},
};

/// Screen content changes slowly; 15 pictures a second is what LiveKit's screen share presets
/// use too.
const INTERVAL: Duration = Duration::from_millis(66);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenSource {
    pub id: u64,
    pub title: String,
    pub kind: ScreenSourceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenSourceKind {
    Screen,
    Window,
    /// The operating system asks the user what to share: the desktop portal on Wayland, the
    /// system picker on macOS.
    Picker,
}

/// Whether the session is Wayland, where only the portal may pick what is shared. Mirrors
/// WebRTC's own check.
#[cfg(target_os = "linux")]
fn wayland() -> bool {
    std::env::var_os("XDG_SESSION_TYPE").is_some_and(|kind| kind == "wayland")
        && std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn options(kind: ScreenSourceKind) -> DesktopCapturerOptions {
    let source_type = match kind {
        ScreenSourceKind::Screen => DesktopCaptureSourceType::Screen,
        ScreenSourceKind::Window => DesktopCaptureSourceType::Window,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        ScreenSourceKind::Picker => DesktopCaptureSourceType::Generic,
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        ScreenSourceKind::Picker => DesktopCaptureSourceType::Screen,
    };
    #[allow(unused_mut)]
    let mut options = DesktopCapturerOptions::new(source_type);
    options.set_include_cursor(true);
    #[cfg(target_os = "macos")]
    options.set_sck_system_picker(kind == ScreenSourceKind::Picker);
    options
}

/// What can be shared now. Blocks on the platform API.
pub fn screen_sources() -> Vec<ScreenSource> {
    let mut sources = Vec::new();
    #[cfg(target_os = "linux")]
    if wayland() {
        sources.push(ScreenSource { id: 0, title: "Choose what to share".into(), kind: ScreenSourceKind::Picker });
        return sources;
    }
    #[cfg(target_os = "macos")]
    sources.push(ScreenSource { id: 0, title: "Choose what to share".into(), kind: ScreenSourceKind::Picker });
    for kind in [ScreenSourceKind::Screen, ScreenSourceKind::Window] {
        let Some(capturer) = DesktopCapturer::new(options(kind)) else { continue };
        sources.extend(capturer.get_source_list().into_iter().enumerate().map(|(n, source)| {
            let title = source.title();
            ScreenSource {
                id: source.id(),
                title: match (kind, title.is_empty()) {
                    (ScreenSourceKind::Screen, true) => format!("Screen {}", n + 1),
                    _ => title,
                },
                kind,
            }
        }));
    }
    sources
}

pub(crate) struct Screen {
    pub source: ScreenSource,
}

impl Capture for Screen {
    fn run(self: Box<Self>, mut out: FrameOut, stop: &AtomicBool) -> Result<(), CallError> {
        let mut capturer = DesktopCapturer::new(options(self.source.kind))
            .ok_or_else(|| CallError::Screen("this system offers no screen capture".into()))?;
        let selected = match self.source.kind {
            ScreenSourceKind::Picker => None,
            _ => Some(
                capturer
                    .get_source_list()
                    .into_iter()
                    .find(|source| source.id() == self.source.id)
                    .ok_or_else(|| CallError::Screen(format!("“{}” is no longer available", self.source.title)))?,
            ),
        };
        let ended = Arc::new(AtomicBool::new(false));
        capturer.start_capture(selected, {
            let ended = ended.clone();
            move |result| match result {
                Ok(frame) => {
                    let (width, height) = (frame.width(), frame.height());
                    let buffer = out.buffer(width as u32, height as u32);
                    let (stride_y, stride_u, stride_v) = buffer.strides();
                    let (y, u, v) = buffer.data_mut();
                    // Desktop frames are BGRA in memory, which libyuv calls ARGB.
                    yuv_helper::argb_to_i420(
                        frame.data(),
                        frame.stride(),
                        y,
                        stride_y,
                        u,
                        stride_u,
                        v,
                        stride_v,
                        width,
                        height,
                    );
                    out.push();
                }
                // Nothing changed or the source is between states; try again next tick.
                Err(CaptureError::Temporary) => {}
                Err(CaptureError::Permanent) => ended.store(true, Ordering::Relaxed),
            }
        });
        while !stop.load(Ordering::Relaxed) {
            if ended.load(Ordering::Relaxed) {
                return Err(CallError::Screen(format!("sharing “{}” stopped", self.source.title)));
            }
            capturer.capture_frame();
            std::thread::sleep(INTERVAL);
        }
        Ok(())
    }
}
