//! Asking to join rooms, and answering those who ask.

use std::sync::Arc;

use matrix_sdk::Client;

use crate::engine::Ctx;

/// What the UI asks for.
#[derive(Debug)]
pub enum KnockRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum KnockUpdate {}

pub(crate) struct Knocks {
    _ctx: Arc<Ctx>,
    _client: Client,
}

impl Knocks {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        Self { _ctx: ctx, _client: client }
    }

    pub fn handle(&mut self, request: KnockRequest) {
        match request {}
    }
}
