//! Replacing the account's cryptographic identity, for someone who lost every verified device
//! and the recovery key.
//!
//! The server guards this with the account password, or a page to approve it on in the browser.
//! Nothing is deleted before it accepted that.

use std::{pin::pin, sync::Arc};

use ferrune_l10n::tr;
use matrix_sdk::{
    Client,
    encryption::{
        CrossSigningResetAuthType, UiaaCrossSigningResetInfo,
        recovery::{IdentityResetHandle, RecoveryError},
    },
    ruma::api::{
        client::uiaa::{AuthData, AuthType, UserIdentifier},
        error::ErrorKind,
    },
};
use tokio::sync::mpsc;
use tracing::warn;

use super::CryptoUpdate;
use crate::{Event, Zeroizing, engine::Ctx};

/// Where an identity reset is.
#[derive(Clone, Debug, PartialEq)]
pub enum IdentityReset {
    Working,
    /// The server wants the account password; answer with
    /// [`CryptoRequest::ResetPassword`](super::CryptoRequest::ResetPassword).
    Password { error: Option<Arc<str>> },
    /// Waiting for the user to approve the reset at this address in the browser.
    Approve { url: Arc<str> },
    Failed(Arc<str>),
}

pub(super) enum Answer {
    Password(Zeroizing<String>),
    Cancel,
}

fn show(ctx: &Ctx, reset: Option<IdentityReset>) {
    ctx.emit(Event::Crypto(CryptoUpdate::Reset(reset)));
}

/// Resets the identity and sets up recovery for the new one.
pub(super) async fn run(ctx: &Ctx, client: &Client, answers: mpsc::UnboundedReceiver<Answer>) {
    show(ctx, Some(IdentityReset::Working));
    match reset(ctx, client, answers).await {
        Ok(false) => show(ctx, None),
        Ok(true) => {
            show(ctx, Some(IdentityReset::Working));
            match client.encryption().recovery().enable().await {
                Ok(key) => {
                    ctx.emit(Event::RecoveryKey(Zeroizing::new(key)));
                    show(ctx, None);
                }
                Err(err) => {
                    warn!("no recovery after an identity reset: {err}");
                    show(ctx, Some(IdentityReset::Failed(Arc::from(tr!(
                        "Your identity was reset, but recovery couldn't be set up: {reason}. Set it up in Settings > Security & Privacy.",
                        reason = err,
                    )))));
                }
            }
        }
        Err(err) => {
            warn!("identity reset failed: {err}");
            show(ctx, Some(IdentityReset::Failed(Arc::from(tr!("Your identity couldn't be reset: {reason}", reason = err)))));
        }
    }
}

/// Whether the identity was replaced; not if the user cancelled in time.
async fn reset(ctx: &Ctx, client: &Client, mut answers: mpsc::UnboundedReceiver<Answer>) -> Result<bool, RecoveryError> {
    let before = master_key(client).await;
    let Some(handle) = client.encryption().recovery().reset_identity().await? else { return Ok(true) };
    match handle.auth_type() {
        CrossSigningResetAuthType::OAuth(oauth) => {
            approve(ctx, &handle, oauth.approval_url.as_str(), oauth.as_auth_data(), &mut answers).await?;
        }
        CrossSigningResetAuthType::Uiaa(uiaa) => match other_stage(uiaa) {
            None => password(ctx, client, &handle, uiaa, &mut answers).await?,
            // Without a password (single sign-on accounts), the server's own page for the stage
            // authenticates the session, and any request naming the session then passes.
            Some(stage) => {
                let url = fallback_url(client.homeserver(), stage.as_str(), uiaa.session());
                let auth = AuthData::fallback_acknowledgement(uiaa.session().to_owned());
                approve(ctx, &handle, url.as_str(), auth, &mut answers).await?;
            }
        },
    }
    // A cancelled reset ends without an error too, and cancelling can come too late.
    Ok(master_key(client).await != before)
}

/// The stage to authenticate with in the browser, if the server doesn't take the password alone.
fn other_stage(uiaa: &UiaaCrossSigningResetInfo) -> Option<AuthType> {
    let flows = &uiaa.auth_info().flows;
    if flows.iter().any(|flow| flow.stages == [AuthType::Password]) {
        return None;
    }
    flows.iter().find_map(|flow| flow.stages.first()).cloned()
}

async fn password(
    ctx: &Ctx,
    client: &Client,
    handle: &IdentityResetHandle,
    uiaa: &UiaaCrossSigningResetInfo,
    answers: &mut mpsc::UnboundedReceiver<Answer>,
) -> Result<(), RecoveryError> {
    let user = client.user_id().ok_or(matrix_sdk::Error::AuthenticationRequired)?;
    let mut error = None;
    loop {
        show(ctx, Some(IdentityReset::Password { error: error.take() }));
        let Some(Answer::Password(password)) = answers.recv().await else {
            handle.cancel().await;
            return Ok(());
        };
        show(ctx, Some(IdentityReset::Working));
        let auth = uiaa.as_password_auth_data(UserIdentifier::Matrix(user.to_owned().into()), password.to_string());
        match submit(handle, auth, answers).await {
            Err(err) if wrong_password(&err) => error = Some(Arc::from(tr!("That password isn't right. Try again."))),
            result => return result,
        }
    }
}

fn wrong_password(err: &RecoveryError) -> bool {
    let RecoveryError::Sdk(err) = err else { return false };
    err.as_uiaa_response().is_some_and(|info| info.auth_error.is_some())
        || matches!(err.client_api_error_kind(), Some(ErrorKind::Forbidden))
}

/// Sends the user to `url` and retries until they approved the reset there.
async fn approve(
    ctx: &Ctx,
    handle: &IdentityResetHandle,
    url: &str,
    auth: AuthData,
    answers: &mut mpsc::UnboundedReceiver<Answer>,
) -> Result<(), RecoveryError> {
    show(ctx, Some(IdentityReset::Approve { url: Arc::from(url) }));
    loop {
        match submit(handle, auth.clone(), answers).await {
            // The SDK gives up after two minutes; the user may take longer.
            Err(RecoveryError::Sdk(matrix_sdk::Error::Timeout)) => {}
            result => return result,
        }
    }
}

/// Completes the reset with `auth`, letting the user cancel until the server accepted it.
async fn submit(
    handle: &IdentityResetHandle,
    auth: AuthData,
    answers: &mut mpsc::UnboundedReceiver<Answer>,
) -> Result<(), RecoveryError> {
    let mut reset = pin!(handle.reset(auth));
    let mut cancelled = false;
    loop {
        tokio::select! {
            result = &mut reset => return result,
            answer = answers.recv(), if !cancelled => {
                cancelled = !matches!(answer, Some(Answer::Password(_)));
                if cancelled {
                    handle.cancel().await;
                }
            }
        }
    }
}

async fn master_key(client: &Client) -> Option<String> {
    let identity = client.encryption().get_user_identity(client.user_id()?).await.ok()??;
    identity.master_key().get_first_key().map(|key| key.to_base64())
}

fn fallback_url(mut url: url::Url, stage: &str, session: &str) -> url::Url {
    url.path_segments_mut().expect("a homeserver URL has a host").pop_if_empty()
        .extend(["_matrix", "client", "v3", "auth", stage, "fallback", "web"]);
    url.query_pairs_mut().append_pair("session", session);
    url
}

#[test]
fn fallback_keeps_the_homeserver_base_path() {
    for base in ["https://example.org/hs", "https://example.org/hs/"] {
        let url = fallback_url(base.parse().unwrap(), "m.login.sso", "a+b");
        assert_eq!(url.as_str(), "https://example.org/hs/_matrix/client/v3/auth/m.login.sso/fallback/web?session=a%2Bb");
    }
}
