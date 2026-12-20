//! Encryption flows: confirming this device's identity, recovery keys, and SAS emoji
//! verification with another device or user.

use ferrune_core::{Command, Zeroizing, vm::Verification};
use rune::{Color, El, TextEdit, Tx, col, el, icon, row, text};

use crate::{
    app::{Dialog, Session, State},
    icons,
    theme::{Theme, font},
    ui::widgets::{Kind, button, button_disabled, field},
};

fn set_dialog(s: &mut State, dialog: Option<Dialog>) {
    if let Some(session) = s.session_mut() {
        session.dialog = dialog;
    }
}

/// A centred modal card over a scrim.
pub fn modal(t: &Theme, key: &str, dismissable: bool, content: El) -> El {
    let card = col()
        .key(key)
        .role("dialog")
        .w(480.0)
        .max_w_full()
        .padding(32.0)
        .gap(20.0)
        .radius(16.0)
        .fill(t.bg_canvas_level1)
        .shadow(8.0, 48.0, Color::BLACK.alpha(0.3))
        .child(content);
    let card = if dismissable { card.modal(true, |s: &mut State| set_dialog(s, None)) } else { card.modal(false, |_: &mut State| {}) };
    el().absolute(0.0, 0.0).w_full().h_full().center().fill(t.scrim).child(card)
}

fn heading(t: &Theme, glyph: &'static rune::Icon, title: &str, body: &str) -> El {
    col()
        .gap(12.0)
        .center_y()
        .child(el().size(56.0, 56.0).radius(12.0).fill(t.bg_subtle_secondary).center().child(icon(glyph, 32.0).color(t.icon_primary)))
        .child(text(title).font(font::HEADING_MD).color(t.text_primary).align(rune::Align::Center).wrap())
        .child(text(body).font(font::BODY_MD).color(t.text_secondary).align(rune::Align::Center).wrap())
}

pub fn dialog(t: &Theme, session: &Session, dialog: &Dialog) -> El {
    match dialog {
        Dialog::ConfirmIdentity => {
            let mut actions = col().gap(12.0);
            if session.security.has_other_devices {
                actions = actions.child(
                    button(t, "verify-device", "Use another device", Kind::Primary, true).w_full().on_press(|s: &mut State| {
                        set_dialog(s, None);
                        s.send(Command::VerifyThisDevice);
                    }),
                );
            }
            actions = actions
                .child(
                    button(t, "verify-recovery", "Use recovery key", Kind::Secondary, true).w_full().on_press(|s: &mut State, tx: &mut Tx| {
                        set_dialog(s, Some(Dialog::EnterRecoveryKey { key: TextEdit::default().secure(), busy: false }));
                        tx.focus("recovery-key", false);
                    }),
                )
                .child(button(t, "verify-later", "Skip for now", Kind::Tertiary, true).w_full().on_press(|s: &mut State| set_dialog(s, None)));
            modal(
                t,
                "confirm-identity",
                false,
                col().gap(24.0).child(heading(
                    t,
                    &icons::LOCK_SOLID,
                    "Confirm your digital identity",
                    "Verify this device to set up secure messaging and read your encrypted message history.",
                ))
                .child(actions),
            )
        }
        Dialog::EnterRecoveryKey { key, busy } => {
            let ready = !*busy && !key.text.trim().is_empty();
            let submit = if ready {
                button(t, "recovery-submit", "Continue", Kind::Primary, true).on_press(submit_recovery)
            } else {
                button_disabled(t, "recovery-submit", if *busy { "Verifying…" } else { "Continue" }, true)
            };
            modal(
                t,
                "enter-recovery-key",
                true,
                col()
                    .gap(20.0)
                    .child(heading(t, &icons::KEY, "Enter your recovery key", "Your recovery key was shown when you set up recovery. It starts with E and is 48 characters long."))
                    .child(
                        field(t, "recovery-key", key, "Recovery key", font::BODY_LG)
                            .on_edit_opt(|s: &mut State| match s.session_mut().and_then(|s| s.dialog.as_mut()) {
                                Some(Dialog::EnterRecoveryKey { key, .. }) => Some(key),
                                _ => None,
                            })
                            .on_submit(submit_recovery),
                    )
                    .child(submit.w_full())
                    .child(button(t, "recovery-cancel", "Cancel", Kind::Tertiary, true).w_full().on_press(|s: &mut State| set_dialog(s, Some(Dialog::ConfirmIdentity)))),
            )
        }
        Dialog::SaveRecoveryKey(key) => {
            let copy = key.clone();
            modal(
                t,
                "save-recovery-key",
                false,
                col()
                    .gap(20.0)
                    .child(heading(
                        t,
                        &icons::KEY,
                        "Save your recovery key",
                        "Store it somewhere safe, like a password manager. You'll need it to read your encrypted history if you lose access to all your devices.",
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
                        button(t, "recovery-copy", "Copy", Kind::Secondary, true).w_full().on_press(move |s: &mut State, tx: &mut Tx| {
                            tx.copy(copy.to_string());
                            s.toast("Recovery key copied", false);
                        }),
                    )
                    .child(button(t, "recovery-done", "I've saved it", Kind::Primary, true).w_full().on_press(|s: &mut State| set_dialog(s, None))),
            )
        }
        Dialog::ConfirmLogout => modal(
            t,
            "confirm-logout",
            true,
            col()
                .gap(20.0)
                .child(heading(
                    t,
                    &icons::SIGN_OUT,
                    "Sign out?",
                    if session.security.recovery == ferrune_core::vm::Recovery::Enabled {
                        "You can restore your encrypted history on another device with your recovery key."
                    } else {
                        "You haven't set up recovery. If you sign out of your last device you will lose access to your encrypted messages."
                    },
                ))
                .child(button(t, "logout-confirm", "Sign out", Kind::Destructive, true).w_full().on_press(|s: &mut State| {
                    set_dialog(s, None);
                    s.send(Command::Logout);
                }))
                .child(button(t, "logout-cancel", "Cancel", Kind::Tertiary, true).w_full().on_press(|s: &mut State| set_dialog(s, None))),
        ),
    }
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

pub fn verification(t: &Theme, verification: &Verification) -> El {
    let close = |s: &mut State| {
        if let Some(session) = s.session_mut() {
            session.verification = None;
        }
    };
    let cancel = || button(t, "verification-cancel", "Cancel", Kind::Tertiary, true).w_full().on_press(|s: &mut State| s.send(Command::CancelVerification));
    let body = match verification {
        Verification::Incoming { user, device_name, device, .. } => col()
            .gap(20.0)
            .child(heading(
                t,
                &icons::DEVICES,
                "Verification requested",
                &format!("{user} wants to verify {}.", device_name.as_deref().map_or_else(|| format!("device {device}"), |n| format!("\"{n}\" ({device})"))),
            ))
            .child(button(t, "verification-accept", "Start verification", Kind::Primary, true).w_full().on_press(|s: &mut State| s.send(Command::AcceptVerification)))
            .child(button(t, "verification-ignore", "Ignore", Kind::Tertiary, true).w_full().on_press(|s: &mut State| s.send(Command::CancelVerification))),
        Verification::Waiting => col()
            .gap(20.0)
            .child(heading(t, &icons::DEVICES, "Waiting for the other device", "Open Element or Ferrune on your other device and accept the verification request."))
            .child(cancel()),
        Verification::Ready => col()
            .gap(20.0)
            .child(heading(t, &icons::DEVICES, "Starting verification…", "Both devices are ready; emoji will appear in a moment."))
            .child(cancel()),
        Verification::Emoji(emoji) => col()
            .gap(20.0)
            .child(heading(t, &icons::VERIFIED, "Compare emoji", "Confirm the emoji below are displayed on both devices, in the same order."))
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
            .child(button(t, "verification-match", "They match", Kind::Primary, true).w_full().on_press(|s: &mut State| s.send(Command::ConfirmEmoji)))
            .child(button(t, "verification-mismatch", "They don't match", Kind::Destructive, true).w_full().on_press(|s: &mut State| s.send(Command::RejectEmoji))),
        Verification::Confirming => col()
            .gap(20.0)
            .child(heading(t, &icons::VERIFIED, "Waiting for the other device…", "Confirm the emoji match on your other device too."))
            .child(cancel()),
        Verification::Done => col()
            .gap(20.0)
            .child(heading(t, &icons::CHECK_CIRCLE_SOLID, "Verified", "Your messages are now secured and other users will see this device as trusted."))
            .child(button(t, "verification-done", "Done", Kind::Primary, true).w_full().on_press(close)),
        Verification::Cancelled(reason) => col()
            .gap(20.0)
            .child(heading(t, &icons::ERROR, "Verification cancelled", reason))
            .child(button(t, "verification-close", "Close", Kind::Primary, true).w_full().on_press(close)),
    };
    modal(t, "verification", false, body)
}
