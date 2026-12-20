//! Ferrune's Matrix engine.
//!
//! [`Engine::spawn`] starts a private multi-threaded Tokio runtime that owns the matrix-sdk
//! [`Client`](matrix_sdk::Client), its encrypted SQLite stores and every sync, timeline and
//! crypto task. The UI talks to it with [`Command`]s over an unbounded channel (sending never
//! blocks) and receives [`Event`]s through a [`Sink`] it provides, already converted into the
//! plain view models of [`vm`]. No SDK call, store access or HTML parse happens on the caller's
//! thread.

mod auth;
mod convert;
mod crypto;
mod engine;
mod html;
mod media;
mod rooms;
mod secrets;
mod timeline;
pub mod vm;

use std::{path::PathBuf, sync::Arc};

pub use eyeball_im::VectorDiff;
pub use secrets::SecretStore;
use tokio::sync::mpsc;
use vm::*;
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
    CancelLogin,
    Logout,

    SetRoomFilter(RoomFilter),
    SetRoomSearch(String),
    LoadMoreRooms,
    /// Rooms currently on screen, so the engine keeps their previews fresh.
    VisibleRooms(Vec<Arc<str>>),
    OpenRoom(Arc<str>),
    CloseRoom,
    JoinRoom(Arc<str>),
    LeaveRoom(Arc<str>),
    SetFavourite { room: Arc<str>, favourite: bool },
    SetMarkedUnread { room: Arc<str>, unread: bool },

    Paginate,
    Send { body: String, reply_to: Option<Arc<str>> },
    Edit { item: ItemKey, body: String },
    React { item: ItemKey, key: String },
    Redact { item: ItemKey, reason: Option<String> },
    RetrySend(ItemKey),
    CancelSend(ItemKey),
    SendFile(PathBuf),
    MarkRead,
    Typing(bool),

    Media { media: MediaRef, size: MediaSize },
    /// Download the original file and write it to `path`.
    SaveMedia { media: MediaRef, path: PathBuf },

    Recover(Zeroizing<String>),
    EnableRecovery,
    ResetRecoveryKey,
    VerifyThisDevice,
    VerifyUser(Arc<str>),
    AcceptVerification,
    ConfirmEmoji,
    RejectEmoji,
    CancelVerification,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerInfo {
    pub server: Arc<str>,
    pub password: bool,
    pub oauth: bool,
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
    Server(Result<ServerInfo, String>),
    LoginFailed(String),
    /// Open this URL in the user's browser to continue an OAuth login.
    OpenUrl(String),
    LoggedIn(Account),
    Profile(Account),
    Sync(SyncStatus),

    RoomList(Vec<VectorDiff<Arc<RoomSummary>>>),
    RoomCount(Option<u32>),
    Room(Option<RoomDetails>),
    Timeline { room: Arc<str>, diffs: Vec<VectorDiff<Arc<TimelineRow>>> },
    Pagination { room: Arc<str>, state: Pagination },
    Typing { room: Arc<str>, typing: Typing },

    Media { key: Arc<str>, size: MediaSize, bytes: Result<Arc<[u8]>, String> },

    Security(Security),
    Verification(Option<Verification>),
    /// A freshly generated recovery key, shown once for the user to save.
    RecoveryKey(Zeroizing<String>),
    Notice(String),
    Error(String),
}

/// Handle to the running engine. Dropping it shuts the runtime down.
pub struct Engine {
    commands: mpsc::UnboundedSender<Command>,
    runtime: Option<tokio::runtime::Runtime>,
}

impl Engine {
    pub fn spawn(config: Config, sink: Sink) -> std::io::Result<Self> {
        let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .thread_name("ferrune-engine")
            .enable_all()
            .build()?;
        let (commands, inbox) = mpsc::unbounded_channel();
        runtime.spawn(engine::run(config, sink, inbox));
        Ok(Self { commands, runtime: Some(runtime) })
    }

    /// Queues a command. Never blocks; commands sent after shutdown are dropped.
    pub fn send(&self, command: Command) {
        self.commands.send(command).ok();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(std::time::Duration::from_secs(2));
        }
    }
}
