//! Logging in, restoring and logging out.
//!
//! Each account gets its own store folder (random name) whose SQLite stores are encrypted with
//! a random passphrase. The passphrase and the session tokens live only in the OS credential
//! store; the data folder holds just the user ID and the store folder name.
//!
//! Everything here before a session exists runs as an [`Attempt`]. The engine drops what an
//! attempt reports once it was cancelled or replaced, so the login screen never hears from work
//! it gave up on.

mod lookup;
mod register;

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use matrix_sdk::{
    Client, SessionChange, ThreadingSupport,
    authentication::oauth::{
        ClientRegistrationData,
        registration::{ApplicationType, ClientMetadata, Localized, OAuthGrantType},
    },
    encryption::{BackupDownloadStrategy, EncryptionSettings},
    ruma::{
        OwnedClientSecret, OwnedSessionId,
        api::{
            client::{discovery::get_authorization_server_metadata::v1::Prompt, uiaa::AuthData},
            error::{Error as ApiError, ErrorBody, ErrorKind, StandardErrorBody},
        },
        serde::Raw,
    },
    utils::local_server::{LocalServerBuilder, LocalServerResponse},
};
use tracing::{info, warn};
use url::Url;

use crate::{
    Event, Zeroizing,
    engine::{Ctx, Internal, Task},
    search,
    secrets::{AccountIndex, StoredAuth, StoredSession, random_hex},
};

pub(crate) use lookup::Lookups;
pub use lookup::{Brand, EmailNeed, IdentityProvider, PROVIDER_ICON, ResetTicket, UsernameCheck};
pub(crate) use register::register;
pub use register::{BrowserTask, NewAccount, Policy, RegisterField, RegisterFailure, Stage, StageReply};

/// What the login screen asks for besides signing in with a password or OAuth. `server` is
/// always [`ServerInfo::server`](crate::ServerInfo::server).
#[derive(Debug)]
pub enum AuthRequest {
    /// Sign in through the browser with the server's single sign-on, at one of its
    /// [`ServerInfo::sso`](crate::ServerInfo::sso) providers if it names any.
    Sso { server: Arc<str>, provider: Option<Arc<str>> },
    /// Create an account in the browser, on a server with OAuth.
    RegisterOAuth { server: Arc<str> },
    /// Ask whether new accounts are allowed; answered with [`AuthUpdate::Registration`].
    LoadRegistration { server: Arc<str> },
    /// Ask whether a username is free, once no newer check follows for a moment; answered with
    /// [`AuthUpdate::Username`].
    CheckUsername { server: Arc<str>, username: String },
    /// Create an account and sign in to it. Each step the server asks for arrives as
    /// [`AuthUpdate::Stage`]; ends with [`Event::LoggedIn`] or [`AuthUpdate::RegisterFailed`].
    Register(NewAccount),
    /// Answer the registration's current [`Stage`].
    Stage(StageReply),
    /// Email a password reset link; answered with [`AuthUpdate::ResetEmail`]. `resend` is the
    /// ticket of the email that didn't arrive.
    RequestPasswordReset { server: Arc<str>, email: String, resend: Option<ResetTicket> },
    /// Set a new password after the emailed link was opened; answered with
    /// [`AuthUpdate::PasswordReset`].
    ResetPassword { ticket: ResetTicket, password: Zeroizing<String>, sign_out_devices: bool },
    /// Find the page where an OAuth server's users recover their account; answered with
    /// [`AuthUpdate::RecoveryPage`].
    RecoveryPage { server: Arc<str> },
}

/// What the engine answers.
#[derive(Clone, Debug)]
pub enum AuthUpdate {
    /// [`Command::CancelLogin`](crate::Command::CancelLogin) took effect: nothing requested
    /// before it is reported after this.
    Cancelled,
    /// Whether the server allows new accounts and wants their email address, or why not.
    Registration(Result<EmailNeed, String>),
    Username { username: String, check: UsernameCheck },
    /// The registration waits for this stage's [`StageReply`]. `error` says why the previous
    /// reply to it wasn't enough.
    Stage { stage: Stage, error: Option<String> },
    /// The registration ended without an account; it can be started again.
    RegisterFailed(RegisterFailure),
    ResetEmail(Result<ResetTicket, String>),
    PasswordReset(Result<(), String>),
    RecoveryPage(Result<String, String>),
}

/// One piece of work for the login screen.
pub(crate) struct Attempt {
    ctx: Arc<Ctx>,
    pub id: u64,
}

impl Attempt {
    pub fn new(ctx: &Arc<Ctx>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self { ctx: ctx.clone(), id: NEXT.fetch_add(1, Ordering::Relaxed) }
    }

    /// Reports `event`, unless the attempt was cancelled or replaced meanwhile.
    fn emit(&self, event: Event) {
        self.ctx.internal(Internal::Auth { attempt: self.id, event });
    }

    /// Ends a login: hands the session to the engine, or reports why there is none.
    fn finish(&self, result: Result<(Client, NewStore)>) {
        match result {
            Ok((client, store)) => self.ready(client, Some(store)),
            Err(err) => {
                warn!("login failed: {err}");
                self.emit(Event::LoginFailed(err.0));
            }
        }
    }

    fn ready(&self, client: Client, store: Option<NewStore>) {
        self.ctx.internal(Internal::SessionReady { attempt: self.id, client, store });
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct AuthError(String);

impl AuthError {
    fn new(err: impl std::fmt::Display) -> Self {
        Self(err.to_string())
    }
}

type Result<T, E = AuthError> = std::result::Result<T, E>;

/// Why a request failed: in the server's words when it gave any (`api`), else `err`.
fn reason(err: &impl std::fmt::Display, api: Option<&ApiError>) -> String {
    match api.map(|api| &api.body) {
        Some(ErrorBody::Standard(body)) if matches!(body.kind, ErrorKind::LimitExceeded(_)) => {
            "The server is getting too many requests. Wait a moment, then try again.".into()
        }
        Some(ErrorBody::Standard(body)) => server_message(body),
        _ => err.to_string(),
    }
}

/// The server's error message, without the error code some servers repeat in front of it.
fn server_message(body: &StandardErrorBody) -> String {
    let message = body.message.trim();
    message
        .strip_prefix(body.kind.errcode().as_str())
        .and_then(|rest| rest.strip_prefix(':'))
        .map_or(message, str::trim_start)
        .to_owned()
}

/// An email address the server verifies by sending it a link.
#[derive(Clone)]
struct EmailProof {
    secret: OwnedClientSecret,
    sid: OwnedSessionId,
    /// How often the email was sent.
    sent: u32,
}

impl EmailProof {
    /// Interactive auth proving the link was opened.
    fn auth_data(&self, session: Option<String>) -> AuthData {
        let creds = serde_json::json!({ "sid": self.sid, "client_secret": self.secret });
        let data = [("threepid_creds".to_owned(), creds)].into_iter().collect();
        AuthData::new("m.login.email.identity", session, data).expect("complete email credentials")
    }
}

/// A store folder created for a login, removed again unless the login completes.
pub(crate) struct NewStore {
    name: String,
    passphrase: Zeroizing<String>,
    dirs: Option<(PathBuf, PathBuf)>,
}

impl NewStore {
    fn create(ctx: &Ctx) -> Self {
        let name = random_hex()[..24].to_owned();
        let dirs = ctx.paths.store(&name);
        Self { name, passphrase: Zeroizing::new(random_hex()), dirs: Some(dirs) }
    }

    /// Saves the session of `client`, which uses this store, for the next start.
    async fn keep(&mut self, ctx: &Ctx, client: &Client) -> Result<()> {
        persist(ctx, client, self.name.clone(), &self.passphrase).await?;
        self.dirs = None;
        Ok(())
    }
}

impl Drop for NewStore {
    fn drop(&mut self) {
        if let Some((data, cache)) = self.dirs.take() {
            tokio::spawn(async move {
                let _ = tokio::join!(tokio::fs::remove_dir_all(data), tokio::fs::remove_dir_all(cache));
            });
        }
    }
}

async fn build_client(ctx: &Ctx, server: &str, store: &str, passphrase: &str) -> Result<Client> {
    let (data, cache) = ctx.paths.store(store);
    Client::builder()
        .server_name_or_homeserver_url(server)
        .search_index_store(search::index_store(&data, passphrase))
        .sqlite_store_with_cache_path(data, cache, Some(passphrase))
        .handle_refresh_tokens()
        .with_encryption_settings(EncryptionSettings {
            auto_enable_cross_signing: true,
            backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
            auto_enable_backups: true,
        })
        .with_enable_share_history_on_invite(true)
        .with_threading_support(ThreadingSupport::Enabled { with_subscriptions: false })
        .build()
        .await
        .map_err(AuthError::new)
}

pub(crate) async fn login_password(
    attempt: Attempt,
    server: String,
    user: String,
    password: Zeroizing<String>,
) {
    let ctx = &attempt.ctx;
    let result = async {
        let store = NewStore::create(ctx);
        let client = build_client(ctx, &server, &store.name, &store.passphrase).await?;
        client
            .matrix_auth()
            .login_username(user.trim(), &password)
            .initial_device_display_name(&ctx.config.device_name)
            .await
            .map_err(AuthError::new)?;
        Ok((client, store))
    }
    .await;
    attempt.finish(result);
}

/// Where the browser lands after an OAuth or SSO login.
fn redirect_server() -> LocalServerBuilder {
    LocalServerBuilder::new().response(LocalServerResponse::Html(include_str!("oauth_done.html").to_owned()))
}

/// Signs in through the browser with OAuth; `create` opens the page for a new account.
pub(crate) async fn login_oauth(attempt: Attempt, server: String, create: bool) {
    let ctx = &attempt.ctx;
    let result = async {
        let store = NewStore::create(ctx);
        let client = build_client(ctx, &server, &store.name, &store.passphrase).await?;
        let oauth = client.oauth();
        if create && !oauth.server_metadata().await.map_err(AuthError::new)?.prompt_values_supported.contains(&Prompt::Create) {
            return Err(AuthError::new("This server doesn't let apps create accounts. Create one on its website, then sign in here."));
        }
        let (redirect_uri, redirect) = redirect_server().spawn().await.map_err(AuthError::new)?;
        let mut login = oauth.login(redirect_uri.clone(), None, Some(registration(ctx, redirect_uri)?), None);
        if create {
            login = login.prompt(vec![Prompt::Create]);
        }
        let auth = login.build().await.map_err(AuthError::new)?;
        attempt.emit(Event::OpenUrl(auth.url.to_string()));
        let query = redirect.await.ok_or_else(|| AuthError::new("the browser login didn't finish"))?;
        oauth.finish_login(query.into()).await.map_err(AuthError::new)?;
        Ok((client, store))
    }
    .await;
    attempt.finish(result);
}

/// Signs in through the browser with the homeserver's own single sign-on.
pub(crate) async fn login_sso(attempt: Attempt, server: Arc<str>, provider: Option<Arc<str>>) {
    let ctx = &attempt.ctx;
    let result = async {
        let store = NewStore::create(ctx);
        let client = build_client(ctx, &server, &store.name, &store.passphrase).await?;
        let open = |url| {
            attempt.emit(Event::OpenUrl(url));
            std::future::ready(Ok(()))
        };
        let mut login = client
            .matrix_auth()
            .login_sso(open)
            .server_builder(redirect_server())
            .initial_device_display_name(&ctx.config.device_name);
        if let Some(provider) = &provider {
            login = login.identity_provider_id(provider);
        }
        login.send().await.map_err(|err| AuthError(reason(&err, err.as_client_api_error())))?;
        Ok((client, store))
    }
    .await;
    attempt.finish(result);
}

fn registration(ctx: &Ctx, redirect_uri: Url) -> Result<ClientRegistrationData> {
    let client_uri = Url::parse(&ctx.config.client_uri).map_err(AuthError::new)?;
    let metadata = ClientMetadata {
        client_name: Some(Localized::new(ctx.config.client_name.clone(), [])),
        ..ClientMetadata::new(
            ApplicationType::Native,
            vec![OAuthGrantType::AuthorizationCode { redirect_uris: vec![redirect_uri] }],
            Localized::new(client_uri, []),
        )
    };
    Ok(ClientRegistrationData::new(Raw::new(&metadata).map_err(AuthError::new)?))
}

/// Saves the session a login made (`store`) so it can be started. Reports a failure and returns
/// `None`.
pub(crate) async fn accept(ctx: &Arc<Ctx>, client: Client, store: Option<NewStore>) -> Option<Client> {
    let Some(mut store) = store else { return Some(client) };
    match store.keep(ctx, &client).await {
        Ok(()) => Some(client),
        Err(err) => {
            warn!("couldn't save the session: {err}");
            ctx.emit(Event::LoginFailed(err.0));
            discard(ctx, client, Some(store));
            None
        }
    }
}

/// Drops a login nobody waits for any more, signing it out if it made a new session (`store`).
pub(crate) fn discard(ctx: &Arc<Ctx>, client: Client, store: Option<NewStore>) {
    let Some(store) = store else { return };
    ctx.tasks().spawn(async move {
        if let Err(err) = client.logout().await {
            warn!("couldn't sign out of an abandoned login: {err}");
        }
        // The client uses the store's files.
        drop(client);
        drop(store);
    });
}

pub(crate) async fn restore(attempt: Attempt) {
    match try_restore(&attempt.ctx).await {
        Ok(Some(client)) => attempt.ready(client, None),
        Ok(None) => attempt.emit(Event::LoggedOut { reason: None }),
        Err(err) => {
            warn!("couldn't restore the session: {err}");
            attempt.emit(Event::RestoreFailed(err.0));
        }
    }
}

async fn try_restore(ctx: &Ctx) -> Result<Option<Client>> {
    let index = match tokio::fs::read(ctx.paths.index()).await {
        Ok(bytes) => serde_json::from_slice::<AccountIndex>(&bytes).map_err(AuthError::new)?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(AuthError::new(err)),
    };
    // A keyring daemon that just crashed is back within moments (systemd restarts it).
    let mut attempt = 1;
    let stored = loop {
        match read_secret(ctx, &index.user_id).await {
            Err(err) if attempt < 3 => {
                warn!("reading the keyring failed (attempt {attempt}): {err}");
                attempt += 1;
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            result => break result?,
        }
    };
    let Some(stored) = stored else {
        info!("no saved credentials for {}", index.user_id);
        return Ok(None);
    };
    let client = build_client(ctx, stored.homeserver.as_str(), &index.store, &stored.passphrase).await?;
    client.restore_session(stored.auth.into_session()).await.map_err(AuthError::new)?;
    Ok(Some(client))
}

async fn read_secret(ctx: &Ctx, account: &str) -> Result<Option<StoredSession>> {
    let secrets = ctx.config.secrets.clone();
    let account = account.to_owned();
    let secret = tokio::task::spawn_blocking(move || secrets.read(&account))
        .await
        .map_err(AuthError::new)?
        .map_err(AuthError::new)?;
    secret.map(|bytes| serde_json::from_slice(&bytes).map_err(AuthError::new)).transpose()
}

async fn write_secret(ctx: &Ctx, account: String, stored: &StoredSession) -> Result<()> {
    let bytes = Zeroizing::new(serde_json::to_vec(stored).map_err(AuthError::new)?);
    let secrets = ctx.config.secrets.clone();
    tokio::task::spawn_blocking(move || secrets.write(&account, &bytes))
        .await
        .map_err(AuthError::new)?
        .map_err(AuthError::new)
}

async fn persist(ctx: &Ctx, client: &Client, store: String, passphrase: &str) -> Result<()> {
    let user_id = client.user_id().ok_or_else(|| AuthError::new("logged in without a user ID"))?.to_string();
    let auth = client.session().and_then(StoredAuth::from_session).ok_or_else(|| AuthError::new("no session"))?;
    let stored =
        StoredSession { homeserver: client.homeserver(), auth, passphrase: Zeroizing::new(passphrase.to_owned()) };
    write_secret(ctx, user_id.clone(), &stored).await?;
    let index = serde_json::to_vec(&AccountIndex { user_id, store }).map_err(AuthError::new)?;
    tokio::fs::create_dir_all(&ctx.paths.data).await.map_err(AuthError::new)?;
    tokio::fs::write(ctx.paths.index(), index).await.map_err(AuthError::new)
}

/// Keeps the saved tokens current across refreshes and reports revoked sessions.
pub(crate) fn watch_session(ctx: Arc<Ctx>, client: Client) -> Task {
    ctx.tasks().task(async move {
        let mut changes = client.subscribe_to_session_changes();
        loop {
            // A burst of rejected requests can overflow the channel: skip what was lost and
            // read on rather than stop watching.
            let change = match changes.recv().await {
                Ok(change) => change,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            match change {
                SessionChange::TokensRefreshed => {
                    if let Err(err) = save_refreshed(&ctx, &client).await {
                        warn!("couldn't save refreshed tokens: {err}");
                    }
                }
                SessionChange::UnknownToken(_) => {
                    ctx.internal(Internal::SessionRevoked("Your session was signed out by the server.".into()));
                    break;
                }
            }
        }
    })
}

async fn save_refreshed(ctx: &Ctx, client: &Client) -> Result<()> {
    let user_id = client.user_id().ok_or_else(|| AuthError::new("no user"))?.to_string();
    let Some(mut stored) = read_secret(ctx, &user_id).await? else { return Ok(()) };
    stored.auth = client.session().and_then(StoredAuth::from_session).ok_or_else(|| AuthError::new("no session"))?;
    write_secret(ctx, user_id, &stored).await
}

pub(crate) async fn logout(ctx: &Ctx, client: &Client) {
    if let Err(err) = client.logout().await {
        warn!("server logout failed, forgetting the session anyway: {err}");
    }
    forget(ctx).await;
}

/// Deletes the saved session: credentials, index, both store folders and the map tiles.
pub(crate) async fn forget(ctx: &Ctx) {
    let Ok(bytes) = tokio::fs::read(ctx.paths.index()).await else { return };
    let Ok(index) = serde_json::from_slice::<AccountIndex>(&bytes) else { return };
    let secrets = ctx.config.secrets.clone();
    let account = index.user_id.clone();
    if let Ok(Err(err)) = tokio::task::spawn_blocking(move || secrets.delete(&account)).await {
        warn!("couldn't delete saved credentials: {err}");
    }
    let (data, cache) = ctx.paths.store(&index.store);
    let _ = tokio::join!(
        tokio::fs::remove_file(ctx.paths.index()),
        tokio::fs::remove_dir_all(data),
        tokio::fs::remove_dir_all(cache),
        tokio::fs::remove_dir_all(ctx.paths.tiles()),
    );
}
