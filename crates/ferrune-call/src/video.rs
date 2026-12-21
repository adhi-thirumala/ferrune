//! Video tracks as the UI sees them: a [`VideoFeed`] per track that forwards each decoded
//! picture to whichever [`VideoSink`] the UI attached.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

use futures_util::StreamExt;
use livekit::webrtc::{
    native::yuv_helper,
    prelude::{I420Buffer, RtcVideoTrack, VideoBuffer},
    video_stream::native::NativeVideoStream,
};
use tokio::task::JoinHandle;

/// Receives the decoded pictures of one video track, on a media thread. Implementations copy
/// the picture out (into recycled memory) and return quickly.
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

    /// Starts forwarding the pictures of `track` on the current Tokio runtime; forwarding stops
    /// when the track ends or the returned task is aborted.
    pub(crate) fn pump(track: RtcVideoTrack) -> (Self, JoinHandle<()>) {
        let feed = Self::new();
        let inner = feed.0.clone();
        let task = tokio::spawn(async move {
            let mut stream = NativeVideoStream::new(track);
            while let Some(frame) = stream.next().await {
                let Some(sink) = inner.sink.lock().expect("feed lock").clone() else { continue };
                match frame.buffer.as_i420() {
                    Some(buffer) => sink.frame(&VideoFrame { buffer }),
                    // Hardware decoders hand out native buffers; those need one conversion.
                    None => sink.frame(&VideoFrame { buffer: &frame.buffer.to_i420() }),
                }
            }
        });
        (feed, task)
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
