//! Account-level push rules (Element's Notifications settings) and desktop notifications.
//!
//! Push rules live on the homeserver; [`NotificationSettings`] keeps them in sync and is the
//! only writer. Notifications are evaluated locally by the SDK against those rules as sync
//! responses arrive, so per-room mutes, keywords and mentions apply exactly as on the server;
//! the handler here only turns a matching event into a plain [`Notify`] for the UI.

use std::{sync::Arc, time::Duration};

use ferrune_l10n::tr;
use matrix_sdk::{
    Client, Room,
    deserialized_responses::RawAnySyncOrStrippedTimelineEvent,
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    notification_settings::{IsEncrypted, IsOneToOne, NotificationSettings, RoomNotificationMode},
    ruma::{
        MxcUri, UInt,
        events::{
            AnyStrippedStateEvent, AnySyncMessageLikeEvent, AnySyncTimelineEvent, SyncMessageLikeEvent,
            room::{MediaSource, member::MembershipState, message::MessageType},
        },
        push::{PredefinedOverrideRuleId, PredefinedUnderrideRuleId, RuleKind},
    },
    sync::Notification,
};
use tracing::warn;

use crate::{
    Event,
    convert::display_name,
    engine::{Ctx, Task},
};

/// The account's notification settings, as Element's Notifications tab shows them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PushSettings {
    /// Notifications are on for this account (the `.m.rule.master` rule is disabled).
    pub enabled: bool,
    /// Every message in direct chats notifies, not only mentions and keywords.
    pub direct_all: bool,
    /// Every message in group chats notifies, not only mentions and keywords.
    pub group_all: bool,
    pub user_mentions: bool,
    pub room_mentions: bool,
    pub invites: bool,
    pub calls: bool,
    pub keywords: Arc<[Arc<str>]>,
}

/// One switch in the Notifications tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushChange {
    Enabled(bool),
    DirectAll(bool),
    GroupAll(bool),
    UserMentions(bool),
    RoomMentions(bool),
    Invites(bool),
    Calls(bool),
}

/// A message that should raise a desktop notification.
#[derive(Clone, Debug)]
pub struct Notify {
    pub room: Arc<str>,
    /// The event to jump to; `None` for invites.
    pub event: Option<Arc<str>>,
    pub room_name: Arc<str>,
    pub sender: Arc<str>,
    /// What the message says, already phrased for a notification ("sent an image").
    pub body: Arc<str>,
    pub is_dm: bool,
    /// The room is end-to-end encrypted, so the body is plaintext only this device has.
    pub encrypted: bool,
    /// The push rule asked for a sound.
    pub sound: bool,
    /// Encoded avatar thumbnail of the sender (direct chats) or the room.
    pub avatar: Option<Arc<[u8]>>,
}

pub(crate) async fn read(settings: &NotificationSettings) -> PushSettings {
    let enabled = async |kind, id: &str| { settings.is_push_rule_enabled(kind, id).await.unwrap_or(false) };
    let all = |one_to_one| async move {
        settings.get_default_room_notification_mode(IsEncrypted::Yes, one_to_one).await == RoomNotificationMode::AllMessages
    };
    PushSettings {
        enabled: !enabled(RuleKind::Override, PredefinedOverrideRuleId::Master.as_str()).await,
        direct_all: all(IsOneToOne::Yes).await,
        group_all: all(IsOneToOne::No).await,
        user_mentions: enabled(RuleKind::Override, PredefinedOverrideRuleId::IsUserMention.as_str()).await,
        room_mentions: enabled(RuleKind::Override, PredefinedOverrideRuleId::IsRoomMention.as_str()).await,
        invites: enabled(RuleKind::Override, PredefinedOverrideRuleId::InviteForMe.as_str()).await,
        calls: enabled(RuleKind::Underride, PredefinedUnderrideRuleId::Call.as_str()).await,
        keywords: settings.enabled_keywords().await.into_iter().map(Arc::from).collect(),
    }
}

pub(crate) async fn apply(settings: &NotificationSettings, change: PushChange) -> Result<(), String> {
    let rule = |kind, id: PredefinedOverrideRuleId, enabled| async move {
        settings.set_push_rule_enabled(kind, id.as_str(), enabled).await
    };
    let default_mode = |one_to_one: IsOneToOne, all: bool| async move {
        let mode = if all { RoomNotificationMode::AllMessages } else { RoomNotificationMode::MentionsAndKeywordsOnly };
        settings.set_default_room_notification_mode(IsEncrypted::Yes, one_to_one, mode).await?;
        settings.set_default_room_notification_mode(IsEncrypted::No, one_to_one, mode).await
    };
    match change {
        PushChange::Enabled(on) => rule(RuleKind::Override, PredefinedOverrideRuleId::Master, !on).await,
        PushChange::DirectAll(all) => default_mode(IsOneToOne::Yes, all).await,
        PushChange::GroupAll(all) => default_mode(IsOneToOne::No, all).await,
        PushChange::UserMentions(on) => rule(RuleKind::Override, PredefinedOverrideRuleId::IsUserMention, on).await,
        PushChange::RoomMentions(on) => rule(RuleKind::Override, PredefinedOverrideRuleId::IsRoomMention, on).await,
        PushChange::Invites(on) => rule(RuleKind::Override, PredefinedOverrideRuleId::InviteForMe, on).await,
        PushChange::Calls(on) => {
            settings.set_push_rule_enabled(RuleKind::Underride, PredefinedUnderrideRuleId::Call.as_str(), on).await
        }
    }
    .map_err(|err| err.to_string())
}

/// Re-reads the settings whenever the push rules change, locally or from another session.
pub(crate) fn watch(ctx: Arc<Ctx>, settings: NotificationSettings) -> Task {
    ctx.tasks().task(async move {
        let mut changes = settings.subscribe_to_changes();
        let mut last = None;
        loop {
            let current = read(&settings).await;
            if last.as_ref() != Some(&current) {
                ctx.emit(Event::Settings(crate::settings::SettingsUpdate::Push(current.clone())));
                last = Some(current);
            }
            match changes.recv().await {
                Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

/// Emits [`Event::Badge`] with the number of notifying unread messages across joined rooms
/// whenever it changes. Muted rooms don't count: the SDK counts by the push rules.
pub(crate) fn watch_badge(ctx: Arc<Ctx>, client: Client) -> Task {
    ctx.tasks().task(async move {
        let mut updates = client.room_info_notable_update_receiver();
        let mut last = None;
        loop {
            let count: u64 = client.joined_rooms().iter().map(|room| room.num_unread_notifications()).sum();
            let count = u32::try_from(count).unwrap_or(u32::MAX);
            if last != Some(count) {
                ctx.emit(Event::Badge(count));
                last = Some(count);
            }
            match updates.recv().await {
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

/// Emits [`Event::Notify`] for every event the push rules say should notify, from now on.
/// The room-list service advances past Init only after it has handled the initial
/// room response, unlike the encryption sync, which can finish independently.
pub(crate) async fn register_handler(ctx: &Arc<Ctx>, client: &Client, rooms: eyeball::Subscriber<matrix_sdk_ui::room_list_service::State>) {
    let since = std::time::Instant::now();
    let ctx = Arc::downgrade(ctx);
    client
        .register_notification_handler(move |notification: Notification, room: Room, client: Client| {
            let ctx = ctx.clone();
            let initial = matches!(rooms.get(), matrix_sdk_ui::room_list_service::State::Init);
            let elapsed = since.elapsed();
            async move {
                let Some(ctx) = ctx.upgrade() else { return };
                if let Some(notify) = describe(notification, &room, &client, elapsed, initial).await {
                    ctx.emit(Event::Notify(notify));
                }
            }
        })
        .await;
}

async fn describe(notification: Notification, room: &Room, client: &Client, elapsed: Duration, initial: bool) -> Option<Notify> {
    let own = client.user_id()?;
    let (sender, event_id, body) = match notification.event {
        RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
            let event = raw.deserialize().ok()?;
            // Age is relative to the server's clock. The local wall clock need not agree.
            #[derive(serde::Deserialize)]
            struct Unsigned { age: Option<u64> }
            let age = raw.get_field::<Unsigned>("unsigned").ok().flatten().and_then(|u| u.age);
            if event.sender() == own || age.map_or(initial, |ms| Duration::from_millis(ms) > elapsed) {
                return None;
            }
            let body = message_body(&event)?;
            (event.sender().to_owned(), Some(Arc::from(event.event_id().as_str())), body)
        }
        RawAnySyncOrStrippedTimelineEvent::Stripped(raw) => match raw.deserialize().ok()? {
            AnyStrippedStateEvent::RoomMember(member)
                if member.content.membership == MembershipState::Invite && member.state_key == own =>
            {
                (member.sender, None, tr!(ctx: "notification, after the sender's name", "invited you").into())
            }
            _ => return None,
        },
    };
    let member = room.get_member_no_sync(&sender).await.ok().flatten();
    let sender_name: Arc<str> = member.as_ref().map_or_else(|| Arc::from(sender.as_str()), |m| Arc::from(m.name()));
    let is_dm = room.is_direct().await.unwrap_or(false);
    let room_name = room.display_name().await.map_or_else(|_| sender_name.clone(), |name| display_name(&name));
    let sender_avatar = member.as_ref().and_then(|m| m.avatar_url().map(ToOwned::to_owned));
    let avatar_uri = if is_dm { sender_avatar } else { room.avatar_url().or(sender_avatar) };
    let avatar = match avatar_uri {
        Some(uri) => avatar(client, &uri).await,
        None => None,
    };
    Some(Notify {
        room: Arc::from(room.room_id().as_str()),
        event: event_id,
        room_name,
        sender: sender_name,
        body: Arc::from(body),
        is_dm,
        encrypted: room.encryption_state().is_encrypted(),
        sound: notification.actions.iter().any(|action| action.sound().is_some()),
        avatar,
    })
}

/// How a notification phrases an event, or `None` for events that never notify on desktop.
fn message_body(event: &AnySyncTimelineEvent) -> Option<String> {
    let AnySyncTimelineEvent::MessageLike(event) = event else { return None };
    Some(match event {
        AnySyncMessageLikeEvent::RoomMessage(SyncMessageLikeEvent::Original(message)) => match &message.content.msgtype {
            MessageType::Emote(emote) => format!("* {}", emote.body),
            MessageType::Image(_) => tr!(ctx: "notification, after the sender's name", "sent an image").into(),
            MessageType::Video(_) => tr!(ctx: "notification, after the sender's name", "sent a video").into(),
            MessageType::Audio(_) => tr!(ctx: "notification, after the sender's name", "sent an audio file").into(),
            MessageType::File(_) => tr!(ctx: "notification, after the sender's name", "sent a file").into(),
            MessageType::Location(_) => tr!(ctx: "notification, after the sender's name", "shared a location").into(),
            MessageType::VerificationRequest(_) => tr!(ctx: "notification, after the sender's name", "wants to verify").into(),
            other => other.body().to_owned(),
        },
        AnySyncMessageLikeEvent::RoomEncrypted(_) => tr!("Encrypted message").into(),
        AnySyncMessageLikeEvent::Sticker(_) => tr!(ctx: "notification, after the sender's name", "sent a sticker").into(),
        AnySyncMessageLikeEvent::CallInvite(_) => tr!(ctx: "notification, after the sender's name", "is calling you").into(),
        AnySyncMessageLikeEvent::UnstablePollStart(_) | AnySyncMessageLikeEvent::PollStart(_) => tr!(ctx: "notification, after the sender's name", "started a poll").into(),
        _ => return None,
    })
}

async fn avatar(client: &Client, uri: &MxcUri) -> Option<Arc<[u8]>> {
    let px = UInt::from(96u32);
    let request = MediaRequestParameters {
        source: MediaSource::Plain(uri.to_owned()),
        format: MediaFormat::Thumbnail(MediaThumbnailSettings::new(px, px)),
    };
    match tokio::time::timeout(Duration::from_secs(3), client.media().get_media_content(&request, true)).await {
        Ok(Ok(bytes)) => Some(Arc::from(bytes)),
        Ok(Err(err)) => {
            warn!("couldn't fetch a notification avatar: {err}");
            None
        }
        Err(_) => None,
    }
}

#[tokio::test]
async fn notification_freshness_uses_server_age_not_local_wall_time() {
    use serde_json::json;

    let (_server, room) = crate::engine::test_room(Vec::new()).await;
    let elapsed = Duration::from_secs(10);
    for (timestamp, age, initial, show) in [
        (1_u64, Some(50), true, true),
        (4_000_000_000_000, Some(60_000), false, false),
        (1, None, true, false),
        (1, None, false, true),
    ] {
        let event = serde_json::from_value(json!({
            "type": "m.room.message", "sender": "@bob:x", "event_id": "$msg", "origin_server_ts": timestamp,
            "unsigned": {"age": age}, "content": {"msgtype": "m.text", "body": "Hello"}
        })).unwrap();
        let message = Notification { event: RawAnySyncOrStrippedTimelineEvent::Sync(event), actions: vec![] };
        assert_eq!(describe(message, &room, &room.client(), elapsed, initial).await.is_some(), show);
    }
}
