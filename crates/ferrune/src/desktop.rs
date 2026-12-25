//! Desktop integration: local preferences, OS notifications for new messages, the tray icon,
//! the taskbar or dock badge, launch at login, `matrix:` links and window placement.
//!
//! Preferences live in Rune's `Prefs` (a JSON file in the XDG config dir) and are written on
//! Rune's task threads; nothing here touches the disk, D-Bus or image decoding on the UI thread.

use std::{
    cell::Cell,
    ops::RangeInclusive,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrune_core::{Command, Notify};
use ferrune_l10n::{Language, tr, trn};
use rune::{
    AppHandle, ColorScheme, ImageLimits, Label, LoginItemStatus, PointerButton, PointerEvent, PressActivation, Taskbar, Tray, TrayEvent,
    TrayIcon, TrayItem, TraySpec, Tx, WindowHandle, WindowPlacement, WindowPointerEvent, WindowPointerKind, prefs::Prefs,
};
use rune_notify::{Click, Identity, Notification, NotificationImage};
use tracing::warn;

use crate::{
    APP_ID,
    app::State,
    ui::{navigate, settings},
};

/// Links the OS hands to Ferrune (`matrix:r/room:server`), and Windows notification clicks.
pub const URL_SCHEME: &str = "matrix";
const APP_NAME: &str = "Ferrune";
const TRAY_ICON: &[u8] = include_bytes!("../../../assets/app-icon/ferrune-64.png");

/// Element's font sizes, in points of message text; the whole interface scales with it.
pub const FONT_SIZES: RangeInclusive<u8> = 12..=24;
pub const DEFAULT_FONT_SIZE: u8 = 15;
/// How wide the room list can be dragged, in points.
pub const ROOM_LIST_WIDTHS: RangeInclusive<u16> = 240..=560;
pub const DEFAULT_ROOM_LIST_WIDTH: u16 = 320;

const THEME: &str = "appearance.theme";
const FONT_SIZE: &str = "appearance.font_size";
const MESSAGE_LAYOUT: &str = "appearance.message_layout";
const COMPACT_MESSAGES: &str = "appearance.compact_messages";
const SHOW_AVATARS: &str = "appearance.show_avatars";
const SHOW_READ_RECEIPTS: &str = "appearance.show_read_receipts";
const SHOW_TYPING: &str = "appearance.show_typing";
const SHOW_JOIN_LEAVE: &str = "appearance.show_join_leave";
const SHOW_AVATAR_CHANGES: &str = "appearance.show_avatar_changes";
const SHOW_NAME_CHANGES: &str = "appearance.show_name_changes";
const ALWAYS_TIMESTAMPS: &str = "appearance.always_show_timestamps";
const TIME_FORMAT: &str = "appearance.time_format";
const USE_SYSTEM_FONT: &str = "appearance.use_system_font";
const SYSTEM_FONT: &str = "appearance.system_font";
const CUSTOM_MONOSPACE: &str = "appearance.custom_monospace";
const MONOSPACE_FONT: &str = "appearance.monospace_font";
const SEND_READ_RECEIPTS: &str = "privacy.send_read_receipts";
const SEND_TYPING: &str = "privacy.send_typing_notifications";
const NOTIFY: &str = "notifications.desktop";
const SOUND: &str = "notifications.sound";
const PREVIEWS: &str = "notifications.previews";
const RINGTONE: &str = "notifications.ringtone";
const RINGTONE_VOLUME: &str = "notifications.ringtone_volume";
const URL_PREVIEWS: &str = "timeline.url_previews";
const CLOSE_TO_TRAY: &str = "window.close_to_tray";
const MAPS: &str = "privacy.maps";
const RICH_TEXT: &str = "composer.rich_text";
const FORMAT_BAR: &str = "composer.format_bar";
const SPELLCHECK: &str = "composer.spellcheck";
const SPELL_LANGUAGES: &str = "composer.spellcheck_languages";
const DIRECTORY_SERVERS: &str = "directory.servers";
const LANGUAGE: &str = "interface.language";
const ROOM_LIST_WIDTH: &str = "window.room_list_width";
const PLACEMENT: &str = "window.placement";

/// "System default" among language tags, in the saved preferences and the picker.
pub const SYSTEM_LANGUAGE: &str = "system";

/// [`WindowPlacement`] as a plain tuple `Prefs` can store.
type SavedPlacement = ((i32, i32), (u32, u32), f64, bool, bool, Option<((i32, i32), (u32, u32))>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [(ThemeChoice, &'static str, ferrune_l10n::Msg); 3] = [
        (ThemeChoice::System, "System", ferrune_l10n::msg!("Match system")),
        (ThemeChoice::Light, "Light", ferrune_l10n::msg!("Light")),
        (ThemeChoice::Dark, "Dark", ferrune_l10n::msg!("Dark")),
    ];

    fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn scheme(self) -> ColorScheme {
        match self {
            Self::System => ColorScheme::System,
            Self::Light => ColorScheme::Light,
            Self::Dark => ColorScheme::Dark,
        }
    }

    pub fn dark(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

/// Element's timeline layouts: the default, IRC's compact columns, and chat bubbles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageLayout {
    Modern,
    Irc,
    Bubbles,
}

impl MessageLayout {
    pub const ALL: [(MessageLayout, &'static str, ferrune_l10n::Msg); 3] = [
        (Self::Modern, "modern", ferrune_l10n::msg!("Modern")),
        (Self::Irc, "irc", ferrune_l10n::msg!("IRC")),
        (Self::Bubbles, "message-bubbles", ferrune_l10n::msg!("Message bubbles")),
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Modern => "modern",
            Self::Irc => "irc",
            Self::Bubbles => "bubbles",
        }
    }
}

/// 12- or 24-hour clocks; `System` follows the system's own time format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeFormatChoice {
    System,
    Hour12,
    Hour24,
}

impl TimeFormatChoice {
    pub const ALL: [(TimeFormatChoice, &'static str, ferrune_l10n::Msg); 3] = [
        (Self::System, "match-system", ferrune_l10n::msg!("Match system")),
        (Self::Hour12, "12-hour", ferrune_l10n::msg!("12-hour")),
        (Self::Hour24, "24-hour", ferrune_l10n::msg!("24-hour")),
    ];

    fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Hour12 => "12h",
            Self::Hour24 => "24h",
        }
    }

    /// Whether clocks are written in 24-hour time, given the system's preference.
    pub fn uses_24_hour(self, system_24_hour: bool) -> bool {
        match self {
            Self::System => system_24_hour,
            Self::Hour12 => false,
            Self::Hour24 => true,
        }
    }
}

/// Settings kept on this computer rather than in the Matrix account.
#[derive(Clone, Debug, PartialEq)]
pub struct Preferences {
    /// The interface's language; `None` follows the system's.
    pub language: Option<Language>,
    pub theme: ThemeChoice,
    pub font_size: u8,
    pub room_list_width: u16,
    /// Show OS notifications for new messages.
    pub notifications: bool,
    pub sound: bool,
    /// Play a ringtone for incoming calls.
    pub ringtone: bool,
    /// Ringtone volume, `0..=100`.
    pub ringtone_volume: u8,
    /// Show what a message says in its notification.
    pub previews: bool,
    /// Show link previews under messages by default, outside encrypted rooms.
    pub url_previews: bool,
    /// Closing the window keeps Ferrune running in the tray.
    pub close_to_tray: bool,
    /// Load map tiles, which tells the map's server which places are looked at.
    pub maps: bool,
    /// Write messages as rich text instead of Markdown.
    pub rich_text: bool,
    /// Show the composer's formatting toolbar.
    pub format_bar: bool,
    pub spellcheck: bool,
    /// Dictionaries to check with, as language tags; empty follows the system's languages.
    pub spell_languages: Vec<String>,
    /// Extra room directory servers the user added.
    pub directory_servers: Vec<String>,
    pub message_layout: MessageLayout,
    /// Modern layout with tighter spacing and smaller message text.
    pub compact_messages: bool,
    /// Show user avatars in chat.
    pub show_avatars: bool,
    /// Show read receipts sent by other users.
    pub show_read_receipts: bool,
    /// Show when other people are typing.
    pub show_typing: bool,
    pub show_join_leave: bool,
    pub show_avatar_changes: bool,
    pub show_name_changes: bool,
    /// Show every message's timestamp, not just on hover.
    pub always_show_timestamps: bool,
    pub time_format: TimeFormatChoice,
    /// Replace the bundled interface font with a system family.
    pub use_system_font: bool,
    pub system_font: String,
    /// Replace the default monospace family with a system one.
    pub custom_monospace: bool,
    pub monospace_font: String,
    /// Send public read receipts; off sends private ones.
    pub send_read_receipts: bool,
    /// Send typing notices.
    pub send_typing_notifications: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            language: None,
            theme: ThemeChoice::System,
            font_size: DEFAULT_FONT_SIZE,
            room_list_width: DEFAULT_ROOM_LIST_WIDTH,
            notifications: true,
            sound: true,
            ringtone: true,
            ringtone_volume: 70,
            previews: true,
            url_previews: true,
            close_to_tray: false,
            maps: false,
            rich_text: false,
            format_bar: false,
            spellcheck: true,
            spell_languages: Vec::new(),
            directory_servers: Vec::new(),
            message_layout: MessageLayout::Modern,
            compact_messages: false,
            show_avatars: true,
            show_read_receipts: true,
            show_typing: true,
            show_join_leave: true,
            show_avatar_changes: true,
            show_name_changes: true,
            always_show_timestamps: false,
            time_format: TimeFormatChoice::System,
            use_system_font: false,
            system_font: String::new(),
            custom_monospace: false,
            monospace_font: String::new(),
            send_read_receipts: true,
            send_typing_notifications: true,
        }
    }
}

impl Preferences {
    /// What the engine should send about this account's activity.
    pub fn privacy(&self) -> ferrune_core::Privacy {
        ferrune_core::Privacy {
            read_receipts: self.send_read_receipts,
            typing_notifications: self.send_typing_notifications,
        }
    }

    /// The interface font as Rune's CSS family list; an unknown name falls back to Inter.
    fn sans_families(&self) -> String {
        if self.use_system_font { family_list(&self.system_font, "Inter") } else { "Inter".into() }
    }

    /// The monospace font as Rune's CSS family list; an unknown name falls back to the default.
    fn mono_families(&self) -> String {
        if self.custom_monospace { family_list(&self.monospace_font, "ui-monospace") } else { "ui-monospace".into() }
    }
}

/// Quotes `name` for a CSS family list and appends `fallback`, which Rune uses when the name
/// isn't an installed or registered family.
fn family_list(name: &str, fallback: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        return fallback.to_owned();
    }
    let mut out = String::with_capacity(name.len() + fallback.len() + 5);
    out.push('"');
    for ch in name.chars() {
        if matches!(ch, '\\' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push_str("\", ");
    out.push_str(fallback);
    out
}

pub struct Desktop {
    pub prefs: Preferences,
    /// The language "System default" stands for. English until [`crate::main`] asks the system,
    /// so tests and snapshots don't depend on the computer they run on.
    pub system_language: Language,
    /// Bumped on every preference change, so cached virtual rows rebuild in the new style.
    pub revision: u64,
    store: Arc<Mutex<Prefs>>,
    placement: Option<WindowPlacement>,
    /// Where the logs are written, for Help & About.
    pub logs: PathBuf,
    /// `None` until the OS has answered.
    pub login_item: Option<LoginItemStatus>,
    /// The dictionaries there are to choose from, by language tag. Empty where the system
    /// picks the language itself, and until they have been looked up.
    pub dictionaries: Vec<String>,
    focused: bool,
    /// When the window last got the focus, on the app's clock.
    focused_at: f64,
    /// The text field that had the focus when the click that brought the window back began.
    refocus: Option<String>,
    /// A mouse button is down in the window.
    pressing: Rc<Cell<bool>>,
    app: Option<AppHandle<State>>,
    window: Option<WindowHandle>,
    tray: Option<Tray>,
    badge: u32,
}

impl Desktop {
    /// Preferences saved by earlier runs; `Prefs::memory()` for headless runs.
    pub fn new(store: Prefs, logs: PathBuf) -> Self {
        let defaults = Preferences::default();
        let prefs = Preferences {
            language: store.get::<String>(LANGUAGE).as_deref().and_then(Language::from_tag),
            theme: match store.get::<String>(THEME).as_deref() {
                Some("light") => ThemeChoice::Light,
                Some("dark") => ThemeChoice::Dark,
                _ => ThemeChoice::System,
            },
            font_size: store.get::<u8>(FONT_SIZE).filter(|size| FONT_SIZES.contains(size)).unwrap_or(defaults.font_size),
            room_list_width: store
                .get::<u16>(ROOM_LIST_WIDTH)
                .filter(|width| ROOM_LIST_WIDTHS.contains(width))
                .unwrap_or(defaults.room_list_width),
            message_layout: match store.get::<String>(MESSAGE_LAYOUT).as_deref() {
                Some("irc") => MessageLayout::Irc,
                Some("bubbles") => MessageLayout::Bubbles,
                _ => MessageLayout::Modern,
            },
            compact_messages: store.get(COMPACT_MESSAGES).unwrap_or(defaults.compact_messages),
            show_avatars: store.get(SHOW_AVATARS).unwrap_or(defaults.show_avatars),
            show_read_receipts: store.get(SHOW_READ_RECEIPTS).unwrap_or(defaults.show_read_receipts),
            show_typing: store.get(SHOW_TYPING).unwrap_or(defaults.show_typing),
            show_join_leave: store.get(SHOW_JOIN_LEAVE).unwrap_or(defaults.show_join_leave),
            show_avatar_changes: store.get(SHOW_AVATAR_CHANGES).unwrap_or(defaults.show_avatar_changes),
            show_name_changes: store.get(SHOW_NAME_CHANGES).unwrap_or(defaults.show_name_changes),
            always_show_timestamps: store.get(ALWAYS_TIMESTAMPS).unwrap_or(defaults.always_show_timestamps),
            time_format: match store.get::<String>(TIME_FORMAT).as_deref() {
                Some("12h") => TimeFormatChoice::Hour12,
                Some("24h") => TimeFormatChoice::Hour24,
                _ => TimeFormatChoice::System,
            },
            use_system_font: store.get(USE_SYSTEM_FONT).unwrap_or(defaults.use_system_font),
            system_font: store.get::<String>(SYSTEM_FONT).unwrap_or(defaults.system_font),
            custom_monospace: store.get(CUSTOM_MONOSPACE).unwrap_or(defaults.custom_monospace),
            monospace_font: store.get::<String>(MONOSPACE_FONT).unwrap_or(defaults.monospace_font),
            send_read_receipts: store.get(SEND_READ_RECEIPTS).unwrap_or(defaults.send_read_receipts),
            send_typing_notifications: store.get(SEND_TYPING).unwrap_or(defaults.send_typing_notifications),
            notifications: store.get(NOTIFY).unwrap_or(defaults.notifications),
            sound: store.get(SOUND).unwrap_or(defaults.sound),
            ringtone: store.get(RINGTONE).unwrap_or(defaults.ringtone),
            ringtone_volume: store.get::<u8>(RINGTONE_VOLUME).map(|v| v.min(100)).unwrap_or(defaults.ringtone_volume),
            previews: store.get(PREVIEWS).unwrap_or(defaults.previews),
            url_previews: store.get(URL_PREVIEWS).unwrap_or(defaults.url_previews),
            close_to_tray: store.get(CLOSE_TO_TRAY).unwrap_or(defaults.close_to_tray),
            maps: store.get(MAPS).unwrap_or(defaults.maps),
            rich_text: store.get(RICH_TEXT).unwrap_or(defaults.rich_text),
            format_bar: store.get(FORMAT_BAR).unwrap_or(defaults.format_bar),
            spellcheck: store.get(SPELLCHECK).unwrap_or(defaults.spellcheck),
            spell_languages: store.get(SPELL_LANGUAGES).unwrap_or(defaults.spell_languages),
            directory_servers: store.get::<Vec<String>>(DIRECTORY_SERVERS).unwrap_or(defaults.directory_servers),
        };
        rune::spell::set_languages(&prefs.spell_languages);
        let placement = store.get::<SavedPlacement>(PLACEMENT).map(|p| WindowPlacement {
            position: p.0,
            content_size: p.1,
            scale: p.2,
            maximized: p.3,
            full_screen: p.4,
            restore: p.5,
            ..WindowPlacement::default()
        });
        Self {
            prefs,
            system_language: Language::English,
            revision: 0,
            store: Arc::new(Mutex::new(store)),
            placement,
            logs,
            login_item: None,
            dictionaries: Vec::new(),
            focused: true,
            focused_at: f64::NEG_INFINITY,
            refocus: None,
            pressing: Rc::default(),
            app: None,
            window: None,
            tray: None,
            badge: 0,
        }
    }

    /// The running app, for work that reports back; `None` in headless runs.
    pub fn app(&self) -> Option<AppHandle<State>> {
        self.app.clone()
    }

    /// The window is the one the person is using.
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// For `App::on_window_pointer`: keeps track of whether a mouse button is down.
    pub fn watch_pointer(&self) -> impl FnMut(&WindowPointerEvent) + 'static {
        let pressing = self.pressing.clone();
        move |event| match event.kind() {
            WindowPointerKind::Down => pressing.set(true),
            WindowPointerKind::Up => pressing.set(false),
            _ => {}
        }
    }

    /// The saved preferences, for the updater to keep its own with.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn store(&self) -> Arc<Mutex<Prefs>> {
        self.store.clone()
    }

    pub fn has_tray(&self) -> bool {
        self.tray.is_some()
    }

    /// Where the window was when Ferrune last quit.
    pub fn placement(&self) -> Option<WindowPlacement> {
        self.placement
    }

    /// Puts the saved font choices behind Rune's sans and monospace slots.
    pub fn apply_fonts(&self, tx: &mut Tx) {
        tx.set_font_families(self.prefs.sans_families(), self.prefs.mono_families());
    }

    /// Makes the chosen language, or the system's, the one the process speaks, and names what the
    /// system shows in it.
    pub fn apply_language(&self) {
        let language = self.prefs.language.unwrap_or(self.system_language);
        ferrune_l10n::set_language(language);
        // Han characters look different in Japanese and Chinese.
        rune::text::set_language(Some(language.tag()));
        // Rune's menu in text fields names the spellcheck dictionaries, where the system can.
        rune::labels::set_locale(language.tag());
        rune::set_labels(rune_label);
        self.show_badge();
        if let Some(tray) = &self.tray {
            tray.set_menu(tray_menu());
        }
        // The macOS menu bar asks for its names only when it is set.
        if cfg!(target_os = "macos")
            && let Some(app) = &self.app
            && let Err(err) = app.set_menu([])
        {
            warn!("couldn't rename the menu bar: {err}");
        }
    }

    /// Changes the preferences and saves the keys that changed, off the UI thread.
    pub fn update(&mut self, change: impl FnOnce(&mut Preferences), tx: &mut Tx) {
        let old = self.prefs.clone();
        change(&mut self.prefs);
        self.revision = self.revision.wrapping_add(1);
        if old.language != self.prefs.language {
            self.apply_language();
        }
        let new = &self.prefs;
        if old.theme != new.theme {
            tx.set_color_scheme(new.theme.scheme());
        }
        let fonts_changed = old.use_system_font != new.use_system_font
            || old.system_font != new.system_font
            || old.custom_monospace != new.custom_monospace
            || old.monospace_font != new.monospace_font;
        if fonts_changed {
            tx.set_font_families(new.sans_families(), new.mono_families());
        }
        let mut writes: Vec<(&'static str, Saved)> = Vec::new();
        if old.language != new.language {
            writes.push((LANGUAGE, Saved::Text(new.language.map_or(SYSTEM_LANGUAGE, Language::tag))));
        }
        if old.theme != new.theme {
            writes.push((THEME, Saved::Text(new.theme.name())));
        }
        if old.font_size != new.font_size {
            writes.push((FONT_SIZE, Saved::Size(new.font_size)));
        }
        if old.message_layout != new.message_layout {
            writes.push((MESSAGE_LAYOUT, Saved::Text(new.message_layout.name())));
        }
        if old.time_format != new.time_format {
            writes.push((TIME_FORMAT, Saved::Text(new.time_format.name())));
        }
        if old.use_system_font != new.use_system_font {
            writes.push((USE_SYSTEM_FONT, Saved::Flag(new.use_system_font)));
        }
        if old.system_font != new.system_font {
            writes.push((SYSTEM_FONT, Saved::Owned(new.system_font.clone())));
        }
        if old.custom_monospace != new.custom_monospace {
            writes.push((CUSTOM_MONOSPACE, Saved::Flag(new.custom_monospace)));
        }
        if old.monospace_font != new.monospace_font {
            writes.push((MONOSPACE_FONT, Saved::Owned(new.monospace_font.clone())));
        }
        for (key, old, new) in [
            (COMPACT_MESSAGES, old.compact_messages, new.compact_messages),
            (SHOW_AVATARS, old.show_avatars, new.show_avatars),
            (SHOW_READ_RECEIPTS, old.show_read_receipts, new.show_read_receipts),
            (SHOW_TYPING, old.show_typing, new.show_typing),
            (SHOW_JOIN_LEAVE, old.show_join_leave, new.show_join_leave),
            (SHOW_AVATAR_CHANGES, old.show_avatar_changes, new.show_avatar_changes),
            (SHOW_NAME_CHANGES, old.show_name_changes, new.show_name_changes),
            (ALWAYS_TIMESTAMPS, old.always_show_timestamps, new.always_show_timestamps),
            (SEND_READ_RECEIPTS, old.send_read_receipts, new.send_read_receipts),
            (SEND_TYPING, old.send_typing_notifications, new.send_typing_notifications),
            (NOTIFY, old.notifications, new.notifications),
            (SOUND, old.sound, new.sound),
            (RINGTONE, old.ringtone, new.ringtone),
            (PREVIEWS, old.previews, new.previews),
            (URL_PREVIEWS, old.url_previews, new.url_previews),
            (CLOSE_TO_TRAY, old.close_to_tray, new.close_to_tray),
            (MAPS, old.maps, new.maps),
            (RICH_TEXT, old.rich_text, new.rich_text),
            (FORMAT_BAR, old.format_bar, new.format_bar),
            (SPELLCHECK, old.spellcheck, new.spellcheck),
        ] {
            if old != new {
                writes.push((key, Saved::Flag(new)));
            }
        }
        if old.spell_languages != new.spell_languages {
            rune::spell::set_languages(&new.spell_languages);
            writes.push((SPELL_LANGUAGES, Saved::List(new.spell_languages.clone())));
        }
        if old.directory_servers != new.directory_servers {
            writes.push((DIRECTORY_SERVERS, Saved::List(new.directory_servers.clone())));
        }
        self.save(writes);
    }

    /// Saves the ringtone volume after a slider drag; the value itself is already in `prefs`.
    pub fn save_ringtone_volume(&self) {
        self.save(vec![(RINGTONE_VOLUME, Saved::Size(self.prefs.ringtone_volume))]);
    }

    /// Saves the room list's width after a drag; the value itself is already in `prefs`.
    pub fn save_room_list_width(&self) {
        self.save(vec![(ROOM_LIST_WIDTH, Saved::Width(self.prefs.room_list_width))]);
    }

    /// Makes everything one step larger or smaller, as the font size setting does.
    pub fn zoom(&mut self, larger: bool, tx: &mut Tx) {
        let size = if larger { self.prefs.font_size + 1 } else { self.prefs.font_size - 1 };
        if FONT_SIZES.contains(&size) {
            self.update(|p| p.font_size = size, tx);
        }
    }

    fn save(&self, writes: Vec<(&'static str, Saved)>) {
        if writes.is_empty() {
            return;
        }
        let store = self.store.clone();
        let spawned = rune::task::spawn("ferrune save preferences", move || {
            let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
            for (key, value) in writes {
                let saved = match value {
                    Saved::Text(text) => store.set(key, text),
                    Saved::Size(size) => store.set(key, &size),
                    Saved::Width(width) => store.set(key, &width),
                    Saved::Flag(flag) => store.set(key, &flag),
                    Saved::List(list) => store.set(key, &list),
                    Saved::Owned(text) => store.set(key, &text),
                };
                if let Err(err) = saved {
                    warn!("couldn't save the {key} preference: {err}");
                }
            }
        });
        if let Err(err) = spawned {
            warn!("couldn't save preferences: {err}");
        }
    }

    /// Shows the count of notifying unread messages on the taskbar button or dock icon.
    pub fn set_badge(&mut self, count: u32) {
        self.badge = count;
        self.show_badge();
    }

    fn show_badge(&self) {
        if let Some(window) = &self.window {
            let description = match self.badge {
                0 => String::new(),
                n => trn!("{n} unread message", "{n} unread messages", n),
            };
            window.set_taskbar(Taskbar::new().badge(self.badge, description));
        }
    }

    /// Posts an OS notification for `notify` unless the person is already looking at its room.
    pub fn notify(&self, notify: Notify, open_room: Option<&str>) {
        if !self.prefs.notifications || (self.focused && open_room == Some(&*notify.room)) {
            return;
        }
        let sound = self.prefs.sound && notify.sound;
        let body = match (self.prefs.previews || notify.event.is_none(), notify.is_dm) {
            (true, true) => notify.body.to_string(),
            (true, false) => tr!("{sender}: {message}", sender = notify.sender, message = notify.body),
            (false, true) => tr!("New message").into(),
            (false, false) => tr!("{sender} sent a message", sender = notify.sender),
        };
        let spawned = rune::task::spawn("ferrune notify", move || {
            let title = if notify.is_dm { &notify.sender } else { &notify.room_name };
            let id = notify.event.as_deref().unwrap_or(&notify.room);
            let mut note = Notification::new(id, &**title)
                .body(body)
                .info("room", &*notify.room)
                .info("event", notify.event.as_deref().unwrap_or_default())
                .group(&*notify.room)
                .sound(sound);
            if let Some(bytes) = notify.avatar {
                match rune::task::block_on(rune::decode_rgba_scaled(bytes, 96, ImageLimits::new())) {
                    Ok((width, height, pixels)) => note = note.avatar(NotificationImage::rgba(width, height, pixels)),
                    Err(err) => warn!("couldn't decode a notification avatar: {err}"),
                }
            }
            if !rune_notify::post(&note) {
                warn!("the system didn't accept a notification");
            }
        });
        if let Err(err) = spawned {
            warn!("couldn't post a notification: {err}");
        }
    }

    /// Wires the parts that need the running app: notification clicks, the tray and the
    /// launch-at-login status. Call once, before the app runs.
    pub fn attach(&mut self, app: AppHandle<State>) {
        let handle = app.clone();
        rune_notify::on_click(move |click: Click| open_from_notification(&handle, &click));

        let handle = app.clone();
        let spawned = rune::task::spawn("ferrune desktop setup", move || {
            let login_item = rune::login_item_status();
            let dictionaries = rune::spell::available_languages();
            let tray = rune::task::block_on(rune::decode_rgba_scaled(TRAY_ICON, 64, ImageLimits::new()));
            let app = handle.clone();
            handle.update(move |s: &mut State, _| {
                s.desktop.login_item = Some(login_item);
                s.desktop.dictionaries = dictionaries;
                match tray {
                    Ok((width, height, pixels)) => s.desktop.tray = install_tray(app, TrayIcon::rgba(width, height, pixels)),
                    Err(err) => warn!("couldn't decode the tray icon: {err}"),
                }
            });
        });
        if let Err(err) = spawned {
            warn!("couldn't set up desktop integration: {err}");
        }
        self.app = Some(app);
    }

    /// Turns launching at login on or off; the OS answers on a task thread.
    pub fn set_launch_at_login(&mut self, enabled: bool) {
        let Some(app) = self.app.clone() else { return };
        let spawned = rune::task::spawn("ferrune login item", move || {
            let result = rune::set_login_item(enabled);
            app.update(move |s: &mut State, _| match result {
                Ok(status) => s.desktop.login_item = Some(status),
                Err(err) => s.toast(tr!("Couldn't change launching at login: {err}", err), true),
            });
        });
        if let Err(err) = spawned {
            warn!("couldn't change launching at login: {err}");
        }
    }
}

enum Saved {
    Text(&'static str),
    Size(u8),
    Width(u16),
    Flag(bool),
    List(Vec<String>),
    Owned(String),
}

/// Gives the process its notification identity; call before any window opens.
pub fn register() {
    rune::url_schemes([URL_SCHEME]);
    if let Err(err) = rune_notify::register(&Identity::new(APP_ID, APP_NAME).activation(URL_SCHEME)) {
        warn!("notifications unavailable: {err}");
    }
}

/// The tray icon's menu in the active language; the system keeps it until it is set again.
fn tray_menu() -> Vec<TrayItem> {
    vec![TrayItem::action("show", tr!("Show Ferrune")), TrayItem::Separator, TrayItem::action("quit", tr!("Quit"))]
}

/// What Rune itself puts on screen, in the active language: the menus of text fields and links,
/// the macOS menu bar, and the buttons of dialogs and toasts. `None` leaves Rune's own name.
fn rune_label(label: Label<'_>) -> Option<String> {
    let name = match label {
        Label::Cut => tr!("Cut"),
        Label::Copy => tr!("Copy"),
        Label::Paste => tr!("Paste"),
        Label::SelectAll => tr!("Select All"),
        Label::Undo => tr!("Undo"),
        Label::Redo => tr!("Redo"),
        Label::LearnSpelling => tr!("Learn Spelling"),
        Label::NoGuesses => tr!("No Guesses Found"),
        Label::Spellcheck => tr!("Spellcheck"),
        Label::SpellcheckLanguages => tr!("Spellcheck Languages"),
        // Windows has better names, and Rune's are English already.
        Label::Language(tag) if !cfg!(windows) && ferrune_l10n::language() != Language::English => {
            return Some(settings::language_name(tag));
        }
        Label::Key("Ctrl") => tr!(ctx: "key", "Ctrl"),
        Label::Key("Shift") => tr!(ctx: "key", "Shift"),
        Label::OpenLink => tr!("Open Link"),
        Label::CopyLink => tr!("Copy Link"),
        Label::ContextMenu => tr!("Context menu"),
        Label::Close => tr!("Close"),
        Label::Loading => tr!("Loading"),
        Label::ZoomIn => tr!("Zoom in"),
        Label::ZoomOut => tr!("Zoom out"),
        Label::ZoomToFit => tr!("Zoom to fit"),
        Label::Menu("Edit") => tr!(ctx: "menu bar", "Edit"),
        Label::Menu("Window") => tr!(ctx: "menu bar", "Window"),
        Label::Minimize => tr!(ctx: "menu bar", "Minimize"),
        Label::Zoom => tr!(ctx: "menu bar", "Zoom"),
        Label::BringAllToFront => tr!(ctx: "menu bar", "Bring All to Front"),
        Label::StartDictation => tr!(ctx: "menu bar", "Start Dictation…"),
        Label::EmojiAndSymbols => tr!(ctx: "menu bar", "Emoji & Symbols"),
        Label::SpellingAndGrammar => tr!(ctx: "menu bar", "Spelling and Grammar"),
        Label::CheckSpellingWhileTyping => tr!(ctx: "menu bar", "Check Spelling While Typing"),
        Label::Substitutions => tr!(ctx: "menu bar", "Substitutions"),
        Label::SmartQuotes => tr!(ctx: "menu bar", "Smart Quotes"),
        Label::SmartDashes => tr!(ctx: "menu bar", "Smart Dashes"),
        Label::TextReplacement => tr!(ctx: "menu bar", "Text Replacement"),
        Label::About(app) => return Some(tr!(ctx: "menu bar", "About {app}", app)),
        Label::Services => tr!(ctx: "menu bar", "Services"),
        Label::Hide(app) => return Some(tr!(ctx: "menu bar", "Hide {app}", app)),
        Label::HideOthers => tr!(ctx: "menu bar", "Hide Others"),
        Label::ShowAll => tr!(ctx: "menu bar", "Show All"),
        Label::Quit(app) => return Some(tr!(ctx: "menu bar", "Quit {app}", app)),
        _ => return None,
    };
    Some(name.into())
}

fn install_tray(app: AppHandle<State>, icon: TrayIcon) -> Option<Tray> {
    let spec = TraySpec::new(APP_ID, APP_NAME, icon).tooltip(APP_NAME).menu(tray_menu());
    let tray = Tray::new(spec, move |event| match event {
        TrayEvent::Activate { token: Some(token) } => app.activate(token),
        TrayEvent::Activate { token: None } => app.open(),
        TrayEvent::Menu(id) if id == "show" => app.open(),
        TrayEvent::Menu(id) if id == "quit" => app.quit(),
        _ => {}
    });
    tray.map_err(|err| warn!("no system tray: {err}")).ok()
}

fn open_from_notification(app: &AppHandle<State>, click: &Click) {
    if let Some(room) = click.get("room") {
        let room = Arc::from(room);
        let event = click.get("event").filter(|event| !event.is_empty()).map(Arc::from);
        app.update(move |s: &mut State, tx: &mut Tx| match event {
            Some(event) => navigate::to_event(s, room, event, tx),
            None => s.open_room(room, tx),
        });
    }
    match click.activation_token() {
        Some(token) => app.activate(token),
        None => app.open(),
    }
}

/// `App::on_window`: the native window exists (again); show the badge on it.
pub fn on_window(s: &mut State, window: WindowHandle) {
    s.desktop.window = Some(window);
    s.desktop.set_badge(s.desktop.badge);
}

pub fn on_focus(s: &mut State, focused: bool, tx: &mut Tx) {
    s.desktop.focused = focused;
    s.desktop.focused_at = tx.clock();
    #[cfg(any(windows, target_os = "macos", test))]
    s.updates.set_focused(focused);
    navigate::on_focus(s);
    settings::on_focus(s);
}

/// How soon after the window got the focus a press counts as what gave it, in seconds.
const RETURN_CLICK: f64 = 0.5;

/// Runs on every press in the window, before the press moves the focus. A click on plain content
/// takes the focus from a text field; one that brings the window back shouldn't.
pub fn on_any_press(s: &mut State, _: PointerButton, _: PointerEvent, tx: &mut Tx) {
    let returning = match tx.press_activation() {
        Some(PressActivation::Activating) => true,
        // Linux doesn't say what gave the window the focus: the first press since is `Unknown`,
        // and one that brought the window back comes right after.
        Some(PressActivation::Unknown) => tx.clock() - s.desktop.focused_at < RETURN_CLICK,
        _ => false,
    };
    s.desktop.refocus = tx.focused().filter(|_| returning && tx.text_focused()).map(str::to_owned);
    if s.desktop.refocus.is_some() {
        tx.wake_after(Duration::ZERO);
    }
}

/// Once the click that brought the window back is over, returns the focus it took from a text
/// field, unless it focused something else or selected text, which focusing the field would undo.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    if s.desktop.pressing.get() {
        return false;
    }
    let Some(field) = s.desktop.refocus.take() else { return false };
    let lost = tx.focused().is_none() && tx.text_selection().is_none();
    if lost {
        tx.return_focus(field, false);
    }
    lost
}

/// Closing the window quits, unless the person keeps Ferrune in the tray.
pub fn on_close(s: &mut State, tx: &mut Tx) {
    s.desktop.focused = false;
    if !(s.desktop.prefs.close_to_tray && s.desktop.tray.is_some()) {
        tx.quit();
    }
}

pub fn on_placement(s: &mut State, placement: WindowPlacement, _: &mut Tx) -> bool {
    s.desktop.placement = Some(placement);
    false
}

/// Ends the engine, which writes unsaved drafts, and saves where the window is, so the next
/// launch reopens it there.
pub fn on_quit(s: &mut State, _: &mut Tx) {
    s.sounds.stop();
    drop(s.engine.take());
    let Some(p) = s.desktop.placement else { return };
    let saved: SavedPlacement = (p.position, p.content_size, p.scale, p.maximized, p.full_screen, p.restore);
    let mut store = s.desktop.store.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(err) = store.set(PLACEMENT, &saved) {
        warn!("couldn't save the window placement: {err}");
    }
}

/// A `matrix:` link (or, on Windows, a notification click) the OS opened Ferrune with.
pub fn on_open_url(s: &mut State, url: &str, _: &mut Tx) {
    if let Some(click) = rune_notify::click_from_url_with_scheme(url, URL_SCHEME) {
        if let Some(app) = &s.desktop.app {
            open_from_notification(app, &click);
        }
        return;
    }
    match s.session() {
        Some(_) => s.send(Command::OpenLink(url.to_owned())),
        None => s.toast(tr!("Sign in to open Matrix links"), true),
    }
}
