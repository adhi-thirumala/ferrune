//! Room member lookup for the composer's `@` autocomplete.

use std::sync::Arc;

use matrix_sdk::{Room, RoomMemberships};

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
    let members = match room.members(RoomMemberships::JOIN).await {
        Ok(members) => members,
        Err(err) => {
            ctx.error("Couldn't load room members", err);
            return;
        }
    };
    let needle = query.to_lowercase();
    let own = room.own_user_id();
    let mut found: Vec<(bool, String, &matrix_sdk::room::RoomMember)> = members
        .iter()
        .filter(|member| member.user_id() != own)
        .filter_map(|member| {
            let name = member.name().to_lowercase();
            let localpart = member.user_id().localpart();
            let prefix = name.starts_with(&needle) || localpart.starts_with(&needle);
            (prefix || name.contains(&needle) || member.user_id().as_str().contains(&needle))
                .then_some((!prefix, name, member))
        })
        .collect();
    found.sort_unstable_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let members = found
        .into_iter()
        .take(LIMIT)
        .map(|(_, _, member)| Member {
            user_id: Arc::from(member.user_id().as_str()),
            name: Arc::from(member.name()),
            avatar: member.avatar_url().map(MediaRef::plain),
        })
        .collect();
    ctx.emit(Event::Members { room: id, query, members });
}
