//! The one abstraction over local video sources: a [`Capture`] runs on its own thread and
//! writes pictures into a [`FrameOut`], which feeds a WebRTC video source or a QR code scanner.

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

pub(crate) type Picture = VideoFrame<I420Buffer>;

/// Takes each picture, on the capture thread.
pub(crate) type Output = Box<dyn FnMut(&Picture) + Send>;

/// Where a capture writes its pictures.
pub(crate) struct FrameOut {
    frame: Picture,
    output: Output,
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

    /// Hands on the picture written into [`buffer`](Self::buffer).
    pub fn push(&mut self) {
        self.frame.timestamp_us = self.epoch.elapsed().as_micros() as i64;
        (self.output)(&self.frame);
    }
}

/// Publishes pictures through a WebRTC video source, which needs the first picture's size.
pub(crate) fn publish(first: &Picture, screencast: bool) -> (NativeVideoSource, Output) {
    let resolution = VideoResolution { width: first.buffer.width(), height: first.buffer.height() };
    let source = NativeVideoSource::new(resolution, screencast);
    let output = source.clone();
    // Not taking a picture means WebRTC sheds load.
    (source, Box::new(move |picture| _ = output.capture_frame(picture)))
}

/// A running capture thread. Dropping it asks the thread to stop; [`stop`](Self::stop) also
/// waits for the device to be released.
pub(crate) struct Capturing {
    stop: Arc<AtomicBool>,
    /// Closes when the capture thread is done with the device: it returned, failed or panicked.
    exited: oneshot::Receiver<()>,
}

impl Capturing {
    /// Starts `capture` and resolves once its first picture arrived, from which `open` makes the
    /// output for all of them. `open` and `ended` run on the capture thread, the latter if the
    /// capture stops on its own after the first picture.
    pub async fn start<T: Send + 'static>(
        capture: Box<dyn Capture>,
        screencast: bool,
        open: impl FnOnce(&Picture) -> (T, Output) + Send + 'static,
        ended: impl FnOnce(CallError) + Send + 'static,
    ) -> Result<(Self, T), CallError> {
        let error = |message: String| if screencast { CallError::Screen(message) } else { CallError::Camera(message) };
        let (ready, first) = oneshot::channel();
        let (failed, mut failure) = oneshot::channel();
        let (exiting, exited) = oneshot::channel::<()>();
        let stop = Arc::new(AtomicBool::new(false));
        let mut opening = Some((open, ready));
        let mut output: Option<Output> = None;
        let out = FrameOut {
            frame: VideoFrame {
                rotation: VideoRotation::VideoRotation0,
                timestamp_us: 0,
                frame_metadata: None,
                buffer: I420Buffer::new(2, 2),
            },
            output: Box::new(move |picture| {
                if let Some((open, ready)) = opening.take() {
                    let (opened, opened_output) = open(picture);
                    output = Some(opened_output);
                    ready.send(opened).ok();
                }
                if let Some(output) = &mut output {
                    output(picture);
                }
            }),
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
                        if let Err(err) = failed.send(err) && !stop.load(Ordering::Relaxed) {
                            warn!("capture stopped: {err}");
                            ended(err);
                        }
                    }
                }
            })
            .map_err(|err| error(err.to_string()))?;
        let capturing = Self { stop, exited };
        tokio::select! {
            Ok(opened) = first => {
                // A device can disappear between sending the first picture and this
                // task waking. Claim an already queued error; later ones go to ended.
                failure.close();
                match failure.try_recv() {
                    Ok(err) => Err(err),
                    Err(_) => Ok((capturing, opened)),
                }
            }
            Ok(err) = &mut failure => Err(err),
            else => Err(if screencast { CallError::ScreenEnded } else { CallError::CameraEnded }),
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

#[cfg(test)]
mod tests {
    use super::*;

    struct OneFrame;

    impl Capture for OneFrame {
        fn run(self: Box<Self>, mut out: FrameOut, _: &AtomicBool) -> Result<(), CallError> {
            out.push();
            Err(CallError::CameraStopped)
        }
    }

    #[tokio::test]
    async fn a_device_lost_at_startup_reports_the_failure() {
        let (ended, event) = oneshot::channel();
        let start = Capturing::start(Box::new(OneFrame), false, |_| ((), Box::new(|_| {})), move |err| {
            let _ = ended.send(err);
        });
        match start.await {
            Err(CallError::CameraStopped) => {}
            Err(err) => panic!("unexpected startup error: {err}"),
            Ok((_capture, ())) => assert!(matches!(event.await, Ok(CallError::CameraStopped))),
        }
    }
}
