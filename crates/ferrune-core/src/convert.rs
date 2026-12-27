//! matrix-sdk types into [`vm`](crate::vm) snapshots.

use std::sync::Arc;

use ferrune_l10n::{tr, trn};
use matrix_sdk::{
    Room, RoomDisplayName, RoomState,
    notification_settings::RoomNotificationMode,
    ruma::{
        UInt, UserId,
        events::{
            MessageLikeEventType, StateEventType,
            poll::start::PollKind,
            room::message::{FormattedBody, MessageFormat, MessageType, UnstableAmplitude},
        },
    },
};
use matrix_sdk_base::crypto::types::events::UtdCause;
use matrix_sdk_ui::{
    spaces::SpaceRoom,
    timeline::{
        AnyOtherStateEventContentChange, EncryptedMessage, EventSendState, EventTimelineItem, LatestEventValue,
        LatestEventValueLocalState, MembershipChange, MsgLikeKind, Profile, RoomExt, TimelineDetails,
        TimelineEventShieldState, TimelineEventShieldStateCode, TimelineItem, TimelineItemContent, TimelineItemKind,
        VirtualTimelineItem,
    },
};

use crate::{
    html, location, room_settings,
    vm::{
        self, Content, EventRow, ItemKey, LatestPreview, Media, MediaRef, NotifyMode, Reaction, ReplyPreview,
        ReadReceipt, RichText, RoomSummary, SendState, Shield, StateKind, TextKind, ThreadInfo, TimelineRow,
    },
};

pub(crate) async fn room_summary(room: &Room) -> RoomSummary {
    let is_dm = room.is_direct().await.unwrap_or(false);
    let latest = latest_preview(room, is_dm).await;
    RoomSummary {
        id: Arc::from(room.room_id().as_str()),
        name: room_name(room),
        avatar: room.avatar_url().map(|uri| MediaRef::plain(&uri)),
        is_dm,
        is_invite: room.state() == RoomState::Invited,
        knocked: room.state() == RoomState::Knocked,
        is_space: room.is_space(),
        encrypted: room.encryption_state().is_encrypted(),
        favourite: room.is_favourite(),
        low_priority: room.is_low_priority(),
        marked_unread: room.is_marked_unread(),
        has_call: room.has_active_room_call(),
        unread_messages: room.num_unread_messages(),
        unread_mentions: room.num_unread_mentions(),
        unread_notifications: room.num_unread_notifications(),
        notify: notify_mode(room),
        latest,
    }
}

/// The room's name as the user sees it, or its ID while it isn't known.
pub(crate) fn room_name(room: &Room) -> Arc<str> {
    room.cached_display_name().map_or_else(|| Arc::from(room.room_id().as_str()), |name| display_name(&name))
}

/// The SDK names rooms without a name in English.
pub(crate) fn display_name(name: &RoomDisplayName) -> Arc<str> {
    match name {
        RoomDisplayName::Named(name) | RoomDisplayName::Aliased(name) => Arc::from(name.as_str()),
        RoomDisplayName::Calculated(names) => members_name(names),
        RoomDisplayName::EmptyWas(names) => tr!("Empty Room (was {names})", names).into(),
        RoomDisplayName::Empty => tr!("Empty Room").into(),
    }
}

pub(crate) fn space_room_name(room: &SpaceRoom) -> Arc<str> {
    let name = room.display_name.as_str();
    if room.name.as_ref().is_some_and(|name| !name.is_empty()) || room.canonical_alias.is_some() {
        return Arc::from(name);
    }
    // The SDK keeps only the text it displays.
    match name.strip_prefix("Empty Room") {
        Some("") => tr!("Empty Room").into(),
        Some(was) if let Some(names) = was.strip_prefix(" (was ").and_then(|names| names.strip_suffix(')')) => {
            tr!("Empty Room (was {names})", names).into()
        }
        _ => members_name(name),
    }
}

/// The name the SDK made of a room's members: "Ann, Bob", "Ann, Bob, and 3 others" or "3 people".
fn members_name(name: &str) -> Arc<str> {
    let count = |text: &str| text.parse::<u64>().ok();
    if let Some(n) = name.strip_suffix(" people").and_then(count) {
        return trn!("{n} person", "{n} people", n).into();
    }
    if let Some((names, others)) = name.strip_suffix(" others").and_then(|name| name.rsplit_once(", and "))
        && let Some(n) = count(others)
    {
        return trn!("{names}, and {n} other", "{names}, and {n} others", n, names).into();
    }
    Arc::from(name)
}

pub(crate) fn notify_mode(room: &Room) -> NotifyMode {
    match room.cached_user_defined_notification_mode() {
        None => NotifyMode::Default,
        Some(RoomNotificationMode::AllMessages) => NotifyMode::AllMessages,
        Some(RoomNotificationMode::MentionsAndKeywordsOnly) => NotifyMode::MentionsAndKeywords,
        Some(RoomNotificationMode::Mute) => NotifyMode::Mute,
    }
}

async fn latest_preview(room: &Room, is_dm: bool) -> Option<LatestPreview> {
    let (ts, profile, sender, own, content, failed) = match room.latest_event().await {
        LatestEventValue::None => return None,
        LatestEventValue::RemoteInvite { inviter, inviter_profile } => {
            let who = inviter.as_deref().map(|id| profile_name(&inviter_profile, id));
            return Some(LatestPreview {
                sender: None,
                text: match who {
                    Some(who) => tr!("{who} invited you", who).into(),
                    None => tr!("Invited you").into(),
                },
                ts: 0,
                failed: false,
            });
        }
        LatestEventValue::Remote { timestamp, sender, is_own, profile, content } => {
            (timestamp, profile, sender, is_own, content, false)
        }
        LatestEventValue::Local { timestamp, sender, profile, content, state } => {
            (timestamp, profile, sender, true, content, matches!(state, LatestEventValueLocalState::CannotBeSent))
        }
    };
    let content = convert_content(&content, &sender, &profile);
    let sender = (!is_dm && !own && !matches!(content, Content::State { .. })).then(|| profile_name(&profile, &sender));
    Some(LatestPreview { sender, text: one_line(&content.summary()), ts: ts.0.into(), failed })
}

/// Collapses whitespace runs (newlines included) to single spaces and caps the result at
/// [`PREVIEW_CHARS`] characters, for previews drawn on one line.
pub fn one_line(text: &str) -> Arc<str> {
    let mut out = String::with_capacity(text.len().min(PREVIEW_CHARS * 4));
    let mut chars = 0;
    for word in text.split_whitespace() {
        if chars > 0 {
            if chars == PREVIEW_CHARS {
                break;
            }
            out.push(' ');
            chars += 1;
        }
        for c in word.chars() {
            if chars == PREVIEW_CHARS {
                break;
            }
            out.push(c);
            chars += 1;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out.into()
}

const PREVIEW_CHARS: usize = 200;

pub(crate) fn profile_name(profile: &TimelineDetails<Profile>, user: &UserId) -> Arc<str> {
    match profile {
        TimelineDetails::Ready(Profile { display_name: Some(name), .. }) if !name.is_empty() => Arc::from(name.as_str()),
        _ => Arc::from(user.localpart()),
    }
}

pub(crate) fn profile_avatar(profile: &TimelineDetails<Profile>) -> Option<MediaRef> {
    match profile {
        TimelineDetails::Ready(Profile { avatar_url: Some(uri), .. }) => Some(MediaRef::plain(uri)),
        _ => None,
    }
}

pub(crate) fn timeline_row(item: &TimelineItem, own: &UserId, can_redact_others: bool) -> TimelineRow {
    match item.kind() {
        TimelineItemKind::Virtual(VirtualTimelineItem::DateDivider(ts)) => TimelineRow::DateDivider { ts: ts.0.into() },
        TimelineItemKind::Virtual(VirtualTimelineItem::ReadMarker) => TimelineRow::ReadMarker,
        TimelineItemKind::Virtual(VirtualTimelineItem::TimelineStart) => TimelineRow::Start,
        TimelineItemKind::Event(event) => {
            TimelineRow::Event(Box::new(event_row(&item.unique_id().0, event, own, can_redact_others)))
        }
    }
}

pub(crate) fn event_row(id: &str, event: &EventTimelineItem, own: &UserId, can_redact_others: bool) -> EventRow {
    let sender = event.sender();
    let profile = event.sender_profile();
    let content = event.content();
    let msglike = content.as_msglike();
    let reply = msglike.and_then(|m| m.in_reply_to.as_ref()).map(|reply| match &reply.event {
        TimelineDetails::Ready(embedded) => ReplyPreview {
            event_id: Arc::from(reply.event_id.as_str()),
            sender_name: Some(profile_name(&embedded.sender_profile, &embedded.sender)),
            sender_avatar: profile_avatar(&embedded.sender_profile),
            text: Some(one_line(&convert_content(&embedded.content, &embedded.sender, &embedded.sender_profile).summary())),
        },
        _ => ReplyPreview { event_id: Arc::from(reply.event_id.as_str()), sender_name: None, sender_avatar: None, text: None },
    });
    let thread = msglike.and_then(|m| m.thread_summary.as_ref()).map(|summary| ThreadInfo {
        replies: summary.num_replies,
        latest: match &summary.latest_event {
            TimelineDetails::Ready(latest) => {
                Some(one_line(&convert_content(&latest.content, &latest.sender, &latest.sender_profile).summary()))
            }
            _ => None,
        },
    });
    let reactions = event
        .reactions()
        .iter()
        .map(|(key, senders)| Reaction {
            key: Arc::from(key.as_str()),
            count: senders.len() as u32,
            mine: senders.contains_key(own),
            senders: senders.keys().map(|s| Arc::from(s.as_str())).collect(),
        })
        .collect();
    let converted = convert_content_with(content, sender, profile, Some(own), can_redact_others, event.is_editable());
    EventRow {
        id: Arc::from(id),
        item: ItemKey(event.identifier()),
        event_id: event.event_id().map(|e| Arc::from(e.as_str())),
        sender: Arc::from(sender.as_str()),
        sender_name: profile_name(profile, sender),
        sender_avatar: profile_avatar(profile),
        own: event.is_own(),
        ts: event.timestamp().0.into(),
        edited: content.as_message().is_some_and(|m| m.is_edited()) || content.as_poll().is_some_and(|p| p.is_edit()),
        reply,
        thread,
        reactions,
        receipts: receipts(event),
        send: match event.send_state() {
            None => SendState::Remote,
            Some(EventSendState::NotSentYet { progress: Some(upload) }) if upload.progress.total > 0 => {
                SendState::Uploading { sent: upload.progress.current as u64, total: upload.progress.total as u64 }
            }
            Some(EventSendState::NotSentYet { .. }) => SendState::Sending,
            Some(EventSendState::SendingFailed { error, is_recoverable }) => {
                SendState::Failed { recoverable: *is_recoverable, reason: error.to_string().into() }
            }
            Some(EventSendState::Sent { .. }) => SendState::Sent,
        },
        shield: shield(event.get_shield(false)),
        editable: event.is_editable(),
        can_reply: event.can_be_replied_to(),
        content: converted,
    }
}

fn receipts(event: &EventTimelineItem) -> Arc<[ReadReceipt]> {
    let mut receipts: Vec<ReadReceipt> = event
        .read_receipts()
        .iter()
        .map(|(user, receipt)| ReadReceipt { user: Arc::from(user.as_str()), ts: receipt.ts.map(|ts| ts.0.into()) })
        .collect();
    receipts.sort_by_key(|r| std::cmp::Reverse(r.ts));
    receipts.into()
}

fn shield(state: TimelineEventShieldState) -> Shield {
    use TimelineEventShieldStateCode as Code;
    let text = |code| match code {
        Code::AuthenticityNotGuaranteed => {
            tr!("The authenticity of this encrypted message can't be guaranteed on this device.")
        }
        Code::UnknownDevice => tr!("Encrypted by an unknown or deleted device."),
        Code::UnsignedDevice => tr!("Encrypted by a device not verified by its owner."),
        Code::UnverifiedIdentity => tr!("Encrypted by an unverified user."),
        Code::VerificationViolation => tr!("Sender's verified identity has changed."),
        Code::MismatchedSender => tr!("The sender of the event does not match the owner of the device that sent it."),
        Code::SentInClear => tr!("Not encrypted."),
    };
    match state {
        TimelineEventShieldState::None => Shield::None,
        TimelineEventShieldState::Grey { code } => Shield::Grey(text(code)),
        TimelineEventShieldState::Red { code } => Shield::Red(text(code)),
    }
}

pub(crate) fn convert_content(content: &TimelineItemContent, sender: &UserId, profile: &TimelineDetails<Profile>) -> Content {
    convert_content_with(content, sender, profile, None, false, false)
}

/// Converts an item for a timeline row, where the viewer's own ID, moderation rights and edit
/// permission shape what a poll offers them.
fn convert_content_with(
    content: &TimelineItemContent,
    sender: &UserId,
    profile: &TimelineDetails<Profile>,
    own: Option<&UserId>,
    can_redact_others: bool,
    can_edit: bool,
) -> Content {
    match content {
        TimelineItemContent::MsgLike(msglike) => match &msglike.kind {
            MsgLikeKind::Message(message) => message_content(message.msgtype()),
            MsgLikeKind::Sticker(sticker) => {
                let sticker = sticker.content();
                Content::Sticker(Media {
                    name: Arc::from(sticker.body.as_str()),
                    source: MediaRef::new(sticker.source.clone().into()),
                    thumbnail: None,
                    mime: sticker.info.mimetype.as_deref().map(Arc::from),
                    size: sticker.info.size.map(u64::from),
                    width: px(sticker.info.width),
                    height: px(sticker.info.height),
                    duration_ms: None,
                    voice: None,
                    caption: None,
                })
            }
            MsgLikeKind::Poll(poll) => {
                Content::Poll(poll_content(poll, sender, own, can_redact_others, can_edit))
            }
            MsgLikeKind::Redacted => Content::Redacted,
            MsgLikeKind::UnableToDecrypt(encrypted) => Content::Undecryptable { reason: utd_reason(encrypted) },
            MsgLikeKind::Other(other) => Content::Unsupported(tr!("Unsupported event: {kind}", kind = other.event_type()).into()),
            MsgLikeKind::LiveLocation(share) => Content::LiveLocation(location::live(share)),
        },
        TimelineItemContent::MembershipChange(change) => {
            let who = change.display_name().unwrap_or_else(|| change.user_id().localpart().to_owned());
            let actor = profile_name(profile, sender);
            let text = match change.change() {
                Some(MembershipChange::Joined | MembershipChange::InvitationAccepted) => tr!("{who} joined the room", who),
                Some(MembershipChange::Left) => tr!("{who} left the room", who),
                Some(MembershipChange::Banned | MembershipChange::KickedAndBanned) => tr!("{actor} banned {who}", actor, who),
                Some(MembershipChange::Unbanned) => tr!("{actor} unbanned {who}", actor, who),
                Some(MembershipChange::Kicked) => tr!("{actor} removed {who}", actor, who),
                Some(MembershipChange::Invited) => tr!("{actor} invited {who}", actor, who),
                Some(MembershipChange::InvitationRejected) => tr!("{who} rejected the invitation", who),
                Some(MembershipChange::InvitationRevoked) => tr!("{actor} revoked the invitation for {who}", actor, who),
                Some(MembershipChange::Knocked) => tr!("{who} requested to join", who),
                Some(MembershipChange::KnockAccepted) => tr!("{actor} allowed {who} to join", actor, who),
                Some(MembershipChange::KnockRetracted) => tr!("{who} cancelled their request to join", who),
                Some(MembershipChange::KnockDenied) => tr!("{actor} rejected {who}'s request to join", actor, who),
                _ => tr!("{who} changed their membership", who),
            };
            Content::State { kind: StateKind::Membership, text: text.into() }
        }
        TimelineItemContent::ProfileChange(change) => {
            let who = change.user_id().localpart();
            let (kind, text) = match (change.displayname_change(), change.avatar_url_change()) {
                (Some(name), _) => {
                    let text = match (&name.old, &name.new) {
                        (Some(old), Some(new)) => tr!("{old} changed their display name to {new}", old, new),
                        (None, Some(new)) => tr!("{who} set their display name to {new}", who, new),
                        (Some(old), None) => tr!("{old} removed their display name", old),
                        (None, None) => tr!("{who} changed their display name", who),
                    };
                    (StateKind::DisplayName, text)
                }
                (None, Some(_)) => {
                    (StateKind::Avatar, tr!("{who} changed their profile picture", who = profile_name(profile, sender)))
                }
                (None, None) => (StateKind::Other, tr!("{who} updated their profile", who)),
            };
            Content::State { kind, text: text.into() }
        }
        TimelineItemContent::OtherState(state) => {
            let actor = profile_name(profile, sender);
            Content::State { kind: StateKind::Other, text: state_text(&actor, state.content()).into() }
        }
        TimelineItemContent::FailedToParseMessageLike { event_type, .. } => {
            Content::Unsupported(tr!("Couldn't read this {kind} event", kind = event_type).into())
        }
        TimelineItemContent::FailedToParseState { event_type, .. } => {
            Content::State { kind: StateKind::Other, text: tr!("Couldn't read this {kind} change", kind = event_type).into() }
        }
        TimelineItemContent::CallInvite | TimelineItemContent::RtcNotification { .. } => {
            Content::Call(tr!("{who} started a call", who = profile_name(profile, sender)).into())
        }
    }
}

fn poll_content(
    poll: &matrix_sdk_ui::timeline::PollState,
    sender: &UserId,
    own: Option<&UserId>,
    can_redact_others: bool,
    can_edit: bool,
) -> vm::Poll {
    let results = poll.results();
    let ended = results.end_time.is_some();
    let votes_of = |id: &str| results.votes.get(id).map_or(0, Vec::len);
    let max_votes = results.answers.iter().map(|answer| votes_of(&answer.id)).max().unwrap_or(0);
    let total_votes: u32 = results.answers.iter().map(|answer| votes_of(&answer.id) as u32).sum();
    let answers: Box<[vm::PollAnswer]> = results
        .answers
        .iter()
        .map(|answer| {
            let voters = results.votes.get(&answer.id).map_or(&[][..], Vec::as_slice);
            let votes = voters.len() as u32;
            vm::PollAnswer {
                id: Arc::from(answer.id.as_str()),
                text: Arc::from(answer.text.as_str()),
                votes,
                mine: own.is_some_and(|own| voters.iter().any(|voter| voter == own)),
                winner: ended && votes > 0 && votes as usize == max_votes,
            }
        })
        .collect();
    let disclosed = matches!(results.kind, PollKind::Disclosed);
    let max_selections = u32::try_from(results.max_selections).unwrap_or(u32::MAX);
    let own_poll = own.is_some_and(|own| own == sender);
    vm::Poll {
        question: Arc::from(results.question),
        answers,
        total_votes,
        disclosed,
        max_selections,
        ended,
        can_end: !ended && (own_poll || can_redact_others),
        can_edit,
    }
}

fn state_text(actor: &str, change: &AnyOtherStateEventContentChange) -> String {
    use AnyOtherStateEventContentChange as C;
    use matrix_sdk::ruma::events::StateEventContentChange::Original;
    match change {
        C::RoomCreate(_) => tr!("{actor} created the room", actor),
        C::RoomName(Original { content, .. }) => tr!("{actor} changed the room name to {name}", actor, name = content.name),
        C::RoomTopic(Original { content, .. }) => tr!("{actor} changed the topic to \"{topic}\"", actor, topic = content.topic),
        C::RoomAvatar(_) => tr!("{actor} changed the room avatar", actor),
        C::RoomEncryption(_) => tr!("Messages in this room are end-to-end encrypted").into(),
        C::RoomJoinRules(_) => tr!("{actor} changed who can join this room", actor),
        C::RoomHistoryVisibility(_) => tr!("{actor} changed who can read history", actor),
        C::RoomGuestAccess(_) => tr!("{actor} changed guest access", actor),
        C::RoomPowerLevels(_) => tr!("{actor} changed the power levels", actor),
        C::RoomPinnedEvents(_) => tr!("{actor} changed the pinned messages", actor),
        C::RoomCanonicalAlias(_) => tr!("{actor} changed the room address", actor),
        C::RoomTombstone(_) => tr!("This room has been replaced and is no longer active").into(),
        C::RoomServerAcl(_) => tr!("{actor} changed the server access list", actor),
        C::RoomThirdPartyInvite(_) => tr!("{actor} sent an invitation", actor),
        C::SpaceChild(_) | C::SpaceParent(_) => tr!("{actor} changed the space", actor),
        _ => tr!("{actor} changed the room settings", actor),
    }
}

fn utd_reason(encrypted: &EncryptedMessage) -> &'static str {
    match encrypted.utd_cause() {
        Some(UtdCause::SentBeforeWeJoined) => tr!("You don't have access to this message"),
        Some(UtdCause::VerificationViolation) => tr!("Sender's verified identity was reset"),
        Some(UtdCause::UnsignedDevice | UtdCause::UnknownDevice) => tr!("Sent from an insecure device"),
        Some(UtdCause::HistoricalMessageAndBackupIsDisabled) => tr!("Historical messages are not available on this device"),
        Some(UtdCause::HistoricalMessageAndDeviceIsUnverified) => tr!("You need to verify this device for access to historical messages"),
        Some(UtdCause::WithheldForUnverifiedOrInsecureDevice) => tr!("You don't have access to this message"),
        Some(UtdCause::WithheldBySender) => tr!("The sender has blocked you from receiving this message"),
        _ => tr!("Waiting for this message"),
    }
}

fn rich(plain: &str, formatted: Option<&FormattedBody>) -> RichText {
    match formatted {
        Some(f) if f.format == MessageFormat::Html => html::to_rich(&f.body),
        _ => RichText::plain_text(plain),
    }
}

fn caption(caption: Option<&str>, formatted: Option<&FormattedBody>) -> Option<RichText> {
    caption.map(|c| rich(c, formatted))
}

fn px(size: Option<UInt>) -> Option<u32> {
    size.map(|v| u32::try_from(u64::from(v)).unwrap_or(u32::MAX))
}

pub(crate) fn message_content(msgtype: &MessageType) -> Content {
    let size = |s: Option<UInt>| s.map(u64::from);
    match msgtype {
        MessageType::Text(text) => {
            let body = rich(&text.body, text.formatted.as_ref());
            Content::Text { only_emoji: only_emoji(&text.body), kind: TextKind::Text, body }
        }
        MessageType::Emote(emote) => {
            Content::Text { kind: TextKind::Emote, body: rich(&emote.body, emote.formatted.as_ref()), only_emoji: false }
        }
        MessageType::Notice(notice) => {
            Content::Text { kind: TextKind::Notice, body: rich(&notice.body, notice.formatted.as_ref()), only_emoji: false }
        }
        MessageType::ServerNotice(notice) => {
            Content::Text { kind: TextKind::Notice, body: RichText::plain_text(&notice.body), only_emoji: false }
        }
        MessageType::Image(image) => {
            let info = image.info.as_deref();
            Content::Image(Media {
                name: Arc::from(image.filename()),
                source: MediaRef::new(image.source.clone()),
                thumbnail: info.and_then(|i| i.thumbnail_source.clone()).map(MediaRef::new),
                mime: info.and_then(|i| i.mimetype.as_deref()).map(Arc::from),
                size: size(info.and_then(|i| i.size)),
                width: px(info.and_then(|i| i.width)),
                height: px(info.and_then(|i| i.height)),
                duration_ms: None,
                voice: None,
                caption: caption(image.caption(), image.formatted_caption()),
            })
        }
        MessageType::Video(video) => {
            let info = video.info.as_deref();
            Content::Video(Media {
                name: Arc::from(video.filename()),
                source: MediaRef::new(video.source.clone()),
                thumbnail: info.and_then(|i| i.thumbnail_source.clone()).map(MediaRef::new),
                mime: info.and_then(|i| i.mimetype.as_deref()).map(Arc::from),
                size: size(info.and_then(|i| i.size)),
                width: px(info.and_then(|i| i.width)),
                height: px(info.and_then(|i| i.height)),
                duration_ms: info.and_then(|i| i.duration).map(|d| d.as_millis() as u64),
                voice: None,
                caption: caption(video.caption(), video.formatted_caption()),
            })
        }
        MessageType::Audio(audio) => {
            let info = audio.info.as_deref();
            let details = audio.audio.as_ref();
            Content::Audio(Media {
                name: Arc::from(audio.filename()),
                source: MediaRef::new(audio.source.clone()),
                thumbnail: None,
                mime: info.and_then(|i| i.mimetype.as_deref()).map(Arc::from),
                size: size(info.and_then(|i| i.size)),
                width: None,
                height: None,
                duration_ms: info.and_then(|i| i.duration).or(details.map(|d| d.duration)).map(|d| d.as_millis() as u64),
                voice: audio.voice.is_some().then(|| {
                    let waveform = details.map_or(&[][..], |d| &d.waveform);
                    waveform.iter().map(|a| u64::from(a.get()) as f32 / f32::from(UnstableAmplitude::MAX)).collect()
                }),
                caption: caption(audio.caption(), audio.formatted_caption()),
            })
        }
        MessageType::File(file) => {
            let info = file.info.as_deref();
            Content::File(Media {
                name: Arc::from(file.filename()),
                source: MediaRef::new(file.source.clone()),
                thumbnail: info.and_then(|i| i.thumbnail_source.clone()).map(MediaRef::new),
                mime: info.and_then(|i| i.mimetype.as_deref()).map(Arc::from),
                size: size(info.and_then(|i| i.size)),
                width: None,
                height: None,
                duration_ms: None,
                voice: None,
                caption: caption(file.caption(), file.formatted_caption()),
            })
        }
        MessageType::Location(shared) => Content::Location(location::shared(shared)),
        MessageType::VerificationRequest(_) => Content::State { kind: StateKind::Other, text: tr!("Requested verification").into() },
        other => Content::Text { kind: TextKind::Text, body: RichText::plain_text(other.body()), only_emoji: false },
    }
}

/// Element enlarges messages of at most a few emoji and nothing else.
fn only_emoji(body: &str) -> bool {
    let trimmed = body.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= 24
        && trimmed.chars().all(|c| {
            c.is_whitespace()
                || matches!(c as u32,
                    0x200D | 0xFE0F | 0x20E3 | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0x1F000..=0x1FAFF | 0xE0020..=0xE007F)
        })
}

impl vm::RoomDetails {
    pub(crate) async fn load(room: &Room) -> Self {
        let own = room.own_user_id().to_owned();
        // Read once: a sync between two readings could make the flags below contradict each other.
        let state = room.state();
        let left = matches!(state, RoomState::Left | RoomState::Banned);
        let power = crate::room_admin::power_levels(room).await;
        let inviter = match state {
            RoomState::Invited => room.invite_details().await.ok().map(|invite| match invite.inviter {
                Some(member) => Arc::from(member.name()),
                None => Arc::from(invite.inviter_id.as_str()),
            }),
            _ => None,
        };
        Self {
            id: Arc::from(room.room_id().as_str()),
            name: room_name(room),
            topic: room.topic().map(Arc::from),
            avatar: room.avatar_url().map(|uri| MediaRef::plain(&uri)),
            encrypted: room.encryption_state().is_encrypted(),
            is_dm: room.is_direct().await.unwrap_or(false),
            joined_members: room.joined_members_count(),
            can_send: !left && power.as_ref().is_none_or(|p| {
                p.user_can_send_message(&own, MessageLikeEventType::RoomMessage)
            }),
            can_redact_others: power.as_ref().is_some_and(|p| p.user_can_redact_event_of_other(&own)),
            is_invite: state == RoomState::Invited,
            knocked: state == RoomState::Knocked,
            inviter,
            tombstoned: room.is_tombstoned(),
            successor: room_settings::successor(room).await,
            predecessor: room_settings::predecessor(room),
            left,
            is_space: room.is_space(),
            public: room.is_public().unwrap_or(false),
            alias: room.canonical_alias().map(|alias| Arc::from(alias.as_str())),
            favourite: room.is_favourite(),
            low_priority: room.is_low_priority(),
            notify: notify_mode(room),
            unread_messages: room.num_unread_messages(),
            unread_mentions: room.num_unread_mentions(),
            pinned: room.pinned_event_ids().unwrap_or_default().iter().map(|id| Arc::from(id.as_str())).collect(),
            perms: power.as_ref().map_or_else(Default::default, |p| vm::Permissions {
                invite: p.user_can_invite(&own),
                kick: p.user_can_kick(&own),
                ban: p.user_can_ban(&own),
                edit_details: [StateEventType::RoomName, StateEventType::RoomTopic, StateEventType::RoomAvatar]
                    .into_iter()
                    .all(|kind| p.user_can_send_state(&own, kind)),
                pin: p.user_can_send_state(&own, StateEventType::RoomPinnedEvents),
                roles: p.user_can_send_state(&own, StateEventType::RoomPowerLevels),
                upgrade: p.user_can_send_state(&own, StateEventType::RoomTombstone),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use ferrune_l10n::{Language, isolate, set_language};
    use matrix_sdk::RoomDisplayName;

    use super::{display_name, one_line, only_emoji, PREVIEW_CHARS};

    #[test]
    fn media_dimensions_do_not_wrap() {
        assert_eq!(super::px(super::UInt::new(4_294_967_296)), Some(u32::MAX));
    }

    #[test]
    fn names_made_of_members_read_as_the_sdk_writes_them() {
        let _language = isolate();
        for name in ["Ann, Bob", "Ann, Bob, and 3 others", "3 people", "The people", "Ann, and others"] {
            assert_eq!(&*display_name(&RoomDisplayName::Calculated(name.to_owned())), name);
        }
        for name in [RoomDisplayName::Empty, RoomDisplayName::EmptyWas("Ann".into())] {
            assert_eq!(*display_name(&name), name.to_string());
        }
        set_language(Language::German);
        let named = RoomDisplayName::Named("Empty Room".into());
        assert_eq!(&*display_name(&named), "Empty Room", "what people call a room is theirs");
    }

    #[test]
    fn only_emoji_matches_element() {
        assert!(only_emoji("🎉"));
        assert!(only_emoji("👍🏽 ❤️"));
        assert!(only_emoji("🇬🇧"));
        assert!(!only_emoji("ok 👍"));
        assert!(!only_emoji(""));
    }

    #[test]
    fn one_line_collapses_and_caps() {
        assert_eq!(&*one_line("  Cards:\n- one\n\n- two\t three \r\n"), "Cards: - one - two three");
        let long = one_line(&"é\n".repeat(500));
        assert!(long.chars().count() <= PREVIEW_CHARS);
        assert!(long.chars().count() > PREVIEW_CHARS - 5);
        assert!(!long.ends_with(' '));
    }
}
