//! Polls: the timeline card, the create/edit dialog and the end-poll confirmation.

use std::sync::Arc;

use ferrune_core::{
    Command, PollAnswerInput, PollRequest,
    vm::{Content, EventRow, ItemKey, Poll, TimelineRow},
};
use ferrune_l10n::{Msg, msg, tr, trn};
use rune::{Color, Cursor, El, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::Dialog;

use crate::{
    app::{RoomView, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        composer,
        widgets::{Kind, button as compound_button, button_disabled, field, icon_button},
    },
};

#[derive(Default)]
pub struct PollState {
    /// The create or edit poll dialog.
    pub dialog: Option<PollDialog>,
    /// The poll whose end is being confirmed.
    pub confirm_end: Option<EndConfirm>,
}

/// The dialog that creates a poll or edits one that has no votes yet.
pub struct PollDialog {
    /// The room or thread view whose timeline the poll belongs to.
    pub view: Arc<str>,
    /// The poll being edited; `None` when creating one.
    pub editing: Option<ItemKey>,
    pub question: TextEdit,
    pub answers: Vec<AnswerField>,
    pub disclosed: bool,
    pub max_selections: u32,
    pub error: Option<Msg>,
}

/// One option row of the poll dialog.
pub struct AnswerField {
    /// The answer's existing ID when editing; `None` for a new one.
    pub id: Option<Arc<str>>,
    pub edit: TextEdit,
}

/// Confirmation before ending a poll, named by its view and poll start event ID.
pub struct EndConfirm {
    pub view: Arc<str>,
    pub event: Arc<str>,
}

fn polls_mut(s: &mut State) -> Option<&mut PollState> {
    Some(&mut s.session_mut()?.features.polls)
}

/// The composer's poll button.
pub fn button(t: &Theme, view: &RoomView) -> Option<El> {
    let view_id = view.id.clone();
    let key = if view.is_thread { "thread-poll-button" } else { "poll-button" };
    Some(
        icon_button(t, key, &icons::POLLS, tr!("Create poll"), 32.0)
            .on_press(move |s: &mut State| open_create(s, view_id.clone())),
    )
}

/// Opens the create dialog for `view`, the open room or its open thread.
pub fn open_create(s: &mut State, view: Arc<str>) {
    let Some(polls) = polls_mut(s) else { return };
    polls.confirm_end = None;
    polls.dialog = Some(PollDialog {
        view,
        editing: None,
        question: TextEdit::default(),
        answers: vec![
            AnswerField { id: None, edit: TextEdit::default() },
            AnswerField { id: None, edit: TextEdit::default() },
        ],
        disclosed: true,
        max_selections: 1,
        error: None,
    });
}

/// Opens the edit dialog for a poll the user may still change.
pub fn edit(s: &mut State, view: &str, event: &EventRow) {
    let Content::Poll(poll) = &event.content else { return };
    if !poll.can_edit {
        return;
    }
    let Some(polls) = polls_mut(s) else { return };
    polls.confirm_end = None;
    polls.dialog = Some(PollDialog {
        view: Arc::from(view),
        editing: Some(event.item.clone()),
        question: TextEdit::new(poll.question.as_ref()),
        answers: poll
            .answers
            .iter()
            .map(|answer| AnswerField { id: Some(answer.id.clone()), edit: TextEdit::new(answer.text.as_ref()) })
            .collect(),
        disclosed: poll.disclosed,
        max_selections: poll.max_selections,
        error: None,
    });
}

/// Whether the card shows vote counts and progress bars.
pub fn results_visible(poll: &Poll) -> bool {
    poll.ended || (poll.disclosed && poll.total_votes > 0)
}

fn find_event<'a>(s: &'a State, view_id: &str, row_id: &str) -> Option<&'a EventRow> {
    let room = s.session()?.room.as_ref()?;
    let view = if *room.id == *view_id { room } else { room.right.thread.as_deref()? };
    view.items.iter().find_map(|row| match &**row {
        TimelineRow::Event(event) if event.id.as_ref() == row_id => Some(&**event),
        _ => None,
    })
}

/// The poll in the timeline.
pub fn content(_s: &State, t: &Theme, view: &RoomView, event: &EventRow, poll: &Poll) -> El {
    let show_results = results_visible(poll);
    let multi = poll.max_selections > 1;
    let event_id = event.event_id.clone();
    let view_id = view.id.clone();
    let mut card = col()
        .key(format!("{}-poll", event.id))
        .gap(6.0)
        .padding(12.0)
        .radius(12.0)
        .border(1.0, t.separator)
        .max_w(480.0)
        .child(text(poll.question.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).wrap());
    for answer in &poll.answers {
        let disabled = poll.ended || event_id.is_none();
        let indicator = if multi {
            el()
                .size(18.0, 18.0)
                .radius(4.0)
                .border(1.5, if answer.mine { t.bg_accent } else { t.border_interactive_primary })
                .fill(if answer.mine { t.bg_accent } else { Color::TRANSPARENT })
                .center()
                .child(if answer.mine { icon(&icons::CHECK, 14.0).color(t.icon_on_solid) } else { el() })
        } else {
            el()
                .size(18.0, 18.0)
                .radius(9.0)
                .border(1.5, if answer.mine { t.bg_accent } else { t.border_interactive_primary })
                .center()
                .child(
                    el()
                        .size(10.0, 10.0)
                        .radius(5.0)
                        .fill(if answer.mine { t.bg_accent } else { Color::TRANSPARENT }),
                )
        };
        let mut text_col = col()
            .grow(1.0)
            .shrink()
            .gap(4.0)
            .child(
                text(answer.text.as_ref())
                    .font(if answer.winner { font::BODY_MD_SEMI } else { font::BODY_MD })
                    .color(if answer.winner { t.text_accent } else { t.text_primary })
                    .wrap(),
            );
        if show_results {
            let frac = if poll.total_votes > 0 { answer.votes as f32 / poll.total_votes as f32 } else { 0.0 };
            let mut bar = row().h(4.0).radius(2.0).fill(t.bg_subtle_primary).w_full();
            if frac > 0.0 {
                let color = if answer.winner { t.bg_accent } else { t.bg_accent.mix(t.bg_canvas, 0.35) };
                bar = bar.child(el().h(4.0).radius(2.0).fill(color).grow(frac));
            }
            if frac < 1.0 {
                bar = bar.child(el().grow((1.0 - frac).max(0.001)));
            }
            text_col = text_col.child(bar);
        }
        let mut line = row()
            .key(format!("{}-poll-{}", event.id, answer.id))
            .role(if multi { "checkbox" } else { "radio" })
            .label(answer.text.as_ref())
            .checked(answer.mine)
            .aria_disabled(disabled)
            .focusable(!disabled)
            .cursor(if disabled { Cursor::Default } else { Cursor::Pointer })
            .gap(10.0)
            .px(8.0)
            .py(6.0)
            .radius(8.0)
            .center_y()
            .fill(if answer.mine { t.bg_accent_subtle } else { Color::TRANSPARENT })
            .hover_fill(if disabled { Color::TRANSPARENT } else { t.bg_tertiary_hovered })
            .child(indicator.a11y_hidden())
            .child(text_col);
        if show_results {
            line = line.child(
                text(answer.votes.to_string())
                    .font(font::BODY_SM_MEDIUM)
                    .color(if answer.winner { t.text_accent } else { t.text_secondary })
                    .help(trn!("{n} vote", "{n} votes", answer.votes)),
            );
        }
        if answer.winner {
            line = line.child(icon(&icons::CHECK_CIRCLE_SOLID, 18.0).color(t.icon_accent).a11y_hidden());
        }
        if !disabled && (multi || !answer.mine) {
            let next: Box<[Arc<str>]> = if multi {
                poll.answers
                    .iter()
                    .filter(|candidate| if candidate.id == answer.id { !candidate.mine } else { candidate.mine })
                    .map(|candidate| candidate.id.clone())
                    .collect()
            } else {
                Box::new([answer.id.clone()])
            };
            if let Some(event_id) = event_id.clone() {
                let view_id = view_id.clone();
                line = line.on_press(move |s: &mut State| {
                    s.send_in(&view_id, Command::Poll(PollRequest::Vote { event: event_id.clone(), answers: next.clone() }));
                });
            }
        }
        card = card.child(line);
    }
    let status = if poll.ended {
        trn!("Based on {n} vote", "Based on {n} votes", poll.total_votes)
    } else if poll.disclosed {
        trn!("{n} vote", "{n} votes", poll.total_votes)
    } else {
        tr!("Results will be visible when the poll is ended").to_owned()
    };
    let mut footer = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .pt(2.0)
        .child(text(status).font(font::BODY_SM).color(t.text_secondary).grow(1.0).shrink().wrap());
    if poll.can_edit {
        let view_id = view_id.clone();
        let row_id = event.id.clone();
        footer = footer.child(
            compound_button(t, &format!("{}-poll-edit", event.id), tr!("Edit poll"), Kind::Tertiary, false).on_press(
                move |s: &mut State, _: &mut Tx| {
                    let Some(event) = find_event(s, &view_id, &row_id).cloned() else { return };
                    edit(s, &view_id, &event);
                },
            ),
        );
    }
    if poll.can_end
        && let Some(event_id) = event.event_id.clone()
    {
        let view_id = view_id.clone();
        footer = footer.child(
            compound_button(t, &format!("{}-poll-end", event.id), tr!("End poll"), Kind::Tertiary, false).on_press(
                move |s: &mut State, _: &mut Tx| {
                    if let Some(polls) = polls_mut(s) {
                        polls.dialog = None;
                        polls.confirm_end = Some(EndConfirm { view: view_id.clone(), event: event_id.clone() });
                    }
                },
            ),
        );
    }
    card.child(footer)
}

/// The feature's dialogs and menus, above the window.
pub fn layer(_s: &State, session: &Session, t: &Theme, layer: &mut Vec<El>) {
    if let Some(dialog) = &session.features.polls.dialog {
        poll_dialog(t, dialog, layer);
    }
    if let Some(confirm) = &session.features.polls.confirm_end {
        end_confirm(t, confirm, layer);
    }
}

fn close_dialog(s: &mut State, tx: &mut Tx) {
    let Some(dialog) = polls_mut(s).and_then(|polls| polls.dialog.take()) else { return };
    // A poll is edited from its message, not from the composer.
    if dialog.editing.is_none() {
        composer::refocus(s, &dialog.view, tx);
    }
}

fn close_confirm(s: &mut State) {
    if let Some(polls) = polls_mut(s) {
        polls.confirm_end = None;
    }
}

fn poll_dialog(t: &Theme, poll: &PollDialog, layer: &mut Vec<El>) {
    let editing = poll.editing.is_some();
    let mut body = col()
        .gap(12.0)
        .child(
            col().gap(6.0).child(text(tr!("Question")).font(font::BODY_SM_MEDIUM).color(t.text_primary)).child(
                field(t, "poll-question", &poll.question, tr!("Ask a question"), font::BODY_MD)
                    .autofocus()
                    .on_edit_opt(|s: &mut State| Some(&mut polls_mut(s)?.dialog.as_mut()?.question)),
            ),
        )
        .child(text(tr!("Options")).font(font::BODY_SM_MEDIUM).color(t.text_primary));
    let mut options = col().gap(8.0);
    for (index, answer) in poll.answers.iter().enumerate() {
        let remove = if poll.answers.len() > 2 {
            icon_button(t, &format!("poll-option-remove-{index}"), &icons::CLOSE, tr!("Remove option"), 32.0).on_press(
                move |s: &mut State, _: &mut Tx| {
                    if let Some(dialog) = polls_mut(s).and_then(|polls| polls.dialog.as_mut())
                        && dialog.answers.len() > 2
                    {
                        dialog.answers.remove(index);
                    }
                },
            )
        } else {
            el().size(32.0, 32.0)
        };
        options = options.child(
            row()
                .key(format!("poll-option-{index}"))
                .gap(8.0)
                .center_y()
                .child(
                    field(t, &format!("poll-option-field-{index}"), &answer.edit, &tr!("Option {number}", number = index + 1), font::BODY_MD)
                        .on_edit_opt(move |s: &mut State| {
                            Some(&mut polls_mut(s)?.dialog.as_mut()?.answers.get_mut(index)?.edit)
                        }),
                )
                .child(remove),
        );
    }
    let add = if poll.answers.len() < 20 {
        compound_button(t, "poll-option-add", tr!("Add option"), Kind::Tertiary, false).on_press(|s: &mut State, _: &mut Tx| {
            if let Some(dialog) = polls_mut(s).and_then(|polls| polls.dialog.as_mut())
                && dialog.answers.len() < 20
            {
                dialog.answers.push(AnswerField { id: None, edit: TextEdit::default() });
            }
        })
    } else {
        button_disabled(t, "poll-option-add", tr!("Add option"), false)
    };
    body = body.child(options).child(row().child(add));

    let poll_type = |key: &'static str, label: &'static str, description: &'static str, value: bool| {
        let selected = poll.disclosed == value;
        row()
            .key(key)
            .role("radio")
            .label(label)
            .checked(selected)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .gap(10.0)
            .padding(8.0)
            .radius(8.0)
            .hover_fill(t.bg_tertiary_hovered)
            .child(
                el()
                    .size(18.0, 18.0)
                    .radius(9.0)
                    .border(1.5, if selected { t.bg_accent } else { t.border_interactive_primary })
                    .center()
                    .child(
                        el()
                            .size(10.0, 10.0)
                            .radius(5.0)
                            .fill(if selected { t.bg_accent } else { Color::TRANSPARENT }),
                    )
                    .a11y_hidden(),
            )
            .child(
                col()
                    .grow(1.0)
                    .gap(2.0)
                    .child(text(label).font(font::BODY_MD_MEDIUM).color(t.text_primary))
                    .child(text(description).font(font::BODY_SM).color(t.text_secondary).wrap()),
            )
            .on_press(move |s: &mut State, _: &mut Tx| {
                if let Some(dialog) = polls_mut(s).and_then(|polls| polls.dialog.as_mut()) {
                    dialog.disclosed = value;
                }
            })
    };
    body = body
        .child(text(tr!("Poll type")).font(font::BODY_SM_MEDIUM).color(t.text_primary))
        .child(poll_type("poll-type-open", tr!("Open poll"), tr!("People can see the votes as they come in"), true))
        .child(poll_type("poll-type-closed", tr!("Closed poll"), tr!("People can see the votes once the poll has ended"), false));
    if let Some(error) = poll.error {
        body = body.child(text(error.tr()).role("alert").font(font::BODY_SM).color(t.text_critical).wrap());
    }
    let submit_label = if editing { tr!("Save changes") } else { tr!("Create poll") };
    body = body.child(
        row()
            .justify_end()
            .gap(8.0)
            .pt(8.0)
            .child(compound_button(t, "poll-cancel", tr!("Cancel"), Kind::Secondary, false).on_press(close_dialog))
            .child(compound_button(t, "poll-submit", submit_label, Kind::Primary, false).on_press(submit)),
    );
    Dialog::new("poll-dialog", if editing { tr!("Edit poll") } else { tr!("Create poll") })
        .open(true)
        .body_padded(true)
        .body_scrollable(true)
        .width(520.0)
        .fit()
        .on_close_tx(close_dialog)
        .child(body)
        .build(&t.kit(), layer);
}

fn end_confirm(t: &Theme, confirm: &EndConfirm, layer: &mut Vec<El>) {
    let view = confirm.view.clone();
    let event = confirm.event.clone();
    Dialog::new("end-poll", tr!("End poll?"))
        .open(true)
        .body_padded(true)
        .width(400.0)
        .fit()
        .on_close(close_confirm)
        .child(
            col()
                .gap(16.0)
                .child(
                    text(tr!("Once you end this poll, no one can vote and the results will be visible to everyone."))
                        .font(font::BODY_MD)
                        .color(t.text_secondary)
                        .wrap(),
                )
                .child(
                    row()
                        .justify_end()
                        .gap(8.0)
                        .child(compound_button(t, "end-poll-cancel", tr!("Cancel"), Kind::Secondary, false).on_press(|s: &mut State, _: &mut Tx| close_confirm(s)))
                        .child(compound_button(t, "end-poll-confirm", tr!("End poll"), Kind::Primary, false).on_press(
                            move |s: &mut State, _: &mut Tx| {
                                close_confirm(s);
                                s.send_in(&view, Command::Poll(PollRequest::End { event: event.clone() }));
                            },
                        )),
                ),
        )
        .build(&t.kit(), layer);
}

fn validate(question: &str, answers: &[String]) -> Result<(), Msg> {
    if question.is_empty() {
        return Err(msg!("Add a question"));
    }
    if answers.len() < 2 {
        return Err(msg!("Add at least two options"));
    }
    if answers.len() > 20 {
        return Err(msg!("You can only have up to 20 options"));
    }
    if answers.iter().any(String::is_empty) {
        return Err(msg!("Poll options can't be empty"));
    }
    let mut seen = std::collections::HashSet::new();
    if answers.iter().any(|answer| !seen.insert(answer.to_lowercase())) {
        return Err(msg!("Poll options must be unique"));
    }
    Ok(())
}

fn submit(s: &mut State, tx: &mut Tx) {
    let Some(session) = s.session_mut() else { return };
    let Some(dialog) = session.features.polls.dialog.as_mut() else { return };
    let question = dialog.question.text.trim().to_owned();
    let texts: Vec<String> = dialog.answers.iter().map(|answer| answer.edit.text.trim().to_owned()).collect();
    if let Err(error) = validate(&question, &texts) {
        dialog.error = Some(error);
        return;
    }
    let disclosed = dialog.disclosed;
    let max_selections = dialog.max_selections.clamp(1, texts.len() as u32);
    let view = dialog.view.clone();
    let command = match &dialog.editing {
        Some(item) => {
            let answers: Box<[PollAnswerInput]> = dialog
                .answers
                .iter()
                .zip(texts)
                .map(|(field, text)| PollAnswerInput { id: field.id.clone(), text })
                .collect();
            Command::Poll(PollRequest::Edit { item: item.clone(), question, answers, disclosed, max_selections })
        }
        None => Command::Poll(PollRequest::Create {
            question,
            answers: texts.into(),
            disclosed,
            max_selections: 1,
        }),
    };
    close_dialog(s, tx);
    s.send_in(&view, command);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poll(disclosed: bool, ended: bool, total_votes: u32) -> Poll {
        Poll {
            question: "Lunch?".into(),
            answers: Box::new([]),
            total_votes,
            disclosed,
            max_selections: 1,
            ended,
            can_end: false,
            can_edit: false,
        }
    }

    #[test]
    fn undisclosed_poll_hides_results_until_it_ends() {
        assert!(results_visible(&poll(true, false, 3)), "an open poll with votes shows them");
        assert!(!results_visible(&poll(true, false, 0)), "an open poll without votes has nothing to show");
        assert!(!results_visible(&poll(false, false, 3)), "a closed poll keeps its votes hidden while open");
        assert!(results_visible(&poll(false, true, 3)), "a closed poll reveals its votes once ended");
        assert!(results_visible(&poll(false, true, 0)), "an ended poll shows its empty results");
    }
}
