//! Element's settings dialog: a tab list on the left, the tab's sections on the right, and the
//! small forms (change password, sign out, export keys…) as a card over it.

mod account;
mod appearance;
mod help;
mod notifications;
mod preferences;
mod security;
mod sessions;
#[cfg(any(windows, target_os = "macos", test))]
mod updates;

use std::{path::PathBuf, sync::Arc};

use ferrune_core::{AccountInfo, AccountManager, Command, Device, PushSettings, SettingsOp, SettingsRequest, SettingsUpdate};
use ferrune_l10n::{Msg, msg, tr};
use rune::{Color, Cursor, El, Icon, ScrollSpec, TextEdit, Tx, col, icon, row, text};
use rune_kit::Switch;

use crate::{
    app::{Session, State},
    icons,
    theme::{Theme, font},
    ui::widgets::{Kind, button, button_disabled, icon_button},
};

pub(crate) use preferences::language_name;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Account,
    Sessions,
    Notifications,
    Appearance,
    Preferences,
    Security,
    Help,
}

impl Tab {
    const ALL: [Tab; 7] =
        [Tab::Account, Tab::Sessions, Tab::Notifications, Tab::Appearance, Tab::Preferences, Tab::Security, Tab::Help];

    fn title(self) -> Msg {
        match self {
            Tab::Account => msg!("Account"),
            Tab::Sessions => msg!("Sessions"),
            Tab::Notifications => msg!("Notifications"),
            Tab::Appearance => msg!("Appearance"),
            Tab::Preferences => msg!("Preferences"),
            Tab::Security => msg!("Security & Privacy"),
            Tab::Help => msg!("Help & About"),
        }
    }

    fn icon(self) -> &'static Icon {
        match self {
            Tab::Account => &icons::USER_PROFILE,
            Tab::Sessions => &icons::DEVICES,
            Tab::Notifications => &icons::NOTIFICATIONS,
            Tab::Appearance => &icons::DARK_MODE,
            Tab::Preferences => &icons::SETTINGS,
            Tab::Security => &icons::LOCK,
            Tab::Help => &icons::HELP,
        }
    }
}

/// What the engine reported for the dialog. Push rules and ignored users stream in all
/// session long; the account facts and sessions arrive when the dialog opens.
#[derive(Default)]
pub struct SettingsData {
    pub account: Option<AccountInfo>,
    pub devices: Option<Arc<[Device]>>,
    pub push: Option<PushSettings>,
    pub ignored: Arc<[Arc<str>]>,
}

pub struct SettingsView {
    pub tab: Tab,
    pub display_name: TextEdit,
    pub keyword: TextEdit,
    /// The custom interface font's name, edited in Appearance.
    pub sans_font: TextEdit,
    /// The custom monospace font's name, edited in Appearance.
    pub mono_font: TextEdit,
    pub language_open: bool,
    pub form: Option<Form>,
    /// The request waiting for the engine's answer.
    pub busy: Option<SettingsOp>,
    /// Why the open form's request failed.
    pub error: Option<String>,
}

/// The small forms the dialog opens over itself.
#[expect(clippy::large_enum_variant, reason = "at most one form exists at a time")]
pub enum Form {
    Password { old: TextEdit, new: TextEdit, confirm: TextEdit },
    Deactivate { password: TextEdit, erase: bool },
    Rename { device: Arc<str>, name: TextEdit },
    /// `password` shows once the server asked for it.
    SignOut { devices: Box<[Arc<str>]>, password: Option<TextEdit> },
    ExportKeys { passphrase: TextEdit, confirm: TextEdit },
    ImportKeys { path: PathBuf, passphrase: TextEdit },
    DisableRecovery,
}

impl Form {
    fn op(&self) -> SettingsOp {
        match self {
            Form::Password { .. } => SettingsOp::Password,
            Form::Deactivate { .. } => SettingsOp::Deactivate,
            Form::Rename { .. } => SettingsOp::Rename,
            Form::SignOut { .. } => SettingsOp::SignOut,
            Form::ExportKeys { .. } => SettingsOp::ExportKeys,
            Form::ImportKeys { .. } => SettingsOp::ImportKeys,
            Form::DisableRecovery => SettingsOp::Recovery,
        }
    }
}

pub fn open(s: &mut State, tab: Tab) {
    let (system_font, monospace_font) = (s.desktop.prefs.system_font.clone(), s.desktop.prefs.monospace_font.clone());
    let Some(session) = s.session_mut() else { return };
    let name = session.account.display_name.as_deref().unwrap_or_default();
    session.settings = Some(Box::new(SettingsView {
        tab,
        display_name: TextEdit::new(name),
        keyword: TextEdit::default(),
        sans_font: TextEdit::new(system_font.as_str()),
        mono_font: TextEdit::new(monospace_font.as_str()),
        language_open: false,
        form: None,
        busy: None,
        error: None,
    }));
    s.send(Command::Settings(SettingsRequest::Load));
}

/// The window came to the front: sessions may have been signed out on the account page meanwhile,
/// which the server doesn't report.
pub fn on_focus(s: &mut State) {
    let Some(session) = s.session().filter(|_| s.desktop.focused()) else { return };
    let on_sessions = session.settings.as_ref().is_some_and(|view| view.tab == Tab::Sessions);
    let manager = session.settings_data.account.as_ref().map(|info| info.manager);
    if on_sessions && matches!(manager, Some(AccountManager::Provider { .. })) {
        s.send(Command::Settings(SettingsRequest::Load));
    }
}

pub fn apply(s: &mut State, update: SettingsUpdate) {
    let Some(session) = s.session_mut() else { return };
    let data = &mut session.settings_data;
    match update {
        SettingsUpdate::Account(info) => data.account = Some(info),
        SettingsUpdate::Devices(devices) => data.devices = Some(devices),
        SettingsUpdate::Push(push) => data.push = Some(push),
        SettingsUpdate::Ignored(users) => data.ignored = users,
        SettingsUpdate::PasswordRequired(op) => {
            let Some(view) = &mut session.settings else { return };
            view.busy = None;
            match &mut view.form {
                Some(Form::SignOut { password, .. }) if op == SettingsOp::SignOut => {
                    *password = Some(TextEdit::default().secure());
                }
                _ => view.error = Some(tr!("Enter your password to continue").into()),
            }
        }
        SettingsUpdate::Done { op, result } => {
            let Some(view) = &mut session.settings else { return };
            if view.busy == Some(op) {
                view.busy = None;
            }
            let form_open = view.form.as_ref().is_some_and(|form| form.op() == op);
            match result {
                Ok(()) if form_open => view.form = None,
                Ok(()) => {}
                Err(err) if form_open => view.error = Some(err),
                Err(err) => s.toast(err, true),
            }
        }
    }
}

pub(super) fn view_mut(s: &mut State) -> Option<&mut SettingsView> {
    s.session_mut().and_then(|session| session.settings.as_deref_mut())
}

pub(super) fn form_mut(s: &mut State) -> Option<&mut Form> {
    view_mut(s).and_then(|view| view.form.as_mut())
}

pub(super) fn set_form(s: &mut State, form: Option<Form>) {
    if let Some(view) = view_mut(s) {
        view.form = form;
        view.error = None;
    }
}

/// Sends `request` and marks `op` busy until the engine answers.
pub(super) fn request(s: &mut State, op: SettingsOp, request: SettingsRequest) {
    if let Some(view) = view_mut(s) {
        if view.busy.is_some() {
            return;
        }
        view.busy = Some(op);
        view.error = None;
    }
    s.send(Command::Settings(request));
}

pub fn view(s: &State, session: &Session, view: &SettingsView, t: &Theme, layer: &mut Vec<El>) {
    let nav = col()
        .key("settings-tabs")
        .role("tablist")
        .w(232.0)
        .h_full()
        .padding(16.0)
        .gap(4.0)
        .fill(t.bg_subtle_secondary)
        .child(text(tr!("Settings")).font(font::HEADING_SM).color(t.text_primary).px(12.0).py(12.0))
        .children(Tab::ALL.into_iter().map(|tab| {
            let selected = tab == view.tab;
            nav_tab(t, format!("settings-tab-{tab:?}"), tab.title().tr(), tab.icon(), selected)
                .on_press(move |s: &mut State| {
                    if let Some(view) = view_mut(s) {
                        view.tab = tab;
                        view.language_open = false;
                        view.form = None;
                        view.error = None;
                    }
                })
        }));
    let data = &session.settings_data;
    // Open pickers, which go above the dialog.
    let mut pickers = Vec::new();
    let body = match view.tab {
        Tab::Account => account::view(s, session, view, t),
        Tab::Sessions => sessions::view(session, view, t),
        Tab::Notifications => notifications::view(s, data, view, t),
        Tab::Appearance => appearance::view(s, view, t),
        Tab::Preferences => preferences::view(s, view, t, &mut pickers),
        Tab::Security => security::view(s, session, view, t),
        Tab::Help => help::view(session, t),
    };
    #[cfg(any(windows, target_os = "macos", test))]
    let body = match view.tab {
        Tab::Help => body.child(updates::about(s, t)),
        Tab::Preferences => body.child(updates::preferences(s, t)),
        _ => body,
    };
    let content = col()
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .child(
            row()
                .h(64.0)
                .pl(32.0)
                .pr(16.0)
                .center_y()
                .justify_between()
                .child(text(view.tab.title().tr()).font(font::HEADING_MD).color(t.text_primary))
                .child(icon_button(t, "settings-close", &icons::CLOSE, tr!("Close settings"), 36.0).on_press(close)),
        )
        .child(scroll_body(format!("settings-body-{:?}", view.tab), body));
    frame(t, "settings", tr!("Settings"), nav, content, close, layer);
    layer.append(&mut pickers);
    if let Some(form) = &view.form {
        form_dialog(t, view, form).build(&t.kit(), layer);
    }
}

pub(super) fn nav_tab(t: &Theme, key: String, label: &str, glyph: &'static Icon, selected: bool) -> El {
    row()
        .key(key)
        .role("tab")
        .checked(selected)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .min_h(40.0)
        .px(12.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .fill(if selected { t.bg_tertiary_selected } else { Color::TRANSPARENT })
        .hover_fill(if selected { t.bg_tertiary_selected } else { t.bg_tertiary_hovered })
        .child(icon(glyph, 20.0).color(if selected { t.icon_primary } else { t.icon_secondary }))
        .child(text(label).font(if selected { font::BODY_MD_SEMI } else { font::BODY_MD_MEDIUM }).color(t.text_primary).shrink().wrap())
}

pub(super) fn scroll_body(key: String, body: El) -> El {
    col().key(key).grow(1.0).min_h(0.0).px(32.0).pb(32.0)
        .scroll(ScrollSpec::default()).child(body.w_full().max_w(640.0))
}

pub(super) fn frame(t: &Theme, key: &str, title: &str, nav: El, content: El, close: fn(&mut State), layer: &mut Vec<El>) {
    rune_kit::Dialog::new(key, title)
        .open(true)
        .header(false)
        .body_padded(false)
        .width(960.0)
        .height(720.0)
        .layer_margin(24.0)
        .on_close(close)
        .child(row().w_full().h_full().fill(t.bg_canvas).child(nav).child(content))
        .build(&t.kit(), layer);
}

fn close(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.settings = None;
    }
}

fn form_dialog(t: &Theme, view: &SettingsView, form: &Form) -> rune_kit::Dialog {
    let busy = view.busy == Some(form.op());
    let body = match form {
        Form::Password { old, new, confirm } => account::password_form(t, old, new, confirm, busy),
        Form::Deactivate { password, erase } => account::deactivate_form(t, password, *erase, busy),
        Form::Rename { name, .. } => sessions::rename_form(t, name, busy),
        Form::SignOut { devices, password } => sessions::sign_out_form(t, devices.len(), password.as_ref(), busy),
        Form::ExportKeys { passphrase, confirm } => security::export_form(t, passphrase, confirm, busy),
        Form::ImportKeys { path, passphrase } => security::import_form(t, path, passphrase, busy),
        Form::DisableRecovery => security::disable_recovery_form(t, busy),
    };
    let mut card = col().gap(16.0).child(body);
    if let Some(error) = &view.error {
        card = card.child(
            row()
                .key("settings-form-error")
                .role("alert")
                .gap(8.0)
                .center_y()
                .child(icon(&icons::ERROR_SOLID, 16.0).color(t.icon_critical))
                .child(text(error.as_str()).font(font::BODY_SM).color(t.text_critical).wrap().grow(1.0).shrink()),
        );
    }
    rune_kit::Dialog::new("settings-form", "")
        .open(true)
        .header(false)
        .body_padded(true)
        .width(440.0)
        .fit()
        .on_close(|s: &mut State| set_form(s, None))
        .child(card)
}

/// A form's title and explanation.
pub(super) fn form_heading(t: &Theme, title: &str, body: &str) -> El {
    col()
        .gap(8.0)
        .child(text(title).font(font::HEADING_SM).color(t.text_primary).wrap())
        .child(text(body).font(font::BODY_MD).color(t.text_secondary).wrap())
}

/// A form's confirm and cancel buttons; `submit` is `None` while the form can't be sent.
pub(super) fn form_actions(t: &Theme, label: &str, kind: Kind, busy: bool, submit: Option<fn(&mut State, &mut Tx)>) -> El {
    let confirm = match submit {
        Some(submit) if !busy => button(t, "settings-form-submit", label, kind, true).on_press(submit),
        _ => button_disabled(t, "settings-form-submit", if busy { tr!("Working…") } else { label }, true),
    };
    col()
        .gap(8.0)
        .child(confirm.w_full())
        .child(button(t, "settings-form-cancel", tr!("Cancel"), Kind::Tertiary, true).w_full().on_press(|s: &mut State| set_form(s, None)))
}

/// A titled group of settings, as Element's settings sections.
pub(super) fn section(t: &Theme, title: &str) -> El {
    col()
        .w_full()
        .gap(12.0)
        .pt(24.0)
        .pb(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
        .child(text(title).font(font::HEADING_SM).color(t.text_primary))
}

pub(super) fn description(t: &Theme, body: &str) -> El {
    text(body).font(font::BODY_MD).color(t.text_secondary).wrap()
}

/// A label with an optional explanation and a Compound switch; `action` gets the new value.
pub(crate) fn toggle(t: &Theme, key: &str, label: &str, help: Option<&str>, on: bool, enabled: bool, action: fn(&mut State, bool, &mut Tx)) -> El {
    // The switch carries the semantics; its visible label is this column, which stays clickable.
    let mut labels = col()
        .grow(1.0)
        .shrink()
        .gap(2.0)
        .a11y_hidden()
        .child(text(label).font(font::BODY_MD_MEDIUM).color(if enabled { t.text_primary } else { t.text_disabled }).wrap());
    if let Some(help) = help {
        labels = labels.child(text(help).font(font::BODY_SM).color(t.text_secondary).wrap());
    }
    if enabled {
        labels = labels.cursor(Cursor::Pointer).on_press(move |s: &mut State, tx: &mut Tx| action(s, !on, tx));
    }
    let switch = Switch::new(on)
        .key(key)
        .label(label)
        .hide_label()
        .flat()
        .track_on_color(t.bg_accent)
        .disabled(!enabled)
        .on_toggle_tx(move |s: &mut State, tx: &mut Tx| action(s, !on, tx))
        .build(&t.kit());
    row().w_full().py(8.0).gap(16.0).center_y().child(labels).child(switch)
}

/// A label and value line, as Element's Help & About and session details show them.
pub(super) fn fact(t: &Theme, label: &str, value: &str) -> El {
    row()
        .w_full()
        .gap(16.0)
        .child(text(label).font(font::BODY_MD_MEDIUM).color(t.text_secondary).w(160.0))
        .child(text(value).font(font::BODY_MD).color(t.text_primary).selectable(true).wrap().grow(1.0).shrink())
}
