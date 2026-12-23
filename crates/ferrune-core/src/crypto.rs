//! Device trust, recovery (secret storage + key backup) and interactive SAS verification.

use std::sync::{Arc, Mutex};

use futures_util::{
    FutureExt, StreamExt,
    future::{BoxFuture, Shared},
};
use matrix_sdk::{
    Client,
    encryption::{
        VerificationState,
        backups::BackupState,
        recovery::RecoveryState,
        verification::{SasState, SasVerification, VerificationRequest, VerificationRequestState},
    },
    ruma::{
        DeviceId, UserId,
        events::{
            key::verification::{VerificationMethod, request::ToDeviceKeyVerificationRequestEvent},
            room::message::{MessageType, OriginalSyncRoomMessageEvent},
        },
    },
};
use tracing::warn;

use crate::{
    Command, Event, Zeroizing,
    engine::{Ctx, Task},
    vm::{DeviceTrust, Recovery, Security, Verification},
};

/// QR code verification and identity reset.
#[derive(Debug)]
pub enum CryptoRequest {}

/// What the engine answers.
#[derive(Debug)]
pub enum CryptoUpdate {}

#[derive(Default)]
struct Flow {
    request: Option<VerificationRequest>,
    sas: Option<SasVerification>,
}

pub(crate) struct Crypto {
    ctx: Arc<Ctx>,
    client: Client,
    flow: Arc<Mutex<Flow>>,
    /// Resolves once the SDK's post-login E2EE setup (cross-signing bootstrap, backup resume and
    /// automatic backup creation) has finished. Commands wait for it: enabling recovery while
    /// that setup is still creating a backup would create a second backup version, leaving the
    /// recovery key stored for one and the server's latest backup the other.
    setup: Shared<BoxFuture<'static, ()>>,
    _tasks: Vec<Task>,
}

impl Crypto {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let flow = Arc::new(Mutex::new(Flow::default()));
        listen_for_requests(&ctx, &client, &flow);
        let tasks = vec![watch_security(ctx.clone(), client.clone())];
        let encryption = client.encryption();
        let setup = async move { encryption.wait_for_e2ee_initialization_tasks().await }.boxed().shared();
        Self { ctx, client, flow, setup, _tasks: tasks }
    }

    pub fn request(&self, request: CryptoRequest) {
        match request {}
    }

    pub fn handle(&self, command: Command) {
        let ctx = self.ctx.clone();
        let client = self.client.clone();
        let flow = self.flow.clone();
        let setup = self.setup.clone();
        ctx.tasks().spawn(async move {
            setup.await;
            if let Err(err) = run(&ctx, &client, &flow, command).await {
                ctx.error("Encryption", err);
            }
        });
    }
}

async fn run(ctx: &Arc<Ctx>, client: &Client, flow: &Arc<Mutex<Flow>>, command: Command) -> Result<(), String> {
    let encryption = client.encryption();
    let recovery = encryption.recovery();
    let request = || flow.lock().unwrap_or_else(|e| e.into_inner()).request.clone();
    let sas = || flow.lock().unwrap_or_else(|e| e.into_inner()).sas.clone();
    match command {
        Command::Recover(key) => {
            recovery.recover(key.trim()).await.map_err(|e| e.to_string())?;
            ctx.emit(Event::Notice("This device is now verified.".into()));
        }
        Command::EnableRecovery => {
            let key = recovery.enable().wait_for_backups_to_upload().await.map_err(|e| e.to_string())?;
            ctx.emit(Event::RecoveryKey(Zeroizing::new(key)));
        }
        Command::ResetRecoveryKey => {
            let key = recovery.reset_key().await.map_err(|e| e.to_string())?;
            ctx.emit(Event::RecoveryKey(Zeroizing::new(key)));
        }
        Command::VerifyThisDevice | Command::VerifyUser(_) => {
            let user = match &command {
                Command::VerifyUser(user) => UserId::parse(&**user).map_err(|e| e.to_string())?,
                _ => client.user_id().ok_or("not logged in")?.to_owned(),
            };
            let identity = encryption
                .get_user_identity(&user)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("This user hasn't set up cross-signing")?;
            let request =
                identity.request_verification_with_methods(vec![VerificationMethod::SasV1]).await.map_err(|e| e.to_string())?;
            ctx.emit(Event::Verification(Some(Verification::Waiting)));
            track_request(ctx.clone(), flow.clone(), request);
        }
        Command::VerifyDevice(device) => {
            let user = client.user_id().ok_or("not logged in")?;
            let device = encryption
                .get_device(user, <&DeviceId>::from(&*device))
                .await
                .map_err(|e| e.to_string())?
                .ok_or("This session has no encryption keys yet")?;
            let request =
                device.request_verification_with_methods(vec![VerificationMethod::SasV1]).await.map_err(|e| e.to_string())?;
            ctx.emit(Event::Verification(Some(Verification::Waiting)));
            track_request(ctx.clone(), flow.clone(), request);
        }
        Command::AcceptVerification => {
            let request = request().ok_or("No verification to accept")?;
            request.accept_with_methods(vec![VerificationMethod::SasV1]).await.map_err(|e| e.to_string())?;
            ctx.emit(Event::Verification(Some(Verification::Ready)));
        }
        Command::ConfirmEmoji => {
            sas().ok_or("No emoji to confirm")?.confirm().await.map_err(|e| e.to_string())?;
        }
        Command::RejectEmoji => {
            sas().ok_or("No emoji to reject")?.mismatch().await.map_err(|e| e.to_string())?;
        }
        Command::CancelVerification => {
            if let Some(sas) = sas().filter(|s| !s.is_done() && !s.is_cancelled()) {
                sas.cancel().await.map_err(|e| e.to_string())?;
            } else if let Some(request) = request().filter(|r| !r.is_done() && !r.is_cancelled()) {
                request.cancel().await.map_err(|e| e.to_string())?;
            }
            ctx.emit(Event::Verification(None));
        }
        command => warn!("not an encryption command: {command:?}"),
    }
    Ok(())
}

fn listen_for_requests(ctx: &Arc<Ctx>, client: &Client, flow: &Arc<Mutex<Flow>>) {
    let (c, f) = (Arc::downgrade(ctx), Arc::downgrade(flow));
    client.add_event_handler(move |event: ToDeviceKeyVerificationRequestEvent, client: Client| {
        let (ctx, flow) = (c.upgrade(), f.upgrade());
        async move {
            if let (Some(ctx), Some(flow)) = (ctx, flow) {
                incoming(ctx, flow, client, &event.sender, event.content.transaction_id.as_str()).await;
            }
        }
    });
    let (c, f) = (Arc::downgrade(ctx), Arc::downgrade(flow));
    client.add_event_handler(move |event: OriginalSyncRoomMessageEvent, client: Client| {
        let (ctx, flow) = (c.upgrade(), f.upgrade());
        async move {
            if let (Some(ctx), Some(flow), MessageType::VerificationRequest(_)) = (ctx, flow, &event.content.msgtype) {
                incoming(ctx, flow, client, &event.sender, event.event_id.as_str()).await;
            }
        }
    });
}

async fn incoming(ctx: Arc<Ctx>, flow: Arc<Mutex<Flow>>, client: Client, sender: &UserId, flow_id: &str) {
    let Some(request) = client.encryption().get_verification_request(sender, flow_id).await else { return };
    let VerificationRequestState::Requested { other_device_data, .. } = request.state() else { return };
    let busy = flow.lock().unwrap_or_else(|e| e.into_inner()).request.as_ref().is_some_and(|r| !r.is_done() && !r.is_cancelled());
    if busy {
        request.cancel().await.ok();
        return;
    }
    ctx.emit(Event::Verification(Some(Verification::Incoming {
        flow: Arc::from(flow_id),
        user: Arc::from(sender.as_str()),
        device: Arc::from(other_device_data.device_id().as_str()),
        device_name: other_device_data.display_name().map(Arc::from),
    })));
    track_request(ctx, flow, request);
}

fn track_request(ctx: Arc<Ctx>, flow: Arc<Mutex<Flow>>, request: VerificationRequest) {
    {
        let mut guard = flow.lock().unwrap_or_else(|e| e.into_inner());
        guard.request = Some(request.clone());
        guard.sas = None;
    }
    ctx.tasks().spawn(async move {
        let mut changes = request.changes();
        while let Some(state) = changes.next().await {
            match state {
                VerificationRequestState::Ready { .. } if request.we_started() => match request.start_sas().await {
                    Ok(Some(sas)) => track_sas(ctx.clone(), flow.clone(), sas),
                    Ok(None) => ctx.emit(Event::Verification(Some(Verification::Cancelled("The other device can't compare emoji".into())))),
                    Err(err) => ctx.error("Verification", err),
                },
                VerificationRequestState::Transitioned { verification } => {
                    // SAS flows we start are tracked from `start_sas` above.
                    if let Some(sas) = verification.sas().filter(|sas| !sas.we_started()) {
                        if let Err(err) = sas.accept().await {
                            ctx.error("Verification", err);
                            return;
                        }
                        track_sas(ctx.clone(), flow.clone(), sas);
                    }
                }
                VerificationRequestState::Cancelled(info) => {
                    ctx.emit(Event::Verification(Some(Verification::Cancelled(Arc::from(info.reason())))));
                    return;
                }
                VerificationRequestState::Done => return,
                _ => {}
            }
        }
    });
}

fn track_sas(ctx: Arc<Ctx>, flow: Arc<Mutex<Flow>>, sas: SasVerification) {
    flow.lock().unwrap_or_else(|e| e.into_inner()).sas = Some(sas.clone());
    ctx.tasks().spawn(async move {
        let mut changes = sas.changes();
        while let Some(state) = changes.next().await {
            let update = match state {
                SasState::KeysExchanged { emojis: Some(emojis), .. } => Verification::Emoji(
                    emojis.emojis.iter().map(|e| (Arc::from(e.symbol), Arc::from(e.description))).collect(),
                ),
                SasState::KeysExchanged { emojis: None, .. } => {
                    Verification::Cancelled("The other device can't compare emoji".into())
                }
                SasState::Confirmed => Verification::Confirming,
                SasState::Done { .. } => Verification::Done,
                SasState::Cancelled(info) => Verification::Cancelled(Arc::from(info.reason())),
                _ => continue,
            };
            let finished = matches!(update, Verification::Done | Verification::Cancelled(_));
            ctx.emit(Event::Verification(Some(update)));
            if finished {
                return;
            }
        }
    });
}

fn watch_security(ctx: Arc<Ctx>, client: Client) -> Task {
    ctx.tasks().task(async move {
        let encryption = client.encryption();
        let mut trust = encryption.verification_state();
        let mut recovery = std::pin::pin!(encryption.recovery().state_stream());
        let mut backups = std::pin::pin!(encryption.backups().state_stream());
        let mut security = Security::default();
        let mut last = None;
        loop {
            tokio::select! {
                Some(state) = trust.next() => {
                    security.trust = match state {
                        VerificationState::Unknown => DeviceTrust::Unknown,
                        VerificationState::Verified => DeviceTrust::Verified,
                        VerificationState::Unverified => DeviceTrust::Unverified,
                    };
                    security.has_other_devices = has_other_devices(&client).await;
                }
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
                else => break,
            }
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
