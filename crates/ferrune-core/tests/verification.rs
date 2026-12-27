//! End-to-end tests of QR code verification, changed identities and identity reset against the
//! local homeserver.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test verification -- --ignored
//! ```

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrune_core::{
    Command, CryptoRequest, IdentityReset, Zeroizing,
    vm::{DeviceTrust, QrCode, Recovery, ScanCamera, VerificationStage as Stage},
};
use serde_json::{Value, json};
use support::{Device, User};

fn crypto(device: &Device, request: CryptoRequest) {
    device.send(Command::Crypto(request));
}

/// Saves `code` as a screenshot of it would look, black on white with its quiet zone, for the
/// other side to read back through the real decoder.
fn picture(device: &Device, code: &QrCode) -> PathBuf {
    const SCALE: u32 = 5;
    const QUIET: u32 = 4;
    let side = (code.width() as u32 + 2 * QUIET) * SCALE;
    let picture = image::GrayImage::from_fn(side, side, |x, y| {
        let module = |at: u32| (at / SCALE).checked_sub(QUIET).map(|m| m as usize).filter(|m| *m < code.width());
        let dark = matches!((module(x), module(y)), (Some(x), Some(y)) if code.dark(x, y));
        image::Luma([if dark { 0 } else { 255 }])
    });
    let path = device.dir.path().join("code.png");
    picture.save(&path).expect("save the picture");
    path
}

fn code(device: &mut Device) -> QrCode {
    device.wait("own code", |m| match m.stage() {
        Some(Stage::Choose { code: Some(code), scan: true, emoji: true }) => Some(code.clone()),
        _ => None,
    })
}

fn wait_stage(device: &mut Device, stage: Stage) {
    device.wait(&format!("{stage:?}"), |m| (m.stage() == Some(&stage)).then_some(()));
}

fn wait_cancelled(device: &mut Device) -> Arc<str> {
    device.wait("cancelled", |m| match m.stage() {
        Some(Stage::Cancelled(reason)) => Some(reason.clone()),
        _ => None,
    })
}

fn trusted(user: &User, name: &str) -> Device {
    let mut device = Device::login(name, user);
    device.wait("cross-signing bootstrapped", |m| (m.security.trust == DeviceTrust::Verified).then_some(()));
    device
}

/// A trusted device of a new account and a second, untrusted one.
fn two_devices() -> (User, Device, Device) {
    let alice = User::register("alice");
    let mut a = trusted(&alice, "A");
    let mut b = Device::login("B", &alice);
    b.wait("untrusted, with another device to ask", |m| {
        (m.security.trust == DeviceTrust::Unverified && m.security.has_other_devices).then_some(())
    });
    // The SDK drops requests from a device whose keys it hasn't fetched yet, and doesn't say when
    // it has. A person takes longer than this to ask.
    a.settle(Duration::from_secs(1));
    (alice, a, b)
}

/// `b` asks and `a` accepts; returns the codes both then show.
fn begin(a: &mut Device, b: &mut Device, ask: Command) -> (QrCode, QrCode) {
    b.send(ask);
    a.wait("incoming request", |m| matches!(m.stage(), Some(Stage::Incoming { .. })).then_some(()));
    a.send(Command::AcceptVerification);
    (code(a), code(b))
}

/// `scanner` reads `shown` off a picture, and the side showing it confirms the green shield.
fn scan(scanner: &mut Device, shower: &mut Device, shown: &QrCode) {
    crypto(scanner, CryptoRequest::ScanImage(picture(scanner, shown)));
    wait_stage(scanner, Stage::Reciprocated);
    wait_stage(shower, Stage::Scanned);
    crypto(shower, CryptoRequest::ConfirmShield(true));
    wait_stage(shower, Stage::Done);
    wait_stage(scanner, Stage::Done);
}

#[test]
#[ignore = "needs local homeserver"]
fn new_device_scans_the_trusted_one() {
    let (_, mut a, mut b) = two_devices();
    let (a_code, _) = begin(&mut a, &mut b, Command::VerifyThisDevice);
    scan(&mut b, &mut a, &a_code);
    b.wait("trusted", |m| (m.security.trust == DeviceTrust::Verified).then_some(()));
}

#[test]
#[ignore = "needs local homeserver"]
fn trusted_device_scans_the_new_one() {
    let (_, mut a, mut b) = two_devices();
    let (_, b_code) = begin(&mut a, &mut b, Command::VerifyThisDevice);
    scan(&mut a, &mut b, &b_code);
    b.wait("trusted", |m| (m.security.trust == DeviceTrust::Verified).then_some(()));
}

#[test]
#[ignore = "needs local homeserver"]
fn wrong_codes_other_methods_and_cancelling() {
    let (_, mut a, mut b) = two_devices();
    let (stale, _) = begin(&mut a, &mut b, Command::VerifyThisDevice);

    // The other side misses the shield: nobody is verified, and both learn about it.
    crypto(&b, CryptoRequest::ScanImage(picture(&b, &stale)));
    wait_stage(&mut a, Stage::Scanned);
    crypto(&a, CryptoRequest::ConfirmShield(false));
    assert!(wait_cancelled(&mut a).contains("isn't secure"));
    wait_cancelled(&mut b);
    assert_eq!(b.model.security.trust, DeviceTrust::Unverified);

    // Again. A foreign code and one from the last attempt are refused, and the search goes on.
    begin(&mut a, &mut b, Command::VerifyThisDevice);
    crypto(&b, CryptoRequest::ScanCode);
    let hint = |m: &support::Model| match m.stage() {
        Some(Stage::Scanning { hint, .. }) => hint.clone(),
        _ => None,
    };
    crypto(&b, CryptoRequest::ScanImage(picture(&b, &QrCode::preview(b"https://example.org"))));
    let foreign = b.wait("hint about a foreign code", hint);
    crypto(&b, CryptoRequest::ScanImage(picture(&b, &stale)));
    b.wait("hint about a stale code", |m| hint(m).filter(|hint| *hint != foreign));
    b.wait("the camera, or why there is none", |m| {
        matches!(m.stage(), Some(Stage::Scanning { camera: ScanCamera::Live(_) | ScanCamera::Failed(_), .. })).then_some(())
    });

    // The other side picks emoji while we are still scanning.
    crypto(&a, CryptoRequest::CompareEmoji);
    let emoji = |m: &support::Model| match m.stage() {
        Some(Stage::Emoji(emoji)) => Some(emoji.clone()),
        _ => None,
    };
    assert_eq!(a.wait("emoji on A", emoji), b.wait("emoji on B", emoji));

    // The user gives up: our dialog closes, the other side is told.
    a.send(Command::CancelVerification);
    a.wait("dialog closed", |m| m.verification.is_none().then_some(()));
    assert!(wait_cancelled(&mut b).contains("your other device"));

    // Taking back an unanswered request closes the other side's dialog too.
    b.send(Command::VerifyThisDevice);
    a.wait("incoming request", |m| matches!(m.stage(), Some(Stage::Incoming { .. })).then_some(()));
    b.send(Command::CancelVerification);
    b.wait("dialog closed", |m| m.verification.is_none().then_some(()));
    a.wait("request gone", |m| m.verification.is_none().then_some(()));
}

#[test]
#[ignore = "needs local homeserver"]
fn contact_verified_by_code_then_changes_identity() {
    let (alice, bob) = (User::register("alice"), User::register("bob"));
    let (mut a, mut b) = (trusted(&alice, "alice"), trusted(&bob, "bob"));
    let room: Arc<str> = bob.create_dm(&alice).into();
    a.wait("invite", |m| m.summary(&room).filter(|r| r.is_invite).map(drop));
    a.send(Command::JoinRoom(room.clone()));
    a.wait("joined DM", |m| m.summary(&room).filter(|r| !r.is_invite && r.encrypted).map(drop));
    a.send(Command::OpenRoom(room.clone()));
    b.wait("Bob's own room", |m| m.summary(&room).map(drop));
    b.send(Command::OpenRoom(room.clone()));
    b.wait("Alice in the room", |m| m.room.as_ref().filter(|d| d.joined_members == 2).map(drop));

    let (a_code, _) = begin(&mut a, &mut b, Command::VerifyUser(alice.id.as_str().into()));
    let peer = a.model.verification.as_ref().expect("verifying").peer.clone();
    assert_eq!((&*peer.user, peer.own), (&*bob.id, false));
    scan(&mut b, &mut a, &a_code);
    let verified = |device: &mut Device, user: &User, expected: bool| {
        device.send(Command::LoadUser(user.id.as_str().into()));
        device.wait("verified in their info", |m| {
            m.user_info.as_ref().filter(|u| *u.user_id == *user.id && u.verified == Some(expected)).map(drop)
        });
    };
    verified(&mut a, &bob, true);
    verified(&mut b, &alice, true);

    // Bob starts over with a new identity: Alice is warned until she decides about it.
    let reset = |b: &mut Device| {
        let keys = b.model.recovery_keys.len();
        crypto(b, CryptoRequest::ResetIdentity);
        b.wait("password prompt", |m| matches!(m.reset, Some(IdentityReset::Password { .. })).then_some(()));
        crypto(b, CryptoRequest::ResetPassword(Zeroizing::new(bob.password.clone())));
        b.wait("new recovery key", |m| m.recovery_keys.get(keys).map(drop));
    };
    reset(&mut b);
    let warned = |a: &mut Device, was_verified: bool| {
        a.wait("identity warning", |m| {
            m.identities.get(&room)?.iter().find(|c| *c.user == *bob.id && c.was_verified == was_verified).map(drop)
        });
    };
    warned(&mut a, true);
    crypto(&a, CryptoRequest::WithdrawVerification(bob.id.as_str().into()));
    a.wait("warning gone", |m| m.identities.get(&room).filter(|changes| changes.is_empty()).map(drop));
    verified(&mut a, &bob, false);

    // Once more, now that Alice doesn't require him to be verified.
    reset(&mut b);
    warned(&mut a, false);
    crypto(&a, CryptoRequest::AcceptIdentity(bob.id.as_str().into()));
    a.wait("warning gone again", |m| m.identities.get(&room).filter(|changes| changes.is_empty()).map(drop));
}

#[test]
#[ignore = "needs local homeserver"]
fn identity_reset_with_password() {
    let (alice, mut a, mut b) = two_devices();
    let (a_code, _) = begin(&mut a, &mut b, Command::VerifyThisDevice);
    scan(&mut b, &mut a, &a_code);
    b.wait("trusted", |m| (m.security.trust == DeviceTrust::Verified).then_some(()));
    a.send(Command::EnableRecovery);
    let old_key = a.wait("recovery key", |m| m.recovery_keys.first().cloned());

    // Cancelling at the password prompt changes nothing.
    crypto(&a, CryptoRequest::ResetIdentity);
    a.wait("password prompt", |m| matches!(m.reset, Some(IdentityReset::Password { error: None })).then_some(()));
    crypto(&a, CryptoRequest::CancelReset);
    a.wait("reset cancelled", |m| m.reset.is_none().then_some(()));
    b.settle(Duration::from_secs(1));
    assert_eq!(b.model.security.trust, DeviceTrust::Verified);
    assert_eq!(a.model.recovery_keys.len(), 1);

    crypto(&a, CryptoRequest::ResetIdentity);
    a.wait("password prompt", |m| matches!(m.reset, Some(IdentityReset::Password { error: None })).then_some(()));
    crypto(&a, CryptoRequest::ResetPassword(Zeroizing::new("wrong".into())));
    a.wait("wrong password told", |m| matches!(m.reset, Some(IdentityReset::Password { error: Some(_) })).then_some(()));
    crypto(&a, CryptoRequest::ResetPassword(Zeroizing::new(alice.password.clone())));
    let new_key = a.wait("new recovery key", |m| m.recovery_keys.get(1).cloned());
    assert_ne!(*old_key, *new_key);
    a.wait("reset finished", |m| m.reset.is_none().then_some(()));
    a.wait("trusted by the new identity, with recovery", |m| {
        (m.security.trust == DeviceTrust::Verified && m.security.recovery == Recovery::Enabled && m.security.backup_enabled).then_some(())
    });
    b.wait("the other device lost its trust", |m| (m.security.trust == DeviceTrust::Unverified).then_some(()));

    // The new key, and only it, restores the new identity.
    b.send(Command::Recover(new_key));
    b.wait("trusted again", |m| (m.security.trust == DeviceTrust::Verified).then_some(()));
}

/// What the [`gateway`] asks for before it lets new cross-signing keys through.
#[derive(Clone)]
enum Gate {
    Open,
    /// This authentication stage, with these parameters.
    Stage(&'static str, Value),
    /// The user authenticated in the browser.
    Approved,
}

/// The homeserver behind a proxy that replaces its password prompt for new cross-signing keys by
/// a browser one: Tuwunel has no such accounts. Returns the proxy's address.
fn gateway(user: &User, gate: Arc<Mutex<Gate>>) -> String {
    let upstream: url::Url = support::HOMESERVER.parse().expect("test homeserver URL");
    assert_eq!(upstream.scheme(), "http", "the local test proxy needs an HTTP homeserver");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the proxy");
    let address = format!("http://localhost:{}", listener.local_addr().expect("proxy address").port());
    let password = json!({
        "type": "m.login.password",
        "identifier": { "type": "m.id.user", "user": user.id },
        "password": user.password,
    });
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let (gate, password) = (gate.clone(), password.clone());
            let upstream = upstream.clone();
            std::thread::spawn(move || proxy(client, &gate, password, &upstream));
        }
    });
    address
}

fn proxy(client: TcpStream, gate: &Mutex<Gate>, mut password: Value, upstream: &url::Url) -> Option<()> {
    let mut reader = BufReader::new(client);
    let (mut head, mut length) = (String::new(), 0);
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok().filter(|read| *read > 0)?;
        let lower = line.to_lowercase();
        if head.is_empty() {
            let (method, target) = line.split_once(' ')?;
            head = format!("{method} {}{target}", upstream.path().trim_end_matches('/'));
        } else if lower.starts_with("host:") {
            head.push_str(&format!("Host: {}\r\n", upstream.authority()));
        } else if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        } else if line == "\r\n" {
            break;
        } else if !lower.starts_with("connection:") {
            head.push_str(&line);
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let mut client = reader.into_inner();
    // One request per connection, so that the end of the stream ends each response.
    let forward = |body: &[u8]| {
        let mut server = TcpStream::connect(upstream.socket_addrs(|| None).ok()?.as_slice()).ok()?;
        write!(server, "{head}Connection: close\r\nContent-Length: {}\r\n\r\n", body.len()).ok()?;
        server.write_all(body).ok()?;
        Some(server)
    };
    let gate = gate.lock().unwrap().clone();
    let uploads_keys = head.lines().next()?.contains("/keys/device_signing/upload");
    let mut server = match gate {
        Gate::Stage(stage, params) if uploads_keys => {
            let info = json!({ "flows": [{ "stages": [stage] }], "params": { stage: params }, "session": "browser" }).to_string();
            let head = "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nConnection: close";
            return write!(client, "{head}\r\nContent-Length: {}\r\n\r\n{info}", info.len()).ok();
        }
        // Authenticate for real, with the password the client was never asked for.
        Gate::Approved if uploads_keys => {
            let mut keys: Value = serde_json::from_slice(&body).ok()?;
            assert_eq!(keys["auth"]["session"], "browser", "the client names the session it approved");
            keys.as_object_mut()?.remove("auth");
            let mut response = String::new();
            forward(keys.to_string().as_bytes())?.read_to_string(&mut response).ok()?;
            let info: Value = serde_json::from_str(&response[response.find('{')?..=response.rfind('}')?]).ok()?;
            password["session"] = info["session"].clone();
            keys["auth"] = password;
            forward(keys.to_string().as_bytes())?
        }
        _ => forward(&body)?,
    };
    std::io::copy(&mut server, &mut client).ok().map(drop)
}

#[test]
#[ignore = "needs local homeserver"]
fn identity_reset_approved_in_the_browser() {
    let alice = User::register("alice");
    let gate = Arc::new(Mutex::new(Gate::Open));
    let mut a = Device::new("A");
    a.send(Command::LoginPassword {
        server: gateway(&alice, gate.clone()),
        user: alice.id.clone(),
        password: Zeroizing::new(alice.password.clone()),
    });
    a.wait("cross-signing bootstrapped", |m| (m.security.trust == DeviceTrust::Verified).then_some(()));
    let mut b = Device::login("B", &alice);
    let (a_code, _) = begin(&mut a, &mut b, Command::VerifyThisDevice);
    scan(&mut b, &mut a, &a_code);
    b.wait("trusted", |m| (m.security.trust == DeviceTrust::Verified).then_some(()));
    let approve = |m: &support::Model| match &m.reset {
        Some(IdentityReset::Approve { url }) => Some(url.clone()),
        _ => None,
    };

    // A single sign-on account authenticates on the server's page for that. Giving up while the
    // page is open changes nothing.
    *gate.lock().unwrap() = Gate::Stage("m.login.sso", json!({}));
    crypto(&a, CryptoRequest::ResetIdentity);
    let url = a.wait("sign-on page", approve);
    assert!(url.ends_with("/_matrix/client/v3/auth/m.login.sso/fallback/web?session=browser"), "{url}");
    crypto(&a, CryptoRequest::CancelReset);
    a.wait("reset cancelled", |m| m.reset.is_none().then_some(()));
    b.settle(Duration::from_secs(1));
    assert_eq!(b.model.security.trust, DeviceTrust::Verified);
    assert!(a.model.recovery_keys.is_empty());

    // An OAuth account approves it on the provider's page.
    let page = "https://account.example.org/reset";
    *gate.lock().unwrap() = Gate::Stage("m.oauth", json!({ "url": page }));
    crypto(&a, CryptoRequest::ResetIdentity);
    assert_eq!(&*a.wait("approval page", approve), page);
    a.settle(Duration::from_secs(2));
    assert!(matches!(a.model.reset, Some(IdentityReset::Approve { .. })), "waits for the approval");
    *gate.lock().unwrap() = Gate::Approved;
    a.wait("new recovery key", |m| m.recovery_keys.first().map(drop));
    a.wait("reset finished", |m| m.reset.is_none().then_some(()));
    b.wait("the other device lost its trust", |m| (m.security.trust == DeviceTrust::Unverified).then_some(()));
}
