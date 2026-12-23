//! Message search: this room's panel and everywhere.

use ferrune_core::SearchUpdate;
use rune::{El, Tx};

use crate::{
    app::{RoomView, Session, State},
    theme::Theme,
};

#[derive(Default)]
pub struct SearchState {}

pub fn apply(_s: &mut State, update: SearchUpdate, _tx: &mut Tx) {
    match update {}
}

/// The room header's search button.
pub fn header_button(_t: &Theme, _view: &RoomView) -> Option<El> {
    None
}

/// The search panel beside the room.
pub fn panel(_s: &State, _session: &Session, _t: &Theme) -> El {
    rune::col()
}

/// The feature's dialogs and menus, above the window.
pub fn layer(_s: &State, _session: &Session, _t: &Theme, _layer: &mut Vec<El>) {}
