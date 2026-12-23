//! Message actions: forward, permalink, view source, report.

use std::sync::Arc;

use matrix_sdk_ui::timeline::Timeline;

use crate::engine::Ctx;

/// What the UI asks for.
#[derive(Debug)]
pub enum ActionRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum ActionUpdate {}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(_ctx: Arc<Ctx>, _timeline: Arc<Timeline>, request: ActionRequest) {
    match request {}
}
