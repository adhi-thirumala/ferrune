//! Advanced: the room's ID and version, upgrading it, and the version before it.

use std::sync::Arc;

use ferrune_core::{Access, Permission, RoomConfig, RoomSettingsRequest, UpgradeStep, Upgraded};
use ferrune_l10n::{tr, trn};
use rune::{El, Tx, col, row, text};
use rune_kit::{Progress, Select, SelectAppearance, SelectOption};

use super::{RoomSettingsState, close, form_buttons, form_dialog, hint, locked, note, send, view_mut, visit};
use crate::{
    app::State,
    icons,
    theme::{Theme, font},
    ui::{
        settings::{description, fact, form_heading, section, toggle},
        spaces,
        widgets::{Kind, button, button_disabled, icon_button},
    },
};

const VERSION: &str = "room-upgrade-version";

/// The upgrade dialog.
pub struct UpgradeForm {
    pub version: Arc<str>,
    pub invite: bool,
    /// Who may join the new room, when that's what the upgrade is for.
    pub access: Option<Access>,
    /// How far the upgrade is, once started.
    pub step: Option<UpgradeStep>,
}

impl UpgradeForm {
    /// An upgrade to the version the server recommends.
    fn recommended(config: &RoomConfig) -> Option<Self> {
        let version = config.versions.as_ref()?.recommended.clone();
        // People can walk into a public room by themselves.
        Some(Self { version, invite: config.access != Access::Public, access: None, step: None })
    }

    /// An upgrade to a version that supports `access`, which the room's own doesn't.
    pub(super) fn for_access(config: &RoomConfig, access: Access) -> Option<Self> {
        let version = config.version_for(match &access {
            Access::Spaces { knock: true, .. } => |version| version.knock_spaces,
            Access::Spaces { .. } => |version| version.spaces,
            _ => |version| version.knock,
        })?;
        Some(Self { version: version.id.clone(), invite: true, access: Some(access), step: None })
    }
}

pub(super) fn view(config: &RoomConfig, t: &Theme) -> El {
    let is_space = config.is_space;
    let id = config.id.clone();
    let mut info = section(t, if is_space { tr!("Space information") } else { tr!("Room information") }).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(fact(t, tr!("Internal room ID"), &config.id).grow(1.0).shrink())
            .child(icon_button(t, "room-settings-copy-id", &icons::COPY, tr!("Copy the internal room ID"), 32.0).on_press(move |s: &mut State, tx: &mut Tx| {
                tx.copy(id.to_string());
                s.toast(tr!("Room ID copied"), false);
            })),
    );
    if let Some(predecessor) = config.predecessor.clone() {
        info = info.child(row().child(button(t, "room-settings-predecessor", if is_space { tr!("View older version of this space") } else { tr!("View older version of this room") }, Kind::Secondary, false).on_press(move |s: &mut State| {
            close(s);
            visit(s, predecessor.clone());
        })));
    }

    let mut version = section(t, tr!("Room version")).border_sides([0.0; 4], t.separator).child(fact(t, tr!("Room version"), &config.version));
    match &config.versions {
        None => version = version.child(hint(t, tr!("Checking for newer versions…"))),
        Some(versions) if versions.recommended == config.version => {
            version = version.child(description(t, if is_space { tr!("This space has the version your server recommends.") } else { tr!("This room has the version your server recommends.") }));
        }
        Some(versions) => {
            version = version.child(description(t, &tr!("Your server recommends version {version}.", version = versions.recommended)));
        }
    }
    if config.versions.is_some() && !config.tombstoned {
        let label = if is_space { tr!("Upgrade this space") } else { tr!("Upgrade this room") };
        let reason = locked(config, Permission::Upgrade);
        version = version
            .child(row().child(if reason.is_none() {
                button(t, "room-settings-upgrade", &label, Kind::Secondary, false).on_press(|s: &mut State| {
                    if let Some(view) = view_mut(s) {
                        view.upgrade = view.config.as_ref().and_then(UpgradeForm::recommended);
                    }
                })
            } else {
                button_disabled(t, "room-settings-upgrade", &label, false)
            }))
            .children(reason.as_deref().map(|reason| hint(t, reason)));
    }
    col().child(info).child(version)
}

fn close_upgrade(s: &mut State) {
    if let Some(view) = view_mut(s) {
        view.upgrade = None;
    }
}

pub(super) fn upgrade_dialog(state: &RoomSettingsState, t: &Theme, config: &RoomConfig, form: &UpgradeForm, layer: &mut Vec<El>) {
    let is_space = config.is_space;
    if let Some(step) = form.step {
        let (label, value) = match step {
            UpgradeStep::Creating => (if is_space { tr!("Upgrading the space…") } else { tr!("Upgrading the room…") }.to_owned(), None),
            UpgradeStep::Loading => (if is_space { tr!("Loading the new space…") } else { tr!("Loading the new room…") }.to_owned(), None),
            UpgradeStep::Inviting { done, total } => (
                trn!("Inviting people: {done} of {n}", "Inviting people: {done} of {n}", total, done),
                Some(done as f32 / total as f32),
            ),
            UpgradeStep::Spaces { done, total } => (
                trn!("Updating spaces: {done} of {n}", "Updating spaces: {done} of {n}", total, done),
                Some(done as f32 / total as f32),
            ),
        };
        let body = col()
            .gap(16.0)
            .child(form_heading(t, &tr!("Upgrading {room}", room = config.display_name), tr!("Keep Ferrune open until this is done.")))
            .child(Progress::new(value).label(label).color(t.bg_accent).build(&t.kit()));
        return form_dialog(t, "room-upgrade", 480.0, body, None, layer);
    }

    let versions = config.versions.as_ref().map(|versions| (&versions.recommended, &versions.available[..]));
    let (recommended, available) = versions.map_or((None, &[][..]), |(recommended, available)| (Some(recommended), available));
    let options = available.iter().rev().map(|version| {
        let label = if Some(&version.id) == recommended {
            tr!("Version {version} (recommended)", version = version.id)
        } else if version.stable {
            tr!("Version {version}", version = version.id)
        } else {
            tr!("Version {version} (unstable)", version = version.id)
        };
        let fits = match &form.access {
            Some(Access::Spaces { knock: true, .. }) => version.knock_spaces,
            Some(Access::Spaces { .. }) => version.spaces,
            Some(Access::Knock) => version.knock,
            _ => true,
        };
        SelectOption::new(version.id.as_ref(), label).disabled(!fits || version.id == config.version)
    });
    // One named in a command may not be on offer.
    let offered = available.iter().any(|version| version.id == form.version);
    let mut menu = Vec::new();
    let picker = Select::options(VERSION, options)
        .label(tr!("Room version"))
        .appearance(SelectAppearance::Field)
        .width(280.0)
        .menu_width(280.0)
        .current(Some(&form.version))
        .current_label((!offered).then(|| tr!("Version {version}", version = form.version)))
        .open(state.select.as_deref() == Some(VERSION))
        .on_toggle(|s: &mut State| super::roles::toggle_select(s, VERSION))
        .on_close(super::roles::close_select)
        .on_choose(|s: &mut State, version: &str, _: &mut Tx| {
            super::roles::close_select(s);
            if let Some(form) = view_mut(s).and_then(|view| view.upgrade.as_mut()) {
                form.version = Arc::from(version);
            }
        })
        .build(&t.kit(), &mut menu);

    let problem = if form.version == config.version {
        Some(if is_space {
            tr!("This space already has version {version}.", version = form.version)
        } else {
            tr!("This room already has version {version}.", version = form.version)
        }.to_owned())
    } else if config.versions.is_none() {
        Some(tr!("Checking what your server supports…").to_owned())
    } else {
        (!offered).then(|| tr!("Your server doesn't support version {version}.", version = form.version))
    };
    let intro = match &form.access {
        Some(Access::Spaces { .. }) => {
            if is_space {
                tr!("This upgrade will allow members of selected spaces access to this space without an invite.")
            } else {
                tr!("This upgrade will allow members of selected spaces access to this room without an invite.")
            }
        }
        Some(_) => {
            if is_space {
                tr!("This upgrade will allow people to ask to join this space.")
            } else {
                tr!("This upgrade will allow people to ask to join this room.")
            }
        }
        None => {
            if is_space {
                tr!("Upgrading a space is an advanced action and is usually recommended when a space is unstable due to bugs, missing features or security vulnerabilities.")
            } else {
                tr!("Upgrading a room is an advanced action and is usually recommended when a room is unstable due to bugs, missing features or security vulnerabilities.")
            }
        }
    };
    let submit = if !offered || form.version == config.version {
        button_disabled(t, "room-upgrade-submit", tr!("Upgrade"), true)
    } else {
        button(t, "room-upgrade-submit", tr!("Upgrade"), Kind::Primary, true).on_press(start)
    };
    let body = col()
        .gap(16.0)
        .child(form_heading(t, &tr!("Upgrade {room}", room = config.display_name), &intro))
        .child(note(t, &if is_space {
            tr!("Upgrading makes a new version of the space. All current messages stay in this archived one, and people have to join the new one.")
        } else {
            tr!("Upgrading makes a new version of the room. All current messages stay in this archived one, and people have to join the new one.")
        }))
        .child(col().gap(6.0).items_start().child(text(tr!("New version")).font(font::BODY_SM_MEDIUM).color(t.text_primary)).child(picker).children(problem.map(|problem| hint(t, &problem))))
        .child(toggle(t, "room-upgrade-invite", if is_space { tr!("Automatically invite members from this space to the new one") } else { tr!("Automatically invite members from this room to the new one") }, None, form.invite, true, |s, on, _| {
            if let Some(form) = view_mut(s).and_then(|view| view.upgrade.as_mut()) {
                form.invite = on;
            }
        }))
        .child(form_buttons(t, close_upgrade, submit));
    form_dialog(t, "room-upgrade", 480.0, body, Some(close_upgrade), layer);
    layer.append(&mut menu);
}

fn start(s: &mut State) {
    let Some(view) = view_mut(s) else { return };
    let Some(form) = view.upgrade.as_mut().filter(|form| form.step.is_none()) else { return };
    form.step = Some(UpgradeStep::Creating);
    let request = RoomSettingsRequest::Upgrade { room: view.room.clone(), version: form.version.clone(), invite: form.invite, access: form.access.clone() };
    send(s, request);
}

/// The upgrade ended: moves to the new room, or back to the form when there is none.
pub(super) fn upgraded(s: &mut State, room: &str, result: Result<Upgraded, String>, tx: &mut Tx) {
    let view = view_mut(s).filter(|view| *view.room == *room);
    let space = view.as_ref().and_then(|view| view.config.as_ref()).is_some_and(|config| config.is_space);
    let watching = view.is_some();
    match result {
        Ok(Upgraded { room, problems }) => {
            if watching {
                close(s);
                if space {
                    spaces::select(s, Some(room));
                } else {
                    s.open_room(room, tx);
                }
            }
            for problem in problems {
                s.toast(problem, true);
            }
        }
        Err(err) => {
            if let Some(form) = view.and_then(|view| view.upgrade.as_mut()) {
                form.step = None;
            }
            s.toast(tr!("Couldn't upgrade the room: {error}", error = err), true);
        }
    }
}
