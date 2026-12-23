//! Media downloads through the SDK's encrypted media store, which caches and decrypts them.

use std::{path::PathBuf, sync::Arc};

use matrix_sdk::{
    Client,
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    ruma::{UInt, events::room::MediaSource},
};

use crate::{
    Event,
    engine::Ctx,
    vm::{MediaRef, MediaSize},
};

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
        let request = MediaRequestParameters { source: (*media.source).clone(), format };
        let bytes = client
            .media()
            .get_media_content(&request, true)
            .await
            .map(Arc::<[u8]>::from)
            .map_err(|err| err.to_string());
        ctx.emit(Event::Media { key: media.key().clone(), size, bytes });
    });
}
