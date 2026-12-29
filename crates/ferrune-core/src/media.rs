//! Media downloads through the SDK's encrypted media store, which caches and decrypts them,
//! and what the events of sent files say about them: size, length and thumbnail.

use std::{
    collections::HashMap,
    convert::Infallible,
    io::Cursor,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ferrune_l10n::{msg, tr};
use eyeball::SharedObservable;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage, metadata::Orientation};
use matrix_sdk::{
    Client, TransmissionProgress,
    attachment::{AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo, BaseVideoInfo, Thumbnail},
    media::{DefaultMediaFetcher, MediaFetcher, MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    ruma::{UInt, events::room::MediaSource},
};
use mime_guess::{Mime, mime};
use tokio::io::AsyncWriteExt;
use tracing::{debug, warn};

use crate::{
    Event, UploadSource,
    engine::{Ctx, Task},
    problem::{Problem, problem},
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
/// How often a download to disk reports its progress.
const REPORT_EVERY: Duration = Duration::from_millis(100);
/// How often a download to disk asks a failing server. The SDK alone goes on for 15 minutes.
const SAVE_ATTEMPTS: usize = 3;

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

/// How a [`Command::SaveMedia`](crate::Command::SaveMedia) is going.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveState {
    /// Bytes so far; `total` is `None` if the server didn't say.
    Running { received: u64, total: Option<u64> },
    Done,
    /// Nothing was written.
    Failed(String),
}

/// The downloads to disk, by the ID the UI gave them. Dropping one cancels it.
#[derive(Default)]
pub(crate) struct Saves(HashMap<u64, Task>);

impl Saves {
    pub fn start(&mut self, ctx: Arc<Ctx>, client: Client, id: u64, media: MediaRef, path: PathBuf) {
        self.0.retain(|_, task| !task.is_finished());
        let tasks = ctx.tasks();
        let task = tasks.task(async move {
            let state = match save(&ctx, &client, id, &media, &path).await {
                Ok(()) => SaveState::Done,
                Err(err) => {
                    let problem = Problem::during(msg!("Couldn't save the file"), err);
                    warn!("{}", problem.log);
                    SaveState::Failed(problem.shown)
                }
            };
            ctx.emit(Event::Save { id, state });
        });
        self.0.insert(id, task);
    }

    pub fn cancel(&mut self, id: u64) {
        self.0.remove(&id);
    }
}

async fn save(ctx: &Ctx, client: &Client, id: u64, media: &MediaRef, path: &Path) -> Result<(), Problem> {
    let folder = path.parent().ok_or_else(|| problem!(tr!("There is no folder to write to.")))?;
    let request = MediaRequestParameters { source: (*media.source).clone(), format: MediaFormat::File };
    let progress = SharedObservable::new(TransmissionProgress::default());
    let mut updates = progress.subscribe();
    // Not added to the cache: the file is about to be on disk anyway.
    let fetch = async {
        if let Some(bytes) = client.media().get_cached_media_content(&request).await? {
            return Ok(bytes);
        }
        let config = client.request_config().timeout(Duration::MAX).retry_limit(SAVE_ATTEMPTS);
        DefaultMediaFetcher.fetch_media_content_with_config(client, &request, config, Some(progress)).await
    };
    let report = async {
        while let Some(TransmissionProgress { current, total }) = updates.next().await {
            // The SDK has 0 for an unknown total, and counts on when it asks again.
            let total = (total > 0 && current <= total).then_some(total as u64);
            ctx.emit(Event::Save { id, state: SaveState::Running { received: current as u64, total } });
            tokio::time::sleep(REPORT_EVERY).await;
        }
        std::future::pending::<Infallible>().await
    };
    let bytes = tokio::select! {
        bytes = fetch => bytes?,
        never = report => match never {},
    };

    // Written beside the destination and renamed, so that whatever ends this early leaves no
    // partial file, and an older file as it was. The temporary file goes when dropped.
    let mut builder = tempfile::Builder::new();
    builder.prefix(".ferrune-download-");
    #[cfg(unix)]
    {
        // As other new files, minus the umask, rather than private.
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let (file, temporary) = builder.tempfile_in(folder)?.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    file.write_all(&bytes).await?;
    file.flush().await?;
    drop(file);
    temporary.persist(path).map_err(|err| err.error)?;
    Ok(())
}

pub(crate) fn fetch(ctx: Arc<Ctx>, client: Client, media: MediaRef, size: MediaSize) {
    ctx.tasks().spawn(async move {
        // Encrypted files have no server-side thumbnails; their own thumbnails are separate
        // sources, so asking for one means downloading the whole (small) file.
        let format = match (size, &*media.source) {
            // Neither has a file still in the send queue, which the SDK keeps under this name.
            (MediaSize::Thumbnail(_), MediaSource::Plain(uri)) if uri.server_name().is_ok_and(|name| name == "send-queue.localhost") => {
                MediaFormat::File
            }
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
        () = oversized => Err(tr!("the file is larger than {size} MB", size = MAX_IN_MEMORY >> 20)),
    }
}

/// A file about to be sent.
pub(crate) struct Outgoing {
    pub bytes: Vec<u8>,
    pub info: AttachmentInfo,
    pub thumbnail: Option<Thumbnail>,
}

/// Reads a file and what its event should say about it: receivers show the size next to it, lay
/// images and videos out before downloading them, and show the thumbnail meanwhile. The SDK
/// only sends info in the variant matching the MIME type. Blocks on file access and decoding.
pub(crate) fn describe(source: UploadSource, mime: &Mime, probe: &dyn MediaProbe) -> std::io::Result<Outgoing> {
    let (bytes, path) = match source {
        UploadSource::File(path) => (std::fs::read(&path)?, Some(path)),
        UploadSource::Data { bytes, .. } => (bytes.to_vec(), None),
    };
    let size = UInt::new(bytes.len() as u64);
    // Contents that aren't a file on disk are pasted images, never videos.
    let facts = |video| match &path {
        Some(path) => probe.probe(path, video, THUMBNAIL).unwrap_or_else(|err| {
            debug!("couldn't read the media file's details: {err}");
            MediaFacts::default()
        }),
        None => MediaFacts::default(),
    };
    let mut thumbnail = None;
    let info = match mime.type_() {
        mime::IMAGE => {
            let (dimensions, small) = image_details(&bytes);
            thumbnail = small;
            let (width, height) = dimensions.map_or((None, None), |(w, h)| (Some(w.into()), Some(h.into())));
            AttachmentInfo::Image(BaseImageInfo { width, height, size, ..Default::default() })
        }
        mime::VIDEO => {
            let facts = facts(true);
            thumbnail = facts.picture.and_then(|p| RgbImage::from_raw(p.width, p.height, p.rgb)).and_then(|p| encode_thumbnail(p.into()));
            let (width, height) = facts.size.map_or((None, None), |(w, h)| (Some(w.into()), Some(h.into())));
            AttachmentInfo::Video(BaseVideoInfo { duration: facts.duration, width, height, size, ..Default::default() })
        }
        mime::AUDIO => AttachmentInfo::Audio(BaseAudioInfo { duration: facts(false).duration, size, ..Default::default() }),
        _ => AttachmentInfo::File(BaseFileInfo { size }),
    };
    Ok(Outgoing { bytes, info, thumbnail })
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
    use matrix_sdk::ruma::api::MatrixVersion;
    use tokio::{io::AsyncReadExt, sync::mpsc};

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
        let source = UploadSource::Data { bytes: bytes.into(), name: "image".into() };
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
        let outgoing = describe(UploadSource::File(file.path().into()), &"video/mp4".parse().unwrap(), &NoProbe).expect("describes");
        let AttachmentInfo::Video(info) = outgoing.info else { panic!("video info") };
        assert_eq!((info.size, info.width, info.duration), (Some(123u32.into()), None, None));
        assert!(outgoing.thumbnail.is_none());
    }

    /// Where saves go, with a file already there that they may replace.
    fn folder() -> (tempfile::TempDir, PathBuf) {
        let folder = tempfile::tempdir().expect("a folder");
        let path = folder.path().join("film.mkv");
        std::fs::write(&path, "older").expect("writes");
        (folder, path)
    }

    /// The names and contents of the files in `folder`.
    fn files(folder: &tempfile::TempDir) -> Vec<(String, String)> {
        let files = std::fs::read_dir(folder.path()).expect("lists").map(|file| file.expect("a file").path());
        files.map(|path| (path.file_name().unwrap().to_string_lossy().into(), std::fs::read_to_string(path).expect("reads"))).collect()
    }

    async fn saving(server: &str) -> (Arc<Ctx>, mpsc::UnboundedReceiver<Event>, Client) {
        crate::init_tls();
        // Media needs no session on a server this old.
        let client = Client::builder().homeserver_url(server).server_versions([MatrixVersion::V1_1]).build().await.expect("client");
        let (tx, rx) = mpsc::unbounded_channel();
        (crate::engine::test_ctx(Arc::new(move |event| drop(tx.send(event)))), rx, client)
    }

    /// The next news of download 1; `None` once nothing can report any more.
    async fn news(rx: &mut mpsc::UnboundedReceiver<Event>) -> Option<SaveState> {
        match tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.expect("news in time")? {
            Event::Save { id: 1, state } => Some(state),
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Waits until `count` bytes are reported, checking that the numbers only grow.
    async fn received(rx: &mut mpsc::UnboundedReceiver<Event>, count: u64, expected_total: Option<u64>) {
        let mut last = 0;
        while last < count {
            let Some(SaveState::Running { received, total }) = news(rx).await else { panic!("still running") };
            assert!(received >= last, "{received} after {last}");
            assert!(received == 0 || total == expected_total, "{total:?}");
            last = received;
        }
        assert_eq!(last, count);
    }

    /// A server that answers one request with `head` and then what the test sends, until it
    /// drops the sender.
    async fn slow_server(head: &'static str) -> (String, mpsc::UnboundedSender<&'static str>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let url = format!("http://{}", listener.local_addr().expect("an address"));
        let (chunks, mut inbox) = mpsc::unbounded_channel::<&str>();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("a request");
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.expect("a request"));
            }
            stream.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\n{head}\r\n").as_bytes()).await.ok();
            while let Some(chunk) = inbox.recv().await {
                stream.write_all(chunk.as_bytes()).await.ok();
            }
        });
        (url, chunks)
    }

    #[tokio::test]
    async fn saving_reports_progress_and_replaces_the_file_at_the_end() {
        for (head, total) in [("Content-Length: 9\r\n", Some(9)), ("", None)] {
            let (folder, path) = folder();
            let (url, chunks) = slow_server(head).await;
            let (ctx, mut rx, client) = saving(&url).await;
            let mut saves = Saves::default();
            saves.start(ctx, client, 1, MediaRef::preview("mxc://example.org/film"), path);
            for (chunk, sum) in [("one", 3), ("two", 6)] {
                chunks.send(chunk).expect("still downloading");
                received(&mut rx, sum, total).await;
            }
            assert_eq!(files(&folder), [("film.mkv".into(), "older".into())], "nothing partial");
            chunks.send("end").expect("still downloading");
            drop(chunks);
            let mut last = news(&mut rx).await;
            while let Some(SaveState::Running { .. }) = last {
                last = news(&mut rx).await;
            }
            assert_eq!(last, Some(SaveState::Done));
            assert_eq!(files(&folder), [("film.mkv".into(), "onetwoend".into())]);
        }
    }

    #[tokio::test]
    async fn a_cancelled_save_leaves_the_file_that_was_there() {
        let (folder, path) = folder();
        let (url, chunks) = slow_server("Content-Length: 9\r\n").await;
        let (ctx, mut rx, client) = saving(&url).await;
        let mut saves = Saves::default();
        saves.start(ctx, client, 1, MediaRef::preview("mxc://example.org/film"), path);
        chunks.send("one").expect("still downloading");
        received(&mut rx, 3, Some(9)).await;
        saves.cancel(1);
        chunks.send("twoend").ok();
        while let Some(state) = news(&mut rx).await {
            assert!(matches!(state, SaveState::Running { .. }), "{state:?}");
        }
        assert_eq!(files(&folder), [("film.mkv".into(), "older".into())]);
    }

    #[tokio::test]
    async fn a_failed_save_says_why_and_can_be_tried_again() {
        let (folder, path) = folder();
        let server = wiremock::MockServer::start().await;
        let error = serde_json::json!({ "errcode": "M_UNKNOWN", "error": "Remote server is down" });
        let media = || wiremock::Mock::given(wiremock::matchers::path("/_matrix/media/v3/download/example.org/film"));
        media().respond_with(wiremock::ResponseTemplate::new(502).set_body_json(error)).up_to_n_times(SAVE_ATTEMPTS as u64).mount(&server).await;
        media().respond_with(wiremock::ResponseTemplate::new(200).set_body_string("newer")).mount(&server).await;
        let (ctx, mut rx, client) = saving(&server.uri()).await;
        let mut saves = Saves::default();
        let mut ended = async || {
            saves.start(ctx.clone(), client.clone(), 1, MediaRef::preview("mxc://example.org/film"), path.clone());
            loop {
                match news(&mut rx).await.expect("an end") {
                    SaveState::Running { .. } => {}
                    end => return end,
                }
            }
        };
        let SaveState::Failed(why) = ended().await else { panic!("the server is down") };
        assert!(why.starts_with("Couldn't save the file: ") && why.contains("Remote server is down"), "{why}");
        assert_eq!(files(&folder), [("film.mkv".into(), "older".into())]);
        assert_eq!(ended().await, SaveState::Done);
        assert_eq!(files(&folder), [("film.mkv".into(), "newer".into())]);
    }
}
