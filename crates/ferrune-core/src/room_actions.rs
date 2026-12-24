//! Actions on the open room that slash commands offer beyond the room's panels.

use std::{path::PathBuf, sync::Arc};

use matrix_sdk::{
    Client, Room,
    ruma::{
        Int, MxcUri, OwnedMxcUri, OwnedRoomId, RoomOrAliasId, RoomVersionId, UserId,
        api::client::room::upgrade_room,
        events::{
            AnySyncStateEvent, StateEventType,
            room::{
                member::{MembershipState, RoomMemberEventContent},
                message::RoomMessageEventContent,
            },
        },
    },
};

use crate::{Event, engine::Ctx};

/// What the UI asks for.
#[derive(Debug)]
pub enum RoomAction {
    /// Our display name in this room only; `None` goes back to the account's.
    Nick(Option<String>),
    /// Our avatar in this room only.
    Avatar(AvatarSource),
    /// The account's avatar, already uploaded.
    AccountAvatar(String),
    /// Invite with a reason the invited user sees.
    Invite { user: Arc<str>, reason: String },
    /// Give a user this power level; `None` the room's default.
    PowerLevel { user: Arc<str>, level: Option<i64> },
    /// List the room among direct chats, or stop.
    SetDirect(bool),
    /// Encrypt what follows with a new room key.
    DiscardSession,
    /// Replace the room with one of this version; answered with [`Event::Navigate`] to it.
    Upgrade(String),
    /// Leave the room with this ID or address, not necessarily the open one.
    Leave(String),
    /// Send a direct message, creating the chat if needed; answered with [`Event::Navigate`].
    Message { user: Arc<str>, body: String },
}

#[derive(Debug)]
pub enum AvatarSource {
    /// An uploaded image's `mxc:` address.
    Uploaded(String),
    File(PathBuf),
}

/// Runs `action` in `room`, the open one.
pub(crate) fn handle(ctx: Arc<Ctx>, room: Room, action: RoomAction) {
    let tasks = ctx.tasks();
    tasks.spawn(async move {
        let failed = match &action {
            RoomAction::Nick(_) => "Couldn't change your name in this room",
            RoomAction::Avatar(_) => "Couldn't change your avatar in this room",
            RoomAction::AccountAvatar(_) => "Couldn't change your avatar",
            RoomAction::Invite { .. } => "Couldn't invite the user",
            RoomAction::PowerLevel { .. } => "Couldn't change the user's power level",
            RoomAction::SetDirect(_) => "Couldn't convert the room",
            RoomAction::DiscardSession => "Couldn't discard the encryption session",
            RoomAction::Upgrade(_) => "Couldn't upgrade the room",
            RoomAction::Leave(_) => "Couldn't leave the room",
            RoomAction::Message { .. } => "Couldn't send the message",
        };
        match run(&room, action).await {
            Ok(Done::Quiet) => {}
            Ok(Done::Notice(notice)) => ctx.emit(Event::Notice(notice)),
            Ok(Done::Navigate(room)) => ctx.emit(Event::Navigate(room.as_str().into())),
            Err(err) => ctx.error(failed, err),
        }
    });
}

enum Done {
    /// The change shows by itself.
    Quiet,
    Notice(String),
    Navigate(OwnedRoomId),
}

async fn run(room: &Room, action: RoomAction) -> Result<Done, String> {
    let client = room.client();
    match action {
        RoomAction::Nick(name) => {
            let name = match name {
                Some(name) => Some(name),
                None => client.account().get_display_name().await.map_err(|err| err.to_string())?,
            };
            edit_own_member(room, |content| content.displayname = name).await?;
            Ok(Done::Quiet)
        }
        RoomAction::Avatar(source) => {
            let url = match source {
                AvatarSource::Uploaded(url) => mxc(&url)?,
                AvatarSource::File(path) => upload(&client, path).await?,
            };
            edit_own_member(room, |content| content.avatar_url = Some(url)).await?;
            Ok(Done::Quiet)
        }
        RoomAction::AccountAvatar(url) => {
            client.account().set_avatar_url(Some(&mxc(&url)?)).await.map_err(|err| err.to_string())?;
            Ok(Done::Notice("Avatar updated".into()))
        }
        RoomAction::Invite { user, reason } => {
            let user = UserId::parse(&*user).map_err(|err| err.to_string())?;
            // The invite endpoint's request has no reason in ruma; the membership event does.
            let mut content = RoomMemberEventContent::new(MembershipState::Invite);
            content.reason = Some(reason);
            room.send_state_event_for_key(&user, content).await.map_err(|err| err.to_string())?;
            Ok(Done::Notice(format!("Invited {user}")))
        }
        RoomAction::PowerLevel { user, level } => {
            let user = UserId::parse(&*user).map_err(|err| err.to_string())?;
            let level = match level {
                Some(level) => Int::new(level).ok_or("that power level is out of range")?,
                None => room.power_levels().await.map_err(|err| err.to_string())?.users_default,
            };
            room.update_power_levels(vec![(&user, level)]).await.map_err(|err| err.to_string())?;
            Ok(Done::Notice(format!("{user} now has power level {level}")))
        }
        RoomAction::SetDirect(direct) => {
            room.set_is_direct(direct).await.map_err(|err| err.to_string())?;
            Ok(Done::Notice(if direct { "This room is now a direct chat" } else { "This direct chat is now a room" }.into()))
        }
        RoomAction::DiscardSession => {
            room.discard_room_key().await.map_err(|err| err.to_string())?;
            Ok(Done::Notice("New messages in this room will use a new encryption session".into()))
        }
        RoomAction::Upgrade(version) => {
            let version = RoomVersionId::try_from(version.as_str()).map_err(|err| err.to_string())?;
            let request = upgrade_room::v3::Request::new(room.room_id().to_owned(), version);
            let response = client.send(request).await.map_err(|err| err.to_string())?;
            wait_for(&client, &response.replacement_room).await?;
            Ok(Done::Navigate(response.replacement_room))
        }
        RoomAction::Leave(address) => {
            let target = RoomOrAliasId::parse(&address).map_err(|_| format!("{address} isn't a room address like #room:example.org"))?;
            let id = match OwnedRoomId::try_from(target) {
                Ok(id) => id,
                Err(alias) => client.resolve_room_alias(&alias).await.map_err(|err| err.to_string())?.room_id,
            };
            let room = client.get_room(&id).ok_or_else(|| format!("you aren't in {address}"))?;
            room.leave().await.map_err(|err| err.to_string())?;
            Ok(Done::Notice(format!("You left {address}")))
        }
        RoomAction::Message { user, body } => {
            let user = UserId::parse(&*user).map_err(|err| err.to_string())?;
            let room = match client.get_dm_room(&user) {
                Some(room) => room,
                None => client.create_dm(&user).await.map_err(|err| err.to_string())?,
            };
            room.send_queue().send(RoomMessageEventContent::text_plain(body).into()).await.map_err(|err| err.to_string())?;
            Ok(Done::Navigate(room.room_id().to_owned()))
        }
    }
}

/// Changes our member event of `room`, leaving the account's profile alone.
async fn edit_own_member(room: &Room, edit: impl FnOnce(&mut RoomMemberEventContent)) -> Result<(), String> {
    let user = room.own_user_id();
    let event = room
        .get_state_event(StateEventType::RoomMember, user.as_str())
        .await
        .map_err(|err| err.to_string())?
        .and_then(|raw| raw.deserialize().ok())
        .and_then(|event| match event.as_sync() {
            Some(AnySyncStateEvent::RoomMember(event)) => event.as_original().map(|event| event.content.clone()),
            _ => None,
        });
    let mut content = event.unwrap_or_else(|| RoomMemberEventContent::new(MembershipState::Join));
    edit(&mut content);
    room.send_state_event_for_key(user, content).await.map_err(|err| err.to_string())?;
    Ok(())
}

fn mxc(url: &str) -> Result<OwnedMxcUri, String> {
    let url = <&MxcUri>::from(url);
    url.validate().map_err(|_| format!("{url} isn't an mxc: address"))?;
    Ok(url.to_owned())
}

async fn upload(client: &Client, path: PathBuf) -> Result<OwnedMxcUri, String> {
    let mime = mime_guess::from_path(&path).first().filter(|mime| mime.type_() == mime_guess::mime::IMAGE);
    let mime = mime.ok_or("choose a PNG, JPEG, GIF or WebP image")?;
    let data = tokio::fs::read(&path).await.map_err(|err| err.to_string())?;
    client.media().upload(&mime, data, None).await.map(|response| response.content_uri).map_err(|err| err.to_string())
}

/// Waits until sync has brought in `room`, which the server just created.
async fn wait_for(client: &Client, room: &OwnedRoomId) -> Result<(), String> {
    for _ in 0..60 {
        if client.get_room(room).is_some() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    Err("upgraded, but the new room hasn't arrived yet".into())
}
