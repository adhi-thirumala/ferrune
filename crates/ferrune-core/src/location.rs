//! Location: sending a place, and what a shared one looks like in the timeline.

use std::sync::Arc;

use ferrune_l10n::msg;
use matrix_sdk::ruma::{
    EventId, MilliSecondsSinceUnixEpoch,
    events::{
        location::AssetType,
        room::message::{LocationMessageEventContent, MessageType, RoomMessageEventContentWithoutRelation},
    },
};
use matrix_sdk_ui::timeline::{LiveLocationState, Timeline};

use crate::{
    engine::Ctx,
    geo::{Place, TileId},
    live_location::Sharing,
    maps::MapSource,
    vm::{LiveLocation, Location},
};

/// What the UI asks for.
#[derive(Debug)]
pub enum LocationRequest {
    Send {
        place: Place,
        /// The place is where the sender is, not a pin they dropped.
        own: bool,
        reply_to: Option<Arc<str>>,
    },
}

/// What the engine answers.
#[derive(Clone, Debug)]
pub enum LocationUpdate {
    /// Where map tiles come from; answers [`MapRequest::Open`](crate::MapRequest::Open).
    Map(Result<MapSource, String>),
    Tile { tile: TileId, image: Result<Arc<[u8]>, String> },
    /// Whether this user may share their live location in `room`; answers
    /// [`LiveLocationRequest::Check`](crate::LiveLocationRequest::Check).
    LiveAllowed { room: Arc<str>, allowed: bool },
    /// The rooms this device is sharing its live location in, after every change.
    Sharing(Arc<[Sharing]>),
}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(ctx: Arc<Ctx>, timeline: Arc<Timeline>, request: LocationRequest) {
    let LocationRequest::Send { place, own, reply_to } = request;
    ctx.tasks().spawn(async move {
        let content = RoomMessageEventContentWithoutRelation::new(MessageType::Location(message(place, own)));
        let result = match reply_to.as_deref().map(EventId::parse) {
            Some(Ok(event_id)) => timeline.send_reply(content, event_id).await.map(drop),
            _ => timeline.send(content.with_relation(None).into()).await.map(drop),
        };
        if let Err(err) = result {
            ctx.error(msg!("Couldn't share the location"), err);
        }
    });
}

/// The event Element sends: the classic `m.location` fields with MSC3488's beside them.
fn message(place: Place, own: bool) -> LocationMessageEventContent {
    let now = MilliSecondsSinceUnixEpoch::now();
    let uri = place.uri();
    // Read by clients that can't show a map.
    let at = jiff::Timestamp::from_millisecond(now.0.into()).unwrap_or_default();
    let body = if own { format!("User Location {uri} at {at}") } else { format!("Location {uri} at {at}") };
    LocationMessageEventContent::new(body, uri)
        .with_asset_type(if own { AssetType::Self_ } else { AssetType::Pin })
        .with_ts(now)
}

pub(crate) fn shared(content: &LocationMessageEventContent) -> Location {
    Location {
        place: Place::from_uri(content.geo_uri()),
        body: Arc::from(content.plain_text_representation()),
        description: content.location.as_ref().and_then(|l| l.description.as_deref()).and_then(described),
        own: content.asset_type() == AssetType::Self_,
        ts: content.ts.map(|ts| ts.0.into()),
    }
}

pub(crate) fn live(share: &LiveLocationState) -> LiveLocation {
    let latest = share.latest_location();
    let started: i64 = share.ts().0.into();
    LiveLocation {
        place: latest.and_then(|location| Place::from_uri(location.geo_uri())),
        description: share.description().and_then(described),
        updated: latest.map(|location| location.ts().0.into()),
        live: share.is_live(),
        until: started.saturating_add(share.timeout().as_millis().try_into().unwrap_or(i64::MAX)),
    }
}

fn described(text: &str) -> Option<Arc<str>> {
    Some(text.trim()).filter(|text| !text.is_empty()).map(Arc::from)
}
