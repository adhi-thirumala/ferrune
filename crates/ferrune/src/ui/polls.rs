//! Polls: the timeline card and the create poll dialog.

use std::sync::Arc;

use ferrune_core::vm::EventRow;
use rune::{El, col, text};

use crate::{
    app::{RoomView, Session, State},
    theme::{Theme, font},
};

#[derive(Default)]
pub struct PollState {}

/// The composer's poll button; `None` hides it.
pub fn button(_t: &Theme, _view: &RoomView) -> Option<El> {
    None
}

/// The poll in the timeline.
pub fn content(_s: &State, t: &Theme, _view: &RoomView, _event: &EventRow, question: &Arc<str>, answers: &[Arc<str>]) -> El {
    col()
        .gap(6.0)
        .padding(12.0)
        .radius(12.0)
        .border(1.0, t.separator)
        .max_w(480.0)
        .child(text(question.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).wrap())
        .children(answers.iter().map(|a| text(format!("○  {a}")).font(font::BODY_MD).color(t.text_primary).wrap()))
}

/// The feature's dialogs and menus, above the window.
pub fn layer(_s: &State, _session: &Session, _t: &Theme, _layer: &mut Vec<El>) {}
