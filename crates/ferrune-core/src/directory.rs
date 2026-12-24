//! Finding and making rooms: create room or space, start a direct chat, the user directory,
//! the public room directory and joining by address or matrix.to link.

use std::{collections::BTreeMap, sync::Arc};

use ferrune_l10n::msg;
use matrix_sdk::{
    Client,
    ruma::{
        MatrixToUri, MatrixUri, OwnedRoomId, OwnedRoomOrAliasId, OwnedServerName, RoomId, RoomOrAliasId, RoomVersionId,
        ServerName, UInt, UserId,
        api::client::{
            directory::get_public_rooms_filtered,
            room::{
                Visibility,
                create_room::v3::{CreationContent, Request as CreateRoomRequest, RoomPreset},
            },
            thirdparty::get_protocols,
        },
        directory::{Filter, RoomNetwork, RoomTypeFilter},
        events::{
            EmptyStateKey, InitialStateEvent,
            room::{
                encryption::RoomEncryptionEventContent,
                join_rules::{JoinRule as RumaJoinRule, RoomJoinRulesEventContent},
            },
            space::{child::SpaceChildEventContent, parent::SpaceParentEventContent},
        },
        matrix_uri::MatrixId,
        room::{JoinRuleKind, JoinRuleSummary, RoomType},
        serde::Raw,
        thirdparty::Protocol,
    },
};

use crate::{
    Command, Event,
    engine::Ctx,
    problem::{Problem, problem},
    vm::{MediaRef, Member},
};

/// Results per user directory or public room search.
const LIMIT: u32 = 30;

/// How a room can be joined, as the create dialog, the directory, previews and space children
/// report it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JoinRule {
    /// Anyone can join without an invite.
    Public,
    /// Only invited users can join.
    #[default]
    Invite,
    /// Users can ask to join and an admin approves or denies them.
    Knock,
    /// Users in an allowed space can join.
    Restricted,
    /// Users in an allowed space can join, or anyone else can ask to join.
    KnockRestricted,
    /// A join rule this client doesn't know.
    Other,
}

impl JoinRule {
    pub fn is_knock(self) -> bool {
        matches!(self, Self::Knock | Self::KnockRestricted)
    }

    /// Whether joining directly (without knocking) can work.
    pub fn can_join(self) -> bool {
        matches!(self, Self::Public | Self::Restricted)
    }
}

impl From<&JoinRuleSummary> for JoinRule {
    fn from(rule: &JoinRuleSummary) -> Self {
        match rule {
            JoinRuleSummary::Public => Self::Public,
            JoinRuleSummary::Invite => Self::Invite,
            JoinRuleSummary::Knock => Self::Knock,
            JoinRuleSummary::Restricted(_) => Self::Restricted,
            JoinRuleSummary::KnockRestricted(_) => Self::KnockRestricted,
            _ => Self::Other,
        }
    }
}

impl From<JoinRuleKind> for JoinRule {
    fn from(rule: JoinRuleKind) -> Self {
        match rule {
            JoinRuleKind::Public => Self::Public,
            JoinRuleKind::Invite => Self::Invite,
            JoinRuleKind::Knock => Self::Knock,
            JoinRuleKind::Restricted => Self::Restricted,
            JoinRuleKind::KnockRestricted => Self::KnockRestricted,
            _ => Self::Other,
        }
    }
}

/// Which rooms a directory search returns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RoomTypeFilterChoice {
    /// Rooms and spaces alike.
    #[default]
    All,
    /// Rooms only.
    Rooms,
    /// Spaces only.
    Spaces,
}

/// Which network a directory search draws from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RoomNetworkChoice {
    /// Rooms on the Matrix homeserver directory.
    #[default]
    Matrix,
    /// Rooms from every network the homeserver knows about.
    All,
    /// One third-party network instance, by its instance ID.
    ThirdParty(Arc<str>),
}

/// A third-party network instance the homeserver can search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryNetwork {
    pub protocol: Arc<str>,
    pub instance_id: Arc<str>,
    pub description: Arc<str>,
}

/// What the create room dialog asks for.
#[derive(Debug)]
pub struct NewRoom {
    pub name: String,
    pub topic: String,
    /// Who can join: invite only, by asking to join, or anyone.
    pub join_rule: JoinRule,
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
    pub join_rule: JoinRule,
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
                    Err(err) => ctx.error(msg!("Couldn't create the room"), err),
                }
            });
        }
        Command::StartDm(user) => {
            ctx.tasks().spawn(async move {
                let user = match UserId::parse(&*user) {
                    Ok(user) => user,
                    Err(err) => return ctx.report(problem!(tr!("{user} isn't a user ID: {reason}", user, reason = err))),
                };
                let room = match client.get_dm_room(&user) {
                    Some(room) => Ok(room),
                    None => client.create_dm(&user).await,
                };
                match room {
                    Ok(room) => ctx.emit(Event::Navigate(Arc::from(room.room_id().as_str()))),
                    Err(err) => ctx.report(problem!(tr!("Couldn't start a chat with {user}: {reason}", user, reason = err))),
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
                    Err(err) => return ctx.error(msg!("Couldn't search for users"), err),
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
        Command::SearchPublicRooms { query, server, since, network, room_type } => {
            ctx.tasks().spawn(async move {
                let echoed_server = server.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
                let server = match echoed_server.as_deref().map(ServerName::parse) {
                    Some(Ok(server)) => Some(server),
                    Some(Err(err)) => return ctx.error(msg!("That isn't a server name"), err),
                    None => None,
                };
                let mut filter = Filter::new();
                filter.generic_search_term = Some(query.trim().to_owned()).filter(|q| !q.is_empty());
                filter.room_types = match room_type {
                    RoomTypeFilterChoice::All => Vec::new(),
                    RoomTypeFilterChoice::Rooms => vec![RoomTypeFilter::Default],
                    RoomTypeFilterChoice::Spaces => vec![RoomTypeFilter::Space],
                };
                let mut request = get_public_rooms_filtered::v3::Request::new();
                request.filter = filter;
                request.server = server;
                request.room_network = room_network(&network);
                request.limit = Some(UInt::from(LIMIT));
                request.since = since.clone();
                let response = match client.public_rooms_filtered(request).await {
                    Ok(response) => response,
                    Err(err) => return ctx.error(msg!("Couldn't search the room directory"), err),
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
                        join_rule: room.join_rule.into(),
                        is_space: room.room_type == Some(RoomType::Space),
                    })
                    .collect();
                ctx.emit(Event::PublicRooms {
                    query,
                    append: since.is_some(),
                    rooms,
                    next: response.next_batch,
                    server: echoed_server,
                    network,
                    room_type,
                });
            });
        }
        Command::DirectoryNetworks => {
            ctx.tasks().spawn(async move {
                let request = get_protocols::v3::Request::new();
                match client.send(request).await {
                    Ok(response) => ctx.emit(Event::DirectoryNetworks { networks: networks(response.protocols) }),
                    Err(err) => ctx.error(msg!("Couldn't load the room directory networks"), err),
                }
            });
        }
        Command::JoinByAddress { address, via } => {
            ctx.tasks().spawn(async move { crate::knocks::join_address(ctx, client, address, via).await });
        }
        command => return Some(command),
    }
    None
}

async fn create(client: &Client, room: NewRoom) -> Result<OwnedRoomId, Problem> {
    let user_id = |user: &Arc<str>| UserId::parse(&**user).map_err(|err| problem!(tr!("{problem}: {reason}", problem = user, reason = err)));
    let invite = room.invite.iter().map(user_id).collect::<Result<_, _>>()?;
    let parent = match &room.parent {
        Some(parent) => {
            let id = RoomId::parse(&**parent)?;
            Some(client.get_room(&id).ok_or_else(|| problem!(tr!("you aren't in the space {space}", space = parent)))?)
        }
        None => None,
    };
    // Rooms are filed under a space through our own server, which we know is in both.
    let via: Vec<OwnedServerName> = client.user_id().map(|user| user.server_name().to_owned()).into_iter().collect();
    let mut request = CreateRoomRequest::new();
    let public = room.join_rule == JoinRule::Public;
    let knock = room.join_rule == JoinRule::Knock;
    request.name = Some(room.name.trim().to_owned()).filter(|n| !n.is_empty());
    request.topic = Some(room.topic.trim().to_owned()).filter(|t| !t.is_empty());
    request.invite = invite;
    request.preset = Some(if public { RoomPreset::PublicChat } else { RoomPreset::PrivateChat });
    request.visibility = if public { Visibility::Public } else { Visibility::Private };
    if room.space {
        let mut creation = CreationContent::new();
        creation.room_type = Some(RoomType::Space);
        request.creation_content = Some(Raw::new(&creation)?);
    } else if room.encrypted && !public {
        let encryption = InitialStateEvent::new(EmptyStateKey, RoomEncryptionEventContent::with_recommended_defaults());
        request.initial_state.push(encryption.to_raw_any());
    }
    if knock {
        // Knocking needs room version 7 or newer.
        let rules = InitialStateEvent::new(EmptyStateKey, RoomJoinRulesEventContent::new(RumaJoinRule::Knock));
        request.initial_state.push(rules.to_raw_any());
        request.room_version = knock_version(client).await;
    }
    if let Some(parent) = &parent {
        let mut content = SpaceParentEventContent::new(via.clone());
        content.canonical = true;
        request.initial_state.push(InitialStateEvent::new(parent.room_id().to_owned(), content).to_raw_any());
    }
    let created = client.create_room(request).await?;
    let id = created.room_id().to_owned();
    if let Some(parent) = parent {
        parent
            .send_state_event_for_key(&id, SpaceChildEventContent::new(via))
            .await
            .map_err(|err| problem!(tr!("created, but couldn't add it to the space: {reason}", reason = err)))?;
    }
    Ok(id)
}

/// A room version supporting knock join rules, when the server's default is too old for it.
async fn knock_version(client: &Client) -> Option<RoomVersionId> {
    match client.homeserver_capabilities().room_versions().await {
        Ok(capabilities) if supports_knock(&capabilities.default) => None,
        Ok(capabilities) => capabilities.available.keys().find(|version| supports_knock(version)).cloned().or(Some(RoomVersionId::V7)),
        Err(_) => Some(RoomVersionId::V7),
    }
}

fn supports_knock(version: &RoomVersionId) -> bool {
    !matches!(version, RoomVersionId::V1 | RoomVersionId::V2 | RoomVersionId::V3 | RoomVersionId::V4 | RoomVersionId::V5 | RoomVersionId::V6)
}

fn room_network(network: &RoomNetworkChoice) -> RoomNetwork {
    match network {
        RoomNetworkChoice::Matrix => RoomNetwork::Matrix,
        RoomNetworkChoice::All => RoomNetwork::All,
        RoomNetworkChoice::ThirdParty(instance) => RoomNetwork::ThirdParty(instance.to_string()),
    }
}

/// The third-party network instances a homeserver offers for directory searches.
fn networks(protocols: BTreeMap<String, Protocol>) -> Box<[DirectoryNetwork]> {
    let mut networks = Vec::new();
    for (protocol, entry) in protocols {
        for instance in entry.instances {
            let instance_id = instance.instance_id.unwrap_or_else(|| instance.network_id.clone());
            let description = if instance.desc.trim().is_empty() { instance.network_id } else { instance.desc };
            networks.push(DirectoryNetwork {
                protocol: Arc::from(protocol.as_str()),
                instance_id: Arc::from(instance_id),
                description: Arc::from(description),
            });
        }
    }
    networks.into()
}

/// A room ID or alias, bare or as a `matrix:` / matrix.to link, with the link's `via` servers.
pub(crate) fn parse_address(address: &str) -> Result<(OwnedRoomOrAliasId, Vec<OwnedServerName>), Problem> {
    if let Ok(target) = RoomOrAliasId::parse(address) {
        return Ok((target, Vec::new()));
    }
    let (id, via) = match MatrixToUri::parse(address) {
        Ok(uri) => (uri.id().clone(), uri.via().to_vec()),
        Err(_) => match MatrixUri::parse(address) {
            Ok(uri) => (uri.id().clone(), uri.via().to_vec()),
            Err(_) => return Err(problem!(tr!("{address} isn't a room address like #room:example.org", address))),
        },
    };
    let target = match id {
        MatrixId::Room(room) => room.into(),
        MatrixId::RoomAlias(alias) => alias.into(),
        MatrixId::Event(target, _) => target,
        _ => return Err(problem!(tr!("{address} doesn't point at a room", address))),
    };
    Ok((target, via))
}

#[cfg(test)]
mod tests {
    use super::{parse_address, room_network, networks, RoomNetworkChoice};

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

    #[test]
    fn protocol_instances_become_networks() {
        let json = r#"{
            "irc": {
                "user_fields": ["nickname"],
                "location_fields": ["channel"],
                "icon": "mxc://example.org/irc",
                "field_types": {},
                "instances": [
                    {
                        "desc": "Freenode IRC",
                        "fields": {},
                        "network_id": "freenode",
                        "instance_id": "irc-freenode"
                    },
                    {
                        "desc": "",
                        "fields": {},
                        "network_id": "libera"
                    }
                ]
            }
        }"#;
        let protocols: std::collections::BTreeMap<String, ruma::thirdparty::Protocol> =
            serde_json::from_str(json).expect("fixture parses");
        let networks = networks(protocols);
        assert_eq!(networks.len(), 2);
        assert_eq!((&*networks[0].protocol, &*networks[0].instance_id, &*networks[0].description), ("irc", "irc-freenode", "Freenode IRC"));
        assert_eq!((&*networks[1].protocol, &*networks[1].instance_id, &*networks[1].description), ("irc", "libera", "libera"));

        let third = RoomNetworkChoice::ThirdParty("irc-freenode".into());
        assert_eq!(room_network(&third), ruma::directory::RoomNetwork::ThirdParty("irc-freenode".into()));
        assert_eq!(room_network(&RoomNetworkChoice::All), ruma::directory::RoomNetwork::All);
        assert_eq!(room_network(&RoomNetworkChoice::Matrix), ruma::directory::RoomNetwork::Matrix);
    }
}
