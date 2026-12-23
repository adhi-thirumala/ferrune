//! Asking to join a room, and the banner answering those who ask.

use ferrune_core::KnockUpdate;
use rune::{El, Tx};

use crate::{
    app::{RoomView, Session, State},
    theme::Theme,
};

#[derive(Default)]
pub struct KnockState {}

pub fn apply(_s: &mut State, update: KnockUpdate, _tx: &mut Tx) {
    match update {}
}

/// The banner above the timeline listing people asking to join.
pub fn banner(_s: &State, _session: &Session, _t: &Theme, _view: &RoomView) -> Option<El> {
    None
}

/// The feature's dialogs and menus, above the window.
pub fn layer(_s: &State, _session: &Session, _t: &Theme, _layer: &mut Vec<El>) {}
