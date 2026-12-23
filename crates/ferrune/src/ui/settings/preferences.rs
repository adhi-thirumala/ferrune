//! Preferences: how Ferrune runs on this computer.

use rune::{El, LoginItemStatus, Tx, col};
use rune_kit::Checkbox;

use super::{description, section, toggle};
use crate::{app::State, theme::Theme, ui::composer};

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
    col().child(startup).child(composer_section(s, t)).child(spelling(s, t))
}

fn composer_section(s: &State, t: &Theme) -> El {
    let prefs = &s.desktop.prefs;
    section(t, "Composer")
        .child(toggle(
            t,
            "settings-rich-text",
            "Write messages in the rich text editor",
            Some("Shows formatting as you type instead of Markdown."),
            prefs.rich_text,
            true,
            composer::set_rich,
        ))
        .child(toggle(t, "settings-format-bar", "Show the formatting toolbar", None, prefs.format_bar, true, |s, on, tx| {
            s.desktop.update(|p| p.format_bar = on, tx)
        }))
}

fn spelling(s: &State, t: &Theme) -> El {
    let desktop = &s.desktop;
    let on = desktop.prefs.spellcheck;
    let section = section(t, "Spell check").child(toggle(
        t,
        "settings-spellcheck",
        "Check spelling while typing",
        Some("Right-click a marked word for suggestions."),
        on,
        true,
        |s, on, tx| s.desktop.update(|p| p.spellcheck = on, tx),
    ));
    if desktop.dictionaries.is_empty() {
        let note = if cfg!(target_os = "linux") {
            "No dictionaries are installed. Install Hunspell dictionaries for your languages with your system's package manager."
        } else {
            "The system chooses the language of what you type."
        };
        return section.child(description(t, note));
    }
    let checking = rune::spell::languages();
    section.child(description(t, "Languages")).children(desktop.dictionaries.iter().map(|tag| {
        let chosen = checking.contains(tag);
        // The last one stays: the switch above is how to stop checking.
        let enabled = on && !(chosen && checking.len() == 1);
        let tag = tag.clone();
        language(t, &tag.clone(), chosen, enabled, move |s, on, tx| {
            let mut languages = rune::spell::languages();
            languages.retain(|known| *known != tag);
            if on {
                languages.push(tag.clone());
            }
            s.desktop.update(|p| p.spell_languages = languages, tx);
        })
    }))
}

fn language(t: &Theme, tag: &str, on: bool, enabled: bool, action: impl Fn(&mut State, bool, &mut Tx) + 'static) -> El {
    Checkbox::new(on)
        .label(rune::spell::language_name(tag))
        .disabled(!enabled)
        .on_toggle_tx(move |s: &mut State, tx: &mut Tx| action(s, !on, tx))
        .build(&t.kit())
        .key(format!("settings-spellcheck-{tag}"))
}
