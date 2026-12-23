//! Link previews under messages.

use ferrune_core::{PreviewUpdate, vm::EventRow};
use rune::{El, Tx};

use crate::{
    app::{RoomView, State},
    theme::Theme,
};

#[derive(Default)]
pub struct PreviewState {}

pub fn apply(_s: &mut State, update: PreviewUpdate, _tx: &mut Tx) {
    match update {}
}

/// The previews of the links in a message, below its text.
pub fn below(_s: &State, _t: &Theme, _view: &RoomView, _event: &EventRow) -> Option<El> {
    None
}
