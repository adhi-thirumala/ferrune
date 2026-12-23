//! The room settings dialog, for rooms and spaces alike.

use std::sync::Arc;

use ferrune_core::RoomSettingsUpdate;
use rune::{El, Tx};

use crate::{
    app::{Session, State},
    theme::Theme,
};

#[derive(Default)]
pub struct RoomSettingsState {}

pub fn apply(_s: &mut State, update: RoomSettingsUpdate, _tx: &mut Tx) {
    match update {}
}

/// Opens the settings of `room`, a joined room or space, open or not.
pub fn open(s: &mut State, _room: Arc<str>) {
    super::room_info::show(s, super::room_info::Panel::Settings);
}

/// The feature's dialogs and menus, above the window.
pub fn layer(_s: &State, _session: &Session, _t: &Theme, _layer: &mut Vec<El>) {}
