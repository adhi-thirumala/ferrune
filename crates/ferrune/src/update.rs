//! Keeping Ferrune up to date, on Rune's updater (`rune-update`): the feed, signatures, staging
//! and the swap are its work; this module says which copies of Ferrune may use it.
//!
//! - The macOS app, a Windows setup install and a writable AppImage or unpacked Linux install
//!   replace themselves, with payloads named by a manifest signed for one of [`PUBLIC_KEYS`].
//! - `.deb`, `.rpm`, Arch and Flatpak installs belong to their package manager, so Ferrune only
//!   says that a release exists. Without a public key, every copy does the same.
//! - Anything else (a store, Snap or Nix package, a plain binary) isn't checked at all.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use rune::{AppHandle, Tx, Waker, dirs::AppDirs, handoff::Handoff};
use rune_update::{
    apply::{ApplyHostConfig, run_if_asked_with},
    config::UpdaterConfig,
    engine::UpdateEngine,
    feed::{Feed, FeedOutcome, GitHubReleasesFeed, StaticJsonFeed},
    hooks::UpdateHooks,
    machine::{Target, View},
    model::{InstallKind, LinuxPkgKind, TargetArch, TargetOs, TargetPlatform},
    platform::{Platform, Report},
    policy,
    service::{Answer, QuitDecision, QuitRequester, Ticket, UpdaterService},
    store::{FileUpdateStore, UpdateStore},
    transport::UreqTransport,
    trust::{SignatureMode, TrustPolicy},
};
use tracing::{info, warn};

use crate::{APP_ID, app::State, desktop::Preferences};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Trusted manifest signing keys; the file documents how to make one.
const PUBLIC_KEYS: &str = include_str!("../../../packaging/update/public-keys");
const OWNER: &str = "adhi-thirumala";
const REPO: &str = "ferrune";
/// Names the release workflow signs into the manifest, beside [`APP_ID`].
const ARTIFACT: &str = "desktop";
const CHANNEL: &str = "stable";
/// As often as Element looks.
const CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// What to show about updates.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// This copy of Ferrune isn't ours to update.
    Off,
    Idle,
    Checking,
    UpToDate,
    /// `fraction` is `None` until the size is known.
    Downloading { version: String, fraction: Option<f32> },
    /// Downloaded; being unpacked and verified.
    Preparing { version: String },
    /// Installed by the next restart.
    Ready { version: String },
    /// Released, for the person to download.
    Available { version: String },
    Restarting { version: String },
    /// Already in place; this process still runs the old version.
    Installed { version: String },
    Failed(String),
}

/// The running updater. Its work happens on a task queue; [`Updates::poll`] picks up results.
pub struct Updates {
    pub status: Status,
    /// This copy of Ferrune replaces itself, rather than pointing at the release.
    pub installs: bool,
    /// `None` where updating is off: headless runs, development builds and tests.
    service: Option<UpdaterService>,
    check: Option<Ticket>,
    restart: Option<Ticket>,
}

/// What the app must do after a [`Updates::poll`].
#[derive(Default)]
pub struct Polled {
    /// Quit: a helper process waits for that to swap the new version in and start it.
    pub quit: bool,
    /// An install that failed, now or while Ferrune was closed.
    pub error: Option<String>,
}

impl Updates {
    pub fn off() -> Self {
        Self { status: Status::Off, installs: false, service: None, check: None, restart: None }
    }

    /// Starts checking in the background, unless this is a headless or development run.
    /// Development builds take part when `FERRUNE_UPDATE_FEED` names a server to ask instead.
    pub fn start(app: AppHandle<State>, dirs: &AppDirs, prefs: &Preferences) -> Self {
        let dev = cfg!(debug_assertions);
        let feed = dev.then(|| std::env::var("FERRUNE_UPDATE_FEED").ok()).flatten();
        let decision = policy::decide(policy::StartInputs {
            headless: rune::is_headless(),
            rooted: dirs.is_rooted(),
            harness_writes: false,
            opt_in: feed.is_some(),
        });
        if !decision.allowed() || (dev && feed.is_none()) {
            return Self::off();
        }
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(err) => {
                warn!("updates are off: {err}");
                return Self::off();
            }
        };
        let source = feed.map_or_else(Source::github, |base| Source::at(&base));
        let mut config = config(VERSION, dirs.cache().join("updates"), trusted_keys(PUBLIC_KEYS));
        config.auto_check = prefs.auto_update;
        config.install_on_quit = prefs.update_on_quit;
        let store = Arc::new(FileUpdateStore::new(dirs.state().join("updates.json")));
        let consent = {
            let app = app.clone();
            Arc::new(move |_, reply: Box<dyn FnOnce(QuitDecision) + Send>| {
                app.update(move |s: &mut State, _: &mut Tx| {
                    // A newer version may have been downloading since the press.
                    let in_call = s.calls.call.is_some();
                    if in_call {
                        s.updates.forget_restart();
                    }
                    reply(if in_call { QuitDecision::Cancelled } else { QuitDecision::Approved });
                });
            })
        };
        let waker: Waker = Arc::new(move || app.update(crate::ui::update::poll));
        Self::run(exe, source, config, store, consent, waker)
    }

    fn run(
        exe: PathBuf,
        source: Source,
        config: UpdaterConfig,
        store: Arc<dyn UpdateStore>,
        consent: QuitRequester,
        waker: Waker,
    ) -> Self {
        let make = {
            let (config, store) = (config.clone(), store.clone());
            Box::new(move || platform(&exe, &source, config, store))
        };
        let service = UpdaterService::start(&config, make, Some(store), Some(Arc::new(Log)), Some(consent), Some(waker));
        Self { status: status(&service), installs: false, service: Some(service), check: None, restart: None }
    }

    /// Looks for a new version now, and downloads it where Ferrune installs its own updates.
    pub fn check(&mut self) {
        if let Some(service) = self.service.as_mut().filter(|_| self.check.is_none()) {
            self.check = Some(service.check());
            self.status = status(service);
        }
    }

    /// Reports download progress from now on; a background download is silent until watched.
    pub fn watch(&mut self) {
        if matches!(self.status, Status::Downloading { .. } | Status::Preparing { .. }) {
            self.check();
        }
    }

    /// Quits into the downloaded version.
    pub fn restart(&mut self) {
        if let Some(service) = self.service.as_mut().filter(|_| self.restart.is_none()) {
            self.restart = Some(service.install());
            self.status = status(service);
        }
    }

    fn forget_restart(&mut self) {
        if let (Some(service), Some(ticket)) = (&mut self.service, self.restart.take()) {
            service.forget(ticket);
        }
    }

    pub fn set_automatic(&mut self, on: bool) {
        if let Some(service) = &mut self.service {
            service.set_auto_check_enabled(on);
        }
    }

    pub fn set_on_quit(&mut self, on: bool) {
        if let Some(service) = &mut self.service {
            service.set_install_on_quit(on);
        }
    }

    /// Checks pause while Ferrune has been in the background for a while.
    pub fn set_focused(&mut self, focused: bool) {
        if let Some(service) = &mut self.service {
            service.set_app_focused(focused);
        }
    }

    /// Takes in what the updater did since the last call.
    pub fn poll(&mut self) -> Polled {
        let Some(service) = &mut self.service else { return Polled::default() };
        service.poll();
        let mut polled = Polled { quit: service.take_handoff_quit(), error: service.take_apply_error() };
        // A failed check is the status; it needs no other answer.
        if self.check.is_some_and(|ticket| service.take_answer(ticket).is_some()) {
            self.check = None;
        }
        if let Some(Answer::Installed(result)) = self.restart.and_then(|ticket| service.take_answer(ticket)) {
            self.restart = None;
            polled.error = result.err().or(polled.error);
        }
        self.status = status(service);
        self.installs = service.supports_install_on_quit();
        polled
    }

    /// Ferrune is quitting: installs a downloaded version on the way out, if the person lets it.
    pub fn quit(&mut self) {
        if let Some(service) = &mut self.service {
            service.quitting();
            service.finish_quit();
        }
    }
}

fn status(service: &UpdaterService) -> Status {
    let snapshot = service.snapshot();
    match snapshot.state.clone() {
        View::Disabled => Status::Off,
        View::Idle => Status::Idle,
        View::Starting | View::Checking => Status::Checking,
        View::UpToDate => Status::UpToDate,
        View::Downloading(version) => match snapshot.progress {
            Some(progress) if !progress.step.downloads() => Status::Preparing { version },
            progress => Status::Downloading { version, fraction: progress.and_then(|p| p.fraction()).map(|f| f as f32) },
        },
        View::Ready(version) => Status::Ready { version },
        View::DownloadRequired(version) => Status::Available { version },
        View::Installing(version) => Status::Restarting { version },
        View::Installed(version) => Status::Installed { version },
        View::Error(err) => Status::Failed(err),
    }
}

/// The page with a release's notes and installers.
pub fn release_url(version: &str) -> String {
    format!("https://github.com/{OWNER}/{REPO}/releases/tag/v{version}")
}

/// Update work a process does instead of running the app: swapping in a new version, the Windows
/// installer and uninstaller, and `--version`, which a new version must answer before it's
/// trusted. Call first in `main`, before any thread or file is touched.
pub fn startup() {
    let host = ApplyHostConfig::new(|| AppDirs::new(APP_ID).map(|dirs| dirs.data().to_owned()));
    #[cfg(target_os = "linux")]
    let host = host.with_linux(|| linux_config(&config(VERSION, PathBuf::new(), Vec::new())));
    #[cfg(windows)]
    let host = host.with_windows(|| rune_update::windows::supervisor::SupervisorConfig {
        product: Some(product()),
        ..Default::default()
    });
    run_if_asked_with(host);
    let banner = format!("{REPO} {VERSION} ({CHANNEL})");
    Handoff::new().stage_warm_banner(&banner).init();
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--version") {
        println!("{banner}");
        std::process::exit(0);
    }
}

/// Where releases are announced.
struct Source {
    /// The signed manifest naming each platform's payload.
    manifest: String,
    /// The GitHub API, asked for no more than the latest release's version.
    api: String,
}

impl Source {
    fn github() -> Self {
        Self {
            manifest: format!("https://github.com/{OWNER}/{REPO}/releases/latest/download/latest.json"),
            api: "https://api.github.com".into(),
        }
    }

    fn at(base: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self { manifest: format!("{base}/latest.json"), api: base.into() }
    }
}

/// The keys in `file`: one per line, `#` starts a comment. A line that isn't a key is dropped,
/// so a damaged file never trusts more than it says.
fn trusted_keys(file: &str) -> Vec<[u8; 32]> {
    let lines = file.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#'));
    lines.filter_map(|line| STANDARD.decode(line).ok()?.try_into().ok()).collect()
}

fn config(version: &str, updates_dir: PathBuf, keys: Vec<[u8; 32]>) -> UpdaterConfig {
    let mut config = UpdaterConfig::new("Ferrune", version).with_updates_dir(updates_dir).with_trust(TrustPolicy {
        ed25519_public_keys: keys,
        signature_mode: SignatureMode::Required,
        enforce_monotonic_sequence: true,
        ..TrustPolicy::default()
    });
    config.bundle_id = APP_ID.into();
    config.check_interval = CHECK_INTERVAL;
    config
}

/// The updater for the copy of Ferrune at `exe`; `None` when it isn't ours to update.
fn platform(exe: &Path, source: &Source, config: UpdaterConfig, store: Arc<dyn UpdateStore>) -> Option<Arc<dyn Platform>> {
    updater(owner(exe, &config)?, exe, source, config, store)
}

fn updater(
    owner: Owner,
    exe: &Path,
    source: &Source,
    config: UpdaterConfig,
    store: Arc<dyn UpdateStore>,
) -> Option<Arc<dyn Platform>> {
    let signed = !config.trust.ed25519_public_keys.is_empty();
    info!("this copy of Ferrune is updated by {owner:?}; releases can be verified: {signed}");
    if owner == Owner::Ferrune && signed {
        let feed = StaticJsonFeed::new(&source.manifest).with_expected_identity(APP_ID, ARTIFACT, CHANNEL);
        installer(exe, engine(config, Arc::new(feed), store))
    } else {
        // No release has an asset with an empty name, so the feed answers from the release itself
        // instead of a manifest that would need verifying.
        let feed = GitHubReleasesFeed::rest_api(OWNER, REPO).with_api_base(&source.api).with_asset_name("");
        Some(Arc::new(Notifier(engine(config, Arc::new(feed), store))))
    }
}

fn engine(config: UpdaterConfig, feed: Arc<dyn Feed>, store: Arc<dyn UpdateStore>) -> Arc<UpdateEngine> {
    Arc::new(UpdateEngine::new(config, feed, Arc::new(UreqTransport::new()), store))
}

/// Who may replace the installed files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Ferrune,
    /// The package manager, or whoever unpacked it somewhere Ferrune can't write.
    #[cfg_attr(target_os = "macos", expect(dead_code, reason = "an app bundle always belongs to itself there"))]
    Person,
}

#[cfg(target_os = "linux")]
impl Owner {
    fn of(kind: &rune_update::linux::InstallKind) -> Self {
        use rune_update::linux::InstallKind::{AppImageExternal, AppImageInPlace, Deb, Rpm, UnpackedInPlace};
        match kind {
            AppImageInPlace { .. } | UnpackedInPlace { .. } => Self::Ferrune,
            AppImageExternal | Deb | Rpm => Self::Person,
        }
    }
}

#[cfg(target_os = "linux")]
fn owner(exe: &Path, config: &UpdaterConfig) -> Option<Owner> {
    use rune_update::linux::{detect::is_externally_managed, detect_install};
    // Asked first: inside the sandbox nothing else about the install can be trusted. Ferrune's
    // Flatpak comes from the release page, so no remote announces a new one.
    if std::env::var_os("FLATPAK_ID").is_some() || Path::new("/.flatpak-info").exists() {
        return Some(Owner::Person);
    }
    if let Some(kind) = detect_install(exe, &linux_config(config)) {
        return Some(Owner::of(&kind));
    }
    // Other distributions' packages, such as Arch's.
    (exe.starts_with("/usr") && !is_externally_managed(exe)).then_some(Owner::Person)
}

#[cfg(target_os = "macos")]
fn owner(exe: &Path, _: &UpdaterConfig) -> Option<Owner> {
    let exe = exe.canonicalize().ok()?;
    rune_update::macos::bundle_root_from_exe(&exe).filter(|app| !app.starts_with("/nix/store")).map(|_| Owner::Ferrune)
}

#[cfg(windows)]
fn owner(exe: &Path, _: &UpdaterConfig) -> Option<Owner> {
    use rune_update::win_install::{has_receipt, installed_by_setup};
    if rune_update::windows::is_externally_managed() {
        return None;
    }
    // Only a folder the installer made is Ferrune's alone to swap.
    let (root, product) = (exe.parent()?, product());
    Some(if has_receipt(&product, root) || installed_by_setup(&product, root) { Owner::Ferrune } else { Owner::Person })
}

#[cfg(target_os = "linux")]
fn installer(exe: &Path, engine: Arc<UpdateEngine>) -> Option<Arc<dyn Platform>> {
    let config = linux_config(engine.config());
    rune_update::linux::Linux::with_engine(exe, config, engine, Arc::new(Log)).map(|linux| Arc::new(linux) as _)
}

#[cfg(target_os = "macos")]
fn installer(exe: &Path, engine: Arc<UpdateEngine>) -> Option<Arc<dyn Platform>> {
    use rune_update::macos::{MacPlatform, MacUpdateConfig};
    let config = engine.config().clone();
    MacPlatform::with_engine(exe, config, MacUpdateConfig::default(), engine, Arc::new(Log)).map(|mac| Arc::new(mac) as _)
}

#[cfg(windows)]
fn installer(exe: &Path, engine: Arc<UpdateEngine>) -> Option<Arc<dyn Platform>> {
    use rune_update::windows::{WindowsOptions, WindowsPlatform};
    let options = WindowsOptions { product: Some(product()), ..WindowsOptions::default() };
    WindowsPlatform::with_engine(exe, engine, Some(Arc::new(Log)), options).map(|windows| windows as _)
}

#[cfg(target_os = "linux")]
fn linux_config(config: &UpdaterConfig) -> rune_update::linux::LinuxUpdateConfig {
    rune_update::linux::LinuxUpdateConfig::from_updater(config).with_url_scheme(crate::desktop::URL_SCHEME)
}

/// What the Windows installer registers; `rune bundle` fills in the rest from Cargo.toml.
#[cfg(windows)]
fn product() -> rune_update::win_install::ProductSpec {
    rune_update::win_install::ProductSpec::new("Ferrune", APP_ID, "ferrune.exe", VERSION)
        .with_scheme(crate::desktop::URL_SCHEME)
        .with_app_artifact(APP_ID, ARTIFACT)
        .with_channels(CHANNEL, CHANNEL)
        .with_homepage(format!("https://github.com/{OWNER}/{REPO}"))
}

/// Says that a release exists, for copies Ferrune must not replace. It has no way to download or
/// install one.
struct Notifier(Arc<UpdateEngine>);

const NOT_OURS: &str = "Ferrune can't replace this copy of itself";

impl Platform for Notifier {
    fn version(&self) -> &str {
        &self.0.config().current_version
    }

    fn check(&self) -> Result<Option<Target>, String> {
        let os = TargetOs::current().ok_or(NOT_OURS)?;
        let arch = TargetArch::current().ok_or(NOT_OURS)?;
        let install = match os {
            TargetOs::Linux => InstallKind::Linux(LinuxPkgKind::Unknown),
            TargetOs::Macos => InstallKind::MacosApp,
            TargetOs::Windows => InstallKind::WindowsBundle,
        };
        let outcome = self.0.check_feed(TargetPlatform { os, arch, install }, &[]).map_err(|err| err.to_string())?;
        Ok(match outcome {
            FeedOutcome::Available(release) => {
                let version = release.offer.version;
                Some(Target::External { url: release_url(&version), version })
            }
            _ => None,
        })
    }

    fn stage(&self, _: Report<'_>) -> Result<(), String> {
        Err(NOT_OURS.into())
    }

    fn install(&self) -> Result<(), String> {
        Err(NOT_OURS.into())
    }

    fn external(&self) -> bool {
        true
    }
}

struct Log;

impl UpdateHooks for Log {
    fn on_log(&self, is_error: bool, message: &str) {
        if is_error {
            warn!("updater: {message}");
        } else {
            info!("updater: {message}");
        }
    }
}

#[cfg(test)]
#[path = "update_tests.rs"]
mod tests;
