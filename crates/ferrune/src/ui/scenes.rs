//! Named states for headless snapshots (`ferrune --snap out.png --scene home`).

use std::{collections::{HashMap, HashSet}, sync::Arc};

use ferrune_core::{
    AccountInfo, AccountManager, Brand, BrowserTask, CrossSigning, Device, DirectoryNetwork, EmailNeed, IdentityChange, IdentityProvider, JoinRequest,
    JoinRule, LinkPreview, Moderation, Policy, PublicRoom, PushSettings, RegisterFailure, RegisterField, ResetTicket,
    Role, RoomMember, RoomNetworkChoice, RoomPreview, RoomTypeFilterChoice, SaveState, ServerInfo, SpaceCandidate, SpaceChild,
    SpaceHome, SpaceLeaveRoom, SpaceSummary, Stage, StagedFile, Sticker, StickerPack, StickerUsage, SyncStatus, ThreadReply,
    ThreadSummary, UploadSource, UserInfo, UsernameCheck, VoiceMessage,
    vm::{
        Account, Content, EventRow, ItemKey, LatestPreview, Media, MediaRef, MediaSize, Member, NotifyMode, Pagination,
        Poll, PollAnswer, Reaction, ReplyPreview, RichText,
        ReadReceipt, RoomDetails, RoomFilter, RoomSummary, Security, SendState, Shield, StateKind, TextKind, TimelineRow, Typing, Verification,
        VerificationPeer, VerificationStage, QrCode, ScanCamera,
        DeviceTrust, Permissions, Recovery, ThreadInfo,
    },
};
use imbl::Vector;
use rune::TextEdit;
use rune_kit::ImageZoom;

use ferrune_core::{Highlighted, Indexing, SearchHit, SearchQuery};
use ferrune_core::{
    CallDeviceList, CallDevices, CallParticipant, CallPhase, CallState, IncomingCall, ScreenSource, ScreenSourceKind,
    VideoFeed,
    geo::{Place, TileId},
    vm::{LiveLocation, Location},
};
use ferrune_core::{
    Access, BannedUser, DeleteCheck, DeleteStep, HistoryAccess, LeaveCheck, LeftRoom, Levels, Permission, Power, Rejoin,
    RoomConfig, RoomEdit, RoomUser, RoomVersion, RoomVersions, SpaceOption, UpgradeStep, vm::RoomLink,
};

use crate::{
    app::{ComposerMode, Dialog, Login, LoginStep, Phase, RoomView, Session, State},
    desktop::MessageLayout,
    ui::{
        autocomplete::{Autocomplete, Suggestions},
        call::Picker,
        composer::{self, ComposerDialog},
        downloads,
        emoji_picker::{EmojiState, Target},
        lightbox::Lightbox,
        player,
        voice,
        location,
        create_room::{CreateForm, Explore, ExploreMenu, RoomDialog, UserSearch},
        room_info::{Panel, RightPanel},
        room_settings,
        search::{SearchState, Status},
        security::ResetStep,
        settings::{Form, SettingsData, SettingsView, Tab},
        spaces::{AddDialog, LeaveChoice, LeaveDialog},
        switcher::Switcher,
    },
};

#[cfg(any(windows, target_os = "macos", test))]
use crate::update::Status as Update;

type Scene = (&'static str, fn(&mut State));

pub const SCENES: &[Scene] = &[
    ("login", |s| s.phase = Phase::Login(Box::new(Login::new(None)))),
    ("restore-failed", |s| {
        s.phase = Phase::RestoreFailed("credential store failed: org.freedesktop.DBus.Error.NoReply: Remote peer disconnected".into())
    }),
    ("credentials", credentials),
    ("login-sso", |s| {
        credentials(s);
        let login = login(s);
        login.info = Some(ServerInfo { server: "https://matrix.example.org/".into(), password: true, oauth: false, sso: Some(providers()) });
    }),
    ("login-sso-only", |s| {
        credentials(s);
        login(s).info = Some(ServerInfo { server: "https://matrix.example.org/".into(), password: false, oauth: false, sso: Some(Arc::from([])) });
    }),
    ("register-server", |s| {
        s.phase = Phase::Login(Box::new(Login::new(None)));
        login(s).creating = true;
    }),
    ("register", register),
    ("register-errors", |s| {
        register(s);
        let login = login(s);
        login.info = Some(ServerInfo { server: "https://matrix.example.org/".into(), password: true, oauth: false, sso: Some(providers()) });
        login.register.check = Some(UsernameCheck::Taken);
        login.register.confirm = TextEdit::new("something else").secure();
        login.register.failure = Some(RegisterFailure {
            field: Some(RegisterField::Email),
            message: "That email address already belongs to an account.".into(),
        });
    }),
    ("register-closed", |s| {
        register(s);
        login(s).register.allowed = Some(Err(
            "This server doesn't allow new accounts. Choose another server, or ask its administrator for an account.".into(),
        ));
    }),
    ("register-token", |s| {
        register_stage(s, Stage::Token);
        let login = login(s);
        login.register.token = TextEdit::new("not-the-token");
        login.error = Some("Invalid registration token.".into());
    }),
    ("register-terms", |s| {
        let policy = |name: &str| Policy { name: name.into(), url: "https://example.org/terms".into() };
        register_stage(s, Stage::Terms(Box::new([policy("Terms of Service"), policy("Privacy Policy")])));
        login(s).register.accepted = true;
    }),
    ("register-email", |s| register_stage(s, Stage::Email { address: "alice@example.org".into(), sent: 1 })),
    ("register-browser", |s| {
        register_stage(s, Stage::Browser { task: BrowserTask::Captcha, url: "https://matrix.example.org/".into() });
    }),
    ("reset-email", |s| {
        credentials(s);
        let login = login(s);
        login.step = LoginStep::ResetEmail;
        login.reset.email = TextEdit::new("alice@example.org");
    }),
    ("reset-password", |s| {
        credentials(s);
        let login = login(s);
        login.step = LoginStep::ResetPassword;
        login.reset.email = TextEdit::new("alice@example.org");
        login.reset.password = TextEdit::new("correct horse").secure();
        login.reset.confirm = TextEdit::new("correct horse").secure();
        login.reset.ticket = Some(ResetTicket::preview());
        login.error = Some("The server hasn't seen you open the link yet. Open the link in the email, then try again.".into());
    }),
    ("home", home),
    ("verify", |s| {
        home(s);
        session(s).dialog = Some(Dialog::ConfirmIdentity);
    }),
    ("verify-lost", |s| {
        home(s);
        session(s).security = Security { trust: DeviceTrust::Unverified, recovery: Recovery::Disabled, ..Security::default() };
        session(s).dialog = Some(Dialog::ConfirmIdentity);
    }),
    ("recovery-key", |s| {
        home(s);
        session(s).dialog = Some(Dialog::EnterRecoveryKey { key: TextEdit::default().secure(), busy: false });
    }),
    ("emoji", |s| {
        let emoji = [("🐶", "Dog"), ("🔑", "Key"), ("🎅", "Santa"), ("🚀", "Rocket"), ("🌍", "Globe"), ("⚓", "Anchor"), ("🎸", "Guitar")];
        verification(s, true, VerificationStage::Emoji(emoji.into_iter().map(|(a, b)| (Arc::from(a), Arc::from(b))).collect()));
    }),
    ("verify-incoming", |s| {
        verification(s, true, VerificationStage::Incoming { device: "PHONEXYZ".into(), device_name: Some("Element X (Android)".into()) })
    }),
    ("verify-incoming-user", |s| verification(s, false, VerificationStage::Incoming { device: "BOBPHONE".into(), device_name: None })),
    ("verify-qr", |s| {
        // As long as a real code, so it has as many modules.
        verification(s, true, VerificationStage::Choose { code: Some(QrCode::preview(&[0x5a; 122])), scan: true, emoji: true })
    }),
    ("verify-qr-user", |s| {
        verification(s, false, VerificationStage::Choose { code: Some(QrCode::preview(&[0x5a; 122])), scan: false, emoji: true })
    }),
    ("verify-choose", |s| verification(s, true, VerificationStage::Choose { code: None, scan: true, emoji: true })),
    ("verify-scan", |s| {
        let hint = Some("That code is from another verification. Scan the code shown now.".into());
        verification(s, true, VerificationStage::Scanning { camera: ScanCamera::Live(VideoFeed::new()), hint });
        let surface = session(s).features.security.camera_surface().expect("a live camera");
        surface.push_bytes(rune::native_surface::synthetic(1280, 720, 40), 1).expect("valid picture");
    }),
    ("verify-scan-failed", |s| {
        verification(s, true, VerificationStage::Scanning { camera: ScanCamera::Failed("No camera was found.".into()), hint: None })
    }),
    ("verify-scanned", |s| verification(s, false, VerificationStage::Scanned)),
    ("verify-reciprocated", |s| verification(s, true, VerificationStage::Reciprocated)),
    ("verify-done", |s| verification(s, false, VerificationStage::Done)),
    ("verify-cancelled", |s| {
        verification(s, true, VerificationStage::Cancelled("The verification timed out. Start it again when both sides are ready.".into()))
    }),
    ("reset-identity", |s| reset(s, ResetStep::Confirm)),
    ("reset-identity-password", |s| {
        let error = Some("That password isn't right. Try again.".into());
        reset(s, ResetStep::Password { password: TextEdit::default().secure(), error })
    }),
    ("reset-identity-approve", |s| reset(s, ResetStep::Approve("https://account.example.org/reset".into()))),
    ("reset-identity-working", |s| reset(s, ResetStep::Working)),
    ("reset-identity-failed", |s| reset(s, ResetStep::Failed("Your identity couldn't be reset: the server didn't answer in time".into()))),
    ("identity-changed", |s| identity_changed(s, true)),
    ("identity-reset", |s| identity_changed(s, false)),
    ("receipts", |s| {
        home(s);
        let room = session(s).room.as_mut().expect("home opens a room");
        room.hover = Some("e5".into());
        room.receipts_hover = Some("e5".into());
    }),
    ("receipts-dialog", |s| {
        home(s);
        let room = session(s).room.as_mut().expect("home opens a room");
        let receipts = crate::app::event(&room.items[6]).expect("e5 is an event").receipts.clone();
        room.receipts_dialog = Some(receipts);
    }),
    ("reply", |s| {
        home(s);
        let room = session(s).room.as_mut().expect("home opens a room");
        room.mode = ComposerMode::Reply(room.items[3].clone());
        room.composer = TextEdit::new("Sounds good, see you there");
    }),
    ("emoji-picker", |s| {
        home(s);
        let session = session(s);
        session.emoji.recent = ["🎉", "👍", "❤️", "😂"].into_iter().filter_map(emojis::get).collect();
        session.emoji.show(Target::Composer { view: "!design:example.org".into(), thread: false });
    }),
    ("stickers-picker", |s| stickers_picker(s, true)),
    ("stickers-empty", |s| stickers_picker(s, false)),
    ("stickers-manage", stickers_manage),
    ("lightbox", |s| {
        home(s);
        session(s).lightbox = Some(Lightbox {
            media: Media {
                name: "room-list.png".into(),
                source: MediaRef::preview("mxc://example.org/room-list"),
                thumbnail: None,
                mime: Some("image/png".into()),
                size: Some(482_133),
                width: Some(1280),
                height: Some(820),
                duration_ms: None,
                voice: None,
                caption: None,
            },
            video: None,
            full_screen: false,
            sender: "@bob:example.org".into(),
            sender_name: "Bob".into(),
            ts: now() - 2 * 60_000,
            zoom: ImageZoom::new(),
        });
    }),
    ("voice-draft-thread", |s| {
        thread(s);
        let recording = VoiceMessage { ogg: Arc::new([]), duration: std::time::Duration::from_millis(67_400), waveform: waveform() };
        voice::preview_ready(&mut session(s).features.voice, &"$e3".into(), recording);
    }),
    ("voice-message-thread", |s| {
        thread(s);
        let thread = session(s).room.as_mut().and_then(|room| room.right.thread.as_mut()).expect("an open thread");
        let voice = Media { voice: Some(waveform()), ..attachment("Voice message", "audio/ogg", 754_000) };
        for (id, media) in [("tv", voice), ("ta", attachment("Interview with Carol.mp3", "audio/mpeg", 185_000))] {
            let message = EventRow { content: Content::Audio(media), ..message(id, "@bob:example.org", "Bob", 0, "") };
            thread.items.push_back(Arc::new(TimelineRow::Event(Box::new(message))));
        }
    }),
    ("voice-recording-thread", |s| {
        thread(s);
        let levels = (0..48).map(|i: i32| 0.45 + 0.4 * (i as f32 * 0.7).sin());
        voice::preview(&mut session(s).features.voice, &"$e3".into(), levels);
    }),
    ("lightbox-video", video),
    ("voice-message", voice_messages),
    ("voice-message-bubbles", |s| {
        voice_messages(s);
        s.desktop.prefs.message_layout = MessageLayout::Bubbles;
    }),
    ("audio-file", audio_files),
    ("voice-recording", |s| {
        home(s);
        let levels = (0..36).map(|i: i32| 0.45 + 0.4 * (i as f32 * 0.7).sin());
        voice::preview(&mut session(s).features.voice, &"!design:example.org".into(), levels);
    }),
    ("voice-draft", |s| {
        home(s);
        let session = session(s);
        let room = session.room.as_mut().expect("home opens a room");
        room.mode = ComposerMode::Reply(room.items[3].clone());
        let recording = VoiceMessage { ogg: Arc::new([]), duration: std::time::Duration::from_millis(7400), waveform: waveform() };
        voice::preview_ready(&mut session.features.voice, &"!design:example.org".into(), recording);
    }),
    ("room-files-media", |s| files(s, ferrune_core::FileTab::Media, ferrune_core::FilesState::Loading)),
    ("room-files", |s| files(s, ferrune_core::FileTab::Files, ferrune_core::FilesState::End)),
    ("room-files-paused", |s| {
        files(s, ferrune_core::FileTab::Files, ferrune_core::FilesState::Paused);
        let found = session(s).features.history.files.clone().expect("the scene's files");
        let found = ferrune_core::RoomFiles { files: Vector::new(), ..found };
        crate::ui::history::preview(session(s), found, ferrune_core::FileTab::Files);
    }),
    ("export", |s| {
        home(s);
        crate::ui::history::open_export(s);
    }),
    ("export-choices", |s| {
        home(s);
        crate::ui::history::open_export(s);
        crate::ui::history::preview_choices(session(s));
    }),
    ("export-progress", |s| export(s, ferrune_core::ExportState::Writing { done: 812, total: 1954 })),
    ("export-done", |s| {
        let path = "/home/alice/Documents/Design - Chat export 2026-03-14.html".into();
        export(s, ferrune_core::ExportState::Done { path, messages: 1902, attachments: 0, skipped: 0 });
    }),
    ("settings-account", |s| settings(s, Tab::Account)),
    ("settings-sessions", |s| settings(s, Tab::Sessions)),
    ("settings-sessions-provider", |s| {
        settings(s, Tab::Sessions);
        session(s).settings_data.account.as_mut().expect("settings scene").manager = AccountManager::Provider { page: true };
    }),
    ("settings-notifications", |s| settings(s, Tab::Notifications)),
    ("settings-appearance", |s| settings(s, Tab::Appearance)),
    ("settings-appearance-fonts", |s| {
        settings(s, Tab::Appearance);
        let family = rune::text::installed_families().first().map(|f| f.name().to_owned()).unwrap_or_default();
        s.desktop.prefs.use_system_font = true;
        s.desktop.prefs.system_font = family.clone();
        s.desktop.prefs.custom_monospace = true;
        s.desktop.prefs.monospace_font = "DejaVu Sans Mono".into();
        if let Some(view) = session(s).settings.as_mut() {
            view.sans_font = TextEdit::new(family.as_str());
            view.mono_font = TextEdit::new("DejaVu Sans Mono");
        }
    }),
    ("settings-preferences", |s| settings(s, Tab::Preferences)),
    ("settings-language", |s| {
        settings(s, Tab::Preferences);
        session(s).settings.as_mut().expect("settings scene").language_open = true;
    }),
    ("settings-security", |s| settings(s, Tab::Security)),
    ("settings-help", |s| settings(s, Tab::Help)),
    ("settings-password", |s| {
        settings(s, Tab::Account);
        let view = session(s).settings.as_mut().expect("settings scene");
        view.form = Some(Form::Password { old: TextEdit::default().secure(), new: TextEdit::default().secure(), confirm: TextEdit::default().secure() });
        view.error = Some("Your current password is incorrect".into());
    }),
    ("switcher", |s| {
        home(s);
        let session = session(s);
        let rooms = session.rooms.iter().filter(|room| room.name.to_lowercase().contains('o')).cloned().collect();
        session.switcher = Some(Switcher { query: TextEdit::new("o"), rooms, selected: 1 });
    }),
    ("autocomplete", |s| {
        home(s);
        let room = session(s).room.as_mut().expect("home opens a room");
        room.composer = TextEdit::new("Thanks @ca");
        room.autocomplete = Some(Autocomplete::preview(
            "Thanks @ca".find('@').expect("has a mention"),
            "ca",
            Suggestions::Members(Box::new([
                Member { user_id: "@carol:example.org".into(), name: "Carol".into(), avatar: None },
                Member { user_id: "@cassie:example.org".into(), name: "Cassie Lee".into(), avatar: None },
                Member { user_id: "@oscar:example.org".into(), name: "Oscar".into(), avatar: None },
            ])),
        ));
    }),
    // Composer
    ("composer-toolbar", |s| {
        home(s);
        s.desktop.prefs.format_bar = true;
        let mut edit = TextEdit::new("Shipping **today**, see [the notes](https://example.org)");
        edit.set_selection(11, 16);
        session(s).room.as_mut().expect("home opens a room").composer = edit;
    }),
    ("composer-rich", |s| {
        home(s);
        s.desktop.prefs.format_bar = true;
        s.desktop.prefs.rich_text = true;
        session(s).room.as_mut().expect("home opens a room").composer = rich_message();
    }),
    ("composer-commands", |s| {
        home(s);
        command(s, "/ro");
    }),
    ("composer-command-usage", |s| {
        home(s);
        command(s, "/ban @spammer:example.org ");
    }),
    ("command-help", |s| {
        home(s);
        composer::open_dialog(s, ComposerDialog::Help);
    }),
    ("command-unknown", |s| {
        home(s);
        composer::open_dialog(s, ComposerDialog::UnknownCommand { view: "!design:example.org".into(), name: "dance".into() });
    }),
    ("command-upgrade", |s| {
        home(s);
        room_settings(s, room_settings::Tab::Advanced);
        settings_view(s).upgrade = Some(room_settings::UpgradeForm { version: "99".into(), invite: true, access: None, step: None });
    }),
    ("composer-link", |s| {
        home(s);
        let target = crate::ui::format::LinkTarget { range: 0..0, text: "the notes".into(), url: Some("https://example.org".into()) };
        let dialog = ComposerDialog::Link { view: "!design:example.org".into(), target, text: TextEdit::new("the notes"), url: TextEdit::new("https://example.org") };
        composer::open_dialog(s, dialog);
    }),
    ("upload", |s| {
        home(s);
        // The scene is set up before the window, which would otherwise bring the decoder.
        s.images.setup(Arc::new(|| {}));
        let logo: &[u8] = include_bytes!("../../../../assets/app-icon/ferrune-1024.png");
        let files = vec![staged("ferrune.png", logo.len() as u64, Some(logo.into())), staged("notes.pdf", 1_482_133, None), staged("demo.webm", 90_000_000, None)];
        crate::ui::uploads::staged(s, "!design:example.org".into(), files, Some(50 * 1024 * 1024));
    }),
    ("upload-too-large", |s| {
        home(s);
        crate::ui::uploads::staged(s, "!design:example.org".into(), vec![staged("demo.webm", 90_000_000, None)], Some(50 * 1024 * 1024));
    }),
    ("uploading", uploading),
    ("uploading-bubbles", |s| {
        uploading(s);
        s.desktop.prefs.message_layout = MessageLayout::Bubbles;
    }),
    ("uploading-irc", |s| {
        uploading(s);
        s.desktop.prefs.message_layout = MessageLayout::Irc;
    }),
    ("composer-thread", |s| {
        thread(s);
        s.desktop.prefs.format_bar = true;
        s.desktop.prefs.rich_text = true;
        let thread = session(s).room.as_mut().and_then(|room| room.right.thread.as_mut()).expect("a thread");
        thread.composer = rich_message();
        thread.mode = ComposerMode::Reply(thread.items[1].clone());
    }),
    ("room-list-draft", |s| {
        home(s);
        session(s).features.composer.drafts.insert("!bob:example.org".into(), "Sure, where shall we".into());
    }),
    ("settings-spellcheck", |s| {
        settings(s, Tab::Preferences);
        s.desktop.dictionaries = ["en-US", "en-GB", "de-DE", "fr-FR"].map(str::to_owned).into();
    }),
    // Polls
    ("poll-open", |s| {
        home(s);
        add_poll(
            s,
            "poll-open",
            Poll {
                question: "Where should we eat on Friday?".into(),
                answers: Box::new([
                    PollAnswer { id: "a1".into(), text: "Pizza".into(), votes: 2, mine: true, winner: false },
                    PollAnswer { id: "a2".into(), text: "Tacos".into(), votes: 1, mine: false, winner: false },
                    PollAnswer { id: "a3".into(), text: "Sushi".into(), votes: 0, mine: false, winner: false },
                ]),
                total_votes: 3,
                disclosed: true,
                max_selections: 1,
                ended: false,
                can_end: true,
                can_edit: false,
            },
        );
    }),
    ("poll-ended", |s| {
        home(s);
        add_poll(
            s,
            "poll-ended",
            Poll {
                question: "Which release name do you prefer?".into(),
                answers: Box::new([
                    PollAnswer { id: "a1".into(), text: "Ferrune 1.0".into(), votes: 3, mine: true, winner: true },
                    PollAnswer { id: "a2".into(), text: "Ferrune Aurora".into(), votes: 1, mine: false, winner: false },
                    PollAnswer { id: "a3".into(), text: "Ferrune Nova".into(), votes: 0, mine: false, winner: false },
                ]),
                total_votes: 4,
                disclosed: true,
                max_selections: 1,
                ended: true,
                can_end: false,
                can_edit: false,
            },
        );
    }),
    ("poll-undisclosed", |s| {
        home(s);
        add_poll(
            s,
            "poll-undisclosed",
            Poll {
                question: "Who should present the demo?".into(),
                answers: Box::new([
                    PollAnswer { id: "a1".into(), text: "Alice".into(), votes: 2, mine: true, winner: false },
                    PollAnswer { id: "a2".into(), text: "Bob".into(), votes: 1, mine: false, winner: false },
                ]),
                total_votes: 3,
                disclosed: false,
                max_selections: 1,
                ended: false,
                can_end: true,
                can_edit: false,
            },
        );
    }),
    ("poll-create", |s| {
        home(s);
        crate::ui::polls::open_create(s, "!design:example.org".into());
        let dialog = session(s).features.polls.dialog.as_mut().expect("create dialog");
        dialog.question = TextEdit::new("Where should we eat on Friday?");
        dialog.answers = vec![
            crate::ui::polls::AnswerField { id: None, edit: TextEdit::new("Pizza") },
            crate::ui::polls::AnswerField { id: None, edit: TextEdit::new("Tacos") },
            crate::ui::polls::AnswerField { id: None, edit: TextEdit::new("Sushi") },
        ];
    }),
    ("url-previews", url_previews),
    ("url-previews-two", url_previews_two),
    // Threads, spaces and room management
    ("spaces", spaces),
    ("space-admin", spaces),
    ("space-add-existing", space_add_existing),
    ("space-manage", space_manage),
    ("space-members", space_members),
    ("space-leave", space_leave),
    ("room-info", |s| right(s, Panel::Info)),
    ("members", |s| {
        right(s, Panel::Members);
        let room = session(s).room.as_mut().expect("home opens a room");
        room.right.members = Some(members());
        crate::ui::members::refilter(&mut room.right);
    }),
    ("user-info", |s| {
        right(s, Panel::User("@bob:example.org".into()));
        session(s).room.as_mut().expect("home opens a room").right.user = Some(UserInfo {
            room: "!design:example.org".into(),
            user_id: "@bob:example.org".into(),
            name: "Bob".into(),
            avatar: None,
            role: Role::Moderator,
            is_self: false,
            member: true,
            banned: false,
            ignored: false,
            verified: Some(false),
            can_kick: true,
            can_ban: true,
            power: Power::Level(50),
            default_level: 0,
            own_power: Power::Creator,
            can_change_role: true,
        });
    }),
    ("room-settings", |s| room_settings(s, room_settings::Tab::General)),
    ("room-settings-security", |s| room_settings(s, room_settings::Tab::Security)),
    ("room-settings-roles", |s| {
        room_settings(s, room_settings::Tab::Roles);
        session(s).features.room_settings.select = Some("room-role-@bob:example.org".into());
    }),
    ("room-settings-member", |s| {
        // What a member without any role sees.
        room_settings(s, room_settings::Tab::General);
        let config = settings_view(s).config.as_mut().expect("scene settings");
        config.power = Power::Level(0);
    }),
    ("room-settings-permissions", |s| {
        space_settings(s, room_settings::Tab::Roles);
        let config = settings_view(s).config.as_mut().expect("scene settings");
        (config.users, config.banned) = Default::default();
        session(s).features.room_settings.custom = Some(room_settings::CustomLevel {
            key: "room-permission-Invite".into(),
            target: room_settings::roles::Target::Permission(Permission::Invite),
            level: TextEdit::new("120"),
            own: Power::Level(100),
            current: 0,
            default: 0,
        });
    }),
    ("space-settings-security", |s| space_settings(s, room_settings::Tab::Security)),
    ("room-settings-notifications", |s| room_settings(s, room_settings::Tab::Notifications)),
    ("room-settings-advanced", |s| room_settings(s, room_settings::Tab::Advanced)),
    ("room-settings-spaces", |s| {
        room_settings(s, room_settings::Tab::Security);
        settings_view(s).spaces = Some(vec!["!ferrune:example.org".into()]);
    }),
    ("room-settings-upgrade", |s| {
        room_settings(s, room_settings::Tab::Advanced);
        settings_view(s).upgrade = Some(room_settings::UpgradeForm { version: "12".into(), invite: true, access: None, step: None });
    }),
    ("room-settings-upgrading", |s| {
        room_settings(s, room_settings::Tab::Advanced);
        let step = Some(UpgradeStep::Inviting { done: 2, total: 5 });
        settings_view(s).upgrade = Some(room_settings::UpgradeForm { version: "12".into(), invite: true, access: None, step });
    }),
    ("room-settings-demote", |s| {
        room_settings(s, room_settings::Tab::Roles);
        session(s).features.room_settings.confirm = Some(room_settings::Confirm {
            title: "Demote yourself?".into(),
            body: "You will not be able to undo this change as you are demoting yourself. If you are the last privileged user in the room, it will be impossible to regain privileges.".into(),
            action: "Demote",
            room: "!design:example.org".into(),
            edit: RoomEdit::Role { user: "@alice:example.org".into(), level: None },
        });
    }),
    ("leave-room", |s| {
        home(s);
        session(s).features.room_settings.leave = Some(room_settings::LeaveDialog {
            room: "!design:example.org".into(),
            check: Some(LeaveCheck { room: "!design:example.org".into(), name: "Design".into(), alone: false, rejoin: Rejoin::Invite, last_admin: true }),
            reason: TextEdit::new("Moving to another team"),
            forget: false,
            busy: false,
        });
    }),
    ("delete-room", |s| delete_room(s, &[], room_settings::DeleteStage::Explain)),
    ("delete-room-blocked", |s| delete_room(s, &["Bob", "Carol", "Dave"], room_settings::DeleteStage::Explain)),
    ("delete-room-confirm", |s| delete_room(s, &[], room_settings::DeleteStage::Confirm(TextEdit::new("Desi")))),
    ("delete-room-progress", |s| delete_room(s, &[], room_settings::DeleteStage::Running(DeleteStep::Removing { done: 2, total: 5 }))),
    ("delete-room-failed", |s| {
        delete_room(s, &[], room_settings::DeleteStage::Failed("1 of 5 people couldn't be removed (the server returned an error: too many requests)".into()));
    }),
    ("left-rooms", |s| {
        home(s);
        let left = |id: &str, name: &str, is_space, banned| LeftRoom { id: id.into(), name: name.into(), avatar: None, is_space, banned };
        session(s).features.room_settings.left = Some(Some(Arc::new([
            left("!archive:example.org", "Archive", false, false),
            left("!guild:example.org", "Guild", true, false),
            left("!heated:example.org", "Heated debates", false, true),
        ])));
    }),
    ("room-replaced", |s| {
        home(s);
        let details = session(s).room.as_mut().and_then(|room| room.details.as_mut()).expect("home opens a room");
        details.tombstoned = true;
        let link = |id: &str| Some(RoomLink { id: id.into(), via: Box::new(["example.org".into()]) });
        details.successor = link("!design2:example.org");
        details.predecessor = link("!design0:example.org");
    }),
    ("room-left", |s| {
        home(s);
        let details = session(s).room.as_mut().and_then(|room| room.details.as_mut()).expect("home opens a room");
        (details.left, details.can_send) = (true, false);
    }),
    ("pinned", |s| {
        right(s, Panel::Pinned);
        let room = session(s).room.as_mut().expect("home opens a room");
        if let Some(details) = room.details.as_mut() {
            details.pinned = Box::new(["$e3".into(), "$e5".into()]);
        }
        room.right.pinned = room.items.iter().filter(|row| matches!(crate::app::event(row), Some(e) if matches!(e.id.as_ref(), "e3" | "e5"))).cloned().collect();
    }),
    ("threads", |s| {
        right(s, Panel::Threads);
        session(s).room.as_mut().expect("home opens a room").right.threads = threads();
    }),
    ("layout-irc", |s| {
        home(s);
        s.desktop.prefs.message_layout = MessageLayout::Irc;
    }),
    ("layout-bubbles", bubbles),
    ("thread", thread),
    // Finding one's way in the timeline
    ("unread-divider", |s| crate::ui::navigate::scenes::unread(s, 6)),
    ("unread-pill", |s| crate::ui::navigate::scenes::unread(s, 60)),
    ("jump-highlight", crate::ui::navigate::scenes::history),
    ("unread-divider-compact", |s| {
        s.desktop.prefs.compact_messages = true;
        crate::ui::navigate::scenes::unread(s, 6);
    }),
    ("unread-divider-irc", |s| {
        s.desktop.prefs.message_layout = MessageLayout::Irc;
        crate::ui::navigate::scenes::unread(s, 6);
    }),
    ("unread-divider-bubbles", |s| {
        s.desktop.prefs.message_layout = MessageLayout::Bubbles;
        crate::ui::navigate::scenes::unread(s, 6);
    }),
    ("jump-highlight-irc", |s| {
        s.desktop.prefs.message_layout = MessageLayout::Irc;
        crate::ui::navigate::scenes::history(s);
    }),
    ("jump-highlight-bubbles", |s| {
        s.desktop.prefs.message_layout = MessageLayout::Bubbles;
        crate::ui::navigate::scenes::history(s);
        let room = session(s).room.as_mut().expect("home opens a room");
        let own = message("m40", "@alice:example.org", "Alice", 160, "Raised it by one step, please have another look.");
        let at = room.items.iter().position(|row| crate::app::event(row).is_some_and(|e| &*e.id == "m40")).expect("m40 in history");
        room.items.set(at, Arc::new(TimelineRow::Event(Box::new(own))));
    }),
    ("compose-menu", |s| {
        home(s);
        session(s).compose_menu = true;
    }),
    ("account-menu", |s| {
        home(s);
        session(s).account_menu = true;
    }),
    ("room-menu", |s| {
        home(s);
        session(s).room_menu = Some("!design:example.org".into());
    }),
    ("message-menu", |s| {
        home(s);
        crate::ui::message_menu::open_menu(s, "!design:example.org", "e5", None);
    }),
    ("links", |s| links(s, MessageLayout::Modern)),
    ("links-irc", |s| links(s, MessageLayout::Irc)),
    ("links-bubbles", |s| links(s, MessageLayout::Bubbles)),
    ("links-thread", |s| {
        links(s, MessageLayout::Modern);
        links_thread(s);
    }),
    ("message-forward", message_forward),
    ("message-source", message_source),
    ("message-report", |s| {
        home(s);
        crate::ui::message_menu::open_report(s, "!design:example.org", "e5");
        if let Some(report) = session(s).features.message_menu.report.as_mut() {
            report.reason = TextEdit::new("Spam or scam");
            report.ignore = true;
        }
    }),
    ("create-room", |s| {
        home(s);
        session(s).room_dialog = Some(RoomDialog::Create(CreateForm {
            name: TextEdit::new("Release planning"),
            topic: TextEdit::new("Shipping Ferrune 1.0"),
            join_rule: JoinRule::Knock,
            encrypted: true,
            space: false,
            parent: None,
            busy: false,
        }));
    }),
    ("start-chat", |s| {
        home(s);
        session(s).room_dialog = Some(RoomDialog::StartChat(UserSearch { query: TextEdit::new("car"), results: directory(), busy: false }));
    }),
    ("invite", |s| {
        home(s);
        session(s).room_dialog = Some(RoomDialog::Invite {
            room: "!design:example.org".into(),
            search: UserSearch { query: TextEdit::new("car"), results: directory(), busy: false },
        });
    }),
    ("explore", |s| {
        home(s);
        session(s).room_dialog = Some(RoomDialog::Explore(explore(false)));
    }),
    ("explore-networks", |s| {
        home(s);
        session(s).room_dialog = Some(RoomDialog::Explore(explore(true)));
    }),
    // Asking to join rooms
    ("knocks-preview", |s| {
        home(s);
        let session = session(s);
        session.room = None;
        session.selected = None;
        session.space_home = None;
        session.features.knocks.preview = Some(RoomPreview {
            id: "!review:example.org".into(),
            name: "Design Review".into(),
            topic: Some("Weekly review of the Element-style UI and its open proposals".into()),
            avatar: None,
            alias: Some("#design-review:example.org".into()),
            members: 14,
            is_space: false,
            join_rule: JoinRule::Knock,
            via: Box::new(["example.org".into()]),
            address: "#design-review:example.org".into(),
            can_join: false,
            can_knock: true,
            joined: false,
            invited: false,
            knocked: false,
            banned: false,
        });
    }),
    ("knocks-request-sent", |s| {
        home(s);
        let room = session(s).room.as_mut().expect("home opens a room");
        if let Some(details) = room.details.as_mut() {
            details.name = "Design Review".into();
            details.knocked = true;
        }
    }),
    ("knocks-banner", |s| {
        home(s);
        let state = &mut session(s).features.knocks;
        state.room = Some("!design:example.org".into());
        state.requests = requests();
    }),
    ("knocks-requests", |s| {
        home(s);
        let state = &mut session(s).features.knocks;
        state.room = Some("!design:example.org".into());
        state.requests = requests();
        state.list_open = true;
    }),
    ("moderate", |s| {
        right(s, Panel::Members);
        let room = session(s).room.as_mut().expect("home opens a room");
        room.right.members = Some(members());
        crate::ui::members::refilter(&mut room.right);
        session(s).room_dialog = Some(RoomDialog::Moderate {
            user: "@bob:example.org".into(),
            name: "Bob".into(),
            action: Moderation::Ban,
            reason: TextEdit::new("Spam"),
        });
    }),
    // Search
    ("search", |s| {
        search(s, "filter chips", false);
        let search = &mut session(s).features.search;
        search.hits.retain(|hit| &*hit.room == "!design:example.org");
        search.indexing = Indexing { rooms: Arc::new(["!design:example.org".into()]), total: 12 };
    }),
    ("search-all", |s| search(s, "filter chips", true)),
    ("search-empty", |s| {
        search(s, "heliotrope", false);
        session(s).features.search.hits.clear();
    }),
    ("search-start", |s| {
        right(s, Panel::Search);
    }),
    ("search-loading", |s| {
        search(s, "filter", false);
        let search = &mut session(s).features.search;
        search.hits.clear();
        search.status = Status::Searching;
    }),
    ("search-failed", |s| {
        search(s, "filter", false);
        session(s).features.search.status = Status::Failed("the index is locked".into());
    }),
    ("search-dialog", |s| {
        search(s, "filter chips", true);
        let session = session(s);
        session.room = None;
        session.selected = None;
        session.features.search.dialog = true;
        session.features.search.indexing = Indexing { rooms: Arc::new(["!ops:example.org".into()]), total: 12 };
        session.features.search.server_error = Some("the server doesn't support search".into());
    }),
    ("search-room-list", |s| {
        home(s);
        let session = session(s);
        session.search = TextEdit::new("bo");
        session.rooms.retain(|room| room.name.to_lowercase().contains("bo"));
    }),
    // Calls
    ("call", |s| call(s, false)),
    ("call-screen-share", |s| call(s, true)),
    ("call-screen-picker", |s| {
        call(s, false);
        let source = |id, title: &str, kind| ScreenSource { id, title: title.into(), kind };
        s.calls.picker = Some(Picker::Screens(Some(vec![
            source(1, "Screen 1", ScreenSourceKind::Screen),
            source(2, "Screen 2", ScreenSourceKind::Screen),
            source(3, "Ferrune", ScreenSourceKind::Window),
            source(4, "Terminal — cargo run", ScreenSourceKind::Window),
        ])));
    }),
    ("call-devices", |s| {
        call(s, false);
        let device = |id: &str, name: &str| ferrune_core::CallDevice { id: id.into(), name: name.into() };
        s.calls.picker = Some(Picker::Devices(Some(CallDeviceList {
            devices: CallDevices {
                microphones: vec![device("mic-1", "Built-in microphone"), device("mic-2", "USB headset")],
                speakers: vec![device("out-1", "Built-in speakers"), device("out-2", "USB headset")],
                cameras: vec![device("0", "Integrated camera")],
            },
            microphone: Some("mic-2".into()),
            speaker: None,
            camera: Some("0".into()),
        })));
    }),
    ("call-return", |s| {
        call(s, false);
        s.calls.expanded = false;
    }),
    ("call-join", |s| {
        home(s);
        let rooms = &mut session(s).rooms;
        rooms.set(0, Arc::new(RoomSummary { has_call: true, ..(*rooms[0]).clone() }));
    }),
    ("call-ring", |s| {
        home(s);
        s.calls.rings.push(IncomingCall {
            room: "!bob:example.org".into(),
            notification: "$ring".into(),
            caller: "Bob".into(),
            avatar: None,
            video: true,
        });
    }),
    // Updates
    #[cfg(any(windows, target_os = "macos", test))]
    ("update-popup", |s| popup(s, Update::Available { version: "0.2.0".into(), installs: true })),
    #[cfg(any(windows, target_os = "macos", test))]
    ("update-popup-release", |s| popup(s, Update::Available { version: "0.2.0".into(), installs: false })),
    #[cfg(any(windows, target_os = "macos", test))]
    ("update-popup-progress", |s| popup(s, Update::Downloading { version: "0.2.0".into(), fraction: Some(0.42) })),
    #[cfg(any(windows, target_os = "macos", test))]
    ("update-popup-ready", |s| popup(s, Update::Ready { version: "0.2.0".into() })),
    #[cfg(any(windows, target_os = "macos", test))]
    ("update-popup-failed", |s| popup(s, Update::Failed { version: Some("0.2.0".into()), error: "checksum mismatch".into() })),
    #[cfg(any(windows, target_os = "macos", test))]
    ("update-help", |s| updates(s, Tab::Help, Update::Available { version: "0.2.0".into(), installs: true })),
    #[cfg(any(windows, target_os = "macos", test))]
    ("update-preferences", |s| updates(s, Tab::Preferences, Update::UpToDate)),
    // Shared places
    ("location-ask", |s| places(s, false)),
    ("location", |s| places(s, true)),
    ("location-bubbles", |s| {
        places(s, true);
        s.desktop.prefs.message_layout = MessageLayout::Bubbles;
        let room = session(s).room.as_mut().expect("home opens a room");
        room.items.set(3, shared_place("own", "@alice:example.org", "Alice", true));
    }),
    ("location-place", |s| {
        places(s, true);
        location::preview_place(s, "pin");
    }),
    ("location-share", |s| {
        places(s, true);
        location::preview_share(s, Some(tower()));
    }),
    ("location-share-ask", |s| {
        places(s, false);
        location::preview_share(s, None);
    }),
    ("location-live", |s| {
        places(s, true);
        let until = now() + 40 * 60_000;
        location::preview_sharing(s, until);
        let live = |id: &str, sender: &str, name: &str, minutes_ago: i64, live: bool| {
            let content = Content::LiveLocation(LiveLocation {
                place: Some(tower()),
                description: None,
                updated: Some(now() - 60_000),
                live,
                until,
            });
            Arc::new(TimelineRow::Event(Box::new(EventRow { content, editable: false, ..message(id, sender, name, minutes_ago, "") })))
        };
        let room = session(s).room.as_mut().expect("home opens a room");
        room.items.truncate(2);
        room.items.push_back(live("ended", "@bob:example.org", "Bob", 30, false));
        room.items.push_back(live("live", "@alice:example.org", "Alice", 20, true));
    }),
    ("location-thread", |s| {
        thread(s);
        location::preview_maps(s, &[tower()], street_tile);
        let thread = session(s).room.as_mut().and_then(|room| room.right.thread.as_mut()).expect("a thread is open");
        thread.items.push_back(shared_place("pin", "@bob:example.org", "Bob", false));
    }),
    ("toasts", |s| {
        home(s);
        s.toast("Link copied", false);
        s.toast("Couldn't open the file chooser: no portal available", true);
    }),
    ("downloads", |s| {
        home(s);
        let running = |received, total| SaveState::Running { received, total };
        downloads::preview(session(s), [("backup-2026-12.tar.zst", running(7_340_032, None)), ("Team offsite recording.mkv", running(148_897_792, Some(354_418_688)))]);
    }),
    ("downloads-done", |s| {
        home(s);
        downloads::preview(session(s), [("Team offsite recording.mkv", SaveState::Done)]);
    }),
    ("downloads-failed", |s| {
        home(s);
        s.toast("Link copied", false);
        downloads::preview(session(s), [("Team offsite recording.mkv", SaveState::Failed("Couldn't save the file: No space left on device (os error 28)".into()))]);
    }),
];

/// A message with a mention, a list and inline formatting in the rich text editor.
fn rich_message() -> TextEdit {
    crate::ui::format::restore(
        "",
        Some(
            "<p><strong>Release plan</strong> for <a href=\"https://matrix.to/#/@bob:example.org\">Bob</a>, see <code>CHANGELOG</code></p>\
             <ul><li>Tag <em>1.0</em></li><li>Publish <a href=\"https://example.org\">the notes</a></li></ul><blockquote><p>Ship it</p></blockquote>",
        ),
        true,
    )
}

fn command(s: &mut State, typed: &str) {
    session(s).room.as_mut().expect("home opens a room").composer = TextEdit::new(typed);
    crate::ui::autocomplete::refresh(s, "!design:example.org");
}

fn staged(name: &str, size: u64, image: Option<Arc<[u8]>>) -> StagedFile {
    let mime = if image.is_some() { "image/png" } else { "application/octet-stream" };
    StagedFile { source: UploadSource::Data { bytes: Arc::from([]), name: name.into() }, name: name.into(), mime: mime.into(), size, image }
}

/// Files being sent: queued, on their way, and failed.
fn uploading(s: &mut State) {
    home(s);
    let room = session(s).room.as_mut().expect("home opens a room");
    let media = |name: &str, size: u64| Media {
        name: name.into(),
        source: MediaRef::preview(&format!("mxc://send-queue.localhost/{name}")),
        thumbnail: None,
        mime: None,
        size: Some(size),
        width: Some(640),
        height: Some(360),
        duration_ms: None,
        voice: None,
        caption: None,
    };
    let row = |id: &str, content: Content, send: SendState| {
        Arc::new(TimelineRow::Event(Box::new(EventRow { event_id: None, content, send, ..message(id, "@alice:example.org", "Alice", 0, "") })))
    };
    let caption = Some(RichText::plain_text("The new room list"));
    room.items.push_back(row("u1", Content::Image(Media { caption, ..media("room-list.png", 482_133) }), SendState::Uploading { sent: 62, total: 100 }));
    room.items.push_back(row("u2", Content::File(media("notes.pdf", 1_482_133)), SendState::Sending));
    room.items.push_back(row("u3", Content::File(media("demo.webm", 9_000_000)), SendState::Failed { recoverable: true, reason: "network error".into() }));
}

/// Link previews under messages: one with a thumbnail, then one without.
fn url_previews(s: &mut State) {
    home(s);
    let image = MediaRef::preview("mxc://example.org/preview");
    s.images.loaded(
        image.key().clone(),
        MediaSize::Thumbnail(320),
        Ok(Arc::from(&include_bytes!("../../../../assets/app-icon/ferrune-256.png")[..])),
    );
    let session = session(s);
    session.features.url_previews.seed([
        LinkPreview {
            url: "https://example.org/article".into(),
            site_name: Some("Example".into()),
            title: Some("A simple site".into()),
            description: Some("And with a brief description of what sits behind the link.".into()),
            image: Some(image),
            image_size: Some((256, 256)),
            image_bytes: Some(28_288),
        },
        LinkPreview {
            url: "https://rust-lang.org/".into(),
            site_name: Some("rust-lang.org".into()),
            title: Some("Rust Programming Language".into()),
            description: Some(
                "A language empowering everyone to build reliable and efficient software, with a description long enough that it wraps onto a second line and stops there."
                    .into(),
            ),
            image: None,
            image_size: None,
            image_bytes: None,
        },
    ]);
    preview_room(session, &[
        ("p1", "A page worth reading: https://example.org/article"),
        ("p2", "The Rust site has everything: https://rust-lang.org/"),
    ]);
}

/// Two previews under one message, and a message with more links than cards.
fn url_previews_two(s: &mut State) {
    home(s);
    let session = session(s);
    session.features.url_previews.seed([
        LinkPreview {
            url: "https://rust-lang.org/".into(),
            site_name: Some("rust-lang.org".into()),
            title: Some("Rust Programming Language".into()),
            description: Some("A language empowering everyone to build reliable and efficient software.".into()),
            image: None,
            image_size: None,
            image_bytes: None,
        },
        LinkPreview {
            url: "https://matrix.org/".into(),
            site_name: Some("Matrix".into()),
            title: Some("Matrix: an open network for secure, decentralized communication".into()),
            description: None,
            image: None,
            image_size: None,
            image_bytes: None,
        },
    ]);
    preview_room(session, &[
        ("p3", "Compare https://rust-lang.org/ with https://matrix.org/"),
        ("p4", "Three links: https://rust-lang.org/ https://matrix.org/ https://example.org/article"),
    ]);
}

/// Replaces the scene room's timeline with preview messages in an unencrypted room.
fn preview_room(session: &mut Session, messages: &[(&str, &str)]) {
    let room = session.room.as_mut().expect("home opens a room");
    if let Some(details) = room.details.as_mut() {
        details.encrypted = false;
    }
    room.items.clear();
    room.items.push_back(Arc::new(TimelineRow::Start));
    room.items.push_back(Arc::new(TimelineRow::DateDivider { ts: now() - 10 * 60_000 }));
    for (id, body) in messages {
        room.items.push_back(Arc::new(TimelineRow::Event(Box::new(message(id, "@bob:example.org", "Bob", 5, body)))));
    }
    room.version += 1;
}

/// Messages that open with a long link, on their own and grouped, from Carol and from Alice.
fn link_messages() -> Vector<Arc<TimelineRow>> {
    let link = |id: &str, sender: &str, name: &str, minutes_ago| {
        message(id, sender, name, minutes_ago, &format!("https://example.org/design/{id}/room-list-and-timeline is worth a read before the sync"))
    };
    let mut quoting = link("l3", "@alice:example.org", "Alice", 3);
    quoting.reply = Some(ReplyPreview {
        event_id: "$l1".into(),
        sender_name: Some("Carol".into()),
        sender_avatar: None,
        text: Some("The room list and the timeline are worth a read before the sync".into()),
    });
    let mut reacted = link("l4", "@alice:example.org", "Alice", 2);
    reacted.reactions = Box::new([Reaction { key: "🎉".into(), count: 3, mine: true, senders: Box::new(["@alice:example.org".into()]) }]);
    let mut read = link("l5", "@carol:example.org", "Carol", 1);
    read.receipts = Arc::new([ReadReceipt { user: "@dave:example.org".into(), ts: None }]);
    [link("l1", "@carol:example.org", "Carol", 5), link("l2", "@carol:example.org", "Carol", 4), quoting, reacted, read]
        .into_iter()
        .map(|row| Arc::new(TimelineRow::Event(Box::new(row))))
        .collect()
}

/// The home room ending in [`link_messages`], the pointer on a grouped one.
fn links(s: &mut State, layout: MessageLayout) {
    home(s);
    s.desktop.prefs.message_layout = layout;
    let room = session(s).room.as_mut().expect("home opens a room");
    room.items.append(link_messages());
    room.hover = Some("l2".into());
}

/// A thread of [`link_messages`] in the right panel, the pointer on a grouped one.
fn links_thread(s: &mut State) {
    let room = session(s).room.as_mut().expect("home opens a room");
    let mut view = RoomView::new("$l1".into(), true);
    view.items = link_messages();
    view.pagination = Pagination::ReachedStart;
    view.hover = Some("l2".into());
    room.right.thread = Some(Box::new(view));
    room.right.open = Panel::Thread;
    room.hover = None;
}

/// Alice in the Design room's call with three others, one with the camera on; `presenting`
/// adds Bob's screen share. Video is a synthetic test picture.
fn call(s: &mut State, presenting: bool) {
    home(s);
    let participant = |user: &str, name: &str, local: bool| CallParticipant {
        user_id: user.into(),
        device_id: "DEVICE".into(),
        name: name.into(),
        avatar: None,
        local,
        connected: true,
        muted: false,
        speaking: false,
        undecryptable: false,
        camera: None,
        screen: None,
    };
    let participants = vec![
        CallParticipant { camera: Some(VideoFeed::new()), ..participant("@alice:example.org", "Alice", true) },
        CallParticipant { speaking: true, screen: presenting.then(VideoFeed::new), ..participant("@bob:example.org", "Bob", false) },
        CallParticipant { muted: true, ..participant("@carol:example.org", "Carol", false) },
        CallParticipant { connected: false, ..participant("@dave:example.org", "Dave", false) },
    ];
    crate::ui::call::apply(
        s,
        ferrune_core::Event::Call(Some(Box::new(CallState {
            room: "!design:example.org".into(),
            phase: CallPhase::Connected,
            encrypted: true,
            microphone: true,
            camera: true,
            screen: false,
            participants,
        }))),
    );
    let call = s.calls.call.as_ref().expect("scene call");
    for (n, feed) in call.participants.iter().flat_map(|p| [&p.camera, &p.screen]).flatten().enumerate() {
        let surface = s.calls.surface(feed).expect("a surface per feed");
        surface.push_bytes(rune::native_surface::synthetic(1280, 720, n as u64 * 40), 1).expect("valid picture");
    }
}

/// The settings of the Design room on `tab`, for its admin.
fn room_settings(s: &mut State, tab: room_settings::Tab) {
    home(s);
    let user = |id: &str, name: &str, level, is_self| RoomUser {
        id: id.into(),
        name: name.into(),
        avatar: None,
        power: Power::Level(level),
        is_self,
        can_change: true,
    };
    let space = |id: &str, name: Option<&str>, parent| SpaceOption { id: id.into(), name: name.map(Arc::from), avatar: None, parent };
    let version = |id: &str, stable, spaces| RoomVersion { id: id.into(), stable, knock: true, spaces, knock_spaces: spaces };
    let config = RoomConfig {
        id: "!design:example.org".into(),
        display_name: "Design".into(),
        name: Some("Design".into()),
        topic: Some("Element-style UI for Ferrune".into()),
        avatar: None,
        is_space: false,
        encrypted: true,
        tombstoned: false,
        main_address: Some("#design:example.org".into()),
        alt_addresses: Box::new(["#ferrune-design:example.org".into()]),
        local_addresses: Some(Box::new(["#design:example.org".into(), "#ferrune-design:example.org".into()])),
        listed: Some(false),
        server: "example.org".into(),
        access: Access::Spaces { spaces: Box::new(["!ferrune:example.org".into()]), knock: true },
        spaces: Box::new([
            space("!ferrune:example.org", Some("Ferrune"), true),
            space("!rustlang:example.org", Some("Rust"), false),
            space("!unknown:example.org", None, false),
        ]),
        supports_knock: true,
        supports_spaces: true,
        supports_knock_spaces: true,
        history: HistoryAccess::Shared,
        guests: Some(false),
        power: Power::Level(100),
        levels: Levels::new(|permission| match permission {
            Permission::DefaultRole | Permission::SendMessages | Permission::SendReactions | Permission::RedactOwn | Permission::Invite => 0,
            Permission::PowerLevels | Permission::ServerAcl | Permission::Encryption | Permission::History => 100,
            Permission::Widgets => 75,
            Permission::Upgrade => 150,
            _ => 50,
        }),
        users: Box::new([
            user("@alice:example.org", "Alice", 100, true),
            user("@bob:example.org", "Bob", 50, false),
            user("@carol:example.org", "Carol", 42, false),
            user("@dave:example.org", "Dave", -1, false),
        ]),
        banned: Box::new([BannedUser {
            id: "@spammer:example.org".into(),
            name: "Spammer".into(),
            avatar: None,
            reason: Some("Advertising".into()),
            by: "Bob".into(),
            can_unban: true,
        }]),
        notify: NotifyMode::MentionsAndKeywords,
        favourite: true,
        low_priority: false,
        version: "10".into(),
        versions: Some(RoomVersions { recommended: "12".into(), available: Box::new([version("7", true, false), version("10", true, true), version("11", true, true), version("12", true, true)]) }),
        predecessor: Some(RoomLink { id: "!design0:example.org".into(), via: Box::new(["example.org".into()]) }),
    };
    let mut view = room_settings::SettingsView::new(config.id.clone());
    view.tab = tab;
    view.update(config);
    session(s).features.room_settings.view = Some(Box::new(view));
}

/// The same for a public space.
fn space_settings(s: &mut State, tab: room_settings::Tab) {
    room_settings(s, tab);
    let config = settings_view(s).config.as_mut().expect("scene settings");
    config.is_space = true;
    config.encrypted = false;
    config.display_name = "Ferrune".into();
    config.access = Access::Public;
}

fn settings_view(s: &mut State) -> &mut room_settings::SettingsView {
    session(s).features.room_settings.view.as_mut().expect("scene settings")
}

fn delete_room(s: &mut State, blockers: &[&str], stage: room_settings::DeleteStage) {
    home(s);
    let room: Arc<str> = "!design:example.org".into();
    session(s).features.room_settings.delete = Some(room_settings::DeleteDialog {
        room: room.clone(),
        check: Some(DeleteCheck {
            room,
            name: "Design".into(),
            is_space: false,
            others: 5,
            blockers: blockers.iter().map(|name| Arc::from(*name)).collect(),
            allowed: true,
            server: false,
        }),
        reason: TextEdit::default(),
        stage,
    });
}

fn attachment(name: &str, mime: &str, duration_ms: u64) -> Media {
    Media {
        name: name.into(),
        source: MediaRef::preview(&format!("mxc://example.org/{}", name.replace(' ', "-"))),
        thumbnail: None,
        mime: Some(mime.into()),
        size: Some(1_204_133),
        width: None,
        height: None,
        duration_ms: Some(duration_ms),
        voice: None,
        caption: None,
    }
}

fn waveform() -> Arc<[f32]> {
    (0..100).map(|i| i as f32).map(|i| (0.55 + 0.45 * (i * 0.21).sin()) * (0.6 + 0.4 * (i * 1.3).cos()).abs()).collect()
}

/// Adds `messages` to the open room.
fn say(s: &mut State, messages: impl IntoIterator<Item = EventRow>) {
    let room = session(s).room.as_mut().expect("home opens a room");
    room.items.extend(messages.into_iter().map(|message| Arc::new(TimelineRow::Event(Box::new(message)))));
}

/// Plays `track`, message `id`, from `position`, as the bytes of a quiet tone.
pub fn play(s: &mut State, track: &player::Track, id: &str, position: f64) {
    const RATE: u32 = 8000;
    let samples: Vec<u8> = (0..RATE * 30).map(|i| ((f64::from(i) * 0.3).sin() * 3000.0) as i16).flat_map(i16::to_le_bytes).collect();
    let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend((samples.len() as u32).to_le_bytes());
    wav.extend(samples);
    player::seek(s, track, position, true);
    player::toggle(s, track, player::Place::Message { view: "!design:example.org".into(), id: id.into() });
    player::loaded(s, &track.key, player::Clip::new(wav.into()));
}

/// Two voice messages, the first one playing.
fn voice_messages(s: &mut State) {
    home(s);
    let voice = |name: &str, ms| Media { voice: Some(waveform()), ..attachment(name, "audio/ogg", ms) };
    let playing = voice("Voice message 1", 30_000);
    let track = player::Track::remote(&playing, player::Kind::Voice);
    say(s, [
        EventRow { content: Content::Audio(playing), ..message("v1", "@bob:example.org", "Bob", 1, "") },
        EventRow { content: Content::Audio(voice("Voice message 2", 74_000)), ..message("v2", "@alice:example.org", "Alice", 0, "") },
    ]);
    play(s, &track, "$v1", 11.0);
}

/// Two audio files: one that was started, one that can't be played.
fn audio_files(s: &mut State) {
    home(s);
    let song = attachment("Interview with Carol.mp3", "audio/mpeg", 185_000);
    let broken = attachment("Old recording.amr", "audio/amr", 12_000);
    let (played, failed) = (player::Track::remote(&song, player::Kind::Audio), player::Track::remote(&broken, player::Kind::Audio));
    say(s, [
        EventRow { content: Content::Audio(song), ..message("a1", "@bob:example.org", "Bob", 1, "") },
        EventRow { content: Content::Audio(broken), ..message("a2", "@alice:example.org", "Alice", 0, "") },
    ]);
    player::seek(s, &played, 62.0, true);
    player::toggle(s, &failed, player::Place::Message { view: "!design:example.org".into(), id: "$a2".into() });
    player::loaded(s, &failed.key, Err("404 Not Found".into()));
}

/// A video open and playing in the viewer, over its message in the timeline.
fn video(s: &mut State) {
    let key = open_video(s);
    player::loaded(s, &key, player::Clip::new(CLIP.into()));
}

/// The viewer waiting for the video that `player::loaded` takes by the returned key.
pub fn open_video(s: &mut State) -> Arc<str> {
    home(s);
    let media = Media { width: Some(480), height: Some(270), ..attachment("Demo.mp4", "video/mp4", 3000) };
    let key = media.source.key().clone();
    say(s, [EventRow { content: Content::Video(media), ..message("video", "@bob:example.org", "Bob", 1, "") }]);
    crate::ui::lightbox::open(s, "video");
    key
}

/// A three-second test clip with sound, made with GStreamer's test sources.
pub const CLIP: &[u8] = include_bytes!("../../../../assets/preview/clip.mp4");


/// A verification with another device of ours (`own`) or with Bob.
fn verification(s: &mut State, own: bool, stage: VerificationStage) {
    home(s);
    let (user, name) = if own { ("@alice:example.org", "Alice") } else { ("@bob:example.org", "Bob") };
    let peer = VerificationPeer { user: user.into(), name: name.into(), own };
    crate::ui::security::show_verification(s, Some(Verification { peer, stage }));
}

fn reset(s: &mut State, step: ResetStep) {
    home(s);
    session(s).dialog = Some(Dialog::ResetIdentity(step));
}

/// Bob's identity isn't the one we knew, or had verified.
fn identity_changed(s: &mut State, was_verified: bool) {
    home(s);
    let change = IdentityChange { user: "@bob:example.org".into(), name: "Bob".into(), was_verified };
    session(s).features.security.set_identities("!design:example.org".into(), Arc::new([change]));
}

fn tower() -> Place {
    Place::new(48.8584, 2.2945).expect("on Earth")
}

fn shared_place(id: &str, sender: &str, name: &str, own: bool) -> Arc<TimelineRow> {
    let content = Content::Location(Location {
        place: Some(tower()),
        body: "Location geo:48.8584,2.2945".into(),
        description: None,
        own,
        ts: Some(now() - 60_000),
    });
    Arc::new(TimelineRow::Event(Box::new(EventRow { content, editable: false, ..message(id, sender, name, 1, "") })))
}

/// A pin of Bob's and Carol's own position in the room, before or after maps are allowed.
fn places(s: &mut State, maps: bool) {
    home(s);
    if maps {
        location::preview_maps(s, &[tower()], street_tile);
    }
    let room = session(s).room.as_mut().expect("home opens a room");
    room.items.truncate(2);
    room.items.push_back(shared_place("pin", "@bob:example.org", "Bob", false));
    room.items.push_back(shared_place("own", "@carol:example.org", "Carol", true));
}

/// A map tile drawn here: blocks, streets, a park and a river that run on into the next tile.
fn street_tile(tile: TileId) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(256 * 256 * 4);
    for row in 0..256u32 {
        for column in 0..256u32 {
            let (x, y) = (tile.x % 64 * 256 + column, tile.y % 64 * 256 + row);
            let river = (y as f32 - 300.0 * (x as f32 / 420.0).sin()).rem_euclid(1500.0) < 70.0;
            let street = x % 96 < 7 || (y + x / 5) % 72 < 6;
            let park = (x / 96 + (y + x / 5) / 72 * 3) % 7 == 0;
            let [r, g, b] = match (river, street, park) {
                (true, ..) => [170, 211, 223],
                (_, true, _) => [255, 255, 255],
                (.., true) => [200, 230, 190],
                _ => [232, 226, 216],
            };
            pixels.extend_from_slice(&[r, g, b, 255]);
        }
    }
    pixels
}

fn session(s: &mut State) -> &mut Session {
    s.session_mut().expect("scene has a session")
}

fn message_forward(s: &mut State) {
    home(s);
    crate::ui::message_menu::open_forward(s, "!design:example.org", "e5");
    let rooms: Box<[_]> = session(s).rooms.iter().cloned().collect();
    if let Some(forward) = session(s).features.message_menu.forward.as_mut() {
        forward.rooms = rooms;
        forward.loaded = true;
        forward.status.insert("!bob:example.org".into(), crate::ui::message_menu::ForwardStatus::Sent);
        forward.status.insert("!rust:example.org".into(), crate::ui::message_menu::ForwardStatus::Sending);
        forward.status.insert(
            "!ops:example.org".into(),
            crate::ui::message_menu::ForwardStatus::Failed("The server rejected the message".into()),
        );
    }
}

fn message_source(s: &mut State) {
    home(s);
    crate::ui::message_menu::open_source(s, "!design:example.org", "e5");
    let original = "{\n  \"type\": \"m.room.encrypted\",\n  \"event_id\": \"$e5\",\n  \"sender\": \"@bob:example.org\",\n  \"content\": {\n    \"algorithm\": \"m.megolm.v1.aes-sha2\",\n    \"ciphertext\": \"AwgAEnB...\"\n  }\n}";
    let decrypted = "{\n  \"type\": \"m.room.message\",\n  \"event_id\": \"$e5\",\n  \"sender\": \"@bob:example.org\",\n  \"content\": {\n    \"msgtype\": \"m.text\",\n    \"body\": \"Shipped the new room list 🎉\"\n  }\n}";
    if let Some(source) = session(s).features.message_menu.source.as_mut() {
        source.loading = false;
        source.room_id = Some("!design:example.org".into());
        source.original = Some(original.into());
        source.decrypted = Some(decrypted.into());
        source.tab = crate::ui::message_menu::SourceTab::Decrypted;
    }
}

fn right(s: &mut State, panel: Panel) {
    home(s);
    session(s).room.as_mut().expect("home opens a room").right.open = panel;
}

/// The files panel on `tab`, with pictures over three months and a few documents.
fn files(s: &mut State, tab: ferrune_core::FileTab, state: ferrune_core::FilesState) {
    use ferrune_core::{FileKind, SharedFile};
    right(s, Panel::Files);
    let day = 86_400_000;
    let file = |id: String, kind: FileKind, name: &str, sender: &str, days_ago: i64, size: u64| {
        Arc::new(SharedFile {
            event: id.as_str().into(),
            sender: format!("@{}:example.org", sender.to_lowercase()).into(),
            sender_name: sender.into(),
            ts: now() - days_ago * day,
            kind,
            media: Media {
                name: name.into(),
                source: MediaRef::preview(&format!("mxc://example.org/{id}")),
                thumbnail: None,
                mime: None,
                size: Some(size),
                width: None,
                height: None,
                duration_ms: (kind == FileKind::Video).then_some(83_000),
                voice: None,
                caption: None,
            },
        })
    };
    let media = (0..19).map(|i| {
        let kind = if i % 5 == 3 { FileKind::Video } else { FileKind::Image };
        file(format!("m{i}"), kind, "room-list.png", if i % 2 == 0 { "Bob" } else { "Carol" }, i * 4, 482_133)
    });
    let files = [
        ("Release checklist.pdf", FileKind::File, "Dave", 1, 1_482_133),
        ("standup-recording.ogg", FileKind::Audio, "Carol", 3, 5_120_000),
        ("A very long file name that does not fit into the panel.tar.gz", FileKind::File, "Bob", 30, 73_400_320),
        ("tokens.json", FileKind::File, "Alice", 64, 912),
    ];
    let files = files.into_iter().enumerate().map(|(i, (name, kind, sender, ago, size))| file(format!("f{i}"), kind, name, sender, ago, size));
    let found = ferrune_core::RoomFiles {
        room: "!design:example.org".into(),
        media: media.collect(),
        files: files.collect(),
        state,
        searched_to: Some(now() - 80 * day),
    };
    crate::ui::history::preview(session(s), found, tab);
}

/// The export dialog in `state`.
fn export(s: &mut State, state: ferrune_core::ExportState) {
    home(s);
    crate::ui::history::open_export(s);
    session(s).features.history.export.as_mut().expect("just opened").state = Some(state);
}

/// Results of searching for `typed` in the panel beside the room.
fn search(s: &mut State, typed: &str, everywhere: bool) {
    right(s, Panel::Search);
    let hit = |room: &str, room_name: &str, sender: &str, name: &str, minutes_ago: i64, text: &str| {
        let matches = ["filter", "chips"].iter().flat_map(|word| text.match_indices(word)).map(|(at, word)| at as u32..(at + word.len()) as u32);
        let mut matches: Vec<_> = matches.collect();
        matches.sort_unstable_by_key(|range| range.start);
        SearchHit {
            room: room.into(),
            room_name: room_name.into(),
            room_avatar: None,
            event: format!("$hit{minutes_ago}").into(),
            sender: sender.into(),
            sender_name: name.into(),
            sender_avatar: None,
            ts: now() - minutes_ago * 60_000,
            text: Highlighted { text: text.into(), matches: matches.into() },
        }
    };
    let (design, rust) = ("!design:example.org", "!rust:example.org");
    let hits = vec![
        hit(design, "Design", "@bob:example.org", "Bob", 6, "Can we look at the filter chips together?"),
        hit(rust, "Rust Matrix SDK", "@carol:example.org", "Carol", 60 * 5, "The room list filter now drives the chips, so switching between them no longer refetches anything"),
        hit(
            design,
            "Design",
            "@erin:example.org",
            "Erin",
            60 * 24 * 2,
            "…and that leaves the filter row. I tried the chips at 28 and at 32 points, with and without a border, and the smaller ones with a border read best next to the search field. The selected chips need the solid dark fill in light mode and the light one in dark mode, or they disappear. Will push the change…",
        ),
        hit("!bob:example.org", "Bob", "@alice:example.org", "Alice", 60 * 24 * 9, "filter-chips.png · chips with the new filter icon"),
        hit(design, "Design", "@alice:example.org", "Alice", 60 * 24 * 400, "First sketch of the filter chips"),
    ];
    let session = session(s);
    let room = session.room.as_ref().filter(|_| !everywhere).map(|room| room.id.clone());
    session.features.search = SearchState {
        field: TextEdit::new(typed),
        everywhere,
        query: Some(SearchQuery { room, text: typed.into() }),
        hits,
        version: 1,
        ..SearchState::default()
    };
}

fn members() -> Arc<[RoomMember]> {
    [
        ("@alice:example.org", "Alice", Role::Owner, false),
        ("@bob:example.org", "Bob", Role::Moderator, false),
        ("@carol:example.org", "Carol", Role::User, false),
        ("@dave:example.org", "Dave", Role::User, false),
        ("@erin:example.org", "Erin", Role::User, false),
        ("@frank:example.org", "Frank", Role::User, true),
    ]
    .into_iter()
    .map(|(id, name, role, invited)| RoomMember { user_id: id.into(), name: name.into(), avatar: None, role, invited })
    .collect()
}

fn directory() -> Box<[Member]> {
    Box::new([
        Member { user_id: "@carol:example.org".into(), name: "Carol".into(), avatar: None },
        Member { user_id: "@carlos:example.org".into(), name: "Carlos Diaz".into(), avatar: None },
        Member { user_id: "@caroline:matrix.org".into(), name: "Caroline".into(), avatar: None },
    ])
}

fn threads() -> Vector<Arc<ThreadSummary>> {
    let thread = |root: &str, sender: &str, name: &str, text: &str, replies: u32, latest: Option<(&str, &str, i64)>, minutes_ago: i64| {
        Arc::new(ThreadSummary {
            root: root.into(),
            sender: sender.into(),
            sender_name: name.into(),
            sender_avatar: None,
            text: text.into(),
            ts: now() - minutes_ago * 60_000,
            replies,
            latest: latest.map(|(name, text, ago)| ThreadReply { sender_name: name.into(), text: text.into(), ts: now() - ago * 60_000 }),
        })
    };
    [
        thread("$e3", "@bob:example.org", "Bob", "Can we look at the filter chips together?", 4, Some(("Alice", "Sure, after lunch", 1)), 6),
        thread("$t2", "@carol:example.org", "Carol", "Proposal: dark mode tokens", 12, Some(("Dave", "+1 on the contrast fix", 40)), 300),
        thread("$t3", "@erin:example.org", "Erin", "Release notes draft", 1, Some(("Bob", "Looks good!", 2000)), 3000),
    ]
    .into_iter()
    .collect()
}

/// The thread panel open on Bob's question, with its root's summary in the room.
fn thread(s: &mut State) {
    right(s, Panel::Thread);
    let room = session(s).room.as_mut().expect("home opens a room");
    room.right.threads = threads();
    let root = message("e3", "@bob:example.org", "Bob", 6, "Can we look at the filter chips together?");
    let index = room.items.iter().position(|row| crate::app::event(row).is_some_and(|e| &*e.id == "e3")).expect("e3 in home");
    room.items.set(index, Arc::new(TimelineRow::Event(Box::new(EventRow { thread: Some(ThreadInfo { replies: 3, latest: Some("Alice: Sure, after lunch".into()) }), ..root.clone() }))));
    let mut view = RoomView::new("$e3".into(), true);
    view.items = [
        TimelineRow::Event(Box::new(root)),
        TimelineRow::Event(Box::new(message("t1", "@carol:example.org", "Carol", 5, "I can join too"))),
        TimelineRow::Event(Box::new(message("t2", "@bob:example.org", "Bob", 4, "Great, 2pm then?"))),
        TimelineRow::Event(Box::new(message("t3", "@alice:example.org", "Alice", 1, "Sure, after lunch"))),
    ]
    .into_iter()
    .map(Arc::new)
    .collect();
    view.pagination = Pagination::ReachedStart;
    view.composer = TextEdit::new("See you there");
    room.right.thread = Some(Box::new(view));
}

/// Two spaces in the space bar, the first selected with its home open.
fn spaces(s: &mut State) {
    home(s);
    let session = session(s);
    let space = |id: &str, name: &str, rooms: u32, unread: u64, mentions: u64| SpaceSummary {
        id: id.into(),
        name: name.into(),
        avatar: None,
        level: 0,
        rooms,
        unread,
        mentions,
        can_add_children: true,
        can_invite: true,
    };
    session.spaces = Arc::new([space("!ferrune:example.org", "Ferrune", 4, 3, 1), space("!rustlang:example.org", "Rust", 12, 5, 0)]);
    session.space = Some("!ferrune:example.org".into());
    session.room = None;
    session.selected = None;
    let child = |id: &str, name: &str, topic: &str, members: u64, joined: bool, is_space: bool, suggested: bool| SpaceChild {
        id: id.into(),
        name: name.into(),
        topic: Some(topic.into()),
        avatar: None,
        members,
        joined,
        is_space,
        suggested,
        join_rule: JoinRule::Public,
        via: Box::new(["example.org".into()]),
    };
    session.space_home = Some(SpaceHome {
        id: "!ferrune:example.org".into(),
        name: "Ferrune".into(),
        topic: Some("A Rust Matrix client in the style of Element".into()),
        avatar: None,
        members: 42,
        children: Box::new([
            child("!design:example.org", "Design", "Element-style UI for Ferrune", 6, true, false, true),
            child("!ops:example.org", "Ops", "Builds and releases", 4, true, false, false),
            SpaceChild { join_rule: JoinRule::Knock, ..child("!announce:example.org", "Announcements", "News about Ferrune", 40, false, false, true) },
            child("!contrib:example.org", "Contributors", "Rooms for contributors", 18, false, true, false),
        ]),
        loading: false,
        end_reached: true,
        can_add_children: true,
        can_invite: true,
        can_edit_details: true,
    });
}

/// The space home's add-existing dialog with candidates, a selection and a failed room.
fn space_add_existing(s: &mut State) {
    spaces(s);
    let candidate = |id: &str, name: &str, topic: &str, members: u64, is_space: bool| SpaceCandidate {
        id: id.into(),
        name: name.into(),
        topic: Some(topic.into()),
        avatar: None,
        members,
        is_space,
    };
    let mut selected = HashSet::new();
    selected.insert("!random:example.org".into());
    selected.insert("!books:example.org".into());
    let mut progress = HashMap::new();
    progress.insert(
        "!rustlang:example.org".into(),
        ferrune_core::SpaceAddState::Failed("You don't have permission to add rooms to this space".into()),
    );
    let session = session(s);
    session.features.spaces.add = Some(AddDialog {
        space: "!ferrune:example.org".into(),
        space_name: "Ferrune".into(),
        query: TextEdit::default(),
        candidates: Some(Box::new([
            candidate("!ops:example.org", "Ops", "Builds and releases", 4, false),
            candidate("!random:example.org", "Random", "Off-topic chat", 9, false),
            candidate("!rustlang:example.org", "Rust", "Rooms of the Rust community", 12, true),
            candidate("!books:example.org", "Book club", "Next pick: Piranesi", 7, false),
        ])),
        selected,
        progress,
        busy: false,
    });
}

/// The space home's manage mode with one room selected for removal.
fn space_manage(s: &mut State) {
    spaces(s);
    let state = &mut session(s).features.spaces;
    state.manage = true;
    state.selected.insert("!ops:example.org".into());
}

/// The space members panel served over the space home.
fn space_members(s: &mut State) {
    home(s);
    let base = session(s).room.as_ref().and_then(|room| room.details.clone()).expect("home opens a room");
    spaces(s);
    let details = RoomDetails {
        id: "!ferrune:example.org".into(),
        name: "Ferrune".into(),
        topic: Some("A Rust Matrix client in the style of Element".into()),
        is_space: true,
        joined_members: 42,
        ..base
    };
    let mut view = RoomView::new("!ferrune:example.org".into(), false);
    view.details = Some(details);
    view.right.open = Panel::Members;
    view.right.members = Some(members());
    crate::ui::members::refilter(&mut view.right);
    let session = session(s);
    session.selected = Some("!ferrune:example.org".into());
    session.room = Some(view);
}

/// The leave space dialog listing the space's rooms and last-admin warnings.
fn space_leave(s: &mut State) {
    spaces(s);
    let room = |id: &str, name: &str, is_space: bool, is_last_owner: bool| SpaceLeaveRoom {
        id: id.into(),
        name: name.into(),
        avatar: None,
        is_space,
        is_last_owner,
    };
    let session = session(s);
    session.features.spaces.leave = Some(LeaveDialog {
        space: "!ferrune:example.org".into(),
        space_name: "Ferrune".into(),
        rooms: Box::new([
            room("!design:example.org", "Design", false, false),
            room("!ops:example.org", "Ops", false, true),
            room("!announce:example.org", "Announcements", false, false),
            room("!contrib:example.org", "Contributors", true, false),
            room("!ferrune:example.org", "Ferrune", true, true),
        ]),
        choice: LeaveChoice::All,
        selected: HashSet::new(),
        loading: false,
        busy: false,
    });
}

fn credentials(s: &mut State) {
    let mut login = Login::new(None);
    login.step = LoginStep::Credentials;
    login.info = Some(ServerInfo { server: "https://matrix.example.org/".into(), password: true, oauth: true, sso: None });
    login.user = TextEdit::new("alice");
    s.phase = Phase::Login(Box::new(login));
}

fn login(s: &mut State) -> &mut Login {
    match &mut s.phase {
        Phase::Login(login) => login,
        _ => unreachable!("a login scene"),
    }
}

fn providers() -> Arc<[IdentityProvider]> {
    let provider = |name: &str, brand| IdentityProvider { id: name.into(), name: name.into(), brand, icon: None };
    Arc::from([provider("GitHub", Some(Brand::GitHub)), provider("Google", Some(Brand::Google)), provider("Example Corp", None)])
}

/// The "Create account" form, filled in.
fn register(s: &mut State) {
    credentials(s);
    let login = login(s);
    login.info = Some(ServerInfo { server: "https://matrix.example.org/".into(), password: true, oauth: false, sso: None });
    login.creating = true;
    login.step = LoginStep::Register;
    login.register.allowed = Some(Ok(EmailNeed::Optional));
    login.register.username = TextEdit::new("alice");
    login.register.check = Some(UsernameCheck::Available);
    login.register.password = TextEdit::new("correct horse").secure();
    login.register.confirm = TextEdit::new("correct horse").secure();
    login.register.email = TextEdit::new("alice@example.org");
}

fn register_stage(s: &mut State, stage: Stage) {
    register(s);
    let login = login(s);
    login.step = LoginStep::Stage;
    login.register.stage = Some(stage);
}

fn summary(id: &str, name: &str, preview: &str, sender: Option<&str>, minutes_ago: i64, unread: u64, mentions: u64) -> Arc<RoomSummary> {
    Arc::new(RoomSummary {
        id: id.into(),
        name: name.into(),
        avatar: None,
        is_dm: sender.is_none(),
        is_invite: false,
        knocked: false,
        is_space: false,
        encrypted: true,
        favourite: false,
        low_priority: false,
        marked_unread: false,
        has_call: false,
        unread_messages: unread,
        unread_mentions: mentions,
        unread_notifications: unread,
        notify: NotifyMode::Default,
        latest: Some(LatestPreview { sender: sender.map(Arc::from), text: ferrune_core::one_line(preview), ts: now() - minutes_ago * 60_000, failed: false }),
    })
}

/// The explore dialog, with or without its directory dropdown open.
fn explore(open: bool) -> Explore {
    let room = |id: &str, name: &str, topic: &str, members: u64, join_rule: JoinRule, is_space: bool, joined: bool| PublicRoom {
        id: id.into(),
        name: name.into(),
        topic: Some(topic.into()),
        alias: Some(format!("#{}:example.org", name.to_lowercase().replace(' ', "-")).into()),
        avatar: None,
        members,
        join_rule,
        is_space,
        joined,
    };
    Explore {
        query: TextEdit::new("rust"),
        server: None,
        network: RoomNetworkChoice::Matrix,
        room_type: RoomTypeFilterChoice::All,
        servers: vec!["community.example.org".into()],
        networks: Box::new([DirectoryNetwork {
            protocol: "irc".into(),
            instance_id: "irc-freenode".into(),
            description: "Freenode IRC".into(),
        }]),
        menu: open.then_some(ExploreMenu::Server),
        add_server: None,
        add_error: None,
        rooms: vec![
            room("!rust:example.org", "Rust", "Everything Rust", 12_408, JoinRule::Public, false, false),
            room("!sdk:example.org", "Matrix Rust SDK", "Development of matrix-rust-sdk", 1_204, JoinRule::Public, false, true),
            room("!review:example.org", "Design Review", "Weekly review of the UI", 14, JoinRule::Knock, false, false),
            room("!rustspace:example.org", "Rust Community", "Rooms of the Rust community", 3_311, JoinRule::Public, true, false),
        ],
        next: Some("next".into()),
        loading: false,
        busy: false,
    }
}

fn requests() -> Box<[JoinRequest]> {
    [
        ("@bob:example.org", "Bob", Some("I'd like to help with the Element-style UI."), false),
        ("@carol:example.org", "Carol", Some("Carol from the design team; we met at the meetup."), true),
        ("@dave:example.org", "Dave", None, false),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (id, name, reason, seen))| JoinRequest {
        user_id: id.into(),
        name: name.into(),
        avatar: None,
        ts: Some(now() - (i as i64 + 1) * 7 * 60_000),
        reason: reason.map(Arc::from),
        seen,
    })
    .collect()
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn add_poll(s: &mut State, id: &str, poll: Poll) {
    let room = session(s).room.as_mut().expect("home opens a room");
    let mut row = message(id, "@alice:example.org", "Alice", 1, "");
    row.content = Content::Poll(poll);
    room.items.push_back(Arc::new(TimelineRow::Event(Box::new(row))));
    room.version += 1;
}

pub fn message(id: &str, sender: &str, name: &str, minutes_ago: i64, body: &str) -> EventRow {
    EventRow {
        id: id.into(),
        item: ItemKey::preview(id),
        event_id: Some(format!("${id}").into()),
        sender: sender.into(),
        sender_name: name.into(),
        sender_avatar: None,
        own: sender == "@alice:example.org",
        ts: now() - minutes_ago * 60_000,
        content: Content::Text { kind: TextKind::Text, body: RichText::plain_text(body), only_emoji: false },
        reply: None,
        thread: None,
        reactions: Box::new([]),
        receipts: Arc::new([]),
        edited: false,
        send: SendState::Remote,
        shield: Shield::None,
        editable: sender == "@alice:example.org",
        can_reply: true,
    }
}

fn sticker_packs() -> Box<[StickerPack]> {
    let sticker = |shortcode: &str, body: &str, name: &str| {
        let url = format!("mxc://example.org/{name}");
        Sticker {
            shortcode: shortcode.into(),
            body: body.into(),
            url: url.as_str().into(),
            media: MediaRef::preview(&url),
            width: Some(128),
            height: Some(128),
            size: Some(24_000),
            mimetype: Some("image/png".into()),
        }
    };
    let pack = |id: &str,
                name: &str,
                room: Option<&str>,
                room_name: Option<&str>,
                state_key: Option<&str>,
                own: bool,
                enabled: bool,
                stickers: Vec<Sticker>| StickerPack {
        id: id.into(),
        name: name.into(),
        room: room.map(Arc::from),
        room_name: room_name.map(Arc::from),
        state_key: state_key.map(Arc::from),
        own,
        enabled,
        usage: StickerUsage::BOTH,
        attribution: None,
        avatar: None,
        stickers: stickers.into_boxed_slice(),
    };
    Box::new([
        pack(
            "own",
            "My stickers",
            None,
            None,
            None,
            true,
            true,
            vec![
                sticker("cat", "Cat", "cat"),
                sticker("party", "Party parrot", "party"),
                sticker("wave", "Wave", "wave"),
                sticker("coffee", "Coffee", "coffee"),
                sticker("rocket", "Rocket", "rocket"),
                sticker("heart", "Heart", "heart"),
            ],
        ),
        pack(
            "!design:example.org:",
            "Design stickers",
            Some("!design:example.org"),
            Some("Design"),
            Some(""),
            false,
            false,
            vec![sticker("ship", "Ship it", "ship"), sticker("review", "Needs review", "review"), sticker("lunch", "Lunch", "lunch")],
        ),
        pack(
            "!ferrune:example.org:brand",
            "Ferrune",
            Some("!ferrune:example.org"),
            Some("Ferrune"),
            Some("brand"),
            false,
            true,
            vec![sticker("ferrune", "Ferrune", "ferrune"), sticker("thanks", "Thank you", "thanks")],
        ),
    ])
}

fn stickers_picker(s: &mut State, with_packs: bool) {
    home(s);
    let session = session(s);
    let state = &mut session.features.stickers;
    if with_packs {
        state.preview_packs(sticker_packs());
        let packs = &state.packs;
        let find = |pack: &str, shortcode: &str| {
            packs
                .iter()
                .find(|candidate| candidate.id.as_ref() == pack)
                .and_then(|pack| pack.stickers.iter().find(|sticker| sticker.shortcode.as_ref() == shortcode))
                .cloned()
                .expect("scene sticker")
        };
        let recent = vec![
            (Arc::from("own"), find("own", "cat")),
            (Arc::from("!design:example.org:"), find("!design:example.org:", "ship")),
        ];
        state.preview_recent(recent);
    }
    state.preview_picker("!design:example.org".into(), "sticker-button".into());
}

fn stickers_manage(s: &mut State) {
    home(s);
    session(s).features.stickers.preview_packs(sticker_packs());
    crate::ui::stickers::open_manage(s);
}

pub fn home(s: &mut State) {
    let rooms: Vector<Arc<RoomSummary>> = [
        summary("!design:example.org", "Design", "Shipped the new room list 🎉", Some("Bob"), 2, 3, 1),
        summary("!bob:example.org", "Bob", "Lunch at 1?", None, 14, 1, 0),
        summary("!rust:example.org", "Rust Matrix SDK", "Timeline pagination is in", Some("Carol"), 55, 0, 0),
        summary("!ops:example.org", "Ops", "Deploy checklist:\n- migrate database\n- roll web tier\n- flush caches\n- verify health checks\n- announce in #general", Some("Dave"), 180, 0, 0),
        summary("!carol:example.org", "Carol", "Thanks!", None, 60 * 26, 0, 0),
        summary("!random:example.org", "Random", "🐈", Some("Erin"), 60 * 24 * 3, 0, 0),
        summary("!books:example.org", "Book club", "Next pick: Piranesi", Some("Frank"), 60 * 24 * 12, 0, 0),
    ]
    .into_iter()
    .collect();

    let mut reply = message("e4", "@alice:example.org", "Alice", 3, "Yes! Let's review it at the sync tomorrow.");
    reply.reply = Some(ReplyPreview {
        event_id: "$e3".into(),
        sender_name: Some("Bob".into()),
        sender_avatar: None,
        text: Some("Can we look at the filter chips together?".into()),
    });
    let mut reacted = message("e5", "@bob:example.org", "Bob", 2, "Shipped the new room list 🎉");
    reacted.reactions = Box::new([
        Reaction { key: "🎉".into(), count: 3, mine: true, senders: Box::new(["@alice:example.org".into()]) },
        Reaction { key: "👍".into(), count: 1, mine: false, senders: Box::new(["@carol:example.org".into()]) },
    ]);
    reacted.receipts = Arc::new([
        ReadReceipt { user: "@carol:example.org".into(), ts: Some(now() - 60_000) },
        ReadReceipt { user: "@dave:example.org".into(), ts: None },
    ]);
    let items: Vector<Arc<TimelineRow>> = [
        TimelineRow::Start,
        TimelineRow::DateDivider { ts: now() - 60 * 60_000 },
        TimelineRow::Event(Box::new(EventRow {
            content: Content::State { kind: StateKind::Membership, text: "Carol joined the room".into() },
            ..message("e1", "@carol:example.org", "Carol", 50, "")
        })),
        TimelineRow::Event(Box::new(message("e3", "@bob:example.org", "Bob", 6, "Can we look at the filter chips together?"))),
        TimelineRow::Event(Box::new(message("e3b", "@bob:example.org", "Bob", 5, "The unread one feels a bit heavy in dark mode."))),
        TimelineRow::Event(Box::new(reply)),
        TimelineRow::Event(Box::new(reacted)),
    ]
    .into_iter()
    .map(Arc::new)
    .collect();

    s.phase = Phase::Session(Box::new(Session {
        account: Account { user_id: "@alice:example.org".into(), device_id: "FERRUNE".into(), display_name: Some("Alice".into()), avatar: None },
        sync: SyncStatus::Running,
        rooms,
        rooms_version: 1,
        room_count: Some(7),
        filter: RoomFilter::All,
        search: TextEdit::default(),
        visible_rooms: Vec::new(),
        visible_range: (0, 20),
        room_menu: None,
        selected: Some("!design:example.org".into()),
        room: Some(RoomView {
            id: "!design:example.org".into(),
            details: Some(RoomDetails {
                id: "!design:example.org".into(),
                name: "Design".into(),
                topic: Some("Element-style UI for Ferrune".into()),
                avatar: None,
                encrypted: true,
                is_dm: false,
                joined_members: 6,
                can_send: true,
                can_redact_others: false,
                is_invite: false,
                knocked: false,
                inviter: None,
                tombstoned: false,
                successor: None,
                predecessor: None,
                left: false,
                is_space: false,
                public: false,
                alias: Some("#design:example.org".into()),
                favourite: false,
                low_priority: false,
                notify: NotifyMode::Default,
                unread_messages: 0,
                unread_mentions: 0,
                pinned: Box::new([]),
                perms: Permissions { invite: true, kick: true, ban: true, edit_details: true, pin: true, roles: true, upgrade: true },
            }),
            items,
            version: 1,
            pagination: Pagination::ReachedStart,
            typing: Typing { names: Box::new(["Carol".into()]) },
            composer: TextEdit::default(),
            mode: ComposerMode::Normal,
            compose: Default::default(),
            at_bottom: true,
            hover: None,
            menu: None,
            receipts_hover: None,
            receipts_dialog: None,
            profiles: [
                ("@carol:example.org", "Carol"),
                ("@dave:example.org", "Dave"),
            ]
            .into_iter()
            .map(|(id, name)| (Arc::from(id), Some(Member { user_id: id.into(), name: name.into(), avatar: None })))
            .collect(),
            typing_sent: false,
            autocomplete: None,
            drop_hover: false,
            is_thread: false,
            right: RightPanel::default(),
            nav: Default::default(),
        }),
        security: Security::default(),
        verification: None,
        dialog: None,
        account_menu: false,
        emoji: EmojiState::default(),
        lightbox: None,
        settings: None,
        settings_data: SettingsData::default(),
        spaces: Arc::new([]),
        space: None,
        space_home: None,
        compose_menu: false,
        room_dialog: None,
        switcher: None,
        features: Default::default(),
    }));
}

#[cfg(any(windows, target_os = "macos", test))]
fn popup(s: &mut State, status: Update) {
    home(s);
    s.updates.status = status;
}

#[cfg(any(windows, target_os = "macos", test))]
fn updates(s: &mut State, tab: Tab, status: Update) {
    settings(s, tab);
    s.updates.status = status;
}

/// The settings dialog on `tab`, with what the engine reports for a password account.
fn settings(s: &mut State, tab: Tab) {
    home(s);
    let (system_font, monospace_font) = (s.desktop.prefs.system_font.clone(), s.desktop.prefs.monospace_font.clone());
    let session = session(s);
    session.security = Security { trust: DeviceTrust::Verified, recovery: Recovery::Enabled, backup_enabled: true, has_other_devices: true };
    session.settings_data = SettingsData {
        account: Some(AccountInfo {
            homeserver: "https://matrix.example.org/".into(),
            manager: AccountManager::Homeserver,
            can_change_password: true,
            cross_signing: CrossSigning { master: true, self_signing: true, user_signing: true },
        }),
        devices: Some(Arc::from([
            Device { id: "FERRUNE".into(), name: Some("Ferrune (Linux)".into()), last_seen_ts: Some(now()), last_seen_ip: Some("192.0.2.10".into()), verified: true, current: true },
            Device { id: "PHONEXYZ".into(), name: Some("Element X (Android)".into()), last_seen_ts: Some(now() - 3 * 3_600_000), last_seen_ip: Some("198.51.100.4".into()), verified: true, current: false },
            Device { id: "OLDWEB".into(), name: Some("app.element.io: Firefox on Windows".into()), last_seen_ts: Some(now() - 40 * 86_400_000), last_seen_ip: None, verified: false, current: false },
        ])),
        push: Some(PushSettings {
            enabled: true,
            direct_all: true,
            group_all: false,
            user_mentions: true,
            room_mentions: true,
            invites: true,
            calls: true,
            keywords: Arc::from([Arc::from("ferrune"), Arc::from("release")]),
        }),
        ignored: Arc::from([Arc::from("@spammer:example.org")]),
    };
    session.settings = Some(Box::new(SettingsView {
        tab,
        display_name: TextEdit::new("Alice"),
        keyword: TextEdit::default(),
        sans_font: TextEdit::new(system_font.as_str()),
        mono_font: TextEdit::new(monospace_font.as_str()),
        language_open: false,
        form: None,
        busy: None,
        error: None,
    }));
}

/// The home room in the bubbles layout, with own and other bubbles, a reply, media,
/// reactions, a thread summary and receipts.
fn bubbles(s: &mut State) {
    home(s);
    s.desktop.prefs.message_layout = MessageLayout::Bubbles;
    let room = session(s).room.as_mut().expect("home opens a room");
    let mut own = message("e6", "@alice:example.org", "Alice", 1, "Sounds great — I'll bring the mockups.");
    own.receipts = Arc::new([ReadReceipt { user: "@carol:example.org".into(), ts: Some(now() - 30_000) }]);
    let mut media = message("e7", "@bob:example.org", "Bob", 1, "The new room list");
    media.content = Content::Image(Media {
        name: "room-list.png".into(),
        source: MediaRef::preview("mxc://example.org/room-list"),
        thumbnail: None,
        mime: Some("image/png".into()),
        size: Some(482_133),
        width: Some(640),
        height: Some(360),
        duration_ms: None,
        voice: None,
        caption: Some(RichText::plain_text("The new room list")),
    });
    media.reactions = Box::new([Reaction { key: "🎉".into(), count: 2, mine: true, senders: Box::new(["@alice:example.org".into()]) }]);
    let mut threaded = message("e8", "@carol:example.org", "Carol", 0, "Should we ship the bubble layout too?");
    threaded.thread = Some(ThreadInfo { replies: 4, latest: Some("Bob: Yes, it looks great".into()) });
    room.items.push_back(Arc::new(TimelineRow::Event(Box::new(own))));
    room.items.push_back(Arc::new(TimelineRow::Event(Box::new(media))));
    room.items.push_back(Arc::new(TimelineRow::Event(Box::new(threaded))));
    room.hover = Some("e8".into());
}
