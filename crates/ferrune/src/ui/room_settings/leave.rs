//! Ending a room for the user: leaving it, forgetting it, and deleting it for everyone.

use std::sync::Arc;

use ferrune_core::{DeleteCheck, DeleteStep, LeaveCheck, LeftRoom, Rejoin, RoomSettingsRequest, RoomSettingsUpdate};
use rune::{El, ScrollSpec, TextEdit, Tx, col, row, text};
use rune_kit::Progress;

use super::{dismiss, form_buttons, form_dialog, note, send, state_mut, warning};
use crate::{
    app::State,
    theme::{Theme, font},
    ui::{
        settings::{description, form_heading, toggle},
        spaces,
        widgets::{Kind, avatar, button, button_disabled, field},
    },
};

pub struct LeaveDialog {
    pub room: Arc<str>,
    /// `None` until the engine looked at who else is there.
    pub check: Option<LeaveCheck>,
    pub reason: TextEdit,
    pub forget: bool,
    pub busy: bool,
}

pub struct DeleteDialog {
    pub room: Arc<str>,
    pub check: Option<DeleteCheck>,
    pub reason: TextEdit,
    pub stage: DeleteStage,
}

/// How far the user is through deleting a room.
#[expect(clippy::large_enum_variant, reason = "at most one deletion is shown at a time")]
pub enum DeleteStage {
    /// Reading what it does.
    Explain,
    /// Typing the room's name to show they mean this one.
    Confirm(TextEdit),
    Running(DeleteStep),
    /// It stopped partway; trying again does the rest.
    Failed(String),
}

/// Asks how to leave: a space offers its rooms along with it.
pub fn leave_room_or_space(s: &mut State, id: Arc<str>, name: Arc<str>, is_space: bool) {
    if is_space {
        spaces::open_leave(s, id, name);
    } else {
        open_leave(s, id);
    }
}

/// Asks whether to leave `room`, which isn't a space.
pub fn open_leave(s: &mut State, room: Arc<str>) {
    let Some(state) = state_mut(s) else { return };
    state.leave = Some(LeaveDialog { room: room.clone(), check: None, reason: TextEdit::default(), forget: false, busy: false });
    send(s, RoomSettingsRequest::CheckLeave(room));
}

/// Leaves `room`, or declines the invite to it, without asking.
pub fn leave_now(s: &mut State, room: Arc<str>) {
    send(s, RoomSettingsRequest::Leave { room, reason: None, forget: false });
}

/// Asks whether to delete `room`.
pub fn open_delete(s: &mut State, room: Arc<str>) {
    let Some(state) = state_mut(s) else { return };
    // One that is still being deleted is shown again instead.
    if !state.delete.as_ref().is_some_and(|dialog| dialog.room == room) {
        state.delete = Some(DeleteDialog { room: room.clone(), check: None, reason: TextEdit::default(), stage: DeleteStage::Explain });
    }
    send(s, RoomSettingsRequest::CheckDelete(room));
}

/// Lists the rooms the user left.
pub fn open_left(s: &mut State) {
    if let Some(state) = state_mut(s) {
        state.left = Some(None);
        send(s, RoomSettingsRequest::LoadLeft);
    }
}

pub(super) fn forget(s: &mut State, room: Arc<str>) {
    dismiss(s, &room);
    send(s, RoomSettingsRequest::Forget(room));
}

fn reason(edit: &TextEdit) -> Option<String> {
    Some(edit.text.trim().to_owned()).filter(|reason| !reason.is_empty())
}

pub(super) fn apply(s: &mut State, update: RoomSettingsUpdate) {
    let Some(state) = state_mut(s) else { return };
    match update {
        RoomSettingsUpdate::Leaving(check) => {
            if let Some(dialog) = state.leave.as_mut().filter(|dialog| dialog.room == check.room) {
                dialog.check = Some(check);
            }
        }
        RoomSettingsUpdate::Left { room, result } => {
            let dialog = state.leave.take_if(|dialog| dialog.room == room);
            match result {
                Ok(()) => dismiss(s, &room),
                Err(err) => {
                    state.leave = dialog.map(|dialog| LeaveDialog { busy: false, ..dialog });
                    s.toast(format!("Couldn't leave the room: {err}"), true);
                }
            }
        }
        RoomSettingsUpdate::Deleting(check) => {
            if let Some(dialog) = state.delete.as_mut().filter(|dialog| dialog.room == check.room) {
                dialog.check = Some(check);
            }
        }
        RoomSettingsUpdate::DeleteStep { room, step } => {
            if let Some(dialog) = state.delete.as_mut().filter(|dialog| dialog.room == room) {
                dialog.stage = DeleteStage::Running(step);
            }
        }
        RoomSettingsUpdate::Deleted { room, result } => match result {
            Ok(()) => {
                let dialog = state.delete.take_if(|dialog| dialog.room == room);
                dismiss(s, &room);
                match dialog.and_then(|dialog| dialog.check) {
                    Some(check) => s.toast(format!("Deleted {}", check.name), false),
                    None => s.toast("The room was deleted", false),
                }
            }
            Err(err) => match state.delete.as_mut().filter(|dialog| dialog.room == room) {
                Some(dialog) => dialog.stage = DeleteStage::Failed(err),
                None => s.toast(format!("Couldn't finish deleting the room: {err}. Open its settings to try again."), true),
            },
        },
        RoomSettingsUpdate::LeftRooms(rooms) => {
            if let Some(left) = &mut state.left {
                *left = Some(rooms);
            }
        }
        _ => {}
    }
}

fn close_leave(s: &mut State) {
    if let Some(state) = state_mut(s) {
        state.leave = None;
    }
}

pub(super) fn leave_dialog(t: &Theme, dialog: &LeaveDialog, layer: &mut Vec<El>) {
    let Some(check) = &dialog.check else {
        let body = col().gap(16.0).child(form_heading(t, "Leave this room?", "Checking who else is here…"));
        return form_dialog(t, "room-leave", 480.0, body, Some(close_leave), layer);
    };
    let rejoin = match check.rejoin {
        _ if check.alone => None,
        Rejoin::Freely => None,
        Rejoin::Ask => Some("This room is not public. You will have to ask to join it again."),
        Rejoin::Invite => Some("This room is not public. You will not be able to rejoin without an invite."),
    };
    let alone = match check.rejoin {
        Rejoin::Freely => "You're the only person here. Nobody will look after the room once you leave.",
        _ => "You're the only person here. If you leave, no one will be able to join in the future, including you.",
    };
    let last_admin = "You're the only administrator of this room. If you leave, nobody else will be able to change its settings or to take other important actions.";
    let warnings = check.alone.then_some(alone).into_iter().chain(rejoin).chain(check.last_admin.then_some(last_admin));

    let submit = if dialog.busy {
        button_disabled(t, "room-leave-submit", "Leaving…", true)
    } else {
        button(t, "room-leave-submit", "Leave room", Kind::Destructive, true).on_press(submit_leave)
    };
    let body = col()
        .gap(16.0)
        .child(form_heading(t, &format!("Leave {}?", check.name), "Are you sure you want to leave the room?"))
        .children(warnings.map(|body| warning(t, body)))
        .child(
            field(t, "room-leave-reason", &dialog.reason, "Reason (optional)", font::BODY_MD)
                .on_edit_opt(|s: &mut State| state_mut(s)?.leave.as_mut().map(|dialog| &mut dialog.reason)),
        )
        .child(toggle(
            t,
            "room-leave-forget",
            "Also forget this room",
            Some("Its messages are removed from this device and your account."),
            dialog.forget,
            !dialog.busy,
            |s, on, _| {
                if let Some(dialog) = state_mut(s).and_then(|state| state.leave.as_mut()) {
                    dialog.forget = on;
                }
            },
        ))
        .child(form_buttons(t, close_leave, submit));
    form_dialog(t, "room-leave", 480.0, body, Some(close_leave), layer);
}

fn submit_leave(s: &mut State) {
    let Some(dialog) = state_mut(s).and_then(|state| state.leave.as_mut()).filter(|dialog| !dialog.busy) else { return };
    dialog.busy = true;
    let request = RoomSettingsRequest::Leave { room: dialog.room.clone(), reason: reason(&dialog.reason), forget: dialog.forget };
    send(s, request);
}

/// Hides the dialog. A deletion that is running goes on and reports its end.
fn close_delete(s: &mut State) {
    if let Some(state) = state_mut(s) {
        state.delete = None;
    }
}

fn set_stage(s: &mut State, stage: DeleteStage) {
    if let Some(dialog) = state_mut(s).and_then(|state| state.delete.as_mut()) {
        dialog.stage = stage;
    }
}

fn submit_delete(s: &mut State) {
    let Some(dialog) = state_mut(s).and_then(|state| state.delete.as_mut()) else { return };
    if matches!(dialog.stage, DeleteStage::Running(_)) {
        return;
    }
    dialog.stage = DeleteStage::Running(DeleteStep::Closing);
    let request = RoomSettingsRequest::Delete { room: dialog.room.clone(), reason: reason(&dialog.reason) };
    send(s, request);
}

/// Whether what the user typed names the room.
fn names(typed: &TextEdit, check: &DeleteCheck) -> bool {
    typed.text.trim() == check.name.trim()
}

pub(super) fn delete_dialog(t: &Theme, dialog: &DeleteDialog, layer: &mut Vec<El>) {
    let Some(check) = &dialog.check else {
        let body = col().gap(16.0).child(form_heading(t, "Delete this room?", "Checking who is here…"));
        return form_dialog(t, "room-delete", 520.0, body, Some(close_delete), layer);
    };
    let what = if check.is_space { "space" } else { "room" };
    let body = match &dialog.stage {
        DeleteStage::Explain => explain(t, dialog, check, what),
        DeleteStage::Confirm(typed) => {
            let submit = if names(typed, check) {
                button(t, "room-delete-submit", &format!("Delete {what}"), Kind::Destructive, true).on_press(submit_delete)
            } else {
                button_disabled(t, "room-delete-submit", &format!("Delete {what}"), true)
            };
            col()
                .gap(16.0)
                .child(form_heading(t, &format!("Delete {} for good?", check.name), "This can't be undone. Type the name to confirm:"))
                .child(text(check.name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).wrap())
                .child(
                    field(t, "room-delete-name", typed, "Name", font::BODY_MD)
                        .autofocus()
                        .on_edit_opt(|s: &mut State| match &mut state_mut(s)?.delete.as_mut()?.stage {
                            DeleteStage::Confirm(typed) => Some(typed),
                            _ => None,
                        })
                        .on_submit(|s: &mut State, _: &mut Tx| {
                            let ready = state_mut(s).and_then(|state| state.delete.as_ref()).is_some_and(|dialog| {
                                matches!((&dialog.stage, &dialog.check), (DeleteStage::Confirm(typed), Some(check)) if names(typed, check))
                            });
                            if ready {
                                submit_delete(s);
                            }
                        }),
                )
                .child(form_buttons(t, close_delete, submit))
        }
        DeleteStage::Running(step) => {
            let (label, value) = match *step {
                DeleteStep::Closing => (format!("Closing the {what}…"), None),
                DeleteStep::Removing { done, total } => (format!("Removing people: {done} of {total}"), Some(done as f32 / total as f32)),
                DeleteStep::Erasing => ("Erasing it from the server…".to_owned(), None),
                DeleteStep::Leaving => (format!("Leaving the {what}…"), None),
            };
            col()
                .gap(16.0)
                .child(form_heading(t, &format!("Deleting {}", check.name), "You can hide this; deleting goes on while Ferrune is running."))
                .child(Progress::new(value).label(label).color(t.bg_accent).build(&t.kit()))
                .child(row().justify_end().child(button(t, "room-delete-hide", "Hide", Kind::Secondary, true).on_press(close_delete)))
        }
        DeleteStage::Failed(err) => col()
            .gap(16.0)
            .child(form_heading(t, &format!("Couldn't finish deleting {}", check.name), "What was done so far stays done. Trying again does the rest."))
            .child(warning(t, err).role("alert"))
            .child(form_buttons(t, close_delete, button(t, "room-delete-retry", "Try again", Kind::Destructive, true).on_press(submit_delete))),
    };
    form_dialog(t, "room-delete", 520.0, body, Some(close_delete), layer);
}

fn explain(t: &Theme, dialog: &DeleteDialog, check: &DeleteCheck, what: &str) -> El {
    let people = match check.others {
        0 => "Nobody else is in it.".to_owned(),
        1 => "The other person in it is removed.".to_owned(),
        n => format!("All {n} other people in it are removed."),
    };
    let steps = [
        people,
        "It becomes invite only, and its addresses and its place in the public directory go away.".to_owned(),
        if check.server {
            "As an administrator of your server, you erase it there with all its messages.".to_owned()
        } else {
            "You leave and forget it. Copies of its messages may remain on the servers and devices of people who were in it.".to_owned()
        },
    ];
    let point = |body: &String| {
        row()
            .w_full()
            .gap(8.0)
            .child(text("•").font(font::BODY_MD).color(t.text_secondary))
            .child(text(body.as_str()).font(font::BODY_MD).color(t.text_primary).wrap().grow(1.0).shrink())
    };
    let problem = if check.possible() {
        None
    } else if !check.allowed {
        Some(format!("Your role doesn't let you remove people and change who can join, so you can't delete this {what}."))
    } else {
        let names = match &*check.blockers {
            [one] => one.to_string(),
            [one, two] => format!("{one} and {two}"),
            [one, rest @ ..] => format!("{one} and {} others", rest.len()),
            [] => String::new(),
        };
        Some(format!("You can't remove people whose role is as high as yours: {names}. Ask them to leave or to give up their role first."))
    };
    let next = if problem.is_none() {
        button(t, "room-delete-next", "Continue", Kind::Destructive, true).on_press(|s: &mut State, tx: &mut Tx| {
            set_stage(s, DeleteStage::Confirm(TextEdit::default()));
            tx.focus("room-delete-name", false);
        })
    } else {
        button_disabled(t, "room-delete-next", "Continue", true)
    };
    col()
        .gap(16.0)
        .child(form_heading(t, &format!("Delete {}?", check.name), &format!("Matrix has no delete button for a {what}, so Ferrune takes it apart:")))
        .child(col().gap(8.0).children(steps.iter().map(point)))
        .children(problem.as_deref().map(|problem| warning(t, problem).role("alert")))
        .children(problem.is_none().then(|| {
            field(t, "room-delete-reason", &dialog.reason, "Reason shown to the people removed (optional)", font::BODY_MD)
                .on_edit_opt(|s: &mut State| state_mut(s)?.delete.as_mut().map(|dialog| &mut dialog.reason))
        }))
        .child(form_buttons(t, close_delete, next))
}

fn close_left(s: &mut State) {
    if let Some(state) = state_mut(s) {
        state.left = None;
    }
}

/// Rooms the user left, to look at once more or forget.
pub(super) fn left_dialog(s: &State, t: &Theme, rooms: Option<&[LeftRoom]>, layer: &mut Vec<El>) {
    let mut list = col().key("left-rooms").role("list").label("Rooms you've left").w_full().max_h(400.0).gap(4.0).scroll(ScrollSpec::default());
    list = match rooms {
        None => list.child(description(t, "Loading rooms…")),
        Some([]) => list.child(note(t, "There are no rooms you've left.")),
        Some(rooms) => list.children(rooms.iter().map(|room| {
            let (view, forgotten) = (room.id.clone(), room.id.clone());
            let mut line = row()
                .key(format!("left-room-{}", room.id))
                .role("listitem")
                .label(room.name.as_ref())
                .w_full()
                .py(6.0)
                .gap(12.0)
                .center_y()
                .child(avatar(s, t, &room.id, &room.name, room.avatar.as_ref(), 32.0))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .child(text(room.name.as_ref()).font(font::BODY_MD_MEDIUM).color(t.text_primary).truncate())
                        .children(room.banned.then(|| text("You were banned").font(font::BODY_SM).color(t.text_secondary))),
                );
            if !room.is_space {
                line = line.child(button(t, &format!("left-room-view-{}", room.id), "View", Kind::Tertiary, false).on_press(move |s: &mut State, tx: &mut Tx| {
                    close_left(s);
                    s.open_room(view.clone(), tx);
                }));
            }
            line.child(
                button(t, &format!("left-room-forget-{}", room.id), "Forget", Kind::Secondary, false).on_press(move |s: &mut State| forget(s, forgotten.clone())),
            )
        })),
    };
    let body = col()
        .gap(16.0)
        .child(form_heading(t, "Rooms you've left", "Forgetting a room removes its messages from this device and your account."))
        .child(list)
        .child(row().justify_end().child(button(t, "left-rooms-close", "Close", Kind::Secondary, true).on_press(close_left)));
    form_dialog(t, "left-rooms-dialog", 520.0, body, Some(close_left), layer);
}
