//! Preferences: how Ferrune runs on this computer.

use ferrune_core::Command;
use ferrune_l10n::{Language, Msg, msg, tr};
use rune::{El, LoginItemStatus, Tx, col};
use rune_kit::{Checkbox, ControlSize, Select, SelectAppearance, SelectOption};

use super::{SettingsView, description, section, toggle, view_mut};
use crate::{app::State, desktop::SYSTEM_LANGUAGE, theme::Theme, ui::composer};

pub(super) fn view(s: &State, view: &SettingsView, t: &Theme, pickers: &mut Vec<El>) -> El {
    let desktop = &s.desktop;
    let (login_on, login_help) = match desktop.login_item {
        None => (false, tr!("Checking with the system…")),
        Some(LoginItemStatus::Enabled) => (true, tr!("Ferrune opens when you sign in to this computer.")),
        Some(LoginItemStatus::Disabled) => (false, tr!("Ferrune opens when you sign in to this computer.")),
        Some(LoginItemStatus::RequiresApproval) => (true, tr!("Waiting for your approval in the system's login items settings.")),
        Some(LoginItemStatus::NotFound) => (false, tr!("Install Ferrune as an app to open it at sign-in.")),
        Some(LoginItemStatus::Unsupported) => (false, tr!("Not available on this system.")),
    };
    let login_supported = matches!(
        desktop.login_item,
        Some(LoginItemStatus::Enabled | LoginItemStatus::Disabled | LoginItemStatus::RequiresApproval)
    );
    let tray = desktop.has_tray();
    let startup = section(t, tr!("Desktop"))
        .child(toggle(t, "settings-launch-at-login", tr!("Start automatically after signing in to the computer"), Some(login_help), login_on, login_supported, |s, on, _| {
            s.desktop.set_launch_at_login(on)
        }))
        .child(toggle(
            t,
            "settings-close-to-tray",
            tr!("Keep running in the system tray when the window is closed"),
            Some(if tray { tr!("Use the tray icon to show Ferrune again or quit.") } else { tr!("No system tray is available.") }),
            desktop.prefs.close_to_tray && tray,
            tray,
            |s, on, tx| s.desktop.update(|p| p.close_to_tray = on, tx),
        ));
    let maps = section(t, tr!("Maps")).child(toggle(
        t,
        "settings-maps",
        tr!("Show maps of shared locations"),
        Some(tr!("Maps come from your homeserver's map server or OpenStreetMap, which can see which places you look at.")),
        desktop.prefs.maps,
        true,
        |s, on, tx| s.desktop.update(|p| p.maps = on, tx),
    ));
    let timeline = section(t, tr!("Timeline")).child(toggle(
        t,
        "settings-url-previews",
        tr!("Enable inline URL previews by default"),
        Some(tr!("Show a preview under messages with links in rooms that aren't encrypted. Encrypted rooms are off by default because your homeserver learns every link it previews.")),
        desktop.prefs.url_previews,
        true,
        |s, on, tx| s.desktop.update(|p| p.url_previews = on, tx),
    ));
    col().child(language_section(s, view, t, pickers)).child(startup).child(composer_section(s, t)).child(spelling(s, t)).child(timeline).child(maps)
}

fn language_section(s: &State, view: &SettingsView, t: &Theme, pickers: &mut Vec<El>) -> El {
    // Every language goes by its own name, so people find theirs whatever the interface speaks.
    let languages = Language::ALL.map(|language| SelectOption::new(language.tag(), language.name()));
    let options = std::iter::once(SelectOption::new(SYSTEM_LANGUAGE, tr!("System default"))).chain(languages);
    let picker = Select::options("settings-language", options)
        .label(tr!("Language"))
        .appearance(SelectAppearance::Field)
        .control_size(ControlSize::ExtraLarge)
        .match_trigger_width()
        .max_height(320.0)
        .current(Some(s.desktop.prefs.language.map_or(SYSTEM_LANGUAGE, Language::tag)))
        .open(view.language_open)
        .on_toggle(|s: &mut State| open_languages(s, true))
        .on_close(|s: &mut State| open_languages(s, false))
        .on_choose(|s: &mut State, tag, tx| {
            open_languages(s, false);
            s.desktop.update(|p| p.language = Language::from_tag(tag), tx);
            s.send(Command::LanguageChanged);
        })
        .build(&t.kit(), pickers)
        .radius(8.0)
        .border(1.0, t.border_interactive_primary);
    section(t, tr!("Language")).child(col().pb(8.0).child(picker))
}

fn open_languages(s: &mut State, open: bool) {
    if let Some(view) = view_mut(s) {
        view.language_open = open;
    }
}

fn composer_section(s: &State, t: &Theme) -> El {
    let prefs = &s.desktop.prefs;
    section(t, tr!("Composer"))
        .child(toggle(
            t,
            "settings-rich-text",
            tr!("Write messages in the rich text editor"),
            Some(tr!("Shows formatting as you type instead of Markdown.")),
            prefs.rich_text,
            true,
            composer::set_rich,
        ))
        .child(toggle(t, "settings-format-bar", tr!("Show the formatting toolbar"), None, prefs.format_bar, true, |s, on, tx| {
            s.desktop.update(|p| p.format_bar = on, tx)
        }))
}

fn spelling(s: &State, t: &Theme) -> El {
    let desktop = &s.desktop;
    let on = desktop.prefs.spellcheck;
    let section = section(t, tr!("Spell check")).child(toggle(
        t,
        "settings-spellcheck",
        tr!("Check spelling while typing"),
        Some(tr!("Right-click a marked word for suggestions.")),
        on,
        true,
        |s, on, tx| s.desktop.update(|p| p.spellcheck = on, tx),
    ));
    if desktop.dictionaries.is_empty() {
        let note = if cfg!(target_os = "linux") {
            tr!("No dictionaries are installed. Install Hunspell dictionaries for your languages with your system's package manager.")
        } else {
            tr!("The system chooses the language of what you type.")
        };
        return section.child(description(t, note));
    }
    let checking = rune::spell::languages();
    section.child(description(t, tr!("Languages"))).children(desktop.dictionaries.iter().map(|tag| {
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

/// Names for the dictionaries the system can't name in the interface's language.
const LANGUAGES: [(&str, Msg); 36] = [
    ("ar", msg!(ctx: "language", "Arabic")),
    ("bg", msg!(ctx: "language", "Bulgarian")),
    ("br", msg!(ctx: "language", "Breton")),
    ("ca", msg!(ctx: "language", "Catalan")),
    ("cs", msg!(ctx: "language", "Czech")),
    ("da", msg!(ctx: "language", "Danish")),
    ("de", msg!(ctx: "language", "German")),
    ("el", msg!(ctx: "language", "Greek")),
    ("en", msg!(ctx: "language", "English")),
    ("es", msg!(ctx: "language", "Spanish")),
    ("et", msg!(ctx: "language", "Estonian")),
    ("eu", msg!(ctx: "language", "Basque")),
    ("fa", msg!(ctx: "language", "Persian")),
    ("fr", msg!(ctx: "language", "French")),
    ("gl", msg!(ctx: "language", "Galician")),
    ("he", msg!(ctx: "language", "Hebrew")),
    ("hi", msg!(ctx: "language", "Hindi")),
    ("hr", msg!(ctx: "language", "Croatian")),
    ("hu", msg!(ctx: "language", "Hungarian")),
    ("id", msg!(ctx: "language", "Indonesian")),
    ("is", msg!(ctx: "language", "Icelandic")),
    ("it", msg!(ctx: "language", "Italian")),
    ("ko", msg!(ctx: "language", "Korean")),
    ("lt", msg!(ctx: "language", "Lithuanian")),
    ("lv", msg!(ctx: "language", "Latvian")),
    ("nl", msg!(ctx: "language", "Dutch")),
    ("pl", msg!(ctx: "language", "Polish")),
    ("pt", msg!(ctx: "language", "Portuguese")),
    ("ro", msg!(ctx: "language", "Romanian")),
    ("ru", msg!(ctx: "language", "Russian")),
    ("sk", msg!(ctx: "language", "Slovak")),
    ("sl", msg!(ctx: "language", "Slovenian")),
    ("sv", msg!(ctx: "language", "Swedish")),
    ("tr", msg!(ctx: "language", "Turkish")),
    ("uk", msg!(ctx: "language", "Ukrainian")),
    ("vi", msg!(ctx: "language", "Vietnamese")),
];

pub(crate) fn language_name(tag: &str) -> String {
    let name = rune::spell::language_name(tag);
    // The system's names are in English.
    if name != tag && ferrune_l10n::language() == Language::English {
        return name;
    }
    let (base, region) = tag.split_once('-').unwrap_or((tag, ""));
    match LANGUAGES.iter().find(|(known, _)| *known == base) {
        Some((_, name)) if region.is_empty() => name.tr().to_owned(),
        Some((_, name)) => tr!("{language} ({region})", language = name.tr(), region),
        None => name,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ferrune_core::vm::TimelineRow;
    use rune::{Env, Key, KeyEvent, Mods, Runtime, a11y::Action, prefs::Prefs};

    use super::*;
    use crate::{desktop::Desktop, ui};

    const DAY: i64 = 86_400_000;

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..600 {
            if !rt.frame(1.0 / 60.0) {
                return;
            }
        }
        panic!("the view never came to rest");
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        assert!(rt.accessibility_action(key, Action::Click, None), "{key} can be pressed");
        settle(rt);
    }

    fn shows(rt: &Runtime<State>, text: &str) -> bool {
        rt.elements().iter().any(|e| e.text.as_deref() == Some(text))
    }

    /// The settings of the `home` scene, whose room begins with a date divider of long ago.
    fn preferences() -> Runtime<State> {
        let mut state = State::new(None, Desktop::new(Prefs::memory(), "logs".into()));
        ui::scenes::home(&mut state);
        super::super::open(&mut state, super::super::Tab::Preferences);
        let room = state.room_mut().expect("home opens a room");
        room.items.push_back(Arc::new(TimelineRow::DateDivider { ts: 20_152 * DAY + DAY / 2 }));
        let mut rt = Runtime::new(state, ui::view, (1280.0, 820.0), Env { system_dark: false, scale: 1.0 });
        settle(&mut rt);
        rt
    }

    #[test]
    fn picking_a_language_changes_text_and_dates_at_once() {
        let _language = ferrune_l10n::isolate();
        let mut rt = preferences();
        assert!(shows(&rt, "Language") && shows(&rt, "Wednesday, 5 March 2025"));

        press(&mut rt, "settings-language-trigger");
        press(&mut rt, "settings-language-option-de");
        assert_eq!(rt.state.desktop.prefs.language, Some(Language::German));
        assert!(shows(&rt, "Sprache") && shows(&rt, "Mittwoch, 5. März 2025"));
        assert!(!shows(&rt, "Language") && !shows(&rt, "Wednesday, 5 March 2025"));

        // The system's language is English unless main says otherwise.
        press(&mut rt, "settings-language-trigger");
        press(&mut rt, "settings-language-option-system");
        assert_eq!(rt.state.desktop.prefs.language, None);
        assert!(shows(&rt, "Language") && shows(&rt, "Wednesday, 5 March 2025"));
    }

    #[test]
    fn escape_closes_the_picker_before_the_settings() {
        let _language = ferrune_l10n::isolate();
        let mut rt = preferences();
        press(&mut rt, "settings-language-trigger");
        let open = |rt: &Runtime<State>| rt.state.session().and_then(|s| s.settings.as_ref()).map(|view| view.language_open);
        assert_eq!(open(&rt), Some(true));
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        settle(&mut rt);
        assert_eq!(open(&rt), Some(false));
    }

    #[test]
    fn the_saved_language_is_the_one_restored() {
        let _language = ferrune_l10n::isolate();
        let mut store = Prefs::memory();
        for (saved, expected) in [("ja", Some(Language::Japanese)), ("system", None), ("tlh", None)] {
            store.set("interface.language", saved).expect("memory");
            let desktop = Desktop::new(std::mem::replace(&mut store, Prefs::memory()), "logs".into());
            assert_eq!(desktop.prefs.language, expected, "{saved}");
        }
    }
}
