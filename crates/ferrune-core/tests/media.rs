//! End-to-end tests of voice messages and media sent with thumbnails, against the local
//! homeserver.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test media -- --ignored
//! ```

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::sync::Arc;

use ferrune_core::{
    AttachmentRequest, Command, JoinRule, NewRoom, SaveState, Upload, UploadSource, VOICE_RATE, VoiceMessage, VoiceRequest,
    vm::{Content, EventRow, Media, MediaSize, TimelineRow},
};
use support::{Device, User};

const SECONDS: u32 = 2;

/// A recording whose first half is silent.
fn recording() -> Vec<u8> {
    let samples: Vec<u8> = (0..VOICE_RATE * SECONDS)
        .map(|i| if i < VOICE_RATE { 0 } else { ((f64::from(i) * 0.05).sin() * 12_000.0) as i16 })
        .flat_map(i16::to_le_bytes)
        .collect();
    let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    wav.extend(VOICE_RATE.to_le_bytes());
    wav.extend((VOICE_RATE * 2).to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend((samples.len() as u32).to_le_bytes());
    wav.extend(samples);
    wav
}

fn encode(device: &mut Device) -> VoiceMessage {
    device.send(Command::EncodeVoice { id: "draft".into(), wav: recording() });
    device.wait("encoded recording", |m| m.encoded.get("draft").cloned()).expect("encodes")
}

/// Alice and Bob joined in a new room, which both have open.
fn shared_room(encrypted: bool) -> (Device, Device, Arc<str>) {
    let (alice, bob) = (User::register("alice"), User::register("bob"));
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    a.send(Command::CreateRoom(NewRoom {
        name: "Media".into(),
        topic: String::new(),
        join_rule: JoinRule::Invite,
        encrypted,
        space: false,
        parent: None,
        invite: Box::new([bob.id.as_str().into()]),
    }));
    let room = a.wait("new room", |m| m.navigations.first().cloned());
    b.wait("invite", |m| m.summary(&room).filter(|r| r.is_invite).map(drop));
    b.send(Command::JoinRoom(room.clone()));
    b.wait("joined", |m| m.summary(&room).filter(|r| !r.is_invite).map(drop));
    a.send(Command::OpenRoom(room.clone()));
    b.send(Command::OpenRoom(room.clone()));
    a.wait("room details", |m| m.room.as_ref().filter(|d| d.id == room && d.encrypted == encrypted && d.joined_members == 2).map(drop));
    b.wait("room details", |m| m.room.as_ref().filter(|d| d.id == room && d.encrypted == encrypted).map(drop));
    (a, b, room)
}

/// The sent (not echoed) voice message among `events`.
fn voice_in<'a>(mut events: impl Iterator<Item = &'a EventRow>) -> Option<(EventRow, Media)> {
    events.find_map(|event| match &event.content {
        Content::Audio(media) if media.voice.is_some() && event.event_id.is_some() => Some((event.clone(), media.clone())),
        _ => None,
    })
}

fn assert_voice(media: &Media) {
    assert_eq!(media.duration_ms, Some(u64::from(SECONDS) * 1000));
    assert_eq!(media.mime.as_deref(), Some("audio/ogg"));
    let waveform = media.voice.as_deref().expect("a voice message");
    assert_eq!(waveform.len(), 100);
    assert!(waveform[..50].iter().all(|l| *l == 0.0), "the first half is silent: {waveform:?}");
    assert!(waveform[50..].iter().all(|l| (0.9..=1.0).contains(l)), "the second half is loud: {waveform:?}");
}

fn round_trip(encrypted: bool) {
    let (mut a, mut b, room) = shared_room(encrypted);
    let voice = encode(&mut a);
    b.send(Command::Send { body: "Say something".into(), reply_to: None, mentions: Box::new([]) });
    let question = a.wait("Bob's message", |m| m.message(&room, "Say something").and_then(|e| e.event_id.clone()));

    a.send(Command::Voice(VoiceRequest::Send { voice: voice.clone(), reply_to: Some(question.clone()) }));
    let (event, media) = b.wait("voice message", |m| voice_in(m.events(&room)));
    assert_voice(&media);
    assert_eq!(event.reply.expect("sent as a reply").event_id, question);

    b.send(Command::LoadPlayback(Some(media.source.clone())));
    let played = b.wait("audio to play", |m| m.playback.get(media.source.key()).cloned()).expect("downloads");
    assert_eq!(played, voice.ogg, "arrives as recorded, decrypted");
}

#[test]
#[ignore = "needs local homeserver"]
fn voice_message_in_an_encrypted_room() {
    round_trip(true);
}

#[test]
#[ignore = "needs local homeserver"]
fn voice_message_in_an_unencrypted_room() {
    round_trip(false);
}

#[test]
#[ignore = "needs local homeserver"]
fn voice_message_in_a_thread() {
    let (mut a, mut b, room) = shared_room(true);
    a.send(Command::Send { body: "Root".into(), reply_to: None, mentions: Box::new([]) });
    let root = a.wait("root", |m| m.message(&room, "Root").and_then(|e| e.event_id.clone()));
    a.send(Command::OpenThread(root.clone()));
    a.wait("thread", |m| m.thread_timelines.get(&root).map(drop));
    let voice = encode(&mut a);
    a.send(Command::Thread(Box::new(Command::Voice(VoiceRequest::Send { voice, reply_to: None }))));

    b.wait("root", |m| m.message(&room, "Root").map(drop));
    b.send(Command::OpenThread(root.clone()));
    let (_, media) = b.wait("voice message in the thread", |m| {
        voice_in(m.thread_timelines.get(&root)?.iter().filter_map(|row| match &**row {
            TimelineRow::Event(event) => Some(&**event),
            _ => None,
        }))
    });
    assert_voice(&media);
    assert!(voice_in(b.model.events(&room)).is_none(), "not in the room's own timeline");
}

#[test]
#[ignore = "needs local homeserver"]
fn a_sent_video_arrives_with_its_poster() {
    let (a, mut b, room) = shared_room(true);
    let clip = a.dir.path().join("clip.mp4");
    std::fs::write(&clip, b"read by the test's probe").expect("writes");
    let upload = Upload::new(UploadSource::File(clip));
    a.send(Command::Attachment(AttachmentRequest::Send(vec![upload])));
    // The details come from the harness's probe.
    let media = b.wait("video", |m| {
        m.events(&room).find_map(|event| match &event.content {
            Content::Video(media) => Some(media.clone()),
            _ => None,
        })
    });
    assert_eq!((media.width, media.height, media.duration_ms), (Some(640), Some(360), Some(3000)));
    let poster = media.thumbnail.expect("a thumbnail");
    b.send(Command::Media { media: poster.clone(), size: MediaSize::Original });
    let jpeg = b.wait("poster", |m| m.media.get(poster.key()).cloned()).expect("downloads");
    assert_eq!(&jpeg[..3], b"\xff\xd8\xff", "a JPEG, decrypted");
}

#[test]
#[ignore = "needs local homeserver"]
fn a_large_encrypted_file_is_saved_as_it_was_sent() {
    let (a, mut b, room) = shared_room(true);
    let bytes: Vec<u8> = (0..12_000_000_u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    let sent = a.dir.path().join("backup.bin");
    std::fs::write(&sent, &bytes).expect("writes");
    a.send(Command::Attachment(AttachmentRequest::Send(vec![Upload::new(UploadSource::File(sent))])));
    let media = b.wait("file", |m| {
        m.events(&room).find_map(|event| match &event.content {
            Content::File(media) => Some(media.clone()),
            _ => None,
        })
    });
    let path = b.dir.path().join("saved.bin");
    b.send(Command::SaveMedia { id: 7, media: media.source.clone(), path: path.clone() });
    let end = b.wait("the end of the download", |m| m.saves.get(&7).filter(|state| !matches!(state, SaveState::Running { .. })).cloned());
    assert_eq!(end, SaveState::Done);
    assert!(std::fs::read(&path).expect("reads") == bytes, "decrypted and whole");

    // Nothing more is heard of a cancelled one, and its file isn't written.
    let other = b.dir.path().join("cancelled.bin");
    b.send(Command::SaveMedia { id: 8, media: media.source, path: other.clone() });
    b.send(Command::CancelSave(8));
    b.settle(std::time::Duration::from_secs(2));
    assert!(!matches!(b.model.saves.get(&8), Some(SaveState::Done | SaveState::Failed(_))) && !other.exists());
}
