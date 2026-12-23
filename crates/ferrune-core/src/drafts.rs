//! Unsent composer drafts, kept in the encrypted store.

use std::sync::Arc;

use matrix_sdk_ui::timeline::Timeline;

use crate::engine::Ctx;

/// What the UI asks for.
#[derive(Debug)]
pub enum DraftRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum DraftUpdate {}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(_ctx: Arc<Ctx>, _timeline: Arc<Timeline>, request: DraftRequest) {
    match request {}
}
