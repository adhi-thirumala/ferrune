//! Calls, compatible with Element Call: MatrixRTC signalling (MSC4143, MSC4195, MSC3401) over
//! Matrix, media through LiveKit ([`ferrune_call`]).
//!
//! Joining a room's call means: find the homeserver's LiveKit transport, get a LiveKit token for
//! it (the homeserver's MSC4195 `get_token`, else the lk-jwt-service with an OpenID token),
//! schedule a delayed "left" state event the server sends should we vanish (MSC4140), announce
//! our `org.matrix.msc3401.call.member` membership, and give every other member's device our
//! media key over Olm-encrypted to-device messages, rotating it when someone leaves.
//! Memberships, keys and rings are written exactly as Element Call's default "compatibility"
//! mode writes them, so both apps share calls.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use base64::{
    Engine as _,
    alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig, general_purpose::STANDARD_NO_PAD},
};
pub use ferrune_call::{
    Device as CallDevice, Devices as CallDevices, ScreenSource, ScreenSourceKind, VideoFeed, VideoFrame, VideoSink,
};
use ferrune_l10n::{msg, tr};
use ferrune_call::{CallError, LocalVideo, MediaEvent, MediaSession, TrackKind, VideoSource};
use futures_util::{Stream, StreamExt};
use matrix_sdk::{
    Client, Room, ToDeviceMessage,
    deserialized_responses::RawAnySyncOrStrippedState,
    event_handler::EventHandlerDropGuard,
    reqwest,
    ruma::{
        MilliSecondsSinceUnixEpoch, OwnedDeviceId, OwnedEventId, OwnedRoomId, OwnedUserId,
        api::{
            client::{
                delayed_events::update_delayed_event::UpdateAction,
                rtc::{RtcTransport, livekit::get_token},
            },
            error::ErrorKind,
        },
        events::{
            AnySyncMessageLikeEvent, AnyToDeviceEventContent, StateEventType, ToDeviceEventType,
            call::member::{Application, CallMemberEventContent, Focus as CallFocus},
            rtc::{
                decline::RtcDeclineEventContent,
                notification::{CallIntent, NotificationType, RtcNotificationEventContent},
            },
        },
        serde::Raw,
    },
};
use matrix_sdk_base::crypto::CollectStrategy;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, MissedTickBehavior},
};
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use crate::{
    Command, Event,
    engine::{Ctx, Task},
    problem::{Problem, problem},
    vm::MediaRef,
};

const MEMBER_TYPE: &str = "org.matrix.msc3401.call.member";
/// Element Call's to-device key event; members announcing themselves with state events get
/// this one.
const KEYS_TYPE: &str = "io.element.call.encryption_keys";
const STABLE_KEYS_TYPE: &str = "m.rtc.encryption_key";
/// What Element Call sends, and the stable name.
const NOTIFICATION_TYPES: [&str; 2] = ["org.matrix.msc4075.rtc.notification", "m.rtc.notification"];
/// The room's one call.
const SLOT: &str = "m.call#ROOM";
const MEMBERSHIP_EXPIRY: Duration = Duration::from_secs(4 * 60 * 60);
/// Element Call's timings: the server announces our leave 8 s after we stopped restarting the
/// delayed event, which we do every 5 s.
const LEAVE_DELAY: Duration = Duration::from_secs(8);
const KEEPALIVE: Duration = Duration::from_secs(5);
/// Renew the membership this long before it expires.
const EXPIRY_HEADROOM: Duration = Duration::from_secs(5);
const RING_LIFETIME: Duration = Duration::from_secs(30);
/// Rings claiming to last longer are cut to this.
const RING_MAX_LIFETIME: u64 = 120_000;
/// Members who join while our key is younger than this get it; later joiners make us rotate,
/// so they can't decrypt what came before them.
const KEY_GRACE: Duration = Duration::from_secs(10);
/// How long after sending a new key we start encrypting with it, so receivers have it.
const KEY_DELAY: Duration = Duration::from_secs(1);
/// Media keys come padded from Element Call and unpadded from others.
const BASE64: GeneralPurpose =
    GeneralPurpose::new(&alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallPhase {
    Connecting,
    Connected,
    Reconnecting,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CallParticipant {
    pub user_id: Arc<str>,
    pub device_id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
    pub local: bool,
    /// Their media reached the call server; until then they are only announced.
    pub connected: bool,
    pub muted: bool,
    pub speaking: bool,
    /// Their media can't be decrypted (we lack their key).
    pub undecryptable: bool,
    pub camera: Option<VideoFeed>,
    pub screen: Option<VideoFeed>,
}

/// The call we are in.
#[derive(Clone, Debug, PartialEq)]
pub struct CallState {
    pub room: Arc<str>,
    pub phase: CallPhase,
    pub encrypted: bool,
    pub microphone: bool,
    pub camera: bool,
    /// Sharing, or waiting for the user to choose what to share.
    pub screen: bool,
    /// Ourselves first, then the others in joining order.
    pub participants: Vec<CallParticipant>,
}

/// Someone rings us.
#[derive(Clone, Debug, PartialEq)]
pub struct IncomingCall {
    pub room: Arc<str>,
    /// The ring's event, which a decline refers to.
    pub notification: Arc<str>,
    pub caller: Arc<str>,
    pub avatar: Option<MediaRef>,
    pub video: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Microphone,
    Speaker,
    Camera,
}

/// The devices a call can use and the ones chosen; `None` is the system default.
#[derive(Clone, Debug, PartialEq)]
pub struct CallDeviceList {
    pub devices: CallDevices,
    pub microphone: Option<String>,
    pub speaker: Option<String>,
    pub camera: Option<String>,
}

/// The LiveKit identity the homeserver's MSC4195 `get_token` assigns to a member: unpadded
/// base64 of the SHA-256 of `[user_id, member_id]` as JSON.
fn hashed_identity(user: &str, member_id: &str) -> String {
    let json = serde_json::to_vec(&[user, member_id]).expect("strings serialize");
    STANDARD_NO_PAD.encode(Sha256::digest(json))
}

/// The session's call handling: rings, and the call we are in.
pub(crate) struct Calls {
    ctx: Arc<Ctx>,
    client: Client,
    active: Option<mpsc::UnboundedSender<Control>>,
    leaving: Option<oneshot::Receiver<()>>,
    _rings: EventHandlerDropGuard,
}

impl Calls {
    /// Registers the ring handler, so it must run before the first sync response.
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let handler = client.add_event_handler({
            let ctx = ctx.clone();
            move |event: Raw<AnySyncMessageLikeEvent>, room: Room| ring(ctx.clone(), room, event)
        });
        let rings = client.event_handler_drop_guard(handler);
        Self { ctx, client, active: None, leaving: None, _rings: rings }
    }

    pub fn handle(&mut self, command: Command) {
        let control = match command {
            Command::JoinCall { room, camera } => {
                let Some(room) = self.client.get_room(&crate::engine::room_id(&room)) else {
                    self.ctx.error(msg!("Couldn't join the call"), problem!(tr!("unknown room")));
                    return;
                };
                // The state key belongs to this device, not this call instance. Never let
                // an old leave (or its UI event) overtake a new join, even on A -> B -> A.
                self.active.take();
                let (control, inbox) = mpsc::unbounded_channel();
                let (done, wait) = oneshot::channel();
                let previous = self.leaving.replace(wait);
                let (ctx, client) = (self.ctx.clone(), self.client.clone());
                self.ctx.tasks().spawn_to_end(async move {
                    let _done = done;
                    if let Some(previous) = previous {
                        _ = previous.await;
                    }
                    if !inbox.is_closed() {
                        run(ctx, client, room, camera, inbox).await;
                    }
                });
                self.active = Some(control);
                return;
            }
            Command::LeaveCall => {
                self.active.take();
                return;
            }
            Command::DeclineCall { room, notification } => {
                let (ctx, client) = (self.ctx.clone(), self.client.clone());
                ctx.tasks().spawn(async move {
                    let Some(room) = client.get_room(&crate::engine::room_id(&room)) else { return };
                    let Ok(event_id) = OwnedEventId::try_from(&*notification) else { return };
                    if let Err(err) = room.send(RtcDeclineEventContent::new(event_id)).await {
                        ctx.error(msg!("Couldn't decline the call"), err);
                    }
                    ctx.emit(Event::RingEnded(notification));
                });
                return;
            }
            Command::ListScreenSources => {
                let ctx = self.ctx.clone();
                ctx.tasks().spawn(async move {
                    // The platform listing blocks.
                    if let Ok(sources) = tokio::task::spawn_blocking(ferrune_call::screen_sources).await {
                        ctx.emit(Event::ScreenSources(sources));
                    }
                });
                return;
            }
            Command::CallMicrophone(on) => Control::Microphone(on),
            Command::CallCamera(on) => Control::Camera(on),
            Command::ShareScreen(source) => Control::Screen(source),
            Command::ListCallDevices => Control::Devices,
            Command::SelectCallDevice { kind, id } => Control::Select(kind, id),
            command => {
                warn!("not a call command: {command:?}");
                return;
            }
        };
        match &self.active {
            Some(call) if call.send(control).is_ok() => {}
            _ => warn!("no call to control"),
        }
    }
}

/// A ring event, as Element Call and the stable MSC4075 write it.
#[derive(Deserialize)]
struct RingEvent {
    #[serde(rename = "type")]
    kind: String,
    sender: OwnedUserId,
    event_id: OwnedEventId,
    origin_server_ts: MilliSecondsSinceUnixEpoch,
    content: RtcNotificationEventContent,
}

/// Shows a ring for a live `ring` notification of someone else's call, until it expires, the
/// call ends or we answer.
async fn ring(ctx: Arc<Ctx>, room: Room, event: Raw<AnySyncMessageLikeEvent>) {
    let Ok(event) = event.deserialize_as_unchecked::<RingEvent>() else { return };
    if !NOTIFICATION_TYPES.contains(&event.kind.as_str())
        || event.content.notification_type != NotificationType::Ring
        || room.own_user_id() == event.sender
    {
        return;
    }
    let mut content = event.content;
    content.lifetime = content.lifetime.min(Duration::from_millis(RING_MAX_LIFETIME));
    // Trust the sender's clock unless it runs ahead of the server's, as Element does.
    let expires = content.expiration_ts(event.origin_server_ts, None);
    let now = MilliSecondsSinceUnixEpoch::now();
    if expires <= now || !room.has_active_room_call() {
        return;
    }
    let (caller, avatar) = profile(&room, &event.sender).await;
    let notification: Arc<str> = Arc::from(event.event_id.as_str());
    ctx.emit(Event::Ring(IncomingCall {
        room: Arc::from(room.room_id().as_str()),
        notification: notification.clone(),
        caller,
        avatar,
        video: !matches!(content.call_intent, Some(CallIntent::Audio)),
    }));
    let mut info = room.subscribe_info();
    let deadline = tokio::time::sleep(Duration::from_millis(u64::from(expires.get() - now.get())));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            Some(_) = info.next() => if !room.has_active_room_call() { break },
        }
    }
    ctx.emit(Event::RingEnded(notification));
}

async fn profile(room: &Room, user: &OwnedUserId) -> (Arc<str>, Option<MediaRef>) {
    match room.get_member_no_sync(user).await {
        Ok(Some(member)) => (Arc::from(member.name()), member.avatar_url().map(MediaRef::plain)),
        _ => (Arc::from(user.as_str()), None),
    }
}

fn media_problem(err: &CallError) -> Problem {
    Problem::new(err.text(), err.to_string())
}

/// Requests to the running call.
enum Control {
    Microphone(bool),
    Camera(bool),
    Screen(Option<ScreenSource>),
    Devices,
    Select(DeviceKind, String),
}

/// Another device in the call, from its membership event.
#[derive(Clone, PartialEq)]
struct Member {
    user: OwnedUserId,
    device: OwnedDeviceId,
    /// When the membership started; a rejoin is a new membership.
    created: MilliSecondsSinceUnixEpoch,
    /// The LiveKit identities it may publish under, one per authentication flow its transport
    /// allows.
    identities: Vec<String>,
}

type Recipient = (OwnedUserId, OwnedDeviceId, MilliSecondsSinceUnixEpoch);

#[derive(Deserialize)]
struct MemberEvent {
    sender: OwnedUserId,
    origin_server_ts: MilliSecondsSinceUnixEpoch,
    content: CallMemberEventContent,
}

impl MemberEvent {
    /// The live memberships in the room's call, one per device.
    #[expect(deprecated, reason = "older Element Call clients still announce the legacy LiveKit focus")]
    fn members(self) -> Vec<Member> {
        let Self { sender, origin_server_ts, content } = self;
        content
            .active_memberships(Some(origin_server_ts))
            .into_iter()
            .filter(|m| {
                m.is_room_call()
                    && matches!(m.application(), Application::Call(call) if call.call_id.is_empty())
            })
            .map(|membership| {
                let device = membership.device_id().to_owned();
                // Element Call names a session member `user:device`, the identity its MSC4195
                // token hashes.
                let member_id = format!("{sender}:{device}");
                let livekit = || {
                    membership.foci_preferred().iter().filter_map(|focus| match focus {
                        CallFocus::Livekit(focus) | CallFocus::LegacyLivekit(focus) => Some(focus),
                        _ => None,
                    })
                };
                let mut identities = Vec::new();
                if livekit().any(|focus| focus.url.is_some()) {
                    identities.push(hashed_identity(sender.as_str(), &member_id));
                }
                if identities.is_empty() || livekit().any(|focus| focus.service_url.is_some()) {
                    identities.push(member_id);
                }
                Member {
                    user: sender.clone(),
                    device,
                    created: membership.created_ts().unwrap_or(origin_server_ts),
                    identities,
                }
            })
            .collect()
    }
}

/// The other devices in `room`'s call, in joining order.
async fn members(room: &Room) -> Vec<Member> {
    let events = match room.get_state_events(StateEventType::CallMember).await {
        Ok(events) => events,
        Err(err) => {
            warn!("couldn't read call memberships: {err}");
            return Vec::new();
        }
    };
    let (own_user, own_device) = (room.own_user_id(), room.client().device_id().map(ToOwned::to_owned));
    let mut members: Vec<Member> = events
        .into_iter()
        .filter_map(|event| match event {
            RawAnySyncOrStrippedState::Sync(raw) => raw.deserialize_as_unchecked::<MemberEvent>().ok(),
            RawAnySyncOrStrippedState::Stripped(_) => None,
        })
        .flat_map(MemberEvent::members)
        .filter(|member| !(member.user == own_user && Some(&member.device) == own_device.as_ref()))
        .collect();
    members.sort_by_key(|member| member.created);
    members
}

/// The SFU we publish on and our ticket to it.
struct Focus {
    url: String,
    jwt: String,
    /// The transport as our membership names it.
    advertised: serde_json::Value,
}

#[derive(Deserialize)]
struct SfuGrant {
    url: String,
    jwt: String,
}

/// Finds the homeserver's LiveKit transport and gets a token for it: from the homeserver's
/// MSC4195 `get_token` when the transport names an SFU, else from its lk-jwt-service.
#[allow(deprecated)]
async fn focus(client: &Client, room_id: &OwnedRoomId, member_id: &str) -> Result<Focus, Problem> {
    let transports = client
        .discover_rtc_transports()
        .await
        .map_err(|err| problem!(tr!("couldn't look up the call server: {reason}", reason = err)))?
        .unwrap_or_default();
    let (url, service_url) = transports
        .iter()
        .find_map(|transport| match transport {
            RtcTransport::LiveKit(t) => Some((Some(t.url.clone()), t.service_url.clone())),
            _ => None,
        })
        .or_else(|| {
            transports.iter().find_map(|transport| match transport {
                RtcTransport::LegacyLiveKit(t) => Some((t.url.clone(), t.service_url.clone())),
                _ => None,
            })
        })
        .ok_or_else(|| problem!(tr!("your homeserver doesn't offer calls")))?;
    let mut advertised = json!({ "type": "livekit" });
    if let Some(url) = &url {
        advertised["url"] = url.clone().into();
    }
    if let Some(service) = &service_url {
        advertised["livekit_service_url"] = service.clone().into();
    }

    if let Some(url) = url {
        let request = get_token::v1::Request::new(url.clone(), room_id.clone(), SLOT.into(), member_id.into());
        match client.send(request).await {
            Ok(response) => return Ok(Focus { url, jwt: response.jwt, advertised }),
            Err(err)
                if service_url.is_some()
                    && matches!(err.client_api_error_kind(), Some(ErrorKind::Unrecognized | ErrorKind::NotFound)) =>
            {
                info!("the homeserver issues no LiveKit tokens; asking its JWT service");
            }
            Err(err) => return Err(problem!(tr!("the call server refused us: {reason}", reason = err))),
        }
    }

    // The lk-jwt-service flow: prove who we are with an OpenID token.
    let service = service_url.ok_or_else(|| problem!(tr!("the call server has no token service")))?;
    advertised["livekit_alias"] = room_id.as_str().into();
    let openid = client.account().request_openid_token().await.map_err(|err| problem!(tr!("couldn't get an OpenID token: {reason}", reason = err)))?;
    let body = json!({
        "room": room_id,
        "device_id": client.device_id(),
        "openid_token": {
            "access_token": openid.access_token,
            "token_type": openid.token_type.as_str(),
            "matrix_server_name": openid.matrix_server_name,
            "expires_in": openid.expires_in.as_secs(),
        },
    });
    let grant = async {
        let response = reqwest::Client::builder()
            .build()?
            .post(format!("{}/sfu/get", service.trim_end_matches('/')))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await?
            .error_for_status()?;
        response.bytes().await
    }
    .await
    .map_err(|err| problem!(tr!("the call server's token service failed: {reason}", reason = err)))?;
    let grant: SfuGrant =
        serde_json::from_slice(&grant).map_err(|err| problem!(tr!("the call server's token service answered oddly: {reason}", reason = err)))?;
    Ok(Focus { url: grant.url, jwt: grant.jwt, advertised })
}

/// Our current media key.
struct MediaKey {
    index: u8,
    key: Zeroizing<[u8; 16]>,
    created: Instant,
    /// Membership and delivery differ when a device has not received its key yet.
    members: HashSet<Recipient>,
    /// Who has it.
    shared: HashSet<Recipient>,
}

impl MediaKey {
    fn recipients(&mut self, members: HashSet<Recipient>) -> Vec<Recipient> {
        let left = !self.shared.is_subset(&members);
        let joined = !members.is_subset(&self.members);
        if left || (joined && self.created.elapsed() >= KEY_GRACE) {
            *self = Self::new(self.index.wrapping_add(1));
        }
        self.members = members;
        self.members.difference(&self.shared).cloned().collect()
    }

    fn new(index: u8) -> Self {
        let mut key = Zeroizing::new([0; 16]);
        getrandom::fill(&mut *key).expect("system randomness");
        Self { index, key, created: Instant::now(), members: HashSet::new(), shared: HashSet::new() }
    }
}

#[derive(Deserialize)]
struct KeyContent {
    room_id: OwnedRoomId,
    media_key: Option<KeyEntry>,
    /// Element Call's older name for `media_key`.
    keys: Option<KeyEntry>,
    member: KeyMember,
}

#[derive(Deserialize)]
struct KeyEntry {
    index: u8,
    key: String,
}

#[derive(Deserialize)]
struct KeyMember {
    claimed_device_id: OwnedDeviceId,
}

/// What a LiveKit participant's media is doing.
struct Media {
    connected: bool,
    muted: bool,
    speaking: bool,
    undecryptable: bool,
    camera: Option<VideoFeed>,
    camera_muted: bool,
    screen: Option<VideoFeed>,
    screen_muted: bool,
}

impl Default for Media {
    fn default() -> Self {
        Self {
            connected: false,
            muted: true,
            speaking: false,
            undecryptable: false,
            camera: None,
            camera_muted: false,
            screen: None,
            screen_muted: false,
        }
    }
}

type Keys = Pin<Box<dyn Stream<Item = ToDeviceMessage> + Send>>;

/// A camera or screen being started: the request's number, so a superseded one is recognised.
type VideoDone = (TrackKind, u64, Result<LocalVideo, CallError>);

/// A participant device's media keys by key index.
type ReceivedKeys = BTreeMap<u8, Zeroizing<Vec<u8>>>;

struct Call {
    ctx: Arc<Ctx>,
    client: Client,
    room: Room,
    room_key: Arc<str>,
    encrypted: bool,
    video_intent: bool,
    user: OwnedUserId,
    device: OwnedDeviceId,
    member_id: String,
    state_key: String,
    focus: Focus,
    media: MediaSession,
    local_identity: String,
    phase: CallPhase,
    microphone: bool,
    camera: Option<VideoFeed>,
    camera_device: Option<String>,
    microphone_device: Option<String>,
    speaker_device: Option<String>,
    screen: Option<VideoFeed>,
    /// Cameras and screens being started, by kind.
    starting: HashMap<TrackKind, (u64, Task)>,
    listing_devices: Option<Task>,
    requests: u64,
    video_done: mpsc::UnboundedSender<VideoDone>,
    members: Vec<Member>,
    profiles: HashMap<OwnedUserId, (Arc<str>, Option<MediaRef>)>,
    tracks: HashMap<String, Media>,
    key: MediaKey,
    /// When to start encrypting with a freshly sent key.
    use_key_at: Option<Instant>,
    received: HashMap<(OwnedUserId, OwnedDeviceId), ReceivedKeys>,
    delay_id: Option<String>,
    created_ts: MilliSecondsSinceUnixEpoch,
    expires: Duration,
    refresh_at: Instant,
}

async fn run(ctx: Arc<Ctx>, client: Client, room: Room, camera: bool, mut control: mpsc::UnboundedReceiver<Control>) {
    let room_key: Arc<str> = Arc::from(room.room_id().as_str());
    let encrypted = room.encryption_state().is_encrypted();
    ctx.emit(Event::Call(Some(Box::new(CallState {
        room: room_key.clone(),
        phase: CallPhase::Connecting,
        encrypted,
        microphone: true,
        camera,
        screen: false,
        participants: Vec::new(),
    }))));
    // Listen for keys before anyone learns we are here.
    let mut keys: Keys = Box::pin(client.subscribe_to_custom_to_device_messages(vec![
        ToDeviceEventType::from(KEYS_TYPE),
        ToDeviceEventType::from(STABLE_KEYS_TYPE),
    ]));
    let (video_done, mut started) = mpsc::unbounded_channel();
    let (mut call, mut media_events) =
        match Call::join(ctx.clone(), client, room, room_key, encrypted, camera, video_done).await {
            Ok(joined) => joined,
            Err(err) => {
                ctx.error(msg!("Couldn't join the call"), err);
                ctx.emit(Event::Call(None));
                return;
            }
        };
    let mut info = call.room.subscribe_info();
    let mut keepalive = tokio::time::interval_at(Instant::now() + KEEPALIVE, KEEPALIVE);
    keepalive.set_missed_tick_behavior(MissedTickBehavior::Delay);
    call.start_media(camera).await;
    loop {
        let use_key_at = call.use_key_at;
        tokio::select! {
            command = control.recv() => match command {
                None => break,
                Some(command) => call.control(command).await,
            },
            event = media_events.recv() => match event {
                Some(MediaEvent::Disconnected(reason)) => {
                    call.ctx.emit(Event::Notice(tr!("The call was disconnected ({reason}).", reason)));
                    break;
                }
                Some(event) => call.media_event(event).await,
                None => break,
            },
            Some(message) = keys.next() => call.receive_key(message),
            Some(_) = info.next() => call.update_members().await,
            Some((kind, request, result)) = started.recv() => call.video_started(kind, request, result).await,
            _ = keepalive.tick() => call.keepalive().await,
            _ = async { tokio::time::sleep_until(use_key_at.unwrap_or_else(Instant::now)).await }, if use_key_at.is_some() => {
                call.use_key_at = None;
                call.media.set_key(&call.local_identity, call.key.index, &*call.key.key);
            }
        }
    }
    call.leave().await;
}

impl Call {
    async fn join(
        ctx: Arc<Ctx>,
        client: Client,
        room: Room,
        room_key: Arc<str>,
        encrypted: bool,
        video_intent: bool,
        video_done: mpsc::UnboundedSender<VideoDone>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<MediaEvent>), Problem> {
        let user = client.user_id().ok_or_else(|| problem!(tr!("not logged in")))?.to_owned();
        let device = client.device_id().ok_or_else(|| problem!(tr!("not logged in")))?.to_owned();
        // Element Call's compatibility mode names a member `user:device`, and the state key
        // follows the legacy layout for the room's call.
        let member_id = format!("{user}:{device}");
        let state_key = format!("_{user}_{device}_m.call");
        let focus = focus(&client, &room.room_id().to_owned(), &member_id).await?;
        let (media, media_events) = MediaSession::connect(&focus.url, &focus.jwt, encrypted)
            .await
            .map_err(|err| problem!(tr!("couldn't connect to the call server: {reason}", reason = media_problem(&err))))?;
        let local_identity = media.local_identity();
        let key = MediaKey::new(0);
        media.set_key(&local_identity, key.index, &*key.key);
        let (name, avatar) = profile(&room, &user).await;
        let mut call = Self {
            ctx,
            client,
            room,
            room_key,
            encrypted,
            video_intent,
            user: user.clone(),
            device,
            member_id,
            state_key,
            focus,
            media,
            local_identity: local_identity.clone(),
            phase: CallPhase::Connecting,
            microphone: false,
            camera: None,
            camera_device: None,
            microphone_device: None,
            speaker_device: None,
            screen: None,
            starting: HashMap::new(),
            listing_devices: None,
            requests: 0,
            video_done,
            members: Vec::new(),
            profiles: HashMap::from([(user, (name, avatar))]),
            tracks: HashMap::from([(local_identity.clone(), Media { connected: true, ..Media::default() })]),
            key,
            use_key_at: None,
            received: HashMap::new(),
            delay_id: None,
            created_ts: MilliSecondsSinceUnixEpoch::now(),
            expires: MEMBERSHIP_EXPIRY,
            refresh_at: Instant::now() + MEMBERSHIP_EXPIRY - EXPIRY_HEADROOM,
        };
        let others_present = !members(&call.room).await.is_empty();
        call.delay_id = call.schedule_leave().await;
        let membership = call.send_membership().await.map_err(|err| problem!(tr!("couldn't announce you in the call: {reason}", reason = err)))?;
        call.phase = CallPhase::Connected;
        if !others_present && call.room.is_direct().await.unwrap_or(false) {
            call.send_ring(membership).await;
        }
        call.update_members().await;
        Ok((call, media_events))
    }

    /// Turns on the microphone and, if asked, the camera.
    async fn start_media(&mut self, camera: bool) {
        match self.media.set_microphone(true).await {
            Ok(()) => self.microphone = true,
            Err(err) => self.ctx.emit(Event::Notice(tr!("You joined muted: {reason}", reason = err.text()))),
        }
        if camera {
            self.start_camera().await;
        }
        self.publish();
    }

    /// Schedules the "left" membership the server sends if we stop restarting it. Homeservers
    /// without delayed events (MSC4140) get none; memberships then end only by expiry.
    async fn schedule_leave(&self) -> Option<String> {
        match self.room.send_state_event_raw(MEMBER_TYPE, &self.state_key, json!({})).into_delayed(LEAVE_DELAY).await {
            Ok(response) => Some(response.delay_id),
            Err(err) => {
                warn!("no delayed leave for the call: {err}");
                None
            }
        }
    }

    async fn send_membership(&self) -> matrix_sdk::Result<OwnedEventId> {
        let content = json!({
            "application": "m.call",
            "call_id": "",
            "scope": "m.room",
            "device_id": self.device,
            "membershipID": self.member_id,
            "created_ts": self.created_ts,
            "expires": self.expires.as_millis() as u64,
            "m.call.intent": if self.video_intent { "video" } else { "audio" },
            "focus_active": { "type": "livekit", "focus_selection": "multi_sfu" },
            "foci_preferred": [self.focus.advertised],
        });
        Ok(self.room.send_state_event_raw(MEMBER_TYPE, &self.state_key, content).await?.event_id)
    }

    /// Rings the other side of a DM.
    async fn send_ring(&self, membership: OwnedEventId) {
        let content = json!({
            "slot_id": SLOT,
            "notification_type": "ring",
            "m.mentions": { "user_ids": [], "room": true },
            "m.relates_to": { "rel_type": "m.reference", "event_id": membership },
            "sender_ts": MilliSecondsSinceUnixEpoch::now(),
            "lifetime": RING_LIFETIME.as_millis() as u64,
            "m.call.intent": if self.video_intent { "video" } else { "audio" },
        });
        if let Err(err) = self.room.send_raw(NOTIFICATION_TYPES[0], content).await {
            warn!("couldn't ring: {err}");
        }
    }

    async fn keepalive(&mut self) {
        if let Some(delay_id) = &self.delay_id {
            match self.client.update_delayed_event(delay_id.clone(), UpdateAction::Restart, None).await {
                Ok(_) => {}
                // The server sent our leave (we were unreachable) or forgot it: announce again.
                Err(err) if matches!(err.client_api_error_kind(), Some(ErrorKind::NotFound)) => {
                    self.delay_id = self.schedule_leave().await;
                    if let Err(err) = self.send_membership().await {
                        warn!("couldn't renew the call membership: {err}");
                    }
                }
                Err(err) => warn!("couldn't restart the delayed leave: {err}"),
            }
        }
        if Instant::now() >= self.refresh_at {
            self.expires += MEMBERSHIP_EXPIRY;
            self.refresh_at += MEMBERSHIP_EXPIRY;
            if let Err(err) = self.send_membership().await {
                warn!("couldn't renew the call membership: {err}");
            }
        }
        // Drops expired memberships and retries keys that couldn't be delivered.
        self.update_members().await;
    }

    async fn update_members(&mut self) {
        let members = members(&self.room).await;
        if members != self.members {
            for member in &members {
                if !self.profiles.contains_key(&member.user) {
                    let profile = profile(&self.room, &member.user).await;
                    self.profiles.insert(member.user.clone(), profile);
                }
                for (index, key) in self.received.get(&(member.user.clone(), member.device.clone())).into_iter().flatten() {
                    for identity in &member.identities {
                        self.media.set_key(identity, *index, key);
                    }
                }
            }
            self.members = members;
            self.publish();
        }
        if self.encrypted {
            self.share_key().await;
        }
    }

    /// Gives our key to members who lack it, rotating it first when someone left or a member
    /// joined after the grace period.
    async fn share_key(&mut self) {
        let targets: HashSet<Recipient> =
            self.members.iter().map(|m| (m.user.clone(), m.device.clone(), m.created)).collect();
        let old = self.key.index;
        let recipients = self.key.recipients(targets);
        if self.key.index != old {
            self.use_key_at = Some(Instant::now() + KEY_DELAY);
        }
        if recipients.is_empty() {
            return;
        }
        let delivered = self.send_key(recipients).await;
        self.key.shared.extend(delivered);
    }

    /// Sends our key to the recipients' devices, Olm-encrypted; returns who got it.
    async fn send_key(&self, mut recipients: Vec<Recipient>) -> Vec<Recipient> {
        let encryption = self.client.encryption();
        let mut devices = Vec::with_capacity(recipients.len());
        let mut unknown = Vec::new();
        for (n, (user, device, _)) in recipients.iter().enumerate() {
            match encryption.get_device(user, device).await {
                Ok(Some(found)) => devices.push(found),
                // Not downloaded yet; the next keepalive tries again.
                Ok(None) => unknown.push(n),
                Err(err) => {
                    warn!("couldn't look up {user}'s device: {err}");
                    unknown.push(n);
                }
            }
        }
        for n in unknown.into_iter().rev() {
            recipients.swap_remove(n);
        }
        if devices.is_empty() {
            return Vec::new();
        }
        let key = Zeroizing::new(BASE64.encode(*self.key.key));
        let media_key = json!({ "index": self.key.index, "key": &*key });
        let content = json!({
            "room_id": self.room.room_id(),
            "member_id": self.member_id,
            "media_key": media_key,
            "keys": media_key,
            "member": { "claimed_device_id": self.device, "id": self.member_id },
            "sent_ts": MilliSecondsSinceUnixEpoch::now(),
        });
        let content = Raw::new(&content).expect("JSON serializes").cast_unchecked::<AnyToDeviceEventContent>();
        match encryption
            .encrypt_and_send_raw_to_device(devices.iter().collect(), KEYS_TYPE, content, CollectStrategy::AllDevices)
            .await
        {
            Ok(failed) => {
                recipients.retain(|(user, device, _)| !failed.iter().any(|(u, d)| u == user && d == device));
                debug!("call key {} sent to {} devices", self.key.index, recipients.len());
                recipients
            }
            Err(err) => {
                warn!("couldn't send the call key: {err}");
                Vec::new()
            }
        }
    }

    fn receive_key(&mut self, message: ToDeviceMessage) {
        // Keys must come Olm-encrypted from the device that claims them.
        let Some(info) = message.encryption_info else { return };
        let Ok(Some(content)) = message.raw.get_field::<KeyContent>("content") else { return };
        if content.room_id != self.room.room_id() || info.sender_device.as_ref() != Some(&content.member.claimed_device_id) {
            return;
        }
        let Some(entry) = content.media_key.or(content.keys) else { return };
        let Ok(key) = BASE64.decode(&entry.key).map(Zeroizing::new) else { return };
        let device = content.member.claimed_device_id;
        if let Some(member) = self.members.iter().find(|m| m.user == info.sender && m.device == device) {
            for identity in &member.identities {
                self.media.set_key(identity, entry.index, &key);
            }
        }
        self.received.entry((info.sender, device)).or_default().insert(entry.index, key);
    }

    async fn media_event(&mut self, event: MediaEvent) {
        match event {
            MediaEvent::Joined(identity) => self.tracks.entry(identity).or_default().connected = true,
            MediaEvent::Left(identity) => {
                self.tracks.remove(&identity);
            }
            MediaEvent::Video { identity, kind, feed } => {
                let media = self.tracks.entry(identity).or_default();
                match kind {
                    TrackKind::Screen => (media.screen, media.screen_muted) = (feed, false),
                    _ => (media.camera, media.camera_muted) = (feed, false),
                }
            }
            MediaEvent::Muted { identity, kind, muted } => {
                let media = self.tracks.entry(identity).or_default();
                match kind {
                    TrackKind::Microphone => media.muted = muted,
                    TrackKind::Camera => media.camera_muted = muted,
                    TrackKind::Screen => media.screen_muted = muted,
                }
            }
            MediaEvent::Speaking(speakers) => {
                for (identity, media) in &mut self.tracks {
                    media.speaking = speakers.contains(identity);
                }
            }
            MediaEvent::Encryption { identity, ok } => self.tracks.entry(identity).or_default().undecryptable = !ok,
            MediaEvent::Reconnecting => self.phase = CallPhase::Reconnecting,
            MediaEvent::Reconnected => self.phase = CallPhase::Connected,
            MediaEvent::CaptureEnded(kind) => self.stop_video(kind).await,
            MediaEvent::Disconnected(_) => {}
        }
        self.publish();
    }

    async fn control(&mut self, control: Control) {
        match control {
            Control::Microphone(on) => match self.media.set_microphone(on).await {
                Ok(()) => self.microphone = on,
                Err(err) => self.ctx.error(msg!("Couldn't turn on the microphone"), media_problem(&err)),
            },
            Control::Camera(true) => self.start_camera().await,
            Control::Camera(false) => self.stop_video(TrackKind::Camera).await,
            Control::Screen(Some(source)) => {
                self.stop_video(TrackKind::Screen).await;
                self.start_video(TrackKind::Screen, VideoSource::Screen(source));
            }
            Control::Screen(None) => self.stop_video(TrackKind::Screen).await,
            Control::Devices => {
                let devices = self.media.devices();
                let ctx = self.ctx.clone();
                let microphone = self.microphone_device.clone();
                let speaker = self.speaker_device.clone();
                let camera = self.camera_device.clone();
                self.listing_devices = Some(ctx.tasks().task(async move {
                    ctx.emit(Event::CallDevices(CallDeviceList { devices: devices.await, microphone, speaker, camera }));
                }));
            }
            Control::Select(kind, id) => match kind {
                DeviceKind::Microphone => match self.media.select_microphone(id.clone()).await {
                    Ok(()) => self.microphone_device = Some(id),
                    Err(err) => self.ctx.error(msg!("Couldn't switch the microphone"), media_problem(&err)),
                },
                DeviceKind::Speaker => match self.media.select_speaker(id.clone()).await {
                    Ok(()) => self.speaker_device = Some(id),
                    Err(err) => self.ctx.error(msg!("Couldn't switch the speaker"), media_problem(&err)),
                },
                DeviceKind::Camera => {
                    self.camera_device = Some(id);
                    if self.camera.is_some() || self.starting.contains_key(&TrackKind::Camera) {
                        self.start_camera().await;
                    }
                }
            },
        }
        self.publish();
    }

    async fn start_camera(&mut self) {
        self.stop_video(TrackKind::Camera).await;
        self.start_video(TrackKind::Camera, VideoSource::Camera(self.camera_device.clone()));
    }

    /// Starts a camera or screen in the background; [`video_started`](Self::video_started)
    /// takes it over.
    fn start_video(&mut self, kind: TrackKind, source: VideoSource) {
        self.requests += 1;
        let request = self.requests;
        let publishing = self.media.publish(source);
        let done = self.video_done.clone();
        let task = self.ctx.tasks().task(async move {
            done.send((kind, request, publishing.await)).ok();
        });
        self.starting.insert(kind, (request, task));
    }

    async fn video_started(&mut self, kind: TrackKind, request: u64, result: Result<LocalVideo, CallError>) {
        let current = self.starting.get(&kind).is_some_and(|(r, _)| *r == request);
        match result {
            Ok(video) if current => {
                self.starting.remove(&kind);
                let feed = Some(video.feed().clone());
                self.media.install(video).await;
                match kind {
                    TrackKind::Screen => self.screen = feed,
                    _ => self.camera = feed,
                }
            }
            Ok(video) => self.media.discard(video).await,
            Err(err) if current => {
                self.starting.remove(&kind);
                match err {
                    CallError::NoCamera => self.ctx.emit(Event::Notice(tr!("No camera found.").into())),
                    CallError::CameraDenied => self.ctx.emit(Event::Notice(err.text())),
                    _ if kind == TrackKind::Screen => self.ctx.error(msg!("Couldn't share your screen"), media_problem(&err)),
                    _ => self.ctx.error(msg!("Couldn't turn on the camera"), media_problem(&err)),
                }
            }
            Err(_) => {}
        }
        self.publish();
    }

    async fn stop_video(&mut self, kind: TrackKind) {
        self.starting.remove(&kind);
        self.media.unpublish(kind).await;
        match kind {
            TrackKind::Screen => self.screen = None,
            _ => self.camera = None,
        }
    }

    fn participant(&self, user: &OwnedUserId, device: &OwnedDeviceId, media: Option<&Media>) -> CallParticipant {
        let (name, avatar) =
            self.profiles.get(user).cloned().unwrap_or_else(|| (Arc::from(user.as_str()), None));
        CallParticipant {
            user_id: Arc::from(user.as_str()),
            device_id: Arc::from(device.as_str()),
            name,
            avatar,
            local: false,
            connected: media.is_some_and(|m| m.connected),
            muted: media.is_none_or(|m| m.muted),
            speaking: media.is_some_and(|m| m.speaking),
            undecryptable: media.is_some_and(|m| m.undecryptable),
            camera: media.filter(|m| !m.camera_muted).and_then(|m| m.camera.clone()),
            screen: media.filter(|m| !m.screen_muted).and_then(|m| m.screen.clone()),
        }
    }

    fn publish(&self) {
        let mut participants = Vec::with_capacity(self.members.len() + 1);
        // Our own tile shows what we publish, from our side.
        participants.push(CallParticipant {
            local: true,
            muted: !self.microphone,
            undecryptable: false,
            camera: self.camera.clone(),
            screen: self.screen.clone(),
            ..self.participant(&self.user, &self.device, self.tracks.get(&self.local_identity))
        });
        participants.extend(self.members.iter().map(|member| {
            let media = member.identities.iter().find_map(|identity| self.tracks.get(identity));
            self.participant(&member.user, &member.device, media)
        }));
        self.ctx.emit(Event::Call(Some(Box::new(CallState {
            room: self.room_key.clone(),
            phase: self.phase,
            encrypted: self.encrypted,
            microphone: self.microphone,
            camera: self.camera.is_some() || self.starting.contains_key(&TrackKind::Camera),
            screen: self.screen.is_some() || self.starting.contains_key(&TrackKind::Screen),
            participants,
        }))));
    }

    /// Hangs up: leaves the media room and announces the leave, through the delayed event the
    /// server already holds when there is one.
    async fn leave(self) {
        let Self { ctx, client, room, media, delay_id, state_key, .. } = self;
        media.close().await;
        let sent = match delay_id {
            Some(delay_id) => client.update_delayed_event(delay_id, UpdateAction::Send, None).await.is_ok(),
            None => false,
        };
        if !sent && let Err(err) = room.send_state_event_raw(MEMBER_TYPE, &state_key, json!({})).await {
            warn!("couldn't announce leaving the call: {err}");
        }
        ctx.emit(Event::Call(None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_key_is_retried_without_rotating_again() {
        let mut key = MediaKey::new(0);
        let device = (ruma::user_id!("@alice:x").to_owned(), OwnedDeviceId::from("A"), MilliSecondsSinceUnixEpoch::now());
        for _ in 0..3 {
            key.created = Instant::now() - KEY_GRACE;
            assert_eq!(key.recipients(HashSet::from([device.clone()])), [device.clone()]);
            assert_eq!(key.index, 1);
        }
        key.shared.insert(device.clone());
        assert!(key.recipients(HashSet::from([device])).is_empty());
        assert!(key.recipients(HashSet::new()).is_empty());
        assert_eq!(key.index, 2);
    }
}
