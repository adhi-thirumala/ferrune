//! A room's whole history: its files, and exporting it.

use std::sync::Arc;

use matrix_sdk::Client;

use crate::engine::Ctx;

/// What the UI asks for.
#[derive(Debug)]
pub enum HistoryRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum HistoryUpdate {}

pub(crate) struct History {
    _ctx: Arc<Ctx>,
    _client: Client,
}

impl History {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        Self { _ctx: ctx, _client: client }
    }

    pub fn handle(&mut self, request: HistoryRequest) {
        match request {}
    }
}
