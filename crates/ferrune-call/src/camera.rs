//! Camera capture through nokhwa: V4L2 on Linux, AVFoundation on macOS, Media Foundation on
//! Windows.

use std::sync::atomic::{AtomicBool, Ordering};

use livekit::webrtc::native::yuv_helper;
use nokhwa::{
    pixel_format::RgbAFormat,
    utils::{ApiBackend, CameraFormat, FrameFormat, RequestedFormat, RequestedFormatType},
};

use crate::{
    CallError,
    capture::{Capture, FrameOut},
    devices::Device,
};

fn error(err: nokhwa::NokhwaError) -> CallError {
    CallError::Camera(err.to_string())
}

/// The cameras attached now. Blocks on the platform API.
pub(crate) fn cameras() -> Result<Vec<Device>, CallError> {
    #[cfg(target_os = "macos")]
    if !nokhwa::nokhwa_check() {
        // Asks for camera access; the answer arrives asynchronously, so this listing comes up
        // empty and the next one sees the cameras.
        nokhwa::nokhwa_initialize(|_| {});
        return Ok(Vec::new());
    }
    Ok(nokhwa::query(ApiBackend::Auto)
        .map_err(error)?
        .into_iter()
        .map(|info| Device { id: info.index().to_string(), name: info.human_name() })
        .collect())
}

/// Whether we may use cameras. Where the system guards them (macOS), this asks the user the first
/// time and waits for the answer.
pub(crate) async fn allowed() -> bool {
    #[cfg(target_os = "macos")]
    if !nokhwa::nokhwa_check() {
        let (answer, answered) = tokio::sync::oneshot::channel();
        let answer = std::sync::Mutex::new(Some(answer));
        nokhwa::nokhwa_initialize(move |granted| {
            if let Some(answer) = answer.lock().expect("answer lock").take() {
                answer.send(granted).ok();
            }
        });
        return answered.await.unwrap_or(false);
    }
    true
}

pub(crate) struct Camera {
    pub id: String,
}

impl Capture for Camera {
    fn run(self: Box<Self>, mut out: FrameOut, stop: &AtomicBool) -> Result<(), CallError> {
        let index = nokhwa::query(ApiBackend::Auto)
            .map_err(error)?
            .into_iter()
            .map(|info| info.index().clone())
            .find(|index| index.to_string() == self.id)
            .ok_or_else(|| CallError::Camera("the camera is no longer connected".into()))?;
        let wanted = CameraFormat::new_from(1280, 720, FrameFormat::MJPEG, 30);
        let format = RequestedFormat::new::<RgbAFormat>(RequestedFormatType::Closest(wanted));
        let mut camera = nokhwa::Camera::new(index, format).map_err(error)?;
        camera.open_stream().map_err(error)?;
        // Decoded pictures for formats WebRTC can't take directly, reused across frames.
        let mut rgba = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            let frame = camera.frame().map_err(error)?;
            let resolution = frame.resolution();
            let (width, height) = (resolution.width(), resolution.height());
            let source = frame.buffer();
            let buffer = out.buffer(width, height);
            let (stride_y, stride_u, stride_v) = buffer.strides();
            let (y, u, v) = buffer.data_mut();
            let luma = (width * height) as usize;
            match frame.source_frame_format() {
                FrameFormat::NV12 if source.len() >= luma + luma / 2 => yuv_helper::nv12_to_i420(
                    &source[..luma],
                    width,
                    &source[luma..],
                    width,
                    y,
                    stride_y,
                    u,
                    stride_u,
                    v,
                    stride_v,
                    width as i32,
                    height as i32,
                ),
                _ => {
                    rgba.resize(luma * 4, 0);
                    frame.decode_image_to_buffer::<RgbAFormat>(&mut rgba).map_err(error)?;
                    // libyuv names formats by word order: its ABGR is RGBA in memory.
                    yuv_helper::abgr_to_i420(
                        &rgba,
                        width * 4,
                        y,
                        stride_y,
                        u,
                        stride_u,
                        v,
                        stride_v,
                        width as i32,
                        height as i32,
                    );
                }
            }
            out.push();
        }
        camera.stop_stream().map_err(error)
    }
}
