//! The room settings dialog, for rooms and spaces alike: a tab list on the left, the tab's
//! sections on the right, and smaller dialogs (confirmations, the space picker, the upgrade)
//! over it. Also the dialogs that end a room for the user, and the ways between a room and
//! its older or newer version.
//!
//! The engine reports a [`RoomConfig`] while the dialog is open; every control draws from it,
//! so changes made elsewhere show as they happen, and a control the user's role doesn't cover
//! is disabled and says who can use it.

mod access;
mod advanced;
mod general;
mod leave;
pub mod roles;

use std::sync::Arc;

use ferrune_core::{
    Command, Permission, RoomConfig, RoomEdit, RoomSettingsRequest, RoomSettingsUpdate,
    vm::{Member, NotifyMode, RoomLink},
};
use ferrune_l10n::{Msg, msg, tr};
use rune::{Color, Cursor, El, Icon, ScrollSpec, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{RadioGroup, RadioItem};

pub use self::{
    advanced::UpgradeForm,
    leave::{DeleteDialog, DeleteStage, LeaveDialog, leave_now, leave_room_or_space, open_delete, open_leave, open_left},
    roles::CustomLevel,
};
use crate::{
    app::{RoomView, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        settings::{form_heading, section},
        spaces,
        widgets::{Kind, button, button_disabled, field, icon_button},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    General,
    Security,
    Roles,
    Notifications,
    Advanced,
}

impl Tab {
    const ALL: [Tab; 5] = [Tab::General, Tab::Security, Tab::Roles, Tab::Notifications, Tab::Advanced];

    fn title(self) -> Msg {
        match self {
            Tab::General => msg!("General"),
            Tab::Security => msg!("Security & Privacy"),
            Tab::Roles => msg!("Roles & Permissions"),
            Tab::Notifications => msg!("Notifications"),
            Tab::Advanced => msg!("Advanced"),
        }
    }

    fn icon(self) -> &'static Icon {
        match self {
            Tab::General => &icons::SETTINGS,
            Tab::Security => &icons::LOCK,
            Tab::Roles => &icons::ADMIN,
            Tab::Notifications => &icons::NOTIFICATIONS,
            Tab::Advanced => &icons::ADVANCED_SETTINGS,
        }
    }
}

#[derive(Default)]
pub struct RoomSettingsState {
    /// The open settings dialog.
    pub view: Option<Box<SettingsView>>,
    /// The key of the open dropdown, in the dialog or the user info panel.
    pub select: Option<String>,
    /// The power level being typed instead of picked.
    pub custom: Option<CustomLevel>,
    pub confirm: Option<Confirm>,
    pub leave: Option<LeaveDialog>,
    pub delete: Option<DeleteDialog>,
    /// The dialog listing rooms the user left; `None` within until the engine answers.
    pub left: Option<Option<Arc<[ferrune_core::LeftRoom]>>>,
    /// The other version of a room being joined.
    pub visiting: Option<Arc<str>>,
}

pub struct SettingsView {
    pub room: Arc<str>,
    pub tab: Tab,
    /// `None` until the engine's first report.
    pub config: Option<RoomConfig>,
    pub name: TextEdit,
    pub topic: TextEdit,
    pub address: TextEdit,
    pub published: TextEdit,
    pub member: TextEdit,
    pub found: Box<[Member]>,
    /// Edits the engine hasn't answered yet.
    pub saving: usize,
    /// The space picker, with the spaces ticked in it.
    pub spaces: Option<Vec<Arc<str>>>,
    pub upgrade: Option<UpgradeForm>,
}

impl SettingsView {
    pub fn new(room: Arc<str>) -> Self {
        Self {
            room,
            tab: Tab::General,
            config: None,
            name: TextEdit::default(),
            topic: TextEdit::default(),
            address: TextEdit::default(),
            published: TextEdit::default(),
            member: TextEdit::default(),
            found: Box::new([]),
            saving: 0,
            spaces: None,
            upgrade: None,
        }
    }

    /// Takes the engine's latest report, keeping what the user is typing.
    pub fn update(&mut self, config: RoomConfig) {
        let old = self.config.as_ref();
        let text = |value: &Option<Arc<str>>| value.as_deref().unwrap_or_default().to_owned();
        if old.is_none_or(|old| self.name.text == text(&old.name)) {
            self.name = TextEdit::new(text(&config.name));
        }
        if old.is_none_or(|old| self.topic.text == text(&old.topic)) {
            self.topic = TextEdit::new(text(&config.topic));
        }
        // An address that arrived was the one typed: ready for the next.
        let typed = |edit: &TextEdit, address: &str| {
            let typed = edit.text.trim().trim_start_matches('#');
            let address = address.trim_start_matches('#');
            !typed.is_empty() && (typed == address || address.split_once(':').is_some_and(|(name, server)| typed == name && server == &*config.server))
        };
        if config.local_addresses.iter().flatten().any(|address| typed(&self.address, address)) {
            self.address = TextEdit::default();
        }
        if config.alt_addresses.iter().any(|address| typed(&self.published, address)) {
            self.published = TextEdit::default();
        }
        self.config = Some(config);
    }
}

/// A change that needs a second thought before it's made.
pub struct Confirm {
    pub title: String,
    pub body: String,
    pub action: &'static str,
    pub room: Arc<str>,
    pub edit: RoomEdit,
}

pub fn state_mut(s: &mut State) -> Option<&mut RoomSettingsState> {
    s.session_mut().map(|session| &mut session.features.room_settings)
}

fn view_mut(s: &mut State) -> Option<&mut SettingsView> {
    state_mut(s)?.view.as_deref_mut()
}

fn send(s: &State, request: RoomSettingsRequest) {
    s.send(Command::RoomSettings(request));
}

/// Asks the engine for `edit` in the room whose settings are open.
fn edit(s: &mut State, edit: RoomEdit) {
    if let Some(room) = view_mut(s).map(|view| view.room.clone()) {
        edit_room(s, room, edit);
    }
}

fn edit_room(s: &mut State, room: Arc<str>, edit: RoomEdit) {
    if let Some(view) = view_mut(s).filter(|view| view.room == room) {
        view.saving += 1;
    }
    send(s, RoomSettingsRequest::Edit { room, edit });
}

pub fn apply(s: &mut State, update: RoomSettingsUpdate, tx: &mut Tx) {
    match update {
        RoomSettingsUpdate::Config(config) => {
            if let Some(view) = view_mut(s).filter(|view| view.room == config.id) {
                view.update(*config);
            }
        }
        RoomSettingsUpdate::Gone(room) => gone(s, &room),
        RoomSettingsUpdate::Saved { room, .. } => {
            if let Some(view) = view_mut(s).filter(|view| view.room == room) {
                view.saving = view.saving.saturating_sub(1);
            }
        }
        RoomSettingsUpdate::Found { room, query, members } => {
            if let Some(view) = view_mut(s).filter(|view| view.room == room && view.member.text.trim() == query) {
                view.found = members;
            }
        }
        RoomSettingsUpdate::UpgradeStep { room, step } => {
            if let Some(form) = view_mut(s).filter(|view| view.room == room).and_then(|view| view.upgrade.as_mut()) {
                form.step = Some(step);
            }
        }
        RoomSettingsUpdate::Upgraded { room, result } => advanced::upgraded(s, &room, result, tx),
        update @ (RoomSettingsUpdate::Leaving(_)
        | RoomSettingsUpdate::Left { .. }
        | RoomSettingsUpdate::Deleting(_)
        | RoomSettingsUpdate::DeleteStep { .. }
        | RoomSettingsUpdate::Deleted { .. }
        | RoomSettingsUpdate::LeftRooms(_)) => leave::apply(s, update),
        RoomSettingsUpdate::Visited(room) => {
            if let Some(state) = state_mut(s)
                && state.visiting.as_ref() == Some(&room)
            {
                state.visiting = None;
            }
        }
    }
}

/// Opens the settings of `room`, a joined room or space, open or not.
pub fn open(s: &mut State, room: Arc<str>) {
    let Some(state) = state_mut(s) else { return };
    state.view = Some(Box::new(SettingsView::new(room.clone())));
    state.select = None;
    state.custom = None;
    send(s, RoomSettingsRequest::Open(room));
}

/// Opens the settings of `room` with the upgrade to `version` ready to confirm.
pub fn open_upgrade(s: &mut State, room: Arc<str>, version: Arc<str>) {
    open(s, room);
    if let Some(view) = view_mut(s) {
        view.tab = Tab::Advanced;
        view.upgrade = Some(UpgradeForm { version, invite: true, access: None, step: None });
    }
}

pub fn close(s: &mut State) {
    let Some(state) = state_mut(s) else { return };
    if state.view.take().is_some() {
        state.select = None;
        state.custom = None;
        send(s, RoomSettingsRequest::Close);
    }
}

/// The user is out of `room` while its settings were open.
fn gone(s: &mut State, room: &str) {
    let Some(state) = state_mut(s) else { return };
    let Some(view) = state.view.as_ref().filter(|view| *view.room == *room) else { return };
    // Leaving and deleting tell their own story.
    let expected = state.leave.as_ref().is_some_and(|d| *d.room == *room) || state.delete.as_ref().is_some_and(|d| *d.room == *room);
    let name = view.config.as_ref().map(|config| config.display_name.clone());
    close(s);
    if !expected && let Some(name) = name {
        s.toast(tr!("You're no longer in {name}", name), false);
    }
}

/// The feature's dialogs and menus, above the window.
pub fn layer(s: &State, session: &Session, t: &Theme, layer: &mut Vec<El>) {
    let state = &session.features.room_settings;
    // The dropdown in the user info panel; the dialog's own are added with it.
    roles::user_panel_overlay(session, state, t, layer);
    if let Some(view) = &state.view {
        dialog(s, state, view, t, layer);
    }
    if let Some(dialog) = &state.leave {
        leave::leave_dialog(t, dialog, layer);
    }
    if let Some(dialog) = &state.delete {
        leave::delete_dialog(t, dialog, layer);
    }
    if let Some(rooms) = &state.left {
        leave::left_dialog(s, t, rooms.as_deref(), layer);
    }
    if let Some(confirm) = &state.confirm {
        confirm_dialog(t, confirm, layer);
    }
}

fn dialog(s: &State, state: &RoomSettingsState, view: &SettingsView, t: &Theme, layer: &mut Vec<El>) {
    let name = view.config.as_ref().map_or("", |config| &config.display_name);
    let nav = col()
        .key("room-settings-tabs")
        .role("tablist")
        .label(tr!("Room settings"))
        .w(232.0)
        .h_full()
        .padding(16.0)
        .gap(4.0)
        .fill(t.bg_subtle_secondary)
        .child(
            col()
                .px(12.0)
                .py(12.0)
                .gap(2.0)
                .child(text(if view.config.as_ref().is_some_and(|c| c.is_space) { tr!("Space settings") } else { tr!("Room settings") }).font(font::HEADING_SM).color(t.text_primary))
                .child(text(name).font(font::BODY_SM).color(t.text_secondary).truncate()),
        )
        .children(Tab::ALL.into_iter().map(|tab| {
            let selected = tab == view.tab;
            row()
                .key(format!("room-settings-tab-{tab:?}"))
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
                .child(icon(tab.icon(), 20.0).color(if selected { t.icon_primary } else { t.icon_secondary }))
                .child(text(tab.title().tr()).font(if selected { font::BODY_MD_SEMI } else { font::BODY_MD_MEDIUM }).color(t.text_primary).shrink().wrap())
                .on_press(move |s: &mut State| {
                    let Some(state) = state_mut(s) else { return };
                    state.custom = None;
                    if let Some(view) = &mut state.view {
                        view.tab = tab;
                    }
                })
        }));
    // Dropdowns open over the dialog, which goes into the layer first.
    let mut menus = Vec::new();
    let body = match &view.config {
        None => col().py(24.0).child(text(tr!("Loading settings…")).role("status").font(font::BODY_MD).color(t.text_secondary)),
        Some(config) => {
            let body = match view.tab {
                Tab::General => general::view(s, state, view, config, t, &mut menus),
                Tab::Security => access::view(config, t),
                Tab::Roles => roles::view(s, state, view, config, t, &mut menus),
                Tab::Notifications => notifications(config, t),
                Tab::Advanced => advanced::view(config, t),
            };
            if config.tombstoned {
                col().child(note(t, tr!("This room has been replaced by a newer version. Changes here don't affect that one."))).child(body)
            } else {
                body
            }
        }
    };
    let mut header = row().h(64.0).pl(32.0).pr(16.0).gap(12.0).center_y().child(text(view.tab.title().tr()).role("heading").font(font::HEADING_MD).color(t.text_primary).grow(1.0));
    if view.saving > 0 {
        header = header.child(text(tr!("Saving…")).role("status").font(font::BODY_SM).color(t.text_secondary));
    }
    let content = col()
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .child(header.child(icon_button(t, "room-settings-close", &icons::CLOSE, tr!("Close settings"), 36.0).on_press(close)))
        .child(
            col()
                .key(format!("room-settings-body-{:?}", view.tab))
                .grow(1.0)
                .min_h(0.0)
                .px(32.0)
                .pb(32.0)
                .scroll(ScrollSpec::default())
                .child(body.w_full().max_w(640.0)),
        );
    let kit = t.kit();
    rune_kit::Dialog::new("room-settings", tr!("Room settings"))
        .open(true)
        .header(false)
        .body_padded(false)
        .width(960.0)
        .height(720.0)
        .layer_margin(24.0)
        .on_close(close)
        .child(row().w_full().h_full().fill(t.bg_canvas).child(nav).child(content))
        .build(&kit, layer);
    layer.append(&mut menus);
    if let Some(config) = &view.config {
        if let Some(picked) = &view.spaces {
            access::space_picker(s, t, config, picked, layer);
        }
        if let Some(form) = &view.upgrade {
            advanced::upgrade_dialog(state, t, config, form, layer);
        }
    }
}

fn notifications(config: &RoomConfig, t: &Theme) -> El {
    let modes = [
        (NotifyMode::Default, tr!("Match your account settings"), tr!("Follow what you chose for every room in your own settings.")),
        (NotifyMode::AllMessages, tr!("All messages"), tr!("Get notified of every message.")),
        (
            NotifyMode::MentionsAndKeywords,
            tr!("Mentions and keywords"),
            tr!("Get notified only when someone mentions you or uses one of your keywords."),
        ),
        (NotifyMode::Mute, tr!("Off"), tr!("You won't get any notifications.")),
    ];
    let group = modes.into_iter().fold(radio_group("room-notify", tr!("Notifications")), |group, (mode, label, help)| {
        group.item(radio(&format!("room-notify-{mode:?}"), label, help, config.notify == mode, true).on_select(move |s: &mut State| {
            if let Some(room) = view_mut(s).map(|view| view.room.clone()) {
                s.send(Command::SetNotifyMode { room, mode });
            }
        }))
    });
    col().child(section(t, tr!("Notify me about")).child(group.build(&t.kit())))
}

fn radio_group(key: &str, label: &str) -> RadioGroup {
    RadioGroup::new().key(key).label(label).hide_label().gap(16.0)
}

fn radio(key: &str, label: &str, help: &str, checked: bool, enabled: bool) -> RadioItem {
    RadioItem::new(label, checked).key(key).description(help).disabled(!enabled)
}

/// Who can do what the user can't, or `None` when they can.
fn locked(config: &RoomConfig, permission: Permission) -> Option<String> {
    (!config.can(permission)).then(|| roles::needs(config.levels.get(permission)))
}

/// A small explanation under a control.
fn hint(t: &Theme, body: &str) -> El {
    text(body).font(font::BODY_SM).color(t.text_secondary).wrap()
}

/// Something worth noticing, in a tinted box.
fn note(t: &Theme, body: &str) -> El {
    row()
        .role("note")
        .w_full()
        .gap(12.0)
        .padding(12.0)
        .radius(8.0)
        .fill(t.bg_info_subtle)
        .child(icon(&icons::INFO, 20.0).color(t.icon_primary))
        .child(text(body).font(font::BODY_MD).color(t.text_primary).wrap().grow(1.0).shrink())
}

/// A consequence to take seriously, in a list of them.
fn warning(t: &Theme, body: &str) -> El {
    row()
        .w_full()
        .gap(8.0)
        .child(icon(&icons::ERROR_SOLID, 20.0).color(t.icon_critical))
        .child(text(body).font(font::BODY_MD).color(t.text_primary).wrap().grow(1.0).shrink())
}

/// A field with a label above it, read-only and explained below when it's `locked`.
fn labelled(t: &Theme, key: &str, label: &str, edit: &TextEdit, locked: Option<&str>, access: fn(&mut SettingsView) -> &mut TextEdit) -> El {
    let input = field(t, key, edit, label, font::BODY_MD);
    let input = if locked.is_none() {
        input.on_edit_opt(move |s: &mut State| view_mut(s).map(access))
    } else {
        input.disabled(true).color(t.text_disabled).fill(t.bg_subtle_secondary)
    };
    col().w_full().gap(6.0).child(text(label).font(font::BODY_SM_MEDIUM).color(t.text_primary)).child(input).children(locked.map(|reason| hint(t, reason)))
}

/// A button that is there but can't be pressed when `action` is `None`.
fn maybe_button(t: &Theme, key: &str, label: &str, kind: Kind, action: Option<fn(&mut State, &mut Tx)>) -> El {
    match action {
        Some(action) => button(t, key, label, kind, false).on_press(action),
        None => button_disabled(t, key, label, false),
    }
}

/// A form dialog over the settings.
fn form_dialog(t: &Theme, key: &str, width: f32, body: El, close: Option<fn(&mut State)>, layer: &mut Vec<El>) {
    let dialog = rune_kit::Dialog::new(key, "").open(true).header(false).body_padded(true).width(width).fit();
    let dialog = match close {
        Some(close) => dialog.on_close(close),
        None => dialog.close_disabled(true),
    };
    dialog.child(body).build(&t.kit(), layer);
}

/// A form's buttons, side by side: the way out, then what it does.
fn form_buttons(t: &Theme, cancel: fn(&mut State), submit: El) -> El {
    row().gap(12.0).justify_end().pt(8.0).child(button(t, "room-form-cancel", tr!("Cancel"), Kind::Secondary, true).on_press(cancel)).child(submit)
}

fn confirm(s: &mut State, confirm: Option<Confirm>) {
    if let Some(state) = state_mut(s) {
        state.confirm = confirm;
    }
}

fn confirm_dialog(t: &Theme, confirm: &Confirm, layer: &mut Vec<El>) {
    let cancel = |s: &mut State| self::confirm(s, None);
    let submit = button(t, "room-confirm-submit", confirm.action, Kind::Destructive, true).on_press(|s: &mut State| {
        if let Some(confirm) = state_mut(s).and_then(|state| state.confirm.take()) {
            edit_room(s, confirm.room, confirm.edit);
        }
    });
    let body = col().gap(16.0).child(form_heading(t, &confirm.title, &confirm.body)).child(form_buttons(t, cancel, submit));
    form_dialog(t, "room-confirm", 480.0, body, Some(cancel), layer);
}

/// Shows another version of a room, joining it if needed.
pub fn visit(s: &mut State, link: RoomLink) {
    let Some(state) = state_mut(s) else { return };
    if state.visiting.is_some() {
        return;
    }
    state.visiting = Some(link.id.clone());
    send(s, RoomSettingsRequest::Visit(link));
}

/// What stands in place of the composer when the open room can't be written to.
pub fn read_only_bar(t: &Theme, session: &Session, view: &RoomView) -> El {
    let bar = row().w_full().min_h(56.0).px(16.0).py(8.0).gap(12.0).center().flex_wrap().border_sides([1.0, 0.0, 0.0, 0.0], t.separator);
    let line = |body: &str| text(body).font(font::BODY_MD).color(t.text_secondary);
    let Some(details) = view.details.as_ref() else { return bar };
    if details.tombstoned {
        let bar = bar.key("room-replaced").child(icon(&icons::INFO, 20.0).color(t.icon_secondary)).child(line(tr!("This room has been replaced and is no longer active.")));
        return match &details.successor {
            Some(successor) if session.features.room_settings.visiting.as_ref() == Some(&successor.id) => bar.child(line(tr!("Joining the new room…")).role("status")),
            Some(successor) => {
                let successor = successor.clone();
                bar.child(link(t, "room-successor", tr!("The conversation continues here.")).on_press(move |s: &mut State| visit(s, successor.clone())))
            }
            None => bar,
        };
    }
    if details.left {
        let (rejoin, forget) = (details.id.clone(), details.id.clone());
        return bar
            .key("room-left")
            .child(line(tr!("You're no longer in this room.")))
            .child(button(t, "room-rejoin", tr!("Rejoin"), Kind::Secondary, false).on_press(move |s: &mut State| {
                // Where the user can't just walk in, this shows how else to get in.
                s.send(Command::JoinByAddress { address: rejoin.to_string(), via: Box::new([]) });
            }))
            .child(button(t, "room-forget", tr!("Forget this room"), Kind::Tertiary, false).on_press(move |s: &mut State| leave::forget(s, forget.clone())));
    }
    bar.child(line(tr!("You do not have permission to post to this room")))
}

/// The start of a room's history, leading back to the room it replaced.
pub fn timeline_start(t: &Theme, view: &RoomView) -> El {
    let Some(predecessor) = view.details.as_ref().and_then(|details| details.predecessor.clone()) else { return el().h(24.0) };
    col().px(16.0).py(16.0).child(
        row()
            .key("room-predecessor")
            .w_full()
            .gap(12.0)
            .padding(12.0)
            .center_y()
            .radius(8.0)
            .fill(t.bg_subtle_secondary)
            .child(icon(&icons::HISTORY, 20.0).color(t.icon_secondary))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .items_start()
                    .gap(2.0)
                    .child(text(tr!("This room is a continuation of another conversation.")).font(font::BODY_MD).color(t.text_primary).wrap())
                    .child(link(t, "room-predecessor-link", tr!("Click here to see older messages.")).on_press(move |s: &mut State| visit(s, predecessor.clone()))),
            ),
    )
}

fn link(t: &Theme, key: &str, label: &str) -> El {
    text(label).key(key).role("link").label(label).focusable(true).cursor(Cursor::Pointer).font(font::BODY_MD_MEDIUM).color(t.text_link)
}

/// Stops showing `room` after the user left it.
fn dismiss(s: &mut State, room: &str) {
    let Some(session) = s.session() else { return };
    let open = session.room.as_ref().is_some_and(|view| *view.id == *room);
    let space = session.space.as_deref() == Some(room);
    if session.features.room_settings.view.as_ref().is_some_and(|view| *view.room == *room) {
        close(s);
    }
    if open {
        s.send(Command::CloseRoom);
    }
    if space {
        spaces::select(s, None);
    }
}
