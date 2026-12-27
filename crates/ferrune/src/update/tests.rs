//! The updater and its popup, in the real window view against a real HTTP feed on this machine.
//! Only putting a verified download in place, `rune-update`'s part, is played by [`Folder`].

use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::Instant,
};

use rune::{Env, Key, KeyEvent, Runtime};
use rune_update::{
    model::{Payload, StagePhase},
    packaging::manifest::{
        Ed25519Keypair, ManifestBuildInput, TargetArtifactInput, build_and_sign_manifest, generate_keypair, sha256_checksum,
    },
    platform::StageStep,
    service::QuitDecision,
    store::MemoryUpdateStore,
};
use tempfile::TempDir;

use super::*;
use crate::{app::State, desktop::Desktop, ui};

const INSTALLED: &str = "1.2.0";
const PAYLOAD: &str = "/ferrune.zip";
const TARGET: &str = "macos-arm64";

/// Serves `files` over HTTP and records the paths asked for.
struct Server {
    base: String,
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let files = Arc::new(Mutex::new(HashMap::<String, Vec<u8>>::new()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (served, log) = (files.clone(), asked.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let Some(request) = lines.next() else { continue };
                lines.take_while(|line| !line.is_empty()).for_each(drop);
                let path = request.split(' ').nth(1).unwrap().to_owned();
                let body = served.lock().unwrap().get(&path).cloned();
                log.lock().unwrap().push(path);
                let (status, body) = body.map_or(("404 Not Found", Vec::new()), |body| ("200 OK", body));
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                // The client may hang up on a response it rejects.
                let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&body));
            }
        });
        Self { base, files, asked }
    }

    fn serve(&self, path: &str, body: impl Into<Vec<u8>>) {
        self.files.lock().unwrap().insert(path.into(), body.into());
    }

    fn manifest(&self) -> String {
        String::from_utf8(self.files.lock().unwrap()["/latest.json"].clone()).unwrap()
    }

    fn asked_for(&self, path: &str) -> usize {
        self.asked.lock().unwrap().iter().filter(|asked| *asked == path).count()
    }
}

/// Checks and downloads through the engine, as the macOS and Windows backends do, and leaves the
/// verified payload in `dir`.
struct Folder {
    engine: Arc<UpdateEngine>,
    dir: PathBuf,
    found: Mutex<Option<Payload>>,
    installs: Arc<AtomicUsize>,
}

impl Platform for Folder {
    fn version(&self) -> &str {
        INSTALLED
    }

    fn check(&self) -> Result<Option<Target>, String> {
        let platform = TargetPlatform { os: TargetOs::Macos, arch: TargetArch::Aarch64, install: InstallKind::MacosApp };
        let outcome = self.engine.check_feed_required(platform, &[TARGET]).map_err(|err| err.to_string())?;
        let FeedOutcome::Available(release) = outcome else { return Ok(None) };
        *self.found.lock().unwrap() = release.offer.payload;
        Ok(Some(Target::Restart(release.offer.version)))
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let payload = self.found.lock().unwrap().clone().ok_or("nothing was found")?;
        let progress = |phase| {
            if let StagePhase::Downloading { downloaded, total } = phase {
                report(StageStep::Downloading { delta: false }, downloaded, total.unwrap_or(payload.size));
            }
        };
        self.engine.download_verified_payload(&payload, &self.dir, "staged.zip", progress).map(drop).map_err(|err| err.to_string())
    }

    fn install(&self) -> Result<(), String> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// A release server, and the folder and memory that runs of one installed copy share.
struct Fixture {
    dir: TempDir,
    server: Server,
    key: Ed25519Keypair,
    sequence: AtomicU64,
    store: Arc<MemoryUpdateStore>,
    installs: Arc<AtomicUsize>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            server: Server::start(),
            key: generate_keypair().unwrap(),
            sequence: AtomicU64::new(1),
            store: Arc::default(),
            installs: Arc::default(),
        }
    }

    fn publish(&self, version: &str) {
        self.publish_signed(version, &self.key);
    }

    fn publish_signed(&self, version: &str, key: &Ed25519Keypair) {
        let payload = format!("Ferrune {version}").repeat(1000).into_bytes();
        let manifest = ManifestBuildInput {
            app: APP_ID.into(),
            artifact: ARTIFACT.into(),
            channel: CHANNEL.into(),
            sequence: self.sequence.fetch_add(1, Ordering::SeqCst),
            version: version.into(),
            rollout_percent: 100,
            required: false,
            notes: None,
            targets: vec![TargetArtifactInput {
                target_key: TARGET.into(),
                url: format!("{}{PAYLOAD}", self.server.base),
                size: payload.len() as u64,
                checksum: sha256_checksum(&payload),
                patches: Vec::new(),
            }],
        };
        self.server.serve("/latest.json", build_and_sign_manifest(&manifest, Some(key.secret_key())).unwrap());
        self.server.serve(PAYLOAD, payload);
    }

    /// GitHub's answer for the latest release, `version`.
    fn announce(&self, version: &str) {
        let body = format!(r#"{{"tag_name":"v{version}","html_url":"https://github.com/x","assets":[{{"name":"latest.json"}}]}}"#);
        self.server.serve("/repos/adhi-thirumala/ferrune/releases/latest", body);
    }

    fn installer(&self) -> Installer {
        let (dir, installs) = (self.dir.path().to_owned(), self.installs.clone());
        Box::new(move |engine| Some(Arc::new(Folder { engine, dir, found: Mutex::default(), installs })))
    }

    fn start(&self) -> App {
        self.start_with(Some(self.installer()), vec![self.key.public_key])
    }

    fn start_with(&self, installer: Option<Installer>, keys: Vec<[u8; 32]>) -> App {
        self.start_on(&self.server.base, false, installer, keys)
    }

    /// Ferrune's window on the sign-in screen, asking `base` for updates: at once when
    /// `automatic`, else when told to.
    fn start_on(&self, base: &str, automatic: bool, installer: Option<Installer>, keys: Vec<[u8; 32]>) -> App {
        let mut config = config(INSTALLED, self.dir.path().join("updates"), keys);
        config.initial_delay = Duration::ZERO;
        let mut prefs = Prefs::memory();
        prefs.set(AUTOMATIC, &automatic).unwrap();
        let (make, source, state) = (config.clone(), Source::at(base), self.store.clone());
        let make = Box::new(move || platform(installer, &source, make, state));
        let (wake, woken) = mpsc::channel();
        let waker: Waker = Arc::new(move || {
            let _ = wake.send(());
        });
        let in_call = Arc::new(AtomicBool::new(false));
        let calling = in_call.clone();
        let may_restart: QuitRequester = Arc::new(move |_, reply| {
            reply(if calling.load(Ordering::SeqCst) { QuitDecision::Cancelled } else { QuitDecision::Approved });
        });
        let mut state = State::new(None, Desktop::new(Prefs::memory(), "logs".into()));
        scene(&mut state, "login");
        state.updates = Updates::run(make, config, self.store.clone(), Some(Arc::new(Mutex::new(prefs))), may_restart, waker);
        let mut app = App { rt: Runtime::new(state, ui::view, (1280.0, 820.0), Env::new(false, 1.0)), woken, in_call };
        app.draw();
        app
    }

    fn installs(&self) -> usize {
        self.installs.load(Ordering::SeqCst)
    }
}

fn scene(s: &mut State, name: &str) {
    ui::scenes::SCENES.iter().find(|scene| scene.0 == name).unwrap().1(s);
}

struct App {
    rt: Runtime<State>,
    woken: mpsc::Receiver<()>,
    in_call: Arc<AtomicBool>,
}

impl App {
    /// Draws until opening and closing animations are over.
    fn draw(&mut self) {
        for _ in 0..4 {
            self.rt.frame(0.5);
        }
    }

    fn status(&self) -> Status {
        self.rt.state.updates.status.clone()
    }

    /// Takes the updater's news until `done`, and returns every status shown on the way.
    fn until(&mut self, done: impl Fn(&Status) -> bool) -> Vec<Status> {
        self.pump(|updates| done(&updates.status))
    }

    fn pump(&mut self, done: impl Fn(&Updates) -> bool) -> Vec<Status> {
        let mut seen = vec![self.status()];
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done(&self.rt.state.updates) {
            let wait = deadline.saturating_duration_since(Instant::now());
            self.woken.recv_timeout(wait).unwrap_or_else(|_| panic!("the updater went quiet: {seen:?}"));
            self.rt.update(ui::update::poll);
            if seen.last() != Some(&self.status()) {
                seen.push(self.status());
            }
        }
        self.draw();
        seen
    }

    fn show(&mut self, name: &str) {
        self.rt.update(|s: &mut State, _| scene(s, name));
        self.draw();
    }

    fn check(&mut self) -> Status {
        self.rt.update(|s: &mut State, _| s.updates.check());
        self.pump(|updates| updates.asked.is_none()).pop().unwrap()
    }

    fn popup(&self) -> bool {
        self.rt.find("update-popup").is_some()
    }

    fn offers(&self, button: &str) -> bool {
        self.rt.find_by_role("button", button).is_ok()
    }

    fn click(&mut self, key: &str) {
        let (x, y) = self.rt.find(key).unwrap_or_else(|| panic!("no {key}"));
        self.rt.pointer_down(x, y);
        self.rt.pointer_up(x, y);
        self.draw();
    }

    fn close_popup(&mut self) {
        let close = self.rt.find_by_role_in("update-popup", "button", "Close").unwrap();
        let [x, y, w, h] = close.rect;
        self.rt.pointer_down(x + w / 2.0, y + h / 2.0);
        self.rt.pointer_up(x + w / 2.0, y + h / 2.0);
        self.draw();
    }

    fn type_text(&mut self, text: &str) {
        self.rt.key(KeyEvent::from(Key::Text(text.into())));
        self.draw();
    }

    fn server_field(&self) -> String {
        let crate::app::Phase::Login(login) = &self.rt.state.phase else { panic!("not on the sign-in screen") };
        login.server.text.to_string()
    }
}

fn ready(status: &Status) -> bool {
    matches!(status, Status::Ready { .. })
}

fn failed(status: &Status) -> bool {
    matches!(status, Status::Failed { .. })
}

fn available(version: &str, installs: bool) -> Status {
    Status::Available { version: version.into(), installs }
}

#[test]
fn an_update_is_downloaded_and_installed_only_when_the_person_says_so() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0");
    let mut app = fixture.start();
    assert!(!app.popup());

    assert_eq!(app.check(), available("1.3.0", true));
    assert!(app.popup() && app.offers("Update now"));
    // Looking again, as the hourly check does, still only offers it.
    assert_eq!(app.check(), available("1.3.0", true));
    assert_eq!(fixture.server.asked_for(PAYLOAD), 0);

    app.click("update-popup-get");
    let seen = app.until(ready);
    assert!(seen.iter().any(|status| matches!(status, Status::Downloading { version, .. } if version == "1.3.0")), "{seen:?}");
    assert_eq!(fs::read(fixture.dir.path().join("staged.zip")).unwrap(), "Ferrune 1.3.0".repeat(1000).into_bytes());
    assert!(app.offers("Restart to update"));
    assert_eq!(fixture.installs(), 0);

    app.click("update-popup-restart");
    app.until(|_| fixture.installs() == 1);
}

#[test]
fn quitting_and_starting_again_install_nothing() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0");
    let mut app = fixture.start();
    app.check();
    app.click("update-popup-get");
    app.until(ready);
    drop(app);

    let mut app = fixture.start();
    assert_eq!(app.check(), available("1.3.0", true));
    assert_eq!(fixture.installs(), 0);
}

#[test]
fn a_dismissed_version_is_not_offered_again_but_the_next_one_is() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0");
    let mut app = fixture.start();
    app.check();
    app.close_popup();
    assert!(!app.popup());

    assert_eq!(app.check(), available("1.3.0", true));
    assert!(!app.popup());
    // Help & About goes by the status, and still has it.
    app.show("settings-help");
    assert!(app.offers("Update now"));

    app.show("login");
    fixture.publish("1.4.0");
    assert_eq!(app.check(), available("1.4.0", true));
    assert!(app.popup());
}

#[test]
fn the_popup_leaves_the_keyboard_where_it_was() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0");
    let mut app = fixture.start();
    app.click("login-server");
    app.type_text("one");
    app.check();
    assert!(app.popup());
    app.type_text("two");
    assert!(app.server_field().contains("onetwo"), "{}", app.server_field());
}

#[test]
fn a_call_is_never_interrupted() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0");
    let mut app = fixture.start();
    app.check();
    app.click("update-popup-get");
    app.until(ready);

    app.show("call");
    assert!(!app.popup());
    assert!(matches!(ui::update::may_restart(&app.rt.state), QuitDecision::Cancelled));

    // A restart that raced the call is declined, and stays on offer.
    app.in_call.store(true, Ordering::SeqCst);
    app.rt.state.updates.restart();
    assert!(app.until(ready).len() > 1);
    assert_eq!(fixture.installs(), 0);
}

#[test]
fn starting_up_does_not_wait_for_a_server_that_never_answers() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (connected, connection) = mpsc::channel::<TcpStream>();
    std::thread::spawn(move || listener.incoming().flatten().try_for_each(|stream| connected.send(stream)));

    let fixture = Fixture::new();
    let mut app = fixture.start_on(&base, true, Some(fixture.installer()), vec![fixture.key.public_key]);
    app.until(|status| *status == Status::Checking);
    // From here to the end the request hangs: its connection stays open, and gets no answer.
    let _hanging = connection.recv_timeout(Duration::from_secs(60)).expect("the check starts by itself");

    app.click("login-server");
    app.type_text("example.org");
    assert!(app.server_field().contains("example.org"), "{}", app.server_field());
    app.click("login-create");
    assert!(app.rt.find("login-existing").is_some(), "the window answers clicks");
    assert_eq!(app.status(), Status::Checking);
    assert!(!app.popup());
}

#[test]
fn an_unreachable_server_is_only_reported_when_the_person_asked() {
    let unreachable = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let fixture = Fixture::new();
    let mut app = fixture.start_on(&unreachable, true, Some(fixture.installer()), vec![fixture.key.public_key]);
    // Refused at once, so the check can be over before this sees it running.
    app.pump(|updates| updates.service.as_ref().is_some_and(|service| matches!(service.snapshot().state, View::Error(_))));
    assert_eq!(app.status(), Status::Idle);
    assert!(!app.popup() && app.rt.state.toasts.is_empty());

    let status = app.check();
    assert!(matches!(status, Status::Failed { version: None, .. }), "{status:?}");
    assert!(!app.popup());
}

#[test]
fn nothing_is_looked_up_when_automatic_checks_are_off() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0");
    let mut app = fixture.start();
    // Rune wakes once for Started and once for the zero-delay first tick. A single
    // poll can consume both messages, so wait for both wakes before draining them.
    for _ in 0..2 {
        app.woken.recv_timeout(Duration::from_secs(10)).expect("updater startup and first tick");
    }
    app.rt.update(ui::update::poll);
    assert_eq!(app.status(), Status::Idle);
    assert_eq!(fixture.server.asked_for("/latest.json"), 0);
}

#[test]
fn the_same_or_an_older_release_is_not_offered() {
    for version in [INSTALLED, "1.1.9", "1.2.0-rc.1"] {
        let fixture = Fixture::new();
        fixture.publish(version);
        let mut app = fixture.start();
        assert_eq!(app.check(), Status::UpToDate, "{version}");
        assert!(!app.popup());
    }
}

#[test]
fn a_manifest_that_is_not_ours_offers_nothing() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0");
    let changed = fixture.server.manifest().replace("1.3.0", "1.4.0");
    let unsigned = fixture.server.manifest().replace("\"signature\"", "\"unsigned\"");
    fixture.publish_signed("1.3.0", &generate_keypair().unwrap());
    let other_key = fixture.server.manifest();
    for (what, manifest) in [("changed", changed), ("unsigned", unsigned), ("other key", other_key)] {
        fixture.server.serve("/latest.json", manifest);
        let mut app = fixture.start();
        let status = app.check();
        assert!(matches!(&status, Status::Failed { version: None, error } if error.contains("signature")), "{what}: {status:?}");
        assert!(!app.popup(), "{what}");
    }
    assert_eq!(fixture.server.asked_for(PAYLOAD), 0);
}

#[test]
fn a_tampered_download_is_refused_and_can_be_tried_again() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0");
    let good = fixture.server.files.lock().unwrap()[PAYLOAD].clone();
    let mut bad = good.clone();
    bad[5000] ^= 1;
    fixture.server.serve(PAYLOAD, bad);
    let mut app = fixture.start();
    app.check();
    app.click("update-popup-get");
    app.until(failed);
    assert!(app.popup() && !app.offers("Restart to update"));

    fixture.server.serve(PAYLOAD, good);
    assert!(app.offers("Try again"));
    app.click("update-popup-get");
    app.until(ready);
}

#[test]
fn a_copy_that_cannot_update_itself_links_to_the_release() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0");
    fixture.announce("1.3.0");
    let no_key = fixture.start_with(Some(fixture.installer()), Vec::new());
    let not_ours = fixture.start_with(None, vec![fixture.key.public_key]);
    for mut app in [no_key, not_ours] {
        assert_eq!(app.check(), available("1.3.0", false));
        assert!(app.offers("Open release page") && !app.offers("Update now"));
        app.rt.state.updates.download();
        assert_eq!(app.status(), available("1.3.0", false));
    }
    assert_eq!(fixture.server.asked_for("/latest.json") + fixture.server.asked_for(PAYLOAD), 0);

    fixture.announce(INSTALLED);
    assert_eq!(fixture.start_with(None, Vec::new()).check(), Status::UpToDate);
}

#[test]
fn every_line_of_the_key_file_is_a_key_or_a_comment() {
    let lines = PUBLIC_KEYS.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#'));
    assert_eq!(trusted_keys(PUBLIC_KEYS).len(), lines.count());
}

#[test]
fn damaged_keys_are_not_trusted() {
    let key = generate_keypair().unwrap().public_key;
    let encoded = STANDARD.encode(key);
    let file = format!("# comment\n\n {encoded} \n{}\nnot a key\n", &encoded[..20]);
    assert_eq!(trusted_keys(&file), [key]);
}

#[test]
fn a_refresh_that_withdraws_an_offer_also_withdraws_consent() {
    struct Refresh(Arc<Mutex<Offer>>, Mutex<Option<Target>>);
    impl Platform for Refresh {
        fn version(&self) -> &str { INSTALLED }
        fn check(&self) -> Result<Option<Target>, String> {
            // Click after the check has started but before its result is known.
            let mut offer = lock(&self.0);
            if let Some(Target::Restart(version)) = &offer.found {
                offer.chosen = Some(version.clone());
            }
            Ok(lock(&self.1).take())
        }
        fn stage(&self, _: Report<'_>) -> Result<(), String> { unreachable!() }
        fn install(&self) -> Result<(), String> { unreachable!() }
    }
    for replacement in [None, Some(Target::External { url: release_url("1.3.0"), version: "1.3.0".into() })] {
        let offer = Arc::new(Mutex::new(Offer { found: Some(Target::Restart("1.3.0".into())), ..Offer::default() }));
        let inner = Arc::new(Refresh(offer.clone(), Mutex::new(replacement)));
        let consent = Consent { inner: inner.clone(), offer };
        assert!(!matches!(consent.check(), Ok(Some(Target::Restart(_)))));
        *lock(&inner.1) = Some(Target::Restart("1.3.0".into()));
        assert!(matches!(consent.check(), Ok(Some(Target::External { .. }))));
    }
}
