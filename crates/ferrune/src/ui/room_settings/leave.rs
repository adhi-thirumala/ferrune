//! Ending a room for the user: leaving it, forgetting it, and deleting it for everyone.

use std::sync::Arc;

use ferrune_core::{DeleteCheck, DeleteStep, LeaveCheck, LeftRoom, Rejoin, RoomSettingsRequest, RoomSettingsUpdate};
use ferrune_l10n::{tr, trn};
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
                    s.toast(tr!("Couldn't leave the room: {error}", error = err), true);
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
                    Some(check) => s.toast(tr!("Deleted {name}", name = check.name), false),
                    None => s.toast(tr!("The room was deleted"), false),
                }
            }
            Err(err) => match state.delete.as_mut().filter(|dialog| dialog.room == room) {
                Some(dialog) => dialog.stage = DeleteStage::Failed(err),
                None => s.toast(tr!("Couldn't finish deleting the room: {error}. Open its settings to try again.", error = err), true),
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
        let body = col().gap(16.0).child(form_heading(t, tr!("Leave this room?"), tr!("Checking who else is here…")));
        return form_dialog(t, "room-leave", 480.0, body, Some(close_leave), layer);
    };
    let rejoin = match check.rejoin {
        _ if check.alone => None,
        Rejoin::Freely => None,
        Rejoin::Ask => Some(tr!("This room is not public. You will have to ask to join it again.")),
        Rejoin::Invite => Some(tr!("This room is not public. You will not be able to rejoin without an invite.")),
    };
    let alone = match check.rejoin {
        Rejoin::Freely => tr!("You're the only person here. Nobody will look after the room once you leave."),
        _ => tr!("You're the only person here. If you leave, no one will be able to join in the future, including you."),
    };
    let last_admin = tr!("You're the only administrator of this room. If you leave, nobody else will be able to change its settings or to take other important actions.");
    let warnings = check.alone.then_some(alone).into_iter().chain(rejoin).chain(check.last_admin.then_some(last_admin));

    let submit = if dialog.busy {
        button_disabled(t, "room-leave-submit", tr!("Leaving…"), true)
    } else {
        button(t, "room-leave-submit", tr!("Leave room"), Kind::Destructive, true).on_press(submit_leave)
    };
    let body = col()
        .gap(16.0)
        .child(form_heading(t, &tr!("Leave {name}?", name = check.name), tr!("Are you sure you want to leave the room?")))
        .children(warnings.map(|body| warning(t, body)))
        .child(
            field(t, "room-leave-reason", &dialog.reason, tr!("Reason (optional)"), font::BODY_MD)
                .on_edit_opt(|s: &mut State| state_mut(s)?.leave.as_mut().map(|dialog| &mut dialog.reason)),
        )
        .child(toggle(
            t,
            "room-leave-forget",
            tr!("Also forget this room"),
            Some(tr!("Its messages are removed from this device and your account.")),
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
        let body = col().gap(16.0).child(form_heading(t, tr!("Delete this room?"), tr!("Checking who is here…")));
        return form_dialog(t, "room-delete", 520.0, body, Some(close_delete), layer);
    };
    let is_space = check.is_space;
    let delete_label = if is_space { tr!("Delete space") } else { tr!("Delete room") };
    let body = match &dialog.stage {
        DeleteStage::Explain => explain(t, dialog, check),
        DeleteStage::Confirm(typed) => {
            let submit = if names(typed, check) {
                button(t, "room-delete-submit", delete_label, Kind::Destructive, true).on_press(submit_delete)
            } else {
                button_disabled(t, "room-delete-submit", delete_label, true)
            };
            col()
                .gap(16.0)
                .child(form_heading(t, &tr!("Delete {name} for good?", name = check.name), tr!("This can't be undone. Type the name to confirm:")))
                .child(text(check.name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).wrap())
                .child(
                    field(t, "room-delete-name", typed, tr!("Name"), font::BODY_MD)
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
                DeleteStep::Closing => (if is_space { tr!("Closing the space…") } else { tr!("Closing the room…") }.to_owned(), None),
                DeleteStep::Removing { done, total } => (
                    trn!("Removing people: {done} of {n}", "Removing people: {done} of {n}", total, done),
                    Some(done as f32 / total as f32),
                ),
                DeleteStep::Erasing => (tr!("Erasing it from the server…").to_owned(), None),
                DeleteStep::Leaving => (if is_space { tr!("Leaving the space…") } else { tr!("Leaving the room…") }.to_owned(), None),
            };
            col()
                .gap(16.0)
                .child(form_heading(t, &tr!("Deleting {name}", name = check.name), tr!("You can hide this; deleting goes on while Ferrune is running.")))
                .child(Progress::new(value).label(label).color(t.bg_accent).build(&t.kit()))
                .child(row().justify_end().child(button(t, "room-delete-hide", tr!("Hide"), Kind::Secondary, true).on_press(close_delete)))
        }
        DeleteStage::Failed(err) => col()
            .gap(16.0)
            .child(form_heading(t, &tr!("Couldn't finish deleting {name}", name = check.name), tr!("What was done so far stays done. Trying again does the rest.")))
            .child(warning(t, err).role("alert"))
            .child(form_buttons(t, close_delete, button(t, "room-delete-retry", tr!("Try again"), Kind::Destructive, true).on_press(submit_delete))),
    };
    form_dialog(t, "room-delete", 520.0, body, Some(close_delete), layer);
}

fn explain(t: &Theme, dialog: &DeleteDialog, check: &DeleteCheck) -> El {
    let people = match check.others {
        0 => tr!("Nobody else is in it.").to_owned(),
        n => trn!("The other person in it is removed.", "All {n} other people in it are removed.", n),
    };
    let steps = [
        people,
        tr!("It becomes invite only, and its addresses and its place in the public directory go away.").to_owned(),
        if check.server {
            tr!("As an administrator of your server, you erase it there with all its messages.").to_owned()
        } else {
            tr!("You leave and forget it. Copies of its messages may remain on the servers and devices of people who were in it.").to_owned()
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
        Some(if check.is_space {
            tr!("Your role doesn't let you remove people and change who can join, so you can't delete this space.").to_owned()
        } else {
            tr!("Your role doesn't let you remove people and change who can join, so you can't delete this room.").to_owned()
        })
    } else {
        let names = match &*check.blockers {
            [one] => one.to_string(),
            [one, two] => tr!("{one} and {two}", one = one.as_ref(), two = two.as_ref()),
            [one, rest @ ..] => trn!("{one} and {n} other", "{one} and {n} others", rest.len(), one = one.as_ref()),
            [] => String::new(),
        };
        Some(tr!("You can't remove people whose role is as high as yours: {names}. Ask them to leave or to give up their role first.", names))
    };
    let next = if problem.is_none() {
        button(t, "room-delete-next", tr!("Continue"), Kind::Destructive, true).on_press(|s: &mut State, tx: &mut Tx| {
            set_stage(s, DeleteStage::Confirm(TextEdit::default()));
            tx.focus("room-delete-name", false);
        })
    } else {
        button_disabled(t, "room-delete-next", tr!("Continue"), true)
    };
    col()
        .gap(16.0)
        .child(form_heading(
            t,
            &tr!("Delete {name}?", name = check.name),
            if check.is_space {
                tr!("Matrix has no delete button for a space, so Ferrune takes it apart:")
            } else {
                tr!("Matrix has no delete button for a room, so Ferrune takes it apart:")
            },
        ))
        .child(col().gap(8.0).children(steps.iter().map(point)))
        .children(problem.as_deref().map(|problem| warning(t, problem).role("alert")))
        .children(problem.is_none().then(|| {
            field(t, "room-delete-reason", &dialog.reason, tr!("Reason shown to the people removed (optional)"), font::BODY_MD)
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
    let mut list = col().key("left-rooms").role("list").label(tr!("Rooms you've left")).w_full().max_h(400.0).gap(4.0).scroll(ScrollSpec::default());
    list = match rooms {
        None => list.child(description(t, tr!("Loading rooms…"))),
        Some([]) => list.child(note(t, tr!("There are no rooms you've left."))),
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
                        .children(room.banned.then(|| text(tr!("You were banned")).font(font::BODY_SM).color(t.text_secondary))),
                );
            if !room.is_space {
                line = line.child(button(t, &format!("left-room-view-{}", room.id), tr!("View"), Kind::Tertiary, false).on_press(move |s: &mut State, tx: &mut Tx| {
                    close_left(s);
                    s.open_room(view.clone(), tx);
                }));
            }
            line.child(
                button(t, &format!("left-room-forget-{}", room.id), tr!("Forget"), Kind::Secondary, false).on_press(move |s: &mut State| forget(s, forgotten.clone())),
            )
        })),
    };
    let body = col()
        .gap(16.0)
        .child(form_heading(t, tr!("Rooms you've left"), tr!("Forgetting a room removes its messages from this device and your account.")))
        .child(list)
        .child(row().justify_end().child(button(t, "left-rooms-close", tr!("Close"), Kind::Secondary, true).on_press(close_left)));
    form_dialog(t, "left-rooms-dialog", 520.0, body, Some(close_left), layer);
}
