//! Ferrune: a Matrix client modelled on Element, built with Rune and matrix-rust-sdk.
//!
//! Threads: Rune owns the UI thread; `ferrune-core` runs the SDK on its own Tokio workers and
//! reaches the UI only through `AppHandle::update`, so network, crypto and storage work never
//! stalls a frame.

#![forbid(unsafe_code)]

mod app;
mod desktop;
mod icons;
mod locator;
mod media;
mod probe;
mod secrets;
mod sounds;
mod theme;
mod ui;
#[cfg(any(windows, target_os = "macos", test))]
mod update;

use std::sync::Arc;

use ferrune_core::{Command, Config, Engine, Event};
use ferrune_l10n::Language;
use rune::{App, AppSpec, Tx, WindowHandle, dirs::AppDirs, prefs::Prefs};

use crate::{
    app::State,
    desktop::Desktop,
    ui::player::{self, Clip},
};

const APP_ID: &str = "im.ferrune.Ferrune";

fn main() {
    #[cfg(any(windows, target_os = "macos"))]
    update::startup();
    let headless = rune::is_headless();
    rune::set_app_id(APP_ID);
    // The icon build.rs embeds in the executable.
    #[cfg(windows)]
    rune::set_app_icon_resource(1);
    if !headless {
        desktop::register();
        if !rune::single_instance(APP_ID) {
            return;
        }
    }
    let dirs = AppDirs::new(APP_ID).expect("a home folder to keep Ferrune's data in");
    let _log_guard = init_logging(&dirs, headless);

    let spec = AppSpec::<State> {
        min_size: Some((720.0, 480.0)),
        on_key: Some(ui::on_key),
        poll: Some(ui::poll),
        setup: Some(State::setup),
        scenes: ui::scenes::SCENES,
        ..AppSpec::new("Ferrune", (1280.0, 820.0), snapshot, ui::view)
    };
    let mut app = App::new(spec).on_popup_menu(|s: &mut State, menu, _: &mut Tx| s.popup_menu = Some(menu));
    if headless {
        app.run();
        return;
    }

    let handle = app.handle();
    let mut desktop = Desktop::new(Prefs::open(APP_ID), dirs.logs().to_owned());
    desktop.system_language = Language::preferred(rune::system_languages());
    desktop.apply_language();
    desktop.attach(handle.clone());
    app = app
        .keep_running()
        .color_scheme(desktop.prefs.theme.scheme())
        .on_focus(desktop::on_focus)
        .on_window_pointer(desktop.watch_pointer())
        .on_close(desktop::on_close)
        .on_quit(desktop::on_quit)
        .on_placement(desktop::on_placement)
        .on_open_url(desktop::on_open_url);
    if let Some(placement) = desktop.placement() {
        app = app.window_placement(placement);
    }
    let window_handle = handle.clone();
    app = app.on_window(move |window: &WindowHandle| {
        let window = window.clone();
        window_handle.update(move |s: &mut State, _: &mut Tx| desktop::on_window(s, window));
    });
    let sink = {
        let handle = handle.clone();
        Arc::new(move |event| match event {
            // May copy a large file, so not on the UI thread.
            Event::Playback { key, bytes } => {
                let clip = bytes.and_then(Clip::new);
                handle.update(move |s: &mut State, _: &mut Tx| player::loaded(s, &key, clip));
            }
            event => handle.update(move |s: &mut State, tx| s.apply(event, tx)),
        })
    };
    let config = Config {
        data_dir: dirs.data().to_owned(),
        cache_dir: dirs.cache().to_owned(),
        device_name: device_name(),
        client_name: "Ferrune".into(),
        client_uri: "https://github.com/adhi-thirumala/ferrune".into(),
        secrets: Arc::new(secrets::OsSecrets::new(APP_ID)),
        probe: Arc::new(probe::PlatformProbe),
    };
    let engine = match Engine::spawn(config, sink) {
        Ok(engine) => engine,
        Err(err) => {
            tracing::error!("couldn't start the Matrix engine: {err}");
            return;
        }
    };
    app = app.init(move || State::new(Some(engine), desktop)).on_ready(move |_| {
        handle.update(|s: &mut State, tx: &mut Tx| {
            s.desktop.apply_fonts(tx);
            s.send(Command::Restore);
        });
        #[cfg(any(windows, target_os = "macos"))]
        {
            let (app, dirs) = (handle.clone(), dirs.clone());
            handle.update(move |s: &mut State, _| update::start(s, app, &dirs));
        }
    });
    app.run();
}

/// What a headless run starts from: English, whatever the system speaks, or the language whose tag
/// is in `FERRUNE_LANG`.
fn snapshot() -> State {
    let mut desktop = Desktop::new(Prefs::memory(), "logs".into());
    desktop.prefs.language = std::env::var("FERRUNE_LANG").ok().and_then(|tag| Language::from_tag(&tag));
    desktop.apply_language();
    State::new(None, desktop)
}

fn device_name() -> String {
    let os = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    };
    format!("Ferrune ({os})")
}

/// Logs to `<state>/logs/ferrune.log` (XDG state dir on Linux), `RUST_LOG` to filter.
fn init_logging(dirs: &AppDirs, headless: bool) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    use tracing_subscriber::{EnvFilter, fmt};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn,ferrune=info,ferrune_core=info"));
    if headless {
        fmt().with_env_filter(filter).with_writer(std::io::stderr).init();
        return None;
    }
    // The appender prunes old logs by listing the folder before it first creates it.
    let appender = std::fs::create_dir_all(dirs.logs())
        .map_err(|err| err.to_string())
        .and_then(|()| {
            tracing_appender::rolling::Builder::new()
                .rotation(tracing_appender::rolling::Rotation::DAILY)
                .max_log_files(7)
                .filename_prefix("ferrune")
                .filename_suffix("log")
                .build(dirs.logs())
                .map_err(|err| err.to_string())
        });
    let appender = match appender {
        Ok(appender) => appender,
        Err(err) => {
            eprintln!("ferrune: logging to {} is off: {err}", dirs.logs().display());
            return None;
        }
    };
    let (writer, guard) = tracing_appender::non_blocking(appender);
    fmt().with_env_filter(filter).with_ansi(false).with_writer(writer).init();
    Some(guard)
}
