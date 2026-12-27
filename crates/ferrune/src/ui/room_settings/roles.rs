//! Roles & permissions: who has which role, who is banned, and the role each action takes. The
//! user info panel picks roles with the same dropdown.

use std::sync::Arc;

use ferrune_core::{Permission, Power, RoomConfig, RoomEdit, RoomSettingsRequest, UserInfo};
use ferrune_l10n::{Msg, msg, tr};
use rune::{El, TextEdit, Tx, col, row, text};
use rune_kit::{Select, SelectAppearance, SelectOption};

use super::{Confirm, RoomSettingsState, SettingsView, confirm, edit, edit_room, hint, locked, send, state_mut, view_mut};
use crate::{
    app::{Session, State},
    theme::{Theme, font},
    ui::{
        room_info::Panel,
        settings::{description, section},
        widgets::{Kind, avatar, button, button_disabled, field},
    },
};

const ADMIN: i64 = 100;
const MODERATOR: i64 = 50;
/// The level newer room versions reserve for replacing the room, above every admin.
const OWNER: i64 = 150;
/// The dropdown entry that asks for a number; not a number itself.
const CUSTOM: &str = "custom";
/// The key of the user info panel's dropdown.
const PANEL: &str = "user-role";

/// What a role dropdown sets the level of.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Permission(Permission),
    User { room: Arc<str>, id: Arc<str>, name: Arc<str>, is_self: bool },
}

/// A power level being typed under the dropdown with this key.
pub struct CustomLevel {
    pub key: String,
    pub target: Target,
    pub level: TextEdit,
    /// The user's own standing, which caps the level.
    pub own: Power,
    /// What the dropdown stood at, and the level of users without a role.
    pub current: i64,
    pub default: i64,
}

/// One dropdown: its key, what it's for, where it stands and what the user may pick.
struct Role {
    key: String,
    label: String,
    target: Target,
    current: i64,
    /// What "Default" means here.
    default: i64,
    own: Power,
    enabled: bool,
}

fn role_name(level: i64) -> String {
    match level {
        OWNER => tr!(ctx: "role", "Owner").to_owned(),
        ADMIN => tr!(ctx: "role", "Admin").to_owned(),
        MODERATOR => tr!(ctx: "role", "Moderator").to_owned(),
        level => tr!(ctx: "role", "Custom ({level})", level),
    }
}

#[test]
fn an_explicit_zero_outside_the_default_options_is_custom() {
    assert_eq!(role_name(0), "Custom (0)");
}

/// Who may use a control that asks for `level`.
pub fn needs(level: i64) -> String {
    match level {
        ADMIN => tr!("Only admins can change this.").to_owned(),
        MODERATOR => tr!("Only moderators and admins can change this.").to_owned(),
        level => tr!("You need a power level of {level} to change this.", level),
    }
}

pub(super) fn toggle_select(s: &mut State, key: &str) {
    if let Some(state) = state_mut(s) {
        state.select = if state.select.as_deref() == Some(key) { None } else { Some(key.to_owned()) };
    }
}

pub(super) fn close_select(s: &mut State) {
    if let Some(state) = state_mut(s) {
        state.select = None;
    }
}

impl Role {
    fn select(self, state: &RoomSettingsState) -> Select {
        let Role { key, label, target, current, default, own, enabled } = self;
        let mut levels = vec![ADMIN, MODERATOR, default];
        if current == OWNER {
            levels.push(OWNER);
        }
        levels.sort_unstable_by(|a, b| b.cmp(a));
        levels.dedup();
        let known = levels.contains(&current);
        let options = levels
            .into_iter()
            .map(|level| {
                let name = if level == default { tr!(ctx: "role", "Default").to_owned() } else { role_name(level) };
                SelectOption::new(level.to_string(), name).disabled(!own.reaches(level))
            })
            .chain([SelectOption::new(CUSTOM, tr!(ctx: "role", "Custom level…"))]);
        let id = current.to_string();
        let mut select = Select::options(key.clone(), options)
            .label(label)
            .appearance(SelectAppearance::Field)
            .width(180.0)
            .menu_width(180.0)
            .current(Some(&id))
            .disabled(!enabled)
            .open(state.select.as_deref() == Some(&*key));
        if !known {
            select = select.current_label(Some(role_name(current)));
        }
        let toggled = key.clone();
        select.on_toggle(move |s: &mut State| toggle_select(s, &toggled)).on_close(close_select).on_choose(move |s: &mut State, choice: &str, tx: &mut Tx| {
            close_select(s);
            let Some(state) = state_mut(s) else { return };
            state.custom = None;
            match choice.parse::<i64>() {
                Ok(level) => set_level(s, &target, level, current, default, own),
                Err(_) => {
                    // Selected, so typing replaces it.
                    let mut level = TextEdit::new(current.to_string());
                    level.set_selection(0, level.text.len());
                    state.custom = Some(CustomLevel { key: key.clone(), target: target.clone(), level, own, current, default });
                    tx.focus("room-custom-level", true);
                }
            }
        })
    }
}

/// Makes a pick, asking first when the user couldn't take it back.
fn set_level(s: &mut State, target: &Target, level: i64, current: i64, default: i64, own: Power) {
    if level == current {
        return;
    }
    let (room, id, name, is_self) = match target {
        Target::Permission(permission) => return edit(s, RoomEdit::Level { permission: *permission, level }),
        Target::User { room, id, name, is_self } => (room.clone(), id.clone(), name, *is_self),
    };
    let edit = RoomEdit::Role { user: id, level: (level != default).then_some(level) };
    if is_self {
        let body = tr!("You will not be able to undo this change as you are demoting yourself. If you are the last privileged user in the room, it will be impossible to regain privileges.");
        confirm(s, Some(Confirm { title: tr!("Demote yourself?").into(), body: body.into(), action: tr!("Demote"), room, edit }));
    } else if own == Power::Level(level) {
        let body = tr!("You will not be able to undo this change as you are promoting {name} to have the same power level as yourself.", name = name.as_ref());
        confirm(s, Some(Confirm { title: tr!("Promote {name}?", name = name.as_ref()), body, action: tr!("Promote"), room, edit }));
    } else {
        edit_room(s, room, edit);
    }
}

/// The number field under the dropdown `key`, while a custom level is typed there.
fn custom_level(t: &Theme, state: &RoomSettingsState, key: &str) -> Option<El> {
    let custom = state.custom.as_ref().filter(|custom| custom.key == key)?;
    let level = custom.level.text.trim().parse::<i64>().ok();
    let allowed = level.is_some_and(|level| custom.own.reaches(level));
    let submit = if allowed {
        button(t, "room-custom-level-set", tr!("Set"), Kind::Primary, false).on_press(submit_custom)
    } else {
        button_disabled(t, "room-custom-level-set", tr!("Set"), false)
    };
    let input = field(t, "room-custom-level", &custom.level, tr!("Power level"), font::BODY_MD)
        .w(120.0)
        .invalid(!allowed)
        .on_edit_opt(|s: &mut State| state_mut(s)?.custom.as_mut().map(|custom| &mut custom.level))
        .on_submit(submit_custom);
    let cancel = button(t, "room-custom-level-cancel", tr!("Cancel"), Kind::Tertiary, false).on_press(|s: &mut State| {
        if let Some(state) = state_mut(s) {
            state.custom = None;
        }
    });
    let problem = match level {
        None => Some(tr!("Enter a whole number.")),
        Some(_) if !allowed => Some(tr!("You can't set a level higher than your own.")),
        Some(_) => None,
    };
    Some(
        col()
            .w_full()
            .gap(4.0)
            .items_end()
            .pb(8.0)
            .child(row().gap(8.0).center_y().justify_end().child(input).child(submit).child(cancel))
            .children(problem.map(|problem| hint(t, problem))),
    )
}

fn submit_custom(s: &mut State, _: &mut Tx) {
    let Some(state) = state_mut(s) else { return };
    let Some(custom) = &state.custom else { return };
    let Some(level) = custom.level.text.trim().parse::<i64>().ok().filter(|level| custom.own.reaches(*level)) else { return };
    let Some(CustomLevel { target, own, current, default, .. }) = state.custom.take() else { return };
    set_level(s, &target, level, current, default, own);
}

pub(super) fn view(s: &State, state: &RoomSettingsState, view: &SettingsView, config: &RoomConfig, t: &Theme, menus: &mut Vec<El>) -> El {
    let default = config.levels.get(Permission::DefaultRole);
    let reason = locked(config, Permission::PowerLevels);
    let mut user_row = |id: &Arc<str>, name: &Arc<str>, media, power: Power, is_self, can_change| {
        let key = format!("room-role-{id}");
        let control = match power {
            Power::Creator => text(tr!(ctx: "role", "Owner")).font(font::BODY_MD).color(t.text_secondary).help(tr!("People who created the room have every permission, for good.")),
            Power::Level(current) => Role {
                key: key.clone(),
                label: tr!("Role of {name}", name = name.as_ref()),
                target: Target::User { room: config.id.clone(), id: id.clone(), name: name.clone(), is_self },
                current,
                default,
                own: config.power,
                enabled: can_change,
            }
            .select(state)
            .build(&t.kit(), menus),
        };
        col().w_full().child(person(s, t, id, name, media, id).child(control)).children(custom_level(t, state, &key))
    };

    // Below the default role is what other apps call muted.
    let (privileged, muted): (Vec<_>, Vec<_>) = config.users.iter().partition(|user| user.power > Power::Level(default));
    let mut people = section(t, tr!("Privileged users")).children(reason.as_deref().map(|reason| hint(t, reason)));
    if privileged.is_empty() {
        people = people.child(description(t, if config.is_space { tr!("No users have specific privileges in this space.") } else { tr!("No users have specific privileges in this room.") }));
    }
    people = people.children(privileged.iter().map(|u| user_row(&u.id, &u.name, u.avatar.as_ref(), u.power, u.is_self, u.can_change)));
    if reason.is_none() {
        let search = field(t, "room-role-search", &view.member, tr!("Give someone else a role: name or user ID"), font::BODY_MD)
            .on_edit_opt(|s: &mut State| view_mut(s).map(|view| &mut view.member))
            .on_input_change(|s: &mut State, _: &mut Tx| {
                let Some(view) = view_mut(s) else { return };
                let (room, query) = (view.room.clone(), view.member.text.trim().to_owned());
                if query.is_empty() {
                    view.found = Box::new([]);
                } else {
                    send(s, RoomSettingsRequest::FindMembers { room, query });
                }
            });
        // Those with a role are listed above.
        let found = view.found.iter().filter(|member| !config.users.iter().any(|user| user.id == member.user_id));
        people = people
            .child(search)
            .children(found.map(|m| user_row(&m.user_id, &m.name, m.avatar.as_ref(), Power::Level(default), false, config.power > Power::Level(default))));
    }
    let mut body = col().child(people);
    if !muted.is_empty() {
        body = body.child(
            section(t, tr!("Muted users")).children(muted.iter().map(|u| user_row(&u.id, &u.name, u.avatar.as_ref(), u.power, u.is_self, u.can_change))),
        );
    }
    body.child(banned(s, config, t)).child(permissions(state, config, t, menus))
}

/// The start of a line about a person; what can be done goes at its end.
fn person(s: &State, t: &Theme, id: &str, name: &str, media: Option<&ferrune_core::vm::MediaRef>, detail: &str) -> El {
    row().w_full().gap(12.0).py(4.0).center_y().child(avatar(s, t, id, name, media, 32.0)).child(
        col()
            .grow(1.0)
            .shrink()
            .child(text(name).font(font::BODY_MD_MEDIUM).color(t.text_primary).truncate())
            .child(text(detail).font(font::BODY_SM).color(t.text_secondary).truncate()),
    )
}

fn banned(s: &State, config: &RoomConfig, t: &Theme) -> El {
    let mut list = section(t, tr!("Banned users"));
    if config.banned.is_empty() {
        return list.child(description(t, tr!("Nobody is banned.")));
    }
    let level = config.levels.get(Permission::Ban).max(config.levels.get(Permission::Kick));
    if !config.power.reaches(level) {
        list = list.child(hint(t, &needs(level)));
    }
    list.children(config.banned.iter().map(|user| {
        let id = user.id.clone();
        let detail = match &user.reason {
            Some(reason) => tr!("Banned by {by}: {reason}", by = user.by.as_ref(), reason = reason.as_ref()),
            None => tr!("Banned by {by}", by = user.by.as_ref()),
        };
        let unban = format!("room-unban-{}", user.id);
        person(s, t, &user.id, &user.name, user.avatar.as_ref(), &detail).child(if user.can_unban {
            button(t, &unban, tr!("Unban"), Kind::Secondary, false).on_press(move |s: &mut State| edit(s, RoomEdit::Unban(id.clone())))
        } else {
            button_disabled(t, &unban, tr!("Unban"), false)
        })
    }))
}

/// What a permission is called, or `None` where it has no meaning.
fn permission_label(permission: Permission, space: bool) -> Option<Msg> {
    Some(match permission {
        Permission::DefaultRole => msg!("Default role"),
        Permission::SendMessages if space => return None,
        Permission::SendMessages => msg!("Send messages"),
        Permission::SendReactions if space => return None,
        Permission::SendReactions => msg!("Send reactions"),
        Permission::RedactOwn if space => return None,
        Permission::RedactOwn => msg!("Remove messages sent by me"),
        Permission::Redact if space => return None,
        Permission::Redact => msg!("Remove messages sent by others"),
        Permission::NotifyRoom if space => return None,
        Permission::NotifyRoom => msg!("Notify everyone"),
        Permission::Calls if space => return None,
        Permission::Calls => msg!("Start and join calls"),
        Permission::Invite => msg!("Invite users"),
        Permission::Kick => msg!("Remove users"),
        Permission::Ban => msg!("Ban users"),
        Permission::ChangeSettings => msg!("Change settings"),
        Permission::Name if space => msg!("Change space name"),
        Permission::Name => msg!("Change room name"),
        Permission::Avatar if space => msg!("Change space avatar"),
        Permission::Avatar => msg!("Change room avatar"),
        Permission::Topic if space => msg!("Change description"),
        Permission::Topic => msg!("Change topic"),
        Permission::MainAddress if space => msg!("Change main address for the space"),
        Permission::MainAddress => msg!("Change main address for the room"),
        Permission::JoinRule => msg!("Change who can join"),
        Permission::GuestAccess => msg!("Change guest access"),
        Permission::History => msg!("Change history visibility"),
        Permission::Encryption if space => return None,
        Permission::Encryption => msg!("Enable room encryption"),
        Permission::Pins if space => return None,
        Permission::Pins => msg!("Manage pinned messages"),
        Permission::Widgets if space => return None,
        Permission::Widgets => msg!("Modify widgets"),
        Permission::SpaceChild if space => msg!("Manage rooms in this space"),
        Permission::SpaceChild => return None,
        Permission::PowerLevels => msg!("Change permissions"),
        Permission::ServerAcl => msg!("Change server access rules"),
        Permission::Upgrade if space => msg!("Upgrade the space"),
        Permission::Upgrade => msg!("Upgrade the room"),
    })
}

fn permissions(state: &RoomSettingsState, config: &RoomConfig, t: &Theme, menus: &mut Vec<El>) -> El {
    let mut list = section(t, tr!("Permissions"))
        .border_sides([0.0; 4], t.separator)
        .child(description(t, if config.is_space {
            tr!("Select the roles required to change various parts of the space.")
        } else {
            tr!("Select the roles required to change various parts of the room.")
        }))
        .children(locked(config, Permission::PowerLevels).map(|reason| hint(t, &reason)));
    for permission in Permission::ALL {
        let Some(label) = permission_label(permission, config.is_space) else { continue };
        let label = label.tr();
        let key = format!("room-permission-{permission:?}");
        let current = config.levels.get(permission);
        let control = Role {
            key: key.clone(),
            label: label.to_owned(),
            target: Target::Permission(permission),
            current,
            default: 0,
            own: config.power,
            enabled: config.can_set(permission),
        }
        .select(state)
        .build(&t.kit(), menus);
        let mut line = row().w_full().gap(12.0).center_y().child(text(label).font(font::BODY_MD_MEDIUM).color(t.text_primary).wrap().grow(1.0).shrink()).child(control);
        if config.can(Permission::PowerLevels) && !config.can(permission) {
            line = line.help(needs(current));
        }
        list = list.child(line).children(custom_level(t, state, &key));
    }
    list
}

fn panel_role(user: &UserInfo, current: i64) -> Role {
    Role {
        key: PANEL.to_owned(),
        label: tr!("Role of {name}", name = user.name.as_ref()),
        target: Target::User { room: user.room.clone(), id: user.user_id.clone(), name: user.name.clone(), is_self: user.is_self },
        current,
        default: user.default_level,
        own: user.own_power,
        enabled: user.can_change_role,
    }
}

/// The user info panel's role line. The dropdown itself is drawn by [`user_panel_overlay`].
pub fn user_panel_line(t: &Theme, session: &Session, user: &UserInfo) -> El {
    let state = &session.features.room_settings;
    let line = row().w_full().px(16.0).py(8.0).gap(12.0).center_y().child(text(tr!("Role")).font(font::BODY_MD_MEDIUM).color(t.text_primary).grow(1.0));
    let Power::Level(current) = user.power else {
        return line.child(text(tr!(ctx: "role", "Owner")).font(font::BODY_MD).color(t.text_secondary)).help(tr!("People who created the room have every permission, for good."));
    };
    let mut column = col().w_full().child(line.child(panel_role(user, current).select(state).build_trigger(&t.kit())));
    if !user.can_change_role {
        column = column.child(hint(t, tr!("You can't change this person's role.")).px(16.0));
    }
    column.children(custom_level(t, state, PANEL).map(|custom| custom.px(16.0)))
}

pub(super) fn user_panel_overlay(session: &Session, state: &RoomSettingsState, t: &Theme, layer: &mut Vec<El>) {
    let Some(right) = session.room.as_ref().map(|room| &room.right) else { return };
    if let (Panel::User(_), Some(user)) = (&right.open, &right.user)
        && let Power::Level(current) = user.power
    {
        panel_role(user, current).select(state).build_overlay(&t.kit(), layer);
    }
}
