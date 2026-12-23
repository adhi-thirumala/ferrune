//! Link previews, fetched through the homeserver.

use std::sync::Arc;

use matrix_sdk::Client;

use crate::engine::Ctx;

/// What the UI asks for.
#[derive(Debug)]
pub enum PreviewRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum PreviewUpdate {}

pub(crate) struct UrlPreviews {
    _ctx: Arc<Ctx>,
    _client: Client,
}

impl UrlPreviews {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        Self { _ctx: ctx, _client: client }
    }

    pub fn handle(&mut self, request: PreviewRequest) {
        match request {}
    }
}
