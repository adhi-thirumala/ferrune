//! Stickers: the user's and rooms' image packs, and sending from them.

use std::sync::Arc;

use matrix_sdk_ui::timeline::Timeline;

use crate::engine::Ctx;

/// What the UI asks for.
#[derive(Debug)]
pub enum StickerRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum StickerUpdate {}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(_ctx: Arc<Ctx>, _timeline: Arc<Timeline>, request: StickerRequest) {
    match request {}
}
