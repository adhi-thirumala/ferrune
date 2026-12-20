//! UI state and how engine events change it. Everything here runs on the UI thread and only
//! applies ready-made view models; the engine does all I/O.

use std::{cell::Cell, collections::VecDeque, sync::Arc};

use ferrune_core::{
    Command, Engine, Event, ServerInfo, SyncStatus, Zeroizing,
    vm::{
        Account, DeviceTrust, EventRow, ItemKey, Pagination, Recovery, RoomDetails, RoomFilter, RoomSummary, Security,
        TimelineRow, Typing, Verification,
    },
};
use imbl::Vector;
use rune::{TextEdit, Tx, Waker};

use crate::media::Images;

pub struct State {
    pub engine: Option<Engine>,
    /// The appearance the last view was built in, for row builders that only see `&State`.
    pub dark: Cell<bool>,
    pub images: Images,
    pub phase: Phase,
    pub toasts: VecDeque<Toast>,
    next_toast: u64,
}

pub enum Phase {
    Starting,
    Login(Box<Login>),
    Session(Box<Session>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoginStep {
    Server,
    Credentials,
    Browser,
}

pub struct Login {
    pub step: LoginStep,
    pub server: TextEdit,
    pub user: TextEdit,
    pub password: TextEdit,
    pub info: Option<ServerInfo>,
    pub busy: bool,
    pub error: Option<String>,
    /// Why the last session ended, shown once above the form.
    pub notice: Option<String>,
}

impl Login {
    pub fn new(notice: Option<String>) -> Self {
        Self {
            step: LoginStep::Server,
            server: TextEdit::new("matrix.org"),
            user: TextEdit::default(),
            password: TextEdit::default().secure(),
            info: None,
            busy: false,
            error: None,
            notice,
        }
    }
}

pub struct Session {
    pub account: Account,
    pub sync: SyncStatus,
    pub rooms: Vector<Arc<RoomSummary>>,
    pub rooms_version: u64,
    pub room_count: Option<u32>,
    pub filter: RoomFilter,
    pub search: TextEdit,
    pub visible_rooms: Vec<Arc<str>>,
    pub visible_range: (usize, usize),
    pub room_menu: Option<Arc<str>>,
    pub selected: Option<Arc<str>>,
    pub room: Option<RoomView>,
    pub security: Security,
    pub verification: Option<Verification>,
    pub dialog: Option<Dialog>,
    pub account_menu: bool,
}

/// Modal flows layered over the session.
pub enum Dialog {
    /// "Confirm your identity": verify with another device or the recovery key.
    ConfirmIdentity,
    EnterRecoveryKey { key: TextEdit, busy: bool },
    /// A new recovery key to save; shown once.
    SaveRecoveryKey(Zeroizing<String>),
    ConfirmLogout,
}

pub struct RoomView {
    pub id: Arc<str>,
    pub details: Option<RoomDetails>,
    pub items: Vector<Arc<TimelineRow>>,
    pub version: u64,
    pub pagination: Pagination,
    pub typing: Typing,
    pub composer: TextEdit,
    pub mode: ComposerMode,
    pub at_bottom: bool,
    /// The message row under the pointer, which shows its action bar.
    pub hover: Option<Arc<str>>,
    /// The row whose message action menu is open.
    pub menu: Option<Arc<str>>,
    pub typing_sent: bool,
}

pub enum ComposerMode {
    Normal,
    Reply(Arc<TimelineRow>),
    Edit { item: ItemKey, row: Arc<TimelineRow> },
}

pub struct Toast {
    pub id: u64,
    pub text: String,
    pub error: bool,
}

impl State {
    pub fn new(engine: Option<Engine>) -> Self {
        Self {
            engine,
            dark: Cell::new(false),
            images: Images::default(),
            phase: Phase::Starting,
            toasts: VecDeque::new(),
            next_toast: 0,
        }
    }

    pub fn setup(&mut self, waker: Waker) {
        self.images.setup(waker);
    }

    pub fn send(&self, command: Command) {
        if let Some(engine) = &self.engine {
            engine.send(command);
        }
    }

    pub fn session(&self) -> Option<&Session> {
        match &self.phase {
            Phase::Session(session) => Some(session),
            _ => None,
        }
    }

    pub fn session_mut(&mut self) -> Option<&mut Session> {
        match &mut self.phase {
            Phase::Session(session) => Some(session),
            _ => None,
        }
    }

    pub fn room_mut(&mut self) -> Option<&mut RoomView> {
        self.session_mut().and_then(|s| s.room.as_mut())
    }

    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.next_toast += 1;
        self.toasts.push_back(Toast { id: self.next_toast, text: text.into(), error });
        while self.toasts.len() > 3 {
            self.toasts.pop_front();
        }
    }

    pub fn dismiss_toast(&mut self, id: u64) {
        self.toasts.retain(|t| t.id != id);
    }

    pub fn open_room(&mut self, id: Arc<str>) {
        let Some(session) = self.session_mut() else { return };
        if session.selected.as_deref() == Some(&*id) {
            return;
        }
        session.selected = Some(id.clone());
        session.room = Some(RoomView {
            id: id.clone(),
            details: None,
            items: Vector::new(),
            version: 0,
            pagination: Pagination::Idle,
            typing: Typing::default(),
            composer: TextEdit::default(),
            mode: ComposerMode::Normal,
            at_bottom: true,
            hover: None,
            menu: None,
            typing_sent: false,
        });
        self.send(Command::OpenRoom(id));
    }

    pub fn apply(&mut self, event: Event, tx: &mut Tx) {
        match event {
            Event::Restoring => {}
            Event::LoggedOut { reason } => {
                self.images.clear();
                self.phase = Phase::Login(Box::new(Login::new(reason)));
                tx.set_title("Ferrune");
            }
            Event::Server(result) => {
                if let Phase::Login(login) = &mut self.phase {
                    login.busy = false;
                    match result {
                        Ok(info) => {
                            login.info = Some(info);
                            login.step = LoginStep::Credentials;
                            login.error = None;
                            tx.focus("login-user", false);
                        }
                        Err(err) => login.error = Some(err),
                    }
                }
            }
            Event::LoginFailed(err) => {
                if let Phase::Login(login) = &mut self.phase {
                    login.busy = false;
                    if login.step == LoginStep::Browser {
                        login.step = LoginStep::Credentials;
                    }
                    login.error = Some(err);
                }
            }
            Event::OpenUrl(url) => {
                if let Err(err) = tx.open_url(&url) {
                    self.toast(format!("Couldn't open your browser ({err:?}). Open this link: {url}"), true);
                }
            }
            Event::LoggedIn(account) => {
                tx.set_title("Ferrune");
                self.phase = Phase::Session(Box::new(Session {
                    account,
                    sync: SyncStatus::Connecting,
                    rooms: Vector::new(),
                    rooms_version: 0,
                    room_count: None,
                    filter: RoomFilter::All,
                    search: TextEdit::default(),
                    visible_rooms: Vec::new(),
                    visible_range: (0, 20),
                    room_menu: None,
                    selected: None,
                    room: None,
                    security: Security::default(),
                    verification: None,
                    dialog: None,
                    account_menu: false,
                }));
                tx.instant();
            }
            Event::Profile(account) => {
                if let Some(session) = self.session_mut() {
                    session.account = account;
                }
            }
            Event::Sync(status) => {
                if let Some(session) = self.session_mut() {
                    session.sync = status;
                }
            }
            Event::RoomList(diffs) => {
                if let Some(session) = self.session_mut() {
                    for diff in diffs {
                        diff.apply(&mut session.rooms);
                    }
                    session.rooms_version += 1;
                    for command in session.visible_commands() {
                        self.send(command);
                    }
                }
            }
            Event::RoomCount(count) => {
                if let Some(session) = self.session_mut() {
                    session.room_count = count;
                }
            }
            Event::Room(details) => {
                if let Some(session) = self.session_mut() {
                    match (details, &mut session.room) {
                        (Some(details), Some(room)) if *room.id == *details.id => {
                            tx.set_title(format!("{} | Ferrune", details.name));
                            room.details = Some(details);
                        }
                        (None, _) => {
                            session.room = None;
                            session.selected = None;
                        }
                        _ => {}
                    }
                }
            }
            Event::Timeline { room, diffs } => {
                if let Some(view) = self.room_mut().filter(|view| view.id == room) {
                    for diff in diffs {
                        diff.apply(&mut view.items);
                    }
                    view.version += 1;
                    if view.items.len() < 30 && view.pagination == Pagination::Idle {
                        self.send(Command::Paginate);
                    }
                }
            }
            Event::Pagination { room, state } => {
                if let Some(view) = self.room_mut().filter(|view| view.id == room) {
                    view.pagination = state;
                }
            }
            Event::Typing { room, typing } => {
                if let Some(view) = self.room_mut().filter(|view| view.id == room) {
                    view.typing = typing;
                }
            }
            Event::Media { key, size, bytes } => self.images.loaded(key, size, bytes),
            Event::Security(security) => {
                if let Some(session) = self.session_mut() {
                    let newly_unverified = session.security.trust != security.trust
                        && security.trust == DeviceTrust::Unverified
                        && (security.has_other_devices || security.recovery != Recovery::Disabled);
                    session.security = security;
                    if newly_unverified && session.dialog.is_none() {
                        session.dialog = Some(Dialog::ConfirmIdentity);
                    }
                    if matches!(session.dialog, Some(Dialog::ConfirmIdentity | Dialog::EnterRecoveryKey { .. }))
                        && security.trust == DeviceTrust::Verified
                    {
                        session.dialog = None;
                    }
                }
            }
            Event::Verification(verification) => {
                if let Some(session) = self.session_mut() {
                    session.verification = verification;
                }
            }
            Event::RecoveryKey(key) => {
                if let Some(session) = self.session_mut() {
                    session.dialog = Some(Dialog::SaveRecoveryKey(key));
                }
            }
            Event::Notice(text) => {
                if let Some(Dialog::EnterRecoveryKey { .. }) = self.session().and_then(|s| s.dialog.as_ref()) {
                    self.session_mut().expect("checked above").dialog = None;
                }
                self.toast(text, false);
            }
            Event::Error(text) => {
                if let Some(Some(Dialog::EnterRecoveryKey { busy, .. })) = self.session_mut().map(|s| s.dialog.as_mut()) {
                    *busy = false;
                }
                self.toast(text, true);
            }
        }
    }
}

/// The event row behind a timeline item, if it is one.
pub fn event(row: &TimelineRow) -> Option<&EventRow> {
    match row {
        TimelineRow::Event(event) => Some(event),
        _ => None,
    }
}
