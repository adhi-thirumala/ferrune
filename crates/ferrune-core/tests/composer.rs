//! End-to-end tests of what the composer asks of the engine, against the local homeserver:
//! drafts, slash command effects and uploads.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test composer -- --ignored
//! ```

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::{sync::Arc, time::Duration};

use ferrune_core::{
    AttachmentRequest, BodyText, Command, Draft, DraftMode, DraftRequest, MessageBody, RestoredMode, Role, RoomAction, RoomEdit, RoomSettingsRequest,
    Upload, UploadSource,
    vm::{Content, EventRow, SendState, TextKind, TimelineRow},
};
use support::{Device, User, navigate, new_room, text_of};

/// Creates an encrypted room, opens it and waits until its composer may be used.
fn open_new_room(device: &mut Device, name: &str) -> Arc<str> {
    let room = navigate(device, Command::CreateRoom(new_room(name)));
    open(device, &room);
    room
}

fn open(device: &mut Device, room: &Arc<str>) {
    device.model.drafts.remove(room);
    device.send(Command::OpenRoom(room.clone()));
    device.wait("open room", |m| m.drafts.get(room).map(drop));
}

/// Has `guest` join `room`, which `host` has open.
fn join(host: &mut Device, guest: &mut Device, room: &Arc<str>) {
    host.send(Command::Invite { room: room.clone(), user: guest.user_id().as_str().into() });
    guest.wait("invite", |m| m.summary(room).filter(|r| r.is_invite).map(drop));
    guest.send(Command::JoinRoom(room.clone()));
    guest.wait("joined", |m| m.summary(room).filter(|r| !r.is_invite).map(drop));
    host.wait("both in the room", |m| m.room.as_ref().filter(|d| d.joined_members == 2).map(drop));
    open(guest, room);
}

fn say(device: &mut Device, room: &str, text: &str) -> Arc<str> {
    device.send(Command::Send { body: text.into(), reply_to: None, mentions: Box::new([]) });
    device.wait("sent message", |m| m.message(room, text).and_then(|e| e.event_id.clone()))
}

fn save(device: &Device, view: &Arc<str>, text: &str, mode: DraftMode) {
    let draft = Some(Draft { text: text.into(), html: None, mode });
    device.send(Command::Draft(DraftRequest::Save { view: view.clone(), draft }));
}

fn row_text(row: &TimelineRow) -> Option<String> {
    match row {
        TimelineRow::Event(event) => text_of(event),
        _ => None,
    }
}

#[test]
#[ignore = "needs local homeserver"]
fn recent_emoji_survive_an_immediate_restart() {
    let mut device = Device::login("alice", &User::register("alice"));
    let latest = ["🐧", "❤️", "🚀", "🌮", "🍕", "🎉"];
    device.send(Command::SaveRecentEmoji(Box::new(["❤️", "🚀"])));
    device.send(Command::SaveRecentEmoji(Box::new(latest)));
    device.restart();
    device.send(Command::Restore);
    device.logged_in();
    assert_eq!(device.model.recent_emoji, latest);

    let other = Device::login("bob", &User::register("bob"));
    assert!(other.model.recent_emoji.is_empty());
}

#[test]
#[ignore = "needs local homeserver"]
fn drafts_survive_a_restart_and_stay_in_their_room() {
    let alice = User::register("alice");
    let mut a = Device::login("alice", &alice);
    let other = open_new_room(&mut a, "Other");
    assert!(a.model.drafts[&other].is_none(), "a new room has no draft");
    let room = open_new_room(&mut a, "Drafts");
    let question = say(&mut a, &room, "Lunch?");

    a.send(Command::OpenThread(question.clone()));
    a.wait("open thread", |m| m.drafts.get(&question).map(drop));
    let in_thread = Draft { text: "in the **thread**".into(), html: Some("in the <strong>thread</strong>".into()), mode: DraftMode::New };
    a.send(Command::Thread(Box::new(Command::Draft(DraftRequest::Save { view: question.clone(), draft: Some(in_thread) }))));

    // Switching at once, before anything is written, neither loses the draft nor moves it.
    save(&a, &room, "Yes, at", DraftMode::New);
    save(&a, &room, "Yes, at one", DraftMode::Reply(question.clone()));
    open(&mut a, &other);
    assert!(a.model.drafts[&other].is_none());
    // A late save for a room that isn't open any more goes nowhere.
    save(&a, &room, "stray", DraftMode::New);
    open(&mut a, &room);
    let draft = a.model.drafts[&room].as_ref().expect("the draft");
    assert_eq!(draft.text, "Yes, at one");

    // Quitting right after typing still writes it.
    save(&a, &room, "Yes, at two", DraftMode::Reply(question.clone()));
    a.restart();
    a.send(Command::Restore);
    let stored = a.wait("stored drafts", |m| m.stored_drafts.clone());
    assert_eq!(stored, [(room.clone(), "Yes, at two".to_owned())]);
    a.wait("the room", |m| m.summary(&room).map(drop));
    open(&mut a, &room);
    let draft = a.model.drafts[&room].as_ref().expect("the draft");
    assert_eq!(draft.text, "Yes, at two");
    match &draft.mode {
        RestoredMode::Reply(row) => assert_eq!(row_text(row).as_deref(), Some("Lunch?")),
        mode => panic!("expected a reply, got {mode:?}"),
    }
    a.send(Command::OpenThread(question.clone()));
    a.wait("the thread's draft", |m| m.drafts.get(&question).map(drop));
    let draft = a.model.drafts[&question].as_ref().expect("the thread's draft");
    assert_eq!((draft.text.as_str(), draft.html.as_deref()), ("in the **thread**", Some("in the <strong>thread</strong>")));

    // Sending clears it for good.
    a.send(Command::Draft(DraftRequest::Save { view: room.clone(), draft: None }));
    a.restart();
    a.send(Command::Restore);
    let stored = a.wait("no stored drafts", |m| m.stored_drafts.clone());
    assert!(stored.is_empty(), "{stored:?}");
}

#[test]
#[ignore = "needs local homeserver"]
fn restored_edits_reach_messages_the_timeline_has_not_loaded() {
    let alice = User::register("alice");
    let mut a = Device::login("alice", &alice);
    let room = open_new_room(&mut a, "Edits");
    let old = say(&mut a, &room, "Teh first message");
    save(&a, &room, "The first message", DraftMode::Edit(old.clone()));
    a.restart();
    a.send(Command::Restore);
    a.wait("the room", |m| m.summary(&room).map(drop));
    open(&mut a, &room);
    let draft = a.model.drafts[&room].as_ref().expect("the draft");
    let RestoredMode::Edit(row) = &draft.mode else { panic!("expected an edit, got {:?}", draft.mode) };
    let TimelineRow::Event(event) = &**row else { panic!("expected a message") };
    assert_eq!(text_of(event).as_deref(), Some("Teh first message"));
    let item = event.item.clone();
    a.send(Command::Edit { item, body: "The first message".into(), mentions: Box::new([]) });
    a.wait("the edit", |m| m.by_event_id(&room, &old).filter(|e| e.edited && text_of(e).as_deref() == Some("The first message")).map(drop));
}

#[test]
#[ignore = "needs local homeserver"]
fn slash_commands_take_effect() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let room = open_new_room(&mut a, "Commands");
    let bob_id: Arc<str> = bob.id.as_str().into();

    // /invite with a reason, /topic
    a.send(Command::RoomAction(RoomAction::Invite { user: bob_id.clone(), reason: "come along".into() }));
    support::join(&mut b, &room);
    open(&mut b, &room);
    a.wait("Bob in the room", |m| m.room.as_ref().filter(|d| d.joined_members == 2).map(drop));
    let edit = |edit| Command::RoomSettings(RoomSettingsRequest::Edit { room: room.clone(), edit });
    a.send(edit(RoomEdit::Topic("Dancing".into())));
    b.wait("topic", |m| m.room.as_ref().filter(|d| d.topic.as_deref() == Some("Dancing")).map(drop));

    // /me, /plain and /html
    let send = |body: MessageBody| Command::Send { body, reply_to: None, mentions: Box::new([]) };
    a.send(send(MessageBody::from("waves **twice**").emote()));
    b.wait("emote", |m| {
        m.events(&room).find(|e| matches!(&e.content, Content::Text { kind: TextKind::Emote, body, .. } if body.plain() == "waves twice")).map(drop)
    });
    a.send(send(MessageBody::plain("**as is**")));
    b.wait("plain text", |m| m.message(&room, "**as is**").map(drop));
    a.send(send(MessageBody::new(BodyText::Html { html: "<b>bold</b><script>no</script>".into(), plain: "bold".into() })));
    b.wait("html", |m| m.message(&room, "bold").map(drop));

    // /op, /myroomnick
    a.send(Command::LoadMembers);
    a.send(edit(RoomEdit::Role { user: bob_id.clone(), level: Some(50) }));
    b.wait("Bob may kick", |m| m.room.as_ref().filter(|d| d.perms.kick).map(drop));
    b.send(Command::RoomAction(RoomAction::Nick(Some("Bobby".into()))));
    a.wait("Bob's room name", |m| m.members.get(&room)?.iter().find(|u| u.user_id == bob_id && &*u.name == "Bobby").map(drop));
    let role = a.model.members[&room].iter().find(|u| u.user_id == bob_id).map(|u| u.role);
    assert_eq!(role, Some(Role::Moderator));

    // /discardsession, after which messages still arrive.
    a.send(Command::RoomAction(RoomAction::DiscardSession));
    a.wait("session notice", |m| m.notices.iter().find(|n| n.contains("new encryption session")).map(drop));
    say(&mut a, &room, "with a new key");
    b.wait("message after discarding", |m| m.message(&room, "with a new key").map(drop));

    // /converttodm and back
    a.send(Command::RoomAction(RoomAction::SetDirect(true)));
    a.wait("a direct chat", |m| m.room.as_ref().filter(|d| d.is_dm).map(drop));
    a.send(Command::RoomAction(RoomAction::SetDirect(false)));
    a.wait("a room again", |m| m.room.as_ref().filter(|d| !d.is_dm).map(drop));

    // /msg opens the chat it sent to
    let seen = a.model.navigations.len();
    a.send(Command::RoomAction(RoomAction::Message { user: bob_id, body: "psst".into() }));
    let chat = a.wait("the direct chat", |m| m.navigations.get(seen).cloned());
    assert_ne!(chat, room);
    b.wait("chat invite", |m| m.summary(&chat).filter(|r| r.is_invite).map(drop));
    b.send(Command::JoinRoom(chat.clone()));
    b.wait("in the chat", |m| m.summary(&chat).filter(|r| !r.is_invite).map(drop));

    // /part by ID, of a room that isn't open
    b.send(Command::RoomAction(RoomAction::Leave(chat.to_string())));
    b.wait("left the chat", |m| m.summary(&chat).is_none().then_some(()));
}

fn file<'a>(events: impl Iterator<Item = &'a EventRow>, name: &str) -> Option<&'a EventRow> {
    let mut events = events;
    events.find(|e| matches!(&e.content, Content::File(media) if &*media.name == name))
}

fn caption(event: &EventRow) -> Option<String> {
    match &event.content {
        Content::File(media) => media.caption.as_ref().map(|caption| caption.plain()),
        _ => None,
    }
}

#[test]
#[ignore = "needs local homeserver"]
fn uploads_carry_captions_report_progress_and_can_be_cancelled() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let room = open_new_room(&mut a, "Files");
    join(&mut a, &mut b, &room);

    let path = a.dir.path().join("report.bin");
    std::fs::write(&path, vec![7; 3 * 1024 * 1024]).unwrap();
    let source = UploadSource::File(path);

    // Staging tells the size and the server's limit; what can't be read is left out.
    let missing = UploadSource::File(a.dir.path().join("absent.bin"));
    let pasted = UploadSource::Data { bytes: Arc::from(*b"not an image"), name: "broken.png".into() };
    a.model.expected_error = Some("absent.bin");
    a.send(Command::Attachment(AttachmentRequest::Stage { view: room.clone(), files: vec![source.clone(), missing, pasted] }));
    let (files, limit) = a.wait("staged files", |m| m.staged.clone());
    assert!(a.model.expected_error.is_none(), "the unreadable file was reported");
    assert_eq!(files.iter().map(|file| file.name.as_ref()).collect::<Vec<_>>(), ["report.bin", "broken.png"]);
    assert_eq!((&*files[0].name, files[0].size, files[0].image.is_some()), ("report.bin", 3 * 1024 * 1024, false));
    assert_eq!((&*files[1].mime, files[1].image.is_some()), ("image/png", true));
    assert!(limit.is_some_and(|limit| limit > 3 * 1024 * 1024), "{limit:?}");

    let question = say(&mut a, &room, "Where is the report?");
    let upload = Upload { caption: Some("the **report**".into()), reply_to: Some(question.clone()), ..Upload::new(source.clone()) };
    a.send(Command::Attachment(AttachmentRequest::Send(vec![upload])));
    let (sent, total) = a.wait("progress", |m| match file(m.events(&room), "report.bin")?.send {
        SendState::Uploading { sent, total } => Some((sent, total)),
        _ => None,
    });
    assert!(sent <= total);
    let received = b.wait("the file", |m| file(m.events(&room), "report.bin").filter(|e| e.event_id.is_some()).cloned());
    assert_eq!(caption(&received).as_deref(), Some("the report"));
    assert_eq!(received.reply.map(|reply| reply.event_id), Some(question));

    // Its caption can be edited, and removed, without losing the file.
    let item = a.wait("the sent file", |m| file(m.events(&room), "report.bin").filter(|e| e.send == SendState::Remote).map(|e| e.item.clone()));
    a.send(Command::Edit { item: item.clone(), body: "final report".into(), mentions: Box::new([]) });
    b.wait("new caption", |m| file(m.events(&room), "report.bin").filter(|e| caption(e).as_deref() == Some("final report")).map(drop));
    a.send(Command::Edit { item, body: "".into(), mentions: Box::new([]) });
    b.wait("no caption", |m| file(m.events(&room), "report.bin").filter(|e| caption(e).is_none()).map(drop));

    // Cancelled while it waits for the file before it: it never arrives, what follows does.
    let data = |name: &str, len: usize| Upload::new(UploadSource::Data { bytes: vec![1; len].into(), name: name.into() });
    a.send(Command::Attachment(AttachmentRequest::Send(vec![data("first.bin", 8 * 1024 * 1024), data("cancelled.bin", 1024), data("last.bin", 1024)])));
    let item = a.wait("the queued file", |m| file(m.events(&room), "cancelled.bin").map(|e| e.item.clone()));
    a.send(Command::CancelSend(item));
    a.wait("the cancelled file gone", |m| file(m.events(&room), "cancelled.bin").is_none().then_some(()));
    b.wait("the last file", |m| file(m.events(&room), "last.bin").map(drop));
    b.settle(Duration::from_millis(500));
    assert!(file(b.model.events(&room), "first.bin").is_some());
    assert!(file(b.model.events(&room), "cancelled.bin").is_none());
}
