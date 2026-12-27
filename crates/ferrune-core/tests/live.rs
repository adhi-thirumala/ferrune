//! End-to-end tests of the engine against a real homeserver.
//!
//! They need the local Tuwunel homeserver at http://localhost:6167 (server name `localhost`,
//! registration token `ferrune-dev`); every test registers fresh accounts. Run them with
//!
//! ```sh
//! cargo test -p ferrune-core --test live -- --ignored
//! ```
//!
//! and add `RUST_LOG=ferrune_core=debug,matrix_sdk=info` to see engine logs (`--nocapture`).

#[allow(dead_code, reason = "the harness is shared with the other live tests")]
mod support;

use std::{sync::Arc, time::Duration};

use ferrune_core::{
    AttachmentRequest, Command, CryptoRequest, Upload, UploadSource, Zeroizing,
    vm::{Content, DeviceTrust, InlineStyle, MediaSize, Pagination, Recovery, TimelineRow, VerificationStage},
};
use support::{Device, User, text_of};

/// Reads the account index the engine keeps next to the stores: `(user_id, store folder)`.
fn account_index(device: &Device) -> (String, String) {
    let bytes = std::fs::read(device.data_dir().join("account.json")).expect("account index");
    let index: serde_json::Value = serde_json::from_slice(&bytes).expect("account index json");
    (index["user_id"].as_str().expect("user_id").into(), index["store"].as_str().expect("store").into())
}

#[test]
#[ignore = "needs local homeserver"]
fn restore_survives_an_unavailable_keyring() {
    let alice = User::register("alice");
    let mut device = Device::login("A", &alice);
    let device_id = device.device_id();

    // Down for longer than the engine's own retries: it reports the failure and deletes nothing.
    device.restart();
    device.secrets.fail_reads(3);
    device.send(Command::Restore);
    let err = device.wait("restore failure", |m| m.restore_failed.clone());
    assert!(err.contains("NoReply"), "the keyring's error is shown: {err}");
    assert_eq!(device.model.logged_out, None, "a keyring outage isn't a logout");
    assert_eq!(account_index(&device).0, alice.id, "account index kept");
    assert_eq!(device.secrets.accounts(), std::slice::from_ref(&alice.id), "keyring entry kept");

    // Back after a brief outage: the user's retry gets through the engine's own retries.
    device.secrets.fail_reads(2);
    device.send(Command::Restore);
    device.wait("restored session", |m| m.account.clone());
    assert_eq!(device.device_id(), device_id, "same device after the retry");
}

#[test]
#[ignore = "needs local homeserver"]
fn password_login_restore_and_logout() {
    let alice = User::register("alice");
    let mut device = Device::login("A", &alice);
    assert_eq!(device.user_id(), alice.id);
    let device_id = device.device_id();

    let (user_id, store) = account_index(&device);
    assert_eq!(user_id, alice.id);
    assert_eq!(device.secrets.accounts(), std::slice::from_ref(&alice.id));
    let store_dirs = [device.data_dir().join("stores").join(&store), device.cache_dir().join("stores").join(&store)];
    assert!(store_dirs.iter().all(|dir| dir.is_dir()), "both store folders exist");

    device.restart();
    device.send(Command::Restore);
    device.wait("restored session", |m| m.account.clone());
    assert!(device.model.restoring);
    assert_eq!(device.device_id(), device_id, "restore keeps the device");
    device.wait("sync running after restore", |m| (m.sync == Some(ferrune_core::SyncStatus::Running)).then_some(()));

    device.send(Command::Logout);
    let reason = device.wait("logout", |m| m.logged_out.clone());
    assert_eq!(reason, None);
    assert!(device.secrets.accounts().is_empty(), "keyring entry deleted");
    assert!(!device.data_dir().join("account.json").exists(), "account index deleted");
    assert!(store_dirs.iter().all(|dir| !dir.exists()), "store folders deleted");

    device.restart();
    device.send(Command::Restore);
    assert_eq!(device.wait("restore after logout", |m| m.logged_out.clone()), None);
}

#[test]
#[ignore = "needs local homeserver"]
fn encrypted_dm_conversation() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);

    let room = bob.create_dm(&alice);
    let room_ref = room.as_str();

    // The invite shows up in Alice's list; joining turns it into a joined, encrypted DM.
    a.wait("invite with its preview", |m| {
        m.summary(room_ref).filter(|r| r.is_invite && r.latest.as_ref().is_some_and(|l| l.text.contains("invited you")))
            .map(drop)
    });
    a.send(Command::JoinRoom(Arc::from(room_ref)));
    a.wait("joined DM", |m| m.summary(room_ref).filter(|r| !r.is_invite && r.encrypted && r.is_dm).map(drop));
    b.wait("Bob's DM", |m| m.summary(room_ref).filter(|r| r.is_dm && r.encrypted).map(drop));

    // Bob writes while Alice has the room closed: her list shows the preview and an unread count.
    b.send(Command::OpenRoom(Arc::from(room_ref)));
    b.wait("Alice joined, as Bob sees it", |m| m.room.as_ref().filter(|d| d.joined_members == 2).map(drop));
    b.send(Command::Send { body: "Hello **Alice**".into(), reply_to: None, mentions: Box::new([]) });
    let summary = a.wait("preview of Bob's message", |m| {
        m.summary(room_ref).filter(|r| r.latest.as_ref().is_some_and(|l| &*l.text == "Hello Alice")).cloned()
    });
    assert_eq!(summary.latest.as_ref().unwrap().sender, None, "DM previews have no sender");
    a.wait("unread count", |m| m.summary(room_ref).filter(|r| r.unread_messages > 0 && r.is_unread()).map(drop));

    // Alice opens the room: the message decrypts and keeps its markdown formatting.
    a.send(Command::OpenRoom(Arc::from(room_ref)));
    let hello = a.wait("decrypted message", |m| m.message(room_ref, "Hello Alice").cloned());
    let Content::Text { body, .. } = &hello.content else { unreachable!() };
    assert!(
        body.blocks.iter().any(|b| matches!(b, ferrune_core::vm::Block::Paragraph(inline)
            if inline.spans.iter().any(|s| s.style == InlineStyle::Bold))),
        "markdown became bold: {body:?}"
    );
    assert!(!hello.own);
    let hello_id = hello.event_id.clone().unwrap();
    assert!(
        a.model.events(room_ref).all(|e| !matches!(e.content, Content::Undecryptable { .. })),
        "nothing left undecryptable"
    );

    a.send(Command::MarkRead);
    a.wait("unread cleared", |m| m.summary(room_ref).filter(|r| r.unread_messages == 0 && !r.is_unread()).map(drop));

    // Reply.
    a.send(Command::Send { body: "Hi Bob".into(), reply_to: Some(Arc::from(&*hello_id)), mentions: Box::new([]) });
    let reply = b.wait("reply", |m| {
        m.message(room_ref, "Hi Bob").filter(|e| e.reply.as_ref().is_some_and(|r| r.text.is_some())).cloned()
    });
    let quoted = reply.reply.unwrap();
    assert_eq!(&*quoted.event_id, &*hello_id);
    assert_eq!(quoted.text.as_deref(), Some("Hello Alice"));

    // Edit.
    let mine = b.model.by_event_id(room_ref, &hello_id).unwrap().item.clone();
    b.send(Command::Edit { item: mine, body: "Hello again".into(), mentions: Box::new([]) });
    a.wait("edit", |m| {
        m.by_event_id(room_ref, &hello_id).filter(|e| e.edited && text_of(e).as_deref() == Some("Hello again")).map(drop)
    });

    // Reaction toggles on and off.
    let theirs = a.model.by_event_id(room_ref, &hello_id).unwrap().item.clone();
    a.send(Command::React { item: theirs.clone(), key: "👍".into() });
    let reaction = b.wait("reaction", |m| {
        m.by_event_id(room_ref, &hello_id).and_then(|e| e.reactions.iter().find(|r| &*r.key == "👍").cloned())
    });
    assert_eq!(reaction.count, 1);
    assert_eq!(&*reaction.senders[0], alice.id);
    assert!(!reaction.mine);
    a.wait("own reaction", |m| m.by_event_id(room_ref, &hello_id).filter(|e| e.reactions.iter().any(|r| r.mine)).map(drop));
    a.send(Command::React { item: theirs, key: "👍".into() });
    b.wait("reaction removed", |m| m.by_event_id(room_ref, &hello_id).filter(|e| e.reactions.is_empty()).map(drop));

    // Redaction.
    let mine = b.model.by_event_id(room_ref, &hello_id).unwrap().item.clone();
    b.send(Command::Redact { item: mine, reason: None });
    a.wait("redaction", |m| m.by_event_id(room_ref, &hello_id).filter(|e| matches!(e.content, Content::Redacted)).map(drop));

    // Typing notifications.
    a.send(Command::Typing(true));
    b.wait("Alice typing", |m| m.typing.get(room_ref).filter(|t| t.names.len() == 1).map(drop));
    a.send(Command::Typing(false));
    b.wait("Alice stopped typing", |m| m.typing.get(room_ref).filter(|t| t.names.is_empty()).map(drop));

    // An encrypted file upload that Bob downloads and decrypts.
    let payload = b"ferrune attachment \x00\x01\x02 bytes".repeat(64);
    let path = a.dir.path().join("notes.txt");
    std::fs::write(&path, &payload).unwrap();
    a.send(Command::Attachment(AttachmentRequest::Send(vec![Upload::new(UploadSource::File(path))])));
    let media = b.wait("file message", |m| {
        m.events(room_ref).find_map(|e| match &e.content {
            Content::File(file) if &*file.name == "notes.txt" && e.event_id.is_some() => Some(file.clone()),
            _ => None,
        })
    });
    assert_eq!(media.size, Some(payload.len() as u64));
    let key = media.source.key().clone();
    b.send(Command::Media { media: media.source, size: MediaSize::Original });
    let bytes = b.wait("downloaded file", |m| m.media.get(&key).cloned()).expect("download succeeds");
    assert_eq!(&*bytes, &payload[..]);

    // Enough history that a new device has to page back through it.
    for i in 0..30 {
        b.send(Command::Send { body: format!("message {i}").into(), reply_to: None, mentions: Box::new([]) });
    }
    a.wait("last message", |m| m.message(room_ref, "message 29").map(drop));
    let sent: Vec<_> = (0..30).map(|i| format!("message {i}")).collect();
    let received: Vec<_> =
        a.model.events(room_ref).filter_map(text_of).filter(|text| text.starts_with("message ")).collect();
    assert_eq!(received, sent, "messages arrive in the order they were sent");
    assert!(
        a.model.events(room_ref).all(|e| !matches!(e.content, Content::Undecryptable { .. })),
        "everything decrypts"
    );

    let mut a2 = Device::login("alice 2", &alice);
    a2.wait("room on the new device", |m| m.summary(room_ref).map(drop));
    a2.send(Command::OpenRoom(Arc::from(room_ref)));
    a2.wait("initial timeline", |m| m.timelines.get(room_ref).map(drop));
    let mut pages = 0;
    while a2.model.pagination.get(room_ref) != Some(&Pagination::ReachedStart) {
        a2.send(Command::Paginate);
        pages += 1;
        assert!(pages < 20, "pagination never reached the start");
        a2.wait("page loaded", |m| {
            matches!(m.pagination.get(room_ref), Some(Pagination::Idle | Pagination::ReachedStart)).then_some(())
        });
        a2.settle(Duration::from_millis(300));
    }
    assert!(a2.model.rows(room_ref).any(|r| matches!(r, TimelineRow::Start)), "timeline start row");
    assert!(
        a2.model.events(room_ref).any(|e| matches!(&e.content, Content::State { text, .. } if text.contains("created the room"))),
        "room creation reached"
    );
    let messages = a2
        .model
        .events(room_ref)
        .filter(|e| matches!(e.content, Content::Text { .. } | Content::Undecryptable { .. } | Content::File(_)))
        .count();
    assert!(messages >= 32, "all messages paged in, got {messages}");
}

#[test]
#[ignore = "needs local homeserver"]
fn recovery_verifies_a_new_device() {
    let alice = User::register("alice");
    let mut a = Device::login("A", &alice);
    // The first device bootstraps cross-signing and trusts itself.
    a.wait("cross-signing bootstrapped", |m| (m.security.trust == DeviceTrust::Verified).then_some(()));

    a.send(Command::EnableRecovery);
    let key = a.wait("recovery key", |m| m.recovery_keys.first().cloned());
    a.wait("recovery enabled", |m| {
        (m.security.recovery == Recovery::Enabled && m.security.backup_enabled).then_some(())
    });

    let mut b = Device::login("B", &alice);
    b.wait("new device unverified", |m| {
        (m.security.trust == DeviceTrust::Unverified && m.security.recovery == Recovery::Incomplete).then_some(())
    });
    b.send(Command::Recover(Zeroizing::new(format!(" {} ", *key))));
    b.wait("recovered", |m| {
        (m.security.trust == DeviceTrust::Verified && m.security.recovery == Recovery::Enabled).then_some(())
    });
    assert!(b.model.notices.iter().any(|n| n.contains("verified")));
}

#[test]
#[ignore = "needs local homeserver"]
fn sas_self_verification() {
    let alice = User::register("alice");
    let mut a = Device::login("A", &alice);
    a.wait("cross-signing bootstrapped", |m| (m.security.trust == DeviceTrust::Verified).then_some(()));
    let mut b = Device::login("B", &alice);
    b.wait("new device unverified with another device to ask", |m| {
        (m.security.trust == DeviceTrust::Unverified && m.security.has_other_devices).then_some(())
    });

    b.send(Command::VerifyThisDevice);
    b.wait("request sent", |m| m.verification.clone());
    let (peer, device) = a.wait("incoming request", |m| match &m.verification {
        Some(v) => match &v.stage {
            VerificationStage::Incoming { device, .. } => Some((v.peer.clone(), device.clone())),
            _ => None,
        },
        None => None,
    });
    assert_eq!(&*peer.user, alice.id);
    assert!(peer.own);
    assert_eq!(&*device, b.device_id());

    // Both sides can use codes too, so the emoji wait for someone to pick them.
    a.send(Command::AcceptVerification);
    for device in [&mut a, &mut b] {
        device.wait("choice of method", |m| matches!(m.stage(), Some(VerificationStage::Choose { emoji: true, .. })).then_some(()));
    }
    b.send(Command::Crypto(CryptoRequest::CompareEmoji));
    let emoji = |m: &support::Model| match m.stage() {
        Some(VerificationStage::Emoji(emoji)) => Some(emoji.clone()),
        _ => None,
    };
    let a_emoji = a.wait("emoji on A", emoji);
    let b_emoji = b.wait("emoji on B", emoji);
    assert_eq!(a_emoji, b_emoji);
    assert_eq!(a_emoji.len(), 7);

    a.send(Command::ConfirmEmoji);
    b.send(Command::ConfirmEmoji);
    a.wait("A done", |m| (m.stage() == Some(&VerificationStage::Done)).then_some(()));
    b.wait("B done", |m| (m.stage() == Some(&VerificationStage::Done)).then_some(()));
    b.wait("B verified", |m| (m.security.trust == DeviceTrust::Verified).then_some(()));
}
