//! Device trust, recovery (secret storage + key backup), and the three flows around them, each
//! in its own module: interactive verification, resetting the identity, and warning about
//! contacts whose identity changed.

mod identities;
mod reset;
mod verification;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use ferrune_l10n::{msg, tr};
use futures_util::{
    FutureExt, StreamExt,
    future::{BoxFuture, Shared},
};
use matrix_sdk::{
    Client,
    encryption::{VerificationState, backups::BackupState, recovery::RecoveryState},
};
use tokio::sync::mpsc;
use tracing::warn;

use crate::{
    Command, Event, Zeroizing,
    engine::{Ctx, Task},
    vm::{DeviceTrust, Recovery, Security},
};
pub use identities::IdentityChange;
pub(crate) use identities::watch as watch_identities;
pub use reset::IdentityReset;
use verification::{Answer, Target, Verifier};

/// QR code verification, identity reset and changed identities.
#[derive(Debug)]
pub enum CryptoRequest {
    /// Verify by emoji, once both sides accepted.
    CompareEmoji,
    /// Look for the other side's code with the camera.
    ScanCode,
    /// Back from scanning to the choice of method.
    StopScanning,
    /// Look for the other side's code in this picture file.
    ScanImage(PathBuf),
    /// Whether the other side, which scanned our code, shows the green shield.
    ConfirmShield(bool),

    /// Replace our cryptographic identity, for someone who can't confirm it any more; reported
    /// with [`CryptoUpdate::Reset`], and [`Event::RecoveryKey`] once done.
    ResetIdentity,
    /// The answer to [`IdentityReset::Password`].
    ResetPassword(Zeroizing<String>),
    CancelReset,

    /// Accept a contact's new identity ([`IdentityChange`]).
    AcceptIdentity(Arc<str>),
    /// Stop requiring this contact, whose verified identity changed, to be verified.
    WithdrawVerification(Arc<str>),
}

/// What the engine answers.
#[derive(Debug)]
pub enum CryptoUpdate {
    /// Completion of `Command::Recover`. The corresponding notice or error follows separately.
    RecoveryFinished { success: bool },
    /// Where the identity reset is; `None` once it finished or was cancelled.
    Reset(Option<IdentityReset>),
    /// Members of the open room whose identity changed without the user having acknowledged it.
    Identities { room: Arc<str>, changes: Arc<[IdentityChange]> },
}

/// Resolves once the SDK's post-login E2EE setup (cross-signing bootstrap, backup resume and
/// automatic backup creation) has finished.
type Setup = Shared<BoxFuture<'static, ()>>;

pub(crate) struct Crypto {
    ctx: Arc<Ctx>,
    client: Client,
    verifier: Verifier,
    /// Commands wait for it: enabling recovery while that setup is still creating a backup would
    /// create a second backup version, leaving the recovery key stored for one and the server's
    /// latest backup the other.
    setup: Setup,
    /// Answers for the running identity reset.
    reset: Mutex<Option<mpsc::UnboundedSender<reset::Answer>>>,
    /// Held by the running identity reset: a new one starts after a cancelled one wound down.
    resetting: Arc<tokio::sync::Mutex<()>>,
    _tasks: Vec<Task>,
}

impl Crypto {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let encryption = client.encryption();
        let setup = async move { encryption.wait_for_e2ee_initialization_tasks().await }.boxed().shared();
        let verifier = Verifier::start(ctx.clone(), client.clone());
        let tasks = vec![watch_security(ctx.clone(), client.clone(), setup.clone())];
        Self { ctx, client, verifier, setup, reset: Mutex::default(), resetting: Arc::default(), _tasks: tasks }
    }

    pub fn request(&self, request: CryptoRequest) {
        match request {
            CryptoRequest::CompareEmoji => self.verifier.answer(Answer::CompareEmoji),
            CryptoRequest::ScanCode => self.verifier.answer(Answer::Scan),
            CryptoRequest::StopScanning => self.verifier.answer(Answer::StopScanning),
            CryptoRequest::ScanImage(path) => self.verifier.answer(Answer::ScanImage(path)),
            CryptoRequest::ConfirmShield(seen) => self.verifier.answer(Answer::Shield(seen)),
            CryptoRequest::ResetIdentity => self.reset_identity(),
            CryptoRequest::ResetPassword(password) => self.answer_reset(reset::Answer::Password(password)),
            CryptoRequest::CancelReset => self.answer_reset(reset::Answer::Cancel),
            CryptoRequest::AcceptIdentity(user) => identities::accept(self.ctx.clone(), self.client.clone(), user, false),
            CryptoRequest::WithdrawVerification(user) => {
                identities::accept(self.ctx.clone(), self.client.clone(), user, true)
            }
        }
    }

    pub fn handle(&self, command: Command) {
        let verify = |target| self.verifier.verify(target, self.setup.clone());
        match command {
            Command::VerifyThisDevice => verify(Target::OwnDevices),
            Command::VerifyDevice(device) => verify(Target::Device(device)),
            Command::VerifyUser(user) => verify(Target::User(user)),
            Command::AcceptVerification => self.verifier.answer(Answer::Accept),
            Command::ConfirmEmoji => self.verifier.answer(Answer::Emoji(true)),
            Command::RejectEmoji => self.verifier.answer(Answer::Emoji(false)),
            Command::CancelVerification => self.verifier.answer(Answer::Cancel),
            command => {
                let (ctx, client, setup) = (self.ctx.clone(), self.client.clone(), self.setup.clone());
                ctx.tasks().spawn(async move {
                    setup.await;
                    recovery(&ctx, &client, command).await;
                });
            }
        }
    }

    fn reset_identity(&self) {
        let (answers, inbox) = mpsc::unbounded_channel();
        // Replacing the previous reset's answers cancels it if it still waits for one.
        *self.reset.lock().expect("reset lock") = Some(answers);
        let (ctx, client) = (self.ctx.clone(), self.client.clone());
        let (setup, resetting) = (self.setup.clone(), self.resetting.clone());
        ctx.tasks().spawn(async move {
            let _one = resetting.lock().await;
            setup.await;
            reset::run(&ctx, &client, inbox).await;
        });
    }

    fn answer_reset(&self, answer: reset::Answer) {
        if let Some(answers) = &*self.reset.lock().expect("reset lock") {
            answers.send(answer).ok();
        }
    }
}

async fn recovery(ctx: &Ctx, client: &Client, command: Command) {
    let recovery = client.encryption().recovery();
    let (result, failed) = match command {
        Command::Recover(key) => {
            let result = recovery.recover(key.trim()).await;
            ctx.emit(Event::Crypto(CryptoUpdate::RecoveryFinished { success: result.is_ok() }));
            if result.is_ok() {
                ctx.emit(Event::Notice(tr!("This device is now verified.").into()));
            }
            (result.map(|()| None), msg!("Couldn't use the recovery key"))
        }
        Command::EnableRecovery => {
            (recovery.enable().wait_for_backups_to_upload().await.map(Some), msg!("Couldn't set up recovery"))
        }
        Command::ResetRecoveryKey => (recovery.reset_key().await.map(Some), msg!("Couldn't change the recovery key")),
        command => return warn!("not an encryption command: {command:?}"),
    };
    match result {
        Ok(Some(key)) => ctx.emit(Event::RecoveryKey(Zeroizing::new(key))),
        Ok(None) => {}
        Err(err) => ctx.error(failed, err),
    }
}

fn watch_security(ctx: Arc<Ctx>, client: Client, setup: Setup) -> Task {
    ctx.tasks().task(async move {
        let encryption = client.encryption();
        let mut trust = encryption.verification_state();
        let mut recovery = std::pin::pin!(encryption.recovery().state_stream());
        let mut backups = std::pin::pin!(encryption.backups().state_stream());
        let mut setup = setup.fuse();
        let mut set_up = false;
        let mut security = Security::default();
        let mut last = None;
        loop {
            tokio::select! {
                Some(_) = trust.next() => {}
                Some(state) = recovery.next() => {
                    security.recovery = match state {
                        RecoveryState::Unknown => Recovery::Unknown,
                        RecoveryState::Enabled => Recovery::Enabled,
                        RecoveryState::Disabled => Recovery::Disabled,
                        RecoveryState::Incomplete => Recovery::Incomplete,
                    };
                }
                Some(state) = backups.next() => {
                    security.backup_enabled = matches!(state, Ok(BackupState::Enabled | BackupState::Downloading));
                }
                () = &mut setup, if !set_up => set_up = true,
                else => break,
            }
            security.trust = match trust.get() {
                VerificationState::Verified => DeviceTrust::Verified,
                // A new account's first device is unverified until setup creates its identity.
                VerificationState::Unverified if set_up => DeviceTrust::Unverified,
                VerificationState::Unverified | VerificationState::Unknown => DeviceTrust::Unknown,
            };
            security.has_other_devices = has_other_devices(&client).await;
            if last != Some(security) {
                last = Some(security);
                ctx.emit(Event::Security(security));
            }
        }
    })
}

async fn has_other_devices(client: &Client) -> bool {
    let (Some(user), Some(own_device)) = (client.user_id(), client.device_id()) else { return false };
    match client.encryption().get_user_devices(user).await {
        Ok(devices) => devices.devices().any(|d| d.device_id() != own_device && d.is_cross_signed_by_owner()),
        Err(_) => false,
    }
}
