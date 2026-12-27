//! Security & Privacy: read receipts and typing privacy, recovery, cross-signing, room key
//! files and ignored users.

use std::path::{Path, PathBuf};

use ferrune_core::{
    Command, SettingsOp, SettingsRequest,
    vm::{DeviceTrust, Recovery},
};
use ferrune_l10n::tr;
use rune::{El, FileDialogOptions, TextEdit, Tx, col, icon, row, text};

use super::{
    Form, SettingsView, account::take_secret, description, form_actions, form_heading, form_mut, request, section, set_form,
    toggle,
};
use crate::{
    app::{Dialog, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        security::{ResetStep, verify_this_device},
        widgets::{Kind, button, field},
    },
};

/// The extension Element gives exported room key files.
const KEY_FILE: &str = "txt";

pub(super) fn view(s: &State, session: &Session, view: &SettingsView, t: &Theme) -> El {
    let security = &session.security;
    let busy = view.busy.is_some();
    let prefs = &s.desktop.prefs;
    let privacy = section(t, tr!("Privacy"))
        .child(description(t, tr!("Control what other people can see while you read and type.")))
        .child(toggle(
            t,
            "settings-send-read-receipts",
            tr!("Send read receipts"),
            Some(tr!("Other people see when you've read their messages. When this is off, your unread messages still clear for you.")),
            prefs.send_read_receipts,
            true,
            |s, on, tx| {
                s.desktop.update(|p| p.send_read_receipts = on, tx);
                s.send(Command::SetPrivacy(s.desktop.prefs.privacy()));
            },
        ))
        .child(toggle(
            t,
            "settings-send-typing",
            tr!("Send typing notifications"),
            Some(tr!("Let other people see when you're typing.")),
            prefs.send_typing_notifications,
            true,
            |s, on, tx| {
                s.desktop.update(|p| p.send_typing_notifications = on, tx);
                s.send(Command::SetPrivacy(s.desktop.prefs.privacy()));
            },
        ));

    let mut recovery = section(t, tr!("Recovery"));
    let (status, ok) = match security.recovery {
        Recovery::Enabled => (tr!("Recovery is set up. Your recovery key restores your encrypted messages and identity on a new device."), Some(true)),
        Recovery::Incomplete => (tr!("This device is missing some of your encryption secrets. Enter your recovery key to fetch them."), Some(false)),
        Recovery::Disabled => (tr!("Recovery isn't set up. Without it, you lose your encrypted messages if you sign out of every device."), Some(false)),
        Recovery::Unknown => (tr!("Checking recovery…"), None),
    };
    recovery = recovery.child(status_line(t, status, ok));
    let mut actions = row().gap(8.0).flex_wrap();
    match security.recovery {
        Recovery::Disabled => {
            actions = actions.child(button(t, "settings-recovery-enable", tr!("Set up recovery"), Kind::Primary, false).on_press(|s: &mut State| s.send(Command::EnableRecovery)));
        }
        Recovery::Enabled => {
            actions = actions
                .child(button(t, "settings-recovery-reset", tr!("Change recovery key"), Kind::Secondary, false).on_press(|s: &mut State| s.send(Command::ResetRecoveryKey)))
                .child(button(t, "settings-recovery-disable", tr!("Turn off recovery"), Kind::Tertiary, false).on_press(|s: &mut State| set_form(s, Some(Form::DisableRecovery))));
        }
        Recovery::Incomplete => {
            actions = actions.child(button(t, "settings-recovery-enter", tr!("Enter recovery key"), Kind::Primary, false).on_press(|s: &mut State, tx: &mut Tx| {
                if let Some(session) = s.session_mut() {
                    session.settings = None;
                    session.dialog = Some(Dialog::EnterRecoveryKey { key: TextEdit::default().secure(), busy: false });
                }
                tx.focus("recovery-key", false);
            }));
        }
        Recovery::Unknown => {}
    }
    recovery = recovery.child(actions);

    let mut identity = section(t, tr!("Cryptographic identity"));
    let (trust, trusted) = match security.trust {
        DeviceTrust::Verified => (tr!("This session is verified."), Some(true)),
        DeviceTrust::Unverified => (tr!("This session isn't verified yet. Verify it to read encrypted history and be trusted by others."), Some(false)),
        DeviceTrust::Unknown => (tr!("Checking this session…"), None),
    };
    identity = identity.child(status_line(t, trust, trusted));
    if let Some(info) = &session.settings_data.account {
        let cross = info.cross_signing;
        identity = identity.child(status_line(
            t,
            if cross.complete() {
                tr!("Cross-signing is ready: your sessions vouch for each other.")
            } else if cross.master {
                tr!("Cross-signing is set up, but this session doesn't have all its keys.")
            } else {
                tr!("Cross-signing isn't set up for your account.")
            },
            Some(cross.complete()),
        ));
    }
    if security.trust == DeviceTrust::Unverified {
        identity = identity.child(row().child(button(t, "settings-verify-session", tr!("Verify this session"), Kind::Primary, false).on_press(verify_this_device)));
    }
    identity = identity
        .child(description(t, tr!("If you can't use any verified device or your recovery key any more, you can reset your identity and start over.")))
        .child(row().child(button(t, "settings-reset-identity", tr!("Reset your identity"), Kind::Destructive, false).on_press(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.dialog = Some(Dialog::ResetIdentity(ResetStep::Confirm));
            }
        })));

    let mut keys = section(t, tr!("Room keys")).child(description(
        t,
        tr!("Save the keys of your encrypted rooms to a file protected by a passphrase, for example to read your history in another app."),
    ));
    if !busy {
        keys = keys.child(
            row()
                .gap(8.0)
                .child(button(t, "settings-keys-export", tr!("Export room keys"), Kind::Secondary, false).on_press(|s: &mut State, tx: &mut Tx| {
                    let fresh = || TextEdit::default().secure();
                    set_form(s, Some(Form::ExportKeys { passphrase: fresh(), confirm: fresh() }));
                    tx.focus("settings-export-passphrase", false);
                }))
                .child(button(t, "settings-keys-import", tr!("Import room keys"), Kind::Secondary, false).on_press(choose_import)),
        );
    }

    let ignored = &session.settings_data.ignored;
    let mut ignored_section = section(t, tr!("Ignored users"));
    if ignored.is_empty() {
        ignored_section = ignored_section.child(description(t, tr!("You haven't ignored anyone. Ignored people's messages and invites are hidden from you.")));
    }
    for user in ignored.iter() {
        let unignore = user.clone();
        ignored_section = ignored_section.child(
            row()
                .key(format!("settings-ignored-{user}"))
                .w_full()
                .gap(12.0)
                .center_y()
                .justify_between()
                .child(text(user.as_ref()).font(font::BODY_MD).color(t.text_primary).truncate().shrink())
                .child(button(t, &format!("settings-unignore-{user}"), tr!("Unignore"), Kind::Secondary, false).on_press(move |s: &mut State| {
                    request(s, SettingsOp::Ignore, SettingsRequest::Unignore(unignore.clone()))
                })),
        );
    }
    col().child(privacy).child(recovery).child(identity).child(keys).child(ignored_section)
}

fn status_line(t: &Theme, body: &str, ok: Option<bool>) -> El {
    let mut line = row().gap(8.0);
    if let Some(ok) = ok {
        let (glyph, color) = if ok { (&icons::CHECK_CIRCLE_SOLID, t.icon_success) } else { (&icons::WARNING, t.icon_critical) };
        line = line.child(icon(glyph, 20.0).color(color));
    }
    line.child(text(body).font(font::BODY_MD).color(t.text_primary).wrap().grow(1.0).shrink())
}

pub(super) fn disable_recovery_form(t: &Theme, busy: bool) -> El {
    col()
        .gap(12.0)
        .child(form_heading(
            t,
            tr!("Turn off recovery?"),
            tr!("Your key backup and recovery key will be deleted from the server. If you lose all your devices you won't be able to read your encrypted messages."),
        ))
        .child(form_actions(
            t,
            tr!("Turn off recovery"),
            Kind::Destructive,
            busy,
            Some(disable_recovery),
        ))
}

fn disable_recovery(s: &mut State, _: &mut Tx) {
    request(s, SettingsOp::Recovery, SettingsRequest::DisableRecovery);
}

pub(super) fn export_form(t: &Theme, passphrase: &TextEdit, confirm: &TextEdit, busy: bool) -> El {
    let ready = !passphrase.text.is_empty() && passphrase.text == confirm.text;
    col()
        .gap(12.0)
        .child(form_heading(
            t,
            tr!("Export room keys"),
            if !confirm.text.is_empty() && passphrase.text != confirm.text {
                tr!("The passphrases don't match")
            } else {
                tr!("Choose a passphrase to encrypt the file. You'll need it to import the keys.")
            },
        ))
        .child(field(t, "settings-export-passphrase", passphrase, tr!("Passphrase"), font::BODY_MD).on_edit_opt(|s: &mut State| match form_mut(s) {
            Some(Form::ExportKeys { passphrase, .. }) => Some(passphrase),
            _ => None,
        }))
        .child(
            field(t, "settings-export-confirm", confirm, tr!("Confirm passphrase"), font::BODY_MD)
                .on_edit_opt(|s: &mut State| match form_mut(s) {
                    Some(Form::ExportKeys { confirm, .. }) => Some(confirm),
                    _ => None,
                })
                .on_submit(choose_export),
        )
        .child(form_actions(t, tr!("Export"), Kind::Primary, busy, ready.then_some(choose_export as fn(&mut State, &mut Tx))))
}

fn choose_export(s: &mut State, tx: &mut Tx) {
    let Some(Form::ExportKeys { passphrase, confirm }) = form_mut(s) else { return };
    if passphrase.text.is_empty() || passphrase.text != confirm.text {
        return;
    }
    let options = FileDialogOptions { title: tr!("Export room keys").into(), file_name: Some(format!("element-keys.{KEY_FILE}")), ..FileDialogOptions::default() }
        .filter(tr!("Room key files"), &[KEY_FILE]);
    tx.save_file(options, |s: &mut State, result, _: &mut Tx| match result {
        Ok(Some(path)) => {
            let Some(Form::ExportKeys { passphrase, confirm }) = form_mut(s) else { return };
            let passphrase = take_secret(passphrase);
            take_secret(confirm);
            request(s, SettingsOp::ExportKeys, SettingsRequest::ExportKeys { path, passphrase });
        }
        Ok(None) => {}
        Err(err) => s.toast(tr!("Couldn't open the file chooser: {error}", error = err), true),
    });
}

fn choose_import(_: &mut State, tx: &mut Tx) {
    let options = FileDialogOptions { title: tr!("Import room keys").into(), ..FileDialogOptions::default() }.filter(tr!("Room key files"), &[KEY_FILE]);
    tx.open_file(options, |s: &mut State, result, tx: &mut Tx| match result {
        Ok(Some(path)) => {
            set_form(s, Some(Form::ImportKeys { path, passphrase: TextEdit::default().secure() }));
            tx.focus("settings-import-passphrase", false);
        }
        Ok(None) => {}
        Err(err) => s.toast(tr!("Couldn't open the file chooser: {error}", error = err), true),
    });
}

pub(super) fn import_form(t: &Theme, path: &Path, passphrase: &TextEdit, busy: bool) -> El {
    let file = path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned());
    col()
        .gap(12.0)
        .child(form_heading(t, tr!("Import room keys"), &tr!("Enter the passphrase {file} was exported with.", file)))
        .child(
            field(t, "settings-import-passphrase", passphrase, tr!("Passphrase"), font::BODY_MD)
                .on_edit_opt(|s: &mut State| match form_mut(s) {
                    Some(Form::ImportKeys { passphrase, .. }) => Some(passphrase),
                    _ => None,
                })
                .on_submit(import),
        )
        .child(form_actions(t, tr!("Import"), Kind::Primary, busy, (!passphrase.text.is_empty()).then_some(import as fn(&mut State, &mut Tx))))
}

fn import(s: &mut State, _: &mut Tx) {
    let Some(Form::ImportKeys { path, passphrase }) = form_mut(s) else { return };
    if passphrase.text.is_empty() {
        return;
    }
    let (path, passphrase): (PathBuf, _) = (path.clone(), take_secret(passphrase));
    request(s, SettingsOp::ImportKeys, SettingsRequest::ImportKeys { path, passphrase });
}
