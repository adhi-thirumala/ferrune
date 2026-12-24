//! New versions, outside the settings dialog: the toast that offers one, and the updater's news.

use rune::{El, Tx, row};
use rune_kit::{Toast, ToastRegion};

use crate::{
    app::State,
    icons,
    theme::Theme,
    ui::widgets::{Kind, button},
    update::{Status, release_url},
};

/// How long "later" lasts for a version, as in Element.
const DEFER_SECONDS: i64 = 24 * 60 * 60;

/// Picks up what the updater did; it wakes the app with this.
pub fn poll(s: &mut State, tx: &mut Tx) {
    let polled = s.updates.poll();
    if let Some(err) = polled.error {
        s.toast(format!("Couldn't install the update: {err}"), true);
    }
    if polled.quit {
        tx.quit();
    }
}

/// Opens the page with a release's notes and installers.
pub fn open_release(s: &mut State, version: &str, tx: &mut Tx) {
    let url = release_url(version);
    if let Err(err) = tx.open_url(&url) {
        s.toast(format!("Couldn't open your browser ({err:?}). Open this link: {url}"), true);
    }
}

/// Offers a new version until the person takes it or puts it off. Never during a call, which a
/// restart would drop. It stays, so it sits over the room list and leaves the composer free.
pub fn toast(s: &State, t: &Theme) -> Option<El> {
    let (version, ready) = match &s.updates.status {
        Status::Ready { version } => (version, true),
        Status::Available { version } => (version, false),
        _ => return None,
    };
    let deferred = s.desktop.prefs.deferred_update.as_ref();
    let later = deferred.is_some_and(|(put_off, until)| put_off == version && *until > jiff::Timestamp::now().as_second());
    if later || s.calls.call.is_some() {
        return None;
    }
    let (line, notes, kind) = if ready {
        (format!("Ferrune {version} is ready to install."), "What's new", Kind::Secondary)
    } else {
        (format!("Ferrune {version} is available."), "View release", Kind::Primary)
    };
    let mut actions = row().gap(8.0).pt(4.0);
    if ready {
        let restart = button(t, "update-toast-restart", "Restart to update", Kind::Primary, false);
        actions = actions.child(restart.on_press(|s: &mut State| s.updates.restart()));
    }
    let (release, defer) = (version.clone(), version.clone());
    let release = button(t, "update-toast-release", notes, kind, false).on_press(move |s: &mut State, tx: &mut Tx| open_release(s, &release, tx));
    let kit = t.kit();
    let toast = Toast::new("update-toast", "Update Ferrune")
        .icon(&kit, &icons::DOWNLOAD)
        .description(line)
        .width(340.0)
        .child(actions.child(release))
        .on_close(move |s: &mut State| s.desktop.defer_update(defer.clone(), jiff::Timestamp::now().as_second() + DEFER_SECONDS))
        .build(&kit);
    Some(ToastRegion::new().pin(Some(24.0), None, None, Some(24.0)).toast(toast).build(&kit))
}
