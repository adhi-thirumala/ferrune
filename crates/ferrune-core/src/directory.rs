//! Finding and making rooms: create room or space, start a direct chat, the user directory,
//! the public room directory and joining by address or matrix.to link.

use std::sync::Arc;

use matrix_sdk::{
    Client,
    ruma::{
        MatrixToUri, MatrixUri, OwnedRoomId, OwnedRoomOrAliasId, OwnedServerName, RoomId, RoomOrAliasId, ServerName, UInt,
        UserId,
        api::client::{
            directory::get_public_rooms_filtered,
            room::{
                Visibility,
                create_room::v3::{CreationContent, Request as CreateRoomRequest, RoomPreset},
            },
        },
        directory::Filter,
        events::{
            EmptyStateKey, InitialStateEvent,
            room::encryption::RoomEncryptionEventContent,
            space::{child::SpaceChildEventContent, parent::SpaceParentEventContent},
        },
        matrix_uri::MatrixId,
        room::RoomType,
        serde::Raw,
    },
};

use crate::{
    Command, Event,
    engine::Ctx,
    vm::{MediaRef, Member},
};

/// Results per user directory or public room search.
const LIMIT: u32 = 30;

/// What the create room dialog asks for.
#[derive(Debug)]
pub struct NewRoom {
    pub name: String,
    pub topic: String,
    /// Anyone can find and join it; private rooms are invite only.
    pub public: bool,
    pub encrypted: bool,
    pub space: bool,
    /// Add the new room to this space.
    pub parent: Option<Arc<str>>,
    pub invite: Box<[Arc<str>]>,
}

/// One room in the public room directory.
#[derive(Clone, Debug, PartialEq)]
pub struct PublicRoom {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub topic: Option<Arc<str>>,
    pub alias: Option<Arc<str>>,
    pub avatar: Option<MediaRef>,
    pub members: u64,
    pub is_space: bool,
    pub joined: bool,
}

/// Handles directory commands; hands back any other command.
pub(crate) fn command(ctx: &Arc<Ctx>, client: &Client, command: Command) -> Option<Command> {
    let (ctx, client) = (ctx.clone(), client.clone());
    match command {
        Command::CreateRoom(room) => {
            ctx.tasks().spawn(async move {
                match create(&client, room).await {
                    Ok(id) => ctx.emit(Event::Navigate(Arc::from(id.as_str()))),
                    Err(err) => ctx.error("Couldn't create the room", err),
                }
            });
        }
        Command::StartDm(user) => {
            ctx.tasks().spawn(async move {
                let user = match UserId::parse(&*user) {
                    Ok(user) => user,
                    Err(err) => return ctx.error(&format!("{user} isn't a user ID"), err),
                };
                let room = match client.get_dm_room(&user) {
                    Some(room) => Ok(room),
                    None => client.create_dm(&user).await,
                };
                match room {
                    Ok(room) => ctx.emit(Event::Navigate(Arc::from(room.room_id().as_str()))),
                    Err(err) => ctx.error(&format!("Couldn't start a chat with {user}"), err),
                }
            });
        }
        Command::SearchUsers(query) => {
            ctx.tasks().spawn(async move {
                let term = query.trim();
                let found = client.search_users(term, LIMIT.into()).await;
                let mut users: Vec<Member> = match found {
                    Ok(response) => response
                        .results
                        .into_iter()
                        .map(|user| Member {
                            name: Arc::from(user.display_name.as_deref().unwrap_or(user.user_id.localpart())),
                            avatar: user.avatar_url.as_deref().map(MediaRef::plain),
                            user_id: Arc::from(user.user_id.as_str()),
                        })
                        .collect(),
                    Err(err) => return ctx.error("Couldn't search for users", err),
                };
                // A full user ID is always offered, even when the directory doesn't know it.
                if let Ok(user) = UserId::parse(term)
                    && !users.iter().any(|u| *u.user_id == *user.as_str())
                {
                    users.insert(0, Member { user_id: Arc::from(user.as_str()), name: Arc::from(user.localpart()), avatar: None });
                }
                users.retain(|u| client.user_id().is_none_or(|own| *u.user_id != *own.as_str()));
                ctx.emit(Event::UserDirectory { query, users: users.into() });
            });
        }
        Command::SearchPublicRooms { query, server, since } => {
            ctx.tasks().spawn(async move {
                let server = match server.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ServerName::parse) {
                    Some(Ok(server)) => Some(server),
                    Some(Err(err)) => return ctx.error("That isn't a server name", err),
                    None => None,
                };
                let mut filter = Filter::new();
                filter.generic_search_term = Some(query.trim().to_owned()).filter(|q| !q.is_empty());
                let mut request = get_public_rooms_filtered::v3::Request::new();
                request.filter = filter;
                request.server = server;
                request.limit = Some(UInt::from(LIMIT));
                request.since = since.clone();
                let response = match client.public_rooms_filtered(request).await {
                    Ok(response) => response,
                    Err(err) => return ctx.error("Couldn't search the room directory", err),
                };
                let rooms = response
                    .chunk
                    .into_iter()
                    .map(|room| PublicRoom {
                        joined: client.get_room(&room.room_id).is_some_and(|r| r.state() == matrix_sdk::RoomState::Joined),
                        id: Arc::from(room.room_id.as_str()),
                        name: Arc::from(
                            room.name
                                .as_deref()
                                .or(room.canonical_alias.as_ref().map(|a| a.as_str()))
                                .unwrap_or(room.room_id.as_str()),
                        ),
                        topic: room.topic.as_deref().map(Arc::from),
                        alias: room.canonical_alias.as_ref().map(|a| Arc::from(a.as_str())),
                        avatar: room.avatar_url.as_deref().map(MediaRef::plain),
                        members: room.num_joined_members.into(),
                        is_space: room.room_type == Some(RoomType::Space),
                    })
                    .collect();
                ctx.emit(Event::PublicRooms { query, append: since.is_some(), rooms, next: response.next_batch });
            });
        }
        Command::JoinByAddress { address, via } => {
            ctx.tasks().spawn(async move {
                let (target, mut servers) = match parse_address(address.trim()) {
                    Ok(parsed) => parsed,
                    Err(err) => return ctx.error("Couldn't join", err),
                };
                servers.extend(via.iter().filter_map(|server| ServerName::parse(&**server).ok()));
                match client.join_room_by_id_or_alias(&target, &servers).await {
                    Ok(room) => ctx.emit(Event::Navigate(Arc::from(room.room_id().as_str()))),
                    Err(err) => ctx.error(&format!("Couldn't join {target}"), err),
                }
            });
        }
        command => return Some(command),
    }
    None
}

async fn create(client: &Client, room: NewRoom) -> Result<OwnedRoomId, String> {
    let invite = room.invite.iter().map(|user| UserId::parse(&**user).map_err(|err| format!("{user}: {err}"))).collect::<Result<_, _>>()?;
    let parent = match &room.parent {
        Some(parent) => {
            let id = RoomId::parse(&**parent).map_err(|err| err.to_string())?;
            Some(client.get_room(&id).ok_or_else(|| format!("you aren't in the space {parent}"))?)
        }
        None => None,
    };
    // Rooms are filed under a space through our own server, which we know is in both.
    let via: Vec<OwnedServerName> = client.user_id().map(|user| user.server_name().to_owned()).into_iter().collect();
    let mut request = CreateRoomRequest::new();
    request.name = Some(room.name.trim().to_owned()).filter(|n| !n.is_empty());
    request.topic = Some(room.topic.trim().to_owned()).filter(|t| !t.is_empty());
    request.invite = invite;
    request.preset = Some(if room.public { RoomPreset::PublicChat } else { RoomPreset::PrivateChat });
    request.visibility = if room.public { Visibility::Public } else { Visibility::Private };
    if room.space {
        let mut creation = CreationContent::new();
        creation.room_type = Some(RoomType::Space);
        request.creation_content = Some(Raw::new(&creation).map_err(|err| err.to_string())?);
    } else if room.encrypted {
        let encryption = InitialStateEvent::new(EmptyStateKey, RoomEncryptionEventContent::with_recommended_defaults());
        request.initial_state.push(encryption.to_raw_any());
    }
    if let Some(parent) = &parent {
        let mut content = SpaceParentEventContent::new(via.clone());
        content.canonical = true;
        request.initial_state.push(InitialStateEvent::new(parent.room_id().to_owned(), content).to_raw_any());
    }
    let created = client.create_room(request).await.map_err(|err| err.to_string())?;
    let id = created.room_id().to_owned();
    if let Some(parent) = parent {
        parent
            .send_state_event_for_key(&id, SpaceChildEventContent::new(via))
            .await
            .map_err(|err| format!("created, but couldn't add it to the space: {err}"))?;
    }
    Ok(id)
}

/// A room ID or alias, bare or as a `matrix:` / matrix.to link, with the link's `via` servers.
fn parse_address(address: &str) -> Result<(OwnedRoomOrAliasId, Vec<OwnedServerName>), String> {
    if let Ok(target) = RoomOrAliasId::parse(address) {
        return Ok((target, Vec::new()));
    }
    let (id, via) = match MatrixToUri::parse(address) {
        Ok(uri) => (uri.id().clone(), uri.via().to_vec()),
        Err(_) => match MatrixUri::parse(address) {
            Ok(uri) => (uri.id().clone(), uri.via().to_vec()),
            Err(_) => return Err(format!("{address} isn't a room address like #room:example.org")),
        },
    };
    let target = match id {
        MatrixId::Room(room) => room.into(),
        MatrixId::RoomAlias(alias) => alias.into(),
        MatrixId::Event(target, _) => target,
        _ => return Err(format!("{address} doesn't point at a room")),
    };
    Ok((target, via))
}

#[cfg(test)]
mod tests {
    use super::parse_address;

    #[test]
    fn addresses_parse_as_element_accepts_them() {
        let (target, via) = parse_address("#rust:matrix.org").unwrap();
        assert_eq!(target.as_str(), "#rust:matrix.org");
        assert!(via.is_empty());

        let (target, via) = parse_address("https://matrix.to/#/!abc:example.org?via=example.org&via=other.org").unwrap();
        assert_eq!(target.as_str(), "!abc:example.org");
        assert_eq!(via.iter().map(|s| s.as_str()).collect::<Vec<_>>(), ["example.org", "other.org"]);

        let (target, _) = parse_address("matrix:r/rust:matrix.org").unwrap();
        assert_eq!(target.as_str(), "#rust:matrix.org");

        assert!(parse_address("https://matrix.to/#/@alice:example.org").is_err());
        assert!(parse_address("rust").is_err());
    }
}
