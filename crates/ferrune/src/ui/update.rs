//! The popup that offers a new version, and the updater's news.

use ferrune_l10n::tr;
use rune::{El, Tx, row};
use rune_kit::{Progress, Toast, ToastRegion};
use rune_update::service::QuitDecision;

use crate::{
    app::State,
    icons,
    theme::Theme,
    ui::widgets::{Kind, button},
    update::{Status, release_url},
};

/// Picks up what the updater did; it wakes the app with this.
pub fn poll(s: &mut State, tx: &mut Tx) {
    let polled = s.updates.poll();
    if let Some(err) = polled.error {
        s.toast(tr!("Couldn't install the update: {err}", err), true);
    }
    if polled.quit {
        tx.quit();
    }
}

/// Asked right before restarting: a call may have started since the person chose to.
pub fn may_restart(s: &State) -> QuitDecision {
    if s.calls.call.is_some() { QuitDecision::Cancelled } else { QuitDecision::Approved }
}

/// Opens the page with a release's notes and installers.
pub fn open_release(s: &mut State, version: &str, tx: &mut Tx) {
    let url = release_url(version);
    if let Err(err) = tx.open_url(&url) {
        s.toast(tr!("Couldn't open your browser ({error}). Open this link: {url}", error = format_args!("{err:?}"), url), true);
    }
}

/// Offers a new version in the window's top right corner, under the room header's buttons and
/// under any dialog. It takes no focus, and makes way for calls, which a restart would drop.
pub fn popup(s: &State, t: &Theme) -> Option<El> {
    if s.calls.call.is_some() || !s.calls.rings.is_empty() {
        return None;
    }
    let (status, version) = s.updates.prompt()?;
    let (title, line) = match status {
        Status::Available { installs: true, .. } => (tr!("Update available"), tr!("Ferrune {version} is available.", version)),
        Status::Available { installs: false, .. } => {
            (tr!("Update available"), tr!("Ferrune {version} is available. Download it from the release page.", version))
        }
        Status::Ready { .. } => (tr!("Update ready"), tr!("Restart Ferrune when it suits you to finish updating to {version}.", version)),
        Status::Failed { error, .. } => (tr!("Update failed"), tr!("Couldn't update to Ferrune {version}: {error}", version, error)),
        _ => (tr!("Updating Ferrune"), tr!("Downloading Ferrune {version}. You can keep using Ferrune.", version)),
    };
    let mut actions = row().gap(8.0).pt(4.0);
    actions = match status {
        Status::Available { installs: true, .. } => actions.child(download(t, "update-popup-get", tr!("Update now"))),
        Status::Available { installs: false, .. } => actions.child(release(t, "update-popup-get", tr!("Open release page"), Kind::Primary, version)),
        Status::Ready { .. } => actions.child(restart(t, "update-popup-restart")),
        Status::Failed { .. } => actions.child(download(t, "update-popup-get", tr!("Try again"))),
        _ => actions,
    };
    if let Status::Available { installs: true, .. } | Status::Ready { .. } = status {
        actions = actions.child(release(t, "update-popup-notes", tr!("What's new"), Kind::Secondary, version));
    }
    let kit = t.kit();
    let dismissed = version.to_owned();
    let toast = Toast::new("update-popup", title)
        .icon(&kit, if let Status::Failed { .. } = status { &icons::ERROR } else { &icons::DOWNLOAD })
        .description(line)
        .width(320.0)
        .child(progress(t, status).unwrap_or(actions))
        .on_close(move |s: &mut State| s.updates.dismiss(dismissed.clone()))
        .build(&kit);
    Some(ToastRegion::new().pin(None, Some(76.0), Some(24.0), None).toast(toast).build(&kit))
}

pub fn download(t: &Theme, key: &str, label: &str) -> El {
    button(t, key, label, Kind::Primary, false).on_press(|s: &mut State| s.updates.download())
}

pub fn restart(t: &Theme, key: &str) -> El {
    button(t, key, tr!("Restart to update"), Kind::Primary, false).on_press(|s: &mut State| s.updates.restart())
}

pub fn release(t: &Theme, key: &str, label: &str, kind: Kind, version: &str) -> El {
    let version = version.to_owned();
    button(t, key, label, kind, false).on_press(move |s: &mut State, tx: &mut Tx| open_release(s, &version, tx))
}

/// The bar for a version being downloaded and unpacked.
pub fn progress(t: &Theme, status: &Status) -> Option<El> {
    let fraction = match status {
        Status::Downloading { fraction, .. } => *fraction,
        Status::Preparing { .. } => None,
        _ => return None,
    };
    let bar = Progress::new(fraction).height(4.0).color(t.bg_accent).track_color(t.bg_subtle_primary);
    Some(bar.build(&t.kit()).label(tr!("Update progress")))
}
