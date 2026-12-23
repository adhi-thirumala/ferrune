//! Message search in one room or everywhere.

use std::sync::Arc;

use matrix_sdk::Client;

use crate::engine::Ctx;

/// What the UI asks for.
#[derive(Debug)]
pub enum SearchRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum SearchUpdate {}

pub(crate) struct Search {
    _ctx: Arc<Ctx>,
    _client: Client,
}

impl Search {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        Self { _ctx: ctx, _client: client }
    }

    pub fn handle(&mut self, request: SearchRequest) {
        match request {}
    }
}
