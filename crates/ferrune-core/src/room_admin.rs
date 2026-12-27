//! Room administration: the member list and user info panel, moderation, ignoring users,
//! notifications, low priority, pins and invites.

use std::sync::Arc;

use ferrune_l10n::{msg, tr};
use matrix_sdk::{
    Client, Room, RoomMemberships,
    event_handler::EventHandlerDropGuard,
    notification_settings::RoomNotificationMode,
    room::RoomMember as SdkMember,
    ruma::{
        EventId, OwnedUserId, RoomId, UserId,
        events::{
            AnySyncStateEvent,
            room::{member::MembershipState, power_levels::{RoomPowerLevels, RoomPowerLevelsSource, UserPowerLevel}},
        },
        profile::{AvatarUrl, DisplayName},
    },
};

use crate::{
    Command, Event,
    engine::Ctx,
    problem::problem,
    room_settings::Power,
    vm::{MediaRef, NotifyMode},
};

/// A member's standing in the room, from their power level as Element labels it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    /// The room's creator (room version 12+), above every power level.
    Owner,
    Admin,
    Moderator,
    User,
}

impl Role {
    fn of(level: UserPowerLevel) -> Self {
        match level {
            UserPowerLevel::Int(level) if i64::from(level) >= 100 => Role::Admin,
            UserPowerLevel::Int(level) if i64::from(level) >= 50 => Role::Moderator,
            UserPowerLevel::Int(_) => Role::User,
            _ => Role::Owner,
        }
    }

    /// What the member list calls it, in the app's language.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Role::Owner => Some(tr!(ctx: "role", "Owner")),
            Role::Admin => Some(tr!(ctx: "role", "Admin")),
            Role::Moderator => Some(tr!(ctx: "role", "Moderator")),
            Role::User => None,
        }
    }
}

/// One row of the room's member list.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomMember {
    pub user_id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
    pub role: Role,
    /// Invited but not joined yet.
    pub invited: bool,
}

/// The user info panel: a member of the open room (or someone who left it).
#[derive(Clone, Debug, PartialEq)]
pub struct UserInfo {
    pub room: Arc<str>,
    pub user_id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
    pub role: Role,
    pub is_self: bool,
    /// Whether this user is in the room now (joined or invited).
    pub member: bool,
    pub banned: bool,
    pub ignored: bool,
    /// Whether we verified their identity; `None` when they have no cross-signing identity.
    pub verified: Option<bool>,
    pub can_kick: bool,
    pub can_ban: bool,
    pub power: Power,
    /// The level of everyone without a role of their own.
    pub default_level: i64,
    /// The signed-in user's own standing: they can't give anyone a higher one.
    pub own_power: Power,
    pub can_change_role: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moderation {
    Kick,
    Ban,
    Unban,
}

/// Handles the open room's administration commands; hands back any other command.
pub(crate) fn room_command(ctx: &Arc<Ctx>, room: &Room, command: Command) -> Option<Command> {
    let (ctx, room) = (ctx.clone(), room.clone());
    match command {
        Command::LoadUser(user) => {
            let user = parse_user(&ctx, &user)?;
            ctx.tasks().spawn(async move { user_info(&ctx, &room, user).await });
        }
        Command::Moderate { user, action, reason } => {
            let user = parse_user(&ctx, &user)?;
            ctx.tasks().spawn(async move {
                let reason = reason.as_deref().filter(|r| !r.trim().is_empty());
                // The member watch reports the outcome once the membership change syncs back.
                let (result, failed) = match action {
                    Moderation::Kick => (room.kick_user(&user, reason).await, msg!("Couldn't remove the user")),
                    Moderation::Ban => (room.ban_user(&user, reason).await, msg!("Couldn't ban the user")),
                    Moderation::Unban => (room.unban_user(&user, reason).await, msg!("Couldn't unban the user")),
                };
                if let Err(err) = result {
                    ctx.error(failed, err);
                }
            });
        }
        Command::Pin { event, pinned } => {
            let event = match EventId::parse(&*event) {
                Ok(event) => event,
                Err(err) => {
                    ctx.error(msg!("Couldn't pin the message"), err);
                    return None;
                }
            };
            ctx.tasks().spawn(async move {
                let result = if pinned { room.pin_event(&event).await } else { room.unpin_event(&event).await };
                if let Err(err) = result {
                    ctx.error(if pinned { msg!("Couldn't pin the message") } else { msg!("Couldn't unpin the message") }, err);
                }
            });
        }
        command => return Some(command),
    }
    None
}

/// Handles administration commands naming their room or user; hands back any other command.
pub(crate) fn command(ctx: &Arc<Ctx>, client: &Client, command: Command) -> Option<Command> {
    let (ctx, client) = (ctx.clone(), client.clone());
    match command {
        Command::SetNotifyMode { room, mode } => {
            let room = joined(&ctx, &client, &room)?;
            ctx.tasks().spawn(async move {
                let settings = client.notification_settings().await;
                let result = match mode {
                    NotifyMode::Default => settings.delete_user_defined_room_rules(room.room_id()).await,
                    NotifyMode::AllMessages => {
                        settings.set_room_notification_mode(room.room_id(), RoomNotificationMode::AllMessages).await
                    }
                    NotifyMode::MentionsAndKeywords => {
                        let mode = RoomNotificationMode::MentionsAndKeywordsOnly;
                        settings.set_room_notification_mode(room.room_id(), mode).await
                    }
                    NotifyMode::Mute => settings.set_room_notification_mode(room.room_id(), RoomNotificationMode::Mute).await,
                };
                match result {
                    // The cached mode feeds the room list and details; refresh it now rather than
                    // on the next sync.
                    Ok(()) if mode == NotifyMode::Default => room.clear_user_defined_notification_mode(),
                    Ok(()) => drop(room.user_defined_notification_mode().await),
                    Err(err) => ctx.error(msg!("Couldn't change notifications"), err),
                }
            });
        }
        Command::SetLowPriority { room, low_priority } => {
            let room = joined(&ctx, &client, &room)?;
            ctx.tasks().spawn(async move {
                if let Err(err) = room.set_is_low_priority(low_priority, None).await {
                    ctx.error(msg!("Couldn't update low priority"), err);
                }
            });
        }
        Command::Invite { room, user } => {
            let (Some(room), Some(user)) = (joined(&ctx, &client, &room), parse_user(&ctx, &user)) else { return None };
            ctx.tasks().spawn(async move {
                match room.invite_user_by_id(&user).await {
                    Ok(()) => ctx.emit(Event::Notice(tr!("Invited {user}", user))),
                    Err(err) => ctx.report(problem!(tr!("Couldn't invite {user}: {reason}", user, reason = err))),
                }
            });
        }
        Command::IgnoreUser { user, ignore } => {
            let user = parse_user(&ctx, &user)?;
            ctx.tasks().spawn(async move {
                let account = client.account();
                let result = if ignore { account.ignore_user(&user).await } else { account.unignore_user(&user).await };
                if let Err(err) = result {
                    ctx.error(if ignore { msg!("Couldn't ignore the user") } else { msg!("Couldn't unignore the user") }, err);
                }
            });
        }
        command => return Some(command),
    }
    None
}

pub(crate) fn parse_user(ctx: &Ctx, user: &str) -> Option<OwnedUserId> {
    UserId::parse(user).inspect_err(|err| ctx.report(problem!(tr!("{user} isn't a user ID: {reason}", user, reason = err)))).ok()
}

pub(crate) fn joined(ctx: &Ctx, client: &Client, room: &str) -> Option<Room> {
    let room = RoomId::parse(room).ok().and_then(|id| client.get_room(&id));
    if room.is_none() {
        ctx.error(msg!("Unknown room"), problem!(tr!("you aren't in this room")));
    }
    room
}

/// Emits the room's members now and again whenever a membership, with the changed user's info,
/// or a role changes, until the guard drops.
pub(crate) fn watch_members(ctx: Arc<Ctx>, room: &Room) -> EventHandlerDropGuard {
    let handler = {
        let ctx = ctx.clone();
        room.add_event_handler(move |event: AnySyncStateEvent, room: Room| {
            let ctx = ctx.clone();
            async move {
                match event {
                    AnySyncStateEvent::RoomMember(event) => {
                        members(&ctx, &room).await;
                        user_info(&ctx, &room, event.state_key().clone()).await;
                    }
                    AnySyncStateEvent::RoomPowerLevels(_) => members(&ctx, &room).await,
                    _ => {}
                }
            }
        })
    };
    let guard = room.client().event_handler_drop_guard(handler);
    let room = room.clone();
    ctx.tasks().spawn(async move { members(&ctx, &room).await });
    guard
}

/// Emits the room's joined and invited members, owners and admins first, then by name.
async fn members(ctx: &Ctx, room: &Room) {
    let members = match room.members(RoomMemberships::JOIN | RoomMemberships::INVITE).await {
        Ok(members) => members,
        Err(err) => return ctx.error(msg!("Couldn't load the members"), err),
    };
    let mut members: Vec<RoomMember> = members
        .iter()
        .map(|member| RoomMember {
            user_id: Arc::from(member.user_id().as_str()),
            name: Arc::from(member.name()),
            avatar: member.avatar_url().map(MediaRef::plain),
            role: Role::of(member.power_level()),
            invited: *member.membership() == MembershipState::Invite,
        })
        .collect();
    members.sort_by_cached_key(|member| (member.invited, member.role, member.name.to_lowercase()));
    ctx.emit(Event::RoomMembers { room: Arc::from(room.room_id().as_str()), members: members.into() });
}

/// The SDK reports InsufficientData for either missing creators or a missing
/// power-level event. Only the latter has a defined authorization default.
pub(crate) async fn power_levels(room: &Room) -> Option<RoomPowerLevels> {
    match room.power_levels().await {
        Ok(levels) => Some(levels),
        Err(matrix_sdk_base::Error::InsufficientData) => Some(RoomPowerLevels::new(
            RoomPowerLevelsSource::None, &room.clone_info().room_version_rules_or_default().authorization, room.creators()?,
        )),
        Err(_) => None,
    }
}

pub(crate) async fn user_info(ctx: &Ctx, room: &Room, user: OwnedUserId) {
    let member: Option<SdkMember> = match room.get_member(&user).await {
        Ok(member) => member,
        Err(err) => return ctx.error(msg!("Couldn't load the user"), err),
    };
    let own = room.own_user_id();
    let power = power_levels(room).await;
    let client = room.client();
    let verified = match client.encryption().get_user_identity(&user).await {
        Ok(Some(identity)) => Some(identity.is_verified()),
        _ => None,
    };
    let (name, avatar) = match &member {
        Some(member) => (Arc::from(member.name()), member.avatar_url().map(MediaRef::plain)),
        None => match client.account().fetch_user_profile_of(&user).await {
            Ok(profile) => (
                profile
                    .get_static::<DisplayName>()
                    .ok()
                    .flatten()
                    .map_or_else(|| Arc::from(user.localpart()), Arc::from),
                profile.get_static::<AvatarUrl>().ok().flatten().map(|uri| MediaRef::plain(&uri)),
            ),
            Err(_) => (Arc::from(user.localpart()), None),
        },
    };
    let membership = member.as_ref().map(|m| m.membership().clone());
    let is_self = user == own;
    let power_of = |user: &UserId| power.as_ref().map_or(Power::Level(0), |p| p.for_user(user).into());
    ctx.emit(Event::UserInfo(UserInfo {
        room: Arc::from(room.room_id().as_str()),
        user_id: Arc::from(user.as_str()),
        name,
        avatar,
        role: member.as_ref().map_or(Role::User, |m| Role::of(m.power_level())),
        is_self,
        member: matches!(membership, Some(MembershipState::Join | MembershipState::Invite)),
        banned: membership == Some(MembershipState::Ban),
        ignored: client.is_user_ignored(&user).await,
        verified,
        can_kick: !is_self && power.as_ref().is_some_and(|p| p.user_can_kick_user(own, &user)),
        can_ban: !is_self && power.as_ref().is_some_and(|p| p.user_can_ban_user(own, &user)),
        power: power_of(&user),
        default_level: power.as_ref().map_or(0, |p| p.users_default.into()),
        own_power: power_of(own),
        can_change_role: power.as_ref().is_some_and(|p| p.user_can_change_user_power_level(own, &user)),
    }));
}

#[tokio::test]
async fn a_known_creator_has_moderation_power_without_a_power_levels_event() {
    let (_server, room) = crate::engine::test_room(vec![serde_json::json!({
        "type": "m.room.create", "sender": "@ann:x", "event_id": "$create", "state_key": "", "origin_server_ts": 1,
        "content": {"creator": "@ann:x", "room_version": "10"}
    })]).await;
    let creator = room.own_user_id();
    let levels = power_levels(&room).await.unwrap();
    assert!(levels.user_can_redact_event_of_other(creator));
    assert!(levels.user_can_send_state(creator, ruma::events::StateEventType::SpaceChild));
    let (_server, unknown) = crate::engine::test_room(Vec::new()).await;
    assert!(power_levels(&unknown).await.is_none());
}
