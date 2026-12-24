//! The changes the settings dialog makes, one state event or request each.

use std::{path::PathBuf, sync::Arc};

use matrix_sdk::{
    Room,
    ruma::{
        OwnedRoomAliasId, RoomAliasId, RoomId, UserId,
        api::client::room::Visibility,
        events::{
            StateEventType,
            room::{
                guest_access::{GuestAccess, RoomGuestAccessEventContent},
                history_visibility::HistoryVisibility,
                join_rules::{AllowRule, JoinRule, Restricted},
                power_levels::RoomPowerLevelsEventContent,
            },
        },
    },
};
use serde_json::{Map, Value};

use super::{
    config::{Access, HistoryAccess, Permission, object},
    server_state,
};

/// A change in the settings dialog or the user info panel.
#[derive(Clone, Debug, PartialEq)]
pub enum RoomEdit {
    Name(String),
    Topic(String),
    /// Upload this image file as the room's avatar.
    Avatar(PathBuf),
    RemoveAvatar,
    /// Point an address on the user's server at the room: `name` or `#name:server`.
    AddAddress(String),
    RemoveAddress(Arc<str>),
    MainAddress(Option<Arc<str>>),
    /// Let anyone use an existing address of the room.
    PublishAddress(String),
    UnpublishAddress(Arc<str>),
    /// List the room in the server's public directory.
    Listed(bool),
    /// Turn on encryption, for good.
    Encrypt,
    Access(Access),
    History(HistoryAccess),
    Guests(bool),
    Level { permission: Permission, level: i64 },
    /// `None` gives the user the default role.
    Role { user: Arc<str>, level: Option<i64> },
    Unban(Arc<str>),
}

impl RoomEdit {
    /// What to tell the user when the edit fails.
    pub(super) fn failed(&self) -> &'static str {
        match self {
            Self::Name(_) => "Couldn't change the name",
            Self::Topic(_) => "Couldn't change the topic",
            Self::Avatar(_) | Self::RemoveAvatar => "Couldn't change the picture",
            Self::AddAddress(_) => "Couldn't add the address",
            Self::RemoveAddress(_) => "Couldn't remove the address",
            Self::MainAddress(_) => "Couldn't change the main address",
            Self::PublishAddress(_) => "Couldn't publish the address",
            Self::UnpublishAddress(_) => "Couldn't unpublish the address",
            Self::Listed(_) => "Couldn't change the room directory",
            Self::Encrypt => "Couldn't turn on encryption",
            Self::Access(_) => "Couldn't change who can join",
            Self::History(_) => "Couldn't change who can read the history",
            Self::Guests(_) => "Couldn't change guest access",
            Self::Level { .. } => "Couldn't change the permission",
            Self::Role { .. } => "Couldn't change the role",
            Self::Unban(_) => "Couldn't unban the user",
        }
    }
}

pub(super) async fn apply(room: &Room, edit: RoomEdit) -> Result<(), String> {
    let client = room.client();
    let done = match edit {
        RoomEdit::Name(name) => room.set_name(name.trim().to_owned()).await.map(drop),
        RoomEdit::Topic(topic) => room.set_room_topic(topic.trim()).await.map(drop),
        RoomEdit::Avatar(path) => {
            let data = tokio::fs::read(&path).await.map_err(|err| err.to_string())?;
            let mime = mime_guess::from_path(&path).first_or_octet_stream();
            room.upload_avatar(&mime, data, None).await.map(drop)
        }
        RoomEdit::RemoveAvatar => room.remove_avatar().await.map(drop),
        RoomEdit::AddAddress(address) => {
            let alias = local_alias(&address, room.own_user_id())?;
            if !client.is_room_alias_available(&alias).await.map_err(|err| err.to_string())? {
                return Err(format!("{alias} is already in use"));
            }
            client.create_room_alias(&alias, room.room_id()).await.map_err(Into::into)
        }
        RoomEdit::RemoveAddress(address) => {
            let alias = RoomAliasId::parse(&*address).map_err(|err| err.to_string())?;
            unpublish(room, &address).await?;
            client.remove_room_alias(&alias).await.map_err(Into::into)
        }
        RoomEdit::MainAddress(address) => {
            return patch(room, StateEventType::RoomCanonicalAlias, |content| match address {
                Some(address) => drop(content.insert("alias".to_owned(), Value::from(&*address))),
                None => drop(content.remove("alias")),
            })
            .await;
        }
        RoomEdit::PublishAddress(address) => {
            let alias = local_alias(&address, room.own_user_id())?;
            let target = client.resolve_room_alias(&alias).await.map_err(|err| err.to_string())?.room_id;
            if target != room.room_id() {
                return Err(format!("{alias} leads to another room"));
            }
            return patch(room, StateEventType::RoomCanonicalAlias, |content| {
                let alts = content.entry("alt_aliases").or_insert_with(|| Value::Array(Vec::new()));
                if let Some(alts) = alts.as_array_mut()
                    && !alts.iter().any(|alt| alt == alias.as_str())
                {
                    alts.push(Value::from(alias.as_str()));
                }
            })
            .await;
        }
        RoomEdit::UnpublishAddress(address) => {
            return patch(room, StateEventType::RoomCanonicalAlias, |content| remove_alt(content, &address)).await;
        }
        RoomEdit::Listed(listed) => {
            let visibility = if listed { Visibility::Public } else { Visibility::Private };
            room.privacy_settings().update_room_visibility(visibility).await
        }
        RoomEdit::Encrypt => room.enable_encryption().await,
        RoomEdit::Access(access) => {
            let rule = join_rule(&access, room.join_rule().as_ref())?;
            room.privacy_settings().update_join_rule(rule).await
        }
        RoomEdit::History(history) => {
            let visibility = match history {
                HistoryAccess::Anyone => HistoryVisibility::WorldReadable,
                HistoryAccess::Shared => HistoryVisibility::Shared,
                HistoryAccess::Invited => HistoryVisibility::Invited,
                HistoryAccess::Joined => HistoryVisibility::Joined,
                HistoryAccess::Other => return Err("the rule isn't known".into()),
            };
            room.privacy_settings().update_room_history_visibility(visibility).await
        }
        RoomEdit::Guests(allowed) => {
            let access = if allowed { GuestAccess::CanJoin } else { GuestAccess::Forbidden };
            room.send_state_event(RoomGuestAccessEventContent::new(access)).await.map(drop)
        }
        RoomEdit::Level { permission, level } => {
            return patch_levels(room, |content| permission.write(content, level)).await;
        }
        RoomEdit::Role { user, level } => return patch_levels(room, |content| set_role(content, &user, level)).await,
        RoomEdit::Unban(user) => {
            let user = UserId::parse(&*user).map_err(|err| err.to_string())?;
            room.unban_user(&user, None).await
        }
    };
    done.map_err(|err| err.to_string())
}

/// Changes one state event starting from the server's copy, keeping everything `change`
/// doesn't touch, known to this client or not.
async fn patch(room: &Room, kind: StateEventType, change: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    let mut content = server_state(room, kind.clone()).await?.unwrap_or_default();
    change(&mut content);
    room.send_state_event_raw(&kind.to_string(), "", Value::Object(content)).await.map(drop).map_err(|err| err.to_string())
}

async fn patch_levels(room: &Room, change: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    let kind = StateEventType::RoomPowerLevels;
    let mut content = match server_state(room, kind.clone()).await? {
        Some(content) => content,
        // Without the event the room's creator is its admin; writing one has to say so.
        None => {
            let content = RoomPowerLevelsEventContent::try_from(room.power_levels_or_default().await).map_err(|err| err.to_string())?;
            match serde_json::to_value(content) {
                Ok(Value::Object(content)) => content,
                _ => Map::new(),
            }
        }
    };
    change(&mut content);
    room.send_state_event_raw(&kind.to_string(), "", Value::Object(content)).await.map(drop).map_err(|err| err.to_string())
}

fn set_role(content: &mut Map<String, Value>, user: &str, level: Option<i64>) {
    let default = content.get("users_default").and_then(Value::as_i64).unwrap_or(0);
    let users = object(content, "users");
    match level.filter(|level| *level != default) {
        Some(level) => drop(users.insert(user.to_owned(), level.into())),
        None => drop(users.remove(user)),
    }
}

/// Stops publishing `address` if the room does.
async fn unpublish(room: &Room, address: &str) -> Result<(), String> {
    let kind = StateEventType::RoomCanonicalAlias;
    let Some(mut content) = server_state(room, kind.clone()).await? else { return Ok(()) };
    let before = content.clone();
    if content.get("alias").and_then(Value::as_str) == Some(address) {
        content.remove("alias");
    }
    remove_alt(&mut content, address);
    if content == before {
        return Ok(());
    }
    room.send_state_event_raw(&kind.to_string(), "", Value::Object(content)).await.map(drop).map_err(|err| err.to_string())
}

fn remove_alt(content: &mut Map<String, Value>, address: &str) {
    if let Some(alts) = content.get_mut("alt_aliases").and_then(Value::as_array_mut) {
        alts.retain(|alt| alt != address);
    }
}

/// The alias meant by `name`, `#name` or `#name:server`; without a server it's the user's own.
fn local_alias(address: &str, own: &UserId) -> Result<OwnedRoomAliasId, String> {
    let address = address.trim().trim_start_matches('#');
    let full = if address.contains(':') { format!("#{address}") } else { format!("#{address}:{}", own.server_name()) };
    let alias = RoomAliasId::parse(&full).map_err(|_| format!("{full} isn't an address like #name:{}", own.server_name()))?;
    if alias.alias().is_empty() || alias.alias().contains(char::is_whitespace) {
        return Err("an address can't be empty or contain spaces".into());
    }
    Ok(alias)
}

/// The join rule for `access`, keeping conditions in the `current` one that aren't about spaces.
pub(super) fn join_rule(access: &Access, current: Option<&JoinRule>) -> Result<JoinRule, String> {
    let (spaces, knock) = match access {
        Access::Invite => return Ok(JoinRule::Invite),
        Access::Knock => return Ok(JoinRule::Knock),
        Access::Public => return Ok(JoinRule::Public),
        Access::Other => return Err("the rule isn't known".into()),
        Access::Spaces { spaces, knock } => (spaces, *knock),
    };
    let mut allow = spaces
        .iter()
        .map(|space| RoomId::parse(&**space).map(AllowRule::room_membership))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| err.to_string())?;
    if let Some(JoinRule::Restricted(rule) | JoinRule::KnockRestricted(rule)) = current {
        allow.extend(rule.allow.iter().filter(|rule| !matches!(rule, AllowRule::RoomMembership(_))).cloned());
    }
    // Nobody could use a rule without conditions.
    Ok(match (allow.is_empty(), knock) {
        (true, false) => JoinRule::Invite,
        (true, true) => JoinRule::Knock,
        (false, false) => JoinRule::Restricted(Restricted::new(allow)),
        (false, true) => JoinRule::KnockRestricted(Restricted::new(allow)),
    })
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::user_id;
    use serde_json::json;

    use super::*;

    fn content(value: Value) -> Map<String, Value> {
        value.as_object().expect("an object").clone()
    }

    #[test]
    fn a_role_change_keeps_everything_else_in_the_event() {
        let mut levels = content(json!({
            "users": { "@admin:x": 100, "@mod:x": 50 },
            "users_default": 10,
            "events": { "org.example.custom": 70 },
            "notifications": { "room": 20, "org.example": 5 },
        }));
        set_role(&mut levels, "@new:x", Some(50));
        set_role(&mut levels, "@mod:x", None);
        // The default level is the absence of a role, however it was picked.
        set_role(&mut levels, "@admin:x", Some(10));
        assert_eq!(Value::Object(levels), json!({
            "users": { "@new:x": 50 },
            "users_default": 10,
            "events": { "org.example.custom": 70 },
            "notifications": { "room": 20, "org.example": 5 },
        }));
    }

    #[test]
    fn permissions_write_where_servers_read_them() {
        let mut levels = Map::new();
        Permission::Kick.write(&mut levels, 60);
        Permission::NotifyRoom.write(&mut levels, 100);
        Permission::Name.write(&mut levels, 50);
        Permission::SpaceChild.write(&mut levels, 75);
        Permission::SendReactions.write(&mut levels, 0);
        assert_eq!(Value::Object(levels), json!({
            "kick": 60,
            "notifications": { "room": 100 },
            "events": { "m.room.name": 50, "m.space.child": 75, "m.reaction": 0 },
        }));
    }

    #[test]
    fn addresses_may_leave_out_the_server() {
        let own = user_id!("@alice:example.org");
        for typed in ["team", "#team", " #team:example.org "] {
            assert_eq!(local_alias(typed, own).unwrap(), "#team:example.org", "{typed}");
        }
        assert_eq!(local_alias("#team:other.org", own).unwrap(), "#team:other.org");
        for typed in ["", "#", "two words", "#:example.org"] {
            assert!(local_alias(typed, own).is_err(), "{typed:?}");
        }
    }

    #[test]
    fn space_access_keeps_unknown_conditions_and_never_locks_everyone_out() {
        let current: JoinRule = serde_json::from_value(json!({
            "join_rule": "restricted",
            "allow": [{ "type": "m.room_membership", "room_id": "!old:x" }, { "type": "org.example.rule", "key": 1 }],
        }))
        .unwrap();
        let access = |spaces: &[&str], knock| Access::Spaces { spaces: spaces.iter().map(|s| Arc::from(*s)).collect(), knock };
        let rule = join_rule(&access(&["!new:x"], true), Some(&current)).unwrap();
        assert_eq!(serde_json::to_value(&rule).unwrap(), json!({
            "join_rule": "knock_restricted",
            "allow": [{ "type": "m.room_membership", "room_id": "!new:x" }, { "type": "org.example.rule", "key": 1 }],
        }));
        assert_eq!(join_rule(&access(&[], false), None).unwrap().as_str(), "invite");
        assert_eq!(join_rule(&access(&[], true), None).unwrap().as_str(), "knock");
    }
}
