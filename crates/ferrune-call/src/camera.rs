//! Camera capture through nokhwa: V4L2 on Linux, AVFoundation on macOS, Media Foundation on
//! Windows.

use std::sync::atomic::{AtomicBool, Ordering};

use livekit::webrtc::native::yuv_helper;
use nokhwa::{
    pixel_format::RgbAFormat,
    utils::{ApiBackend, CameraFormat, CameraIndex, CameraInfo, FrameFormat, RequestedFormat, RequestedFormatType},
};

use crate::{
    CallError,
    capture::{Capture, FrameOut},
};

fn error(err: nokhwa::NokhwaError) -> CallError {
    CallError::Camera(err.to_string())
}

/// On macOS the first query must wait for the answer to the camera permission prompt.
pub(crate) async fn cameras() -> Result<Vec<CameraInfo>, CallError> {
    if !nokhwa::nokhwa_check() {
        let (answer, answered) = tokio::sync::oneshot::channel();
        let answer = std::sync::Mutex::new(Some(answer));
        nokhwa::nokhwa_initialize(move |granted| {
            if let Some(answer) = answer.lock().expect("answer lock").take() {
                answer.send(granted).ok();
            }
        });
        if !answered.await.unwrap_or(false) {
            return Err(CallError::CameraDenied);
        }
    }
    match tokio::task::spawn_blocking(|| nokhwa::query(ApiBackend::Auto)).await {
        Ok(cameras) => cameras.map_err(error),
        Err(err) => std::panic::resume_unwind(err.into_panic()),
    }
}

pub(crate) struct Camera(pub CameraIndex);

impl Camera {
    pub async fn select(id: Option<&str>) -> Result<Self, CallError> {
        let mut cameras = cameras().await?.into_iter();
        let camera = match id {
            Some(id) => cameras.find(|info| info.index().to_string() == id).ok_or(CallError::CameraGone)?,
            None => cameras.next().ok_or(CallError::NoCamera)?,
        };
        Ok(Self(camera.index().clone()))
    }
}

fn capture_format() -> RequestedFormat<'static> {
    RequestedFormat::new::<RgbAFormat>(RequestedFormatType::None)
}

fn preferred_format(current: CameraFormat) -> Option<RequestedFormat<'static>> {
    // Closest requires a pixel format, so use the one nokhwa negotiated with the device.
    let target = CameraFormat::new_from(1280, 720, current.format(), 30);
    (target != current).then(|| RequestedFormat::new::<RgbAFormat>(RequestedFormatType::Closest(target)))
}

impl Capture for Camera {
    fn run(self: Box<Self>, mut out: FrameOut, stop: &AtomicBool) -> Result<(), CallError> {
        let mut camera = nokhwa::Camera::new(self.0, capture_format()).map_err(error)?;
        if let Some(preferred) = preferred_format(camera.camera_format())
            && let Err(err) = camera.set_camera_requset(preferred)
        {
            tracing::debug!("camera kept its negotiated mode instead of 720p at 30 fps: {err}");
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cameras_need_neither_mjpeg_nor_720p() {
        for format in [FrameFormat::YUYV, FrameFormat::NV12, FrameFormat::MJPEG] {
            let only = CameraFormat::new_from(640, 480, format, 25);
            assert_eq!(capture_format().fulfill(&[only]), Some(only));
        }
    }

    #[test]
    fn prefers_720p_at_30_fps_in_the_negotiated_pixel_format() {
        let current = CameraFormat::new_from(640, 480, FrameFormat::NV12, 30);
        let slow = CameraFormat::new_from(1280, 720, FrameFormat::NV12, 15);
        let target = CameraFormat::new_from(1280, 720, FrameFormat::NV12, 30);
        let request = preferred_format(current).unwrap();
        assert_eq!(request.fulfill(&[current, slow, target]), Some(target));
    }
}
