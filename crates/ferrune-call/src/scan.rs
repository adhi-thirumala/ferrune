//! Reading QR codes: live from a camera, or from a picture.

use std::time::Duration;

use futures_util::FutureExt;
use livekit::webrtc::prelude::I420Buffer;
use tokio::{sync::mpsc, task::JoinHandle};
use tracing::warn;

use crate::{
    CallError,
    camera::{self, Camera},
    capture::{Capturing, Output},
    video::VideoFeed,
};

/// How long a camera gets to deliver its first picture.
const FIRST_PICTURE: Duration = Duration::from_secs(10);
/// Pictures larger than this are also searched scaled down to it: the sensor noise of a big
/// photo hides a code that is plain at this size.
const PHOTO_SIDE: u32 = 1024;

/// A camera looking for QR codes. Dropping it turns the camera off.
pub struct QrScanner {
    codes: mpsc::UnboundedReceiver<Result<Vec<u8>, CallError>>,
    feed: VideoFeed,
    _capture: Capturing,
}

impl QrScanner {
    /// Turns on the first camera that delivers pictures, asking for permission where the system
    /// guards cameras.
    pub async fn start() -> Result<Self, CallError> {
        if !camera::allowed().await {
            return Err(CallError::CameraDenied);
        }
        let cameras = match tokio::task::spawn_blocking(camera::cameras).await {
            Ok(cameras) => cameras?,
            Err(err) => std::panic::resume_unwind(err.into_panic()),
        };
        let mut failure = CallError::NoCamera;
        for camera in cameras {
            match tokio::time::timeout(FIRST_PICTURE, Self::open(camera.id)).await {
                Ok(Ok(scanner)) => return Ok(scanner),
                Ok(Err(err)) => failure = err,
                Err(_) => failure = CallError::Camera(format!("{} sends no picture", camera.name)),
            }
            warn!("can't scan with a camera: {failure}");
        }
        Err(failure)
    }

    async fn open(id: String) -> Result<Self, CallError> {
        let (found, codes) = mpsc::unbounded_channel();
        let feed = VideoFeed::new();
        let (preview, ended) = (feed.clone(), found.clone());
        let (capture, ()) = Capturing::start(
            Box::new(Camera { id }),
            false,
            move |_| ((), reader(preview, found)),
            move |err| drop(ended.send(Err(err))),
        )
        .await?;
        Ok(Self { codes, feed, _capture: capture })
    }

    /// What the camera sees.
    pub fn feed(&self) -> &VideoFeed {
        &self.feed
    }

    /// The bytes of the next code the camera sees, the same code again for as long as it stays in
    /// view; an error once the camera stopped on its own.
    pub async fn next(&mut self) -> Result<Vec<u8>, CallError> {
        self.codes.recv().await.unwrap_or_else(|| Err(CallError::Camera("the camera stopped".into())))
    }
}

/// Shows every picture in `feed`, and looks for codes in as many as a blocking thread keeps up
/// with: one at a time, whose buffer comes back for the next.
fn reader(feed: VideoFeed, found: mpsc::UnboundedSender<Result<Vec<u8>, CallError>>) -> Output {
    let mut reading: Option<JoinHandle<Vec<u8>>> = None;
    Box::new(move |frame| {
        feed.show(&frame.buffer);
        let mut luma = match &mut reading {
            None => Vec::new(),
            // Should a picture make the decoder panic, only its buffer is lost.
            Some(task) => match task.now_or_never() {
                Some(luma) => luma.unwrap_or_default(),
                None => return,
            },
        };
        let (width, height, stride) = copy_luma(&frame.buffer, &mut luma);
        let found = found.clone();
        reading = Some(tokio::task::spawn_blocking(move || {
            if let Some(code) = read(width, height, |x, y| luma[y * stride + x]) {
                found.send(Ok(code)).ok();
            }
            luma
        }));
    })
}

/// Copies a picture's brightness into `luma`: its width, height and bytes per row.
fn copy_luma(picture: &I420Buffer, luma: &mut Vec<u8>) -> (usize, usize, usize) {
    use livekit::webrtc::prelude::VideoBuffer;
    luma.clear();
    luma.extend_from_slice(picture.data().0);
    (picture.width() as usize, picture.height() as usize, picture.strides().0 as usize)
}

/// The bytes of a QR code in a picture file (PNG, JPEG or WebP); `None` if there is no readable
/// code in it. Blocks while it decodes.
pub fn read_qr_code(file: &[u8]) -> Result<Option<Vec<u8>>, CallError> {
    let picture = image::load_from_memory(file).map_err(|err| CallError::Picture(err.to_string()))?.into_luma8();
    let search = |picture: &image::GrayImage| {
        read(picture.width() as usize, picture.height() as usize, |x, y| picture.get_pixel(x as u32, y as u32).0[0])
    };
    Ok(search(&picture).or_else(|| {
        let side = picture.width().max(picture.height());
        (side > PHOTO_SIDE).then(|| {
            let scaled = |length: u32| (u64::from(length) * u64::from(PHOTO_SIDE) / u64::from(side)).max(1) as u32;
            search(&image::imageops::thumbnail(&picture, scaled(picture.width()), scaled(picture.height())))
        })?
    }))
}

/// The raw bytes of the first readable code in a greyscale picture: verification codes are
/// binary, not text.
fn read(width: usize, height: usize, luma: impl FnMut(usize, usize) -> u8) -> Option<Vec<u8>> {
    let mut picture = rqrr::PreparedImage::prepare_from_greyscale(width, height, luma);
    picture.detect_grids().into_iter().find_map(|grid| {
        let mut code = Vec::new();
        grid.decode_to(&mut code).ok().map(|_| code)
    })
}
