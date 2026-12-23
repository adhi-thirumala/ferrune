//! The "More" menu of a message: forward, copy link, view source, report.

use ferrune_core::{ActionUpdate, vm::EventRow};
use rune::{El, Tx};

use crate::{
    app::{RoomView, Session, State},
    theme::Theme,
};

#[derive(Default)]
pub struct MenuState {}

pub fn apply(_s: &mut State, update: ActionUpdate, _tx: &mut Tx) {
    match update {}
}

/// The action bar's "More" button.
pub fn button(_t: &Theme, _view: &RoomView, _event: &EventRow) -> Option<El> {
    None
}

/// The feature's dialogs and menus, above the window.
pub fn layer(_s: &State, _session: &Session, _t: &Theme, _layer: &mut Vec<El>) {}
