//! Location: sending a place, and map tiles.

use std::sync::Arc;

use matrix_sdk_ui::timeline::Timeline;

use crate::engine::Ctx;

/// What the UI asks for.
#[derive(Debug)]
pub enum LocationRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum LocationUpdate {}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(_ctx: Arc<Ctx>, _timeline: Arc<Timeline>, request: LocationRequest) {
    match request {}
}
