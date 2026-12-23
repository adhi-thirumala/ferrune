//! Audio and voice message playback in the timeline, and video playback in the viewer.

use ferrune_core::vm::{EventRow, Media};
use rune::El;

use crate::{
    app::{RoomView, State},
    theme::Theme,
};

#[derive(Default)]
pub struct PlayerState {}

/// An audio file or voice message in the timeline.
pub fn audio(_s: &State, t: &Theme, _view: &RoomView, _event: &EventRow, media: &Media) -> El {
    super::message::file(t, media)
}
