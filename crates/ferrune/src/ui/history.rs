//! The room's files panel and the export chat dialog.

use ferrune_core::HistoryUpdate;
use rune::{El, Tx};

use crate::{
    app::{Session, State},
    theme::Theme,
};

#[derive(Default)]
pub struct HistoryState {}

pub fn apply(_s: &mut State, update: HistoryUpdate, _tx: &mut Tx) {
    match update {}
}

/// The files panel beside the room.
pub fn panel(_s: &State, _session: &Session, _t: &Theme) -> El {
    rune::col()
}

/// Opens the export dialog for the open room.
pub fn open_export(_s: &mut State) {}

/// The feature's dialogs and menus, above the window.
pub fn layer(_s: &State, _session: &Session, _t: &Theme, _layer: &mut Vec<El>) {}
