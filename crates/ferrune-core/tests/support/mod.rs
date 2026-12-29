//! Harness for the live tests: fresh accounts on the local homeserver, engines with in-memory
//! secret stores and temporary folders, and a model that folds the engine's events the way the
//! UI does so tests can wait for observable state.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use ferrune_core::{
    Command, Config, Engine, Event, JoinRequest, KnockUpdate, MediaFacts, MediaProbe, NewRoom, Picture, PublicRoom, RoomMember, RoomPreview,
    RoomTypeFilterChoice, SecretStore, SpaceHome, SpaceSummary, SpaceUpdate, SyncStatus, ThreadSummary, UserInfo,
    Zeroizing,
    vm::{
        Account, Content, EventRow, Member, Pagination, RoomDetails, RoomSummary, Security, TimelineRow, Typing,
        Verification, VerificationStage,
    },
};
use matrix_sdk::{
    Client,
    ruma::{
        OwnedRoomId, UserId,
        api::{
            client::{
                account::register,
                uiaa::{AuthData, RegistrationToken},
            },
            error::ErrorKind,
        },
    },
};
use tempfile::TempDir;

/// Another server can be named when building the tests, such as a fresh one whose first account
/// is its admin.
pub const HOMESERVER: &str = match option_env!("FERRUNE_TEST_HOMESERVER") {
    Some(server) => server,
    None => "http://localhost:6167",
};
const REGISTRATION_TOKEN: &str = "ferrune-dev";
/// How long any single expectation may take before the test fails.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Runtime for the setup work the engine has no command for (registration, room creation).
/// Forcing it also installs the `RUST_LOG`-filtered tracing subscriber.
static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    // Registration uses the SDK directly, before the first engine starts.
    ferrune_call::init_tls();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init()
        .ok();
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("test runtime")
});

/// A freshly registered account, so runs never see each other's cross-signing or rooms.
pub struct User {
    pub id: String,
    pub password: String,
}

impl User {
    pub fn register(prefix: &str) -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_nanos();
        let localpart = format!("{prefix}-{nanos:x}");
        let password = format!("password-{localpart}");
        RUNTIME.block_on(async {
            let client = Client::builder().homeserver_url(HOMESERVER).build().await.expect("client");
            let mut request = register::v3::Request::new();
            request.username = Some(localpart.clone());
            request.password = Some(password.clone());
            request.inhibit_login = true;
            let session = match client.matrix_auth().register(request.clone()).await {
                Ok(_) => return,
                Err(err) => err.as_uiaa_response().expect("registration asks for a token").session.clone(),
            };
            let mut token = RegistrationToken::new(REGISTRATION_TOKEN.into());
            token.session = session;
            request.auth = Some(AuthData::RegistrationToken(token));
            // Suites register many accounts at once; the server rate-limits bursts.
            for _ in 0..30 {
                match client.matrix_auth().register(request.clone()).await {
                    Ok(_) => return,
                    Err(err) if matches!(err.client_api_error_kind(), Some(ErrorKind::LimitExceeded(_))) => {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    Err(err) => panic!("registration with token: {err}"),
                }
            }
            panic!("registration stayed rate-limited");
        });
        Self { id: format!("@{localpart}:localhost"), password }
    }

    /// Runs `f` with a throwaway, logged-in SDK client of this user, then logs it out again.
    pub fn with_client<T>(&self, f: impl AsyncFnOnce(&Client) -> T) -> T {
        RUNTIME.block_on(async {
            let client = Client::builder().homeserver_url(HOMESERVER).build().await.expect("client");
            client
                .matrix_auth()
                .login_username(&self.id, &self.password)
                .initial_device_display_name("Ferrune test helper")
                .await
                .expect("helper login");
            let out = f(&client).await;
            client.logout().await.expect("helper logout");
            out
        })
    }

    /// Creates an encrypted DM with `other` invited and returns its room ID.
    pub fn create_dm(&self, other: &User) -> String {
        let other = UserId::parse(&other.id).expect("user id");
        self.with_client(async |client: &Client| {
            let room = client.create_dm(&other).await.expect("create DM");
            let id: OwnedRoomId = room.room_id().to_owned();
            id.to_string()
        })
    }
}

/// Secrets kept in memory instead of the OS keyring.
#[derive(Default)]
pub struct MemorySecrets {
    secrets: Mutex<HashMap<String, Zeroizing<Vec<u8>>>>,
    /// How many upcoming reads fail, as a crashed or restarting keyring daemon does.
    failing_reads: AtomicUsize,
}

impl MemorySecrets {
    pub fn accounts(&self) -> Vec<String> {
        self.secrets.lock().unwrap().keys().cloned().collect()
    }

    pub fn fail_reads(&self, count: usize) {
        self.failing_reads.store(count, Ordering::SeqCst);
    }
}

impl SecretStore for MemorySecrets {
    fn read(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        if self.failing_reads.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            return Err("org.freedesktop.DBus.Error.NoReply: Remote peer disconnected".into());
        }
        Ok(self.secrets.lock().unwrap().get(account).cloned())
    }

    fn write(&self, account: &str, secret: &[u8]) -> Result<(), String> {
        self.secrets.lock().unwrap().insert(account.to_owned(), Zeroizing::new(secret.to_vec()));
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        self.secrets.lock().unwrap().remove(account);
        Ok(())
    }
}

/// Reads every media file as a three-second 640×360 clip with a grey first picture.
struct FakeProbe;

impl MediaProbe for FakeProbe {
    fn probe(&self, _: &Path, video: bool, _: (u32, u32)) -> Result<MediaFacts, String> {
        Ok(MediaFacts {
            duration: Some(Duration::from_secs(3)),
            size: video.then_some((640, 360)),
            picture: video.then(|| Picture { width: 320, height: 180, rgb: vec![128; 320 * 180 * 3] }),
        })
    }
}

/// The timeline in the open room's message list.
#[derive(Default)]
#[allow(dead_code)] // Only tests/timeline.rs looks at all of it.
pub struct Shown {
    pub generation: u64,
    pub live: bool,
    pub landing: Option<ferrune_core::Landing>,
    pub read_marker: Option<Arc<str>>,
    pub newer: Pagination,
    /// Pages of older and newer messages that weren't the last.
    pub pages: [usize; 2],
}

/// Everything the engine reported so far, folded like the UI folds it.
#[derive(Default)]
pub struct Model {
    pub restoring: bool,
    pub account: Option<Account>,
    pub recent_emoji: Vec<String>,
    pub logged_out: Option<Option<String>>,
    pub restore_failed: Option<String>,
    pub login_failed: Option<String>,
    // The login screen
    pub server: Option<Result<ferrune_core::ServerInfo, String>>,
    pub opened: Vec<String>,
    pub auth: std::collections::VecDeque<ferrune_core::AuthUpdate>,
    pub sync: Option<SyncStatus>,
    pub rooms: imbl::Vector<Arc<RoomSummary>>,
    pub room: Option<RoomDetails>,
    pub timelines: HashMap<Arc<str>, imbl::Vector<Arc<TimelineRow>>>,
    pub pagination: HashMap<Arc<str>, Pagination>,
    pub shown: Shown,
    pub jumps: Vec<ferrune_core::Jump>,
    pub event_links: Vec<(Arc<str>, Arc<str>)>,
    pub typing: HashMap<Arc<str>, Typing>,
    pub media: HashMap<Arc<str>, Result<Arc<[u8]>, String>>,
    pub playback: HashMap<Arc<str>, Result<Arc<[u8]>, String>>,
    pub encoded: HashMap<Arc<str>, Result<ferrune_core::VoiceMessage, String>>,
    pub sticker_packs: Option<Box<[ferrune_core::StickerPack]>>,
    pub security: Security,
    pub verification: Option<Verification>,
    pub recovery_keys: Vec<Zeroizing<String>>,
    pub notices: Vec<String>,
    /// One expected failure, identified by text unique to the operation being tested.
    pub expected_error: Option<&'static str>,
    // Threads, spaces and room management
    pub navigations: Vec<Arc<str>>,
    pub spaces: Arc<[SpaceSummary]>,
    pub space_home: Option<SpaceHome>,
    pub space_updates: Vec<SpaceUpdate>,
    pub threads: HashMap<Arc<str>, imbl::Vector<Arc<ThreadSummary>>>,
    pub thread_timelines: HashMap<Arc<str>, imbl::Vector<Arc<TimelineRow>>>,
    pub pinned: HashMap<Arc<str>, imbl::Vector<Arc<TimelineRow>>>,
    pub members: HashMap<Arc<str>, Arc<[RoomMember]>>,
    pub user_info: Option<UserInfo>,
    pub user_directory: Option<(String, Box<[Member]>)>,
    pub public_rooms: Option<(String, Box<[PublicRoom]>)>,
    pub public_room_type: Option<RoomTypeFilterChoice>,
    pub directory_networks: Option<Box<[ferrune_core::DirectoryNetwork]>>,
    pub knock_previews: Vec<RoomPreview>,
    pub knock_requests: HashMap<Arc<str>, Box<[JoinRequest]>>,
    pub knock_answers: Vec<(Arc<str>, bool)>,
    // Settings, notifications and desktop integration
    pub notifications: Vec<ferrune_core::Notify>,
    pub push: Option<ferrune_core::PushSettings>,
    pub account_info: Option<ferrune_core::AccountInfo>,
    pub devices: Option<Arc<[ferrune_core::Device]>>,
    pub settings_done: Vec<(ferrune_core::SettingsOp, Result<(), String>)>,
    pub badge: Option<u32>,
    /// What each download to disk last reported.
    pub saves: HashMap<u64, ferrune_core::SaveState>,
    // Room settings
    pub configs: HashMap<Arc<str>, ferrune_core::RoomConfig>,
    /// Every other room settings update, in order.
    pub room_updates: Vec<ferrune_core::RoomSettingsUpdate>,
    // Calls
    pub call: Option<Box<ferrune_core::CallState>>,
    pub calls_ended: usize,
    pub rings: Vec<ferrune_core::IncomingCall>,
    pub screen_sources: Option<Vec<ferrune_core::ScreenSource>>,
    // Encryption
    pub reset: Option<ferrune_core::IdentityReset>,
    pub identities: HashMap<Arc<str>, Arc<[ferrune_core::IdentityChange]>>,
    pub locations: Vec<ferrune_core::LocationUpdate>,
    // Composer
    /// Stored drafts by room, as Markdown.
    pub stored_drafts: Option<Vec<(Arc<str>, String)>>,
    /// The draft each room or thread was last opened with.
    pub drafts: HashMap<Arc<str>, Option<ferrune_core::RestoredDraft>>,
    pub staged: Option<(Vec<ferrune_core::StagedFile>, Option<u64>)>,
    // Message actions
    pub message_actions: Vec<ferrune_core::ActionUpdate>,
    // Link previews
    pub preview_rooms: HashMap<Arc<str>, Option<bool>>,
    // Room files and chat export
    pub files: Option<ferrune_core::RoomFiles>,
    pub exports: Vec<ferrune_core::ExportState>,
    // Search
    pub search: Option<SearchResults>,
    pub indexing: Option<ferrune_core::Indexing>,
}

/// The results of the last answered search.
pub struct SearchResults {
    pub query: ferrune_core::SearchQuery,
    pub hits: Vec<ferrune_core::SearchHit>,
    pub more: bool,
    pub server_error: Option<Arc<str>>,
}

impl Model {
    fn apply(&mut self, event: Event) {
        match event {
            Event::Restoring => self.restoring = true,
            Event::LoggedOut { reason } => {
                *self = Self { logged_out: Some(reason), ..Self::default() };
            }
            Event::RestoreFailed(err) => self.restore_failed = Some(err),
            Event::Server(server) => self.server = Some(server),
            Event::OpenUrl(url) => self.opened.push(url),
            Event::Auth(update) => self.auth.push_back(update),
            Event::LoginFailed(err) => self.login_failed = Some(err),
            Event::LoggedIn { account, recent_emoji } => {
                self.logged_out = None;
                self.account = Some(account);
                self.recent_emoji = recent_emoji;
            }
            Event::Profile(account) => self.account = Some(account),
            Event::Sync(status) => self.sync = Some(status),
            Event::RoomList(diffs) => diffs.into_iter().for_each(|d| d.apply(&mut self.rooms)),
            Event::RoomCount(_) => {}
            Event::Room(details) => self.room = details,
            Event::TimelineOpened { room, generation, live, landing, read_marker, rows } => {
                assert!(generation > self.shown.generation, "generations only grow");
                self.pagination.remove(&room);
                self.timelines.insert(room, rows);
                self.shown = Shown { generation, live, landing: Some(landing), read_marker, newer: Pagination::Idle, pages: [0; 2] };
            }
            // Late events of an earlier timeline are void.
            Event::Timeline { generation, .. }
            | Event::Pagination { generation, .. }
            | Event::PaginationNewer { generation, .. }
            | Event::PageLoaded { generation, .. }
            | Event::ReadMarker { generation, .. }
                if generation != self.shown.generation => {}
            Event::Timeline { room, diffs, .. } => {
                let rows = self.timelines.entry(room).or_default();
                diffs.into_iter().for_each(|d| d.apply(rows));
            }
            Event::ReadMarker { event, .. } => self.shown.read_marker = event,
            Event::Pagination { room, state, .. } => {
                self.pagination.insert(room, state);
            }
            Event::PaginationNewer { state, .. } => self.shown.newer = state,
            Event::PageLoaded { newer, .. } => self.shown.pages[usize::from(newer)] += 1,
            Event::Jumped { jump, .. } => self.jumps.push(jump),
            Event::NavigateToEvent { room, event } => self.event_links.push((room, event)),
            Event::Typing { room, typing } => {
                self.typing.insert(room, typing);
            }
            Event::Media { key, bytes, .. } => {
                self.media.insert(key, bytes);
            }
            Event::Playback { key, bytes } => {
                self.playback.insert(key, bytes);
            }
            Event::VoiceEncoded { id, voice } => {
                self.encoded.insert(id, voice);
            }
            Event::Security(security) => self.security = security,
            Event::Verification(verification) => self.verification = verification,
            Event::RecoveryKey(key) => self.recovery_keys.push(key),
            Event::Notice(notice) => self.notices.push(notice),
            Event::Error(err) => {
                assert!(self.expected_error.take().is_some_and(|expected| err.contains(expected)), "engine reported an error: {err}");
            }
            Event::Navigate(room) => self.navigations.push(room),
            Event::Spaces(spaces) => self.spaces = spaces,
            Event::SpaceHome(home) => self.space_home = home,
            Event::Space(update) => self.space_updates.push(update),
            Event::Threads { room, diffs } => {
                let threads = self.threads.entry(room).or_default();
                diffs.into_iter().for_each(|d| d.apply(threads));
            }
            Event::ThreadTimeline { root, diffs } => {
                let rows = self.thread_timelines.entry(root).or_default();
                diffs.into_iter().for_each(|d| d.apply(rows));
            }
            Event::PinnedTimeline { room, diffs } => {
                let rows = self.pinned.entry(room).or_default();
                diffs.into_iter().for_each(|d| d.apply(rows));
            }
            Event::RoomMembers { room, members } => {
                self.members.insert(room, members);
            }
            Event::UserInfo(info) => self.user_info = Some(info),
            Event::UserDirectory { query, users } => self.user_directory = Some((query, users)),
            Event::PublicRooms { query, rooms, room_type, .. } => {
                self.public_rooms = Some((query, rooms));
                self.public_room_type = Some(room_type);
            }
            Event::DirectoryNetworks { networks } => self.directory_networks = Some(networks),
            Event::Knock(update) => match update {
                KnockUpdate::Preview(preview) => self.knock_previews.push(preview),
                KnockUpdate::Requests { room, requests } => {
                    self.knock_requests.insert(room, requests);
                }
                KnockUpdate::Answered { room, accepted, .. } => self.knock_answers.push((room, accepted)),
                KnockUpdate::Knocked { .. } => {}
            },
            Event::Notify(notify) => self.notifications.push(notify),
            Event::Badge(count) => self.badge = Some(count),
            Event::Call(call) => {
                self.calls_ended += usize::from(call.is_none());
                self.call = call;
            }
            Event::Ring(ring) => self.rings.push(ring),
            Event::RingEnded(id) => self.rings.retain(|ring| ring.notification != id),
            Event::ScreenSources(sources) => self.screen_sources = Some(sources),
            Event::Settings(update) => match update {
                ferrune_core::SettingsUpdate::Account(info) => self.account_info = Some(info),
                ferrune_core::SettingsUpdate::Push(push) => self.push = Some(push),
                ferrune_core::SettingsUpdate::Devices(devices) => self.devices = Some(devices),
                ferrune_core::SettingsUpdate::Done { op, result } => self.settings_done.push((op, result)),
                _ => {}
            },
            Event::RoomSettings(ferrune_core::RoomSettingsUpdate::Config(config)) => {
                self.configs.insert(config.id.clone(), *config);
            }
            Event::RoomSettings(update) => self.room_updates.push(update),
            Event::Crypto(ferrune_core::CryptoUpdate::Reset(reset)) => self.reset = reset,
            Event::Crypto(ferrune_core::CryptoUpdate::Identities { room, changes }) => {
                self.identities.insert(room, changes);
            }
            Event::Location(update) => self.locations.push(update),
            Event::Draft(ferrune_core::DraftUpdate::Stored(stored)) => self.stored_drafts = Some(stored.into()),
            Event::Draft(ferrune_core::DraftUpdate::Restored { view, draft }) => {
                self.drafts.insert(view, draft);
            }
            Event::Attachment(ferrune_core::AttachmentUpdate::Staged { files, limit, .. }) => self.staged = Some((files, limit)),
            Event::MessageAction(update) => self.message_actions.push(update),
            Event::UrlPreview(update) => match update {
                ferrune_core::PreviewUpdate::Previews(_) => {}
                ferrune_core::PreviewUpdate::Room { room, enabled } => {
                    self.preview_rooms.insert(room, enabled);
                }
            },
            Event::Sticker(update) => match update {
                ferrune_core::StickerUpdate::Packs { packs, .. } => self.sticker_packs = Some(packs),
                ferrune_core::StickerUpdate::Added { .. } => {}
            },
            Event::History(ferrune_core::HistoryUpdate::Files(files)) => self.files = Some(files),
            Event::History(ferrune_core::HistoryUpdate::Export(state)) => self.exports.push(state),
            Event::Search(update) => self.apply_search(update),
            Event::Save { id, state } => drop(self.saves.insert(id, state)),
            _ => {}
        }
    }

    fn apply_search(&mut self, update: ferrune_core::SearchUpdate) {
        use ferrune_core::SearchUpdate;
        match update {
            SearchUpdate::Page { query, append: false, hits, more, server_error } => {
                self.search = Some(SearchResults { query, hits, more, server_error });
            }
            SearchUpdate::Page { query, hits, more, server_error, .. } => {
                if let Some(search) = self.search.as_mut().filter(|search| search.query == query) {
                    search.hits.extend(hits);
                    search.more = more;
                    search.server_error = server_error;
                }
            }
            SearchUpdate::Failed { query, error } => panic!("search for {query:?} failed: {error}"),
            SearchUpdate::Changed { event, text } => {
                let Some(search) = &mut self.search else { return };
                match text {
                    Some(text) => search.hits.iter_mut().filter(|hit| hit.event == event).for_each(|hit| hit.text = text.clone()),
                    None => search.hits.retain(|hit| hit.event != event),
                }
            }
            SearchUpdate::Indexing(indexing) => self.indexing = Some(indexing),
        }
    }

    pub fn stage(&self) -> Option<&VerificationStage> {
        self.verification.as_ref().map(|v| &v.stage)
    }

    pub fn summary(&self, room: &str) -> Option<&RoomSummary> {
        self.rooms.iter().map(|r| &**r).find(|r| &*r.id == room)
    }

    pub fn rows(&self, room: &str) -> impl Iterator<Item = &TimelineRow> {
        self.timelines.get(room).into_iter().flat_map(|rows| rows.iter().map(|r| &**r))
    }

    pub fn events(&self, room: &str) -> impl Iterator<Item = &EventRow> {
        self.rows(room).filter_map(|row| match row {
            TimelineRow::Event(event) => Some(&**event),
            _ => None,
        })
    }

    /// The remote (sent) message whose plain text is `text`.
    pub fn message(&self, room: &str, text: &str) -> Option<&EventRow> {
        self.events(room).find(|e| e.event_id.is_some() && text_of(e).as_deref() == Some(text))
    }

    pub fn by_event_id(&self, room: &str, event_id: &str) -> Option<&EventRow> {
        self.events(room).find(|e| e.event_id.as_deref() == Some(event_id))
    }
}

pub fn text_of(event: &EventRow) -> Option<String> {
    match &event.content {
        Content::Text { body, .. } => Some(body.plain()),
        _ => None,
    }
}

/// One Ferrune session: an engine over its own data and cache folders.
pub struct Device {
    engine: Option<Engine>,
    events: Receiver<Event>,
    pub secrets: Arc<MemorySecrets>,
    pub dir: TempDir,
    pub model: Model,
    name: String,
}

impl Device {
    pub fn new(name: &str) -> Self {
        LazyLock::force(&RUNTIME);
        let dir = tempfile::Builder::new().prefix("ferrune-live-").tempdir().expect("temp dir");
        let secrets = Arc::new(MemorySecrets::default());
        let (engine, events) = spawn(dir.path(), name, secrets.clone());
        Self { engine: Some(engine), events, secrets, dir, model: Model::default(), name: name.to_owned() }
    }

    /// Logs in with a password and waits for the session to sync.
    pub fn login(name: &str, user: &User) -> Self {
        let mut device = Self::new(name);
        device.send(Command::LoginPassword {
            server: HOMESERVER.into(),
            user: user.id.clone(),
            password: Zeroizing::new(user.password.clone()),
        });
        device.logged_in();
        device.wait("sync running", |m| (m.sync == Some(SyncStatus::Running)).then_some(()));
        device
    }

    pub fn logged_in(&mut self) {
        self.wait("login", |m| {
            if let Some(err) = &m.login_failed {
                panic!("login failed: {err}");
            }
            m.account.as_ref().map(drop)
        });
    }

    pub fn data_dir(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.dir.path().join("cache")
    }

    pub fn user_id(&self) -> String {
        self.model.account.as_ref().expect("logged in").user_id.to_string()
    }

    pub fn device_id(&self) -> String {
        self.model.account.as_ref().expect("logged in").device_id.to_string()
    }

    /// Shuts the engine down and starts a new one over the same folders and secrets, as an app
    /// restart does.
    pub fn restart(&mut self) {
        drop(self.engine.take());
        let (engine, events) = spawn(self.dir.path(), &self.name, self.secrets.clone());
        self.engine = Some(engine);
        self.events = events;
        self.model = Model::default();
    }

    pub fn send(&self, command: Command) {
        self.engine.as_ref().expect("engine running").send(command);
    }

    /// Applies events until `check` returns a value, panicking after [`TIMEOUT`].
    pub fn wait<T>(&mut self, what: &str, mut check: impl FnMut(&Model) -> Option<T>) -> T {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(value) = check(&self.model) {
                return value;
            }
            match self.events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(event) => self.model.apply(event),
                Err(RecvTimeoutError::Timeout) => panic!(
                    "{}: timed out waiting for {what}; security {:?}, verification {:?}, rooms {:#?}",
                    self.name, self.model.security, self.model.verification, self.model.rooms
                ),
                Err(RecvTimeoutError::Disconnected) => panic!("{}: engine stopped while waiting for {what}", self.name),
            }
        }
    }

    /// Applies whatever arrives within `period`, for checks that something does not happen.
    pub fn settle(&mut self, period: Duration) {
        let deadline = Instant::now() + period;
        while let Ok(event) = self.events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            self.model.apply(event);
        }
    }
}

fn spawn(dir: &Path, name: &str, secrets: Arc<MemorySecrets>) -> (Engine, Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let config = Config {
        data_dir: dir.join("data"),
        cache_dir: dir.join("cache"),
        device_name: format!("Ferrune test {name}"),
        client_name: "Ferrune tests".into(),
        client_uri: "https://ferrune.invalid".into(),
        secrets,
        probe: Arc::new(FakeProbe),
    };
    let engine = Engine::spawn(config, Arc::new(move |event| drop(tx.lock().unwrap().send(event)))).expect("engine");
    (engine, rx)
}

pub fn new_room(name: &str) -> NewRoom {
    NewRoom {
        name: name.into(),
        topic: String::new(),
        join_rule: ferrune_core::JoinRule::Invite,
        encrypted: true,
        space: false,
        parent: None,
        invite: Box::new([]),
    }
}

/// Sends `command` and waits for the room it navigates to.
pub fn navigate(device: &mut Device, command: Command) -> Arc<str> {
    let seen = device.model.navigations.len();
    device.send(command);
    device.wait("navigation", |m| m.navigations.get(seen).cloned())
}

pub fn join(device: &mut Device, room: &Arc<str>) {
    device.wait("invite", |m| m.summary(room).filter(|r| r.is_invite).map(drop));
    device.send(Command::JoinRoom(room.clone()));
    device.wait("joined", |m| m.summary(room).filter(|r| !r.is_invite).map(drop));
}
