//! Room settings beyond name and topic: access, permissions, addresses, upgrade, leaving.

use std::sync::Arc;

use matrix_sdk::Client;

use crate::engine::Ctx;

/// What the UI asks for.
#[derive(Debug)]
pub enum RoomSettingsRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum RoomSettingsUpdate {}

pub(crate) struct RoomSettings {
    _ctx: Arc<Ctx>,
    _client: Client,
}

impl RoomSettings {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        Self { _ctx: ctx, _client: client }
    }

    pub fn handle(&mut self, request: RoomSettingsRequest) {
        match request {}
    }
}
