//! The engine actor: one task owning the session and serializing every command against it.
//!
//! Slow work (logins, network requests, pagination) runs in spawned tasks so the actor keeps
//! answering; results that change the session come back through the internal channel.

use std::sync::Arc;

use matrix_sdk::{
    Client,
    ruma::{
        OwnedRoomId, RoomId,
        profile::{AvatarUrl, DisplayName},
    },
};
use matrix_sdk_ui::sync_service::{self, SyncService};
use tokio::{sync::mpsc, task::JoinHandle};
use tracing::{error, warn};

use crate::{
    Command, Config, Event, Sink, SyncStatus, auth, crypto::Crypto, media, rooms::RoomList, secrets::Paths,
    settings::Settings, timeline::OpenRoom, vm::Account,
    directory, room_admin,
    spaces::{SpaceRooms, Spaces},
    call::Calls,
};

/// Shared, immutable engine context handed to every task.
pub(crate) struct Ctx {
    sink: Sink,
    pub config: Config,
    pub paths: Paths,
    internal: mpsc::UnboundedSender<Internal>,
}

impl Ctx {
    pub fn emit(&self, event: Event) {
        (self.sink)(event);
    }

    pub fn error(&self, context: &str, err: impl std::fmt::Display) {
        warn!("{context}: {err}");
        self.emit(Event::Error(format!("{context}: {err}")));
    }

    pub fn internal(&self, message: Internal) {
        self.internal.send(message).ok();
    }
}

/// Results of spawned work that change what the actor owns.
pub(crate) enum Internal {
    /// A login or restore produced a ready client whose session is persisted.
    SessionReady(Client),
    /// The server revoked the session.
    SessionRevoked(String),
    /// The selected space's rooms changed; `None` lifts the room list's space narrowing.
    SpaceRooms(Option<SpaceRooms>),
}

/// A spawned task aborted when its owner drops it.
pub(crate) struct Task(JoinHandle<()>);

impl Task {
    pub fn spawn(future: impl Future<Output = ()> + Send + 'static) -> Self {
        Self(tokio::spawn(future))
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Session {
    client: Client,
    sync: Arc<SyncService>,
    rooms: RoomList,
    open: Option<OpenRoom>,
    crypto: Crypto,
    settings: Settings,
    spaces: Spaces,
    calls: Calls,
    _watchers: Vec<Task>,
}

enum Phase {
    LoggedOut,
    /// A login or restore task is running.
    Pending { _login: Task },
    Active(Box<Session>),
}

pub(crate) async fn run(config: Config, sink: Sink, mut inbox: mpsc::UnboundedReceiver<Command>) {
    let (internal, mut internal_rx) = mpsc::unbounded_channel();
    let paths = Paths { data: config.data_dir.clone(), cache: config.cache_dir.clone() };
    let ctx = Arc::new(Ctx { sink, config, paths, internal });
    let mut phase = Phase::LoggedOut;
    loop {
        tokio::select! {
            command = inbox.recv() => match command {
                Some(command) => handle(&ctx, &mut phase, command).await,
                None => break,
            },
            Some(message) = internal_rx.recv() => match message {
                Internal::SessionReady(client) => {
                    phase = match start_session(&ctx, client).await {
                        Ok(session) => Phase::Active(Box::new(session)),
                        Err(err) => {
                            ctx.emit(Event::LoggedOut { reason: Some(format!("Couldn't start syncing: {err}")) });
                            Phase::LoggedOut
                        }
                    };
                }
                Internal::SessionRevoked(reason) => {
                    if let Phase::Active(session) = std::mem::replace(&mut phase, Phase::LoggedOut) {
                        session.sync.stop().await;
                        auth::forget(&ctx).await;
                    }
                    ctx.emit(Event::LoggedOut { reason: Some(reason) });
                }
                Internal::SpaceRooms(rooms) => {
                    if let Phase::Active(session) = &mut phase {
                        session.rooms.set_space(rooms);
                    }
                }
            },
        }
    }
    if let Phase::Active(session) = phase {
        session.sync.stop().await;
    }
}

async fn handle(ctx: &Arc<Ctx>, phase: &mut Phase, command: Command) {
    match command {
        Command::Restore => {
            if !matches!(phase, Phase::Active(_)) {
                ctx.emit(Event::Restoring);
                *phase = Phase::Pending { _login: Task::spawn(auth::restore(ctx.clone())) };
            }
        }
        Command::ResolveServer(server) => {
            let ctx = ctx.clone();
            tokio::spawn(async move {
                let result = auth::resolve_server(&server).await;
                ctx.emit(Event::Server(result));
            });
        }
        Command::LoginPassword { server, user, password } => {
            if !matches!(phase, Phase::Active(_)) {
                *phase = Phase::Pending { _login: Task::spawn(auth::login_password(ctx.clone(), server, user, password)) };
            }
        }
        Command::LoginOAuth { server } => {
            if !matches!(phase, Phase::Active(_)) {
                *phase = Phase::Pending { _login: Task::spawn(auth::login_oauth(ctx.clone(), server)) };
            }
        }
        Command::CancelLogin => {
            if matches!(phase, Phase::Pending { .. }) {
                *phase = Phase::LoggedOut;
            }
        }
        Command::Logout => {
            if let Phase::Active(session) = std::mem::replace(phase, Phase::LoggedOut) {
                session.sync.stop().await;
                auth::logout(ctx, &session.client).await;
                ctx.emit(Event::LoggedOut { reason: None });
            }
        }
        command => {
            let Phase::Active(session) = phase else {
                warn!("dropping {command:?}: no active session");
                return;
            };
            session_command(ctx, session, command).await;
        }
    }
}

async fn session_command(ctx: &Arc<Ctx>, session: &mut Session, command: Command) {
    match command {
        Command::SetRoomFilter(filter) => session.rooms.set_filter(filter),
        Command::SetRoomSearch(query) => session.rooms.set_search(query),
        Command::LoadMoreRooms => session.rooms.load_more(),
        Command::VisibleRooms(ids) => session.rooms.set_visible(&session.sync, ids),
        Command::OpenRoom(id) => {
            session.open = None;
            match session.client.get_room(&room_id(&id)) {
                Some(room) => {
                    session.rooms.set_open(&session.sync, Some(id));
                    session.open = Some(OpenRoom::open(ctx.clone(), room).await);
                }
                None => ctx.error("Couldn't open room", "unknown room"),
            }
        }
        Command::CloseRoom => {
            session.open = None;
            session.rooms.set_open(&session.sync, None);
            ctx.emit(Event::Room(None));
        }
        Command::JoinRoom(id) | Command::LeaveRoom(id) | Command::SetFavourite { room: id, .. }
        | Command::SetMarkedUnread { room: id, .. }
            if session.client.get_room(&room_id(&id)).is_none() =>
        {
            ctx.error("Unknown room", id);
        }
        Command::JoinRoom(id) => {
            let room = session.client.get_room(&room_id(&id)).expect("checked above");
            let ctx = ctx.clone();
            tokio::spawn(async move {
                if let Err(err) = room.join().await {
                    ctx.error("Couldn't join the room", err);
                }
            });
        }
        Command::LeaveRoom(id) => {
            let room = session.client.get_room(&room_id(&id)).expect("checked above");
            if session.open.as_ref().is_some_and(|open| open.id() == &*id) {
                session.open = None;
                ctx.emit(Event::Room(None));
            }
            let ctx = ctx.clone();
            tokio::spawn(async move {
                if let Err(err) = room.leave().await {
                    ctx.error("Couldn't leave the room", err);
                }
            });
        }
        Command::SetFavourite { room, favourite } => {
            let room = session.client.get_room(&room_id(&room)).expect("checked above");
            let ctx = ctx.clone();
            tokio::spawn(async move {
                if let Err(err) = room.set_is_favourite(favourite, None).await {
                    ctx.error("Couldn't update favourites", err);
                }
            });
        }
        Command::SetMarkedUnread { room, unread } => {
            let room = session.client.get_room(&room_id(&room)).expect("checked above");
            let ctx = ctx.clone();
            tokio::spawn(async move {
                if let Err(err) = room.set_unread_flag(unread).await {
                    ctx.error("Couldn't mark the room", err);
                }
            });
        }
        Command::Media { media, size } => media::fetch(ctx.clone(), session.client.clone(), media, size),
        Command::SaveMedia { media, path } => media::save(ctx.clone(), session.client.clone(), media, path),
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

pub(crate) fn room_id(id: &str) -> OwnedRoomId {
    RoomId::parse(id).expect("room ids come from the engine")
}

async fn start_session(ctx: &Arc<Ctx>, client: Client) -> Result<Session, sync_service::Error> {
    let account = Account {
        user_id: client.user_id().map(|u| Arc::from(u.as_str())).unwrap_or_else(|| Arc::from("")),
        device_id: client.device_id().map(|d| Arc::from(d.as_str())).unwrap_or_else(|| Arc::from("")),
        display_name: None,
        avatar: None,
    };
    ctx.emit(Event::LoggedIn(account.clone()));

    let sync = Arc::new(SyncService::builder(client.clone()).with_offline_mode().build().await?);
    let rooms = RoomList::start(ctx.clone(), sync.room_list_service());
    // Registers the notification handler, so it must run before the first sync response.
    let settings = Settings::start(ctx.clone(), client.clone()).await;
    // Registers the ring handler, so it too must run before the first sync response.
    let calls = Calls::start(ctx.clone(), client.clone());
    sync.start().await;

    let watchers = vec![
        watch_sync(ctx.clone(), sync.clone()),
        auth::watch_session(ctx.clone(), client.clone()),
        Task::spawn(load_profile(ctx.clone(), client.clone(), account)),
    ];
    let crypto = Crypto::start(ctx.clone(), client.clone());
    let spaces = Spaces::start(ctx.clone(), client.clone()).await;
    Ok(Session { client, sync, rooms, open: None, crypto, settings, spaces, calls, _watchers: watchers })
}

fn watch_sync(ctx: Arc<Ctx>, sync: Arc<SyncService>) -> Task {
    Task::spawn(async move {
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
