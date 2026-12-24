//! Contacts whose cryptographic identity changed: someone may be impersonating them, or they
//! reset it. Rooms with such a member show a notice until the user accepts the new identity.

use std::{collections::BTreeMap, sync::Arc};

use ferrune_l10n::msg;
use futures_util::StreamExt;
use matrix_sdk::{
    Client, Room,
    encryption::identities::UserIdentity,
    ruma::{OwnedUserId, UserId},
};
use matrix_sdk_base::crypto::IdentityState;
use tracing::warn;

use super::CryptoUpdate;
use crate::{
    Event,
    engine::{Ctx, Task},
    problem::{Problem, problem},
    room_admin,
};

/// A room member whose identity isn't the one we knew.
#[derive(Clone, Debug, PartialEq)]
pub struct IdentityChange {
    pub user: Arc<str>,
    pub name: Arc<str>,
    /// We had verified the previous identity.
    pub was_verified: bool,
}

/// Reports the unacknowledged identity changes of an encrypted room's members, now and whenever
/// they change, along with the changed member's info: it says whether we verified them.
pub(crate) fn watch(ctx: Arc<Ctx>, room: Room) -> Task {
    ctx.tasks().task(async move {
        // Identities mean nothing in an unencrypted room, but it may become encrypted.
        let mut info = room.subscribe_info();
        while !room.encryption_state().is_encrypted() {
            if info.next().await.is_none() {
                return;
            }
        }
        let changes = match room.subscribe_to_identity_status_changes().await {
            Ok(changes) => changes,
            Err(err) => return warn!("can't watch the members' identities: {err}"),
        };
        let mut changes = std::pin::pin!(changes);
        let mut changed: BTreeMap<OwnedUserId, IdentityChange> = BTreeMap::new();
        while let Some(updates) = changes.next().await {
            for update in updates {
                room_admin::user_info(&ctx, &room, update.user_id.clone()).await;
                let was_verified = match update.changed_to {
                    IdentityState::Verified | IdentityState::Pinned => {
                        changed.remove(&update.user_id);
                        continue;
                    }
                    IdentityState::PinViolation => false,
                    IdentityState::VerificationViolation => true,
                };
                let name = match room.get_member_no_sync(&update.user_id).await {
                    Ok(Some(member)) => Arc::from(member.name()),
                    _ => Arc::from(update.user_id.localpart()),
                };
                let user = Arc::from(update.user_id.as_str());
                changed.insert(update.user_id, IdentityChange { user, name, was_verified });
            }
            ctx.emit(Event::Crypto(CryptoUpdate::Identities {
                room: Arc::from(room.room_id().as_str()),
                changes: changed.values().cloned().collect(),
            }));
        }
    })
}

/// Accepts a contact's current identity; with `withdraw`, also stops requiring it to be verified.
/// The watch above then reports the change gone.
pub(super) fn accept(ctx: Arc<Ctx>, client: Client, user: Arc<str>, withdraw: bool) {
    ctx.tasks().spawn(async move {
        let failed = msg!("Couldn't accept the new identity");
        let identity: UserIdentity = match identity(&client, &user).await {
            Ok(Some(identity)) => identity,
            Ok(None) => return ctx.error(failed, problem!(tr!("this user has no identity any more"))),
            Err(err) => return ctx.error(failed, err),
        };
        let result = if withdraw { identity.withdraw_verification().await } else { identity.pin().await };
        if let Err(err) = result {
            ctx.error(failed, err);
        }
    });
}

async fn identity(client: &Client, user: &str) -> Result<Option<UserIdentity>, Problem> {
    Ok(client.encryption().get_user_identity(&UserId::parse(user)?).await?)
}
