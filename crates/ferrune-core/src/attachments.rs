//! Attachments: staged uploads with captions and progress.

use std::sync::Arc;

use matrix_sdk_ui::timeline::Timeline;

use crate::engine::Ctx;

/// What the UI asks for.
#[derive(Debug)]
pub enum AttachmentRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum AttachmentUpdate {}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(_ctx: Arc<Ctx>, _timeline: Arc<Timeline>, request: AttachmentRequest) {
    match request {}
}
