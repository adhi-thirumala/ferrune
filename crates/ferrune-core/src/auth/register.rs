//! Creating an account: walks the server's interactive auth flow stage by stage.
//!
//! Every request to register is answered with the flows the server accepts and the stages done
//! so far. [`next_stage`] picks what to do from that alone; [`Registration::answer`] does it,
//! asking the user where it takes one, and the request is sent again with the result.

use std::{borrow::Cow, sync::Arc, time::Duration};

use matrix_sdk::{
    Client,
    ruma::{
        ClientSecret, UInt,
        api::{
            OutgoingRequestExt,
            auth_scheme::SendAccessToken,
            client::{
                account::{register, request_registration_token_via_email},
                uiaa::{
                    AuthData, AuthFlow, AuthType, Dummy, LoginTermsParams, PolicyDefinition, RegistrationToken, Terms,
                    UiaaInfo, get_uiaa_fallback_page,
                },
            },
            error::ErrorKind,
        },
    },
};
use tokio::sync::mpsc;
use tracing::warn;

use super::{Attempt, AuthUpdate, EmailProof, NewStore, build_client, reason, server_message};
use crate::{
    Event, Zeroizing,
    problem::{Problem, problem},
};

/// How long the SDK may keep retrying one request at a server that's overloaded or failing.
const PATIENCE: Duration = Duration::from_secs(60);

/// The account to create on `server`.
#[derive(Debug)]
pub struct NewAccount {
    pub server: Arc<str>,
    pub username: String,
    pub password: Zeroizing<String>,
    pub email: Option<String>,
}

/// A step of the registration that needs the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Enter a registration token; answered with [`StageReply::Token`].
    Token,
    /// Accept these policies; answered with [`StageReply::Continue`].
    Terms(Box<[Policy]>),
    /// Open the link emailed to `address`, then [`StageReply::Continue`]. `sent` counts the
    /// emails.
    Email { address: Arc<str>, sent: u32 },
    /// Finish `task` in the browser at `url`, which was just opened, then
    /// [`StageReply::Continue`].
    Browser { task: BrowserTask, url: Arc<str> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub name: Arc<str>,
    pub url: Arc<str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserTask {
    Captcha,
    PhoneNumber,
    /// A step this app has no words for.
    Other,
}

#[derive(Debug)]
pub enum StageReply {
    Token(Zeroizing<String>),
    /// The policies are accepted, or the link or browser page is done.
    Continue,
    ResendEmail,
}

/// Why no account was created, and which field to fix if it's one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterFailure {
    pub field: Option<RegisterField>,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterField {
    Username,
    Password,
    Email,
}

/// A [`RegisterFailure`] in the making.
struct Failure {
    field: Option<RegisterField>,
    problem: Problem,
}

impl<P: Into<Problem>> From<P> for Failure {
    fn from(problem: P) -> Self {
        Self { field: None, problem: problem.into() }
    }
}

impl Failure {
    fn field(field: RegisterField, problem: Problem) -> Self {
        Self { field: Some(field), problem }
    }

    /// What `err` says about the account itself, rather than about a stage.
    fn of(err: &matrix_sdk::Error) -> Self {
        let problem = reason(err, err.as_client_api_error());
        match err.client_api_error_kind() {
            Some(ErrorKind::UserInUse) => {
                Self::field(RegisterField::Username, problem!(tr!("Someone already has that username. Try another.")))
            }
            Some(ErrorKind::Exclusive) => {
                Self::field(RegisterField::Username, problem!(tr!("That username is reserved. Try another.")))
            }
            Some(ErrorKind::InvalidUsername) => Self::field(RegisterField::Username, problem),
            Some(kind) if *kind == ErrorKind::WeakPassword || kind.errcode().as_str().starts_with("M_PASSWORD_") => {
                Self::field(RegisterField::Password, problem)
            }
            _ => problem.into(),
        }
    }
}

type Result<T, E = Failure> = std::result::Result<T, E>;

pub(crate) async fn register(attempt: Attempt, account: NewAccount, replies: mpsc::UnboundedReceiver<StageReply>) {
    match create_account(&attempt, account, replies).await {
        Ok((client, store)) => attempt.ready(client, Some(store)),
        Err(failure) => {
            warn!("registration failed: {}", failure.problem.log);
            let failure = RegisterFailure { field: failure.field, message: failure.problem.shown };
            attempt.emit(Event::Auth(AuthUpdate::RegisterFailed(failure)));
        }
    }
}

async fn create_account(
    attempt: &Attempt,
    account: NewAccount,
    replies: mpsc::UnboundedReceiver<StageReply>,
) -> Result<(Client, NewStore)> {
    let store = NewStore::create(&attempt.ctx);
    let client = build_client(&attempt.ctx, &account.server, &store.name, &store.passphrase)
        .await
        ?;
    let mut registration = Registration { attempt, client: &client, email: account.email, proof: None, replies };
    let mut auth = None;
    // The stage answered last, and what the server knew about the registration then.
    let mut answered: Option<(AuthType, UiaaInfo)> = None;
    loop {
        let mut request = register::v3::Request::new();
        request.username = Some(account.username.clone());
        request.password = Some(account.password.to_string());
        request.initial_device_display_name = Some(attempt.ctx.config.device_name.clone());
        request.auth = auth.take();
        let (info, failure) = match tokio::time::timeout(PATIENCE, client.matrix_auth().register(request)).await {
            Ok(Ok(_)) if client.matrix_auth().logged_in() => return Ok((client, store)),
            Ok(Ok(_)) => {
                return Err(problem!(tr!(
                    "Your account was created, but the server didn't sign you in. Go back and sign in with your new password."
                ))
                .into());
            }
            Ok(Err(err)) => (err.as_uiaa_response().cloned(), Failure::of(&err)),
            Err(_) => (None, problem!(tr!("The server is too busy right now. Try again in a moment.")).into()),
        };
        let (stage, info, error) = match (info, answered.take()) {
            (Some(info), answered) => {
                let stage = next_stage(&info, registration.email.is_some())
                    .ok_or_else(|| problem!(tr!("The server didn't offer a way to finish creating the account.")))?
                    .clone();
                let error = answered.filter(|(answered, _)| *answered == stage).map(|_| refusal(&stage, &info));
                (stage, info, error)
            }
            // The stage may well be fine: the server was busy or out of reach. Offer it again.
            (None, Some((stage, info))) if failure.field.is_none() => (stage, info, Some(failure.problem)),
            (None, _) => return Err(failure),
        };
        auth = Some(registration.answer(&stage, &info, error).await?);
        answered = Some((stage, info));
    }
}

/// The first stage still to do in the flow that asks least of the user. Flows with an email
/// stage are for accounts with an email address, the others for those without, as far as the
/// server offers both.
fn next_stage(info: &UiaaInfo, has_email: bool) -> Option<&AuthType> {
    let cost = |flow: &&AuthFlow| {
        let email = flow.stages.contains(&AuthType::EmailIdentity);
        let in_browser = flow.stages.iter().filter(|stage| needs_browser(stage)).count();
        (email != has_email, in_browser, flow.stages.len())
    };
    info.flows
        .iter()
        .filter(|flow| info.completed.iter().all(|done| flow.stages.contains(done)))
        .min_by_key(cost)?
        .stages
        .iter()
        .find(|stage| !info.completed.contains(stage))
}

fn needs_browser(stage: &AuthType) -> bool {
    !matches!(stage, AuthType::Dummy | AuthType::RegistrationToken | AuthType::Terms | AuthType::EmailIdentity)
}

/// Why the server still asks for a stage that was just answered.
fn refusal(stage: &AuthType, info: &UiaaInfo) -> Problem {
    match (stage, &info.auth_error) {
        (AuthType::EmailIdentity, _) => {
            problem!(tr!("The server hasn't seen you open the link yet. Open the link in the email, then continue."))
        }
        (AuthType::RegistrationToken, None) => problem!(tr!("The server didn't accept that registration token.")),
        (_, Some(error)) => Problem::verbatim(server_message(error)),
        (_, None) => problem!(tr!("The server says this step isn't finished yet. Finish it, then continue.")),
    }
}

/// What the stages of one registration share.
struct Registration<'a> {
    attempt: &'a Attempt,
    client: &'a Client,
    email: Option<String>,
    /// Set once the email is sent.
    proof: Option<EmailProof>,
    replies: mpsc::UnboundedReceiver<StageReply>,
}

impl Registration<'_> {
    /// Does `stage`, asking the user if need be. `error` is why their last answer to the same
    /// stage wasn't enough.
    async fn answer(&mut self, stage: &AuthType, info: &UiaaInfo, mut error: Option<Problem>) -> Result<AuthData> {
        let session = info.session.clone();
        if *stage == AuthType::Dummy {
            // Nothing the user could do differently.
            if let Some(error) = error {
                return Err(error.into());
            }
            let mut dummy = Dummy::new();
            dummy.session = session;
            return Ok(AuthData::Dummy(dummy));
        }
        let mut shown = self.present(stage, info).await?;
        if error.is_none() && let Stage::Browser { url, .. } = &shown {
            self.attempt.emit(Event::OpenUrl(url.to_string()));
        }
        loop {
            self.attempt.emit(Event::Auth(AuthUpdate::Stage { stage: shown.clone(), error: error.take().map(|error| error.shown) }));
            let Some(reply) = self.replies.recv().await else {
                return Err(problem!(tr!("The registration was cancelled.")).into());
            };
            match (&mut shown, reply) {
                (Stage::Token, StageReply::Token(token)) => {
                    let mut token = RegistrationToken::new(token.trim().to_owned());
                    token.session = session;
                    return Ok(AuthData::RegistrationToken(token));
                }
                (Stage::Terms(_), StageReply::Continue) => {
                    let mut terms = Terms::new();
                    terms.session = session;
                    return Ok(AuthData::Terms(terms));
                }
                (Stage::Browser { .. }, StageReply::Continue) => {
                    return Ok(AuthData::fallback_acknowledgement(session.unwrap_or_default()));
                }
                (Stage::Email { .. }, StageReply::Continue) => {
                    return Ok(self.send_email(false).await?.auth_data(session));
                }
                (Stage::Email { sent, .. }, StageReply::ResendEmail) => match self.send_email(true).await {
                    Ok(proof) => *sent = proof.sent,
                    Err(failure) => error = Some(failure.problem),
                },
                // Not an answer to this stage.
                _ => {}
            }
        }
    }

    /// The stage as the user sees it. Sends the email it's about, the first time.
    async fn present(&mut self, stage: &AuthType, info: &UiaaInfo) -> Result<Stage> {
        match stage {
            AuthType::RegistrationToken => return Ok(Stage::Token),
            AuthType::EmailIdentity => {
                let sent = self.send_email(false).await?.sent;
                let address = Arc::from(self.email.as_deref().unwrap_or_default());
                return Ok(Stage::Email { address, sent });
            }
            AuthType::Terms => {
                if let Some(policies) = policies(info) {
                    return Ok(Stage::Terms(policies));
                }
            }
            _ => {}
        }
        let session = info.session.clone().ok_or_else(|| {
            problem!(tr!("The server asks for a step this app doesn't support, without a way to do it in the browser."))
        })?;
        let task = match stage {
            AuthType::ReCaptcha => BrowserTask::Captcha,
            AuthType::Msisdn => BrowserTask::PhoneNumber,
            _ => BrowserTask::Other,
        };
        let versions = self.client.supported_versions().await?;
        let page = get_uiaa_fallback_page::v3::Request::new(stage.clone(), session)
            .try_into_http_request::<Vec<u8>>(self.client.homeserver().as_str(), SendAccessToken::None, Cow::Owned(versions))
            ?;
        Ok(Stage::Browser { task, url: Arc::from(page.uri().to_string()) })
    }

    /// The email the server waits for; sends it unless it was already, or has to be `again`.
    async fn send_email(&mut self, again: bool) -> Result<&EmailProof> {
        if again || self.proof.is_none() {
            let Some(email) = self.email.clone() else {
                return Err(Failure::field(
                    RegisterField::Email,
                    problem!(tr!("This server needs an email address to create an account.")),
                ));
            };
            let (secret, sent) = match &self.proof {
                Some(proof) => (proof.secret.clone(), proof.sent + 1),
                None => (ClientSecret::new(), 1),
            };
            let request = request_registration_token_via_email::v3::Request::new(secret.clone(), email, UInt::from(sent));
            let response = self.client.send(request).await.map_err(|err| {
                let problem = match err.client_api_error_kind() {
                    Some(ErrorKind::ThreepidInUse) => problem!(tr!("That email address already belongs to an account.")),
                    _ => problem!(tr!("Couldn't send the email: {reason}", reason = reason(&err, err.as_client_api_error()))),
                };
                Failure::field(RegisterField::Email, problem)
            })?;
            self.proof = Some(EmailProof { secret, sid: response.sid, sent });
        }
        Ok(self.proof.as_ref().expect("sent above"))
    }
}

/// The policies to accept, in English where there is a choice. `None` if there's nothing the
/// app could show; the browser page then does.
fn policies(info: &UiaaInfo) -> Option<Box<[Policy]>> {
    let params = info.params::<LoginTermsParams>(&AuthType::Terms).ok()??;
    let policies: Box<[Policy]> = params.policies.values().map(policy).collect::<Option<_>>()?;
    (!policies.is_empty()).then_some(policies)
}

fn policy(definition: &PolicyDefinition) -> Option<Policy> {
    let translations = &definition.translations;
    let translation = translations
        .get("en")
        .or_else(|| translations.iter().find(|(language, _)| language.starts_with("en")).map(|(_, translation)| translation))
        .or_else(|| translations.values().next())?;
    let web = url::Url::parse(&translation.url).is_ok_and(|url| matches!(url.scheme(), "https" | "http"));
    web.then(|| Policy { name: translation.name.as_str().into(), url: translation.url.as_str().into() })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn info(value: Value) -> UiaaInfo {
        serde_json::from_value(value).expect("interactive auth info")
    }

    fn next(flows: Value, completed: Value, has_email: bool) -> Option<String> {
        let info = info(json!({ "flows": flows, "completed": completed, "session": "s" }));
        next_stage(&info, has_email).map(|stage| stage.as_str().to_owned())
    }

    #[test]
    fn picks_the_flow_that_fits_the_account() {
        let flows = json!([
            { "stages": ["m.login.msisdn", "m.login.terms"] },
            { "stages": ["m.login.email.identity", "m.login.terms"] },
            { "stages": ["m.login.dummy", "m.login.terms"] },
        ]);
        assert_eq!(next(flows.clone(), json!([]), false).as_deref(), Some("m.login.dummy"));
        assert_eq!(next(flows.clone(), json!([]), true).as_deref(), Some("m.login.email.identity"));
        // Whatever was chosen, only flows with the finished stage can still be completed.
        assert_eq!(next(flows, json!(["m.login.msisdn"]), false).as_deref(), Some("m.login.terms"));
    }

    #[test]
    fn walks_a_flow_in_order_and_ends() {
        let flows = json!([{ "stages": ["m.login.recaptcha", "m.login.terms", "org.example.quiz"] }]);
        assert_eq!(next(flows.clone(), json!([]), true).as_deref(), Some("m.login.recaptcha"));
        assert_eq!(next(flows.clone(), json!(["m.login.recaptcha"]), true).as_deref(), Some("m.login.terms"));
        assert_eq!(next(flows.clone(), json!(["m.login.terms", "m.login.recaptcha"]), true).as_deref(), Some("org.example.quiz"));
        assert_eq!(next(flows, json!(["m.login.recaptcha", "m.login.terms", "org.example.quiz"]), true), None);
        assert_eq!(next(json!([]), json!([]), false), None);
    }

    #[test]
    fn offers_policies_only_when_every_one_can_be_opened() {
        let with = |policies: Value| {
            policies_of(json!({ "flows": [], "params": { "m.login.terms": { "policies": policies } } }))
        };
        fn policies_of(value: Value) -> Option<Vec<String>> {
            policies(&info(value)).map(|list| list.iter().map(|policy| format!("{} {}", policy.name, policy.url)).collect())
        }
        assert_eq!(
            with(json!({
                "privacy": {
                    "version": "1",
                    "de": { "name": "Datenschutz", "url": "https://example.org/de" },
                    "en_GB": { "name": "Privacy", "url": "https://example.org/en" },
                },
                "tos": { "version": "2", "fr": { "name": "Conditions", "url": "https://example.org/fr" } },
            })),
            Some(vec!["Privacy https://example.org/en".to_owned(), "Conditions https://example.org/fr".to_owned()])
        );
        assert_eq!(with(json!({ "tos": { "version": "1", "en": { "name": "Terms", "url": "file:///etc/passwd" } } })), None);
        assert_eq!(with(json!({ "tos": { "version": "1" } })), None);
        assert_eq!(with(json!({})), None);
        assert_eq!(policies_of(json!({ "flows": [] })), None);
    }
}
