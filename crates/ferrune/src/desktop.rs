//! Desktop integration: local preferences, OS notifications for new messages, the tray icon,
//! the taskbar or dock badge, launch at login, `matrix:` links and window placement.
//!
//! Preferences live in Rune's `Prefs` (a JSON file in the XDG config dir) and are written on
//! Rune's task threads; nothing here touches the disk, D-Bus or image decoding on the UI thread.

use std::{
    ops::RangeInclusive,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use ferrune_core::{Command, Notify};
use rune::{
    AppHandle, ColorScheme, ImageLimits, LoginItemStatus, Taskbar, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec, Tx,
    WindowHandle, WindowPlacement, prefs::Prefs,
};
use rune_notify::{Click, Identity, Notification, NotificationImage};
use tracing::warn;

use crate::{APP_ID, app::State};

/// Links the OS hands to Ferrune (`matrix:r/room:server`), and Windows notification clicks.
pub const URL_SCHEME: &str = "matrix";
const APP_NAME: &str = "Ferrune";
const TRAY_ICON: &[u8] = include_bytes!("../../../assets/app-icon/ferrune-64.png");

/// Element's font sizes, in points of message text; the whole interface scales with it.
pub const FONT_SIZES: RangeInclusive<u8> = 12..=24;
pub const DEFAULT_FONT_SIZE: u8 = 15;

const THEME: &str = "appearance.theme";
const FONT_SIZE: &str = "appearance.font_size";
const NOTIFY: &str = "notifications.desktop";
const SOUND: &str = "notifications.sound";
const PREVIEWS: &str = "notifications.previews";
const RINGTONE: &str = "notifications.ringtone";
const RINGTONE_VOLUME: &str = "notifications.ringtone_volume";
const URL_PREVIEWS: &str = "timeline.url_previews";
const CLOSE_TO_TRAY: &str = "window.close_to_tray";
const DIRECTORY_SERVERS: &str = "directory.servers";
const PLACEMENT: &str = "window.placement";

/// [`WindowPlacement`] as a plain tuple `Prefs` can store.
type SavedPlacement = ((i32, i32), (u32, u32), f64, bool, bool, Option<((i32, i32), (u32, u32))>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [(ThemeChoice, &'static str); 3] =
        [(ThemeChoice::System, "Match system"), (ThemeChoice::Light, "Light"), (ThemeChoice::Dark, "Dark")];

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

/// Settings kept on this computer rather than in the Matrix account.
#[derive(Clone, Debug, PartialEq)]
pub struct Preferences {
    pub theme: ThemeChoice,
    pub font_size: u8,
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
    /// Extra room directory servers the user added.
    pub directory_servers: Vec<String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::System,
            font_size: DEFAULT_FONT_SIZE,
            notifications: true,
            sound: true,
            ringtone: true,
            ringtone_volume: 70,
            previews: true,
            url_previews: true,
            close_to_tray: false,
            directory_servers: Vec::new(),
        }
    }
}

pub struct Desktop {
    pub prefs: Preferences,
    store: Arc<Mutex<Prefs>>,
    placement: Option<WindowPlacement>,
    /// Where the logs are written, for Help & About.
    pub logs: PathBuf,
    /// `None` until the OS has answered.
    pub login_item: Option<LoginItemStatus>,
    focused: bool,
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
            theme: match store.get::<String>(THEME).as_deref() {
                Some("light") => ThemeChoice::Light,
                Some("dark") => ThemeChoice::Dark,
                _ => ThemeChoice::System,
            },
            font_size: store.get::<u8>(FONT_SIZE).filter(|size| FONT_SIZES.contains(size)).unwrap_or(defaults.font_size),
            notifications: store.get(NOTIFY).unwrap_or(defaults.notifications),
            sound: store.get(SOUND).unwrap_or(defaults.sound),
            ringtone: store.get(RINGTONE).unwrap_or(defaults.ringtone),
            ringtone_volume: store.get::<u8>(RINGTONE_VOLUME).map(|v| v.min(100)).unwrap_or(defaults.ringtone_volume),
            previews: store.get(PREVIEWS).unwrap_or(defaults.previews),
            url_previews: store.get(URL_PREVIEWS).unwrap_or(defaults.url_previews),
            close_to_tray: store.get(CLOSE_TO_TRAY).unwrap_or(defaults.close_to_tray),
            directory_servers: store.get::<Vec<String>>(DIRECTORY_SERVERS).unwrap_or(defaults.directory_servers),
        };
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
            store: Arc::new(Mutex::new(store)),
            placement,
            logs,
            login_item: None,
            focused: true,
            app: None,
            window: None,
            tray: None,
            badge: 0,
        }
    }

    pub fn has_tray(&self) -> bool {
        self.tray.is_some()
    }

    /// Where the window was when Ferrune last quit.
    pub fn placement(&self) -> Option<WindowPlacement> {
        self.placement
    }

    /// Changes the preferences and saves the keys that changed, off the UI thread.
    pub fn update(&mut self, change: impl FnOnce(&mut Preferences), tx: &mut Tx) {
        let old = self.prefs.clone();
        change(&mut self.prefs);
        let new = &self.prefs;
        if old.theme != new.theme {
            tx.set_color_scheme(new.theme.scheme());
        }
        let mut writes: Vec<(&'static str, Saved)> = Vec::new();
        if old.theme != new.theme {
            writes.push((THEME, Saved::Text(new.theme.name())));
        }
        if old.font_size != new.font_size {
            writes.push((FONT_SIZE, Saved::Size(new.font_size)));
        }
        for (key, old, new) in [
            (NOTIFY, old.notifications, new.notifications),
            (SOUND, old.sound, new.sound),
            (RINGTONE, old.ringtone, new.ringtone),
            (PREVIEWS, old.previews, new.previews),
            (URL_PREVIEWS, old.url_previews, new.url_previews),
            (CLOSE_TO_TRAY, old.close_to_tray, new.close_to_tray),
        ] {
            if old != new {
                writes.push((key, Saved::Flag(new)));
            }
        }
        if old.directory_servers != new.directory_servers {
            writes.push((DIRECTORY_SERVERS, Saved::List(new.directory_servers.clone())));
        }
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
                    Saved::Flag(flag) => store.set(key, &flag),
                    Saved::List(list) => store.set(key, &list),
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

    /// Saves the ringtone volume after a slider drag; the value itself is already in `prefs`.
    pub fn save_ringtone_volume(&mut self) {
        let volume = self.prefs.ringtone_volume;
        let store = self.store.clone();
        let spawned = rune::task::spawn("ferrune save preferences", move || {
            let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(err) = store.set(RINGTONE_VOLUME, &volume) {
                warn!("couldn't save the {RINGTONE_VOLUME} preference: {err}");
            }
        });
        if let Err(err) = spawned {
            warn!("couldn't save preferences: {err}");
        }
    }

    /// Shows the count of notifying unread messages on the taskbar button or dock icon.
    pub fn set_badge(&mut self, count: u32) {
        self.badge = count;
        if let Some(window) = &self.window {
            let description = match count {
                0 => String::new(),
                1 => "1 unread message".into(),
                n => format!("{n} unread messages"),
            };
            window.set_taskbar(Taskbar::new().badge(count, description));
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
            (true, false) => format!("{}: {}", notify.sender, notify.body),
            (false, true) => "New message".into(),
            (false, false) => format!("{} sent a message", notify.sender),
        };
        let spawned = rune::task::spawn("ferrune notify", move || {
            let title = if notify.is_dm { &notify.sender } else { &notify.room_name };
            let id = notify.event.as_deref().unwrap_or(&notify.room);
            let mut note = Notification::new(id, &**title)
                .body(body)
                .info("room", &*notify.room)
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
            let tray = rune::task::block_on(rune::decode_rgba_scaled(TRAY_ICON, 64, ImageLimits::new()));
            let app = handle.clone();
            handle.update(move |s: &mut State, _| {
                s.desktop.login_item = Some(login_item);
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
                Err(err) => s.toast(format!("Couldn't change launching at login: {err}"), true),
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
    Flag(bool),
    List(Vec<String>),
}

/// Gives the process its notification identity; call before any window opens.
pub fn register() {
    rune::url_schemes([URL_SCHEME]);
    if let Err(err) = rune_notify::register(&Identity::new(APP_ID, APP_NAME).activation(URL_SCHEME)) {
        warn!("notifications unavailable: {err}");
    }
}

fn install_tray(app: AppHandle<State>, icon: TrayIcon) -> Option<Tray> {
    let spec = TraySpec::new(APP_ID, APP_NAME, icon)
        .tooltip(APP_NAME)
        .menu(vec![TrayItem::action("show", "Show Ferrune"), TrayItem::Separator, TrayItem::action("quit", "Quit")]);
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
        app.update(move |s: &mut State, tx: &mut Tx| s.open_room(room, tx));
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

pub fn on_focus(s: &mut State, focused: bool, _: &mut Tx) {
    s.desktop.focused = focused;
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

/// Saves where the window is, so the next launch reopens it there.
pub fn on_quit(s: &mut State, _: &mut Tx) {
    s.sounds.stop();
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
        None => s.toast("Sign in to open Matrix links", true),
    }
}
