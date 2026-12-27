//! Encryption flows: confirming this device's identity, recovery keys, resetting the identity,
//! verifying another device or user by QR code or emoji, and contacts whose identity changed.

use std::sync::Arc;

use ferrune_core::{
    Command, CryptoRequest, CryptoUpdate, IdentityChange, IdentityReset, SettingsRequest, VideoFeed, Zeroizing,
    vm::{DeviceTrust, QrCode, Recovery, ScanCamera, Verification, VerificationPeer, VerificationStage as Stage},
};
use ferrune_l10n::tr;
use rune::{El, FileDialogOptions, ImageFilter, NativeSurface, Pixels, SurfaceFit, TextEdit, Tx, col, el, icon, row, text};

use crate::{
    app::{Dialog, RoomView, Session, State},
    icons,
    theme::{Theme, font},
    ui::widgets::{Kind, button, button_disabled, field},
};

/// The white border readers need around a QR code, in modules.
const QUIET_ZONE: usize = 4;
/// How large a QR code's modules are drawn, in points, before rounding to whole device pixels.
const MODULE: f32 = 5.0;

#[derive(Default)]
pub struct SecurityState {
    /// Our verification code while it's on screen.
    code: Option<CodeImage>,
    /// The camera while scanning.
    camera: Option<(VideoFeed, NativeSurface)>,
    /// Members of a room, named by its ID, whose identity changed.
    identities: Option<(Arc<str>, Arc<[IdentityChange]>)>,
}

impl SecurityState {
    pub fn set_identities(&mut self, room: Arc<str>, changes: Arc<[IdentityChange]>) {
        self.identities = Some((room, changes));
    }

    pub fn camera_surface(&self) -> Option<&NativeSurface> {
        self.camera.as_ref().map(|(_, surface)| surface)
    }
}

/// A QR code with its quiet zone, one texel per module.
struct CodeImage {
    code: QrCode,
    pixels: Pixels,
}

impl CodeImage {
    fn new(code: &QrCode) -> Self {
        let side = code.width() + 2 * QUIET_ZONE;
        let mut rgba = vec![0xff; side * side * 4];
        for y in 0..code.width() {
            for x in (0..code.width()).filter(|x| code.dark(*x, y)) {
                let at = ((y + QUIET_ZONE) * side + x + QUIET_ZONE) * 4;
                rgba[at..at + 3].fill(0);
            }
        }
        Self { code: code.clone(), pixels: Pixels::from_rgba(side as u32, side as u32, rgba) }
    }

    /// The code on white in either theme, every module the same whole number of device pixels.
    fn view(&self, scale: f32) -> El {
        let module = (MODULE * scale).floor().max(1.0) / scale;
        let side = (self.code.width() + 2 * QUIET_ZONE) as f32 * module;
        el().key("verification-code")
            .role("img")
            .label(tr!("QR code to verify with"))
            .size(side, side)
            .pixels(&self.pixels)
            .image_filter(ImageFilter::Nearest)
    }
}

/// The dialog for replacing the identity.
#[expect(clippy::large_enum_variant, reason = "at most one dialog exists at a time")]
pub enum ResetStep {
    /// Explains what is lost; nothing happened yet.
    Confirm,
    Working,
    Password { password: TextEdit, error: Option<Arc<str>> },
    /// Waiting for the user to approve it at this address.
    Approve(Arc<str>),
    Failed(Arc<str>),
}

pub fn apply(s: &mut State, update: CryptoUpdate, tx: &mut Tx) {
    let Some(session) = s.session_mut() else { return };
    match update {
        CryptoUpdate::Identities { room, changes } => session.features.security.set_identities(room, changes),
        CryptoUpdate::RecoveryFinished { success } => {
            if let Some(Dialog::EnterRecoveryKey { busy, .. }) = &mut session.dialog {
                if success && *busy {
                    session.dialog = None;
                } else {
                    *busy = false;
                }
            }
        }
        CryptoUpdate::Reset(reset) => {
            // The security settings show which keys we have; those just changed.
            let reload = reset.is_none() && session.settings.is_some();
            // A dialog closed meanwhile stays closed: the user cancelled.
            if let Some(Dialog::ResetIdentity(step)) = &mut session.dialog {
                match reset {
                    None => session.dialog = None,
                    Some(IdentityReset::Working) => *step = ResetStep::Working,
                    Some(IdentityReset::Password { error }) => {
                        *step = ResetStep::Password { password: TextEdit::default().secure(), error };
                        tx.focus("reset-password", false);
                    }
                    Some(IdentityReset::Approve { url }) => {
                        *step = ResetStep::Approve(url.clone());
                        open_url(s, &url, tx);
                    }
                    Some(IdentityReset::Failed(err)) => *step = ResetStep::Failed(err),
                }
            }
            if reload {
                s.send(Command::Settings(SettingsRequest::Load));
            }
        }
    }
}

/// Shows a verification's new stage, keeping its images: the code once, and the camera for as
/// long as it's live.
pub fn show_verification(s: &mut State, verification: Option<Verification>) {
    let stage = verification.as_ref().map(|v| &v.stage);
    let feed = match stage {
        Some(Stage::Scanning { camera: ScanCamera::Live(feed), .. }) => Some(feed),
        _ => None,
    };
    let shown = s.session().and_then(|session| session.features.security.camera.as_ref()).map(|(feed, _)| feed);
    let surface = feed.filter(|feed| Some(*feed) != shown).map(|feed| (feed.clone(), s.calls.new_surface(feed, true)));
    let live = feed.is_some();
    let Some(session) = s.session_mut() else { return };
    let state = &mut session.features.security;
    if (surface.is_some() || !live)
        && let Some((old, _)) = std::mem::replace(&mut state.camera, surface)
    {
        old.detach();
    }
    match stage {
        Some(Stage::Choose { code: Some(code), .. }) => {
            if state.code.as_ref().is_none_or(|shown| shown.code != *code) {
                state.code = Some(CodeImage::new(code));
            }
        }
        _ => state.code = None,
    }
    session.verification = verification;
}

/// Verifies this device: asks our other ones, or while it isn't trusted, first offers every way
/// to confirm the identity.
pub fn verify_this_device(s: &mut State) {
    if s.session().is_some_and(|session| session.security.trust == DeviceTrust::Unverified) {
        set_dialog(s, Some(Dialog::ConfirmIdentity));
    } else {
        s.send(Command::VerifyThisDevice);
    }
}

fn open_url(s: &mut State, url: &str, tx: &mut Tx) {
    if let Err(err) = tx.open_url(url) {
        s.toast(tr!("Couldn't open your browser ({error}). Open this link: {url}", error = format!("{err:?}"), url = url), true);
    }
}

fn set_dialog(s: &mut State, dialog: Option<Dialog>) {
    if let Some(session) = s.session_mut() {
        session.dialog = dialog;
    }
}

/// Leaves a dialog reached from "Confirm your identity": back there while it's still to do.
fn back(s: &mut State) {
    let confirm = s.session().is_some_and(|session| session.settings.is_none() && session.security.trust == DeviceTrust::Unverified);
    set_dialog(s, confirm.then_some(Dialog::ConfirmIdentity));
}

fn start_reset(s: &mut State) {
    set_dialog(s, Some(Dialog::ResetIdentity(ResetStep::Confirm)));
}

fn cancel_reset(s: &mut State) {
    s.send(Command::Crypto(CryptoRequest::CancelReset));
    back(s);
}

/// A glyph on a soft tile above a dialog's title and explanation.
fn heading(t: &Theme, glyph: &'static rune::Icon, title: &str, body: &str) -> El {
    illustrated(t, el().size(56.0, 56.0).radius(12.0).fill(t.bg_subtle_secondary).center().child(icon(glyph, 32.0).color(t.icon_primary)), title, body)
}

fn illustrated(t: &Theme, illustration: El, title: &str, body: &str) -> El {
    col()
        .gap(12.0)
        .center_y()
        .child(illustration)
        .child(text(title).font(font::HEADING_MD).color(t.text_primary).align(rune::Align::Center).wrap())
        .child(text(body).font(font::BODY_MD).color(t.text_secondary).align(rune::Align::Center).wrap())
}

pub fn dialog(t: &Theme, session: &Session, dialog: &Dialog, layer: &mut Vec<El>) {
    let close: fn(&mut State) = |s| set_dialog(s, None);
    let (key, on_close, content) = match dialog {
        Dialog::ConfirmIdentity => {
            let mut actions = col().gap(12.0);
            if session.security.has_other_devices {
                actions = actions.child(
                    button(t, "verify-device", tr!("Use another device"), Kind::Primary, true).w_full().on_press(|s: &mut State| {
                        set_dialog(s, None);
                        s.send(Command::VerifyThisDevice);
                    }),
                );
            }
            let recoverable = session.security.recovery != Recovery::Disabled;
            if recoverable {
                actions = actions.child(
                    button(t, "verify-recovery", tr!("Use recovery key"), Kind::Secondary, true).w_full().on_press(|s: &mut State, tx: &mut Tx| {
                        set_dialog(s, Some(Dialog::EnterRecoveryKey { key: TextEdit::default().secure(), busy: false }));
                        tx.focus("recovery-key", false);
                    }),
                );
            }
            let confirmable = recoverable || session.security.has_other_devices;
            let (reset, kind) = if confirmable { (tr!("Can't confirm?"), Kind::Tertiary) } else { (tr!("Reset your identity"), Kind::Primary) };
            actions = actions
                .child(button(t, "verify-reset", reset, kind, true).w_full().on_press(start_reset))
                .child(button(t, "verify-later", tr!("Skip for now"), Kind::Tertiary, true).w_full().on_press(|s: &mut State| set_dialog(s, None)));
            (
                "confirm-identity",
                None,
                col().gap(24.0).child(heading(
                    t,
                    &icons::LOCK_SOLID,
                    tr!("Confirm your digital identity"),
                    if confirmable {
                        tr!("Verify this device to set up secure messaging and read your encrypted message history.")
                    } else {
                        tr!("You have no other verified device and no recovery key to confirm it with. Reset your identity to use secure messaging on this device.")
                    },
                ))
                .child(actions),
            )
        }
        Dialog::EnterRecoveryKey { key, busy } => {
            let ready = !*busy && !key.text.trim().is_empty();
            let submit = if ready {
                button(t, "recovery-submit", tr!("Continue"), Kind::Primary, true).on_press(submit_recovery)
            } else {
                button_disabled(t, "recovery-submit", if *busy { tr!("Verifying…") } else { tr!("Continue") }, true)
            };
            (
                "enter-recovery-key",
                Some(close),
                col()
                    .gap(20.0)
                    .child(heading(t, &icons::KEY, tr!("Enter your recovery key"), tr!("Your recovery key was shown when you set up recovery. It starts with E and is 48 characters long.")))
                    .child(
                        field(t, "recovery-key", key, tr!("Recovery key"), font::BODY_LG)
                            .on_edit_opt(|s: &mut State| match s.session_mut().and_then(|s| s.dialog.as_mut()) {
                                Some(Dialog::EnterRecoveryKey { key, .. }) => Some(key),
                                _ => None,
                            })
                            .on_submit(submit_recovery),
                    )
                    .child(submit.w_full())
                    .child(button(t, "recovery-forgot", tr!("Forgot recovery key?"), Kind::Tertiary, true).w_full().on_press(start_reset))
                    .child(button(t, "recovery-cancel", tr!("Cancel"), Kind::Tertiary, true).w_full().on_press(back)),
            )
        }
        Dialog::SaveRecoveryKey(key) => {
            let copy = key.clone();
            (
                "save-recovery-key",
                None,
                col()
                    .gap(20.0)
                    .child(heading(
                        t,
                        &icons::KEY,
                        tr!("Save your recovery key"),
                        tr!("Store it somewhere safe, like a password manager. You'll need it to read your encrypted history if you lose access to all your devices."),
                    ))
                    .child(
                        text(key.as_str())
                            .key("recovery-key-value")
                            .font(font::CODE)
                            .color(t.text_primary)
                            .selectable(true)
                            .wrap()
                            .padding(16.0)
                            .radius(8.0)
                            .fill(t.bg_subtle_secondary),
                    )
                    .child(
                        button(t, "recovery-copy", tr!("Copy"), Kind::Secondary, true).w_full().on_press(move |s: &mut State, tx: &mut Tx| {
                            tx.copy(copy.to_string());
                            s.toast(tr!("Recovery key copied"), false);
                        }),
                    )
                    .child(button(t, "recovery-done", tr!("I've saved it"), Kind::Primary, true).w_full().on_press(|s: &mut State| set_dialog(s, None))),
            )
        }
        Dialog::ConfirmLogout => (
            "confirm-logout",
            Some(close),
            col()
                .gap(20.0)
                .child(heading(
                    t,
                    &icons::SIGN_OUT,
                    tr!("Sign out?"),
                    if session.security.recovery == Recovery::Enabled {
                        tr!("You can restore your encrypted history on another device with your recovery key.")
                    } else {
                        tr!("You haven't set up recovery. If you sign out of your last device you will lose access to your encrypted messages.")
                    },
                ))
                .child(button(t, "logout-confirm", tr!("Sign out"), Kind::Destructive, true).w_full().on_press(|s: &mut State| {
                    set_dialog(s, None);
                    s.send(Command::Logout);
                }))
                .child(button(t, "logout-cancel", tr!("Cancel"), Kind::Tertiary, true).w_full().on_press(|s: &mut State| set_dialog(s, None))),
        ),
        // Leaving while the server replaces the identity would hide how it went.
        Dialog::ResetIdentity(step) => {
            ("reset-identity", (!matches!(step, ResetStep::Working)).then_some(cancel_reset as fn(&mut State)), reset_view(t, step))
        }
    };
    frame(t, key, on_close, content, layer);
}

fn reset_view(t: &Theme, step: &ResetStep) -> El {
    let cancel = || button(t, "reset-cancel", tr!("Cancel"), Kind::Tertiary, true).w_full().on_press(cancel_reset);
    let body = col().gap(20.0);
    match step {
        ResetStep::Confirm => {
            let point = |glyph: &'static rune::Icon, color, body: &str| {
                row()
                    .w_full()
                    .gap(12.0)
                    .padding(12.0)
                    .child(icon(glyph, 20.0).color(color))
                    .child(text(body).font(font::BODY_MD).color(t.text_primary).wrap().grow(1.0).shrink())
            };
            body.child(heading(
                t,
                &icons::ERROR,
                tr!("Reset your identity?"),
                tr!("Only do this if you don't have access to another signed-in, verified device and you have lost your recovery key."),
            ))
            .child(
                col()
                    .w_full()
                    .radius(12.0)
                    .fill(t.bg_canvas)
                    .child(point(&icons::CHECK, t.icon_success, tr!("Your account details, contacts, preferences and list of chats will be kept.")))
                    .child(point(&icons::INFO, t.icon_secondary, tr!("You will lose any message history that is stored only on the server.")))
                    .child(point(&icons::INFO, t.icon_secondary, tr!("You will need to verify all your existing devices and contacts again."))),
            )
            .child(button(t, "reset-continue", tr!("Continue"), Kind::Destructive, true).w_full().on_press(|s: &mut State| {
                set_dialog(s, Some(Dialog::ResetIdentity(ResetStep::Working)));
                s.send(Command::Crypto(CryptoRequest::ResetIdentity));
            }))
            .child(cancel())
        }
        ResetStep::Working => body.child(heading(t, &icons::KEY, tr!("Resetting your identity…"), tr!("This takes a moment. Don't close Ferrune."))),
        ResetStep::Password { password, error } => {
            let submit = if password.text.is_empty() {
                button_disabled(t, "reset-submit", tr!("Reset identity"), true)
            } else {
                button(t, "reset-submit", tr!("Reset identity"), Kind::Destructive, true).on_press(submit_reset)
            };
            let mut form = col().w_full().gap(8.0).child(
                field(t, "reset-password", password, tr!("Password"), font::BODY_LG)
                    .on_edit_opt(|s: &mut State| match s.session_mut().and_then(|s| s.dialog.as_mut()) {
                        Some(Dialog::ResetIdentity(ResetStep::Password { password, .. })) => Some(password),
                        _ => None,
                    })
                    .on_submit(submit_reset),
            );
            if let Some(error) = error {
                form = form.child(text(error.as_ref()).key("reset-error").role("alert").font(font::BODY_SM).color(t.text_critical).wrap());
            }
            body.child(heading(t, &icons::LOCK_SOLID, tr!("Enter your account password"), tr!("Confirm that it's you to reset your identity.")))
                .child(form)
                .child(submit.w_full())
                .child(cancel())
        }
        ResetStep::Approve(url) => {
            let url = url.clone();
            body.child(heading(
                t,
                &icons::PUBLIC,
                tr!("Continue in your browser"),
                tr!("Approve the reset on the page of your account provider. Ferrune goes on by itself once you have."),
            ))
            .child(text(tr!("Waiting for your approval…")).role("status").font(font::BODY_MD).color(t.text_secondary).align(rune::Align::Center))
            .child(button(t, "reset-open", tr!("Open the page again"), Kind::Secondary, true).w_full().on_press(move |s: &mut State, tx: &mut Tx| open_url(s, &url, tx)))
            .child(cancel())
        }
        ResetStep::Failed(err) => body
            .child(heading(t, &icons::ERROR, tr!("Something went wrong"), err))
            .child(button(t, "reset-retry", tr!("Try again"), Kind::Primary, true).w_full().on_press(start_reset))
            .child(button(t, "reset-close", tr!("Close"), Kind::Tertiary, true).w_full().on_press(back)),
    }
}

fn submit_reset(s: &mut State, _: &mut Tx) {
    let Some(Some(Dialog::ResetIdentity(step))) = s.session_mut().map(|s| s.dialog.as_mut()) else { return };
    let ResetStep::Password { password, .. } = step else { return };
    if password.text.is_empty() {
        return;
    }
    let secret = Zeroizing::new(std::mem::take(&mut password.text));
    password.replace_text("");
    *step = ResetStep::Working;
    s.send(Command::Crypto(CryptoRequest::ResetPassword(secret)));
}

/// A headerless modal card; with `on_close`, Escape or a click outside closes it.
fn frame(t: &Theme, key: &str, on_close: Option<fn(&mut State)>, content: El, layer: &mut Vec<El>) {
    let dialog = rune_kit::Dialog::new(key, "").header(false).close_button(false).body_padded(true).body_scrollable(true).width(480.0).fit().open(true).child(content);
    let dialog = match on_close {
        Some(close) => dialog.on_close(close),
        None => dialog,
    };
    dialog.build(&t.kit(), layer);
}

fn submit_recovery(s: &mut State, _: &mut Tx) {
    let Some(Some(Dialog::EnterRecoveryKey { key, busy })) = s.session_mut().map(|s| s.dialog.as_mut()) else { return };
    if *busy || key.text.trim().is_empty() {
        return;
    }
    *busy = true;
    let secret = Zeroizing::new(std::mem::take(&mut key.text));
    key.replace_text("");
    s.send(Command::Recover(secret));
}

pub fn verification(s: &State, t: &Theme, session: &Session, verification: &Verification, layer: &mut Vec<El>) {
    let VerificationPeer { user, name, own } = &verification.peer;
    let own = *own;
    let images = &session.features.security;
    let crypto = |key: &str, label: &str, kind, request: fn() -> CryptoRequest| {
        button(t, key, label, kind, true).w_full().on_press(move |s: &mut State| s.send(Command::Crypto(request())))
    };
    let send = |key: &str, label: &str, kind, command: fn() -> Command| {
        button(t, key, label, kind, true).w_full().on_press(move |s: &mut State| s.send(command()))
    };
    let cancel = || send("verification-cancel", tr!("Cancel"), Kind::Tertiary, || Command::CancelVerification);
    let close = |key: &str, label: &str| button(t, key, label, Kind::Primary, true).w_full().on_press(|s: &mut State| show_verification(s, None));
    let devices: &'static rune::Icon = if own { &icons::DEVICES } else { &icons::USER_PROFILE };
    let shield = || el().size(56.0, 56.0).radius(12.0).fill(t.bg_accent_subtle).center().child(icon(&icons::SHIELD, 32.0).color(t.icon_success));
    let body = col().gap(20.0);
    let body = match &verification.stage {
        Stage::Incoming { device, device_name } => {
            let request = match (own, device_name) {
                (true, Some(device_name)) => {
                    tr!("Your device \"{device_name}\" ({device}) wants to be verified with this one.", device_name = device_name.as_ref(), device = device.as_ref())
                }
                (true, None) => tr!("Your device {device} wants to be verified with this one.", device = device.as_ref()),
                (false, _) => tr!("{name} ({user}) wants to verify that you are who you say you are, so that you can both trust your messages.", name = name.as_ref(), user = user.as_ref()),
            };
            body.child(heading(t, devices, tr!("Verification requested"), &request))
                .child(send("verification-accept", tr!("Start verification"), Kind::Primary, || Command::AcceptVerification))
                .child(send("verification-ignore", tr!("Ignore"), Kind::Tertiary, || Command::CancelVerification))
        }
        Stage::Waiting if own => body
            .child(heading(t, devices, tr!("Waiting for your other device"), tr!("Open Element or Ferrune on your other device and accept the verification request.")))
            .child(cancel()),
        Stage::Waiting => body
            .child(heading(t, devices, &tr!("Waiting for {name} to accept…", name = name.as_ref()), tr!("For the best security, be together in person or use another trusted way to talk while you verify.")))
            .child(cancel()),
        Stage::Ready => body.child(heading(t, devices, tr!("Starting verification…"), tr!("Emoji to compare will appear in a moment."))).child(cancel()),
        Stage::Choose { code, scan, emoji } => {
            let image = images.code.as_ref().filter(|_| code.is_some());
            let mut choice = match (image, own) {
                (Some(_), true) => body.child(titled(t, tr!("Verify by scanning"), tr!("Scan this code with your other device, or choose another way to verify."))),
                (Some(_), false) => {
                    body.child(titled(t, &tr!("Verify {name} by scanning", name = name.as_ref()), &tr!("Ask {name} to scan this code, or choose another way to verify.", name = name.as_ref())))
                }
                (None, _) => body.child(heading(t, &icons::QR_CODE, tr!("Choose how to verify"), tr!("Both sides are ready."))),
            };
            if let Some(image) = image {
                choice = choice.child(row().w_full().justify_center().child(image.view(s.scale.get())));
            }
            if *scan {
                choice = choice.child(
                    crypto("verification-scan", tr!("Scan their code"), if image.is_none() { Kind::Primary } else { Kind::Secondary }, || CryptoRequest::ScanCode),
                );
            }
            if *emoji {
                let (label, kind) = if image.is_some() || *scan { (tr!("Compare emoji instead"), Kind::Secondary) } else { (tr!("Compare emoji"), Kind::Primary) };
                choice = choice.child(crypto("verification-emoji", label, kind, || CryptoRequest::CompareEmoji));
            }
            choice.child(cancel())
        }
        Stage::Scanning { camera, hint } => {
            let view = el().key("verification-camera").w_full().h(324.0).radius(12.0).clip_rounded(12.0);
            let view = match (camera, images.camera_surface()) {
                (ScanCamera::Live(_), Some(surface)) => {
                    view.role("img").label(tr!("Your camera")).fill(rune::Color::BLACK).native_surface(surface, SurfaceFit::Fill)
                }
                (ScanCamera::Failed(problem), _) => view.fill(t.bg_subtle_primary).center().child(
                    col()
                        .role("alert")
                        .padding(24.0)
                        .gap(12.0)
                        .center_y()
                        .child(icon(&icons::VIDEO_CALL_OFF_SOLID, 32.0).color(t.icon_secondary))
                        .child(text(problem.as_ref()).font(font::BODY_MD).color(t.text_primary).align(rune::Align::Center).wrap())
                        .child(text(tr!("You can choose a picture of the code instead.")).font(font::BODY_MD).color(t.text_secondary).align(rune::Align::Center).wrap()),
                ),
                _ => view.fill(t.bg_subtle_primary).center().child(text(tr!("Starting the camera…")).role("status").font(font::BODY_MD).color(t.text_secondary)),
            };
            let mut scanning = body
                .child(titled(
                    t,
                    tr!("Scan their code"),
                    if own { tr!("Point your camera at the code on your other device.") } else { tr!("Point your camera at the code on their screen.") },
                ))
                .child(view);
            if let Some(hint) = hint {
                scanning = scanning.child(
                    text(hint.as_ref()).key("verification-hint").role("alert").font(font::BODY_MD).color(t.text_critical).align(rune::Align::Center).wrap(),
                );
            }
            if matches!(camera, ScanCamera::Failed(_)) {
                scanning = scanning.child(crypto("verification-rescan", tr!("Try the camera again"), Kind::Secondary, || CryptoRequest::ScanCode));
            }
            scanning
                .child(button(t, "verification-picture", tr!("Choose a picture…"), Kind::Secondary, true).w_full().on_press(choose_picture))
                .child(crypto("verification-back", tr!("Back"), Kind::Tertiary, || CryptoRequest::StopScanning))
        }
        Stage::Scanned => {
            let question = if own {
                tr!("Almost there! Does your other device show a green shield too?").to_owned()
            } else {
                tr!("Almost there! Does {name} see a green shield too?", name = name.as_ref())
            };
            body.child(illustrated(t, shield(), tr!("Did they see a green shield?"), &question))
                .child(crypto("verification-shield-yes", tr!("Yes"), Kind::Primary, || CryptoRequest::ConfirmShield(true)))
                .child(crypto("verification-shield-no", tr!("No"), Kind::Destructive, || CryptoRequest::ConfirmShield(false)))
        }
        Stage::Reciprocated => {
            let explanation = if own {
                tr!("Almost there! Confirm on your other device that you see this green shield.").to_owned()
            } else {
                tr!("Almost there! Tell {name} that you see this green shield, so that they can confirm.", name = name.as_ref())
            };
            body.child(illustrated(t, shield(), tr!("Code scanned"), &explanation)).child(cancel())
        }
        Stage::Emoji(emoji) => body
            .child(heading(
                t,
                &icons::VERIFIED,
                tr!("Compare emoji"),
                &if own {
                    tr!("Confirm the emoji below are displayed on both devices, in the same order.").to_owned()
                } else {
                    tr!("Confirm that {name} sees the emoji below, in the same order.", name = name.as_ref())
                },
            ))
            .child(
                row().gap(8.0).flex_wrap().justify_center().children(emoji.iter().enumerate().map(|(i, (symbol, description))| {
                    col()
                        .key(format!("sas-{i}"))
                        .w(52.0)
                        .gap(4.0)
                        .center_y()
                        .child(text(symbol.as_ref()).font(rune::TextStyle::new(32.0, 400.0)))
                        .child(text(description.as_ref()).font(font::BODY_XS).color(t.text_secondary).align(rune::Align::Center))
                })),
            )
            .child(send("verification-match", tr!("They match"), Kind::Primary, || Command::ConfirmEmoji))
            .child(send("verification-mismatch", tr!("They don't match"), Kind::Destructive, || Command::RejectEmoji)),
        Stage::Confirming if own => body
            .child(heading(t, &icons::VERIFIED, tr!("Waiting for your other device…"), tr!("Finish the verification there too.")))
            .child(cancel()),
        Stage::Confirming => body
            .child(heading(t, &icons::VERIFIED, &tr!("Waiting for {name}…", name = name.as_ref()), tr!("They have to finish the verification too.")))
            .child(cancel()),
        Stage::Done => body
            .child(illustrated(
                t,
                shield(),
                tr!("Verified"),
                &if own {
                    tr!("Both devices now trust each other, and other people see them as yours.").to_owned()
                } else {
                    tr!("You've verified {name}. Ferrune will warn you should their identity ever change.", name = name.as_ref())
                },
            ))
            .child(close("verification-done", tr!("Done"))),
        Stage::Cancelled(reason) => body.child(heading(t, &icons::ERROR, tr!("Verification cancelled"), reason)).child(close("verification-close", tr!("Close"))),
    };
    frame(t, "verification", None, body, layer);
}

/// A dialog's title and explanation without an illustration, above a picture.
fn titled(t: &Theme, title: &str, body: &str) -> El {
    col()
        .gap(8.0)
        .center_y()
        .child(text(title).font(font::HEADING_MD).color(t.text_primary).align(rune::Align::Center).wrap())
        .child(text(body).font(font::BODY_MD).color(t.text_secondary).align(rune::Align::Center).wrap())
}

fn choose_picture(_: &mut State, tx: &mut Tx) {
    let options = FileDialogOptions { title: tr!("Choose a picture of the code").into(), ..FileDialogOptions::default() }
        .filter(tr!("Pictures"), &["png", "jpg", "jpeg", "webp"]);
    tx.open_file(options, |s: &mut State, result, _: &mut Tx| match result {
        Ok(Some(path)) => s.send(Command::Crypto(CryptoRequest::ScanImage(path))),
        Ok(None) => {}
        Err(err) => s.toast(tr!("Couldn't open the file chooser: {error}", error = err), true),
    });
}

/// The notice above the composer that a member's identity changed, one member at a time.
pub fn identity_notice(t: &Theme, session: &Session, view: &RoomView) -> Option<El> {
    let (room, changes) = session.features.security.identities.as_ref()?;
    let change = changes.first().filter(|_| *room == view.id)?;
    let (user, name) = (&change.user, &change.name);
    let message = if change.was_verified {
        tr!("{name}'s ({user}) verified identity was reset. Verify them again to make sure nobody is impersonating them.", name = name.as_ref(), user = user.as_ref())
    } else {
        tr!("{name}'s ({user}) identity was reset. This happens when someone loses all their devices.", name = name.as_ref(), user = user.as_ref())
    };
    let accept = |key: &str, label: &str, request: fn(Arc<str>) -> CryptoRequest| {
        let user = user.clone();
        button(t, key, label, Kind::Secondary, false).on_press(move |s: &mut State| s.send(Command::Crypto(request(user.clone()))))
    };
    let mut actions = row().gap(8.0);
    if change.was_verified {
        let user = user.clone();
        actions = actions
            .child(accept("identity-withdraw", tr!("Withdraw verification"), CryptoRequest::WithdrawVerification))
            .child(button(t, "identity-verify", tr!("Verify again"), Kind::Primary, false).on_press(move |s: &mut State| s.send(Command::VerifyUser(user.clone()))));
    } else {
        actions = actions.child(accept("identity-accept", tr!("OK"), CryptoRequest::AcceptIdentity));
    }
    let (fill, glyph, ink) = if change.was_verified {
        (t.bg_critical_subtle, &icons::ERROR_SOLID, t.icon_critical)
    } else {
        (t.bg_info_subtle, &icons::INFO, t.icon_primary)
    };
    Some(
        row()
            .key("identity-notice")
            .role("alert")
            .mx(16.0)
            .mb(8.0)
            .padding(12.0)
            .gap(12.0)
            .center_y()
            .radius(12.0)
            .fill(fill)
            .child(icon(glyph, 20.0).color(ink))
            .child(text(message).font(font::BODY_MD).color(t.text_primary).wrap().grow(1.0).shrink())
            .child(actions),
    )
}
