//! Updating Ferrune on Windows and macOS, on Rune's updater (`rune-update`): the feed,
//! signatures, staging and the swap are its work. Linux packages have their package manager, so
//! there this module only exists for its tests.
//!
//! - Checks run in the background. A new version is only ever offered: nothing is downloaded until
//!   the person asks for it ([`Consent`]), and nothing installed until they restart into it.
//! - The macOS app and a Windows setup install replace themselves, with payloads named by a
//!   manifest signed for one of [`PUBLIC_KEYS`].
//! - Other Windows copies, and builds without a public key, only link to the release.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ferrune_l10n::{Msg, msg};
use rune::{Waker, prefs::Prefs};
use rune_update::{
    config::UpdaterConfig,
    engine::UpdateEngine,
    feed::{Feed, FeedOutcome, GitHubReleasesFeed, StaticJsonFeed},
    hooks::UpdateHooks,
    machine::{Target, View},
    model::{InstallKind, LinuxPkgKind, TargetArch, TargetOs, TargetPlatform},
    platform::{LastApplyFailure, Platform, Report},
    service::{MakePlatform, QuitRequester, Ticket, UpdaterService},
    store::UpdateStore,
    transport::UreqTransport,
    trust::{SignatureMode, TrustPolicy},
};
use tracing::{info, warn};

use crate::APP_ID;

#[cfg(any(windows, target_os = "macos"))]
mod native;
#[cfg(any(windows, target_os = "macos"))]
pub use native::{start, startup};
#[cfg(test)]
mod tests;

/// Trusted manifest signing keys; the file documents how to make one.
const PUBLIC_KEYS: &str = include_str!("../../../packaging/update/public-keys");
const OWNER: &str = "adhi-thirumala";
const REPO: &str = "ferrune";
/// Names the release workflow signs into the manifest, beside [`APP_ID`].
const ARTIFACT: &str = "desktop";
const CHANNEL: &str = "stable";
/// As often as Element looks.
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// The preference for checking in the background.
const AUTOMATIC: &str = "updates.automatic";

/// What to show about updates.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// This copy of Ferrune isn't ours to update.
    Off,
    Idle,
    Checking,
    UpToDate,
    /// `installs`: Ferrune can put it in place, rather than link to the release.
    Available { version: String, installs: bool },
    /// `fraction` is `None` until the size is known.
    Downloading { version: String, fraction: Option<f32> },
    /// Downloaded; being unpacked and verified.
    Preparing { version: String },
    /// Installed by restarting.
    Ready { version: String },
    Restarting { version: String },
    /// Already in place; this process still runs the old version.
    Installed { version: String },
    /// A check the person asked for, or getting `version`, failed.
    Failed { version: Option<String>, error: String },
}

/// The running updater. Its work happens on a task queue; [`Updates::poll`] picks up results.
pub struct Updates {
    pub status: Status,
    /// Look for new versions in the background.
    pub automatic: bool,
    /// The version whose popup the person closed.
    dismissed: Option<String>,
    /// `None` where updating is off: headless runs, development builds and tests.
    service: Option<UpdaterService>,
    offer: Arc<Mutex<Offer>>,
    /// Where `automatic` is saved.
    store: Option<Arc<Mutex<Prefs>>>,
    /// The person's last request, until it's answered.
    asked: Option<Ticket>,
    /// The version that request is getting.
    getting: Option<String>,
    failed: Option<Status>,
}

impl Updates {
    pub fn off() -> Self {
        Self {
            status: Status::Off,
            automatic: true,
            dismissed: None,
            service: None,
            offer: Arc::default(),
            store: None,
            asked: None,
            getting: None,
            failed: None,
        }
    }

    /// Starts the updater `make` finds. It returns at once: finding out how Ferrune is installed
    /// and every request happen on the updater's own queue, which calls `waker` with news.
    fn run(
        make: MakePlatform,
        mut config: UpdaterConfig,
        state: Arc<dyn UpdateStore>,
        store: Option<Arc<Mutex<Prefs>>>,
        may_restart: QuitRequester,
        waker: Waker,
    ) -> Self {
        let offer = Arc::<Mutex<Offer>>::default();
        let consent = {
            let offer = offer.clone();
            Box::new(move || Some(Arc::new(Consent { inner: make()?, offer }) as Arc<dyn Platform>))
        };
        let automatic = store.as_ref().and_then(|store| lock(store).get(AUTOMATIC)).unwrap_or(true);
        config.auto_check = automatic;
        let service = UpdaterService::start(&config, consent, Some(state), Some(Arc::new(Log)), Some(may_restart), Some(waker));
        Self { status: Status::Idle, automatic, service: Some(service), offer, store, ..Self::off() }
    }

    /// Looks for a new version now, and reports it if that fails.
    pub fn check(&mut self) {
        self.ask(None, UpdaterService::check);
    }

    pub fn download(&mut self) {
        let mut offer = lock(&self.offer);
        let Some(Target::Restart(version)) = offer.found.clone() else { return };
        offer.chosen = Some(version.clone());
        drop(offer);
        self.ask(Some(version), UpdaterService::check);
    }

    /// Quits into the downloaded version.
    pub fn restart(&mut self) {
        if let Status::Ready { version } = &self.status {
            self.ask(Some(version.clone()), UpdaterService::install);
        }
    }

    fn ask(&mut self, getting: Option<String>, request: fn(&mut UpdaterService) -> Ticket) {
        let Some(service) = &mut self.service else { return };
        if let Some(ticket) = self.asked.replace(request(service)) {
            service.forget(ticket);
        }
        self.getting = getting;
        self.status = self.current();
    }

    /// What the popup shows, unless the person closed it for this version.
    pub fn prompt(&self) -> Option<(&Status, &str)> {
        let version = match &self.status {
            Status::Available { version, .. }
            | Status::Downloading { version, .. }
            | Status::Preparing { version }
            | Status::Ready { version }
            | Status::Failed { version: Some(version), .. } => version,
            _ => return None,
        };
        (self.dismissed.as_ref() != Some(version)).then_some((&self.status, version))
    }

    /// Closes the popup for `version` until Ferrune starts again; Help & About still has it.
    pub fn dismiss(&mut self, version: String) {
        self.dismissed = Some(version);
    }

    pub fn set_automatic(&mut self, on: bool) {
        self.automatic = on;
        if let Some(service) = &mut self.service {
            service.set_auto_check_enabled(on);
        }
        let Some(store) = self.store.clone() else { return };
        let spawned = rune::task::spawn("ferrune save preferences", move || {
            if let Err(err) = lock(&store).set(AUTOMATIC, &on) {
                warn!("couldn't save the {AUTOMATIC} preference: {err}");
            }
        });
        if let Err(err) = spawned {
            warn!("couldn't save preferences: {err}");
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
        let polled = Polled { quit: service.take_handoff_quit(), error: service.take_apply_error() };
        let view = &service.snapshot().state;
        // Only an error that answers the person is shown; a background check fails in the log.
        let error = if let View::Error(error) = view { Some(error.clone()) } else { None };
        if error.is_none() && *view != View::Checking {
            self.failed = None;
        }
        if self.asked.is_some_and(|ticket| service.take_answer(ticket).is_some()) {
            self.asked = None;
            let version = self.getting.take();
            self.failed = error.map(|error| Status::Failed { version, error });
        }
        self.status = self.current();
        polled
    }

    fn current(&self) -> Status {
        let Some(service) = &self.service else { return Status::Off };
        let snapshot = service.snapshot();
        match (snapshot.state.clone(), &self.getting) {
            // The download starts as soon as the updater's queue gets to it.
            (View::Checking | View::DownloadRequired(_), Some(version)) => {
                Status::Downloading { version: version.clone(), fraction: None }
            }
            (View::Disabled, _) => Status::Off,
            (View::Idle, _) => Status::Idle,
            (View::Starting | View::Checking, _) => Status::Checking,
            (View::UpToDate, _) => Status::UpToDate,
            (View::DownloadRequired(version), None) => {
                Status::Available { version, installs: matches!(lock(&self.offer).found, Some(Target::Restart(_))) }
            }
            (View::Downloading(version), _) => match snapshot.progress {
                Some(progress) if !progress.step.downloads() => Status::Preparing { version },
                progress => Status::Downloading { version, fraction: progress.and_then(|p| p.fraction()).map(|f| f as f32) },
            },
            (View::Ready(version), _) => Status::Ready { version },
            (View::Installing(version), _) => Status::Restarting { version },
            (View::Installed(version), _) => Status::Installed { version },
            (View::Error(_), _) => self.failed.clone().unwrap_or(Status::Idle),
        }
    }
}

/// What the app must do after a [`Updates::poll`].
#[derive(Default)]
pub struct Polled {
    /// Quit: a helper process waits for that to swap the new version in and start it.
    pub quit: bool,
    /// Why the last restart didn't end in the new version.
    pub error: Option<String>,
}

pub fn release_url(version: &str) -> String {
    format!("https://github.com/{OWNER}/{REPO}/releases/tag/v{version}")
}

/// What the last check found, and what became of it.
#[derive(Default)]
struct Offer {
    found: Option<Target>,
    /// The version the person asked to download.
    chosen: Option<String>,
    /// `found` is downloaded, and stays the offer until the restart.
    staged: bool,
}

/// Puts the person between finding a version and downloading it. The updater fetches whatever a
/// check calls installable, so until they choose a version it's reported as one to get by hand.
struct Consent {
    inner: Arc<dyn Platform>,
    offer: Arc<Mutex<Offer>>,
}

impl Platform for Consent {
    fn version(&self) -> &str {
        self.inner.version()
    }

    fn check(&self) -> Result<Option<Target>, String> {
        // The choice was for the release already found and verified; asking again could only fail
        // or find another.
        let offer = lock(&self.offer);
        if let Some(Target::Restart(version)) = &offer.found
            && (offer.staged || offer.chosen.as_ref() == Some(version))
        {
            return Ok(offer.found.clone());
        }
        drop(offer);
        let found = self.inner.check();
        let mut offer = lock(&self.offer);
        match found {
            Ok(found) => {
                if !matches!(&found, Some(Target::Restart(version)) if offer.chosen.as_ref() == Some(version)) {
                    offer.chosen = None;
                }
                offer.found = found;
            }
            Err(err) => {
                warn!("couldn't check for updates: {err}");
                // The person may have chosen the earlier find while this was waiting.
                if offer.chosen.is_none() {
                    return Err(err);
                }
            }
        }
        Ok(match offer.found.clone() {
            Some(Target::Restart(version)) if offer.chosen.as_ref() != Some(&version) => {
                Some(Target::External { url: release_url(&version), version })
            }
            found => found,
        })
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let staged = self.inner.stage(report);
        let mut offer = lock(&self.offer);
        offer.chosen = None;
        offer.staged = staged.is_ok();
        staged.inspect_err(|err| warn!("couldn't download the update: {err}"))
    }

    fn install(&self) -> Result<(), String> {
        self.install_with_click_epoch_us(None)
    }

    fn install_with_click_epoch_us(&self, at: Option<u64>) -> Result<(), String> {
        self.inner.install_with_click_epoch_us(at).inspect_err(|err| {
            warn!("couldn't install the update: {err}");
            lock(&self.offer).staged = false;
        })
    }

    fn has_staged(&self) -> bool {
        lock(&self.offer).staged
    }

    fn relaunches(&self) -> bool {
        self.inner.relaunches()
    }

    fn peek_last_apply_failure(&self) -> Option<LastApplyFailure> {
        self.inner.peek_last_apply_failure()
    }

    fn clear_last_apply_failure(&self) {
        self.inner.clear_last_apply_failure();
    }

    fn pending_version_digest(&self) -> Option<(String, Option<String>)> {
        self.inner.pending_version_digest()
    }

    fn staged_digest(&self) -> Option<String> {
        self.inner.staged_digest()
    }

    fn is_install_intact(&self) -> bool {
        self.inner.is_install_intact()
    }

    fn cancel_in_flight(&self) {
        self.inner.cancel_in_flight();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

/// Where releases are announced.
struct Source {
    /// The signed manifest naming each platform's payload.
    manifest: String,
    /// The GitHub API, asked for no more than the latest release's version.
    api: String,
}

impl Source {
    /// A server of our own, for development and tests.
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

/// Leaves `auto_install_on_ready` and `install_on_quit` off: only the person's restart installs.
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

/// Makes the backend that replaces this copy of Ferrune.
type Installer = Box<dyn FnOnce(Arc<UpdateEngine>) -> Option<Arc<dyn Platform>> + Send>;

/// The updater for this copy of Ferrune: `installer`'s where there is one and releases can be
/// verified, else one that only announces them.
fn platform(installer: Option<Installer>, source: &Source, config: UpdaterConfig, state: Arc<dyn UpdateStore>) -> Option<Arc<dyn Platform>> {
    let engine = |feed: Arc<dyn Feed>| Arc::new(UpdateEngine::new(config.clone(), feed, Arc::new(UreqTransport::new()), state));
    match installer.filter(|_| !config.trust.ed25519_public_keys.is_empty()) {
        Some(installer) => {
            info!("this copy of Ferrune installs its own updates");
            installer(engine(Arc::new(StaticJsonFeed::new(&source.manifest).with_expected_identity(APP_ID, ARTIFACT, CHANNEL))))
        }
        None => {
            info!("this copy of Ferrune only announces updates");
            // No release has an asset with an empty name, so the feed answers from the release
            // itself instead of a manifest that would need verifying.
            let feed = GitHubReleasesFeed::rest_api(OWNER, REPO).with_api_base(&source.api).with_asset_name("");
            Some(Arc::new(Notifier(engine(Arc::new(feed)))))
        }
    }
}

/// Says that a release exists. It has no way to download or install one.
struct Notifier(Arc<UpdateEngine>);

const NOT_OURS: Msg = msg!("Ferrune can't replace this copy of itself");

impl Platform for Notifier {
    fn version(&self) -> &str {
        &self.0.config().current_version
    }

    fn check(&self) -> Result<Option<Target>, String> {
        let os = TargetOs::current().ok_or(NOT_OURS.tr())?;
        let arch = TargetArch::current().ok_or(NOT_OURS.tr())?;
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
        Err(NOT_OURS.tr().into())
    }

    fn install(&self) -> Result<(), String> {
        Err(NOT_OURS.tr().into())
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
