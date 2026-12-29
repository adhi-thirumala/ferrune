//! The engine actor: one task owning the session and serializing every command against it.
//!
//! Slow work (logins, network requests, pagination) runs in spawned tasks so the actor keeps
//! answering; results that change the session come back through the internal channel.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ferrune_l10n::{Msg, msg, tr};
use matrix_sdk::{
    Client,
    ruma::{
        OwnedRoomId, RoomId,
        profile::{AvatarUrl, DisplayName},
    },
};
use matrix_sdk_ui::sync_service::{self, SyncService};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::AbortHandle,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{error, warn};

use crate::{
    AuthRequest, AuthUpdate, Command, Config, Event, Privacy, Sink, SyncStatus, auth, crypto::Crypto, media, rooms::RoomList, secrets::Paths,
    settings::Settings, timeline::{OpenRoom, Report}, vm::Account,
    directory, room_admin,
    history::History,
    knocks::Knocks,
    live_location::{self, LiveLocations},
    maps::Maps,
    problem::{Problem, problem},
    room_settings::RoomSettings,
    search::Search,
    url_previews::UrlPreviews,
    spaces::{SpaceRooms, Spaces},
    call::Calls,
    voice,
    stickers::Stickers,
};

/// How long ending a session waits for its tasks, a call's hang-up included.
const WIND_DOWN: Duration = Duration::from_secs(5);
const RECENT_EMOJI: &[u8] = b"ferrune.recent_emoji";

/// Engine context handed to every task. Each session gets its own, whose [`Tasks`] end with it.
pub(crate) struct Ctx {
    sink: Sink,
    pub config: Arc<Config>,
    pub paths: Arc<Paths>,
    internal: mpsc::UnboundedSender<Internal>,
    tasks: Tasks,
    pub drafts: crate::drafts::Drafts,
    /// Shared by every session of this engine, so a re-login keeps the person's choice.
    privacy: Arc<PrivacyState>,
    /// Signals that the app's language changed, across sessions as well.
    language: watch::Sender<()>,
}

impl Ctx {
    /// The same context with its own tasks, for one session.
    fn for_session(&self) -> Arc<Self> {
        Arc::new(Self {
            sink: self.sink.clone(),
            config: self.config.clone(),
            paths: self.paths.clone(),
            internal: self.internal.clone(),
            tasks: Tasks::default(),
            drafts: Default::default(),
            privacy: self.privacy.clone(),
            language: self.language.clone(),
        })
    }

    /// What this account sends about its activity.
    pub fn privacy(&self) -> Privacy {
        self.privacy.get()
    }

    fn set_privacy(&self, privacy: Privacy) {
        self.privacy.set(privacy);
    }

    /// Notified each time the app's language changes from now on.
    pub fn language(&self) -> watch::Receiver<()> {
        self.language.subscribe()
    }

    pub fn language_changed(&self) {
        self.language.send_replace(());
    }

    /// Where to spawn work. Returns an owned handle, so the spawned future can take `ctx`.
    pub fn tasks(&self) -> Tasks {
        self.tasks.clone()
    }

    pub fn emit(&self, event: Event) {
        (self.sink)(event);
    }

    /// Tells the person what failed and why, and the log in English.
    pub fn error(&self, context: Msg, reason: impl Into<Problem>) {
        self.report(Problem::during(context, reason.into()));
    }

    /// Like [`Self::error`], for a problem that says by itself what failed.
    pub fn report(&self, problem: Problem) {
        warn!("{}", problem.log);
        self.emit(Event::Error(problem.shown));
    }

    pub fn internal(&self, message: Internal) {
        self.internal.send(message).ok();
    }
}

/// The account's privacy switches, readable from every task of the engine.
pub(crate) struct PrivacyState {
    read_receipts: AtomicBool,
    typing_notifications: AtomicBool,
}

impl PrivacyState {
    fn new() -> Self {
        Self { read_receipts: AtomicBool::new(true), typing_notifications: AtomicBool::new(true) }
    }

    pub fn get(&self) -> Privacy {
        Privacy {
            read_receipts: self.read_receipts.load(Ordering::Relaxed),
            typing_notifications: self.typing_notifications.load(Ordering::Relaxed),
        }
    }

    fn set(&self, privacy: Privacy) {
        self.read_receipts.store(privacy.read_receipts, Ordering::Relaxed);
        self.typing_notifications.store(privacy.typing_notifications, Ordering::Relaxed);
    }
}

/// Results of spawned work that change what the actor owns.
pub(crate) enum Internal {
    /// A login or restore produced a ready client; a login's session is yet to be saved, along
    /// with its new store.
    SessionReady { attempt: u64, client: Client, store: Option<auth::NewStore> },
    /// Something to tell the login screen, unless it gave up on this attempt.
    Auth { attempt: u64, event: Event },
    SessionRevoked(String),
    /// The selected space's rooms changed; `None` lifts the room list's space narrowing.
    SpaceRooms(Option<SpaceRooms>),
    /// A task of the open room's timeline `generation` has something to report.
    Timeline { generation: u64, report: Report },
}

/// The work of one context: cancelled, and waited for, when its session ends.
#[derive(Clone, Default)]
pub(crate) struct Tasks {
    tracker: TaskTracker,
    cancel: CancellationToken,
    /// Closes when the last task of [`Self::spawn_in_order`] is over.
    last: Arc<Mutex<Option<oneshot::Receiver<()>>>>,
}

impl Tasks {
    /// Runs `future` until it finishes or the session ends.
    pub fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) {
        self.tracker.spawn(self.cancel.clone().run_until_cancelled_owned(future));
    }

    /// Like [`Self::spawn`], but starts `future` only once the ones given here before it are
    /// over, so messages are sent in the order they were written.
    pub fn spawn_in_order(&self, future: impl Future<Output = ()> + Send + 'static) {
        let (over, next) = oneshot::channel::<()>();
        let previous = self.last.lock().unwrap().replace(next);
        self.spawn(async move {
            let _over = over;
            if let Some(previous) = previous {
                // Always an error: the sender is only ever dropped.
                _ = previous.await;
            }
            future.await;
        });
    }

    /// Runs `future` until it finishes, the session ends or the returned [`Task`] drops.
    pub fn task(&self, future: impl Future<Output = ()> + Send + 'static) -> Task {
        Task(self.tracker.spawn(self.cancel.clone().run_until_cancelled_owned(future)).abort_handle())
    }

    /// Runs `future` to completion even past the session's end, which waits for it: for work
    /// that must finish, such as hanging up a call.
    pub fn spawn_to_end(&self, future: impl Future<Output = ()> + Send + 'static) {
        self.tracker.spawn(future);
    }

    /// Resolves once the session is ending: work run with [`Self::spawn_to_end`] should finish.
    pub async fn ended(&self) {
        self.cancel.cancelled().await;
    }

    /// Cancels the work and waits for it to wind down.
    async fn end(&self) {
        self.cancel.cancel();
        self.tracker.close();
        if tokio::time::timeout(WIND_DOWN, self.tracker.wait()).await.is_err() {
            warn!("{} session tasks still running after {WIND_DOWN:?}", self.tracker.len());
        }
    }
}

/// A spawned task aborted when its owner drops it.
pub(crate) struct Task(AbortHandle);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Task {
    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

struct Session {
    /// This session's context: its tasks end with it.
    ctx: Arc<Ctx>,
    client: Client,
    sync: Arc<SyncService>,
    rooms: RoomList,
    open: Option<OpenRoom>,
    crypto: Crypto,
    settings: Settings,
    spaces: Spaces,
    calls: Calls,
    /// The download of the file to play next.
    playback: Option<Task>,
    saves: media::Saves,
    features: Features,
    _watchers: Vec<Task>,
}

/// Self-contained features, each handling its own requests.
struct Features {
    search: Search,
    history: History,
    url_previews: UrlPreviews,
    room_settings: RoomSettings,
    knocks: Knocks,
    maps: Maps,
    live_locations: LiveLocations,
    stickers: Stickers,
}

impl Features {
    fn start(ctx: &Arc<Ctx>, client: &Client, search: Search) -> Self {
        Self {
            search,
            history: History::start(ctx.clone(), client.clone()),
            url_previews: UrlPreviews::start(ctx.clone(), client.clone()),
            room_settings: RoomSettings::start(ctx.clone(), client.clone()),
            knocks: Knocks::start(ctx.clone(), client.clone()),
            maps: Maps::start(ctx.clone(), client.clone()),
            live_locations: LiveLocations::start(ctx.clone(), client.clone()),
            stickers: Stickers::start(ctx.clone(), client.clone()),
        }
    }
}

impl Session {
    /// Ends the session and hands back its client: hangs up a call, stops syncing and lets
    /// every task of the session wind down, so nothing uses the client or its stores after.
    async fn end(self) -> Client {
        let Self { ctx, client, sync, rooms, open, crypto, settings, spaces, calls, playback, saves, features, _watchers } = self;
        // Dropping the parts aborts their watchers; a call sees its controls close and hangs up.
        drop((rooms, open, crypto, settings, spaces, calls, playback, saves, features, _watchers));
        sync.stop().await;
        ctx.tasks.end().await;
        client
    }
}

enum Phase {
    LoggedOut,
    /// A login, registration or restore task is running.
    Pending {
        attempt: u64,
        /// Passes the user's answers to a registration.
        stages: Option<mpsc::UnboundedSender<auth::StageReply>>,
        _login: Task,
    },
    Active(Box<Session>),
}

impl Phase {
    fn is_pending(&self, id: u64) -> bool {
        matches!(self, Self::Pending { attempt, .. } if *attempt == id)
    }

    /// Runs a login, replacing one still pending; does nothing during a session.
    fn log_in<F>(&mut self, ctx: &Arc<Ctx>, login: impl FnOnce(auth::Attempt) -> F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        if !matches!(self, Self::Active(_)) {
            let attempt = auth::Attempt::new(ctx);
            *self = Self::Pending { attempt: attempt.id, stages: None, _login: ctx.tasks().task(login(attempt)) };
        }
    }
}

pub(crate) async fn run(config: Config, sink: Sink, mut inbox: mpsc::UnboundedReceiver<Command>) {
    let (internal, mut internal_rx) = mpsc::unbounded_channel();
    let paths = Arc::new(Paths { data: config.data_dir.clone(), cache: config.cache_dir.clone() });
    let ctx = Arc::new(Ctx {
        sink,
        config: Arc::new(config),
        paths,
        internal,
        tasks: Tasks::default(),
        drafts: Default::default(),
        privacy: Arc::new(PrivacyState::new()),
        language: watch::Sender::default(),
    });
    let mut phase = Phase::LoggedOut;
    let mut lookups = auth::Lookups::default();
    loop {
        tokio::select! {
            command = inbox.recv() => match command {
                Some(command) => handle(&ctx, &mut phase, &mut lookups, command).await,
                None => break,
            },
            Some(message) = internal_rx.recv() => match message {
                Internal::Auth { attempt, event } => {
                    if phase.is_pending(attempt) || lookups.is_pending(attempt) {
                        ctx.emit(event);
                    }
                }
                Internal::SessionReady { attempt, client, store } => {
                    if !phase.is_pending(attempt) {
                        auth::discard(&ctx, client, store);
                        continue;
                    }
                    let Some(client) = auth::accept(&ctx, client, store).await else {
                        phase = Phase::LoggedOut;
                        continue;
                    };
                    lookups.cancel();
                    phase = match start_session(&ctx, client).await {
                        Ok(session) => Phase::Active(Box::new(session)),
                        Err(err) => {
                            ctx.emit(Event::LoggedOut { reason: Some(tr!("Couldn't start syncing: {reason}", reason = err)) });
                            Phase::LoggedOut
                        }
                    };
                }
                Internal::SessionRevoked(reason) => {
                    if let Phase::Active(session) = std::mem::replace(&mut phase, Phase::LoggedOut) {
                        session.end().await;
                        auth::forget(&ctx).await;
                    }
                    ctx.emit(Event::LoggedOut { reason: Some(reason) });
                }
                Internal::SpaceRooms(rooms) => {
                    if let Phase::Active(session) = &mut phase {
                        session.rooms.set_space(rooms);
                    }
                }
                Internal::Timeline { generation, report } => {
                    if let Phase::Active(session) = &mut phase
                        && let Some(open) = &mut session.open
                    {
                        open.report(generation, report).await;
                    }
                }
            },
        }
    }
    if let Phase::Active(session) = phase {
        session.end().await;
    }
}

async fn handle(ctx: &Arc<Ctx>, phase: &mut Phase, lookups: &mut auth::Lookups, command: Command) {
    match command {
        Command::Restore => {
            if !matches!(phase, Phase::Active(_)) {
                ctx.emit(Event::Restoring);
                phase.log_in(ctx, auth::restore);
            }
        }
        Command::ResolveServer(server) => lookups.resolve_server(ctx, server),
        Command::LoginPassword { server, user, password } => {
            phase.log_in(ctx, |attempt| auth::login_password(attempt, server, user, password));
        }
        Command::LoginOAuth { server } => phase.log_in(ctx, |attempt| auth::login_oauth(attempt, server, false)),
        Command::Auth(request) => match request {
            AuthRequest::Sso { server, provider } => {
                phase.log_in(ctx, |attempt| auth::login_sso(attempt, server, provider));
            }
            AuthRequest::RegisterOAuth { server } => {
                phase.log_in(ctx, |attempt| auth::login_oauth(attempt, server.to_string(), true));
            }
            AuthRequest::Register(account) => {
                let (replies, inbox) = mpsc::unbounded_channel();
                phase.log_in(ctx, |attempt| auth::register(attempt, account, inbox));
                if let Phase::Pending { stages, .. } = phase {
                    *stages = Some(replies);
                }
            }
            AuthRequest::Stage(reply) => {
                if let Phase::Pending { stages: Some(stages), .. } = phase {
                    stages.send(reply).ok();
                }
            }
            request => lookups.handle(ctx, request),
        },
        Command::CancelLogin => {
            if matches!(phase, Phase::Pending { .. }) {
                *phase = Phase::LoggedOut;
            }
            lookups.cancel();
            ctx.emit(Event::Auth(AuthUpdate::Cancelled));
        }
        Command::Logout => {
            if let Phase::Active(session) = std::mem::replace(phase, Phase::LoggedOut) {
                let client = session.end().await;
                live_location::stop_all(&client).await;
                auth::logout(ctx, &client).await;
                ctx.emit(Event::LoggedOut { reason: None });
            }
        }
        Command::SetPrivacy(privacy) => {
            ctx.set_privacy(privacy);
            if let Phase::Active(session) = phase
                && let Some(open) = &mut session.open
            {
                open.privacy_changed();
            }
        }
        Command::LanguageChanged => {
            // What watches its text's source follows this by itself, such as timelines.
            ctx.language_changed();
            if let Phase::Active(session) = phase {
                session.rooms.language_changed();
                session.features.search.language_changed();
                session.features.maps.language_changed();
                session.features.live_locations.language_changed();
            }
        }
        command => {
            let Phase::Active(session) = phase else {
                warn!("dropping {command:?}: no active session");
                return;
            };
            let ctx = session.ctx.clone();
            session_command(&ctx, session, command).await;
        }
    }
}

async fn session_command(ctx: &Arc<Ctx>, session: &mut Session, command: Command) {
    match command {
        Command::SaveRecentEmoji(emoji) => {
            let saved = serde_json::to_vec(&emoji).expect("emoji are strings");
            if let Err(err) = session.client.state_store().set_custom_value_no_read(RECENT_EMOJI, saved).await {
                warn!("couldn't save recent emoji: {err}");
            }
        }
        Command::SetRoomFilter(filter) => session.rooms.set_filter(filter),
        Command::SetRoomSearch(query) => session.rooms.set_search(query),
        Command::LoadMoreRooms => session.rooms.load_more(),
        Command::SearchAllRooms(query) => {
            let (ctx, client) = (ctx.clone(), session.client.clone());
            ctx.tasks().spawn(async move {
                let rooms = crate::rooms::search_all(&client, &query).await;
                ctx.emit(Event::SwitcherRooms { query, rooms });
            });
        }
        Command::VisibleRooms(ids) => session.rooms.set_visible(&session.sync, ids),
        Command::OpenRoom(id) => open_room(ctx, session, id).await,
        Command::JumpTo { room, event } => {
            if session.open.as_ref().is_none_or(|open| open.id() != &*room) {
                open_room(ctx, session, room.clone()).await;
            }
            if let Some(open) = &mut session.open {
                open.handle(Command::JumpTo { room, event }).await;
            }
        }
        Command::CloseRoom => {
            session.open = None;
            session.features.stickers.set_room(None);
            session.features.knocks.unwatch();
            session.rooms.set_open(&session.sync, None);
            ctx.emit(Event::Room(None));
        }
        Command::JoinRoom(id) | Command::SetFavourite { room: id, .. }
        | Command::SetMarkedUnread { room: id, .. }
            if session.client.get_room(&room_id(&id)).is_none() =>
        {
            ctx.error(msg!("Unknown room"), Problem::verbatim(&*id));
        }
        Command::JoinRoom(id) => {
            let room = session.client.get_room(&room_id(&id)).expect("checked above");
            let ctx = ctx.clone();
            ctx.tasks().spawn(async move {
                if let Err(err) = room.join().await {
                    ctx.error(msg!("Couldn't join the room"), err);
                }
            });
        }
        Command::SetFavourite { room, favourite } => {
            let room = session.client.get_room(&room_id(&room)).expect("checked above");
            let ctx = ctx.clone();
            ctx.tasks().spawn(async move {
                if let Err(err) = room.set_is_favourite(favourite, None).await {
                    ctx.error(msg!("Couldn't update favourites"), err);
                }
            });
        }
        Command::SetMarkedUnread { room, unread } => {
            let room = session.client.get_room(&room_id(&room)).expect("checked above");
            let ctx = ctx.clone();
            ctx.tasks().spawn(async move {
                if let Err(err) = room.set_unread_flag(unread).await {
                    ctx.error(msg!("Couldn't mark the room"), err);
                }
            });
        }
        Command::Media { media, size } => media::fetch(ctx.clone(), session.client.clone(), media, size),
        Command::SaveMedia { id, media, path } => session.saves.start(ctx.clone(), session.client.clone(), id, media, path),
        Command::CancelSave(id) => session.saves.cancel(id),
        Command::LoadPlayback(media) => {
            session.playback = media.map(|media| media::load_playback(ctx.clone(), session.client.clone(), media));
        }
        Command::EncodeVoice { id, wav } => voice::encode(ctx.clone(), id, wav),
        command @ (Command::Recover(_)
        | Command::EnableRecovery
        | Command::ResetRecoveryKey
        | Command::VerifyThisDevice
        | Command::VerifyUser(_)
        | Command::AcceptVerification
        | Command::ConfirmEmoji
        | Command::RejectEmoji
        | Command::CancelVerification
        | Command::VerifyDevice(_)) => session.crypto.handle(command),
        Command::Settings(request) => session.settings.handle(request),
        Command::Crypto(request) => session.crypto.request(request),
        Command::Space(request) => session.spaces.handle(request),
        Command::Search(request) => session.features.search.handle(request),
        Command::History(request) => session.features.history.handle(request),
        Command::UrlPreview(request) => session.features.url_previews.handle(request),
        Command::RoomSettings(request) => {
            if let Some(room) = request.watched() {
                session.rooms.set_configured(&session.sync, room);
            }
            if let crate::RoomSettingsRequest::Leave { room, .. } = &request {
                session.features.knocks.forget(room);
            }
            session.features.room_settings.handle(request)
        }
        Command::Knock(request) => session.features.knocks.handle(request),
        Command::Map(request) => session.features.maps.handle(request),
        Command::LiveLocation(request) => session.features.live_locations.handle(request),
        Command::Sticker(request) if !matches!(&request, crate::StickerRequest::Send { .. }) => {
            session.features.stickers.handle(request);
        }
        Command::OpenLink(link) => session.settings.open_link(link),
        Command::SelectSpace(space) => session.spaces.select(space.as_deref().map(room_id)).await,
        Command::PaginateSpace => session.spaces.paginate(),
        command @ (Command::JoinCall { .. }
        | Command::LeaveCall
        | Command::DeclineCall { .. }
        | Command::CallMicrophone(_)
        | Command::CallCamera(_)
        | Command::ShareScreen(_)
        | Command::ListScreenSources
        | Command::ListCallDevices
        | Command::SelectCallDevice { .. }) => session.calls.handle(command),
        command => {
            let Some(command) = room_admin::command(ctx, &session.client, command) else { return };
            let Some(command) = directory::command(ctx, &session.client, command) else { return };
            match &mut session.open {
                Some(open) => open.handle(command).await,
                None => warn!("dropping {command:?}: no open room"),
            }
        }
    }
}

async fn open_room(ctx: &Arc<Ctx>, session: &mut Session, id: Arc<str>) {
    session.open = None;
    session.features.stickers.set_room(None);
    match session.client.get_room(&room_id(&id)) {
        Some(room) => {
            session.features.knocks.watch_room(&room);
            session.rooms.set_open(&session.sync, Some(id));
            session.open = Some(OpenRoom::open(ctx.clone(), room.clone()).await);
            session.features.stickers.set_room(Some(room));
        }
        None => {
            session.features.knocks.unwatch();
            session.rooms.set_open(&session.sync, None);
            ctx.emit(Event::RoomOpenFailed(id));
            ctx.error(msg!("Couldn't open room"), problem!(tr!("unknown room")));
        }
    }
}

pub(crate) fn room_id(id: &str) -> OwnedRoomId {
    RoomId::parse(id).expect("room ids come from the engine")
}

impl Account {
    pub(crate) fn identity(client: &Client) -> Self {
        Self {
            user_id: client.user_id().map_or_else(|| Arc::from(""), |u| Arc::from(u.as_str())),
            device_id: client.device_id().map_or_else(|| Arc::from(""), |d| Arc::from(d.as_str())),
            display_name: None,
            avatar: None,
        }
    }
}

async fn start_session(ctx: &Arc<Ctx>, client: Client) -> Result<Session, sync_service::Error> {
    let ctx = &ctx.for_session();
    let account = Account::identity(&client);
    let recent_emoji = match client.state_store().get_custom_value(RECENT_EMOJI).await {
        Ok(saved) => saved.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default(),
        Err(err) => {
            warn!("couldn't read recent emoji: {err}");
            Vec::new()
        }
    };
    ctx.emit(Event::LoggedIn { account: account.clone(), recent_emoji });

    let sync = Arc::new(SyncService::builder(client.clone()).with_offline_mode().build().await?);
    let rooms = RoomList::start(ctx.clone(), sync.room_list_service());
    // Registers the notification handler, so it must run before the first sync response.
    crate::notifications::register_handler(ctx, &client, sync.room_list_service().state()).await;
    let settings = Settings::start(ctx.clone(), client.clone()).await;
    // Registers the ring handler, so it too must run before the first sync response.
    let calls = Calls::start(ctx.clone(), client.clone());
    // Follows sync to index what it skips, so it must see the first response as well.
    let search = Search::start(ctx.clone(), client.clone());
    sync.start().await;

    let watchers = vec![
        watch_sync(ctx.clone(), sync.clone()),
        auth::watch_session(ctx.clone(), client.clone()),
        ctx.tasks().task(load_profile(ctx.clone(), client.clone(), account)),
    ];
    let crypto = Crypto::start(ctx.clone(), client.clone());
    let spaces = Spaces::start(ctx.clone(), client.clone()).await;
    let features = Features::start(ctx, &client, search);
    client.send_queue().enable_upload_progress(true);
    ctx.tasks().spawn(crate::drafts::announce(ctx.clone(), client.clone()));
    Ok(Session { ctx: ctx.clone(), client, sync, rooms, open: None, crypto, settings, spaces, calls, playback: None, saves: Default::default(), features, _watchers: watchers })
}

fn watch_sync(ctx: Arc<Ctx>, sync: Arc<SyncService>) -> Task {
    ctx.tasks().task(async move {
        let mut states = sync.state();
        // The service was started before this subscription; report where it already is.
        states.reset();
        while let Some(state) = states.next().await {
            let status = match state {
                sync_service::State::Idle => SyncStatus::Connecting,
                sync_service::State::Running => SyncStatus::Running,
                sync_service::State::Offline => SyncStatus::Offline,
                sync_service::State::Terminated => SyncStatus::Offline,
                sync_service::State::Error(err) => {
                    error!("sync stopped: {err:?}");
                    // The supervisor stops on errors; restart it so a transient failure heals.
                    sync.start().await;
                    SyncStatus::Error
                }
            };
            ctx.emit(Event::Sync(status));
        }
    })
}

pub(crate) async fn load_profile(ctx: Arc<Ctx>, client: Client, mut account: Account) {
    match client.account().fetch_user_profile().await {
        Ok(profile) => {
            account.display_name = profile.get_static::<DisplayName>().ok().flatten().map(Arc::from);
            account.avatar = profile
                .get_static::<AvatarUrl>()
                .ok()
                .flatten()
                .map(|uri| crate::vm::MediaRef::plain(&uri));
            ctx.emit(Event::Profile(account));
        }
        Err(err) => warn!("couldn't load own profile: {err}"),
    }
}

/// A context with no session behind it, for unit tests of the self-contained features.
#[cfg(test)]
pub(crate) fn test_ctx(sink: Sink) -> Arc<Ctx> {
    struct NoSecrets;
    impl crate::SecretStore for NoSecrets {
        fn read(&self, _account: &str) -> Result<Option<crate::Zeroizing<Vec<u8>>>, String> {
            Ok(None)
        }
        fn write(&self, _account: &str, _secret: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn delete(&self, _account: &str) -> Result<(), String> {
            Ok(())
        }
    }
    struct NoProbe;
    impl crate::MediaProbe for NoProbe {
        fn probe(&self, _: &std::path::Path, _: bool, _: (u32, u32)) -> Result<crate::MediaFacts, String> {
            Err("no decoder".into())
        }
    }
    let (internal, _rx) = mpsc::unbounded_channel();
    let dir = std::env::temp_dir();
    let paths = Arc::new(Paths { data: dir.clone(), cache: dir.clone() });
    Arc::new(Ctx {
        sink,
        config: Arc::new(Config {
            data_dir: dir.clone(),
            cache_dir: dir,
            device_name: "Ferrune test".into(),
            client_name: "Ferrune test".into(),
            client_uri: "https://ferrune.invalid".into(),
            secrets: Arc::new(NoSecrets),
            probe: Arc::new(NoProbe),
        }),
        paths,
        internal,
        tasks: Tasks::default(),
        drafts: Default::default(),
        privacy: Arc::new(PrivacyState::new()),
        language: watch::Sender::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ending_cancels_session_work_but_lets_a_hang_up_finish() {
        let tasks = Tasks::default();
        tasks.spawn(std::future::pending());
        let _watcher = tasks.task(std::future::pending());
        let (hung_up, hang_up) = oneshot::channel();
        tasks.spawn_to_end(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            hung_up.send(()).ok();
        });
        tokio::time::timeout(Duration::from_secs(1), tasks.end()).await.expect("cancelled work stops at once");
        assert!(hang_up.await.is_ok(), "the hang-up ran to completion");
        assert!(tasks.tracker.is_empty(), "nothing outlives the session");
    }
}

#[cfg(test)]
pub(crate) async fn test_room(state: Vec<serde_json::Value>) -> (wiremock::MockServer, matrix_sdk::Room) {
    use matrix_sdk::{config::SyncSettings, ruma::room_id};
    use serde_json::json;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

    let server = MockServer::start().await;
    let id = room_id!("!room:x");
    let room = json!({"state": {"events": state}, "timeline": {"limited": false, "events": []}});
    for (at, answer) in [
        ("versions", json!({"versions": ["v1.11"]})),
        ("v3/login", json!({"user_id": "@ann:x", "access_token": "token", "device_id": "DEVICE"})),
        ("v3/sync", json!({"next_batch": "s", "rooms": {"join": {(id.as_str()): room}}})),
    ] {
        Mock::given(path(format!("/_matrix/client/{at}"))).respond_with(ResponseTemplate::new(200).set_body_json(answer)).mount(&server).await;
    }
    crate::init_tls();
    let client = Client::builder().homeserver_url(server.uri()).build().await.unwrap();
    client.matrix_auth().login_username("ann", "password").await.unwrap();
    client.sync_once(SyncSettings::default()).await.unwrap();
    (server, client.get_room(id).unwrap())
}
