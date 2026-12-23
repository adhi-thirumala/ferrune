//! The one abstraction over local video sources: a [`Capture`] runs on its own thread and
//! writes pictures into a [`FrameOut`], which feeds a WebRTC video source.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use livekit::webrtc::{
    prelude::{I420Buffer, VideoBuffer, VideoFrame, VideoResolution, VideoRotation},
    video_source::native::NativeVideoSource,
};
use tokio::sync::oneshot;
use tracing::warn;

use crate::CallError;

/// A camera or a screen. Implementations block their thread on the platform API.
pub(crate) trait Capture: Send + 'static {
    /// Produces pictures into `out` until `stop` is set. Returns early with an error when the
    /// source fails or goes away.
    fn run(self: Box<Self>, out: FrameOut, stop: &AtomicBool) -> Result<(), CallError>;
}

/// Where a capture writes its pictures. The WebRTC source is created with the first picture,
/// whose size it needs.
pub(crate) struct FrameOut {
    frame: VideoFrame<I420Buffer>,
    source: Option<NativeVideoSource>,
    screencast: bool,
    ready: Option<oneshot::Sender<NativeVideoSource>>,
    epoch: Instant,
}

impl FrameOut {
    /// The buffer for the next picture, reallocated only when the size changes.
    pub fn buffer(&mut self, width: u32, height: u32) -> &mut I420Buffer {
        if self.frame.buffer.width() != width || self.frame.buffer.height() != height {
            self.frame.buffer = I420Buffer::new(width, height);
        }
        &mut self.frame.buffer
    }

    /// Sends the picture written into [`buffer`](Self::buffer) to WebRTC.
    pub fn push(&mut self) {
        self.frame.timestamp_us = self.epoch.elapsed().as_micros() as i64;
        let source = self.source.get_or_insert_with(|| {
            let resolution = VideoResolution { width: self.frame.buffer.width(), height: self.frame.buffer.height() };
            let source = NativeVideoSource::new(resolution, self.screencast);
            if let Some(ready) = self.ready.take() {
                ready.send(source.clone()).ok();
            }
            source
        });
        source.capture_frame(&self.frame);
    }
}

/// A running capture thread. Dropping it asks the thread to stop; [`stop`](Self::stop) also
/// waits for the device to be released.
pub(crate) struct Capturing {
    stop: Arc<AtomicBool>,
    /// Closes when the capture thread is done with the device: it returned, failed or panicked.
    exited: oneshot::Receiver<()>,
}

impl Capturing {
    /// Starts `capture` and resolves once its first picture arrived. `ended` runs on the capture
    /// thread if the capture stops on its own after that.
    pub async fn start(
        capture: Box<dyn Capture>,
        screencast: bool,
        ended: impl FnOnce(CallError) + Send + 'static,
    ) -> Result<(Self, NativeVideoSource), CallError> {
        let error = |message: String| if screencast { CallError::Screen(message) } else { CallError::Camera(message) };
        let (ready, first) = oneshot::channel();
        let (failed, failure) = oneshot::channel();
        let (exiting, exited) = oneshot::channel::<()>();
        let stop = Arc::new(AtomicBool::new(false));
        let out = FrameOut {
            frame: VideoFrame {
                rotation: VideoRotation::VideoRotation0,
                timestamp_us: 0,
                frame_metadata: None,
                buffer: I420Buffer::new(2, 2),
            },
            source: None,
            screencast,
            ready: Some(ready),
            epoch: Instant::now(),
        };
        // WebRTC's video source runs a task of its own when the first picture creates it.
        let runtime = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name(if screencast { "ferrune-screen" } else { "ferrune-camera" }.into())
            .spawn({
                let stop = stop.clone();
                move || {
                    // Dropped last, after `capture` released the device, so `stop` resolves then.
                    let _exiting = exiting;
                    let _runtime = runtime.enter();
                    if let Err(err) = capture.run(out, &stop) {
                        // Before the first picture the starter reports the error; after it, the
                        // starter is gone and the session hears of it.
                        if let Err(err) = failed.send(err) {
                            warn!("capture stopped: {err}");
                            ended(err);
                        }
                    }
                }
            })
            .map_err(|err| error(err.to_string()))?;
        let capturing = Self { stop, exited };
        tokio::select! {
            Ok(source) = first => Ok((capturing, source)),
            Ok(err) = failure => Err(err),
            else => Err(error("the capture ended before its first picture".into())),
        }
    }

    pub async fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Never sent: the sender closing is the signal.
        (&mut self.exited).await.ok();
    }
}

impl Drop for Capturing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
