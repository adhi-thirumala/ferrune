//! Camera capture through nokhwa: V4L2 on Linux, AVFoundation on macOS, Media Foundation on
//! Windows.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use livekit::webrtc::native::yuv_helper;
use nokhwa::{
    pixel_format::RgbAFormat,
    utils::{ApiBackend, CameraFormat, CameraIndex, CameraInfo, FrameFormat, RequestedFormat, RequestedFormatType},
};

use crate::{
    CallError,
    capture::{Capture, FrameOut},
};

const FIRST_PICTURE: Duration = Duration::from_secs(10);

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
    let query = tokio::task::spawn_blocking(|| {
        let cameras = nokhwa::query(ApiBackend::Auto).map_err(error)?;
        #[cfg(target_os = "linux")]
        let cameras = cameras.into_iter().filter(is_video_input).collect();
        Ok(cameras)
    });
    match query.await {
        Ok(cameras) => cameras,
        Err(err) => std::panic::resume_unwind(err.into_panic()),
    }
}

// nokhwa lists every /dev/video* node, including a webcam's separate metadata stream.
#[cfg(target_os = "linux")]
fn is_video_input(info: &CameraInfo) -> bool {
    let CameraIndex::Index(index) = info.index() else { return true };
    match v4l::Device::new(*index as usize).and_then(|device| device.query_caps()) {
        Ok(caps) => caps.capabilities.contains(v4l::capability::Flags::VIDEO_CAPTURE),
        // Let capture report the actual open error, e.g. permission denied.
        Err(_) => true,
    }
}

struct Camera(CameraIndex);

/// Only automatic selection may try another camera. `open` resolves on the first picture.
pub(crate) async fn start<T, F>(id: Option<&str>, mut open: impl FnMut(Box<dyn Capture>) -> F) -> Result<T, CallError>
where
    F: Future<Output = Result<T, CallError>>,
{
    start_from(&cameras().await?, id, |index| open(Box::new(Camera(index)))).await
}

async fn start_from<T, F>(
    cameras: &[CameraInfo],
    id: Option<&str>,
    mut open: impl FnMut(CameraIndex) -> F,
) -> Result<T, CallError>
where
    F: Future<Output = Result<T, CallError>>,
{
    let candidates = match id {
        Some(id) => {
            let selected = cameras.iter().find(|info| info.index().as_string() == id).ok_or(CallError::CameraGone)?;
            std::slice::from_ref(selected)
        }
        None => cameras,
    };
    let mut failure = CallError::NoCamera;
    for camera in candidates {
        failure = match tokio::time::timeout(FIRST_PICTURE, open(camera.index().clone())).await {
            Ok(Ok(started)) => return Ok(started),
            Ok(Err(err)) => err,
            Err(_) => CallError::CameraBlank(camera.human_name()),
        };
        tracing::warn!(device = %camera.index(), "couldn't start camera: {failure}");
    }
    Err(failure)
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

    #[tokio::test]
    async fn automatic_selection_skips_a_node_without_usable_formats() {
        let devices = [1, 0, 2].map(|n| CameraInfo::new("USB camera", "", "", CameraIndex::Index(n)));
        let open = |index| async move {
            match index {
                CameraIndex::Index(1) => Err(CallError::Camera("no compatible format".into())),
                CameraIndex::Index(0) => Ok(index),
                _ => panic!("opened another camera after finding one"),
            }
        };
        assert_eq!(start_from(&devices, None, open).await.unwrap(), CameraIndex::Index(0));
        assert!(matches!(start_from(&devices[..1], None, open).await, Err(CallError::Camera(_))));
        assert!(matches!(start_from(&[], None, open).await, Err(CallError::NoCamera)));
    }

    #[tokio::test]
    async fn a_missing_or_broken_selection_never_opens_a_different_camera() {
        let devices = [0, 1, 2].map(|n| CameraInfo::new("USB camera", "", "", CameraIndex::Index(n)));
        let open = |index| async move {
            assert_eq!(index, CameraIndex::Index(1));
            Err::<(), _>(CallError::CameraStopped)
        };
        assert!(matches!(start_from(&devices, Some("1"), open).await, Err(CallError::CameraStopped)));
        assert!(matches!(start_from(&devices, Some("3"), open).await, Err(CallError::CameraGone)));
    }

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
