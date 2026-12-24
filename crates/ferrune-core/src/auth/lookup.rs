//! What the login screen asks a server without signing in: how it takes logins, whether it
//! allows new accounts, whether a username is free, and resetting a password by email.

use std::{fmt, sync::Arc, time::Duration};

use ferrune_l10n::tr;
use matrix_sdk::{
    Client,
    config::RequestConfig,
    ruma::{
        ClientSecret, UInt,
        api::{
            client::{
                account::{change_password, get_username_availability, register, request_password_change_token_via_email},
                media::get_content_thumbnail,
                session::get_login_types::v3::{IdentityProviderBrand, LoginType, SsoLoginType},
                uiaa::AuthType,
            },
            error::ErrorKind,
        },
        events::room::MediaSource,
    },
};
use tokio::sync::OnceCell;
use tracing::warn;

use super::{Attempt, AuthRequest, AuthUpdate, EmailProof, reason};
use crate::{
    Event, ServerInfo, Zeroizing,
    engine::{Ctx, Task},
    vm::{MediaRef, MediaSize},
};

/// How long typing must pause before a username is looked up.
const USERNAME_PAUSE: Duration = Duration::from_millis(400);

/// The size [`IdentityProvider::icon`]s arrive in, as [`Event::Media`].
pub const PROVIDER_ICON: MediaSize = MediaSize::Thumbnail(48);

/// Somewhere to sign in with a server's single sign-on.
#[derive(Clone, Debug, PartialEq)]
pub struct IdentityProvider {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub brand: Option<Brand>,
    /// The server's icon for a provider without a known brand; loaded unasked.
    pub icon: Option<MediaRef>,
}

/// Identity providers with a logo of their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brand {
    Apple,
    Facebook,
    GitHub,
    GitLab,
    Google,
    Twitter,
}

/// Whether an account needs an email address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmailNeed {
    /// The server has no use for one.
    None,
    Optional,
    Required,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsernameCheck {
    Available,
    Taken,
    /// The server doesn't allow it, in its own words.
    Invalid(String),
    /// The server couldn't tell; registering will.
    Unknown,
}

/// A password reset under way: which email the server waits for.
#[derive(Clone)]
pub struct ResetTicket {
    server: Arc<str>,
    proof: EmailProof,
}

impl ResetTicket {
    /// How often the email was sent.
    pub fn sent(&self) -> u32 {
        self.proof.sent
    }

    /// A ticket no server knows, for UI previews and tests.
    pub fn preview() -> Self {
        let sid = "preview".try_into().expect("a valid session ID");
        Self { server: "https://example.org/".into(), proof: EmailProof { secret: ClientSecret::new(), sid, sent: 1 } }
    }
}

impl fmt::Debug for ResetTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResetTicket").field("server", &self.server).finish_non_exhaustive()
    }
}

struct Lookup {
    attempt: u64,
    _task: Task,
}

/// The login screen's running lookups. A new one replaces the previous of its kind, and none
/// disturbs a pending login.
#[derive(Default)]
pub(crate) struct Lookups {
    server: Option<Lookup>,
    username: Option<Lookup>,
    /// What the current step waits for: the registration's terms, or a password reset.
    step: Option<Lookup>,
    client: Option<ServerClient>,
}

/// A client without a session, kept so repeated lookups at a server share its connection and
/// what it knows about the server.
#[derive(Clone)]
struct ServerClient {
    server: Arc<str>,
    client: Arc<OnceCell<Client>>,
}

impl ServerClient {
    async fn get(&self) -> Result<&Client, String> {
        self.client
            .get_or_try_init(|| Client::builder().homeserver_url(&*self.server).build())
            .await
            .map_err(|err| tr!("Couldn't reach the server: {reason}", reason = err))
    }
}

impl Lookups {
    pub fn is_pending(&self, attempt: u64) -> bool {
        [&self.server, &self.username, &self.step].into_iter().flatten().any(|lookup| lookup.attempt == attempt)
    }

    pub fn cancel(&mut self) {
        (self.server, self.username, self.step) = (None, None, None);
    }

    pub fn resolve_server(&mut self, ctx: &Arc<Ctx>, server: String) {
        self.server = Some(start(ctx, |attempt| resolve_server(attempt, server)));
    }

    /// Runs a request that doesn't sign in.
    pub fn handle(&mut self, ctx: &Arc<Ctx>, request: AuthRequest) {
        match request {
            AuthRequest::CheckUsername { server, username } => {
                let client = self.client(server);
                self.username = Some(start(ctx, |attempt| async move {
                    tokio::time::sleep(USERNAME_PAUSE).await;
                    let check = check_username(&client, &username).await;
                    attempt.emit(Event::Auth(AuthUpdate::Username { username, check }));
                }));
            }
            AuthRequest::LoadRegistration { server } => {
                let client = self.client(server);
                self.step(ctx, async move { AuthUpdate::Registration(load_registration(&client).await) });
            }
            AuthRequest::RequestPasswordReset { server, email, resend } => {
                let client = self.client(server);
                self.step(ctx, async move { AuthUpdate::ResetEmail(request_reset(&client, email, resend).await) });
            }
            AuthRequest::ResetPassword { ticket, password, sign_out_devices } => {
                let client = self.client(ticket.server.clone());
                self.step(ctx, async move {
                    AuthUpdate::PasswordReset(reset_password(&client, &ticket.proof, &password, sign_out_devices).await)
                });
            }
            AuthRequest::RecoveryPage { server } => {
                let client = self.client(server);
                self.step(ctx, async move { AuthUpdate::RecoveryPage(recovery_page(&client).await) });
            }
            AuthRequest::Sso { .. } | AuthRequest::RegisterOAuth { .. } | AuthRequest::Register(_) | AuthRequest::Stage(_) => {
                unreachable!("the engine runs logins itself")
            }
        }
    }

    fn step(&mut self, ctx: &Arc<Ctx>, lookup: impl Future<Output = AuthUpdate> + Send + 'static) {
        self.step = Some(start(ctx, |attempt| async move { attempt.emit(Event::Auth(lookup.await)) }));
    }

    fn client(&mut self, server: Arc<str>) -> ServerClient {
        match &self.client {
            Some(client) if client.server == server => client.clone(),
            _ => self.client.insert(ServerClient { server, client: Arc::default() }).clone(),
        }
    }
}

fn start<F>(ctx: &Arc<Ctx>, lookup: impl FnOnce(Attempt) -> F) -> Lookup
where
    F: Future<Output = ()> + Send + 'static,
{
    let attempt = Attempt::new(ctx);
    Lookup { attempt: attempt.id, _task: ctx.tasks().task(lookup(attempt)) }
}

async fn resolve_server(attempt: Attempt, server: String) {
    match find_server(&server).await {
        Ok((client, info)) => {
            let icons = info.sso.iter().flat_map(|providers| providers.iter()).filter_map(|provider| provider.icon.clone());
            // On their own: they're for the screens after this one too.
            for icon in icons {
                attempt.ctx.tasks().spawn(load_icon(attempt.ctx.clone(), client.clone(), icon));
            }
            attempt.emit(Event::Server(Ok(info)));
        }
        Err(err) => attempt.emit(Event::Server(Err(err))),
    }
}

async fn find_server(server: &str) -> Result<(Client, ServerInfo), String> {
    let client = Client::builder()
        .server_name_or_homeserver_url(server.trim())
        .build()
        .await
        .map_err(|err| tr!("Couldn't reach {server}: {reason}", server, reason = err))?;
    let (matrix_auth, oauth) = (client.matrix_auth(), client.oauth());
    let (login_types, oauth) = tokio::join!(matrix_auth.get_login_types(), oauth.server_metadata());
    let (mut password, mut sso) = (false, None);
    for flow in login_types.map(|response| response.flows).unwrap_or_default() {
        match flow {
            LoginType::Password(_) => password = true,
            LoginType::Sso(login) => sso = Some(identity_providers(login)),
            _ => {}
        }
    }
    let info = ServerInfo { server: Arc::from(client.homeserver().as_str()), password, oauth: oauth.is_ok(), sso };
    if !info.password && !info.oauth && info.sso.is_none() {
        return Err(tr!("{server} doesn't offer a login this app supports", server));
    }
    Ok((client, info))
}

fn identity_providers(login: SsoLoginType) -> Arc<[IdentityProvider]> {
    login
        .identity_providers
        .into_iter()
        .map(|provider| {
            let brand = provider.brand.and_then(|brand| match brand {
                IdentityProviderBrand::Apple => Some(Brand::Apple),
                IdentityProviderBrand::Facebook => Some(Brand::Facebook),
                IdentityProviderBrand::GitHub => Some(Brand::GitHub),
                IdentityProviderBrand::GitLab => Some(Brand::GitLab),
                IdentityProviderBrand::Google => Some(Brand::Google),
                IdentityProviderBrand::Twitter => Some(Brand::Twitter),
                _ => None,
            });
            let icon = provider.icon.filter(|_| brand.is_none()).map(|icon| MediaRef::plain(&icon));
            IdentityProvider { id: provider.id.into(), name: provider.name.into(), brand, icon }
        })
        .collect()
}

/// Fetches a provider's icon. There is no session yet, so this takes the endpoint that needs
/// none, as Element does.
#[expect(deprecated, reason = "the replacement needs a session")]
async fn load_icon(ctx: Arc<Ctx>, client: Client, icon: MediaRef) {
    let (MediaSource::Plain(uri), MediaSize::Thumbnail(px)) = (&*icon.source, PROVIDER_ICON) else { return };
    let Ok(request) = get_content_thumbnail::v3::Request::from_url(uri, px.into(), px.into()) else { return };
    match client.send(request).with_request_config(RequestConfig::short_retry()).await {
        Ok(thumbnail) => {
            ctx.emit(Event::Media { key: icon.key().clone(), size: PROVIDER_ICON, bytes: Ok(thumbnail.file.into()) });
        }
        Err(err) => warn!("couldn't load an identity provider's icon: {err}"),
    }
}

async fn check_username(client: &ServerClient, username: &str) -> UsernameCheck {
    let Ok(client) = client.get().await else { return UsernameCheck::Unknown };
    let request = get_username_availability::v3::Request::new(username.to_owned());
    match client.send(request).with_request_config(RequestConfig::short_retry()).await {
        Ok(response) if response.available => UsernameCheck::Available,
        Ok(_) => UsernameCheck::Taken,
        Err(err) => match err.client_api_error_kind() {
            Some(ErrorKind::UserInUse | ErrorKind::Exclusive) => UsernameCheck::Taken,
            Some(ErrorKind::InvalidUsername) => UsernameCheck::Invalid(reason(&err, err.as_client_api_error()).shown),
            _ => {
                warn!("couldn't check a username: {err}");
                UsernameCheck::Unknown
            }
        },
    }
}

/// Asks for the registration's auth flows by registering nothing, as Element does.
async fn load_registration(client: &ServerClient) -> Result<EmailNeed, String> {
    let client = client.get().await?;
    let mut request = register::v3::Request::new();
    request.inhibit_login = true;
    let Err(err) = client.send(request).with_request_config(RequestConfig::short_retry()).await else {
        return Ok(EmailNeed::None);
    };
    if let Some(info) = err.as_uiaa_response() {
        let with_email = info.flows.iter().filter(|flow| flow.stages.contains(&AuthType::EmailIdentity)).count();
        return Ok(match with_email {
            0 => EmailNeed::None,
            n if n == info.flows.len() => EmailNeed::Required,
            _ => EmailNeed::Optional,
        });
    }
    Err(match err.client_api_error_kind() {
        Some(ErrorKind::Forbidden | ErrorKind::Unrecognized) => {
            tr!("This server doesn't allow new accounts. Choose another server, or ask its administrator for an account.")
                .into()
        }
        _ => tr!(
            "Couldn't ask the server about new accounts: {reason}",
            reason = reason(&err, err.as_client_api_error()).shown,
        ),
    })
}

async fn request_reset(client: &ServerClient, email: String, resend: Option<ResetTicket>) -> Result<ResetTicket, String> {
    let (secret, sent) = match resend {
        Some(ticket) => (ticket.proof.secret, ticket.proof.sent + 1),
        None => (ClientSecret::new(), 1),
    };
    let request = request_password_change_token_via_email::v3::Request::new(secret.clone(), email, UInt::from(sent));
    match client.get().await?.send(request).with_request_config(RequestConfig::short_retry()).await {
        Ok(response) => {
            Ok(ResetTicket { server: client.server.clone(), proof: EmailProof { secret, sid: response.sid, sent } })
        }
        Err(err) => {
            let reason = reason(&err, err.as_client_api_error()).shown;
            Err(match err.client_api_error_kind() {
                Some(ErrorKind::ThreepidNotFound) => tr!("No account on this server uses that email address.").into(),
                Some(ErrorKind::Unrecognized) => {
                    tr!("This server can't reset passwords by email. Ask its administrator for help.").into()
                }
                Some(ErrorKind::ThreepidDenied) => tr!(
                    "This server can't reset the password of that email address. Ask its administrator for help. ({reason})",
                    reason,
                ),
                _ => tr!("Couldn't send the email: {reason}", reason),
            })
        }
    }
}

async fn reset_password(
    client: &ServerClient,
    proof: &EmailProof,
    password: &Zeroizing<String>,
    sign_out_devices: bool,
) -> Result<(), String> {
    let mut request = change_password::v3::Request::new(password.to_string());
    request.logout_devices = sign_out_devices;
    request.auth = Some(proof.auth_data(None));
    let Err(err) = client.get().await?.send(request).with_request_config(RequestConfig::short_retry()).await else {
        return Ok(());
    };
    let api = err.as_client_api_error();
    let status = api.map(|api| api.status_code.as_u16());
    Err(if err.as_uiaa_response().is_some() || status == Some(401) {
        tr!("The server hasn't seen you open the link yet. Open the link in the email, then try again.").into()
    } else if status == Some(404) {
        tr!("No account on this server uses that email address.").into()
    } else {
        tr!("Couldn't reset your password: {reason}", reason = reason(&err, api).shown)
    })
}

async fn recovery_page(client: &ServerClient) -> Result<String, String> {
    let metadata = client.get().await?.oauth().server_metadata().await;
    let page = metadata.map_err(|err| tr!("Couldn't reach the server: {reason}", reason = err))?.account_management_uri;
    page.filter(|page| matches!(page.scheme(), "https" | "http"))
        .map(String::from)
        .ok_or_else(|| {
            tr!("This server doesn't say where to reset your password. Reset it on the server's website.").into()
        })
}
