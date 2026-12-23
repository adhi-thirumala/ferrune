//! Shared places: the timeline's map card and the share location dialog.

use ferrune_core::{LocationUpdate, vm::EventRow};
use rune::{El, Tx};

use crate::{
    app::{RoomView, Session, State},
    icons,
    theme::Theme,
};

#[derive(Default)]
pub struct LocationState {}

pub fn apply(_s: &mut State, update: LocationUpdate, _tx: &mut Tx) {
    match update {}
}

/// The composer's location button; `None` hides it.
pub fn button(_t: &Theme, _view: &RoomView) -> Option<El> {
    None
}

/// A shared place in the timeline.
pub fn content(_s: &State, t: &Theme, _view: &RoomView, _event: &EventRow, body: &str) -> El {
    super::message::muted_line(t, &icons::PIN, body)
}

/// The feature's dialogs and menus, above the window.
pub fn layer(_s: &State, _session: &Session, _t: &Theme, _layer: &mut Vec<El>) {}
