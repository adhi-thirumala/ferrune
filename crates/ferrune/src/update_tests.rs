//! The updater against a real HTTP feed on this machine, updating an unpacked Linux install in a
//! temporary folder. The other platforms differ only in `rune-update`'s own backends.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use rune_update::{
    packaging::manifest::{
        Ed25519Keypair, ManifestBuildInput, TargetArtifactInput, build_and_sign_manifest, generate_keypair, sha256_checksum,
    },
    store::MemoryUpdateStore,
    tar_zst::{PackOptions, pack_dir},
};
use tempfile::TempDir;

use super::*;

const INSTALLED: &str = "1.2.0";
const PAYLOAD: &str = "/ferrune.tar.zst";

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

    fn was_asked_for(&self, path: &str) -> bool {
        self.asked.lock().unwrap().iter().any(|asked| asked == path)
    }
}

/// An x86-64 Linux program that prints what `ferrune --version` does for `version`.
fn program(version: &str) -> Vec<u8> {
    let banner = format!("ferrune {version} (stable)\n");
    let mut code = vec![0xb8, 1, 0, 0, 0, 0xbf, 1, 0, 0, 0]; // mov eax, 1 (write); mov edi, 1 (stdout)
    code.extend([0x48, 0x8d, 0x35, 16, 0, 0, 0, 0xba]); // lea rsi, [rip + 16] (banner); mov edx, …
    code.extend((banner.len() as u32).to_le_bytes());
    code.extend([0x0f, 0x05, 0xb8, 60, 0, 0, 0, 0x31, 0xff, 0x0f, 0x05]); // syscall; exit(0)
    code.extend(banner.as_bytes());

    let size = 120 + code.len() as u64;
    let mut elf = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x02\0\x3e\0\x01\0\0\0".to_vec();
    for word in [0x40_0078_u64, 64, 0] {
        elf.extend(word.to_le_bytes()); // entry point, program headers, section headers
    }
    elf.extend([0, 0, 0, 0, 64, 0, 56, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
    elf.extend([1, 0, 0, 0, 5, 0, 0, 0]); // one readable, executable segment holding the file
    for word in [0, 0x40_0000, 0x40_0000, size, size, 0x1000] {
        elf.extend(word.to_le_bytes());
    }
    elf.extend(code);
    elf
}

/// An install of [`INSTALLED`] and the server it looks for updates on.
struct Fixture {
    dir: TempDir,
    server: Server,
    key: Ed25519Keypair,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("Ferrune/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("ferrune"), program(INSTALLED)).unwrap();
        fs::set_permissions(bin.join("ferrune"), PermissionsExt::from_mode(0o755)).unwrap();
        let receipt = r#"{"schema":1,"channel":"stable","installed_at":0,"xdg_registered":false,"installed_icons":[]}"#;
        fs::write(dir.path().join("Ferrune/install.json"), receipt).unwrap();
        Self { dir, server: Server::start(), key: generate_keypair().unwrap() }
    }

    fn exe(&self) -> PathBuf {
        self.dir.path().join("Ferrune/bin/ferrune")
    }

    /// Publishes `version`, signed with `key`, and returns its payload.
    fn publish(&self, version: &str, key: &Ed25519Keypair) -> Vec<u8> {
        let tree = self.dir.path().join(format!("build-{version}"));
        fs::create_dir_all(tree.join("bin")).unwrap();
        fs::write(tree.join("bin/ferrune"), program(version)).unwrap();
        fs::set_permissions(tree.join("bin/ferrune"), PermissionsExt::from_mode(0o755)).unwrap();
        let archive = self.dir.path().join(format!("{version}.tar.zst"));
        pack_dir(&tree, &archive, &PackOptions::default()).unwrap();
        let payload = fs::read(archive).unwrap();
        let manifest = ManifestBuildInput {
            app: APP_ID.into(),
            artifact: ARTIFACT.into(),
            channel: CHANNEL.into(),
            sequence: 1,
            version: version.into(),
            rollout_percent: 100,
            required: false,
            notes: None,
            targets: vec![TargetArtifactInput {
                target_key: "linux-x64-zst".into(),
                url: format!("{}{PAYLOAD}", self.server.base),
                size: payload.len() as u64,
                checksum: sha256_checksum(&payload),
                patches: Vec::new(),
            }],
        };
        self.server.serve("/latest.json", build_and_sign_manifest(&manifest, Some(key.secret_key())).unwrap());
        self.server.serve(PAYLOAD, payload.clone());
        payload
    }

    /// GitHub's answer for the latest release, `version`.
    fn release(&self, version: &str) {
        let body = format!(r#"{{"tag_name":"v{version}","html_url":"https://github.com/x","assets":[{{"name":"latest.json"}}]}}"#);
        self.server.serve("/repos/adhi-thirumala/ferrune/releases/latest", body);
    }

    fn updates(&self, keys: Vec<[u8; 32]>) -> Running {
        let mut config = config(INSTALLED, self.dir.path().join("updates"), keys);
        config.auto_check = false;
        let store = Arc::new(MemoryUpdateStore::default());
        let (wake, woken) = mpsc::channel();
        let consent: QuitRequester = Arc::new(|_, reply| reply(QuitDecision::Cancelled));
        let waker: Waker = Arc::new(move || {
            let _ = wake.send(());
        });
        let updates = Updates::run(self.exe(), Source::at(&self.server.base), config, store, consent, waker);
        Running { updates, woken }
    }

    fn trusting_updates(&self) -> Running {
        self.updates(vec![self.key.public_key])
    }
}

struct Running {
    updates: Updates,
    woken: mpsc::Receiver<()>,
}

impl Running {
    /// Checks for updates and returns every status shown until the updater rests.
    fn check(&mut self) -> Vec<Status> {
        self.updates.check();
        let mut seen = vec![self.updates.status.clone()];
        let deadline = Instant::now() + Duration::from_secs(60);
        while matches!(self.updates.status, Status::Checking | Status::Downloading { .. } | Status::Preparing { .. }) {
            self.woken.recv_timeout(deadline - Instant::now()).expect("the updater reports back");
            self.updates.poll();
            if seen.last() != Some(&self.updates.status) {
                seen.push(self.updates.status.clone());
            }
        }
        seen
    }

    fn settled(&mut self) -> Status {
        self.check().pop().unwrap()
    }
}

#[test]
fn a_newer_signed_release_is_downloaded_and_ready() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0", &fixture.key);
    let mut running = fixture.trusting_updates();
    let seen = running.check();
    assert_eq!(seen.first(), Some(&Status::Checking));
    assert!(seen.iter().any(|status| matches!(status, Status::Downloading { version, .. } if version == "1.3.0")), "{seen:?}");
    assert_eq!(seen.last(), Some(&Status::Ready { version: "1.3.0".into() }));
    assert!(running.updates.installs);
    // Nothing is replaced before the person restarts.
    assert_eq!(fs::read(fixture.exe()).unwrap(), program(INSTALLED));
}

#[test]
fn a_declined_restart_leaves_the_update_ready() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0", &fixture.key);
    let mut running = fixture.trusting_updates();
    running.check();
    running.updates.restart();
    let deadline = Instant::now() + Duration::from_secs(20);
    while matches!(running.updates.status, Status::Restarting { .. }) {
        running.woken.recv_timeout(deadline - Instant::now()).expect("the updater reports back");
        assert!(!running.updates.poll().quit);
    }
    assert_eq!(running.updates.status, Status::Ready { version: "1.3.0".into() });
    assert_eq!(fs::read(fixture.exe()).unwrap(), program(INSTALLED));
}

#[test]
fn the_same_or_an_older_release_is_not_offered() {
    let fixture = Fixture::new();
    for version in [INSTALLED, "1.1.9", "1.2.0-rc.1"] {
        fixture.publish(version, &fixture.key);
        assert_eq!(fixture.trusting_updates().settled(), Status::UpToDate, "{version}");
    }
    assert!(!fixture.server.was_asked_for(PAYLOAD));
}

#[test]
fn a_manifest_signed_by_another_key_is_rejected() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0", &generate_keypair().unwrap());
    let status = fixture.trusting_updates().settled();
    assert!(matches!(&status, Status::Failed(err) if err.contains("signature")), "{status:?}");
    assert!(!fixture.server.was_asked_for(PAYLOAD));
}

#[test]
fn a_manifest_changed_after_signing_is_rejected() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0", &fixture.key);
    let manifest = String::from_utf8(fixture.server.files.lock().unwrap()["/latest.json"].clone()).unwrap();
    fixture.server.serve("/latest.json", manifest.replace("1.3.0", "1.4.0"));
    let status = fixture.trusting_updates().settled();
    assert!(matches!(&status, Status::Failed(err) if err.contains("signature")), "{status:?}");
    assert!(!fixture.server.was_asked_for(PAYLOAD));
}

#[test]
fn an_unsigned_manifest_is_rejected() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0", &fixture.key);
    let manifest = String::from_utf8(fixture.server.files.lock().unwrap()["/latest.json"].clone()).unwrap();
    fixture.server.serve("/latest.json", manifest.replace("\"signature\"", "\"unsigned\""));
    let status = fixture.trusting_updates().settled();
    assert!(matches!(&status, Status::Failed(err) if err.contains("signature")), "{status:?}");
}

#[test]
fn a_tampered_payload_is_rejected() {
    let fixture = Fixture::new();
    let mut payload = fixture.publish("1.3.0", &fixture.key);
    let middle = payload.len() / 2;
    payload[middle] ^= 1;
    fixture.server.serve(PAYLOAD, payload);
    let mut running = fixture.trusting_updates();
    let status = running.settled();
    assert!(matches!(status, Status::Failed(_)), "{status:?}");
    assert!(fixture.server.was_asked_for(PAYLOAD));
    assert_eq!(fs::read(fixture.exe()).unwrap(), program(INSTALLED));
}

#[test]
fn without_a_key_a_release_is_only_announced() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0", &fixture.key);
    fixture.release("1.3.0");
    let mut running = fixture.updates(Vec::new());
    assert_eq!(running.settled(), Status::Available { version: "1.3.0".into() });
    assert!(!running.updates.installs);
    assert!(!fixture.server.was_asked_for("/latest.json"));
    assert!(!fixture.server.was_asked_for(PAYLOAD));

    fixture.release(INSTALLED);
    assert_eq!(fixture.updates(Vec::new()).settled(), Status::UpToDate);
}

#[test]
fn system_packages_are_never_replaced() {
    use rune_update::linux::InstallKind::{AppImageExternal, Deb, Rpm};
    for kind in [Deb, Rpm, AppImageExternal] {
        assert_eq!(Owner::of(&kind), Owner::Person, "{kind:?}");
    }
    let fixture = Fixture::new();
    fixture.publish("1.3.0", &fixture.key);
    fixture.release("1.3.0");
    let config = config(INSTALLED, fixture.dir.path().join("updates"), vec![fixture.key.public_key]);
    let store = Arc::new(MemoryUpdateStore::default());
    let package = updater(Owner::Person, &fixture.exe(), &Source::at(&fixture.server.base), config, store).unwrap();
    let url = "https://github.com/adhi-thirumala/ferrune/releases/tag/v1.3.0";
    assert_eq!(package.check(), Ok(Some(Target::External { version: "1.3.0".into(), url: url.into() })));
    assert!(package.stage(&|_, _, _| {}).is_err());
    assert!(package.install().is_err());
    assert!(!package.supports_install_on_quit());
    assert!(!fixture.server.was_asked_for(PAYLOAD));
}

/// Runs in its own process, where [`a_flatpak_never_replaces_itself`] sets the environment.
#[test]
#[ignore = "run by a_flatpak_never_replaces_itself"]
fn inside_a_flatpak() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0", &fixture.key);
    fixture.release("1.3.0");
    let mut running = fixture.trusting_updates();
    assert_eq!(running.settled(), Status::Available { version: "1.3.0".into() });
    assert!(!running.updates.installs);
    assert!(!fixture.server.was_asked_for(PAYLOAD));
}

#[test]
fn a_flatpak_never_replaces_itself() {
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "update::tests::inside_a_flatpak", "--ignored"])
        .env("FLATPAK_ID", APP_ID)
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success() && output.contains("1 passed"), "{output}");
}

#[test]
fn a_distribution_package_belongs_to_its_package_manager() {
    let config = config(INSTALLED, PathBuf::new(), Vec::new());
    assert_eq!(owner(Path::new("/usr/bin/ferrune"), &config), Some(Owner::Person));
}

#[test]
fn a_binary_nobody_installed_is_not_updated() {
    let fixture = Fixture::new();
    fixture.publish("1.3.0", &fixture.key);
    fs::remove_file(fixture.dir.path().join("Ferrune/install.json")).unwrap();
    assert_eq!(fixture.trusting_updates().settled(), Status::Off);
    assert!(fixture.server.asked.lock().unwrap().is_empty());
}

#[test]
fn every_embedded_key_is_valid() {
    let lines = PUBLIC_KEYS.lines().filter(|line| !line.trim().is_empty() && !line.trim().starts_with('#')).count();
    assert_eq!(trusted_keys(PUBLIC_KEYS).len(), lines, "packaging/update/public-keys has a line that isn't a key");
}

#[test]
fn keys_are_read_past_comments_and_damage() {
    let key = [7; 32];
    let file = format!("# comment\n\n{}\nnot a key\n{}\n", STANDARD.encode(key), STANDARD.encode([1; 31]));
    assert_eq!(trusted_keys(&file), [key]);
}
