//! Room member lookup for the composer's `@` autocomplete and read receipts.

use std::sync::Arc;

use ferrune_l10n::msg;
use matrix_sdk::{Room, RoomMemberships, ruma::UserId};

use crate::{
    Event,
    engine::Ctx,
    vm::{MediaRef, Member},
};

/// Suggestions returned per query, as many as Element's autocomplete shows.
const LIMIT: usize = 8;

/// Finds joined members of `room` whose display name or user ID matches `query` (case
/// insensitively), names that start with it first, and emits them as [`Event::Members`].
pub(crate) async fn search(ctx: Arc<Ctx>, room: Room, id: Arc<str>, query: String) {
    match find(&room, &query).await {
        Ok(members) => ctx.emit(Event::Members { room: id, query, members }),
        Err(err) => ctx.error(msg!("Couldn't load room members"), err),
    }
}

/// Joined members of `room` besides the user matching `query`, best matches first.
pub(crate) async fn find(room: &Room, query: &str) -> matrix_sdk::Result<Box<[Member]>> {
    let members = room.members(RoomMemberships::JOIN).await?;
    let needle = query.to_lowercase();
    let own = room.own_user_id();
    let mut found: Vec<(bool, String, &matrix_sdk::room::RoomMember)> = members
        .iter()
        .filter(|member| member.user_id() != own)
        .filter_map(|member| {
            let name = member.name().to_lowercase();
            let id = member.user_id().as_str().to_lowercase();
            let prefix = name.starts_with(&needle) || id[1..].starts_with(&needle);
            (prefix || name.contains(&needle) || id.contains(&needle))
                .then_some((!prefix, name, member))
        })
        .collect();
    found.sort_unstable_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    Ok(found
        .into_iter()
        .take(LIMIT)
        .map(|(_, _, member)| Member {
            user_id: Arc::from(member.user_id().as_str()),
            name: Arc::from(member.name()),
            avatar: member.avatar_url().map(MediaRef::plain),
        })
        .collect())
}

/// Looks up `users` in `room`'s local member store and emits them as [`Event::Profiles`]; a
/// user the store doesn't know is named by their localpart.
pub(crate) async fn profiles(ctx: Arc<Ctx>, room: Room, id: Arc<str>, users: Box<[Arc<str>]>) {
    let mut members = Vec::with_capacity(users.len());
    for user_id in users {
        let Ok(user) = <&UserId>::try_from(&*user_id) else { continue };
        let member = match room.get_member_no_sync(user).await {
            Ok(Some(member)) => {
                Member { user_id, name: Arc::from(member.name()), avatar: member.avatar_url().map(MediaRef::plain) }
            }
            _ => Member { name: Arc::from(user.localpart()), user_id, avatar: None },
        };
        members.push(member);
    }
    ctx.emit(Event::Profiles { room: id, members: members.into() });
}

#[tokio::test]
async fn user_id_matches_ignore_case_even_when_the_profile_name_differs() {
    use serde_json::json;
    use wiremock::{Mock, ResponseTemplate, matchers::path_regex};

    let member = json!({"type": "m.room.member", "event_id": "$m", "state_key": "@BoB:Example.org", "sender": "@BoB:Example.org",
        "origin_server_ts": 2, "content": {"membership": "join", "displayname": "Robert"}});
    let (server, room) = crate::engine::test_room(vec![member.clone()]).await;
    Mock::given(path_regex(".*/members$")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"chunk": [member]}))).mount(&server).await;
    for query in ["bob", "b:EXAMPLE"] {
        assert_eq!(find(&room, query).await.unwrap()[0].user_id.as_ref(), "@BoB:Example.org");
    }
}
