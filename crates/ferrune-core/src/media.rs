//! Media downloads through the SDK's encrypted media store, which caches and decrypts them,
//! and what the events of sent files say about them: size, length and thumbnail.

use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use eyeball::SharedObservable;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage, metadata::Orientation};
use matrix_sdk::{
    Client, TransmissionProgress,
    attachment::{AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo, BaseVideoInfo, Thumbnail},
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    ruma::{UInt, events::room::MediaSource},
};
use matrix_sdk_ui::timeline::AttachmentSource;
use mime_guess::{Mime, mime};
use tracing::debug;

use crate::{
    Event,
    engine::{Ctx, Task},
    vm::{MediaRef, MediaSize},
};

/// The largest file shown or played without saving it first, as it is held in memory.
pub const MAX_IN_MEMORY: usize = 200 << 20;
/// Element's thumbnail bounds.
const THUMBNAIL: (u32, u32) = (800, 600);
/// Images up to this many bytes are their own thumbnail.
const SMALL_IMAGE: usize = 32 << 10;
/// An image's thumbnail must save this many bytes, or a tenth of the file, to be worth sending.
const MIN_SAVING: usize = 64 << 10;

/// Reads video and audio files the user sends, which the engine has no decoder for. Called off
/// the async threads, so it may block.
pub trait MediaProbe: Send + Sync {
    /// Facts about the video (or audio, unless `video`) file at `path`. The picture of a video
    /// is scaled down to fit `bounds`.
    fn probe(&self, path: &Path, video: bool, bounds: (u32, u32)) -> Result<MediaFacts, String>;
}

/// What a [`MediaProbe`] read.
#[derive(Clone, Debug, Default)]
pub struct MediaFacts {
    pub duration: Option<Duration>,
    /// Upright width and height of the video.
    pub size: Option<(u32, u32)>,
    /// The video's first picture.
    pub picture: Option<Picture>,
}

/// An sRGB picture, three bytes per pixel, rows from the top without padding.
#[derive(Clone, Debug)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

pub(crate) fn save(ctx: Arc<Ctx>, client: Client, media: MediaRef, path: PathBuf) {
    ctx.tasks().spawn(async move {
        let request = MediaRequestParameters { source: (*media.source).clone(), format: MediaFormat::File };
        let result = match client.media().get_media_content(&request, true).await {
            Ok(bytes) => tokio::fs::write(&path, bytes).await.map_err(|err| err.to_string()),
            Err(err) => Err(err.to_string()),
        };
        match result {
            Ok(()) => ctx.emit(Event::Notice(format!("Saved to {}", path.display()))),
            Err(err) => ctx.error("Couldn't save the file", err),
        }
    });
}

pub(crate) fn fetch(ctx: Arc<Ctx>, client: Client, media: MediaRef, size: MediaSize) {
    ctx.tasks().spawn(async move {
        // Encrypted files have no server-side thumbnails; their own thumbnails are separate
        // sources, so asking for one means downloading the whole (small) file.
        let format = match (size, &*media.source) {
            (MediaSize::Thumbnail(px), MediaSource::Plain(_)) => {
                let px = UInt::from(px);
                MediaFormat::Thumbnail(MediaThumbnailSettings::new(px, px))
            }
            _ => MediaFormat::File,
        };
        let bytes = download(&client, &media, format).await;
        ctx.emit(Event::Media { key: media.key().clone(), size, bytes });
    });
}

/// Downloads `media` to play it, reported as [`Event::Playback`]. Dropping the task cancels it.
pub(crate) fn load_playback(ctx: Arc<Ctx>, client: Client, media: MediaRef) -> Task {
    let tasks = ctx.tasks();
    tasks.task(async move {
        let bytes = download(&client, &media, MediaFormat::File).await;
        ctx.emit(Event::Playback { key: media.key().clone(), bytes });
    })
}

/// Fetches and decrypts `media`, giving up once more than [`MAX_IN_MEMORY`] arrives: the size
/// in an event is only the sender's claim.
async fn download(client: &Client, media: &MediaRef, format: MediaFormat) -> Result<Arc<[u8]>, String> {
    let request = MediaRequestParameters { source: (*media.source).clone(), format };
    let progress = SharedObservable::new(TransmissionProgress::default());
    let mut received = progress.subscribe();
    let media = client.media();
    let fetch = media.get_media_content(&request, true).with_recv_progress_observable(progress);
    let oversized = async {
        while let Some(progress) = received.next().await {
            if progress.current.max(progress.total) > MAX_IN_MEMORY {
                return;
            }
        }
        std::future::pending().await
    };
    tokio::select! {
        bytes = fetch.into_future() => bytes.map(Arc::from).map_err(|err| err.to_string()),
        () = oversized => Err(format!("the file is larger than {} MB", MAX_IN_MEMORY >> 20)),
    }
}

/// A file about to be sent.
pub(crate) struct Outgoing {
    pub source: AttachmentSource,
    pub info: AttachmentInfo,
    pub thumbnail: Option<Thumbnail>,
}

/// Reads what the event should say about a file: receivers show the size next to it, lay
/// images and videos out before downloading them, and show the thumbnail meanwhile. The SDK
/// only sends info in the variant matching the MIME type. Blocks on file access and decoding.
pub(crate) fn describe(source: AttachmentSource, mime: &Mime, probe: &dyn MediaProbe) -> std::io::Result<Outgoing> {
    // An image file is read up front: its bytes give the dimensions and are what gets uploaded.
    let source = match source {
        AttachmentSource::File(path) if mime.type_() == mime::IMAGE => AttachmentSource::Data {
            bytes: std::fs::read(&path)?,
            filename: path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
        },
        source => source,
    };
    let size = UInt::new(match &source {
        AttachmentSource::Data { bytes, .. } => bytes.len() as u64,
        AttachmentSource::File(path) => std::fs::metadata(path)?.len(),
    });
    let facts = |video| match &source {
        AttachmentSource::File(path) => probe.probe(path, video, THUMBNAIL).unwrap_or_else(|err| {
            debug!("couldn't read the media file's details: {err}");
            MediaFacts::default()
        }),
        AttachmentSource::Data { .. } => MediaFacts::default(),
    };
    let mut thumbnail = None;
    let info = match (mime.type_(), &source) {
        (mime::IMAGE, AttachmentSource::Data { bytes, .. }) => {
            let (dimensions, small) = image_details(bytes);
            thumbnail = small;
            let (width, height) = dimensions.map_or((None, None), |(w, h)| (Some(w.into()), Some(h.into())));
            AttachmentInfo::Image(BaseImageInfo { width, height, size, ..Default::default() })
        }
        (mime::VIDEO, _) => {
            let facts = facts(true);
            thumbnail = facts.picture.and_then(|p| RgbImage::from_raw(p.width, p.height, p.rgb)).and_then(|p| encode_thumbnail(p.into()));
            let (width, height) = facts.size.map_or((None, None), |(w, h)| (Some(w.into()), Some(h.into())));
            AttachmentInfo::Video(BaseVideoInfo { duration: facts.duration, width, height, size, ..Default::default() })
        }
        (mime::AUDIO, _) => AttachmentInfo::Audio(BaseAudioInfo { duration: facts(false).duration, size, ..Default::default() }),
        _ => AttachmentInfo::File(BaseFileInfo { size }),
    };
    Ok(Outgoing { source, info, thumbnail })
}

/// An image's upright size, and a thumbnail when it is worth sending one.
fn image_details(bytes: &[u8]) -> (Option<(u32, u32)>, Option<Thumbnail>) {
    let decoder = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok().and_then(|reader| reader.into_decoder().ok());
    let Some(mut decoder) = decoder else {
        // Formats sent as they are, such as HEIC and SVG: the header may still tell the size.
        let size = imagesize::blob_size(bytes).ok();
        return (size.and_then(|s| Some((s.width.try_into().ok()?, s.height.try_into().ok()?))), None);
    };
    let (width, height) = decoder.dimensions();
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let sideways = matches!(
        orientation,
        Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
    );
    let size = if sideways { (height, width) } else { (width, height) };
    if bytes.len() <= SMALL_IMAGE {
        return (Some(size), None);
    }
    let thumbnail = DynamicImage::from_decoder(decoder)
        .inspect_err(|err| debug!("couldn't decode an image for its thumbnail: {err}"))
        .ok()
        .and_then(|mut image| {
            // Sideways images fit the bounds once turned.
            let (w, h) = if sideways { (THUMBNAIL.1, THUMBNAIL.0) } else { THUMBNAIL };
            if width > w || height > h {
                image = image.thumbnail(w, h);
            }
            image.apply_orientation(orientation);
            encode_thumbnail(image)
        })
        .filter(|thumbnail| {
            let saved = bytes.len().saturating_sub(thumbnail.data.len());
            saved > MIN_SAVING || saved > bytes.len() / 10
        });
    (Some(size), thumbnail)
}

/// Encodes `image`, already thumbnail-sized, as JPEG, or as PNG if it has transparent parts.
fn encode_thumbnail(image: DynamicImage) -> Option<Thumbnail> {
    let (width, height) = (image.width(), image.height());
    let transparent = image.color().has_alpha() && image.to_rgba8().pixels().any(|p| p.0[3] < 255);
    let mut data = Vec::new();
    let (encoded, content_type) = if transparent {
        (image.write_to(&mut Cursor::new(&mut data), ImageFormat::Png), mime::IMAGE_PNG)
    } else {
        (image.into_rgb8().write_to(&mut Cursor::new(&mut data), ImageFormat::Jpeg), mime::IMAGE_JPEG)
    };
    if let Err(err) = encoded {
        debug!("couldn't encode a thumbnail: {err}");
        return None;
    }
    let size = UInt::new(data.len() as u64)?;
    Some(Thumbnail { data, content_type, width: width.into(), height: height.into(), size })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoProbe;

    impl MediaProbe for NoProbe {
        fn probe(&self, _: &Path, _: bool, _: (u32, u32)) -> Result<MediaFacts, String> {
            Err("unsupported".into())
        }
    }

    /// Noise, which compresses badly, so the file is larger than its thumbnail.
    fn noise(width: u32, height: u32, alpha: u8) -> DynamicImage {
        let mut seed = 1u32;
        image::RgbaImage::from_fn(width, height, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [r, g, b, _] = seed.to_be_bytes();
            image::Rgba([r, g, b, alpha])
        })
        .into()
    }

    fn describe_image(image: &DynamicImage, format: ImageFormat, mime: Mime) -> (BaseImageInfo, Option<Thumbnail>) {
        let mut bytes = Vec::new();
        image.write_to(&mut Cursor::new(&mut bytes), format).expect("encodes");
        let source = AttachmentSource::Data { bytes, filename: "image".into() };
        let outgoing = describe(source, &mime, &NoProbe).expect("describes");
        let AttachmentInfo::Image(info) = outgoing.info else { panic!("image info") };
        (info, outgoing.thumbnail)
    }

    #[test]
    fn large_images_get_a_thumbnail_within_bounds() {
        let (info, thumbnail) = describe_image(&noise(1600, 400, 255), ImageFormat::Png, mime::IMAGE_PNG);
        assert_eq!((info.width, info.height), (Some(1600u32.into()), Some(400u32.into())));
        let thumbnail = thumbnail.expect("a thumbnail");
        assert_eq!((thumbnail.width, thumbnail.height), (800u32.into(), 200u32.into()));
        assert_eq!(thumbnail.content_type, mime::IMAGE_JPEG);
        let decoded = image::load_from_memory(&thumbnail.data).expect("a valid JPEG");
        assert_eq!((decoded.width(), decoded.height()), (800, 200));
    }

    #[test]
    fn transparent_images_keep_their_transparency() {
        let (_, thumbnail) = describe_image(&noise(1000, 1000, 100), ImageFormat::Png, mime::IMAGE_PNG);
        let thumbnail = thumbnail.expect("a thumbnail");
        assert_eq!(thumbnail.content_type, mime::IMAGE_PNG);
        assert!(image::load_from_memory(&thumbnail.data).expect("a valid PNG").to_rgba8().pixels().all(|p| p.0[3] == 100));
    }

    #[test]
    fn small_images_get_none() {
        let (info, thumbnail) = describe_image(&noise(40, 30, 255), ImageFormat::Png, mime::IMAGE_PNG);
        assert_eq!((info.width, info.height), (Some(40u32.into()), Some(30u32.into())));
        assert!(thumbnail.is_none());
    }

    #[test]
    fn a_photo_taken_sideways_is_described_upright() {
        let mut jpeg = Vec::new();
        noise(1200, 900, 255).into_rgb8().write_to(&mut Cursor::new(&mut jpeg), ImageFormat::Jpeg).expect("encodes");
        // An EXIF segment whose only entry is orientation 6: turn a quarter clockwise.
        let tiff = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        let mut bytes = jpeg[..2].to_vec();
        bytes.extend(b"\xff\xe1");
        bytes.extend((tiff.len() as u16 + 8).to_be_bytes());
        bytes.extend(b"Exif\0\0");
        bytes.extend(tiff);
        bytes.extend(&jpeg[2..]);
        let (size, thumbnail) = image_details(&bytes);
        assert_eq!(size, Some((900, 1200)));
        let thumbnail = thumbnail.expect("a thumbnail");
        assert_eq!((thumbnail.width, thumbnail.height), (450u32.into(), 600u32.into()));
    }

    #[test]
    fn an_unreadable_video_is_still_sent_with_its_size() {
        let file = tempfile::NamedTempFile::with_suffix(".mp4").expect("temp file");
        std::fs::write(file.path(), [0; 123]).expect("writes");
        let outgoing = describe(AttachmentSource::File(file.path().into()), &"video/mp4".parse().unwrap(), &NoProbe).expect("describes");
        let AttachmentInfo::Video(info) = outgoing.info else { panic!("video info") };
        assert_eq!((info.size, info.width, info.duration), (Some(123u32.into()), None, None));
        assert!(outgoing.thumbnail.is_none());
    }
}
