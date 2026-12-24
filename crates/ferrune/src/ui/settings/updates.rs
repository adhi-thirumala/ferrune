//! Updates in the settings dialog: their state in Help & About, and the preference for them.

use rune::{El, col, icon, row, text};
use rune_kit::Loader;

use super::{description, section, toggle};
use crate::{
    app::State,
    icons,
    theme::{Theme, font},
    ui::{
        update::{download, progress, release, restart},
        widgets::{Kind, button, button_disabled},
    },
    update::Status,
};

/// The Updates section of Help & About.
pub(super) fn about(s: &State, t: &Theme) -> El {
    let (status, in_call) = (&s.updates.status, s.calls.call.is_some());
    let section = section(t, "Updates");
    let glyph = |glyph, color| icon(glyph, 20.0).color(color);
    let loader = || Loader::new().size(20.0).color(t.icon_secondary).build(&t.kit());
    let (lead, line) = match status {
        Status::Off => return section.child(description(t, "This copy of Ferrune doesn't look for updates.")),
        Status::Idle if s.updates.automatic => {
            (glyph(&icons::INFO, t.icon_secondary), "Ferrune looks for a new version when it starts and every hour.".into())
        }
        Status::Idle => (glyph(&icons::INFO, t.icon_secondary), "Automatic checks are turned off in Preferences.".into()),
        Status::Checking => (loader(), "Checking for updates…".into()),
        Status::UpToDate => (glyph(&icons::CHECK_CIRCLE_SOLID, t.icon_success), "Ferrune is up to date.".into()),
        Status::Available { version, installs: true } => (glyph(&icons::DOWNLOAD, t.icon_accent), format!("Ferrune {version} is available.")),
        Status::Available { version, installs: false } => {
            (glyph(&icons::DOWNLOAD, t.icon_accent), format!("Ferrune {version} is available. Download it from the release page to update."))
        }
        Status::Downloading { version, fraction: Some(done) } => {
            (glyph(&icons::DOWNLOAD, t.icon_secondary), format!("Downloading Ferrune {version}: {:.0}%", done * 100.0))
        }
        Status::Downloading { version, fraction: None } => (glyph(&icons::DOWNLOAD, t.icon_secondary), format!("Downloading Ferrune {version}…")),
        Status::Preparing { version } => (glyph(&icons::DOWNLOAD, t.icon_secondary), format!("Verifying and unpacking Ferrune {version}…")),
        Status::Ready { version } if in_call => {
            (glyph(&icons::DOWNLOAD, t.icon_accent), format!("Ferrune {version} is ready to install. You can restart once your call has ended."))
        }
        Status::Ready { version } => (glyph(&icons::DOWNLOAD, t.icon_accent), format!("Ferrune {version} is ready to install.")),
        Status::Restarting { version } => (loader(), format!("Restarting into Ferrune {version}…")),
        Status::Installed { version } => {
            (glyph(&icons::CHECK_CIRCLE_SOLID, t.icon_success), format!("Ferrune {version} is installed. Quit and reopen Ferrune to use it."))
        }
        Status::Failed { version: Some(version), error } => {
            (glyph(&icons::ERROR_SOLID, t.icon_critical), format!("Couldn't update to Ferrune {version}: {error}"))
        }
        Status::Failed { version: None, error } => (glyph(&icons::ERROR_SOLID, t.icon_critical), format!("Couldn't check for updates: {error}")),
    };
    let failed = matches!(status, Status::Failed { .. });
    let ink = if failed { t.text_critical } else { t.text_primary };
    let status_line = row()
        .key("update-status")
        .role(if failed { "alert" } else { "status" })
        .label(line.as_str())
        .gap(8.0)
        .child(lead)
        .child(text(line).font(font::BODY_MD).color(ink).wrap().grow(1.0).shrink());
    let check = |label| button(t, "update-check", label, Kind::Secondary, false).on_press(|s: &mut State| s.updates.check());
    let notes = |version| release(t, "update-release", "What's new", Kind::Secondary, version);
    let actions: Vec<El> = match status {
        Status::Off | Status::Checking | Status::Restarting { .. } => Vec::new(),
        Status::Idle | Status::UpToDate => vec![check("Check for updates")],
        Status::Available { version, installs: true } => vec![download(t, "update-get", "Update now"), notes(version)],
        Status::Available { version, installs: false } => vec![release(t, "update-get", "Open release page", Kind::Primary, version)],
        Status::Downloading { version, .. } | Status::Preparing { version } | Status::Installed { version } => vec![notes(version)],
        Status::Ready { version } if in_call => vec![button_disabled(t, "update-restart", "Restart to update", false), notes(version)],
        Status::Ready { version } => vec![restart(t, "update-restart"), notes(version)],
        Status::Failed { version: Some(_), .. } => vec![download(t, "update-get", "Try again")],
        Status::Failed { version: None, .. } => vec![check("Try again")],
    };
    let mut section = section.child(status_line);
    if let Some(bar) = progress(t, status) {
        section = section.child(bar);
    }
    if !actions.is_empty() {
        section = section.child(row().gap(8.0).children(actions));
    }
    section
}

/// The Updates section of Preferences.
pub(super) fn preferences(s: &State, t: &Theme) -> El {
    let on = s.updates.status != Status::Off;
    let help = if on { "Ferrune tells you when there is a new version. You choose whether to install it." } else { "Not available for this copy of Ferrune." };
    col().child(section(t, "Updates").child(toggle(
        t,
        "settings-auto-update",
        "Check for updates automatically",
        Some(help),
        on && s.updates.automatic,
        on,
        |s, on, _| s.updates.set_automatic(on),
    )))
}
