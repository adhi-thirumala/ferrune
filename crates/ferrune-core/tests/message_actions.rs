//! End-to-end tests of message actions: permalinks, view source, forwarding and reporting.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test message_actions -- --ignored
//! ```

#[allow(dead_code)]
mod support;

use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ferrune_core::{
    ActionRequest, ActionUpdate, AttachmentRequest, Command, EventSource, NewRoom, Upload, UploadSource,
    vm::{Content, MediaSize},
};
use support::{Device, User, text_of};

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

fn new_room(name: &str, invite: &[&str]) -> NewRoom {
    NewRoom {
        name: name.into(),
        topic: String::new(),
        join_rule: ferrune_core::JoinRule::Invite,
        encrypted: true,
        space: false,
        parent: None,
        invite: invite.iter().map(|user| Arc::from(*user)).collect(),
    }
}

/// Sends `command` and waits for the room it navigates to.
fn navigate(device: &mut Device, command: Command) -> Arc<str> {
    let seen = device.model.navigations.len();
    device.send(command);
    device.wait("navigation", |m| m.navigations.get(seen).cloned())
}

/// Creates an encrypted room inviting `users`, and has each of them join.
fn room_with(alice: &mut Device, users: &mut [(&mut Device, &User)], name: &str) -> Arc<str> {
    let ids: Vec<&str> = users.iter().map(|(_, user)| user.id.as_str()).collect();
    let room = navigate(alice, Command::CreateRoom(new_room(name, &ids)));
    for (device, _) in users {
        device.wait("invite", |m| m.summary(&room).filter(|r| r.is_invite).map(drop));
        device.send(Command::JoinRoom(room.clone()));
        device.wait("joined", |m| m.summary(&room).filter(|r| !r.is_invite).map(drop));
    }
    alice.send(Command::OpenRoom(room.clone()));
    alice.wait("room open", |m| m.room.as_ref().filter(|d| d.id == room && d.encrypted).map(drop));
    room
}

fn open(device: &mut Device, room: &Arc<str>) {
    device.send(Command::OpenRoom(room.clone()));
    device.wait("room open", |m| m.room.as_ref().filter(|d| d.id == *room).map(drop));
}

fn last_forwarded(device: &mut Device, event_id: &str, target: &str) -> Result<(), String> {
    device.wait("forward result", |m| {
        m.message_actions.iter().rev().find_map(|update| match update {
            ActionUpdate::Forwarded { event_id: id, target: room, result }
                if &**id == event_id && &**room == target =>
            {
                Some(result.clone())
            }
            _ => None,
        })
    })
}

fn view_source(device: &mut Device, event_id: &str) -> EventSource {
    device.send(Command::MessageAction(ActionRequest::Source { event_id: event_id.into() }));
    device
        .wait("event source", |m| {
            m.message_actions.iter().rev().find_map(|update| match update {
                ActionUpdate::Source { event_id: id, result, .. } if &**id == event_id => Some(result.clone()),
                _ => None,
            })
        })
        .expect("event source")
}

#[test]
#[ignore = "needs local homeserver"]
fn permalink_source_forward_and_report() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let carol = User::register("carol");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let mut c = Device::login("carol", &carol);

    let source_room = room_with(&mut a, &mut [(&mut b, &bob)], "Source");
    open(&mut b, &source_room);
    let target_room = room_with(&mut a, &mut [(&mut c, &carol)], "Target");
    open(&mut c, &target_room);
    // Creating the target room navigated Alice away; go back to the source room.
    open(&mut a, &source_room);

    // A message from Bob, so Alice may report it.
    b.send(Command::Send { body: "Hello from Bob".into(), reply_to: None, mentions: Box::new([]) });
    let hello = a.wait("Bob's message", |m| m.message(&source_room, "Hello from Bob").and_then(|e| e.event_id.clone()));

    // Permalink: matrix.to with a via server.
    a.send(Command::MessageAction(ActionRequest::Permalink { event_id: hello.clone() }));
    let link = a
        .wait("permalink", |m| {
            m.message_actions.iter().rev().find_map(|update| match update {
                ActionUpdate::Permalink { event_id, result } if event_id.as_ref() == &*hello => Some(result.clone()),
                _ => None,
            })
        })
        .expect("permalink succeeds");
    assert_eq!(
        &*link,
        format!("https://matrix.to/#/{source_room}/{hello}?via=localhost"),
        "matrix.to permalink with routing"
    );

    // View source: the raw event stays encrypted, the decrypted event carries the plaintext.
    let source = view_source(&mut a, &hello);
    assert!(source.original.contains("\"type\": \"m.room.encrypted\""), "original is the encrypted event");
    assert!(!source.original.contains("Hello from Bob"), "ciphertext only");
    let decrypted = source.decrypted.expect("decrypted source for an encrypted event");
    assert!(decrypted.contains("Hello from Bob"), "decrypted source carries the plaintext");
    assert!(source.error.is_none(), "decryption error: {:?}", source.error);

    // Forward a reply that mentions Alice: relations and mentions are stripped.
    a.send(Command::Send { body: "Original".into(), reply_to: None, mentions: Box::new([]) });
    let original = a.wait("original", |m| m.message(&source_room, "Original").and_then(|e| e.event_id.clone()));
    b.send(Command::Send {
        body: "Reply forward".into(),
        reply_to: Some(original.clone()),
        mentions: Box::new([alice.id.as_str().into()]),
    });
    let reply = a.wait("reply", |m| {
        m.message(&source_room, "Reply forward").filter(|e| e.reply.is_some()).and_then(|e| e.event_id.clone())
    });
    a.send(Command::MessageAction(ActionRequest::Forward { event_id: reply.clone(), target: target_room.clone() }));
    last_forwarded(&mut a, &reply, &target_room).expect("forwarding succeeds");
    let forwarded = c.wait("forwarded text", |m| m.message(&target_room, "Reply forward").cloned());
    assert!(forwarded.reply.is_none(), "the reply relation is stripped");
    assert!(forwarded.thread.is_none(), "the thread relation is stripped");
    assert!(!forwarded.edited, "edits are not carried over");

    // Forwarding uses the latest edited content.
    a.send(Command::Send { body: "Before edit".into(), reply_to: None, mentions: Box::new([]) });
    let editable = a.wait("message to edit", |m| m.message(&source_room, "Before edit").cloned());
    a.send(Command::Edit { item: editable.item.clone(), body: "After edit".into(), mentions: Box::new([]) });
    let edited_id = a.wait("edited", |m| {
        m.by_event_id(&source_room, editable.event_id.as_deref()?)
            .filter(|e| e.edited && text_of(e).as_deref() == Some("After edit"))
            .and_then(|e| e.event_id.clone())
    });
    a.send(Command::MessageAction(ActionRequest::Forward { event_id: edited_id.clone(), target: target_room.clone() }));
    last_forwarded(&mut a, &edited_id, &target_room).expect("forwarding the edit succeeds");
    let forwarded_edit = c.wait("forwarded edit", |m| m.message(&target_room, "After edit").cloned());
    assert!(!forwarded_edit.edited, "the forward is a new message, not an edit");
    assert!(c.model.message(&target_room, "Before edit").is_none(), "the old text isn't forwarded");

    // Forward an encrypted image: the receiver downloads and decrypts the same bytes.
    let bytes = STANDARD.decode(PNG).expect("sample PNG");
    a.send(Command::Attachment(AttachmentRequest::Send(vec![Upload::new(UploadSource::Data {
        bytes: bytes.clone().into(),
        name: "pic.png".into(),
    })])));
    let image_id = a.wait("image sent", |m| {
        m.events(&source_room).find_map(|e| match &e.content {
            Content::Image(media) if &*media.name == "pic.png" && e.event_id.is_some() => e.event_id.clone(),
            _ => None,
        })
    });
    a.send(Command::MessageAction(ActionRequest::Forward { event_id: image_id.clone(), target: target_room.clone() }));
    last_forwarded(&mut a, &image_id, &target_room).expect("forwarding the image succeeds");
    let media = c.wait("forwarded image", |m| {
        m.events(&target_room).find_map(|e| match &e.content {
            Content::Image(media) if &*media.name == "pic.png" && e.event_id.is_some() => Some(media.clone()),
            _ => None,
        })
    });
    let key = media.source.key().clone();
    c.send(Command::Media { media: media.source, size: MediaSize::Original });
    let downloaded = c.wait("downloaded image", |m| m.media.get(&key).cloned()).expect("download succeeds");
    assert_eq!(&*downloaded, &bytes[..], "the receiver decrypts the forwarded image");

    // Forward a thread reply into the main timeline of another room.
    a.send(Command::OpenThread(original.clone()));
    a.wait("thread open", |m| m.thread_timelines.get(&original).map(drop));
    a.send(Command::Thread(Box::new(Command::Send { body: "Thread forward".into(), reply_to: None, mentions: Box::new([]) })));
    let thread_reply = a.wait("thread reply", |m| {
        m.thread_timelines.get(&original)?.iter().find_map(|row| match &**row {
            ferrune_core::vm::TimelineRow::Event(e)
                if e.event_id.is_some() && text_of(e).as_deref() == Some("Thread forward") =>
            {
                e.event_id.clone()
            }
            _ => None,
        })
    });
    a.send(Command::Thread(Box::new(Command::MessageAction(ActionRequest::Forward {
        event_id: thread_reply.clone(),
        target: target_room.clone(),
    }))));
    last_forwarded(&mut a, &thread_reply, &target_room).expect("forwarding a thread reply succeeds");
    let forwarded_thread = c.wait("forwarded thread reply", |m| m.message(&target_room, "Thread forward").cloned());
    assert!(forwarded_thread.thread.is_none(), "the thread relation is stripped");

    // Report content. Tuwunel may not implement the report endpoint; either way the engine
    // must answer with an update rather than an engine error.
    a.send(Command::MessageAction(ActionRequest::Report { event_id: hello.clone(), reason: "Spam".into() }));
    let reported = a.wait("report result", |m| {
        m.message_actions.iter().rev().find_map(|update| match update {
            ActionUpdate::Reported { event_id, result } if event_id.as_ref() == &*hello => Some(result.clone()),
            _ => None,
        })
    });
    assert!(reported.is_ok(), "report_content: {reported:?}");

    a.send(Command::MessageAction(ActionRequest::ReportRoom { reason: "Spam room".into() }));
    let reported_room = a.wait("room report result", |m| {
        m.message_actions.iter().rev().find_map(|update| match update {
            ActionUpdate::RoomReported { room, result } if **room == *source_room => Some(result.clone()),
            _ => None,
        })
    });
    assert!(reported_room.is_ok(), "report_room: {reported_room:?}");

    // The forwarded events in the target room carry neither relations nor mentions.
    let forwarded_id = c.model.message(&target_room, "Reply forward").and_then(|e| e.event_id.clone()).expect("forwarded text");
    let forwarded_thread_id =
        c.model.message(&target_room, "Thread forward").and_then(|e| e.event_id.clone()).expect("forwarded thread reply");
    open(&mut a, &target_room);
    let forwarded_source = view_source(&mut a, &forwarded_id);
    let json = forwarded_source.decrypted.as_deref().unwrap_or(&forwarded_source.original);
    assert!(json.contains("Reply forward"));
    assert!(!json.contains("m.relates_to"), "no relation in the forwarded event: {json}");
    assert!(!json.contains("m.mentions"), "no mentions in the forwarded event: {json}");
    let thread_source = view_source(&mut a, &forwarded_thread_id);
    let json = thread_source.decrypted.as_deref().unwrap_or(&thread_source.original);
    assert!(json.contains("Thread forward"));
    assert!(!json.contains("m.relates_to"), "no thread relation in the source: {json}");
}
