//! The updater in the running app, and the Windows and macOS backends it installs with.

use std::{path::Path, sync::Arc};

use rune::{AppHandle, Tx, dirs::AppDirs, handoff::Handoff};
use rune_update::{
    apply::{ApplyHostConfig, run_if_asked_with},
    policy,
    service::QuitDecision,
    store::FileUpdateStore,
};
use tracing::warn;

use super::{CHANNEL, Installer, Log, OWNER, PUBLIC_KEYS, REPO, Source, Updates, config, platform, trusted_keys};
use crate::{APP_ID, app::State};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Update work a process does instead of running the app: swapping in a new version, the Windows
/// installer and uninstaller, and `--version`, which a new version must answer before it's
/// trusted. Call first in `main`, before any thread or file is touched.
pub fn startup() {
    let host = ApplyHostConfig::new(|| AppDirs::new(APP_ID).map(|dirs| dirs.data().to_owned()));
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

/// Starts checking in the background, unless this is a headless or development run.
/// Development builds take part when `FERRUNE_UPDATE_FEED` names a server to ask instead.
pub fn start(s: &mut State, app: AppHandle<State>, dirs: &AppDirs) {
    let dev = cfg!(debug_assertions);
    let feed = dev.then(|| std::env::var("FERRUNE_UPDATE_FEED").ok()).flatten();
    let decision = policy::decide(policy::StartInputs {
        headless: rune::is_headless(),
        rooted: dirs.is_rooted(),
        harness_writes: false,
        opt_in: feed.is_some(),
    });
    if !decision.allowed() || (dev && feed.is_none()) {
        return;
    }
    let source = feed.map_or_else(github, |base| Source::at(&base));
    let config = config(VERSION, dirs.cache().join("updates"), trusted_keys(PUBLIC_KEYS));
    let state = Arc::new(FileUpdateStore::new(dirs.state().join("updates.json")));
    let make = {
        let (config, state) = (config.clone(), state.clone());
        Box::new(move || {
            let exe = std::env::current_exe().inspect_err(|err| warn!("updates are off: {err}")).ok()?;
            platform(installer(&exe)?, &source, config, state)
        })
    };
    let may_restart = {
        let app = app.clone();
        Arc::new(move |_, reply: Box<dyn FnOnce(QuitDecision) + Send>| {
            app.update(move |s: &mut State, _: &mut Tx| reply(crate::ui::update::may_restart(s)));
        })
    };
    let waker = Arc::new(move || app.update(crate::ui::update::poll));
    s.updates = Updates::run(make, config, state, Some(s.desktop.store()), may_restart, waker);
}

fn github() -> Source {
    Source {
        manifest: format!("https://github.com/{OWNER}/{REPO}/releases/latest/download/latest.json"),
        api: "https://api.github.com".into(),
    }
}

/// How the copy of Ferrune at `exe` replaces itself: `None` when it isn't ours to update, and
/// `Some(None)` when Ferrune may say that a release exists but not install it.
#[cfg(target_os = "macos")]
fn installer(exe: &Path) -> Option<Option<Installer>> {
    use rune_update::macos::{MacPlatform, MacUpdateConfig, bundle_root_from_exe};
    let exe = exe.canonicalize().ok()?;
    bundle_root_from_exe(&exe).filter(|app| !app.starts_with("/nix/store"))?;
    Some(Some(Box::new(move |engine| {
        let config = engine.config().clone();
        MacPlatform::with_engine(&exe, config, MacUpdateConfig::default(), engine, Arc::new(Log)).map(|mac| Arc::new(mac) as _)
    })))
}

/// How the copy of Ferrune at `exe` replaces itself: `None` when it isn't ours to update, and
/// `Some(None)` when Ferrune may say that a release exists but not install it.
#[cfg(windows)]
fn installer(exe: &Path) -> Option<Option<Installer>> {
    use rune_update::{
        win_install::{has_receipt, installed_by_setup},
        windows::{WindowsOptions, WindowsPlatform, is_externally_managed},
    };
    if is_externally_managed() {
        return None;
    }
    // Only a folder the installer made is Ferrune's alone to swap.
    let (root, product) = (exe.parent()?, product());
    if !has_receipt(&product, root) && !installed_by_setup(&product, root) {
        return Some(None);
    }
    let exe = exe.to_owned();
    Some(Some(Box::new(move |engine| {
        let options = WindowsOptions { product: Some(product), ..WindowsOptions::default() };
        WindowsPlatform::with_engine(&exe, engine, Some(Arc::new(Log)), options).map(|windows| windows as _)
    })))
}

/// What the Windows installer registers; `rune bundle` fills in the rest from Cargo.toml.
#[cfg(windows)]
fn product() -> rune_update::win_install::ProductSpec {
    rune_update::win_install::ProductSpec::new("Ferrune", APP_ID, "ferrune.exe", VERSION)
        .with_scheme(crate::desktop::URL_SCHEME)
        .with_app_artifact(APP_ID, super::ARTIFACT)
        .with_channels(CHANNEL, CHANNEL)
        .with_homepage(format!("https://github.com/{OWNER}/{REPO}"))
}
