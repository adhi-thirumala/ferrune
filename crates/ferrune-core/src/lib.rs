//! Ferrune's Matrix engine.
//!
//! [`Engine::spawn`] starts a private multi-threaded Tokio runtime that owns the matrix-sdk
//! [`Client`](matrix_sdk::Client), its encrypted SQLite stores and every sync, timeline and
//! crypto task. The UI talks to it with [`Command`]s over an unbounded channel (sending never
//! blocks) and receives [`Event`]s through a [`Sink`] it provides, already converted into the
//! plain view models of [`vm`]. No SDK call, store access or HTML parse happens on the caller's
//! thread.

mod attachments;
mod auth;
mod call;
mod compose;
mod convert;
mod crypto;
mod devices;
mod directory;
mod drafts;
mod engine;
pub mod geo;
mod history;
mod html;
mod knocks;
mod language;
mod live_location;
mod location;
mod maps;
mod media;
mod members;
mod message_actions;
mod notifications;
mod polls;
mod problem;
mod room_actions;
mod room_admin;
mod room_settings;
mod rooms;
mod search;
mod secrets;
mod settings;
mod spaces;
mod stickers;
mod threads;
mod timeline;
mod url_previews;
pub mod vm;
mod voice;

use std::{path::PathBuf, sync::Arc};

pub use attachments::{AttachmentRequest, AttachmentUpdate, StagedFile, Upload, UploadSource};
pub use auth::{
    AuthRequest, AuthUpdate, Brand, BrowserTask, EmailNeed, IdentityProvider, NewAccount, PROVIDER_ICON, Policy,
    RegisterFailure, RegisterField, ResetTicket, Stage, StageReply, UsernameCheck,
};
pub use call::{
    CallDevice, CallDeviceList, CallDevices, CallParticipant, CallPhase, CallState, DeviceKind, IncomingCall,
    ScreenSource, ScreenSourceKind, VideoFeed, VideoFrame, VideoSink,
};
pub use compose::{BodyText, MessageBody, escape_html, markdown_to_html};
pub use convert::one_line;
pub use crypto::{CryptoRequest, CryptoUpdate, IdentityChange, IdentityReset};
pub use devices::Device;
pub use directory::{DirectoryNetwork, JoinRule, NewRoom, PublicRoom, RoomNetworkChoice, RoomTypeFilterChoice};
pub use drafts::{Draft, DraftMode, DraftRequest, DraftUpdate, RestoredDraft, RestoredMode};
pub use eyeball_im::{Vector, VectorDiff};
pub use history::{
    ExportFormat, ExportOptions, ExportRange, ExportState, FileKind, FileTab, FilesState, HistoryRequest, HistoryUpdate,
    RoomFiles, SharedFile, export_name, file_size,
};
pub use knocks::{JoinRequest, KnockRequest, KnockUpdate, RoomPreview};
pub use live_location::{LiveLocationRequest, Sharing};
pub use location::{LocationRequest, LocationUpdate};
pub use maps::{MapRequest, MapSource};
pub use media::{MAX_IN_MEMORY, MediaFacts, MediaProbe, Picture, SaveState};
pub use message_actions::{ActionRequest, ActionUpdate, EventSource};
pub use notifications::{Notify, PushChange, PushSettings};
pub use polls::{PollAnswerInput, PollRequest};
pub use room_actions::{AvatarSource, RoomAction};
pub use room_admin::{Moderation, Role, RoomMember, UserInfo};
pub use room_settings::{
    Access, BannedUser, DeleteCheck, DeleteStep, HistoryAccess, LeaveCheck, LeftRoom, Levels, Permission, Power, Rejoin,
    RoomConfig, RoomEdit, RoomSettingsRequest, RoomSettingsUpdate, RoomUser, RoomVersion, RoomVersions, SpaceOption,
    UpgradeStep, Upgraded,
};
pub use search::{Highlighted, Indexing, SearchHit, SearchQuery, SearchRequest, SearchUpdate};
pub use secrets::SecretStore;
pub use settings::{AccountInfo, AccountManager, AccountPage, CrossSigning, SettingsOp, SettingsRequest, SettingsUpdate};
pub use spaces::{
    SpaceAddState, SpaceCandidate, SpaceChild, SpaceHome, SpaceLeave, SpaceLeaveRoom, SpaceParent, SpaceRequest,
    SpaceSummary, SpaceUpdate,
};
pub use stickers::{Sticker, StickerPack, StickerRequest, StickerUpdate, StickerUsage};
pub use threads::{ThreadReply, ThreadSummary};
pub use timeline::{Jump, Landing};
use tokio::sync::mpsc;
pub use url_previews::{LinkPreview, PreviewRequest, PreviewUpdate, preview_links};
use vm::*;
pub use voice::{VOICE_RATE, VoiceMessage, VoiceRequest};
pub use zeroize::Zeroizing;

/// Receives engine events on an engine worker thread. Implementations hand them to the UI
/// thread and must not block.
pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Config {
    /// Persistent per-user data (XDG data dir on Linux): encrypted state and crypto stores.
    pub data_dir: PathBuf,
    /// Disposable data (XDG cache dir on Linux): event and media caches.
    pub cache_dir: PathBuf,
    /// Shown to the homeserver and other users as this session's device name.
    pub device_name: String,
    /// Client name, URI and redirect information used for OAuth 2.0 registration.
    pub client_name: String,
    pub client_uri: String,
    pub secrets: Arc<dyn SecretStore>,
    pub probe: Arc<dyn MediaProbe>,
}

/// Requests from the UI. Commands about the open room apply to the room last opened with
/// [`Command::OpenRoom`].
#[derive(Debug)]
pub enum Command {
    /// Resume the saved session, if any; answered with [`Event::LoggedIn`] or
    /// [`Event::LoggedOut`].
    Restore,
    /// Look up a server name or URL and report how it accepts logins.
    ResolveServer(String),
    LoginPassword { server: String, user: String, password: Zeroizing<String> },
    /// Start OAuth 2.0 / OIDC (Matrix Authentication Service) login in the browser.
    LoginOAuth { server: String },
    /// Give up on everything the login screen asked for, a login or registration included;
    /// answered with [`AuthUpdate::Cancelled`].
    CancelLogin,
    Logout,

    SetRoomFilter(RoomFilter),
    SetRoomSearch(String),
    LoadMoreRooms,
    /// Every room whose name matches, regardless of the room list's filter and space, most
    /// recent first (the most recent rooms for an empty query); answered with
    /// [`Event::SwitcherRooms`].
    SearchAllRooms(String),
    /// Rooms currently on screen, so the engine keeps their previews fresh.
    VisibleRooms(Vec<Arc<str>>),
    OpenRoom(Arc<str>),
    CloseRoom,
    JoinRoom(Arc<str>),
    SetFavourite { room: Arc<str>, favourite: bool },
    SetMarkedUnread { room: Arc<str>, unread: bool },

    /// Load older messages.
    Paginate,
    /// Load newer messages into history a jump opened.
    PaginateNewer,
    /// Show this event, opening the room if needed: in the live timeline if it has the event,
    /// else in the history around it. Answered with [`Event::TimelineOpened`] or
    /// [`Event::Jumped`]; a later jump replaces one still under way.
    JumpTo { room: Arc<str>, event: Arc<str> },
    /// Show the first unread message of the open room; answered like [`Command::JumpTo`].
    JumpToUnread,
    /// Return to the live timeline, giving up any jump under way.
    JumpToLatest,
    /// The user read the history a jump opened to its end: carry on in the live timeline.
    ContinueLive,
    /// `mentions` are the user IDs the body mentions, sent as `m.mentions`.
    Send { body: MessageBody, reply_to: Option<Arc<str>>, mentions: Box<[Arc<str>]> },
    /// Replaces a message's text, or a file's caption (removing it when `body` is empty).
    Edit { item: ItemKey, body: MessageBody, mentions: Box<[Arc<str>]> },
    React { item: ItemKey, key: String },
    Redact { item: ItemKey, reason: Option<String> },
    RetrySend(ItemKey),
    CancelSend(ItemKey),
    /// Send a read receipt for the newest message.
    MarkRead,
    /// Also move the read marker there, behind which the next visit finds its unread messages.
    MarkFullyRead,
    Typing(bool),
    /// What this account reveals to others while reading and typing; kept by the engine
    /// across sessions, so it applies before any room opens.
    SetPrivacy(Privacy),
    /// The process's language (`ferrune_l10n::set_language`) is another one now: report the rows
    /// again that hold text in the old one.
    LanguageChanged,

    Media { media: MediaRef, size: MediaSize },
    /// Download the original file and write it to `path`, replacing a file that is there once
    /// all of it arrived; answered with [`Event::Save`] carrying the same `id`.
    SaveMedia { id: u64, media: MediaRef, path: PathBuf },
    /// Stop a [`Command::SaveMedia`]; nothing more is reported about it.
    CancelSave(u64),
    /// Download a file to play it, in place of any still downloading; answered with
    /// [`Event::Playback`]. `None` only cancels.
    LoadPlayback(Option<MediaRef>),
    /// Encode a recording, a 16-bit mono WAV file at [`VOICE_RATE`], as a voice message;
    /// answered with [`Event::VoiceEncoded`] carrying the same `id`.
    EncodeVoice { id: Arc<str>, wav: Vec<u8> },

    Recover(Zeroizing<String>),
    EnableRecovery,
    ResetRecoveryKey,
    VerifyThisDevice,
    VerifyUser(Arc<str>),
    AcceptVerification,
    /// The emoji match.
    ConfirmEmoji,
    RejectEmoji,
    CancelVerification,

    // Composer and media UX
    /// Joined members of the open room matching a query; answered with [`Event::Members`].
    SearchMembers(String),
    /// Names and avatars of these users in the open room; answered with [`Event::Profiles`].
    Profiles(Box<[Arc<str>]>),

    // Settings, notifications and desktop integration
    /// A request from the settings dialog; answered with [`Event::Settings`].
    Settings(SettingsRequest),
    /// Verify another session of this account.
    VerifyDevice(Arc<str>),
    /// Open the room or event a `matrix:` or matrix.to link points at; answered with
    /// [`Event::Navigate`] or [`Event::NavigateToEvent`].
    OpenLink(String),

    // Threads, spaces and room management
    /// Narrow the room list to a space's rooms and open its home (`None`: all rooms).
    SelectSpace(Option<Arc<str>>),
    /// Load more children of the selected space.
    PaginateSpace,
    /// Open the open room's thread rooted at this event in the thread panel.
    OpenThread(Arc<str>),
    CloseThread,
    /// A message command (send, paginate, react…) for the open thread.
    Thread(Box<Command>),
    /// Load (more of) the open room's thread list; answered with [`Event::Threads`].
    LoadThreads,
    /// Load the open room's pinned messages; answered with [`Event::PinnedTimeline`].
    LoadPinned,
    Pin { event: Arc<str>, pinned: bool },
    /// Answered with [`Event::RoomMembers`], again whenever a membership changes.
    LoadMembers,
    /// A user of the open room; answered with [`Event::UserInfo`].
    LoadUser(Arc<str>),
    /// Kick, ban or unban a user of the open room.
    Moderate { user: Arc<str>, action: Moderation, reason: Option<String> },
    SetNotifyMode { room: Arc<str>, mode: NotifyMode },
    SetLowPriority { room: Arc<str>, low_priority: bool },
    Invite { room: Arc<str>, user: Arc<str> },
    IgnoreUser { user: Arc<str>, ignore: bool },
    /// Answered with [`Event::Navigate`] to the new room.
    CreateRoom(NewRoom),
    /// Open the direct chat with a user, creating it if needed; answered with [`Event::Navigate`].
    StartDm(Arc<str>),
    /// Answered with [`Event::UserDirectory`].
    SearchUsers(String),
    /// Search a server's public rooms (`None`: ours); `since` continues a previous search.
    SearchPublicRooms {
        query: String,
        server: Option<String>,
        since: Option<String>,
        network: RoomNetworkChoice,
        room_type: RoomTypeFilterChoice,
    },
    /// Load the third-party networks the homeserver offers for directory searches; answered
    /// with [`Event::DirectoryNetworks`].
    DirectoryNetworks,
    /// Join by room ID, alias or matrix.to / `matrix:` link; answered with [`Event::Navigate`].
    JoinByAddress { address: String, via: Box<[Arc<str>]> },

    // Calls
    /// Join the room's call (starting it if there is none), leaving any other call; reported
    /// with [`Event::Call`].
    JoinCall { room: Arc<str>, camera: bool },
    LeaveCall,
    /// Turn down a ring; `notification` is [`IncomingCall::notification`].
    DeclineCall { room: Arc<str>, notification: Arc<str> },
    CallMicrophone(bool),
    CallCamera(bool),
    /// Share this screen or window (one of [`Event::ScreenSources`]), or stop sharing.
    ShareScreen(Option<ScreenSource>),
    /// Answered with [`Event::ScreenSources`].
    ListScreenSources,
    /// Answered with [`Event::CallDevices`].
    ListCallDevices,
    SelectCallDevice { kind: DeviceKind, id: String },

    // Features whose module defines their requests
    /// Before signing in: registration, password reset, single sign-on.
    Auth(AuthRequest),
    /// QR code verification and resetting the identity.
    Crypto(CryptoRequest),
    Search(SearchRequest),
    History(HistoryRequest),
    UrlPreview(PreviewRequest),
    RoomSettings(RoomSettingsRequest),
    Knock(KnockRequest),
    Space(SpaceRequest),
    Map(MapRequest),
    LiveLocation(LiveLocationRequest),
    // These act on the open room's timeline, or its thread's within [`Command::Thread`].
    Poll(PollRequest),
    Sticker(StickerRequest),
    Location(LocationRequest),
    Attachment(AttachmentRequest),
    Voice(VoiceRequest),
    Draft(DraftRequest),
    MessageAction(ActionRequest),
    /// What slash commands do to the open room.
    RoomAction(RoomAction),
}

/// What this account sends about its own activity: read receipts and typing notices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Privacy {
    /// Public read receipts; when off, marking read sends private ones so unread counts
    /// still clear for this account.
    pub read_receipts: bool,
    /// Typing notices; when off, none are sent.
    pub typing_notifications: bool,
}

impl Default for Privacy {
    fn default() -> Self {
        Self { read_receipts: true, typing_notifications: true }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerInfo {
    pub server: Arc<str>,
    pub password: bool,
    pub oauth: bool,
    /// The server's own single sign-on, used where there is no OAuth, with the identity
    /// providers to choose from (none: the server picks). `None` if it has no single sign-on.
    pub sso: Option<Arc<[IdentityProvider]>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncStatus {
    Connecting,
    Running,
    Offline,
    Error,
}

#[derive(Debug)]
pub enum Event {
    Restoring,
    LoggedOut { reason: Option<String> },
    /// A saved session exists but couldn't be loaded, e.g. the OS keyring was unavailable or
    /// locked. Nothing was deleted; [`Command::Restore`] tries again.
    RestoreFailed(String),
    Server(Result<ServerInfo, String>),
    LoginFailed(String),
    /// Open this URL in the user's browser to continue an OAuth login.
    OpenUrl(String),
    LoggedIn(Account),
    Profile(Account),
    Sync(SyncStatus),

    RoomList(Vec<VectorDiff<Arc<RoomSummary>>>),
    RoomCount(Option<u32>),
    SwitcherRooms { query: String, rooms: Box<[Arc<RoomSummary>]> },
    Room(Option<RoomDetails>),
    /// Opening this room failed. A newer selection must not be dismissed.
    RoomOpenFailed(Arc<str>),
    /// The open room's message list shows another timeline, of a higher generation than any
    /// before: the live one, or history around an event. Later events of a lower generation are
    /// about rows that are gone.
    TimelineOpened {
        room: Arc<str>,
        generation: u64,
        live: bool,
        landing: Landing,
        /// See [`Event::ReadMarker`].
        read_marker: Option<Arc<str>>,
        rows: Vector<Arc<TimelineRow>>,
    },
    Timeline { room: Arc<str>, generation: u64, diffs: Vec<VectorDiff<Arc<TimelineRow>>> },
    /// The last event marked as fully read, or the nearest one with a row at or before it once
    /// that is loaded. The unread messages are those by other people after it.
    ReadMarker { room: Arc<str>, generation: u64, event: Option<Arc<str>> },
    Pagination { room: Arc<str>, generation: u64, state: Pagination },
    /// Newer messages in history; [`Pagination::ReachedStart`] once it is at the newest.
    PaginationNewer { room: Arc<str>, generation: u64, state: Pagination },
    /// A page of messages was loaded and there are more. It may have brought nothing to show,
    /// such as only reactions and thread replies.
    PageLoaded { room: Arc<str>, generation: u64, newer: bool },
    /// A jump ended without another timeline.
    Jumped { room: Arc<str>, jump: Jump },
    Typing { room: Arc<str>, typing: Typing },

    Media { key: Arc<str>, size: MediaSize, bytes: Result<Arc<[u8]>, String> },
    /// The file a [`Command::LoadPlayback`] asked for.
    Playback { key: Arc<str>, bytes: Result<Arc<[u8]>, String> },
    VoiceEncoded { id: Arc<str>, voice: Result<VoiceMessage, String> },
    /// How a [`Command::SaveMedia`] is going, until it is done or failed.
    Save { id: u64, state: SaveState },

    Security(Security),
    Verification(Option<Verification>),
    /// A freshly generated recovery key, shown once for the user to save.
    RecoveryKey(Zeroizing<String>),
    Notice(String),
    Error(String),

    // Composer and media UX
    /// Members of `room` matching `query`, best matches first.
    Members { room: Arc<str>, query: String, members: Box<[Member]> },
    /// The users a [`Command::Profiles`] asked for, as members of `room`.
    Profiles { room: Arc<str>, members: Box<[Member]> },

    // Settings, notifications and desktop integration
    Settings(SettingsUpdate),
    /// A new message the push rules say should notify.
    Notify(Notify),
    /// Show this room (a resolved link).
    Navigate(Arc<str>),
    /// Show this event (a resolved link to a message).
    NavigateToEvent { room: Arc<str>, event: Arc<str> },
    /// Notifying unread messages across all joined rooms, for the taskbar or dock badge.
    Badge(u32),

    // Threads, spaces and room management
    /// Joined spaces in space bar order, subspaces after their parent.
    Spaces(Arc<[SpaceSummary]>),
    /// The selected space's home; `None` once no space is selected.
    SpaceHome(Option<SpaceHome>),
    /// Answers and progress for space management.
    Space(SpaceUpdate),
    ThreadTimeline { root: Arc<str>, diffs: Vec<VectorDiff<Arc<TimelineRow>>> },
    ThreadPagination { root: Arc<str>, state: Pagination },
    Threads { room: Arc<str>, diffs: Vec<VectorDiff<Arc<ThreadSummary>>> },
    /// [`Pagination::ReachedStart`] once every thread is listed.
    ThreadsPagination { room: Arc<str>, state: Pagination },
    PinnedTimeline { room: Arc<str>, diffs: Vec<VectorDiff<Arc<TimelineRow>>> },
    RoomMembers { room: Arc<str>, members: Arc<[RoomMember]> },
    UserInfo(UserInfo),
    UserDirectory { query: String, users: Box<[Member]> },
    /// `append` continues the previous result; `next` pages further.
    PublicRooms {
        query: String,
        append: bool,
        rooms: Box<[PublicRoom]>,
        next: Option<String>,
        server: Option<String>,
        network: RoomNetworkChoice,
        room_type: RoomTypeFilterChoice,
    },
    /// Third-party networks the homeserver can search.
    DirectoryNetworks { networks: Box<[DirectoryNetwork]> },

    // Calls
    /// The call we are in, after every change; `None` once it ended.
    Call(Option<Box<CallState>>),
    Ring(IncomingCall),
    /// The ring with this notification ID stopped: answered elsewhere, expired, or the call ended.
    RingEnded(Arc<str>),
    ScreenSources(Vec<ScreenSource>),
    CallDevices(CallDeviceList),

    // Features whose module defines their updates
    Auth(AuthUpdate),
    Crypto(CryptoUpdate),
    Search(SearchUpdate),
    History(HistoryUpdate),
    UrlPreview(PreviewUpdate),
    RoomSettings(RoomSettingsUpdate),
    Knock(KnockUpdate),
    Sticker(StickerUpdate),
    Location(LocationUpdate),
    Attachment(AttachmentUpdate),
    Draft(DraftUpdate),
    MessageAction(ActionUpdate),
}

/// How long quitting waits for the session to end.
const QUIT_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Handle to the running engine. Dropping it ends the session, which writes unsaved drafts and
/// hangs up a call, and shuts the runtime down.
pub struct Engine {
    /// Commands and the runtime; `None` once the engine is dropping.
    running: Option<(mpsc::UnboundedSender<Command>, tokio::runtime::Runtime, tokio::task::JoinHandle<()>)>,
}

// LiveKit uses ring. Matrix's reqwest needs the provider installed before it builds a client.
fn init_tls() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

impl Engine {
    pub fn spawn(config: Config, sink: Sink) -> std::io::Result<Self> {
        init_tls();
        let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .thread_name("ferrune-engine")
            .enable_all()
            .build()?;
        let (commands, inbox) = mpsc::unbounded_channel();
        let actor = runtime.spawn(engine::run(config, sink, inbox));
        Ok(Self { running: Some((commands, runtime, actor)) })
    }

    /// Queues a command. Never blocks; commands sent after shutdown are dropped.
    pub fn send(&self, command: Command) {
        if let Some((commands, ..)) = &self.running {
            commands.send(command).ok();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some((commands, runtime, actor)) = self.running.take() {
            // The actor ends its session and finishes when no one can send it commands.
            drop(commands);
            if runtime.block_on(async { tokio::time::timeout(QUIT_WAIT, actor).await }).is_err() {
                tracing::warn!("the session didn't end within {QUIT_WAIT:?}");
            }
            runtime.shutdown_timeout(std::time::Duration::from_secs(2));
        }
    }
}
