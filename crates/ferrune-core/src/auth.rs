//! Logging in, restoring and logging out.
//!
//! Each account gets its own store folder (random name) whose SQLite stores are encrypted with
//! a random passphrase. The passphrase and the session tokens live only in the OS credential
//! store; the data folder holds just the user ID and the store folder name.

use std::{path::PathBuf, sync::Arc};

use matrix_sdk::{
    Client, SessionChange, ThreadingSupport,
    authentication::oauth::{
        ClientRegistrationData,
        registration::{ApplicationType, ClientMetadata, Localized, OAuthGrantType},
    },
    encryption::{BackupDownloadStrategy, EncryptionSettings},
    ruma::{api::client::session::get_login_types::v3::LoginType, serde::Raw},
    utils::local_server::{LocalServerBuilder, LocalServerResponse},
};
use tracing::{info, warn};
use url::Url;

use crate::{
    Event, ServerInfo,
    engine::{Ctx, Internal, Task},
    search,
    secrets::{AccountIndex, StoredAuth, StoredSession, random_hex},
};

/// What the login screen asks for besides signing in.
#[derive(Debug)]
pub enum AuthRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum AuthUpdate {}

/// Runs a login screen request; dropped when the user cancels.
pub(crate) async fn handle(_ctx: Arc<Ctx>, request: AuthRequest) {
    match request {}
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

pub(crate) async fn resolve_server(server: &str) -> Result<ServerInfo, String> {
    let client = Client::builder()
        .server_name_or_homeserver_url(server.trim())
        .build()
        .await
        .map_err(|err| format!("Couldn't reach {server}: {err}"))?;
    let (matrix_auth, oauth) = (client.matrix_auth(), client.oauth());
    let (login_types, oauth) = tokio::join!(matrix_auth.get_login_types(), oauth.server_metadata());
    let password = login_types
        .map(|response| response.flows.iter().any(|flow| matches!(flow, LoginType::Password(_))))
        .unwrap_or(false);
    let oauth = oauth.is_ok();
    if !password && !oauth {
        return Err(format!("{server} doesn't offer a login this app supports"));
    }
    Ok(ServerInfo { server: Arc::from(client.homeserver().as_str()), password, oauth })
}

/// A store folder created for a login, removed again unless the login completes.
struct NewStore {
    name: String,
    passphrase: zeroize::Zeroizing<String>,
    dirs: Option<(PathBuf, PathBuf)>,
}

impl NewStore {
    fn create(ctx: &Ctx) -> Self {
        let name = random_hex()[..24].to_owned();
        let dirs = ctx.paths.store(&name);
        Self { name, passphrase: zeroize::Zeroizing::new(random_hex()), dirs: Some(dirs) }
    }

    fn keep(mut self) -> (String, zeroize::Zeroizing<String>) {
        self.dirs = None;
        (std::mem::take(&mut self.name), std::mem::take(&mut self.passphrase))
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
    ctx: Arc<Ctx>,
    server: String,
    user: String,
    password: zeroize::Zeroizing<String>,
) {
    let result = async {
        let store = NewStore::create(&ctx);
        let client = build_client(&ctx, &server, &store.name, &store.passphrase).await?;
        client
            .matrix_auth()
            .login_username(user.trim(), &password)
            .initial_device_display_name(&ctx.config.device_name)
            .await
            .map_err(AuthError::new)?;
        let (name, passphrase) = store.keep();
        persist(&ctx, &client, name, &passphrase).await?;
        Ok(client)
    }
    .await;
    finish_login(&ctx, result);
}

pub(crate) async fn login_oauth(ctx: Arc<Ctx>, server: String) {
    let result = async {
        let store = NewStore::create(&ctx);
        let client = build_client(&ctx, &server, &store.name, &store.passphrase).await?;
        let (redirect_uri, redirect) = LocalServerBuilder::new()
            .response(LocalServerResponse::Html(include_str!("oauth_done.html").to_owned()))
            .spawn()
            .await
            .map_err(AuthError::new)?;
        let oauth = client.oauth();
        let auth = oauth
            .login(redirect_uri.clone(), None, Some(registration(&ctx, redirect_uri)?), None)
            .build()
            .await
            .map_err(AuthError::new)?;
        ctx.emit(Event::OpenUrl(auth.url.to_string()));
        let query = redirect.await.ok_or_else(|| AuthError::new("the browser login didn't finish"))?;
        oauth.finish_login(query.into()).await.map_err(AuthError::new)?;
        let (name, passphrase) = store.keep();
        persist(&ctx, &client, name, &passphrase).await?;
        Ok(client)
    }
    .await;
    finish_login(&ctx, result);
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

fn finish_login(ctx: &Ctx, result: Result<Client>) {
    match result {
        Ok(client) => ctx.internal(Internal::SessionReady(client)),
        Err(err) => {
            warn!("login failed: {err}");
            ctx.emit(Event::LoginFailed(err.0));
        }
    }
}

pub(crate) async fn restore(ctx: Arc<Ctx>) {
    match try_restore(&ctx).await {
        Ok(Some(client)) => ctx.internal(Internal::SessionReady(client)),
        Ok(None) => ctx.emit(Event::LoggedOut { reason: None }),
        Err(err) => {
            warn!("couldn't restore the session: {err}");
            ctx.emit(Event::RestoreFailed(err.0));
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
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(stored).map_err(AuthError::new)?);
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
        StoredSession { homeserver: client.homeserver(), auth, passphrase: zeroize::Zeroizing::new(passphrase.to_owned()) };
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

/// Deletes the saved session: credentials, index and both store folders.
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
    );
}
