//! Where this computer is, from the OS: the XDG portal or GeoClue on Linux, CoreLocation on
//! macOS, Windows.Devices.Geolocation on Windows. The OS asks the person for permission the first
//! time; until [`Locator::start`] nothing is asked for or measured.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use ferrune_core::geo::Place;
use ferrune_l10n::msg;
use robius_location::{Access, Accuracy, Error, Handler, Location, Manager};
use rune::AppHandle;

use crate::{app::State, ui::location};

pub use imp::Locator;

/// Hands positions and errors to the UI thread.
struct Report {
    app: AppHandle<State>,
    /// The updates broke off and need starting again.
    lost: Arc<AtomicBool>,
}

impl Handler for Report {
    fn handle(&self, location: Location<'_>) {
        let Ok(at) = location.coordinates() else { return };
        if let Some(place) = Place::new(at.latitude, at.longitude) {
            self.lost.store(false, Ordering::Relaxed);
            self.app.update(move |s: &mut State, _| location::located(s, place));
        }
    }

    fn error(&self, error: Error) {
        report(&self.app, error);
        self.lost.store(true, Ordering::Relaxed);
    }
}

fn report(app: &AppHandle<State>, error: Error) {
    let (message, fatal) = match error {
        Error::AuthorizationDenied => {
            (msg!("Ferrune isn't allowed to use this computer's location. You can allow it in the system's privacy settings."), true)
        }
        Error::PermanentlyUnavailable => (msg!("This computer can't tell where it is."), true),
        _ => (msg!("This computer's location isn't known right now. Try again in a moment."), false),
    };
    tracing::warn!("no location: {error:?}");
    app.update(move |s: &mut State, _| location::not_located(s, message.tr(), fatal));
}

fn begin(manager: &mut Manager) -> Result<(), Error> {
    manager.request_authorization(Access::Foreground, Accuracy::Precise)?;
    manager.start_updates()
}

/// Everywhere but macOS the service's calls wait for D-Bus, or for the person to answer the
/// system's question, so they run on a thread of their own. Dropping the locator ends it.
#[cfg(not(target_os = "macos"))]
mod imp {
    use std::{
        sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
        time::Duration,
    };

    use super::*;

    /// How long lost updates rest before they are started again.
    const RETRY: Duration = Duration::from_secs(30);

    pub struct Locator(Sender<bool>);

    impl Locator {
        /// Looks for a location service and reports through [`location::available`].
        pub fn new(app: AppHandle<State>) -> Self {
            let (wanted, requests) = mpsc::channel();
            let spawned = std::thread::Builder::new().name("ferrune-locator".into()).spawn(move || run(&app, &requests));
            if let Err(err) = spawned {
                tracing::warn!("couldn't look for a location service: {err}");
            }
            Self(wanted)
        }

        pub fn start(&mut self) {
            self.0.send(true).ok();
        }

        pub fn stop(&mut self) {
            self.0.send(false).ok();
        }
    }

    fn run(app: &AppHandle<State>, requests: &Receiver<bool>) {
        let lost = Arc::new(AtomicBool::new(false));
        let mut manager = match Manager::new(Report { app: app.clone(), lost: lost.clone() }) {
            Ok(manager) => manager,
            Err(err) => return tracing::info!("no location service: {err:?}"),
        };
        app.update(|s: &mut State, _| location::available(s));
        let mut wanted = false;
        loop {
            match requests.recv_timeout(RETRY) {
                Ok(want) => wanted = want,
                Err(RecvTimeoutError::Timeout) if wanted && lost.load(Ordering::Relaxed) => {}
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            }
            lost.store(false, Ordering::Relaxed);
            let done = if wanted { begin(&mut manager) } else { manager.stop_updates() };
            if let Err(err) = done {
                lost.store(true, Ordering::Relaxed);
                if wanted {
                    report(app, err);
                }
            }
        }
    }
}

/// CoreLocation answers at once, but only on the main thread, where the UI runs.
#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    pub struct Locator {
        app: AppHandle<State>,
        manager: Option<Manager>,
    }

    impl Locator {
        /// Looks for a location service and reports through [`location::available`].
        pub fn new(app: AppHandle<State>) -> Self {
            let manager = match Manager::new(Report { app: app.clone(), lost: Arc::default() }) {
                Ok(manager) => {
                    app.update(|s: &mut State, _| location::available(s));
                    Some(manager)
                }
                Err(err) => {
                    tracing::info!("no location service: {err:?}");
                    None
                }
            };
            Self { app, manager }
        }

        pub fn start(&mut self) {
            if let Some(Err(err)) = self.manager.as_mut().map(begin) {
                report(&self.app, err);
            }
        }

        pub fn stop(&mut self) {
            if let Some(Err(err)) = self.manager.as_mut().map(Manager::stop_updates) {
                tracing::warn!("couldn't stop location updates: {err:?}");
            }
        }
    }
}
