//! End-to-end tests of polls against the local homeserver.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test polls -- --ignored
//! ```

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::{sync::Arc, time::Duration};

use ferrune_core::{
    Command, NewRoom, PollAnswerInput, PollRequest,
    vm::{Content, EventRow, Poll, TimelineRow},
};
use support::{Device, Model, User};

fn new_room(name: &str) -> NewRoom {
    NewRoom {
        name: name.into(),
        topic: String::new(),
        join_rule: ferrune_core::JoinRule::Invite,
        encrypted: true,
        space: false,
        parent: None,
        invite: Box::new([]),
    }
}

/// Sends `command` and waits for the room it navigates to.
fn navigate(device: &mut Device, command: Command) -> Arc<str> {
    let seen = device.model.navigations.len();
    device.send(command);
    device.wait("navigation", |m| m.navigations.get(seen).cloned())
}

fn poll_event<'a>(m: &'a Model, room: &str, question: &str) -> Option<&'a EventRow> {
    m.events(room).find(|event| matches!(&event.content, Content::Poll(poll) if &*poll.question == question))
}

fn poll_in<'a>(m: &'a Model, room: &str, question: &str) -> Option<&'a Poll> {
    match &poll_event(m, room, question)?.content {
        Content::Poll(poll) => Some(poll),
        _ => None,
    }
}

#[test]
#[ignore = "needs local homeserver"]
fn polls_create_edit_vote_and_end() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);

    let room = navigate(
        &mut a,
        Command::CreateRoom(NewRoom { invite: Box::new([bob.id.as_str().into()]), ..new_room("Polls") }),
    );
    b.wait("invite", |m| m.summary(&room).filter(|r| r.is_invite).map(drop));
    b.send(Command::JoinRoom(room.clone()));
    b.wait("joined", |m| m.summary(&room).filter(|r| !r.is_invite).map(drop));
    a.send(Command::OpenRoom(room.clone()));
    b.send(Command::OpenRoom(room.clone()));
    a.wait("Alice's room open", |m| m.room.as_ref().filter(|d| d.id == room).map(drop));
    b.wait("Bob's room open", |m| m.room.as_ref().filter(|d| d.id == room).map(drop));

    // Alice creates an open poll; only she may end or edit it.
    a.send(Command::Poll(PollRequest::Create {
        question: "Lunch?".into(),
        answers: Box::new(["Pizza".into(), "Tacos".into()]),
        disclosed: true,
        max_selections: 1,
    }));
    let created = a.wait("poll appears", |m| poll_in(m, &room, "Lunch?").filter(|p| p.answers.len() == 2).cloned());
    assert!(created.disclosed && !created.ended);
    assert_eq!(created.total_votes, 0);
    assert!(created.can_end && created.can_edit, "the creator can end and edit an unvoted poll");
    let event_id = a.wait("poll event id", |m| poll_event(m, &room, "Lunch?").and_then(|e| e.event_id.clone()));
    assert_eq!(&*poll_event(&a.model, &room, "Lunch?").expect("poll row").content.summary(), "Poll: Lunch?");
    let (pizza, tacos) = (created.answers[0].id.clone(), created.answers[1].id.clone());
    assert_eq!((&*created.answers[0].text, &*created.answers[1].text), ("Pizza", "Tacos"));
    let bob_sees = b.wait("Bob sees the poll", |m| poll_in(m, &room, "Lunch?").cloned());
    assert!(!bob_sees.can_end && !bob_sees.can_edit, "only the creator may end or edit the poll");

    // Alice edits it before any vote: existing answer IDs stay, a new answer is added.
    let item = poll_event(&a.model, &room, "Lunch?").expect("poll row").item.clone();
    a.send(Command::Poll(PollRequest::Edit {
        item,
        question: "Dinner?".into(),
        answers: Box::new([
            PollAnswerInput { id: Some(pizza.clone()), text: "Pizza".into() },
            PollAnswerInput { id: Some(tacos.clone()), text: "Tacos".into() },
            PollAnswerInput { id: None, text: "Sushi".into() },
        ]),
        disclosed: true,
        max_selections: 1,
    }));
    let edited = a.wait("poll edited", |m| poll_in(m, &room, "Dinner?").filter(|p| p.answers.len() == 3).cloned());
    assert_eq!(edited.answers[0].id, pizza, "existing answer IDs survive an edit");
    assert_eq!(&*edited.answers[2].text, "Sushi");
    assert!(poll_event(&a.model, &room, "Dinner?").expect("edited row").edited, "the poll is marked edited");
    assert!(edited.can_edit, "still editable before votes");
    b.wait("Bob sees the edit", |m| poll_in(m, &room, "Dinner?").filter(|p| p.answers.len() == 3).map(drop));

    // Bob votes Pizza.
    b.send(Command::Poll(PollRequest::Vote { event: event_id.clone(), answers: Box::new([pizza.clone()]) }));
    let voted = b.wait("Bob's vote", |m| {
        poll_in(m, &room, "Dinner?").filter(|p| p.total_votes == 1 && p.answers[0].votes == 1 && p.answers[0].mine).cloned()
    });
    assert_eq!(voted.answers[0].votes, 1);
    a.wait("Alice sees Bob's vote", |m| {
        poll_in(m, &room, "Dinner?")
            .filter(|p| p.total_votes == 1 && p.answers[0].votes == 1 && !p.answers[0].mine)
            .map(drop)
    });

    // Alice votes Tacos: counts add up for both of them and the poll is no longer editable.
    a.send(Command::Poll(PollRequest::Vote { event: event_id.clone(), answers: Box::new([tacos.clone()]) }));
    let both = a.wait("both votes", |m| {
        poll_in(m, &room, "Dinner?").filter(|p| {
            p.total_votes == 2 && p.answers[0].votes == 1 && p.answers[1].votes == 1 && p.answers[1].mine && !p.answers[0].mine
        })
        .cloned()
    });
    assert!(!both.can_edit, "a poll with votes can't be edited");
    b.wait("Bob sees both votes", |m| {
        poll_in(m, &room, "Dinner?").filter(|p| p.total_votes == 2 && p.answers[0].votes == 1 && p.answers[1].votes == 1).map(drop)
    });

    // Alice changes her vote from Tacos to Pizza.
    std::thread::sleep(Duration::from_millis(20));
    a.send(Command::Poll(PollRequest::Vote { event: event_id.clone(), answers: Box::new([pizza.clone()]) }));
    a.wait("vote changed", |m| {
        poll_in(m, &room, "Dinner?").filter(|p| {
            p.total_votes == 2
                && p.answers[0].votes == 2
                && p.answers[1].votes == 0
                && p.answers[0].mine
                && !p.answers[1].mine
        })
        .map(drop)
    });
    b.wait("Bob sees the changed counts", |m| {
        poll_in(m, &room, "Dinner?").filter(|p| p.total_votes == 2 && p.answers[0].votes == 2 && p.answers[1].votes == 0).map(drop)
    });

    // A closed poll keeps its counts out of sight until Alice ends it; the top answer wins.
    a.send(Command::Poll(PollRequest::Create {
        question: "Movie?".into(),
        answers: Box::new(["Alien".into(), "Arrival".into()]),
        disclosed: false,
        max_selections: 1,
    }));
    let secret = a.wait("closed poll", |m| poll_in(m, &room, "Movie?").cloned());
    assert!(!secret.disclosed && !secret.ended);
    let secret_id = a.wait("closed poll event id", |m| poll_event(m, &room, "Movie?").and_then(|e| e.event_id.clone()));
    let alien = secret.answers[0].id.clone();
    b.wait("Bob sees the closed poll", |m| poll_in(m, &room, "Movie?").cloned());
    b.send(Command::Poll(PollRequest::Vote { event: secret_id.clone(), answers: Box::new([alien.clone()]) }));
    std::thread::sleep(Duration::from_millis(20));
    a.send(Command::Poll(PollRequest::Vote { event: secret_id.clone(), answers: Box::new([alien.clone()]) }));
    let hidden = a.wait("closed poll voted", |m| {
        poll_in(m, &room, "Movie?").filter(|p| p.total_votes == 2 && p.answers[0].votes == 2 && p.answers[0].mine).cloned()
    });
    assert!(!hidden.disclosed && !hidden.ended, "the card hides these counts until the poll ends");
    assert!(hidden.can_end, "the creator can end the poll");

    a.send(Command::Poll(PollRequest::End { event: secret_id.clone() }));
    let ended = a.wait("closed poll ended", |m| poll_in(m, &room, "Movie?").filter(|p| p.ended).cloned());
    assert!(ended.answers[0].winner && !ended.answers[1].winner, "the answer with the most votes wins");
    assert!(!ended.can_end && !ended.can_edit, "an ended poll can't be ended or edited again");
    b.wait("Bob sees the ended poll and winner", |m| {
        poll_in(m, &room, "Movie?").filter(|p| p.ended && p.answers[0].winner).map(drop)
    });

    // Polls work in a thread's timeline too: create, vote and end through Command::Thread.
    a.send(Command::Send { body: "Thread root".into(), reply_to: None, mentions: Box::new([]) });
    let root = a.wait("thread root", |m| m.message(&room, "Thread root").and_then(|e| e.event_id.clone()));
    a.send(Command::OpenThread(root.clone()));
    a.wait("thread open", |m| m.thread_timelines.get(&root).map(drop));
    a.send(Command::Thread(Box::new(Command::Poll(PollRequest::Create {
        question: "Thread snack?".into(),
        answers: Box::new(["Chips".into(), "Fruit".into()]),
        disclosed: true,
        max_selections: 1,
    }))));
    let (thread_event, thread_poll) = a.wait("thread poll", |m| {
        m.thread_timelines.get(&root)?.iter().find_map(|row| match &**row {
            TimelineRow::Event(event) => match &event.content {
                Content::Poll(poll) if &*poll.question == "Thread snack?" => {
                    Some((event.event_id.clone()?, poll.clone()))
                }
                _ => None,
            },
            _ => None,
        })
    });
    assert!(thread_poll.can_end && thread_poll.can_edit);
    let chips = thread_poll.answers[0].id.clone();
    a.send(Command::Thread(Box::new(Command::Poll(PollRequest::Vote {
        event: thread_event.clone(),
        answers: Box::new([chips]),
    }))));
    a.wait("thread vote", |m| {
        m.thread_timelines.get(&root)?.iter().find_map(|row| match &**row {
            TimelineRow::Event(event) => match &event.content {
                Content::Poll(poll) if &*poll.question == "Thread snack?" && poll.total_votes == 1 && poll.answers[0].mine => {
                    Some(())
                }
                _ => None,
            },
            _ => None,
        })
    });
    a.send(Command::Thread(Box::new(Command::Poll(PollRequest::End { event: thread_event }))));
    a.wait("thread poll ended", |m| {
        m.thread_timelines.get(&root)?.iter().find_map(|row| match &**row {
            TimelineRow::Event(event) => match &event.content {
                Content::Poll(poll) if &*poll.question == "Thread snack?" && poll.ended && poll.answers[0].winner => Some(()),
                _ => None,
            },
            _ => None,
        })
    });
}
