//! A call between two Ferrune engines through a real LiveKit SFU: MatrixRTC signalling, media
//! keys over Olm, end-to-end encrypted media, and a screen share from the X11 capture backend.
//!
//! It needs the call stack (Tuwunel issuing LiveKit tokens, and the SFU) and an X server to
//! capture, so it runs under Xvfb:
//!
//! ```sh
//! crates/ferrune-core/tests/call-stack/up.sh
//! xvfb-run -a env -u WAYLAND_DISPLAY XDG_SESSION_TYPE=x11 \
//!     cargo test -p ferrune-core --test call -- --ignored
//! ```

#[allow(dead_code, reason = "the harness is shared with the other live tests")]
mod support;

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use ferrune_core::{
    CallParticipant, CallPhase, Command, RoomEdit, RoomSettingsRequest, ScreenSourceKind, VideoFrame, VideoSink, vm::Content,
};
use support::{Device, Model, User};

// Run with the engine's full TLS dependency set, not just ferrune-call's.
#[tokio::test]
async fn secure_call_prefers_hybrid_tls_with_classical_fallback() {
    use tokio::net::TcpListener;
    use tokio_rustls::{LazyConfigAcceptor, rustls::{NamedGroup, SignatureScheme}};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("wss://{}", listener.local_addr().unwrap());
    let handshake = async {
        let (socket, _) = listener.accept().await.unwrap();
        let start = LazyConfigAcceptor::new(Default::default(), socket).await.unwrap();
        let hello = start.client_hello();
        let groups = hello.named_groups().unwrap();
        assert_eq!(groups.first(), Some(&NamedGroup::X25519MLKEM768));
        assert!(groups.contains(&NamedGroup::secp256r1MLKEM768));
        assert!(groups.contains(&NamedGroup::secp384r1MLKEM1024));
        assert!(groups.contains(&NamedGroup::X25519));
        assert!(hello.signature_schemes().contains(&SignatureScheme::ML_DSA_65));
    };
    tokio::select! {
        result = ferrune_call::MediaSession::connect(&url, "test", true) => {
            panic!("call ended before TLS handshake: {:?}", result.err());
        }
        result = tokio::time::timeout(Duration::from_secs(5), handshake) => result.unwrap(),
    }
}

fn participant<'a>(model: &'a Model, user: &str) -> Option<&'a CallParticipant> {
    model.call.as_ref()?.participants.iter().find(|p| &*p.user_id == user)
}

/// Counts the pictures of a video track and remembers the last one's size and mean luma.
#[derive(Default)]
struct Frames {
    count: AtomicUsize,
    size: AtomicU64,
    luma: AtomicU64,
}

impl VideoSink for Frames {
    fn frame(&self, frame: &VideoFrame<'_>) {
        let (width, height) = (frame.width() as usize, frame.height() as usize);
        let mut y = vec![0; width * height];
        let mut uv = vec![0; width * height / 2];
        frame.write_nv12(&mut y, &mut uv);
        let mean = y.iter().map(|&v| u64::from(v)).sum::<u64>() / y.len().max(1) as u64;
        self.size.store(((width as u64) << 32) | height as u64, Ordering::Relaxed);
        self.luma.store(mean, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
#[ignore = "needs the call stack and an X server"]
fn encrypted_call_with_screen_share() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let room: Arc<str> = Arc::from(alice.create_dm(&bob));

    b.wait("Alice's invite", |m| m.summary(&room).filter(|r| r.is_invite).map(drop));
    b.send(Command::JoinRoom(room.clone()));
    b.wait("joined the DM", |m| m.summary(&room).filter(|r| !r.is_invite && r.encrypted).map(drop));
    a.wait("Bob in the DM", |m| m.summary(&room).filter(|r| r.encrypted && r.is_dm).map(drop));
    a.send(Command::OpenRoom(room.clone()));
    b.send(Command::OpenRoom(room.clone()));

    // Alice calls: she is announced and connected, and the call is encrypted like the room.
    a.send(Command::JoinCall { room: room.clone(), camera: false });
    let call = a.wait("Alice in the call", |m| m.call.as_ref().filter(|c| c.phase == CallPhase::Connected).cloned());
    assert!(call.encrypted, "the call of an encrypted room is encrypted");
    assert_eq!(call.participants.len(), 1, "nobody else yet");
    assert!(call.participants[0].local);

    // A DM call rings the other side, who answers.
    let ring = b.wait("the ring", |m| m.rings.first().cloned());
    assert_eq!(ring.room, room);
    assert!(!ring.video, "an audio call");
    b.send(Command::JoinCall { room: room.clone(), camera: false });

    // Each side sees the other's membership and media.
    a.wait("Bob's media at Alice", |m| participant(m, &bob.id).filter(|p| p.connected).map(drop));
    b.wait("Alice's media at Bob", |m| participant(m, &alice.id).filter(|p| p.connected).map(drop));

    // Alice shares her screen through the X11 capturer.
    a.send(Command::ListScreenSources);
    let screen = a
        .wait("screen sources", |m| m.screen_sources.clone())
        .into_iter()
        .find(|source| source.kind == ScreenSourceKind::Screen)
        .expect("X11 lists the screen");
    a.send(Command::ShareScreen(Some(screen)));
    a.wait("Alice sharing", |m| m.call.as_ref().filter(|c| c.screen && c.participants[0].screen.is_some()).map(drop));

    // Bob receives the share and decrypts it: the decoder only produces pictures from
    // correctly decrypted frames.
    let feed = b.wait("Alice's screen at Bob", |m| participant(m, &alice.id).and_then(|p| p.screen.clone()));
    let frames = Arc::new(Frames::default());
    feed.attach(frames.clone());
    let deadline = Instant::now() + Duration::from_secs(30);
    while frames.count.load(Ordering::Relaxed) < 15 {
        assert!(Instant::now() < deadline, "only {} pictures of the shared screen arrived", frames.count.load(Ordering::Relaxed));
        b.settle(Duration::from_millis(100));
    }
    let size = frames.size.load(Ordering::Relaxed);
    assert!(size >> 32 >= 320 && size & 0xffff_ffff >= 180, "the screen arrives at a real size: {size:x}");
    // Xvfb's root window is black; limited-range black is luma 16.
    assert!(frames.luma.load(Ordering::Relaxed) <= 20, "pictures decode to the screen's content");
    assert!(!participant(&b.model, &alice.id).unwrap().undecryptable, "Alice's media decrypts");
    feed.detach();

    // Leaving rotates Alice's key. A fresh session has only the new key, so it cannot
    // decode the ongoing share if the sender is still encrypting with the old one.
    b.send(Command::LeaveCall);
    b.wait("Bob hung up", |m| (m.calls_ended > 0 && m.call.is_none()).then_some(()));
    a.wait("Bob left", |m| m.call.as_ref().filter(|c| c.participants.len() == 1).map(drop));
    b.send(Command::JoinCall { room: room.clone(), camera: false });
    let feed = b.wait("ongoing share after rejoining", |m| participant(m, &alice.id).and_then(|p| p.screen.clone()));
    let frames = Arc::new(Frames::default());
    feed.attach(frames.clone());
    let deadline = Instant::now() + Duration::from_secs(10);
    while frames.count.load(Ordering::Relaxed) == 0 {
        assert!(Instant::now() < deadline, "no pictures decrypted after key rotation");
        b.settle(Duration::from_millis(100));
    }
    feed.detach();

    // Stopping the share removes it at Bob.
    a.send(Command::ShareScreen(None));
    b.wait("share gone at Bob", |m| participant(m, &alice.id).filter(|p| p.screen.is_none()).map(drop));

    // Alice hangs up; Bob sees her leave and is alone.
    a.send(Command::LeaveCall);
    a.wait("Alice's call ended", |m| (m.calls_ended > 0 && m.call.is_none()).then_some(()));
    b.wait("Alice left", |m| m.call.as_ref().filter(|c| c.participants.len() == 1).map(drop));
    b.send(Command::LeaveCall);
    b.wait("Bob's call ended", |m| (m.calls_ended > 0 && m.call.is_none()).then_some(()));

    // The topic change also tells us both timelines have synced past the hang-ups.
    a.send(Command::RoomSettings(RoomSettingsRequest::Edit {
        room: room.clone(),
        edit: RoomEdit::Topic("After the call".into()),
    }));
    for device in [&mut a, &mut b] {
        device.wait("topic change", |m| {
            m.events(&room).find(|e| matches!(&e.content, Content::State { text, .. } if text.contains("After the call"))).map(drop)
        });
        let notices: Vec<_> = device.model.events(&room).map(|e| &e.content).skip_while(|c| !matches!(c, Content::Call(_))).collect();
        assert!(matches!(notices.as_slice(), [Content::Call(_), Content::State { .. }]), "unexpected call notices: {notices:?}");
    }
}

#[test]
#[ignore = "needs the call stack"]
fn a_rapid_switch_back_does_not_lose_the_new_membership() {
    let alice = User::register("alice");
    let mut a = Device::login("alice", &alice);
    let room = |a: &mut Device, name| support::navigate(a, Command::CreateRoom(support::new_room(name)));
    let first = room(&mut a, "First");
    let other = room(&mut a, "Other");
    let join = |room| Command::JoinCall { room, camera: false };
    a.send(join(first.clone()));
    a.wait("first call", |m| m.call.as_ref().filter(|c| c.phase == CallPhase::Connected).map(drop));
    a.send(join(other));
    a.send(join(first.clone()));
    a.wait("rejoined first call", |m| {
        m.call.as_ref().filter(|c| m.calls_ended > 0 && c.room == first && c.phase == CallPhase::Connected).map(drop)
    });
    a.send(Command::ListScreenSources);
    a.wait("the active call is responsive", |m| m.screen_sources.as_ref().map(drop));
    assert!(a.model.call.as_ref().is_some_and(|c| c.room == first && c.participants.iter().any(|p| p.local)));
    a.send(Command::LeaveCall);
    a.wait("new call ended", |m| m.call.is_none().then_some(()));
}
