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
    let maps = section(t, "Maps").child(toggle(
        t,
        "settings-maps",
        "Show maps of shared locations",
        Some("Maps come from your homeserver's map server or OpenStreetMap, which can see which places you look at."),
        desktop.prefs.maps,
        true,
        |s, on, tx| s.desktop.update(|p| p.maps = on, tx),
    ));
    let timeline = section(t, "Timeline").child(toggle(
        t,
        "settings-url-previews",
        "Enable inline URL previews by default",
        Some("Show a preview under messages with links in rooms that aren't encrypted. Encrypted rooms are off by default because your homeserver learns every link it previews."),
        desktop.prefs.url_previews,
        true,
        |s, on, tx| s.desktop.update(|p| p.url_previews = on, tx),
    ));
    col().child(startup).child(composer_section(s, t)).child(spelling(s, t)).child(timeline).child(maps)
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
        .label(language_name(tag))
        .disabled(!enabled)
        .on_toggle_tx(move |s: &mut State, tx: &mut Tx| action(s, !on, tx))
        .build(&t.kit())
        .key(format!("settings-spellcheck-{tag}"))
}

/// Hunspell dictionaries only come with their tags, which the system can't name on Linux.
const LANGUAGES: [(&str, &str); 36] = [
    ("ar", "Arabic"),
    ("bg", "Bulgarian"),
    ("br", "Breton"),
    ("ca", "Catalan"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("de", "German"),
    ("el", "Greek"),
    ("en", "English"),
    ("es", "Spanish"),
    ("et", "Estonian"),
    ("eu", "Basque"),
    ("fa", "Persian"),
    ("fr", "French"),
    ("gl", "Galician"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hr", "Croatian"),
    ("hu", "Hungarian"),
    ("id", "Indonesian"),
    ("is", "Icelandic"),
    ("it", "Italian"),
    ("ko", "Korean"),
    ("lt", "Lithuanian"),
    ("lv", "Latvian"),
    ("nl", "Dutch"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("sv", "Swedish"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("vi", "Vietnamese"),
];

fn language_name(tag: &str) -> String {
    let name = rune::spell::language_name(tag);
    if name != tag {
        return name;
    }
    let (base, region) = tag.split_once('-').unwrap_or((tag, ""));
    match LANGUAGES.iter().find(|(known, _)| *known == base) {
        Some((_, name)) if region.is_empty() => (*name).to_owned(),
        Some((_, name)) => format!("{name} ({region})"),
        None => name,
    }
}
