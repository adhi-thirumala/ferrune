//! The sticker picker.

use ferrune_core::StickerUpdate;
use rune::{El, Tx};

use crate::{
    app::{RoomView, Session, State},
    theme::Theme,
};

#[derive(Default)]
pub struct StickerState {}

pub fn apply(_s: &mut State, update: StickerUpdate, _tx: &mut Tx) {
    match update {}
}

/// The composer's sticker button; `None` hides it.
pub fn button(_t: &Theme, _view: &RoomView) -> Option<El> {
    None
}

/// The feature's dialogs and menus, above the window.
pub fn layer(_s: &State, _session: &Session, _t: &Theme, _layer: &mut Vec<El>) {}
