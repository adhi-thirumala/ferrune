//! Voice messages: sending a recording.

use std::sync::Arc;

use matrix_sdk_ui::timeline::Timeline;

use crate::engine::Ctx;

/// What the UI asks for.
#[derive(Debug)]
pub enum VoiceRequest {}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(_ctx: Arc<Ctx>, _timeline: Arc<Timeline>, request: VoiceRequest) {
    match request {}
}
