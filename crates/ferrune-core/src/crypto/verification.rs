//! Interactive verification of another device or user, by QR code or by emoji.
//!
//! One task owns a verification from request to result. It alone acts on the SDK's objects, and
//! hears their changes, the user's answers and what the camera saw through one `select!`. Showing
//! our code, scanning theirs and comparing emoji therefore can't race: whichever is picked first,
//! on either side, moves the [`State`] on and drops what the others were doing.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use ferrune_l10n::{Msg, msg, tr};
use ferrune_call::{CallError, QrScanner, VideoFeed};
use futures_util::{
    StreamExt,
    stream::{self, BoxStream},
};
use matrix_sdk::{
    Client, Error,
    encryption::verification::{
        CancelInfo, QrVerification, QrVerificationData, QrVerificationState, SasState, SasVerification, ScanError,
        Verification as Method, VerificationRequest, VerificationRequestState,
    },
    ruma::{
        DeviceId, TransactionId, UserId,
        api::client::to_device::send_event_to_device,
        events::{
            AnyToDeviceEventContent,
            dummy::ToDeviceDummyEventContent,
            key::verification::{VerificationMethod, cancel::CancelCode, request::ToDeviceKeyVerificationRequestEvent},
            room::message::{MessageType, OriginalSyncRoomMessageEvent},
        },
        profile::DisplayName,
        serde::Raw,
    },
};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use super::Setup;
use crate::{
    Event,
    engine::{Ctx, Task},
    problem::{Problem, problem},
    vm::{ScanCamera, Verification, VerificationPeer, VerificationStage as Stage},
};

const METHODS: [VerificationMethod; 4] = [
    VerificationMethod::SasV1,
    VerificationMethod::QrCodeShowV1,
    VerificationMethod::QrCodeScanV1,
    VerificationMethod::ReciprocateV1,
];

const MISMATCH: Msg = msg!(
    "The two sides don't match, so this verification isn't secure. Someone may be intercepting your connection, or one of the devices or homeservers may be compromised."
);

/// The names the specification gives the emoji of a verification, by their number.
const EMOJI: [Msg; 64] = [
    msg!(ctx: "emoji", "Dog"),
    msg!(ctx: "emoji", "Cat"),
    msg!(ctx: "emoji", "Lion"),
    msg!(ctx: "emoji", "Horse"),
    msg!(ctx: "emoji", "Unicorn"),
    msg!(ctx: "emoji", "Pig"),
    msg!(ctx: "emoji", "Elephant"),
    msg!(ctx: "emoji", "Rabbit"),
    msg!(ctx: "emoji", "Panda"),
    msg!(ctx: "emoji", "Rooster"),
    msg!(ctx: "emoji", "Penguin"),
    msg!(ctx: "emoji", "Turtle"),
    msg!(ctx: "emoji", "Fish"),
    msg!(ctx: "emoji", "Octopus"),
    msg!(ctx: "emoji", "Butterfly"),
    msg!(ctx: "emoji", "Flower"),
    msg!(ctx: "emoji", "Tree"),
    msg!(ctx: "emoji", "Cactus"),
    msg!(ctx: "emoji", "Mushroom"),
    msg!(ctx: "emoji", "Globe"),
    msg!(ctx: "emoji", "Moon"),
    msg!(ctx: "emoji", "Cloud"),
    msg!(ctx: "emoji", "Fire"),
    msg!(ctx: "emoji", "Banana"),
    msg!(ctx: "emoji", "Apple"),
    msg!(ctx: "emoji", "Strawberry"),
    msg!(ctx: "emoji", "Corn"),
    msg!(ctx: "emoji", "Pizza"),
    msg!(ctx: "emoji", "Cake"),
    msg!(ctx: "emoji", "Heart"),
    msg!(ctx: "emoji", "Smiley"),
    msg!(ctx: "emoji", "Robot"),
    msg!(ctx: "emoji", "Hat"),
    msg!(ctx: "emoji", "Glasses"),
    msg!(ctx: "emoji", "Spanner"),
    msg!(ctx: "emoji", "Santa"),
    msg!(ctx: "emoji", "Thumbs Up"),
    msg!(ctx: "emoji", "Umbrella"),
    msg!(ctx: "emoji", "Hourglass"),
    msg!(ctx: "emoji", "Clock"),
    msg!(ctx: "emoji", "Gift"),
    msg!(ctx: "emoji", "Light Bulb"),
    msg!(ctx: "emoji", "Book"),
    msg!(ctx: "emoji", "Pencil"),
    msg!(ctx: "emoji", "Paperclip"),
    msg!(ctx: "emoji", "Scissors"),
    msg!(ctx: "emoji", "Lock"),
    msg!(ctx: "emoji", "Key"),
    msg!(ctx: "emoji", "Hammer"),
    msg!(ctx: "emoji", "Telephone"),
    msg!(ctx: "emoji", "Flag"),
    msg!(ctx: "emoji", "Train"),
    msg!(ctx: "emoji", "Bicycle"),
    msg!(ctx: "emoji", "Aeroplane"),
    msg!(ctx: "emoji", "Rocket"),
    msg!(ctx: "emoji", "Trophy"),
    msg!(ctx: "emoji", "Ball"),
    msg!(ctx: "emoji", "Guitar"),
    msg!(ctx: "emoji", "Trumpet"),
    msg!(ctx: "emoji", "Bell"),
    msg!(ctx: "emoji", "Anchor"),
    msg!(ctx: "emoji", "Headphones"),
    msg!(ctx: "emoji", "Folder"),
    msg!(ctx: "emoji", "Pin"),
];

/// Who to verify with.
#[derive(Debug)]
pub(super) enum Target {
    /// Any other device of ours: the one that answers.
    OwnDevices,
    Device(Arc<str>),
    User(Arc<str>),
}

/// What the user did in the verification dialog.
#[derive(Debug)]
pub(super) enum Answer {
    Accept,
    CompareEmoji,
    Scan,
    StopScanning,
    ScanImage(PathBuf),
    /// Whether the other side shows the green shield.
    Shield(bool),
    /// Whether the emoji match.
    Emoji(bool),
    Cancel,
}

/// Runs one verification at a time: ours, or one somebody asked us for.
pub(super) struct Verifier {
    ctx: Arc<Ctx>,
    client: Client,
    slot: Arc<Slot>,
}

/// Answers for the running verification; closed once it ended.
#[derive(Default)]
struct Slot(Mutex<Option<mpsc::UnboundedSender<Answer>>>);

impl Slot {
    /// Claims the slot for a new verification, unless one is running.
    fn claim(&self) -> Option<mpsc::UnboundedReceiver<Answer>> {
        let mut slot = self.0.lock().expect("verification lock");
        if slot.as_ref().is_some_and(|answers| !answers.is_closed()) {
            return None;
        }
        let (answers, inbox) = mpsc::unbounded_channel();
        *slot = Some(answers);
        Some(inbox)
    }
}

impl Verifier {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let slot = Arc::default();
        listen_for_requests(&ctx, &client, &slot);
        Self { ctx, client, slot }
    }

    pub fn answer(&self, answer: Answer) {
        if let Some(answers) = &*self.slot.0.lock().expect("verification lock") {
            answers.send(answer).ok();
        }
    }

    /// Asks `target` to verify.
    pub fn verify(&self, target: Target, setup: Setup) {
        let failed = msg!("Couldn't start the verification");
        let Some(mut answers) = self.slot.claim() else {
            return self.ctx.error(failed, problem!(tr!("finish the one in progress first")));
        };
        let (ctx, client) = (self.ctx.clone(), self.client.clone());
        ctx.tasks().spawn(async move {
            let peer = match &target {
                Target::User(user) => match UserId::parse(&**user) {
                    Ok(user) => peer(&client, &user, None).await,
                    Err(err) => return ctx.error(failed, err),
                },
                Target::OwnDevices | Target::Device(_) => own_peer(&client),
            };
            show(&ctx, &peer, Stage::Waiting);
            let mut request = std::pin::pin!(async {
                setup.await;
                request(&client, target).await
            });
            let requested = tokio::select! {
                requested = &mut request => requested,
                // Nothing but cancelling can be answered before the request is out.
                _ = answers.recv() => {
                    answers.close();
                    ctx.emit(Event::Verification(None));
                    if let Ok(request) = request.await {
                        request.cancel().await.ok();
                    }
                    return;
                }
            };
            match requested {
                Ok(request) => Flow::new(ctx, client.clone(), peer, request).run(answers).await,
                Err(err) => {
                    ctx.emit(Event::Verification(None));
                    ctx.error(failed, err);
                }
            }
        });
    }
}

async fn request(client: &Client, target: Target) -> Result<VerificationRequest, Problem> {
    let encryption = client.encryption();
    let own = client.user_id().ok_or_else(|| problem!(tr!("not logged in")))?;
    let user = match target {
        Target::Device(device) => {
            let device = encryption
                .get_device(own, <&DeviceId>::from(&*device))
                .await?
                .ok_or_else(|| problem!(tr!("this session has no encryption keys yet")))?;
            return Ok(device.request_verification_with_methods(METHODS.to_vec()).await?);
        }
        Target::OwnDevices => own.to_owned(),
        Target::User(user) => UserId::parse(&*user)?,
    };
    // Asks the server for someone we share no encrypted room with.
    let identity = match encryption.get_user_identity(&user).await? {
        Some(identity) => Some(identity),
        None => encryption.request_user_identity(&user).await?,
    };
    let identity = identity.ok_or_else(|| problem!(tr!("this user hasn't set up encryption yet")))?;
    Ok(identity.request_verification_with_methods(METHODS.to_vec()).await?)
}

fn own_peer(client: &Client) -> VerificationPeer {
    let user: Arc<str> = client.user_id().map_or("", UserId::as_str).into();
    VerificationPeer { name: user.clone(), user, own: true }
}

/// Who `user` is, by their name in the room the verification happens in or from their profile.
async fn peer(client: &Client, user: &UserId, request: Option<&VerificationRequest>) -> VerificationPeer {
    if client.user_id() == Some(user) {
        return own_peer(client);
    }
    let room = match request.and_then(|request| request.room_id()) {
        Some(room) => client.get_room(room),
        None => client.get_dm_room(user),
    };
    let member = match room {
        Some(room) => room.get_member_no_sync(user).await.ok().flatten(),
        None => None,
    };
    let name = match member {
        Some(member) => Arc::from(member.name()),
        None => match client.account().fetch_user_profile_of(user).await {
            Ok(profile) => {
                profile.get_static::<DisplayName>().ok().flatten().map_or_else(|| user.localpart().into(), Arc::from)
            }
            Err(_) => user.localpart().into(),
        },
    };
    VerificationPeer { user: user.as_str().into(), name, own: false }
}

fn show(ctx: &Ctx, peer: &VerificationPeer, stage: Stage) {
    ctx.emit(Event::Verification(Some(Verification { peer: peer.clone(), stage })));
}

fn listen_for_requests(ctx: &Arc<Ctx>, client: &Client, slot: &Arc<Slot>) {
    let (c, s) = (Arc::downgrade(ctx), Arc::downgrade(slot));
    client.add_event_handler(move |event: ToDeviceKeyVerificationRequestEvent, client: Client| {
        let (ctx, slot) = (c.upgrade(), s.upgrade());
        async move {
            if let (Some(ctx), Some(slot)) = (ctx, slot) {
                incoming(ctx, &slot, client, &event.sender, event.content.transaction_id.as_str()).await;
            }
        }
    });
    let (c, s) = (Arc::downgrade(ctx), Arc::downgrade(slot));
    client.add_event_handler(move |event: OriginalSyncRoomMessageEvent, client: Client| {
        let (ctx, slot) = (c.upgrade(), s.upgrade());
        async move {
            if let (Some(ctx), Some(slot), MessageType::VerificationRequest(_)) = (ctx, slot, &event.content.msgtype) {
                incoming(ctx, &slot, client, &event.sender, event.event_id.as_str()).await;
            }
        }
    });
}

async fn incoming(ctx: Arc<Ctx>, slot: &Slot, client: Client, sender: &UserId, flow_id: &str) {
    let Some(request) = client.encryption().get_verification_request(sender, flow_id).await else { return };
    if !matches!(request.state(), VerificationRequestState::Requested { .. }) {
        return;
    }
    let Some(answers) = slot.claim() else {
        request.cancel().await.ok();
        return;
    };
    ctx.tasks().spawn(async move {
        let peer = peer(&client, request.other_user_id(), Some(&request)).await;
        Flow::new(ctx, client, peer, request).run(answers).await;
    });
}

/// Where a verification is.
enum State {
    /// One side hasn't accepted the request yet.
    Requested,
    /// Both sides accepted and either may pick a method. `code` is ours, for them to scan.
    Choosing { code: Option<QrVerification>, scan: bool, emoji: bool, scanning: Option<Scanning> },
    /// One side scanned the other's code.
    Scanned(QrVerification),
    Comparing(SasVerification),
}

/// The search for their code.
struct Scanning {
    camera: ScanCamera,
    hint: Option<Arc<str>>,
    /// Holds the camera.
    _task: Task,
}

/// What the camera or a picture gave us.
enum Scan {
    Live(VideoFeed),
    Code(Vec<u8>),
    CameraFailed(CallError),
    /// A picture without a readable code.
    NoCode(Problem),
}

/// Progress of the method in use.
enum Progress {
    Qr(QrVerificationState),
    Sas(SasState),
}

/// How a verification ended.
enum End {
    /// Nothing to tell the user.
    Quietly,
    /// The user cancelled it.
    ByUser,
    Showing(Stage),
    /// We give up: cancel it for the other side too.
    Cancelling(Arc<str>),
}

type Step = Result<Option<End>, Error>;

struct Flow {
    ctx: Arc<Ctx>,
    client: Client,
    peer: VerificationPeer,
    request: VerificationRequest,
    state: State,
    /// Changes of the method in use: our code while it's on screen, theirs once scanned, or the
    /// emoji.
    progress: BoxStream<'static, Progress>,
    scans: (mpsc::UnboundedSender<Scan>, mpsc::UnboundedReceiver<Scan>),
}

impl Flow {
    fn new(ctx: Arc<Ctx>, client: Client, peer: VerificationPeer, request: VerificationRequest) -> Self {
        let progress = stream::pending().boxed();
        Self { ctx, client, peer, request, state: State::Requested, progress, scans: mpsc::unbounded_channel() }
    }

    /// Gets the SDK to send its replies to what the other side just did. It queues them while it
    /// handles a sync response and sends them around encryption syncs. Verifications with other
    /// users arrive in a room, over the room list's connection, while the encryption sync may
    /// wait for another half a minute; an empty message to ourselves ends that wait.
    fn flush(&self) {
        if self.request.room_id().is_none() {
            return;
        }
        let client = self.client.clone();
        self.ctx.tasks().spawn(async move {
            let (Some(user), Some(device)) = (client.user_id(), client.device_id()) else { return };
            let content = AnyToDeviceEventContent::Dummy(ToDeviceDummyEventContent::new());
            let content = Raw::new(&content).expect("an empty event serializes").cast_unchecked();
            let to = BTreeMap::from([(user.to_owned(), BTreeMap::from([(device.to_owned().into(), content)]))]);
            let request = send_event_to_device::v3::Request::new_raw("m.dummy".into(), TransactionId::new(), to);
            if let Err(err) = client.send(request).await {
                warn!("the verification may take a while: {err}");
            }
        });
    }

    fn show(&self, stage: Stage) {
        show(&self.ctx, &self.peer, stage);
    }

    async fn run(mut self, mut answers: mpsc::UnboundedReceiver<Answer>) {
        // Subscribed before reading the current state, so no change falls between; a state seen
        // twice is harmless.
        let mut changes = self.request.changes();
        let mut step = self.requested(self.request.state()).await;
        let end = loop {
            match step {
                Ok(None) => {}
                Ok(Some(end)) => break end,
                Err(err) => {
                    warn!("verification failed: {err}");
                    break End::Cancelling(Arc::from(tr!("Something went wrong: {reason}", reason = err)));
                }
            }
            step = tokio::select! {
                Some(state) = changes.next() => self.requested(state).await,
                Some(progress) = self.progress.next() => {
                    self.flush();
                    self.progressed(progress).await
                }
                Some(scan) = self.scans.1.recv() => self.scanned(scan).await,
                answer = answers.recv() => self.answered(answer.unwrap_or(Answer::Cancel)).await,
            };
        };
        // Free for the next verification before the user can ask for one.
        answers.close();
        match end {
            End::Quietly => self.ctx.emit(Event::Verification(None)),
            End::ByUser => {
                // The dialog closes at once; telling the other side can take a while.
                self.ctx.emit(Event::Verification(None));
                self.cancel().await;
            }
            End::Showing(stage) => self.show(stage),
            End::Cancelling(reason) => {
                self.show(Stage::Cancelled(reason));
                self.cancel().await;
            }
        }
    }

    /// Cancels for the other side, best effort: it also times out by itself.
    async fn cancel(self) {
        let result = match &self.state {
            // Cancelling the method cancels the request with it.
            State::Comparing(sas) if !sas.is_done() && !sas.is_cancelled() => sas.cancel().await,
            State::Scanned(qr) if !qr.is_done() && !qr.is_cancelled() => qr.cancel().await,
            _ => self.request.cancel().await,
        };
        if let Err(err) = result {
            warn!("couldn't tell the other side about the cancelled verification: {err}");
        }
    }

    async fn requested(&mut self, state: VerificationRequestState) -> Step {
        match state {
            VerificationRequestState::Created { .. } => self.show(Stage::Waiting),
            VerificationRequestState::Requested { other_device_data, .. } => self.show(Stage::Incoming {
                device: Arc::from(other_device_data.device_id().as_str()),
                device_name: other_device_data.display_name().map(Arc::from),
            }),
            VerificationRequestState::Ready { their_methods, .. } if matches!(self.state, State::Requested) => {
                return self.ready(&their_methods).await;
            }
            // They picked emoji (a start of our own is `Created`). Too late once a code was
            // scanned: the SDK cancels the verification then.
            VerificationRequestState::Transitioned { verification: Method::SasV1(sas) }
                if matches!(sas.state(), SasState::Started { .. }) && !matches!(self.state, State::Scanned(_)) =>
            {
                sas.accept().await?;
                self.compare(sas);
            }
            VerificationRequestState::Cancelled(info) => return Ok(Some(self.cancelled(&info))),
            // The method reports when it is done, which can be later than the request.
            _ => {}
        }
        Ok(None)
    }

    /// Both sides accepted: offer what both can do.
    async fn ready(&mut self, theirs: &[VerificationMethod]) -> Step {
        let emoji = theirs.contains(&VerificationMethod::SasV1);
        let reciprocate = theirs.contains(&VerificationMethod::ReciprocateV1);
        let scan = reciprocate && theirs.contains(&VerificationMethod::QrCodeShowV1);
        let code = if reciprocate { self.request.generate_qr_code().await? } else { None };
        if code.is_none() && !scan {
            if !emoji {
                return Ok(Some(End::Cancelling(tr!("The other side supports no way to verify that Ferrune knows.").into())));
            }
            // Nothing to choose. The side that asked starts, so that both don't.
            if self.request.we_started() {
                return self.start_emoji().await;
            }
        }
        if let Some(code) = &code {
            self.follow_qr(code);
        }
        self.state = State::Choosing { code, scan, emoji, scanning: None };
        self.show_choice()
    }

    /// Shows the choice of method, or the scanner over it.
    fn show_choice(&self) -> Step {
        let State::Choosing { code, scan, emoji, scanning } = &self.state else { return Ok(None) };
        self.show(match scanning {
            Some(scanning) => Stage::Scanning { camera: scanning.camera.clone(), hint: scanning.hint.clone() },
            None => {
                let code = code.as_ref().map(QrVerification::to_qr_code).transpose();
                let code = code.map_err(|err| Error::UnknownError(Box::new(err)))?.map(Into::into);
                Stage::Choose { code, scan: *scan, emoji: *emoji }
            }
        });
        Ok(None)
    }

    async fn start_emoji(&mut self) -> Step {
        self.show(Stage::Ready);
        match self.request.start_sas().await? {
            Some(sas) => {
                self.compare(sas);
                Ok(None)
            }
            // The request moved on meanwhile; its change says where to.
            None => Ok(None),
        }
    }

    fn compare(&mut self, sas: SasVerification) {
        let changes = sas.changes();
        self.progress = stream::iter([sas.state()]).chain(changes).map(Progress::Sas).boxed();
        self.state = State::Comparing(sas);
        self.show(Stage::Ready);
    }

    fn follow_qr(&mut self, qr: &QrVerification) {
        let changes = qr.changes();
        self.progress = stream::iter([qr.state()]).chain(changes).map(Progress::Qr).boxed();
    }

    async fn progressed(&mut self, progress: Progress) -> Step {
        let stage = match progress {
            Progress::Qr(QrVerificationState::Started) => return Ok(None),
            Progress::Qr(QrVerificationState::Scanned) => {
                // They scanned our code, whatever we were doing meanwhile.
                if let State::Choosing { code, .. } = &mut self.state
                    && let Some(code) = code.take()
                {
                    self.state = State::Scanned(code);
                }
                Stage::Scanned
            }
            Progress::Qr(QrVerificationState::Reciprocated) => Stage::Reciprocated,
            Progress::Qr(QrVerificationState::Confirmed) | Progress::Sas(SasState::Confirmed) => Stage::Confirming,
            Progress::Qr(QrVerificationState::Done { .. }) | Progress::Sas(SasState::Done { .. }) => {
                return Ok(Some(End::Showing(Stage::Done)));
            }
            Progress::Qr(QrVerificationState::Cancelled(info)) | Progress::Sas(SasState::Cancelled(info)) => {
                return Ok(Some(self.cancelled(&info)));
            }
            Progress::Sas(SasState::KeysExchanged { emojis: Some(emojis), .. }) => {
                let name = |index: u8| EMOJI[usize::from(index)].tr();
                Stage::Emoji(
                    emojis.emojis.iter().zip(emojis.indices).map(|(e, index)| (Arc::from(e.symbol), Arc::from(name(index)))).collect(),
                )
            }
            Progress::Sas(SasState::KeysExchanged { emojis: None, .. }) => {
                return Ok(Some(End::Cancelling(tr!("The other side can't compare emoji.").into())));
            }
            Progress::Sas(SasState::Created { .. } | SasState::Started { .. } | SasState::Accepted { .. }) => {
                return Ok(None);
            }
        };
        self.show(stage);
        Ok(None)
    }

    async fn answered(&mut self, answer: Answer) -> Step {
        match (answer, &mut self.state) {
            (Answer::Cancel, _) => return Ok(Some(End::ByUser)),
            (Answer::Accept, State::Requested) => {
                self.show(Stage::Ready);
                self.request.accept_with_methods(METHODS.to_vec()).await?;
            }
            (Answer::CompareEmoji, State::Choosing { emoji: true, scanning, .. }) => {
                *scanning = None;
                return self.start_emoji().await;
            }
            (Answer::Scan, State::Choosing { scan: true, scanning, .. }) => {
                let task = self.ctx.tasks().task(scan_camera(self.scans.0.clone()));
                *scanning = Some(Scanning { camera: ScanCamera::Starting, hint: None, _task: task });
                return self.show_choice();
            }
            (Answer::StopScanning, State::Choosing { scanning, .. }) => {
                *scanning = None;
                return self.show_choice();
            }
            (Answer::ScanImage(path), State::Choosing { scan: true, .. }) => {
                let found = self.scans.0.clone();
                self.ctx.tasks().spawn(async move { drop(found.send(scan_image(path).await)) });
            }
            (Answer::Shield(true), State::Scanned(qr)) => qr.confirm().await?,
            (Answer::Shield(false), State::Scanned(_)) => return Ok(Some(End::Cancelling(MISMATCH.tr().into()))),
            (Answer::Emoji(true), State::Comparing(sas)) => sas.confirm().await?,
            (Answer::Emoji(false), State::Comparing(sas)) => sas.mismatch().await?,
            // The verification moved on while the user answered.
            (answer, _) => debug!("too late for {answer:?}"),
        }
        Ok(None)
    }

    async fn scanned(&mut self, scan: Scan) -> Step {
        let State::Choosing { scanning, .. } = &mut self.state else { return Ok(None) };
        match scan {
            Scan::Live(feed) => {
                if let Some(scanning) = scanning {
                    scanning.camera = ScanCamera::Live(feed);
                }
                self.show_choice()
            }
            Scan::CameraFailed(err) => {
                warn!("can't scan with the camera: {err}");
                if let Some(scanning) = scanning {
                    scanning.camera = ScanCamera::Failed(camera_problem(&err));
                }
                self.show_choice()
            }
            Scan::NoCode(reason) => self.hint(reason),
            Scan::Code(code) => {
                let Ok(code) = QrVerificationData::from_bytes(code) else {
                    return self.hint(problem!(tr!("That isn't a verification code. Scan the code the other side shows.")));
                };
                match self.request.scan_qr_code(code).await {
                    Ok(Some(qr)) => {
                        self.follow_qr(&qr);
                        self.state = State::Scanned(qr);
                        Ok(None)
                    }
                    // The request moved on meanwhile; its change says where to.
                    Ok(None) => Ok(None),
                    Err(Error::QrCodeScanError(err)) => match *err {
                        ScanError::KeyMismatch { .. } => Ok(Some(End::Cancelling(MISMATCH.tr().into()))),
                        ScanError::FlowIdMismatch { .. } => {
                            self.hint(problem!(tr!("That code is from another verification. Scan the code shown now.")))
                        }
                        err => {
                            warn!("can't use the scanned code: {err}");
                            self.hint(problem!(tr!("That code can't verify this device. Compare emoji instead.")))
                        }
                    },
                    Err(err) => Err(err),
                }
            }
        }
    }

    /// Tells the user what was wrong with a code or picture; the search goes on. The camera sees
    /// the same wrong code many times a second, which is told once.
    fn hint(&mut self, hint: Problem) -> Step {
        let State::Choosing { scanning: Some(scanning), .. } = &mut self.state else {
            self.ctx.error(msg!("Couldn't scan the code"), hint);
            return Ok(None);
        };
        if scanning.hint.as_deref() == Some(&*hint.shown) {
            return Ok(None);
        }
        scanning.hint = Some(hint.shown.into());
        self.show_choice()
    }

    fn cancelled(&self, info: &CancelInfo) -> End {
        let unanswered = matches!(self.state, State::Requested) && !self.request.we_started();
        let reason = match info.cancel_code() {
            // Another device of ours answered it, or they took back a request we hadn't answered.
            CancelCode::Accepted => return End::Quietly,
            _ if unanswered => return End::Quietly,
            CancelCode::User if info.cancelled_by_us() => tr!("You cancelled the verification.").into(),
            CancelCode::User if self.peer.own => tr!("The verification was cancelled on your other device.").into(),
            CancelCode::User => tr!("{who} cancelled the verification.", who = self.peer.name).into(),
            CancelCode::Timeout => tr!("The verification timed out. Start it again when both sides are ready.").into(),
            CancelCode::KeyMismatch | CancelCode::MismatchedSas | CancelCode::MismatchedCommitment => MISMATCH.tr().into(),
            _ => Arc::from(info.reason()),
        };
        End::Showing(Stage::Cancelled(reason))
    }
}

/// Reports everything the camera reads until dropped.
async fn scan_camera(scans: mpsc::UnboundedSender<Scan>) {
    let result = async {
        let mut scanner = QrScanner::start().await?;
        scans.send(Scan::Live(scanner.feed().clone())).ok();
        loop {
            scans.send(Scan::Code(scanner.next().await?)).ok();
        }
    };
    let result: Result<std::convert::Infallible, CallError> = result.await;
    let Err(err) = result;
    scans.send(Scan::CameraFailed(err)).ok();
}

async fn scan_image(path: PathBuf) -> Scan {
    let read = tokio::task::spawn_blocking(move || {
        let file = std::fs::read(path).map_err(|err| problem!(tr!("The picture couldn't be opened: {reason}", reason = err)))?;
        ferrune_call::read_qr_code(&file).map_err(|_| problem!(tr!("That file isn't a picture Ferrune can read.")))
    });
    match read.await {
        Ok(Ok(Some(code))) => Scan::Code(code),
        Ok(Err(problem)) => Scan::NoCode(problem),
        Ok(Ok(None)) | Err(_) => Scan::NoCode(problem!(tr!("There is no readable QR code in that picture."))),
    }
}

fn camera_problem(err: &CallError) -> Arc<str> {
    match err {
        CallError::NoCamera => tr!("No camera was found.").into(),
        CallError::CameraDenied => {
            tr!("Ferrune isn't allowed to use the camera. You can allow it in your system's privacy settings.").into()
        }
        err => {
            tr!("The camera couldn't be used ({reason}). Check that no other app is using it.", reason = err.text()).into()
        }
    }
}
