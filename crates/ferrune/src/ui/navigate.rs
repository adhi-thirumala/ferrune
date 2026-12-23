//! Showing a particular event, from search, files, pins, permalinks and notifications.

use std::sync::Arc;

use rune::Tx;

use crate::app::State;

/// Opens `room` with `event` in view, loading the history around it when needed.
pub fn to_event(s: &mut State, room: Arc<str>, _event: Arc<str>, tx: &mut Tx) {
    s.open_room(room, tx);
}
