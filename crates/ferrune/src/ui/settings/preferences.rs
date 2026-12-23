//! Preferences: how Ferrune runs on this computer.

use rune::{El, LoginItemStatus, col};

use super::{section, toggle};
use crate::{app::State, theme::Theme};

pub(super) fn view(s: &State, t: &Theme) -> El {
    let desktop = &s.desktop;
    let (login_on, login_help) = match desktop.login_item {
        None => (false, "Checking with the system…"),
        Some(LoginItemStatus::Enabled) => (true, "Ferrune opens when you sign in to this computer."),
        Some(LoginItemStatus::Disabled) => (false, "Ferrune opens when you sign in to this computer."),
        Some(LoginItemStatus::RequiresApproval) => (true, "Waiting for your approval in the system's login items settings."),
        Some(LoginItemStatus::NotFound) => (false, "Install Ferrune as an app to open it at sign-in."),
        Some(LoginItemStatus::Unsupported) => (false, "Not available on this system."),
    };
    let login_supported = matches!(
        desktop.login_item,
        Some(LoginItemStatus::Enabled | LoginItemStatus::Disabled | LoginItemStatus::RequiresApproval)
    );
    let tray = desktop.has_tray();
    let startup = section(t, "Desktop")
        .child(toggle(t, "settings-launch-at-login", "Start automatically after signing in to the computer", Some(login_help), login_on, login_supported, |s, on, _| {
            s.desktop.set_launch_at_login(on)
        }))
        .child(toggle(
            t,
            "settings-close-to-tray",
            "Keep running in the system tray when the window is closed",
            Some(if tray { "Use the tray icon to show Ferrune again or quit." } else { "No system tray is available." }),
            desktop.prefs.close_to_tray && tray,
            tray,
            |s, on, tx| s.desktop.update(|p| p.close_to_tray = on, tx),
        ));
    let privacy = section(t, "Maps").child(toggle(
        t,
        "settings-maps",
        "Show maps of shared locations",
        Some("Maps come from your homeserver's map server or OpenStreetMap, which can see which places you look at."),
        desktop.prefs.maps,
        true,
        |s, on, tx| s.desktop.update(|p| p.maps = on, tx),
    ));
    col().child(startup).child(privacy)
}
