//! UI state and how engine events change it. Everything here runs on the UI thread and only
//! applies ready-made view models; the engine does all I/O.

use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use ferrune_core::{
    Command, Engine, Event, ServerInfo, SpaceHome, SpaceSummary, SyncStatus, Zeroizing,
    vm::{
        Account, DeviceTrust, EventRow, ItemKey, Member, Pagination, ReadReceipt, RoomDetails, RoomFilter,
        RoomSummary, Security, TimelineRow, Typing, Verification,
    },
};
use ferrune_l10n::tr;
use imbl::Vector;
use rune::{TextEdit, Tx, Waker};

use crate::{
    desktop::Desktop,
    media::Images,
    ui::{
        autocomplete::Autocomplete,
        create_room::RoomDialog,
        emoji_picker::EmojiState,
        lightbox::Lightbox,
        navigate::Navigation,
        room_info::RightPanel,
        security::ResetStep,
        settings::{SettingsData, SettingsView},
        switcher::Switcher,
        Features,
    },
};

pub struct State {
    pub engine: Option<Engine>,
    /// The appearance the last view was built in, for row builders that only see `&State`.
    pub dark: Cell<bool>,
    /// Device pixels per point in the last view, for drawing on the pixel grid.
    pub scale: Cell<f32>,
    /// The window's width in points in the last view.
    pub window_width: Cell<f32>,
    /// How much of the width of the room's message list, and of its thread's, the window showed
    /// in the last view, in points.
    pub list_widths: Cell<(f32, f32)>,
    pub images: Images,
    pub phase: Phase,
    pub toasts: VecDeque<Toast>,
    next_toast: u64,
    pub desktop: Desktop,
    pub calls: crate::ui::call::Calls,
    /// Wakes the window from other threads: for players and recorders to report changes.
    pub waker: Option<Waker>,
    #[cfg(any(windows, target_os = "macos", test))]
    pub updates: crate::update::Updates,
    /// The open context menu where the system has no native ones (Linux).
    pub popup_menu: Option<rune::PopupMenuRequest>,
    pub sounds: crate::sounds::Sounds,
}

pub enum Phase {
    Starting,
    /// The saved session couldn't be loaded (keyring unavailable); offers a retry.
    RestoreFailed(String),
    Login(Box<Login>),
    Session(Box<Session>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoginStep {
    Server,
    Credentials,
    /// Signing in, or creating an account, in the browser.
    Browser,
    /// The "Create account" form.
    Register,
    /// A step the server asks for to create the account.
    Stage,
    /// "Forgot password?": where to send the email.
    ResetEmail,
    /// The email is sent: the new password.
    ResetPassword,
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
    /// Creating an account rather than signing in.
    pub creating: bool,
    /// Cancellations the engine hasn't confirmed yet; what it reports until then is outdated.
    pub cancelling: u32,
    pub register: crate::ui::login::Registration,
    pub reset: crate::ui::login::Reset,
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
            creating: false,
            cancelling: 0,
            register: Default::default(),
            reset: Default::default(),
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
    pub emoji: EmojiState,
    pub lightbox: Option<Lightbox>,
    pub settings: Option<Box<SettingsView>>,
    /// What the engine reported for the settings dialog, kept while it's closed.
    pub settings_data: SettingsData,
    // Threads, spaces and room management
    pub spaces: Arc<[SpaceSummary]>,
    /// The space the room list is narrowed to.
    pub space: Option<Arc<str>>,
    pub space_home: Option<SpaceHome>,
    /// The "+" menu above the room list.
    pub compose_menu: bool,
    pub room_dialog: Option<RoomDialog>,
    /// The ⌘/Ctrl+K quick switcher.
    pub switcher: Option<Switcher>,
    pub features: Features,
}

impl Session {
    pub(crate) fn redraw_rows(&mut self) {
        if let Some(room) = &mut self.room {
            room.version += 1;
            if let Some(thread) = &mut room.right.thread {
                thread.version += 1;
            }
        }
    }
}

/// Modal flows layered over the session.
pub enum Dialog {
    /// "Confirm your identity": verify with another device or the recovery key.
    ConfirmIdentity,
    EnterRecoveryKey { key: TextEdit, busy: bool },
    /// A new recovery key to save; shown once.
    SaveRecoveryKey(Zeroizing<String>),
    ConfirmLogout,
    /// Replacing an identity that can't be confirmed any more.
    ResetIdentity(ResetStep),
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
    pub compose: crate::ui::composer::ViewComposer,
    pub at_bottom: bool,
    /// The message row under the pointer, which shows its action bar.
    pub hover: Option<Arc<str>>,
    /// The row whose message action menu is open.
    pub menu: Option<Arc<str>>,
    /// The row whose read receipts are under the pointer, which shows who has seen it.
    pub receipts_hover: Option<Arc<str>>,
    /// Everyone who has seen a message, listed in a dialog. Kept on the room's view only.
    pub receipts_dialog: Option<Arc<[ReadReceipt]>>,
    /// Names and avatars of receipt senders by user ID; `None` while the lookup runs. Kept
    /// on the room's view only, shared by its thread.
    pub profiles: HashMap<Arc<str>, Option<Member>>,
    pub typing_sent: bool,
    pub autocomplete: Option<Autocomplete>,
    /// A file drag is over the room.
    pub drop_hover: bool,
    /// This view is a thread in the right panel, named by its root event ID.
    pub is_thread: bool,
    /// The right panel: room info, members, threads and the open thread.
    pub right: RightPanel,
    pub nav: Navigation,
}

impl RoomView {
    pub fn new(id: Arc<str>, is_thread: bool) -> Self {
        Self {
            id,
            details: None,
            items: Vector::new(),
            version: 0,
            pagination: Pagination::Idle,
            typing: Typing::default(),
            composer: TextEdit::default(),
            mode: ComposerMode::Normal,
            compose: Default::default(),
            at_bottom: true,
            hover: None,
            menu: None,
            receipts_hover: None,
            receipts_dialog: None,
            profiles: HashMap::new(),
            typing_sent: false,
            autocomplete: None,
            drop_hover: false,
            is_thread,
            right: RightPanel::default(),
            nav: Navigation::default(),
        }
    }
}

impl RoomView {
    /// This room's view, or its open thread's, by ID.
    pub fn view(&self, id: &str) -> Option<&RoomView> {
        if *self.id == *id { Some(self) } else { self.right.thread.as_deref().filter(|thread| *thread.id == *id) }
    }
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
    pub fn new(engine: Option<Engine>, desktop: Desktop) -> Self {
        // Sent before any room opens; the engine keeps it across sessions, and the UI
        // re-sends the saved preference on every launch.
        if let Some(engine) = &engine {
            engine.send(Command::SetPrivacy(desktop.prefs.privacy()));
        }
        Self {
            engine,
            dark: Cell::new(false),
            scale: Cell::new(1.0),
            window_width: Cell::new(0.0),
            list_widths: Cell::new((0.0, 0.0)),
            images: Images::default(),
            phase: Phase::Starting,
            toasts: VecDeque::new(),
            next_toast: 0,
            desktop,
            calls: crate::ui::call::Calls::default(),
            waker: None,
            #[cfg(any(windows, target_os = "macos", test))]
            updates: crate::update::Updates::off(),
            popup_menu: None,
            sounds: crate::sounds::Sounds::default(),
        }
    }

    pub fn setup(&mut self, waker: Waker) {
        self.images.setup(waker.clone());
        self.waker = Some(waker.clone());
        self.calls.setup(waker);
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

    /// Opens room `id` and puts the caret in its composer, so the user can start typing.
    pub fn open_room(&mut self, id: Arc<str>, tx: &mut Tx) {
        let rich = self.desktop.prefs.rich_text;
        crate::ui::knocks::navigated(self);
        let Some(session) = self.session_mut() else { return };
        tx.focus("composer", false);
        if session.selected.as_deref() == Some(&*id) {
            return;
        }
        session.selected = Some(id.clone());
        let mut view = RoomView::new(id.clone(), false);
        crate::ui::composer::prepare(&mut view, rich);
        session.room = Some(view);
        self.send(Command::OpenRoom(id));
    }

    /// The open room's view, or its open thread's, by ID.
    pub fn view_mut(&mut self, id: &str) -> Option<&mut RoomView> {
        let room = self.room_mut()?;
        if *room.id == *id { Some(room) } else { room.right.thread.as_deref_mut().filter(|thread| *thread.id == *id) }
    }

    /// Sends a message command to the view `id`: the open room, or its open thread.
    pub fn send_in(&self, id: &str, command: Command) {
        let in_room = self.session().and_then(|s| s.room.as_ref()).is_some_and(|room| *room.id == *id);
        self.send(if in_room { command } else { Command::Thread(Box::new(command)) });
    }

    pub fn apply(&mut self, event: Event, tx: &mut Tx) {
        match event {
            Event::Restoring => self.phase = Phase::Starting,
            Event::RestoreFailed(err) => self.phase = Phase::RestoreFailed(err),
            Event::LoggedOut { reason } => {
                self.images.clear();
                self.calls.end();
                self.sounds.stop();
                self.desktop.set_badge(0);
                self.phase = Phase::Login(Box::new(Login::new(reason)));
                tx.set_title("Ferrune");
            }
            Event::Server(result) => crate::ui::login::server_found(self, result, tx),
            Event::LoginFailed(err) => crate::ui::login::failed(self, err),
            Event::OpenUrl(_) if crate::ui::login::unwanted_page(self) => {}
            Event::OpenUrl(url) => {
                // Sign-in pages carry secrets in their address.
                if let Err(err) = tx.open_url_redacted(&url) {
                    self.toast(tr!("Couldn't open your browser ({error}). Open this link: {url}", error = format_args!("{err:?}"), url), true);
                }
            }
            Event::LoggedIn { account, recent_emoji } => {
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
                    emoji: EmojiState::restore(&recent_emoji),
                    lightbox: None,
                    settings: None,
                    settings_data: SettingsData::default(),
                    spaces: Arc::new([]),
                    space: None,
                    space_home: None,
                    compose_menu: false,
                    room_dialog: None,
                    switcher: None,
                    features: Features::default(),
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
                // A room may have been muted or unmuted while it rings.
                crate::sounds::refresh(self);
            }
            Event::SwitcherRooms { query, rooms } => crate::ui::switcher::apply(self, &query, rooms),
            Event::RoomCount(count) => {
                if let Some(session) = self.session_mut() {
                    session.room_count = count;
                }
            }
            Event::RoomOpenFailed(id) => {
                if self.session().is_some_and(|session| session.selected.as_ref() == Some(&id)) {
                    self.apply(Event::Room(None), tx);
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
                            tx.set_title("Ferrune");
                            session.room = None;
                            session.selected = None;
                        }
                        _ => {}
                    }
                    crate::ui::room_info::want_pins(self);
                }
            }
            event @ (Event::TimelineOpened { .. }
            | Event::Timeline { .. }
            | Event::ReadMarker { .. }
            | Event::Pagination { .. }
            | Event::PaginationNewer { .. }
            | Event::PageLoaded { .. }
            | Event::Jumped { .. }) => crate::ui::navigate::apply(self, event, tx),
            Event::Typing { room, typing } => {
                if let Some(view) = self.room_mut().filter(|view| view.id == room) {
                    view.typing = typing;
                }
            }
            Event::Media { key, size, bytes } => self.images.loaded(key, size, bytes),
            Event::Playback { key, bytes } => crate::ui::player::loaded(self, &key, bytes.and_then(crate::ui::player::Clip::new)),
            Event::VoiceEncoded { id, voice } => crate::ui::voice::encoded(self, &id, voice),
            Event::Save { id, state } => crate::ui::downloads::apply(self, id, state),
            Event::Security(security) => {
                if let Some(session) = self.session_mut() {
                    let newly_unverified =
                        session.security.trust != security.trust && security.trust == DeviceTrust::Unverified;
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
            Event::Verification(verification) => crate::ui::security::show_verification(self, verification),
            Event::RecoveryKey(key) => {
                if let Some(session) = self.session_mut() {
                    session.dialog = Some(Dialog::SaveRecoveryKey(key));
                }
            }
            Event::Notice(text) => self.toast(text, false),
            Event::Members { room, query, members } => {
                if let Some(view) = self.room_mut().filter(|view| view.id == room) {
                    if let Some(thread) = view.right.thread.as_deref_mut() {
                        crate::ui::autocomplete::members(thread, &query, members.clone());
                    }
                    crate::ui::autocomplete::members(view, &query, members);
                }
            }
            Event::Profiles { room, members } => {
                if let Some(view) = self.room_mut().filter(|view| view.id == room) {
                    view.profiles.extend(members.into_vec().into_iter().map(|m| (m.user_id.clone(), Some(m))));
                }
            }
            Event::Settings(update) => crate::ui::settings::apply(self, update),
            Event::Notify(notify) => {
                let open = self.session().and_then(|s| s.selected.as_deref());
                self.desktop.notify(notify, open);
            }
            Event::Navigate(room) => {
                crate::ui::create_room::navigated(self);
                self.open_room(room, tx);
            }
            Event::NavigateToEvent { room, event } => {
                crate::ui::create_room::navigated(self);
                crate::ui::navigate::to_event(self, room, event, tx);
            }
            event @ (Event::Spaces(_) | Event::SpaceHome(_) | Event::Space(_)) => crate::ui::spaces::apply(self, event),
            event @ (Event::ThreadTimeline { .. }
            | Event::ThreadPagination { .. }
            | Event::Threads { .. }
            | Event::ThreadsPagination { .. }) => crate::ui::threads::apply(self, event, tx),
            event @ (Event::PinnedTimeline { .. } | Event::RoomMembers { .. } | Event::UserInfo(_)) => {
                crate::ui::room_info::apply(self, event)
            }
            event @ (Event::UserDirectory { .. } | Event::PublicRooms { .. } | Event::DirectoryNetworks { .. }) => {
                crate::ui::create_room::apply(self, event)
            }
            event @ (Event::Call(_)
            | Event::Ring(_)
            | Event::RingEnded(_)
            | Event::ScreenSources(_)
            | Event::CallDevices(_)) => crate::ui::call::apply(self, event),
            Event::Badge(count) => self.desktop.set_badge(count),
            Event::Auth(update) => crate::ui::login::apply(self, update, tx),
            Event::Crypto(update) => crate::ui::security::apply(self, update, tx),
            Event::Search(update) => crate::ui::search::apply(self, update, tx),
            Event::History(update) => crate::ui::history::apply(self, update, tx),
            Event::UrlPreview(update) => crate::ui::url_preview::apply(self, update, tx),
            Event::RoomSettings(update) => crate::ui::room_settings::apply(self, update, tx),
            Event::Knock(update) => crate::ui::knocks::apply(self, update, tx),
            Event::Sticker(update) => crate::ui::stickers::apply(self, update, tx),
            Event::Location(update) => crate::ui::location::apply(self, update, tx),
            Event::Attachment(update) => crate::ui::composer::attachments(self, update, tx),
            Event::Draft(update) => crate::ui::composer::drafts(self, update, tx),
            Event::MessageAction(update) => crate::ui::message_menu::apply(self, update, tx),
            Event::Error(text) => {
                crate::ui::create_room::failed(self);
                crate::ui::knocks::failed(self);
                self.toast(text, true);
            }
        }
    }
}

pub fn event(row: &TimelineRow) -> Option<&EventRow> {
    match row {
        TimelineRow::Event(event) => Some(event),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrune_core::CryptoUpdate;
    use rune::prefs::Prefs;

    fn home() -> State {
        let mut s = State::new(None, Desktop::new(Prefs::memory(), "logs".into()));
        crate::ui::scenes::home(&mut s);
        s
    }

    #[test]
    fn only_recovery_results_finish_an_attempt() {
        let mut s = home();
        let mut tx = Tx::default();
        s.session_mut().unwrap().dialog = Some(Dialog::EnterRecoveryKey { key: TextEdit::new("typed"), busy: false });
        s.apply(Event::Notice("Disconnected".into()), &mut tx);
        let Some(Dialog::EnterRecoveryKey { key, busy }) = &mut s.session_mut().unwrap().dialog else { panic!() };
        assert_eq!(key.text, "typed");
        *busy = true;
        s.apply(Event::Error("Upload failed".into()), &mut tx);
        assert!(matches!(s.session().unwrap().dialog, Some(Dialog::EnterRecoveryKey { busy: true, .. })));
        s.apply(Event::Crypto(CryptoUpdate::RecoveryFinished { success: false }), &mut tx);
        assert!(matches!(s.session().unwrap().dialog, Some(Dialog::EnterRecoveryKey { busy: false, .. })));
        if let Some(Dialog::EnterRecoveryKey { busy, .. }) = &mut s.session_mut().unwrap().dialog {
            *busy = true;
        }
        s.apply(Event::Crypto(CryptoUpdate::RecoveryFinished { success: true }), &mut tx);
        assert!(s.session().unwrap().dialog.is_none());
    }

    #[test]
    fn closing_a_room_removes_its_name_from_the_window_title() {
        let mut rt = rune::Runtime::new(home(), crate::ui::view, (1280.0, 820.0), rune::Env::default());
        rt.update(|s, tx| {
            let details = s.room_mut().unwrap().details.clone();
            s.apply(Event::Room(details), tx);
        });
        assert_eq!(rt.window_title(), Some("Design | Ferrune"));
        rt.update(|s, tx| s.apply(Event::Room(None), tx));
        assert_eq!(rt.window_title(), Some("Ferrune"));
    }

    #[test]
    fn a_failed_notification_only_dismisses_its_own_room() {
        let mut s = home();
        let mut tx = Tx::default();
        s.open_room("!gone:x".into(), &mut tx);
        s.apply(Event::RoomOpenFailed("!gone:x".into()), &mut tx);
        assert!(s.session().unwrap().selected.is_none() && s.room_mut().is_none());
        s.open_room("!new:x".into(), &mut tx);
        s.apply(Event::RoomOpenFailed("!gone:x".into()), &mut tx);
        assert_eq!(&*s.room_mut().unwrap().id, "!new:x");
        s.apply(Event::Room(None), &mut tx);
        assert!(s.session().unwrap().selected.is_none() && s.room_mut().is_none());
    }
}
