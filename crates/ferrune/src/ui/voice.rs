//! Recording voice messages in the composer.

use rune::El;

use crate::{app::RoomView, theme::Theme};

#[derive(Default)]
pub struct VoiceState {}

/// The composer's record button; `None` hides it.
pub fn button(_t: &Theme, _view: &RoomView) -> Option<El> {
    None
}
