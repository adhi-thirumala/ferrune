//! Video tracks as the UI sees them: a [`VideoFeed`] per track that forwards each decoded
//! picture to whichever [`VideoSink`] the UI attached.

use std::{
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use livekit::webrtc::{
    native::yuv_helper,
    prelude::{I420Buffer, RtcVideoTrack, VideoBuffer},
    video_stream::native::NativeVideoStream,
};
use tokio::task::JoinHandle;
use tracing::debug;

/// How often each feed logs how long its pictures take to convert, at debug level.
const REPORT_EVERY: Duration = Duration::from_secs(10);

/// Converts decoded pictures for the UI, off the async threads. Each feed has at most one
/// picture here at a time, so two threads serve any number of feeds.
static CONVERT: LazyLock<rayon::ThreadPool> = LazyLock::new(|| {
    rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .thread_name(|n| format!("ferrune-video-{n}"))
        .build()
        .expect("threads for video conversion")
});

/// Receives the decoded pictures of one video track, on a video conversion thread.
/// Implementations copy the picture out (into recycled memory) and return quickly.
pub trait VideoSink: Send + Sync {
    fn frame(&self, frame: &VideoFrame<'_>);
}

/// One decoded picture, borrowed for the duration of [`VideoSink::frame`].
pub struct VideoFrame<'a> {
    buffer: &'a I420Buffer,
}

impl VideoFrame<'_> {
    /// Width of the picture [`write_nv12`](Self::write_nv12) writes: even, as 4:2:0 needs.
    pub fn width(&self) -> u32 {
        self.buffer.width() & !1
    }

    /// Height of the picture [`write_nv12`](Self::write_nv12) writes: even, as 4:2:0 needs.
    pub fn height(&self) -> u32 {
        self.buffer.height() & !1
    }

    /// Writes the picture as tightly packed NV12 (BT.601, limited range): `y` holds
    /// `width * height` bytes and `uv` half that.
    pub fn write_nv12(&self, y: &mut [u8], uv: &mut [u8]) {
        let (width, height) = (self.width(), self.height());
        let (stride_y, stride_u, stride_v) = self.buffer.strides();
        let (src_y, src_u, src_v) = self.buffer.data();
        yuv_helper::i420_to_nv12(
            src_y,
            stride_y,
            src_u,
            stride_u,
            src_v,
            stride_v,
            y,
            width,
            uv,
            width,
            width as i32,
            height as i32,
        );
    }
}

/// A video track, local or remote. Cloning shares it; equality is identity.
#[derive(Clone)]
pub struct VideoFeed(Arc<Feed>);

struct Feed {
    id: u64,
    sink: Mutex<Option<Arc<dyn VideoSink>>>,
}

impl VideoFeed {
    /// A feed with no track behind it, which shows nothing: for UI previews and tests. The
    /// session's feeds come from its tracks.
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(Arc::new(Feed { id: NEXT.fetch_add(1, Ordering::Relaxed), sink: Mutex::new(None) }))
    }

    /// Unique for the life of the process, for keying UI state.
    pub fn id(&self) -> u64 {
        self.0.id
    }

    /// Sends every following picture to `sink`, replacing the previous one.
    pub fn attach(&self, sink: Arc<dyn VideoSink>) {
        *self.0.sink.lock().expect("feed lock") = Some(sink);
    }

    pub fn detach(&self) {
        self.0.sink.lock().expect("feed lock").take();
    }

    /// Sends one picture to the sink, on this thread.
    pub(crate) fn show(&self, buffer: &I420Buffer) {
        let sink = self.0.sink.lock().expect("feed lock").clone();
        if let Some(sink) = sink {
            sink.frame(&VideoFrame { buffer });
        }
    }

    /// Starts forwarding the pictures of `track`: the current Tokio runtime receives them and
    /// the conversion threads hand them to the sink. Forwarding stops when the track ends or the
    /// returned task is aborted.
    pub(crate) fn pump(track: RtcVideoTrack) -> (Self, JoinHandle<()>) {
        let feed = Self::new();
        let inner = feed.0.clone();
        let task = tokio::spawn(async move {
            let mut stream = NativeVideoStream::new(track);
            let pump = Arc::new(Pump::new(inner.id));
            while let Some(frame) = stream.next().await {
                let Some(sink) = inner.sink.lock().expect("feed lock").clone() else { continue };
                // One picture in conversion per feed: one arriving meanwhile is dropped, which
                // keeps pictures in order and sheds what the machine can't keep up with.
                if pump.busy.swap(true, Ordering::Acquire) {
                    pump.dropped.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                let pump = pump.clone();
                CONVERT.spawn(move || {
                    let _span = tracing::trace_span!("video_frame", feed = pump.feed).entered();
                    let started = Instant::now();
                    match frame.buffer.as_i420() {
                        Some(buffer) => sink.frame(&VideoFrame { buffer }),
                        // Hardware decoders hand out native buffers; those need one conversion.
                        None => sink.frame(&VideoFrame { buffer: &frame.buffer.to_i420() }),
                    }
                    let took = started.elapsed();
                    pump.busy.store(false, Ordering::Release);
                    pump.timing.lock().expect("timing lock").record(&pump, took);
                });
            }
        });
        (feed, task)
    }
}

/// One feed's conversion state, shared by its receiving task and the conversion threads.
struct Pump {
    feed: u64,
    busy: AtomicBool,
    dropped: AtomicU64,
    timing: Mutex<Timing>,
}

impl Pump {
    fn new(feed: u64) -> Self {
        Self { feed, busy: AtomicBool::new(false), dropped: AtomicU64::new(0), timing: Mutex::new(Timing::new()) }
    }
}

/// How long a feed's pictures took to convert since the last report.
struct Timing {
    since: Instant,
    frames: u32,
    total: Duration,
    max: Duration,
}

impl Timing {
    fn new() -> Self {
        Self { since: Instant::now(), frames: 0, total: Duration::ZERO, max: Duration::ZERO }
    }

    fn record(&mut self, pump: &Pump, took: Duration) {
        self.frames += 1;
        self.total += took;
        self.max = self.max.max(took);
        if self.since.elapsed() >= REPORT_EVERY {
            debug!(
                feed = pump.feed,
                frames = self.frames,
                dropped = pump.dropped.swap(0, Ordering::Relaxed),
                avg_us = (self.total / self.frames).as_micros() as u64,
                max_us = self.max.as_micros() as u64,
                "video conversion"
            );
            *self = Self::new();
        }
    }
}

impl Default for VideoFeed {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for VideoFeed {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for VideoFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VideoFeed({})", self.0.id)
    }
}
