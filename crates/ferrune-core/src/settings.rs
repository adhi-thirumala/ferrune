//! Element's settings dialog, engine side: the profile, password and deactivation (with
//! interactive auth), sessions, push rules, ignored users, recovery and room-key files, plus the
//! account page of OAuth servers and resolving Matrix links.

use std::{path::PathBuf, sync::Arc, time::Duration};

use ferrune_l10n::{msg, tr, trn};
use futures_util::StreamExt;
use matrix_sdk::{
    Client,
    authentication::oauth::error::OAuthDiscoveryError,
    notification_settings::NotificationSettings,
    ruma::{
        MatrixToUri, MatrixUri, OwnedDeviceId, OwnedEventId, OwnedRoomId, OwnedRoomOrAliasId, OwnedServerName, RoomAliasId,
        UserId,
        api::client::{
            discovery::get_authorization_server_metadata::v1::{
                AccountManagementActionData, DeviceDeleteData, DeviceViewData,
            },
            uiaa::{AuthData, AuthType, Password, UserIdentifier},
        },
        api::error::ErrorKind,
        matrix_uri::MatrixId,
    },
};
use crate::{
    Event, Zeroizing, devices,
    devices::Device,
    engine::{Ctx, Internal, Task, load_profile},
    notifications::{self, PushChange, PushSettings},
    problem::{Problem, problem},
    vm::Account,
};

/// Requests from the settings dialog.
#[derive(Debug)]
pub enum SettingsRequest {
    /// Fetch everything the dialog shows that isn't pushed continuously.
    Load,
    SetDisplayName(String),
    /// Upload this image file as the avatar.
    SetAvatar(PathBuf),
    RemoveAvatar,
    ChangePassword { old: Zeroizing<String>, new: Zeroizing<String> },
    /// Deactivate the account; `erase` asks the server to forget sent messages.
    Deactivate { password: Option<Zeroizing<String>>, erase: bool },
    RenameDevice { device: Arc<str>, name: String },
    SignOutDevices { devices: Box<[Arc<str>]>, password: Option<Zeroizing<String>> },
    SetPush(PushChange),
    AddKeyword(String),
    RemoveKeyword(Arc<str>),
    Unignore(Arc<str>),
    DisableRecovery,
    /// Write every room key, encrypted with the passphrase, to the file.
    ExportKeys { path: PathBuf, passphrase: Zeroizing<String> },
    ImportKeys { path: PathBuf, passphrase: Zeroizing<String> },
    /// Open the OAuth provider's account page in the browser.
    AccountPage(AccountPage),
}

/// Pages of an OAuth (Matrix Authentication Service) account, for what the provider manages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountPage {
    Profile,
    Sessions,
    Session(Arc<str>),
    SignOut(Arc<str>),
    Deactivate,
}

/// What a finished settings request was, so the dialog can close the matching form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsOp {
    Profile,
    Password,
    Deactivate,
    Rename,
    SignOut,
    Push,
    Ignore,
    Recovery,
    ExportKeys,
    ImportKeys,
}

#[derive(Clone, Debug)]
pub enum SettingsUpdate {
    Account(AccountInfo),
    Devices(Arc<[Device]>),
    Push(PushSettings),
    Ignored(Arc<[Arc<str>]>),
    /// The server wants the account password before it does this; ask and send it again.
    PasswordRequired(SettingsOp),
    Done { op: SettingsOp, result: Result<(), String> },
}

/// Facts about the account and its server for the Account, Security and Help tabs.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountInfo {
    pub homeserver: Arc<str>,
    pub manager: AccountManager,
    /// Here, which takes a homeserver that manages the account itself.
    pub can_change_password: bool,
    pub cross_signing: CrossSigning,
}

/// Who manages the account's password, sessions and deactivation. That's up to the server, not
/// to how this session signed in: one that delegates to an OAuth provider also takes passwords.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountManager {
    /// The homeserver, so the app can do it with interactive auth.
    Homeserver,
    /// An OAuth provider, on its own account page if it has one (`page`). The homeserver has no
    /// endpoints for it then.
    Provider { page: bool },
    /// The server couldn't be asked.
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CrossSigning {
    pub master: bool,
    pub self_signing: bool,
    pub user_signing: bool,
}

impl CrossSigning {
    pub fn complete(self) -> bool {
        self.master && self.self_signing && self.user_signing
    }
}

pub(crate) struct Settings {
    ctx: Arc<Ctx>,
    client: Client,
    push: NotificationSettings,
    _tasks: [Task; 4],
}

impl Settings {
    pub async fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        notifications::register_handler(&ctx, &client).await;
        let push = client.notification_settings().await;
        let tasks = [
            notifications::watch(ctx.clone(), push.clone()),
            watch_ignored(ctx.clone(), client.clone()),
            watch_devices(ctx.clone(), client.clone()),
            notifications::watch_badge(ctx.clone(), client.clone()),
        ];
        Self { ctx, client, push, _tasks: tasks }
    }

    pub fn handle(&self, request: SettingsRequest) {
        let (ctx, client, push) = (self.ctx.clone(), self.client.clone(), self.push.clone());
        ctx.tasks().spawn(async move { run(&ctx, &client, &push, request).await });
    }

    /// Resolves a `matrix:` or matrix.to link and opens the room, at the event the link names
    /// if any, or previews the room when the user isn't in it.
    pub fn open_link(&self, link: String) {
        let (ctx, client) = (self.ctx.clone(), self.client.clone());
        ctx.tasks().spawn(async move {
            match resolve_link(&client, &link).await {
                Ok(LinkTarget::Event(room, event)) => {
                    ctx.emit(Event::NavigateToEvent { room: Arc::from(room.as_str()), event: Arc::from(event.as_str()) });
                }
                Ok(LinkTarget::Known(room)) | Ok(LinkTarget::Dm(room)) => {
                    ctx.emit(Event::Navigate(Arc::from(room.as_str())))
                }
                Ok(LinkTarget::Room(target, via)) => crate::knocks::preview_target(&ctx, &client, target, via).await,
                Err(err) => ctx.error(msg!("Couldn't open the link"), err),
            }
        });
    }
}

fn update(ctx: &Ctx, update: SettingsUpdate) {
    ctx.emit(Event::Settings(update));
}

fn done(ctx: &Ctx, op: SettingsOp, result: Result<(), String>, notice: impl FnOnce() -> String) {
    if let Ok(()) = result {
        ctx.emit(Event::Notice(notice()));
    }
    update(ctx, SettingsUpdate::Done { op, result });
}

/// Finishes an interactive-auth request: asks for the password when the server wants it.
fn done_uia(ctx: &Ctx, op: SettingsOp, result: Result<(), Uia>, notice: impl FnOnce() -> String) {
    match result {
        Err(Uia::PasswordRequired) => update(ctx, SettingsUpdate::PasswordRequired(op)),
        Err(Uia::Failed(err)) => done(ctx, op, Err(err), notice),
        Ok(()) => done(ctx, op, Ok(()), notice),
    }
}

async fn run(ctx: &Arc<Ctx>, client: &Client, push: &NotificationSettings, request: SettingsRequest) {
    let account = client.account();
    let encryption = client.encryption();
    match request {
        SettingsRequest::Load => {
            let account = async { update(ctx, SettingsUpdate::Account(account_info(client).await)) };
            tokio::join!(account, refresh_devices(ctx, client));
        }
        SettingsRequest::SetDisplayName(name) => {
            let name = name.trim();
            let result = account.set_display_name((!name.is_empty()).then_some(name)).await.map_err(|e| e.to_string());
            finish_profile(ctx, client, result, tr!("Display name updated")).await;
        }
        SettingsRequest::SetAvatar(path) => {
            let result = async {
                let mime = mime_guess::from_path(&path).first().filter(|m| m.type_() == mime_guess::mime::IMAGE);
                let mime = mime.ok_or_else(|| tr!("Choose a PNG, JPEG, GIF or WebP image").to_owned())?;
                let data = tokio::fs::read(&path).await.map_err(|e| e.to_string())?;
                account.upload_avatar(&mime, data).await.map(drop).map_err(|e| e.to_string())
            }
            .await;
            finish_profile(ctx, client, result, tr!("Avatar updated")).await;
        }
        SettingsRequest::RemoveAvatar => {
            let result = account.set_avatar_url(None).await.map_err(|e| e.to_string());
            finish_profile(ctx, client, result, tr!("Avatar removed")).await;
        }
        SettingsRequest::ChangePassword { old, new } => {
            let result = with_uia(client, Some(&old), |auth| {
                let account = &account;
                let new = &new;
                async move { account.change_password(new, auth).await.map(drop) }
            })
            .await;
            done_uia(ctx, SettingsOp::Password, result, || {
                tr!("Password changed. Your other sessions have been signed out.").into()
            });
        }
        SettingsRequest::Deactivate { password, erase } => {
            let result = with_uia(client, password.as_deref().map(String::as_str), |auth| {
                let account = &account;
                async move { account.deactivate(None, auth, erase).await.map(drop) }
            })
            .await;
            let deactivated = result.is_ok();
            done_uia(ctx, SettingsOp::Deactivate, result, || tr!("Your account has been deactivated.").into());
            if deactivated {
                ctx.internal(Internal::SessionRevoked(tr!("Your account has been deactivated.").into()));
            }
        }
        SettingsRequest::RenameDevice { device, name } => {
            let result = devices::rename(client, &device, name.trim()).await;
            done(ctx, SettingsOp::Rename, result, || tr!("Session renamed").into());
            refresh_devices(ctx, client).await;
        }
        SettingsRequest::SignOutDevices { devices: ids, password } => {
            let result = devices::sign_out(client, &ids, password.as_deref().map(String::as_str)).await;
            let count = ids.len();
            done_uia(ctx, SettingsOp::SignOut, result, || trn!("Signed out of {n} session", "Signed out of {n} sessions", count));
            refresh_devices(ctx, client).await;
        }
        SettingsRequest::SetPush(change) => {
            let result = notifications::apply(push, change).await;
            done(ctx, SettingsOp::Push, result, || tr!("Notification settings saved").into());
        }
        SettingsRequest::AddKeyword(keyword) => {
            let result = push.add_keyword(keyword.trim().to_owned()).await.map_err(|e| e.to_string());
            done(ctx, SettingsOp::Push, result, || tr!("Keyword added").into());
        }
        SettingsRequest::RemoveKeyword(keyword) => {
            let result = push.remove_keyword(&keyword).await.map_err(|e| e.to_string());
            done(ctx, SettingsOp::Push, result, || tr!("Keyword removed").into());
        }
        SettingsRequest::Unignore(user) => {
            let result = match UserId::parse(&*user) {
                Ok(user) => account.unignore_user(&user).await.map_err(|e| e.to_string()),
                Err(err) => Err(err.to_string()),
            };
            done(ctx, SettingsOp::Ignore, result, || tr!("{user} is no longer ignored", user));
        }
        SettingsRequest::DisableRecovery => {
            let result = encryption.recovery().disable().await.map_err(|e| e.to_string());
            done(ctx, SettingsOp::Recovery, result, || tr!("Recovery turned off").into());
        }
        SettingsRequest::ExportKeys { path, passphrase } => {
            let shown = path.display().to_string();
            let result = encryption.export_room_keys(path, &passphrase, |_| true).await.map_err(|e| e.to_string());
            done(ctx, SettingsOp::ExportKeys, result, || tr!("Room keys exported to {path}", path = shown));
        }
        SettingsRequest::ImportKeys { path, passphrase } => {
            match encryption.import_room_keys(path, &passphrase).await {
                Ok(imported) => done(ctx, SettingsOp::ImportKeys, Ok(()), || {
                    trn!(
                        "Imported {n} of {total} room keys",
                        "Imported {n} of {total} room keys",
                        imported.imported_count,
                        total = imported.total_count,
                    )
                }),
                Err(err) => done(ctx, SettingsOp::ImportKeys, Err(err.to_string()), String::new),
            }
        }
        SettingsRequest::AccountPage(page) => match account_page_url(client, &page).await {
            Ok(url) => ctx.emit(Event::OpenUrl(url)),
            Err(err) => ctx.error(msg!("Couldn't open your account page"), err),
        },
    }
}

async fn finish_profile(ctx: &Arc<Ctx>, client: &Client, result: Result<(), String>, notice: &str) {
    let ok = result.is_ok();
    done(ctx, SettingsOp::Profile, result, || notice.to_owned());
    if ok {
        let account = Account {
            user_id: client.user_id().map_or_else(|| Arc::from(""), |u| Arc::from(u.as_str())),
            device_id: client.device_id().map_or_else(|| Arc::from(""), |d| Arc::from(d.as_str())),
            display_name: None,
            avatar: None,
        };
        load_profile(ctx.clone(), client.clone(), account).await;
    }
}

async fn refresh_devices(ctx: &Ctx, client: &Client) {
    match devices::list(client).await {
        Ok(list) => update(ctx, SettingsUpdate::Devices(list)),
        // A revoked session is reported as a sign-out by the session watcher.
        Err(err) if matches!(err.client_api_error_kind(), Some(ErrorKind::UnknownToken(_))) => {}
        Err(err) => ctx.error(msg!("Couldn't load your sessions"), err),
    }
}

/// How long to ask a failing server who manages the account. The SDK alone goes on for 15 minutes.
const MANAGER_TIMEOUT: Duration = Duration::from_secs(10);

async fn account_info(client: &Client) -> AccountInfo {
    let manager = match tokio::time::timeout(MANAGER_TIMEOUT, client.oauth().cached_server_metadata()).await {
        Ok(Ok(metadata)) => AccountManager::Provider { page: metadata.account_management_uri.is_some() },
        Ok(Err(OAuthDiscoveryError::NotSupported)) => AccountManager::Homeserver,
        Ok(Err(err)) => {
            tracing::warn!("couldn't find out who manages the account: {err}");
            AccountManager::Unknown
        }
        Err(_) => {
            tracing::warn!("the server didn't say in time who manages the account");
            AccountManager::Unknown
        }
    };
    let can_change_password = manager == AccountManager::Homeserver
        && client.homeserver_capabilities().can_change_password().await.unwrap_or(true);
    let cross_signing = client.encryption().cross_signing_status().await.map_or_else(CrossSigning::default, |status| {
        CrossSigning {
            master: status.has_master,
            self_signing: status.has_self_signing,
            user_signing: status.has_user_signing,
        }
    });
    AccountInfo { homeserver: Arc::from(client.homeserver().as_str()), manager, can_change_password, cross_signing }
}

async fn account_page_url(client: &Client, page: &AccountPage) -> Result<String, Problem> {
    let metadata = client.oauth().cached_server_metadata().await?;
    let device;
    let action = match page {
        AccountPage::Profile => AccountManagementActionData::Profile,
        AccountPage::Sessions => AccountManagementActionData::DevicesList,
        AccountPage::Session(id) => {
            device = OwnedDeviceId::from(&**id);
            AccountManagementActionData::DeviceView(DeviceViewData::new(&device))
        }
        AccountPage::SignOut(id) => {
            device = OwnedDeviceId::from(&**id);
            AccountManagementActionData::DeviceDelete(DeviceDeleteData::new(&device))
        }
        AccountPage::Deactivate => AccountManagementActionData::AccountDeactivate,
    };
    metadata
        .account_management_url_with_action(action)
        .map(String::from)
        .ok_or_else(|| problem!(tr!("Your account provider has no account page")))
}

fn watch_ignored(ctx: Arc<Ctx>, client: Client) -> Task {
    ctx.tasks().task(async move {
        let mut ignored = client.subscribe_to_ignore_user_list_changes();
        let mut users = ignored.next_now();
        loop {
            let list = users.iter().map(|u| Arc::from(u.as_str())).collect();
            update(&ctx, SettingsUpdate::Ignored(list));
            match ignored.next().await {
                Some(next) => users = next,
                None => break,
            }
        }
    })
}

/// Re-lists the sessions when one of ours appears, changes name or gets verified.
fn watch_devices(ctx: Arc<Ctx>, client: Client) -> Task {
    ctx.tasks().task(async move {
        let Ok(stream) = client.encryption().devices_stream().await else { return };
        let mut stream = std::pin::pin!(stream);
        while let Some(updates) = stream.next().await {
            let Some(own) = client.user_id() else { return };
            if updates.new.contains_key(own) || updates.changed.contains_key(own) {
                // A failure here has no request to answer; a revoked session ends on its own.
                match devices::list(&client).await {
                    Ok(list) => update(&ctx, SettingsUpdate::Devices(list)),
                    Err(err) => tracing::warn!("couldn't refresh the sessions: {err}"),
                }
            }
        }
    })
}

/// Why an interactive-auth request didn't go through.
pub(crate) enum Uia {
    PasswordRequired,
    Failed(String),
}

/// Runs `call`, and when the server answers with user-interactive auth, runs it again with
/// the account password (asking for it first when `password` is `None`).
pub(crate) async fn with_uia<T, F, Fut>(client: &Client, password: Option<&str>, call: F) -> Result<T, Uia>
where
    F: Fn(Option<AuthData>) -> Fut,
    Fut: Future<Output = matrix_sdk::Result<T>>,
{
    let info = match call(None).await {
        Ok(value) => return Ok(value),
        Err(err) => match err.as_uiaa_response() {
            Some(info) => info.clone(),
            None => return Err(Uia::Failed(err.to_string())),
        },
    };
    if !info.flows.iter().any(|flow| flow.stages == [AuthType::Password]) {
        return Err(Uia::Failed(tr!("Your homeserver needs a sign-in method Ferrune can't offer here; use its website").into()));
    }
    let Some(password) = password else { return Err(Uia::PasswordRequired) };
    let user = client.user_id().ok_or_else(|| Uia::Failed(tr!("not logged in").into()))?.to_owned();
    let mut auth = Password::new(UserIdentifier::from(user), password.to_owned());
    auth.session = info.session;
    call(Some(AuthData::Password(auth))).await.map_err(|err| {
        let rejected = err.as_uiaa_response().and_then(|info| info.auth_error.as_ref()).map(|e| e.message.clone());
        Uia::Failed(rejected.unwrap_or_else(|| err.to_string()))
    })
}

enum LinkTarget {
    /// An event in a room the user is joined to.
    Event(OwnedRoomId, OwnedEventId),
    /// A room the user is joined to, invited to or has knocked on.
    Known(OwnedRoomId),
    /// A room the user isn't in; open its preview.
    Room(OwnedRoomOrAliasId, Vec<OwnedServerName>),
    /// A direct chat with this user.
    Dm(OwnedRoomId),
}

async fn resolve_link(client: &Client, link: &str) -> Result<LinkTarget, Problem> {
    let (id, via) = match MatrixToUri::parse(link) {
        Ok(uri) => (uri.id().clone(), uri.via().to_vec()),
        Err(_) => {
            let uri = MatrixUri::parse(link).map_err(|_| problem!(tr!("{link} isn't a Matrix link", link)))?;
            (uri.id().clone(), uri.via().to_vec())
        }
    };
    let mut event = None;
    let (room, mut servers) = match id {
        MatrixId::Room(room) => (room, via),
        MatrixId::RoomAlias(alias) => (resolve_alias(client, &alias).await?, via),
        MatrixId::Event(room, id) => {
            event = Some(id);
            match OwnedRoomId::try_from(room) {
                Ok(room) => (room, via),
                Err(alias) => (resolve_alias(client, &alias).await?, via),
            }
        }
        MatrixId::User(user) => {
            let room = client
                .get_dm_room(&user)
                .map(|room| room.room_id().to_owned())
                .ok_or_else(|| problem!(tr!("You don't have a direct chat with {user} yet", user)))?;
            return Ok(LinkTarget::Dm(room));
        }
        _ => return Err(problem!(tr!("{address} doesn't point at a room", address = link))),
    };
    match client.get_room(&room).map(|room| room.state()) {
        Some(matrix_sdk::RoomState::Joined) if let Some(event) = event => Ok(LinkTarget::Event(room, event)),
        Some(matrix_sdk::RoomState::Joined | matrix_sdk::RoomState::Invited | matrix_sdk::RoomState::Knocked) => {
            Ok(LinkTarget::Known(room))
        }
        _ => {
            if let Some(server) = room.server_name() {
                servers.push(server.to_owned());
            }
            servers.extend(client.user_id().map(|user| user.server_name().to_owned()));
            Ok(LinkTarget::Room(OwnedRoomOrAliasId::from(room), servers))
        }
    }
}

async fn resolve_alias(client: &Client, alias: &RoomAliasId) -> Result<OwnedRoomId, Problem> {
    client.resolve_room_alias(alias).await.map(|response| response.room_id).map_err(|err| problem!(tr!("Couldn't find {alias}: {reason}", alias, reason = err)))
}
