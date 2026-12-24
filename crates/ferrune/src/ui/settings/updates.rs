//! Updates in the settings dialog: their state in Help & About, and the preferences for them.

use rune::{El, Tx, col, icon, row, text};
use rune_kit::{Loader, Progress};

use super::{description, section, toggle};
use crate::{
    app::State,
    icons,
    theme::{Theme, font},
    ui::{
        update::open_release,
        widgets::{Kind, button, button_disabled},
    },
    update::Status,
};

/// The Updates section of Help & About.
pub(super) fn about(s: &State, t: &Theme) -> El {
    let status = &s.updates.status;
    let glyph = |glyph, color| icon(glyph, 20.0).color(color);
    let (lead, line) = match status {
        Status::Off => {
            return section(t, "Updates").child(description(t, "This copy of Ferrune doesn't look for updates. Update it the way you installed it."));
        }
        Status::Idle if s.desktop.prefs.auto_update => {
            (glyph(&icons::INFO, t.icon_secondary), "Ferrune looks for a new version when it starts and every hour.".into())
        }
        Status::Idle => (glyph(&icons::INFO, t.icon_secondary), "Automatic checks are turned off in Preferences.".into()),
        Status::Checking => (loader(t), "Checking for updates…".into()),
        Status::UpToDate => (glyph(&icons::CHECK_CIRCLE_SOLID, t.icon_success), "Ferrune is up to date.".into()),
        Status::Downloading { version, fraction: Some(done) } => {
            (glyph(&icons::DOWNLOAD, t.icon_secondary), format!("Downloading Ferrune {version}: {:.0}%", done * 100.0))
        }
        Status::Downloading { version, fraction: None } => (glyph(&icons::DOWNLOAD, t.icon_secondary), format!("Downloading Ferrune {version}…")),
        Status::Preparing { version } => (glyph(&icons::DOWNLOAD, t.icon_secondary), format!("Verifying and unpacking Ferrune {version}…")),
        Status::Ready { version } if s.calls.call.is_some() => {
            (glyph(&icons::DOWNLOAD, t.icon_accent), format!("Ferrune {version} is ready to install. You can restart once your call has ended."))
        }
        Status::Ready { version } => (glyph(&icons::DOWNLOAD, t.icon_accent), format!("Ferrune {version} is ready to install.")),
        Status::Available { version } => {
            (glyph(&icons::DOWNLOAD, t.icon_accent), format!("Ferrune {version} is available. Download it from the release page to update."))
        }
        Status::Restarting { version } => (loader(t), format!("Restarting into Ferrune {version}…")),
        Status::Installed { version } => {
            (glyph(&icons::CHECK_CIRCLE_SOLID, t.icon_success), format!("Ferrune {version} is installed. Quit and reopen Ferrune to use it."))
        }
        Status::Failed(err) => (glyph(&icons::ERROR_SOLID, t.icon_critical), format!("Couldn't update Ferrune: {err}")),
    };
    let failed = matches!(status, Status::Failed(_));
    let mut section = section(t, "Updates").child(
        row()
            .key("update-status")
            .role(if failed { "alert" } else { "status" })
            .label(line.as_str())
            .gap(8.0)
            .child(lead)
            .child(
                text(line)
                    .font(font::BODY_MD)
                    .color(if failed { t.text_critical } else { t.text_primary })
                    .wrap()
                    .grow(1.0)
                    .shrink(),
            ),
    );
    if let Status::Downloading { fraction, .. } = status {
        section = section.child(bar(t, *fraction));
    } else if let Status::Preparing { .. } = status {
        section = section.child(bar(t, None));
    }
    let mut actions = row().gap(8.0);
    match status {
        Status::Checking | Status::Downloading { .. } | Status::Preparing { .. } | Status::Restarting { .. } | Status::Installed { .. } => {}
        Status::Ready { .. } if s.calls.call.is_some() => {
            actions = actions.child(button_disabled(t, "update-restart", "Restart to update", false));
        }
        Status::Ready { .. } => {
            actions = actions.child(button(t, "update-restart", "Restart to update", Kind::Primary, false).on_press(|s: &mut State| s.updates.restart()));
        }
        _ => {
            let label = if failed { "Try again" } else { "Check for updates" };
            actions = actions.child(button(t, "update-check", label, Kind::Secondary, false).on_press(|s: &mut State| s.updates.check()));
        }
    }
    let notes = match status {
        Status::Available { version } => Some(("View release", Kind::Primary, version)),
        Status::Downloading { version, .. } | Status::Preparing { version } | Status::Ready { version } | Status::Installed { version } => {
            Some(("What's new", Kind::Secondary, version))
        }
        _ => None,
    };
    if let Some((label, kind, version)) = notes {
        let version = version.clone();
        let release = button(t, "update-release", label, kind, false)
            .child(icon(&icons::ARROW_UP_RIGHT, 16.0).color(if kind == Kind::Primary { t.icon_on_solid } else { t.icon_secondary }).ml(4.0))
            .on_press(move |s: &mut State, tx: &mut Tx| open_release(s, &version, tx));
        actions = actions.child(release);
    }
    section.child(actions)
}

fn loader(t: &Theme) -> El {
    Loader::new().size(20.0).color(t.icon_secondary).build(&t.kit())
}

fn bar(t: &Theme, fraction: Option<f32>) -> El {
    Progress::new(fraction).height(4.0).color(t.bg_accent).track_color(t.bg_subtle_primary).build(&t.kit()).label("Update progress")
}

/// The Updates section of Preferences.
pub(super) fn preferences(s: &State, t: &Theme) -> El {
    let prefs = &s.desktop.prefs;
    let (on, installs) = (s.updates.status != Status::Off, s.updates.installs);
    let help = match (on, installs) {
        (false, _) => "Not available for this copy of Ferrune.",
        (true, true) => "Ferrune downloads new versions in the background and asks before it restarts.",
        (true, false) => "Ferrune tells you when there is a new version to download.",
    };
    let mut updates = section(t, "Updates").child(toggle(
        t,
        "settings-auto-update",
        "Check for updates automatically",
        Some(help),
        on && prefs.auto_update,
        on,
        |s, on, tx| {
            s.desktop.update(|p| p.auto_update = on, tx);
            s.updates.set_automatic(on);
        },
    ));
    if installs {
        updates = updates.child(toggle(
            t,
            "settings-update-on-quit",
            "Install downloaded updates when Ferrune quits",
            None,
            prefs.update_on_quit,
            true,
            |s, on, tx| {
                s.desktop.update(|p| p.update_on_quit = on, tx);
                s.updates.set_on_quit(on);
            },
        ));
    }
    col().child(updates)
}
