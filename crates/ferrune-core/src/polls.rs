//! Polls: voting, ending, creating and editing them on a timeline.

use std::{collections::HashSet, sync::Arc};

use ferrune_l10n::msg;
use matrix_sdk::{
    room::edit::EditedContent,
    ruma::{
        EventId, UInt,
        events::{
            AnyMessageLikeEventContent,
            poll::{
                start::PollKind,
                unstable_end::UnstablePollEndEventContent,
                unstable_response::UnstablePollResponseEventContent,
                unstable_start::{
                    NewUnstablePollStartEventContent, UnstablePollAnswer, UnstablePollAnswers, UnstablePollStartContentBlock,
                    UnstablePollStartEventContent,
                },
            },
        },
    },
};
use matrix_sdk_ui::timeline::{Timeline, TimelineItemKind};

use crate::{
    engine::Ctx,
    problem::{Problem, problem},
    vm::ItemKey,
};

/// An answer the UI sends when creating or editing a poll.
#[derive(Debug)]
pub struct PollAnswerInput {
    /// The answer's existing ID when editing; `None` for a new answer.
    pub id: Option<Arc<str>>,
    pub text: String,
}

/// What the UI asks for.
#[derive(Debug)]
pub enum PollRequest {
    /// Vote for these answer IDs on the poll start event `event`; an empty list withdraws the vote.
    Vote { event: Arc<str>, answers: Box<[Arc<str>]> },
    Create { question: String, answers: Box<[String]>, disclosed: bool, max_selections: u32 },
    End { event: Arc<str> },
    Edit {
        item: ItemKey,
        question: String,
        answers: Box<[PollAnswerInput]>,
        disclosed: bool,
        max_selections: u32,
    },
}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(ctx: Arc<Ctx>, timeline: Arc<Timeline>, request: PollRequest) {
    match request {
        PollRequest::Vote { event, answers } => {
            ctx.tasks().spawn(async move {
                let Ok(event_id) = EventId::parse(&*event) else {
                    return ctx.error(msg!("Couldn't vote"), problem!(tr!("unknown poll")));
                };
                let Some(item) = timeline.item_by_event_id(&event_id).await else {
                    return ctx.error(msg!("Couldn't vote"), problem!(tr!("the poll is no longer in the timeline")));
                };
                let Some(poll) = item.content().as_poll() else {
                    return ctx.error(msg!("Couldn't vote"), problem!(tr!("this event isn't a poll")));
                };
                let results = poll.results();
                if results.end_time.is_some() {
                    return ctx.error(msg!("Couldn't vote"), problem!(tr!("this poll has ended")));
                }
                let known: Vec<&str> = results.answers.iter().map(|answer| answer.id.as_str()).collect();
                let max = usize::try_from(results.max_selections).unwrap_or(usize::MAX);
                if answers.len() > max || answers.iter().any(|answer| !known.contains(&&**answer)) {
                    return ctx.error(msg!("Couldn't vote"), problem!(tr!("the selected answers aren't valid for this poll")));
                }
                let content = UnstablePollResponseEventContent::new(
                    answers.iter().map(|answer| answer.to_string()).collect(),
                    event_id,
                );
                if let Err(err) = timeline.send(AnyMessageLikeEventContent::UnstablePollResponse(content)).await {
                    ctx.error(msg!("Couldn't vote"), err);
                }
            });
        }
        PollRequest::Create { question, answers, disclosed, max_selections } => {
            ctx.tasks().spawn(async move {
                let inputs: Vec<PollAnswerInput> =
                    answers.into_vec().into_iter().map(|text| PollAnswerInput { id: None, text }).collect();
                let (block, fallback) = match build_poll(&question, &inputs, disclosed, max_selections) {
                    Ok(poll) => poll,
                    Err(err) => return ctx.error(msg!("Couldn't create the poll"), err),
                };
                let content = NewUnstablePollStartEventContent::plain_text(fallback, block);
                let content = AnyMessageLikeEventContent::UnstablePollStart(UnstablePollStartEventContent::New(content));
                if let Err(err) = timeline.send(content).await {
                    ctx.error(msg!("Couldn't create the poll"), err);
                }
            });
        }
        PollRequest::End { event } => {
            ctx.tasks().spawn(async move {
                let Ok(event_id) = EventId::parse(&*event) else {
                    return ctx.error(msg!("Couldn't end the poll"), problem!(tr!("unknown poll")));
                };
                let Some(item) = timeline.item_by_event_id(&event_id).await else {
                    return ctx.error(msg!("Couldn't end the poll"), problem!(tr!("the poll is no longer in the timeline")));
                };
                let Some(poll) = item.content().as_poll() else {
                    return ctx.error(msg!("Couldn't end the poll"), problem!(tr!("this event isn't a poll")));
                };
                if poll.results().end_time.is_some() {
                    return;
                }
                let room = timeline.room();
                let moderator = room
                    .power_levels()
                    .await
                    .ok()
                    .is_some_and(|power| power.user_can_redact_event_of_other(room.own_user_id()));
                if !item.is_own() && !moderator {
                    return ctx.error(msg!("Couldn't end the poll"), problem!(tr!("only the poll's creator can end it")));
                }
                let content = UnstablePollEndEventContent::new("The poll has closed.", event_id);
                if let Err(err) = timeline.send(AnyMessageLikeEventContent::UnstablePollEnd(content)).await {
                    ctx.error(msg!("Couldn't end the poll"), err);
                }
            });
        }
        PollRequest::Edit { item: key, question, answers, disclosed, max_selections } => {
            ctx.tasks().spawn(async move {
                let editable = {
                    let items = timeline.items().await;
                    items.iter().any(|item| match item.kind() {
                        TimelineItemKind::Event(event) => {
                            event.identifier() == key.0 && event.is_editable() && event.content().is_poll()
                        }
                        _ => false,
                    })
                };
                if !editable {
                    return ctx.error(
                        msg!("Couldn't edit the poll"),
                        problem!(tr!("a poll can only be edited by its creator before anyone votes or it ends")),
                    );
                }
                let (block, fallback) = match build_poll(&question, &answers, disclosed, max_selections) {
                    Ok(poll) => poll,
                    Err(err) => return ctx.error(msg!("Couldn't edit the poll"), err),
                };
                let content = EditedContent::PollStart { fallback_text: fallback, new_content: block };
                if let Err(err) = timeline.edit(&key.0, content).await {
                    ctx.error(msg!("Couldn't edit the poll"), err);
                }
            });
        }
    }
}

/// Builds a poll start block and its plain-text fallback, validating what the Matrix poll
/// event can carry and what the user can fill in.
fn build_poll(
    question: &str,
    answers: &[PollAnswerInput],
    disclosed: bool,
    max_selections: u32,
) -> Result<(UnstablePollStartContentBlock, String), Problem> {
    let question = question.trim();
    if question.is_empty() {
        return Err(problem!(tr!("Add a question")));
    }
    if answers.len() < 2 {
        return Err(problem!(tr!("Add at least two options")));
    }
    if answers.len() > 20 {
        return Err(problem!(tr!("You can only have up to 20 options")));
    }
    let texts: Vec<String> = answers.iter().map(|answer| answer.text.trim().to_owned()).collect();
    if texts.iter().any(String::is_empty) {
        return Err(problem!(tr!("Poll options can't be empty")));
    }
    let mut used: HashSet<String> = HashSet::new();
    for answer in answers {
        if let Some(id) = answer.id.as_deref().filter(|id| !id.is_empty())
            && !used.insert(id.to_owned())
        {
            return Err(problem!(tr!("Poll options must be unique")));
        }
    }
    let fallback = fallback_text(question, &texts);
    let mut next = 1u32;
    let mut poll_answers = Vec::with_capacity(answers.len());
    for (answer, text) in answers.iter().zip(texts) {
        let id = match answer.id.as_deref().filter(|id| !id.is_empty()) {
            Some(id) => id.to_owned(),
            None => loop {
                let candidate = format!("answer-{next}");
                next += 1;
                if used.insert(candidate.clone()) {
                    break candidate;
                }
            },
        };
        poll_answers.push(UnstablePollAnswer::new(id, text));
    }
    let count = poll_answers.len();
    let answers = UnstablePollAnswers::try_from(poll_answers).map_err(|_| problem!(tr!("Add at least two options")))?;
    let mut block = UnstablePollStartContentBlock::new(question, answers);
    block.kind = if disclosed { PollKind::Disclosed } else { PollKind::Undisclosed };
    let max = max_selections.clamp(1, u32::try_from(count).unwrap_or(1));
    block.max_selections = UInt::new_saturating(u64::from(max));
    Ok((block, fallback))
}

/// The plain-text representation clients without poll support show.
fn fallback_text(question: &str, answers: &[String]) -> String {
    let mut text = format!("Poll: {question}");
    for (index, answer) in answers.iter().enumerate() {
        text.push_str(&format!("\n{}. {answer}", index + 1));
    }
    text
}
