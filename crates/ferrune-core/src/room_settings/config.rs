//! A room's settings as the dialog shows them.

use std::{cmp::Reverse, sync::Arc};

use matrix_sdk::{
    Room, RoomMemberships,
    ruma::{
        OwnedRoomId, UserId,
        api::client::{
            discovery::get_capabilities::v3::RoomVersionStability,
            room::{Visibility, aliases},
        },
        events::{
            MessageLikeEventType, StateEventType,
            room::{
                history_visibility::HistoryVisibility,
                join_rules::{AllowRule, JoinRule},
                power_levels::{RoomPowerLevels, UserPowerLevel},
            },
            space::child::SpaceChildEventContent,
        },
    },
};
use matrix_sdk_base::deserialized_responses::MemberEvent;
use serde_json::{Map, Value};
use tracing::warn;

use super::{predecessor, server_state};
use crate::{
    convert::notify_mode,
    vm::{MediaRef, NotifyMode, RoomLink},
};

/// A room's settings, with what the user may change.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomConfig {
    pub id: Arc<str>,
    /// What the room is called in the room list, made up from its members if it has no name.
    pub display_name: Arc<str>,
    pub name: Option<Arc<str>>,
    pub topic: Option<Arc<str>>,
    pub avatar: Option<MediaRef>,
    pub is_space: bool,
    pub encrypted: bool,
    /// The room was replaced by another version, so nothing in it matters any more.
    pub tombstoned: bool,

    pub main_address: Option<Arc<str>>,
    /// Addresses besides the main one that anyone may use.
    pub alt_addresses: Box<[Arc<str>]>,
    /// The addresses on the user's own server, once fetched.
    pub local_addresses: Option<Box<[Arc<str>]>>,
    /// Whether the user's server lists the room in its directory, once fetched.
    pub listed: Option<bool>,
    /// The user's own server.
    pub server: Arc<str>,

    pub access: Access,
    /// The spaces the user can give access to, and any others that have it.
    pub spaces: Box<[SpaceOption]>,
    /// Whether the room's version knows about asking to join, access through a space, and both
    /// together.
    pub supports_knock: bool,
    pub supports_spaces: bool,
    pub supports_knock_spaces: bool,
    pub history: HistoryAccess,
    /// Whether guests may join, once fetched.
    pub guests: Option<bool>,

    /// The user's own standing.
    pub power: Power,
    pub levels: Levels,
    /// Everyone whose level isn't the default one, highest first.
    pub users: Box<[RoomUser]>,
    pub banned: Box<[BannedUser]>,

    pub notify: NotifyMode,
    pub favourite: bool,
    pub low_priority: bool,

    pub version: Arc<str>,
    /// What the server can upgrade to, once fetched.
    pub versions: Option<RoomVersions>,
    pub predecessor: Option<RoomLink>,
}

impl RoomConfig {
    /// Whether the user's level is enough for `permission`.
    pub fn can(&self, permission: Permission) -> bool {
        self.power.reaches(self.levels.get(permission))
    }

    /// Whether the user may set `permission` to another level: they need its current level
    /// themselves.
    pub fn can_set(&self, permission: Permission) -> bool {
        self.can(Permission::PowerLevels) && self.can(permission)
    }

    /// The version to offer when the room's own can't do what the user wants: the server's
    /// recommended one if it `supports` it, else the newest stable one that does.
    pub fn version_for(&self, supports: fn(&RoomVersion) -> bool) -> Option<&RoomVersion> {
        let versions = self.versions.as_ref()?;
        let recommended = versions.available.iter().find(|v| v.id == versions.recommended);
        recommended.filter(|v| supports(v)).or_else(|| versions.available.iter().rev().find(|v| v.stable && supports(v)))
    }
}

/// Who can join a room.
#[derive(Clone, Debug, PartialEq)]
pub enum Access {
    Invite,
    /// Anyone may ask to join.
    Knock,
    Public,
    /// Members of these spaces; `knock` lets everyone else ask to join.
    Spaces { spaces: Box<[Arc<str>]>, knock: bool },
    /// A rule this client doesn't know.
    Other,
}

impl Access {
    fn of(rule: Option<&JoinRule>) -> Self {
        let spaces = |allow: &[AllowRule]| {
            allow
                .iter()
                .filter_map(|rule| match rule {
                    AllowRule::RoomMembership(membership) => Some(Arc::from(membership.room_id.as_str())),
                    _ => None,
                })
                .collect()
        };
        match rule {
            Some(JoinRule::Public) => Access::Public,
            Some(JoinRule::Knock) => Access::Knock,
            Some(JoinRule::Restricted(rule)) => Access::Spaces { spaces: spaces(&rule.allow), knock: false },
            Some(JoinRule::KnockRestricted(rule)) => Access::Spaces { spaces: spaces(&rule.allow), knock: true },
            // A room without the event is invite only.
            Some(JoinRule::Invite) | None => Access::Invite,
            Some(_) => Access::Other,
        }
    }
}

/// Which of a room's messages people can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryAccess {
    /// Anyone, member or not.
    Anyone,
    /// Members, everything sent since this was chosen.
    Shared,
    /// Members, everything since they were invited.
    Invited,
    /// Members, everything since they joined.
    Joined,
    Other,
}

impl From<HistoryVisibility> for HistoryAccess {
    fn from(visibility: HistoryVisibility) -> Self {
        match visibility {
            HistoryVisibility::WorldReadable => Self::Anyone,
            HistoryVisibility::Shared => Self::Shared,
            HistoryVisibility::Invited => Self::Invited,
            HistoryVisibility::Joined => Self::Joined,
            _ => Self::Other,
        }
    }
}

/// A space whose members can be let in.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceOption {
    pub id: Arc<str>,
    /// `None` when the user isn't in it.
    pub name: Option<Arc<str>>,
    pub avatar: Option<MediaRef>,
    /// The space contains the room.
    pub parent: bool,
}

/// A user's standing in a room.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Power {
    Level(i64),
    /// A creator of a version 12 or later room: above every level, for good.
    Creator,
}

impl Power {
    pub fn reaches(self, level: i64) -> bool {
        self >= Power::Level(level)
    }
}

impl From<UserPowerLevel> for Power {
    fn from(level: UserPowerLevel) -> Self {
        match level {
            UserPowerLevel::Int(level) => Power::Level(level.into()),
            _ => Power::Creator,
        }
    }
}

/// A user with a role of their own.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomUser {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
    pub power: Power,
    pub is_self: bool,
    pub can_change: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BannedUser {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
    pub reason: Option<Arc<str>>,
    /// Who banned them.
    pub by: Arc<str>,
    pub can_unban: bool,
}

/// The room versions the server supports, oldest first.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomVersions {
    pub recommended: Arc<str>,
    pub available: Box<[RoomVersion]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoomVersion {
    pub id: Arc<str>,
    pub stable: bool,
    pub knock: bool,
    pub spaces: bool,
    pub knock_spaces: bool,
}

/// Something the power levels ask a level for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    /// The level of everyone without one of their own.
    DefaultRole,
    SendMessages,
    SendReactions,
    RedactOwn,
    Redact,
    NotifyRoom,
    Calls,
    Invite,
    Kick,
    Ban,
    /// State events no other permission covers.
    ChangeSettings,
    Name,
    Avatar,
    Topic,
    MainAddress,
    JoinRule,
    GuestAccess,
    History,
    Encryption,
    Pins,
    Widgets,
    SpaceChild,
    PowerLevels,
    ServerAcl,
    Upgrade,
}

/// Where a permission's level is kept in the power levels event.
enum Slot {
    Field(&'static str),
    Notification(&'static str),
    State(StateEventType),
    Message(MessageLikeEventType),
}

impl Permission {
    pub const ALL: [Permission; 25] = [
        Permission::DefaultRole,
        Permission::SendMessages,
        Permission::SendReactions,
        Permission::RedactOwn,
        Permission::Redact,
        Permission::NotifyRoom,
        Permission::Calls,
        Permission::Invite,
        Permission::Kick,
        Permission::Ban,
        Permission::ChangeSettings,
        Permission::Name,
        Permission::Avatar,
        Permission::Topic,
        Permission::MainAddress,
        Permission::JoinRule,
        Permission::GuestAccess,
        Permission::History,
        Permission::Encryption,
        Permission::Pins,
        Permission::Widgets,
        Permission::SpaceChild,
        Permission::PowerLevels,
        Permission::ServerAcl,
        Permission::Upgrade,
    ];

    fn slot(self) -> Slot {
        match self {
            Permission::DefaultRole => Slot::Field("users_default"),
            Permission::SendMessages => Slot::Field("events_default"),
            Permission::ChangeSettings => Slot::Field("state_default"),
            Permission::Invite => Slot::Field("invite"),
            Permission::Kick => Slot::Field("kick"),
            Permission::Ban => Slot::Field("ban"),
            Permission::Redact => Slot::Field("redact"),
            Permission::NotifyRoom => Slot::Notification("room"),
            Permission::SendReactions => Slot::Message(MessageLikeEventType::Reaction),
            Permission::RedactOwn => Slot::Message(MessageLikeEventType::RoomRedaction),
            Permission::Calls => Slot::State(StateEventType::CallMember),
            Permission::Name => Slot::State(StateEventType::RoomName),
            Permission::Avatar => Slot::State(StateEventType::RoomAvatar),
            Permission::Topic => Slot::State(StateEventType::RoomTopic),
            Permission::MainAddress => Slot::State(StateEventType::RoomCanonicalAlias),
            Permission::JoinRule => Slot::State(StateEventType::RoomJoinRules),
            Permission::GuestAccess => Slot::State(StateEventType::RoomGuestAccess),
            Permission::History => Slot::State(StateEventType::RoomHistoryVisibility),
            Permission::Encryption => Slot::State(StateEventType::RoomEncryption),
            Permission::Pins => Slot::State(StateEventType::RoomPinnedEvents),
            Permission::Widgets => Slot::State(StateEventType::from("im.vector.modular.widgets")),
            Permission::SpaceChild => Slot::State(StateEventType::SpaceChild),
            Permission::PowerLevels => Slot::State(StateEventType::RoomPowerLevels),
            Permission::ServerAcl => Slot::State(StateEventType::RoomServerAcl),
            Permission::Upgrade => Slot::State(StateEventType::RoomTombstone),
        }
    }

    fn level(self, power: &RoomPowerLevels) -> i64 {
        let level = match self.slot() {
            Slot::State(kind) => power.for_state(kind),
            Slot::Message(kind) => power.for_message(kind),
            Slot::Notification(_) => power.notifications.room,
            Slot::Field("users_default") => power.users_default,
            Slot::Field("events_default") => power.events_default,
            Slot::Field("state_default") => power.state_default,
            Slot::Field("invite") => power.invite,
            Slot::Field("kick") => power.kick,
            Slot::Field("ban") => power.ban,
            Slot::Field(_) => power.redact,
        };
        level.into()
    }

    /// Sets this permission's level in a power levels event's `content`.
    pub(super) fn write(self, content: &mut Map<String, Value>, level: i64) {
        let (group, key) = match self.slot() {
            Slot::Field(key) => {
                content.insert(key.to_owned(), level.into());
                return;
            }
            Slot::Notification(key) => ("notifications", key.to_owned()),
            Slot::State(kind) => ("events", kind.to_string()),
            Slot::Message(kind) => ("events", kind.to_string()),
        };
        object(content, group).insert(key, level.into());
    }
}

/// The object under `key`, created if it's missing or not an object.
pub(super) fn object<'a>(content: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let value = content.entry(key).or_insert_with(|| Value::Object(Map::new()));
    if !value.is_object() {
        *value = Value::Object(Map::new());
    }
    value.as_object_mut().expect("made an object above")
}

/// The level each permission asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct Levels([i64; Permission::ALL.len()]);

impl Levels {
    pub fn new(level: impl Fn(Permission) -> i64) -> Self {
        let mut levels = [0; Permission::ALL.len()];
        for permission in Permission::ALL {
            levels[permission as usize] = level(permission);
        }
        Self(levels)
    }

    pub fn get(&self, permission: Permission) -> i64 {
        self.0[permission as usize]
    }
}

/// The settings a sync doesn't bring, `None` until fetched.
#[derive(Default)]
pub(super) struct ServerFacts {
    addresses: Option<Box<[Arc<str>]>>,
    listed: Option<bool>,
    guests: Option<bool>,
    versions: Option<RoomVersions>,
}

impl ServerFacts {
    /// Asks the server again. What it doesn't answer keeps its last value; returns what failed
    /// and why.
    pub async fn fetch(&mut self, room: &Room) -> Vec<(&'static str, String)> {
        let mut failed = Vec::new();
        let client = room.client();
        let capabilities = client.homeserver_capabilities();
        let privacy = room.privacy_settings();
        let (addresses, listed, guests, versions, members) = tokio::join!(
            client.send(aliases::v3::Request::new(room.room_id().to_owned())),
            privacy.get_room_visibility(),
            server_state(room, StateEventType::RoomGuestAccess),
            capabilities.room_versions(),
            // Banned users and the names of privileged ones come from the member list.
            room.sync_members(),
        );
        match addresses {
            Ok(response) => {
                let mut addresses: Box<[Arc<str>]> = response.aliases.iter().map(|alias| Arc::from(alias.as_str())).collect();
                addresses.sort_unstable();
                self.addresses = Some(addresses);
            }
            Err(err) => failed.push(("Couldn't load the room's addresses", err.to_string())),
        }
        match listed {
            Ok(visibility) => self.listed = Some(visibility == Visibility::Public),
            Err(err) => failed.push(("Couldn't load whether the room is in the directory", err.to_string())),
        }
        match guests {
            Ok(content) => {
                let allowed = content.and_then(|c| c.get("guest_access").and_then(Value::as_str).map(|v| v == "can_join"));
                self.guests = Some(allowed.unwrap_or(false));
            }
            Err(err) => failed.push(("Couldn't load guest access", err)),
        }
        match versions {
            Ok(versions) => {
                let mut available: Box<[RoomVersion]> = versions
                    .available
                    .iter()
                    // A version this client has no rules for can't be joined, let alone made.
                    .filter_map(|(id, stability)| {
                        let rules = id.rules()?.authorization;
                        Some(RoomVersion {
                            id: Arc::from(id.as_str()),
                            stable: *stability == RoomVersionStability::Stable,
                            knock: rules.knocking,
                            spaces: rules.restricted_join_rule,
                            knock_spaces: rules.knock_restricted_join_rule,
                        })
                    })
                    .collect();
                available.sort_by_key(|version| version.id.parse::<u32>().unwrap_or(u32::MAX));
                self.versions = Some(RoomVersions { recommended: Arc::from(versions.default.as_str()), available });
            }
            Err(err) => warn!("couldn't load the server's room versions: {err}"),
        }
        if let Err(err) = members {
            failed.push(("Couldn't load the room's members", err.to_string()));
        }
        failed
    }
}

impl RoomConfig {
    pub(super) async fn load(room: &Room, facts: &ServerFacts) -> Self {
        let own = room.own_user_id();
        let power = room.power_levels_or_default().await;
        let access = Access::of(room.join_rule().as_ref());
        let rules = room.clone_info().room_version_rules_or_default().authorization;
        Self {
            id: Arc::from(room.room_id().as_str()),
            display_name: display_name(room),
            name: room.name().filter(|name| !name.is_empty()).map(Arc::from),
            topic: room.topic().filter(|topic| !topic.is_empty()).map(Arc::from),
            avatar: room.avatar_url().map(|uri| MediaRef::plain(&uri)),
            is_space: room.is_space(),
            encrypted: room.encryption_state().is_encrypted(),
            tombstoned: room.is_tombstoned(),
            main_address: room.canonical_alias().map(|alias| Arc::from(alias.as_str())),
            alt_addresses: room.alt_aliases().iter().map(|alias| Arc::from(alias.as_str())).collect(),
            local_addresses: facts.addresses.clone(),
            listed: facts.listed,
            server: Arc::from(own.server_name().as_str()),
            spaces: spaces(room, &access).await,
            access,
            supports_knock: rules.knocking,
            supports_spaces: rules.restricted_join_rule,
            supports_knock_spaces: rules.knock_restricted_join_rule,
            history: room.history_visibility_or_default().into(),
            guests: facts.guests,
            power: power.for_user(own).into(),
            levels: Levels::new(|permission| permission.level(&power)),
            users: users(room, &power).await,
            banned: banned(room, &power).await,
            notify: notify_mode(room),
            favourite: room.is_favourite(),
            low_priority: room.is_low_priority(),
            version: room.version().map_or_else(|| Arc::from("1"), |version| Arc::from(version.as_str())),
            versions: facts.versions.clone(),
            predecessor: predecessor(room),
        }
    }
}

pub(super) fn display_name(room: &Room) -> Arc<str> {
    room.cached_display_name().map_or_else(|| Arc::from(room.room_id().as_str()), |name| Arc::from(name.to_string()))
}

async fn users(room: &Room, power: &RoomPowerLevels) -> Box<[RoomUser]> {
    let own = room.own_user_id();
    let creators = power.rules.privileged_creators.iter().flatten();
    let mut users = Vec::with_capacity(power.users.len());
    for id in creators.chain(power.users.keys()) {
        let level: Power = power.for_user(id).into();
        if level == Power::Level(power.users_default.into()) {
            continue;
        }
        let (name, avatar) = profile(room, id).await;
        users.push(RoomUser {
            id: Arc::from(id.as_str()),
            name,
            avatar,
            power: level,
            is_self: id == own,
            can_change: power.user_can_change_user_power_level(own, id),
        });
    }
    users.sort_by_cached_key(|user| (Reverse(user.power), user.name.to_lowercase(), user.id.clone()));
    users.into()
}

async fn banned(room: &Room, power: &RoomPowerLevels) -> Box<[BannedUser]> {
    let members = match room.members_no_sync(RoomMemberships::BAN).await {
        Ok(members) => members,
        Err(err) => {
            warn!("couldn't read the banned users: {err}");
            return Box::new([]);
        }
    };
    let own = room.own_user_id();
    let mut banned = Vec::with_capacity(members.len());
    for member in &members {
        let sender = match &**member.event() {
            MemberEvent::Sync(event) => event.sender(),
            MemberEvent::Stripped(event) => &event.sender,
        };
        banned.push(BannedUser {
            id: Arc::from(member.user_id().as_str()),
            name: Arc::from(member.name()),
            avatar: member.avatar_url().map(MediaRef::plain),
            reason: member.event().reason().filter(|reason| !reason.trim().is_empty()).map(Arc::from),
            by: profile(room, sender).await.0,
            can_unban: power.user_can_unban_user(own, member.user_id()),
        });
    }
    banned.sort_by_cached_key(|user| (user.name.to_lowercase(), user.id.clone()));
    banned.into()
}

async fn profile(room: &Room, user: &UserId) -> (Arc<str>, Option<MediaRef>) {
    match room.get_member_no_sync(user).await {
        Ok(Some(member)) => (Arc::from(member.name()), member.avatar_url().map(MediaRef::plain)),
        _ => (Arc::from(user.localpart()), None),
    }
}

/// Every joined space, those containing `room` first, then the ones with access the user isn't
/// in.
async fn spaces(room: &Room, access: &Access) -> Box<[SpaceOption]> {
    let mut spaces = Vec::new();
    for space in room.client().joined_space_rooms() {
        if space.room_id() == room.room_id() {
            continue;
        }
        spaces.push(SpaceOption {
            id: Arc::from(space.room_id().as_str()),
            name: Some(display_name(&space)),
            avatar: space.avatar_url().map(|uri| MediaRef::plain(&uri)),
            parent: child_of(room, &space).await.is_some(),
        });
    }
    spaces.sort_by_cached_key(|space| (!space.parent, space.name.as_deref().map(str::to_lowercase), space.id.clone()));
    if let Access::Spaces { spaces: allowed, .. } = access {
        for id in allowed {
            if !spaces.iter().any(|space| space.id == *id) {
                // Any room can be named here, not only a space.
                let known = <OwnedRoomId>::try_from(&**id).ok().and_then(|id| room.client().get_room(&id));
                spaces.push(SpaceOption {
                    id: id.clone(),
                    name: known.as_ref().map(display_name),
                    avatar: known.and_then(|room| room.avatar_url()).map(|uri| MediaRef::plain(&uri)),
                    parent: false,
                });
            }
        }
    }
    spaces.into()
}

/// How `space` lists `room`, if it does.
pub(super) async fn child_of(room: &Room, space: &Room) -> Option<SpaceChildEventContent> {
    let event = space.get_state_event_static_for_key::<SpaceChildEventContent, _>(room.room_id()).await.ok()??;
    let event = event.deserialize().ok()?;
    // A child without servers to join through was removed.
    event.as_sync()?.as_original().map(|event| event.content.clone()).filter(|child| !child.via.is_empty())
}
