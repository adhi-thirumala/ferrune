//! End-to-end tests of the room files browser and the chat export against the local homeserver.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test history -- --ignored
//! ```

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ferrune_core::{
    AttachmentRequest, Command, ExportFormat, ExportOptions, ExportRange, ExportState, FileKind, FileTab, FilesState,
    HistoryRequest, JoinRule, Landing, MessageBody, NewRoom, RoomFiles, Upload, UploadSource,
    vm::{Content, ItemKey},
};
use matrix_sdk::{
    Client, Room,
    ruma::{RoomId, events::room::message::RoomMessageEventContent},
};
use serde_json::{Value, json};
use support::{Device, User};

/// A 1×1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D, 0x49, 0x48, 0x44, 0x52, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0,
    0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0, 0x1F, 0, 5, 0, 1,
    0xFF, 0x56, 0xC7, 0x2F, 0x0D, 0, 0, 0, 0, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn open_room(device: &mut Device, name: &str, encrypted: bool) -> Arc<str> {
    device.send(Command::CreateRoom(NewRoom {
        name: name.into(),
        topic: "Plans & <b>plots</b>".into(),
        join_rule: JoinRule::Invite,
        encrypted,
        space: false,
        parent: None,
        invite: Box::new([]),
    }));
    let room = device.wait("the new room", |m| m.navigations.last().cloned());
    device.send(Command::OpenRoom(room.clone()));
    device.wait("its details", |m| m.room.as_ref().filter(|d| d.id == room && d.encrypted == encrypted).map(drop));
    room
}

fn attach(device: &mut Device, room: &str, name: &str, bytes: &[u8]) {
    let sent = |m: &support::Model| m.events(room).filter(|e| e.event_id.is_some()).count();
    let before = sent(&device.model);
    let upload = Upload::new(UploadSource::Data { bytes: bytes.into(), name: name.into() });
    device.send(Command::Attachment(AttachmentRequest::Send(vec![upload])));
    device.wait("the attachment to be sent", |m| (sent(m) > before).then_some(()));
}

fn say(device: &mut Device, room: &str, body: &str) -> (Arc<str>, ItemKey) {
    device.send(Command::Send { body: body.into(), reply_to: None, mentions: Box::new([]) });
    device.wait("the message to be sent", |m| {
        m.message(room, body).map(|e| (e.event_id.clone().expect("sent"), e.item.clone()))
    })
}

/// Waits until no search is running, asking for more of `tab` until everything is listed.
fn all_files(device: &mut Device, tab: FileTab) -> RoomFiles {
    loop {
        let files = device.wait("files", |m| m.files.clone().filter(|f| f.state != FilesState::Loading));
        match files.state {
            FilesState::End => return files,
            FilesState::Failed(err) => panic!("files failed: {err}"),
            _ => {}
        }
        device.model.files = None;
        device.send(Command::History(HistoryRequest::MoreFiles(tab)));
    }
}

fn names(files: &RoomFiles, tab: FileTab) -> Vec<String> {
    files.tab(tab).iter().map(|f| f.media.name.to_string()).collect()
}

fn browse(encrypted: bool) {
    let alice = User::register("alice");
    let mut a = Device::login("alice", &alice);
    let room = open_room(&mut a, "Files", encrypted);
    // More than a page of either kind, between other messages.
    for i in 0..45 {
        attach(&mut a, &room, &format!("photo-{i:02}.png"), PNG);
        if i % 9 == 0 {
            attach(&mut a, &room, &format!("notes-{i:02}.txt"), b"notes");
            say(&mut a, &room, &format!("message {i}"));
        }
    }

    a.send(Command::History(HistoryRequest::OpenFiles(room.clone())));
    // The last photo may still be on its way back from the server, and then arrives live.
    let first = a.wait("the first page, newest first", |m| {
        let files = m.files.as_ref().filter(|f| f.state != FilesState::Loading)?;
        files.media.front().filter(|f| &*f.media.name == "photo-44.png").map(|_| files.clone())
    });
    assert!(first.media.len() >= 40, "a page of media, got {}", first.media.len());
    let files = all_files(&mut a, FileTab::Media);
    let expected: Vec<_> = (0..45).rev().map(|i| format!("photo-{i:02}.png")).collect();
    assert_eq!(names(&files, FileTab::Media), expected, "each photo once, newest first");
    assert_eq!(names(&files, FileTab::Files), ["notes-36.txt", "notes-27.txt", "notes-18.txt", "notes-09.txt", "notes-00.txt"]);
    let photo = &files.media[0];
    assert_eq!((photo.kind, &*photo.sender), (FileKind::Image, alice.id.as_str()));
    assert_eq!((photo.media.width, photo.media.size), (Some(1), Some(PNG.len() as u64)));

    // New files turn up by themselves.
    attach(&mut a, &room, "late.png", PNG);
    let late = a.wait("the new file", |m| m.files.as_ref()?.media.front().filter(|f| &*f.media.name == "late.png").cloned());

    // And go once deleted, whether they were just sent or found in the past.
    for event in [&late.event, &files.media[1].event] {
        let item = a.model.by_event_id(&room, event).expect("still in the timeline").item.clone();
        a.send(Command::Redact { item, reason: None });
        a.wait("the file to go", |m| m.files.as_ref().filter(|f| f.media.iter().all(|f| f.event != *event)).map(drop));
    }
    let left = a.model.files.as_ref().expect("files");
    assert_eq!((left.media.len(), left.files.len()), (44, 5));

    // A session that has nothing cached finds the same. In the encrypted room it has no keys.
    if encrypted {
        return;
    }
    let mut fresh = Device::login("alice again", &alice);
    fresh.wait("the room", |m| m.summary(&room).map(drop));
    fresh.send(Command::OpenRoom(room.clone()));
    fresh.send(Command::Paginate);
    fresh.wait("the newest messages", |m| m.events(&room).next().map(drop));
    fresh.send(Command::History(HistoryRequest::OpenFiles(room.clone())));
    let files = all_files(&mut fresh, FileTab::Files);
    assert_eq!((files.media.len(), files.files.len()), (44, 5), "redacted files stay gone");

    // Showing the oldest in the chat loads the history around it.
    let oldest = files.media.last().expect("photos").event.clone();
    assert!(fresh.model.by_event_id(&room, &oldest).is_none(), "the timeline doesn't reach back to it");
    fresh.send(Command::JumpTo { room: room.clone(), event: oldest.clone() });
    let shown = fresh.wait("the history around it", |m| {
        let landed = matches!(&m.shown.landing, Some(Landing::Event { event, .. }) if *event == oldest);
        m.by_event_id(&room, &oldest).filter(|_| landed).map(|e| e.content.clone())
    });
    assert!(matches!(shown, Content::Image(media) if &*media.name == "photo-00.png"));
}

#[test]
#[ignore = "needs local homeserver"]
fn files_of_an_unencrypted_room() {
    browse(false);
}

#[test]
#[ignore = "needs local homeserver"]
fn files_of_an_encrypted_room() {
    browse(true);
}

/// Exports and waits for the end.
fn export(device: &mut Device, options: ExportOptions) -> ExportState {
    device.model.exports.clear();
    device.send(Command::History(HistoryRequest::Export(options)));
    device.wait("the export", |m| {
        m.exports.iter().find(|s| !matches!(s, ExportState::Reading { .. } | ExportState::Writing { .. })).cloned()
    })
}

fn listing(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> =
        std::fs::read_dir(folder).expect("folder").map(|e| e.expect("entry").file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// Sends raw content as a second session of the user, for what the engine wouldn't send.
async fn send_raw(room: &Room, kind: &str, content: Value) -> String {
    room.send_raw(kind, content).await.expect("raw event").response.event_id.to_string()
}

const HOSTILE: &str = "<script>alert('xss')</script><img src=x onerror=alert(1)>";

/// A room with some of everything, hostile parts included. Returns its ID.
fn eventful_room(a: &mut Device, alice: &User, encrypted: bool) -> Arc<str> {
    let room = open_room(a, "Plans <script>alert(0)</script>", encrypted);
    let (root, _) = say(a, &room, "Who brings the cake?");
    let (typo, item) = say(a, &room, "I wil");
    a.send(Command::Edit { item, body: "I will bring it".into(), mentions: Box::new([]) });
    a.wait("the edit", |m| m.by_event_id(&room, &typo).filter(|e| e.edited).map(drop));
    a.send(Command::Send { body: "Thanks!".into(), reply_to: Some(typo.clone()), mentions: Box::new([]) });
    a.wait("the reply", |m| m.message(&room, "Thanks!").map(drop));
    let item = a.model.by_event_id(&room, &root).expect("root").item.clone();
    a.send(Command::React { item, key: "🎂".into() });
    a.wait("the reaction", |m| m.by_event_id(&room, &root).filter(|e| !e.reactions.is_empty()).map(drop));
    let (_, item) = say(a, &room, "a regrettable secret");
    a.send(Command::Redact { item, reason: None });
    a.wait("the deletion", |m| m.message(&room, "a regrettable secret").is_none().then_some(()));
    a.send(Command::OpenThread(root.clone()));
    a.send(Command::Thread(Box::new(Command::Send { body: "Chocolate, please".into(), reply_to: None, mentions: Box::new([]) })));
    a.wait("the thread reply", |m| m.by_event_id(&room, &root).filter(|e| e.thread.is_some()).map(drop));
    a.send(Command::Send { body: MessageBody::plain(HOSTILE), reply_to: None, mentions: Box::new([]) });
    a.wait("the hostile message", |m| m.message(&room, HOSTILE).filter(|e| e.event_id.is_some()).map(drop));
    attach(a, &room, "cake.png", PNG);
    attach(a, &room, "../../..\\\"><script>alert(2)</script>.png", PNG);
    attach(a, &room, "recipe.txt", b"flour, eggs");

    if !encrypted {
        let id = RoomId::parse(&*room).expect("room id");
        alice.with_client(async |client: &Client| {
            client.sync_once(Default::default()).await.expect("sync");
            let room = client.get_room(&id).expect("room");
            client.account().set_display_name(Some("Alice <img src=x onerror=alert(3)>")).await.expect("name");
            let formatted = "<b onmouseover=alert(4)>bold</b> <a href=\"javascript:alert(5)\">link</a> \
                             <a href=\"https://example.org/?q='&quot;\">fine</a><script>alert(6)</script>";
            room.send(RoomMessageEventContent::text_html("formatted fallback", formatted)).await.expect("formatted");
            room.send(RoomMessageEventContent::text_plain("<img src=x onerror=alert(7)> as plain text")).await.expect("plain");
            send_raw(&room, "m.room.message", json!({
                "msgtype": "m.location", "body": "The <b>bakery</b>", "geo_uri": "geo:51.5,-0.25;u=20",
            })).await;
            let poll = send_raw(&room, "org.matrix.msc3381.poll.start", json!({
                "org.matrix.msc1767.text": "Which cake?",
                "org.matrix.msc3381.poll.start": {
                    "kind": "org.matrix.msc3381.poll.disclosed", "max_selections": 1,
                    "question": { "org.matrix.msc1767.text": "Which cake?" },
                    "answers": [
                        { "id": "1", "org.matrix.msc1767.text": "Carrot <script>" },
                        { "id": "2", "org.matrix.msc1767.text": "Lemon" },
                    ],
                },
            })).await;
            send_raw(&room, "org.matrix.msc3381.poll.response", json!({
                "org.matrix.msc3381.poll.response": { "answers": ["2"] },
                "m.relates_to": { "rel_type": "m.reference", "event_id": poll },
            })).await;
            send_raw(&room, "m.room.encrypted", json!({
                "algorithm": "m.megolm.v1.aes-sha2", "ciphertext": "AwgAEnAC", "device_id": "GONE",
                "sender_key": "x", "session_id": "nobody-has-this",
            })).await;
        });
        a.wait("everything to arrive", |m| {
            m.events(&room).any(|e| matches!(e.content, Content::Undecryptable { .. })).then_some(())
        });
    }
    room
}

#[test]
#[ignore = "needs local homeserver"]
fn exports_every_format_and_defuses_hostile_content() {
    let alice = User::register("alice");
    let mut a = Device::login("alice", &alice);
    let room = eventful_room(&mut a, &alice, false);
    let out = tempfile::tempdir().expect("folder");
    let options = |format, name: &str| ExportOptions {
        room: room.clone(),
        format,
        range: ExportRange::Beginning,
        attachments: Some(8 << 20),
        destination: out.path().join(name),
        hour_24: true,
    };

    let state = export(&mut a, options(ExportFormat::Html, "web"));
    let ExportState::Done { path, attachments: 3, skipped: 0, .. } = state else { panic!("{state:?}") };
    assert_eq!(path, out.path().join("web"));
    assert_eq!(listing(&path), ["attachments", "messages.html"]);
    let files = listing(&path.join("attachments"));
    assert_eq!(files.len(), 3, "{files:?}");
    assert!(files.iter().all(|name| !name.contains(['/', '\\', '<', '"'])), "{files:?}");
    let html = std::fs::read_to_string(path.join("messages.html")).expect("page");
    if let Some(keep) = std::env::var_os("FERRUNE_KEEP_EXPORT") {
        let keep = PathBuf::from(keep);
        std::fs::create_dir_all(keep.join("attachments")).expect("folder");
        std::fs::write(keep.join("messages.html"), &html).expect("copy");
        for name in &files {
            std::fs::copy(path.join("attachments").join(name), keep.join("attachments").join(name)).expect("copy");
        }
    }
    let lower = html.to_lowercase();
    assert!(!lower.contains("<script"), "no scripts, whoever wrote them");
    for tag in html.split('<').skip(1).filter_map(|tag| tag.split('>').next()) {
        // Quoted values and what is around them, by turns.
        let parts: Vec<_> = tag.split('"').collect();
        assert!(parts.iter().step_by(2).all(|names| !names.contains(" on")), "an event handler: <{tag}>");
        for pair in parts.windows(2).filter(|pair| pair[0].ends_with("href=") || pair[0].ends_with("src=")) {
            let safe = ["#m", "attachments/", "https://"].iter().any(|start| pair[1].starts_with(start));
            assert!(safe && !pair[1].contains("/.."), "an address out of the export: <{tag}>");
        }
    }
    for expected in [
        "Who brings the cake?", "I will bring it", "(edited)", "Thanks!", "🎂", "Message deleted", "1 reply in thread",
        "Chocolate, please", "In the thread of", "&lt;script&gt;alert(&#39;xss&#39;)", "&lt;img src=x onerror=alert(7)&gt; as plain text", "<b>bold</b>", "Which cake?", "Lemon",
        "Unable to decrypt", "Alice &lt;img src=x onerror=alert(3)&gt;", "created the room", "cake.png",
        "The &lt;b&gt;bakery", "mlat=51.5&amp;mlon=-0.25", "https://example.org/?q=", "Content-Security-Policy",
    ] {
        assert!(html.contains(expected), "missing {expected:?}");
    }
    assert!(!html.contains("regrettable") && !html.contains(">I wil<"), "deleted and replaced text is gone");
    assert!(html.find("Who brings").unwrap() < html.find("Thanks!").unwrap(), "oldest first");

    let state = export(&mut a, options(ExportFormat::Text, "text"));
    let ExportState::Done { path, .. } = state else { panic!("{state:?}") };
    let text = std::fs::read_to_string(path.join("messages.txt")).expect("text");
    for expected in [": Who brings the cake?\n", "I will bring it (edited)", "[In reply to ", "[Reactions: 🎂 ", "[Replies in thread: 1]", "[Message deleted]", "[Image: cake.png", "- Lemon (1 vote)", "[Location: 51.5, -0.25] The <b>bakery</b>"] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }

    let state = export(&mut a, options(ExportFormat::Json, "json"));
    let ExportState::Done { path, messages, .. } = state else { panic!("{state:?}") };
    let json: Value = serde_json::from_slice(&std::fs::read(path.join("messages.json")).expect("json")).expect("valid JSON");
    assert_eq!(json["room_id"], *room);
    let list = json["messages"].as_array().expect("messages");
    assert_eq!(list.iter().filter(|m| m.get("state_key").is_none()).count() as u64, messages);
    let find = |text: &str| list.iter().find(|m| m["text"] == text).unwrap_or_else(|| panic!("no {text:?} in {json:#}"));
    let root = find("Who brings the cake?");
    assert_eq!(root["reactions"], json!([{ "key": "🎂", "senders": [alice.id] }]));
    assert_eq!(find("Thanks!")["reply_to"], find("I will bring it")["event_id"]);
    assert!(find("I will bring it")["edited"].is_string());
    assert_eq!(find("Chocolate, please")["thread"], root["event_id"]);
    assert_eq!(find(HOSTILE)["content"]["body"], HOSTILE);
    let recipe = list.iter().find(|m| m["content"]["body"] == "recipe.txt").expect("the attachment");
    let recipe = path.join(recipe["attachment"].as_str().expect("a path"));
    assert_eq!(std::fs::read(recipe).expect("the file"), b"flour, eggs");
    assert_eq!(listing(out.path()), ["json", "text", "web"], "nothing temporary stays");
}

#[test]
#[ignore = "needs local homeserver"]
fn export_ranges_limits_and_encrypted_rooms() {
    let alice = User::register("alice");
    let mut a = Device::login("alice", &alice);
    let room = eventful_room(&mut a, &alice, true);
    let out = tempfile::tempdir().expect("folder");
    let options = ExportOptions {
        room: room.clone(),
        format: ExportFormat::Json,
        range: ExportRange::Beginning,
        attachments: None,
        destination: out.path().join("all.json"),
        hour_24: true,
    };
    let read = |path: &Path| -> Vec<Value> {
        let json: Value = serde_json::from_slice(&std::fs::read(path).expect("export")).expect("valid JSON");
        json["messages"].as_array().expect("messages").clone()
    };

    // One file, replacing the old one.
    std::fs::write(&options.destination, "old").expect("old file");
    let state = export(&mut a, options.clone());
    let ExportState::Done { path, attachments: 0, skipped: 0, .. } = state else { panic!("{state:?}") };
    let all = read(&path);
    let texts: Vec<_> = all.iter().filter_map(|m| m["text"].as_str()).collect();
    assert!(texts.contains(&"I will bring it") && texts.contains(&HOSTILE), "decrypted: {texts:#?}");
    assert_eq!(all[0]["type"], "m.room.create", "back to the beginning");

    let last = ExportOptions { range: ExportRange::Last(2), destination: out.path().join("last.json"), ..options.clone() };
    let state = export(&mut a, last);
    let ExportState::Done { path, messages: 2, .. } = state else { panic!("{state:?}") };
    let ids = |list: &[Value]| list.iter().map(|m| m["event_id"].clone()).collect::<Vec<_>>();
    assert_eq!(ids(&read(&path)), ids(&all[all.len() - 2..]));

    let oldest = all[all.len() - 5]["event_id"].as_str().expect("id").into();
    let since = ExportOptions { range: ExportRange::Since(oldest), destination: out.path().join("since.json"), ..options.clone() };
    let state = export(&mut a, since);
    let ExportState::Done { path, .. } = state else { panic!("{state:?}") };
    assert_eq!(ids(&read(&path)), ids(&all[all.len() - 5..]));

    // Room for the recipe only: the pictures are bigger. An existing folder is left alone.
    std::fs::create_dir(out.path().join("small")).expect("folder");
    let small = ExportOptions { attachments: Some(20), destination: out.path().join("small"), ..options.clone() };
    let state = export(&mut a, small);
    let ExportState::Done { path, attachments: 1, skipped: 2, .. } = state else { panic!("{state:?}") };
    assert_eq!(path, out.path().join("small (2)"));
    let files = listing(&path.join("attachments"));
    assert!(files.len() == 1 && files[0].ends_with("recipe.txt"), "{files:?}");
    assert_eq!(std::fs::read(path.join("attachments").join(&files[0])).expect("file"), b"flour, eggs", "decrypted");

    let state = export(&mut a, ExportOptions { destination: "/nonexistent/x.json".into(), ..options });
    assert!(matches!(state, ExportState::Failed(_)), "{state:?}");
}

#[test]
#[ignore = "needs local homeserver"]
fn cancelled_exports_leave_nothing() {
    let alice = User::register("alice");
    let mut a = Device::login("alice", &alice);
    let room = open_room(&mut a, "Long", false);
    for i in 0..30 {
        attach(&mut a, &room, &format!("big-{i}.bin"), &vec![i; 300_000]);
    }
    let out = tempfile::tempdir().expect("folder");
    let options = ExportOptions {
        room,
        format: ExportFormat::Html,
        range: ExportRange::Beginning,
        attachments: Some(1 << 30),
        destination: out.path().join("export"),
        hour_24: true,
    };
    a.send(Command::History(HistoryRequest::Export(options.clone())));
    a.wait("writing to start", |m| m.exports.iter().any(|s| matches!(s, ExportState::Writing { .. })).then_some(()));
    assert!(!listing(out.path()).is_empty(), "the export is under way");
    a.send(Command::History(HistoryRequest::CancelExport));
    a.wait("the end", |m| m.exports.contains(&ExportState::Cancelled).then_some(()));
    assert_eq!(listing(out.path()), Vec::<String>::new());

    // Signing out stops one too.
    a.model.exports.clear();
    a.send(Command::History(HistoryRequest::Export(options)));
    a.wait("writing to start", |m| m.exports.iter().any(|s| matches!(s, ExportState::Writing { .. })).then_some(()));
    a.send(Command::Logout);
    a.wait("the sign-out", |m| m.logged_out.as_ref().map(drop));
    a.settle(Duration::from_millis(100));
    assert_eq!(listing(out.path()), Vec::<String>::new());
}
