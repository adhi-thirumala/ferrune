//! Attachments: files staged for the upload dialog, then sent through the send queue, which
//! shows them in the timeline at once and reports their progress there.

use std::{path::PathBuf, sync::Arc};

use matrix_sdk::{
    attachment::{AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo, BaseVideoInfo},
    ruma::{EventId, UInt},
};
use matrix_sdk_ui::timeline::{AttachmentConfig, AttachmentSource, Timeline};
use mime_guess::{Mime, mime};
use tracing::warn;

use crate::{
    Event,
    compose::{MessageBody, mentions_of},
    engine::Ctx,
};

/// Images up to this many bytes are previewed before they are sent.
const MAX_PREVIEW: u64 = 64 * 1024 * 1024;

/// What to upload.
#[derive(Clone, Debug)]
pub enum UploadSource {
    File(PathBuf),
    /// Contents that aren't a file on disk, such as a pasted image.
    Data { bytes: Arc<[u8]>, name: Arc<str> },
}

impl UploadSource {
    pub fn name(&self) -> Arc<str> {
        match self {
            Self::File(path) => path.file_name().map_or_else(|| Arc::from("file"), |name| name.to_string_lossy().into()),
            Self::Data { name, .. } => name.clone(),
        }
    }

    fn mime(&self) -> Mime {
        match self {
            Self::File(path) => mime_guess::from_path(path),
            Self::Data { name, .. } => mime_guess::from_path(&**name),
        }
        .first_or_octet_stream()
    }

    async fn read(&self) -> std::io::Result<Vec<u8>> {
        match self {
            Self::File(path) => tokio::fs::read(path).await,
            Self::Data { bytes, .. } => Ok(bytes.to_vec()),
        }
    }
}

/// One file to send.
#[derive(Clone, Debug)]
pub struct Upload {
    pub source: UploadSource,
    pub caption: Option<MessageBody>,
    /// The users the caption mentions.
    pub mentions: Box<[Arc<str>]>,
    pub reply_to: Option<Arc<str>>,
}

impl Upload {
    pub fn new(source: UploadSource) -> Self {
        Self { source, caption: None, mentions: Box::new([]), reply_to: None }
    }
}

/// What the UI asks for.
#[derive(Debug)]
pub enum AttachmentRequest {
    /// Look at these files before they are sent to `view`, the open room or its open thread by
    /// ID; answered with [`AttachmentUpdate::Staged`].
    Stage { view: Arc<str>, files: Vec<UploadSource> },
    /// Send these files, in order.
    Send(Vec<Upload>),
}

/// What the engine answers.
#[derive(Debug)]
pub enum AttachmentUpdate {
    /// The files that could be read. `limit` is the largest upload the server takes, in bytes,
    /// if it says.
    Staged { view: Arc<str>, files: Vec<StagedFile>, limit: Option<u64> },
}

/// A file ready to be sent.
#[derive(Clone, Debug)]
pub struct StagedFile {
    pub source: UploadSource,
    pub name: Arc<str>,
    pub mime: Arc<str>,
    pub size: u64,
    /// The encoded image, for a preview.
    pub image: Option<Arc<[u8]>>,
}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(ctx: Arc<Ctx>, timeline: Arc<Timeline>, request: AttachmentRequest) {
    let tasks = ctx.tasks();
    match request {
        AttachmentRequest::Stage { view, files } => tasks.spawn(async move {
            let limit = match timeline.room().client().load_or_fetch_max_upload_size().await {
                Ok(limit) => Some(limit.into()),
                Err(err) => {
                    warn!("couldn't ask for the upload limit: {err}");
                    None
                }
            };
            let mut staged = Vec::with_capacity(files.len());
            for source in files {
                let name = source.name();
                match stage(source).await {
                    Ok(file) => staged.push(file),
                    Err(err) => ctx.error(&format!("Couldn't open {name}"), err),
                }
            }
            if !staged.is_empty() {
                ctx.emit(Event::Attachment(AttachmentUpdate::Staged { view, files: staged, limit }));
            }
        }),
        AttachmentRequest::Send(uploads) => tasks.spawn(async move {
            for upload in uploads {
                let name = upload.source.name();
                if let Err(err) = send(&timeline, upload).await {
                    ctx.error(&format!("Couldn't upload {name}"), err);
                }
            }
        }),
    }
}

async fn stage(source: UploadSource) -> Result<StagedFile, String> {
    let mime = source.mime();
    let size = match &source {
        UploadSource::File(path) => {
            let meta = tokio::fs::metadata(path).await.map_err(|err| err.to_string())?;
            if !meta.is_file() {
                return Err("folders can't be uploaded".into());
            }
            meta.len()
        }
        UploadSource::Data { bytes, .. } => bytes.len() as u64,
    };
    let image = match &source {
        _ if mime.type_() != mime::IMAGE || size > MAX_PREVIEW => None,
        UploadSource::File(path) => Some(tokio::fs::read(path).await.map_err(|err| err.to_string())?.into()),
        UploadSource::Data { bytes, .. } => Some(bytes.clone()),
    };
    Ok(StagedFile { name: source.name(), mime: mime.essence_str().into(), size, image, source })
}

async fn send(timeline: &Timeline, upload: Upload) -> Result<(), String> {
    let mime = upload.source.mime();
    let bytes = upload.source.read().await.map_err(|err| err.to_string())?;
    // Receivers show the size next to the file and lay images out at their real aspect ratio
    // before downloading them, so images also carry their dimensions (read from the header).
    let size = UInt::new(bytes.len() as u64);
    let info = match mime.type_() {
        mime::IMAGE => {
            let (width, height) =
                imagesize::blob_size(&bytes).map_or((None, None), |d| (UInt::new(d.width as u64), UInt::new(d.height as u64)));
            AttachmentInfo::Image(BaseImageInfo { width, height, size, ..Default::default() })
        }
        mime::VIDEO => AttachmentInfo::Video(BaseVideoInfo { size, ..Default::default() }),
        mime::AUDIO => AttachmentInfo::Audio(BaseAudioInfo { size, ..Default::default() }),
        _ => AttachmentInfo::File(BaseFileInfo { size }),
    };
    let config = AttachmentConfig {
        info: Some(info),
        caption: upload.caption.map(MessageBody::into_caption),
        mentions: (!upload.mentions.is_empty()).then(|| mentions_of(&upload.mentions)),
        in_reply_to: upload.reply_to.as_deref().and_then(|id| EventId::parse(id).ok()),
        ..Default::default()
    };
    let source = AttachmentSource::Data { bytes, filename: upload.source.name().to_string() };
    timeline.send_attachment(source, mime, config).use_send_queue().await.map_err(|err| err.to_string())
}
