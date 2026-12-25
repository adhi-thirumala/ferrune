//! Account: avatar, display name, user ID, password and deactivation.

use ferrune_core::{AccountInfo, AccountManager, AccountPage, Command, SettingsOp, SettingsRequest, Zeroizing};
use ferrune_l10n::tr;
use rune::{El, FileDialogOptions, TextEdit, Tx, col, row, text};

use super::{Form, SettingsView, description, form_actions, form_heading, form_mut, request, section, set_form, view_mut};
use crate::{
    app::{Session, State},
    icons,
    theme::{Theme, font},
    ui::widgets::{Kind, avatar, button, button_disabled, field, icon_button},
};

pub(super) fn view(s: &State, session: &Session, view: &SettingsView, t: &Theme) -> El {
    let account = &session.account;
    let info = session.settings_data.account.as_ref();
    let busy = view.busy.is_some();
    let current_name = account.display_name.as_deref().unwrap_or_default();
    let new_name = view.display_name.text.trim();

    let mut photo = row().gap(8.0).child(if busy {
        button_disabled(t, "settings-avatar-upload", tr!("Upload"), false)
    } else {
        button(t, "settings-avatar-upload", tr!("Upload"), Kind::Secondary, false).on_press(choose_avatar)
    });
    if account.avatar.is_some() && !busy {
        photo = photo.child(button(t, "settings-avatar-remove", tr!("Remove"), Kind::Tertiary, false).on_press(|s: &mut State| {
            request(s, SettingsOp::Profile, SettingsRequest::RemoveAvatar)
        }));
    }
    let save = if !busy && new_name != current_name {
        button(t, "settings-name-save", tr!("Save"), Kind::Primary, false).on_press(save_name)
    } else {
        button_disabled(t, "settings-name-save", tr!("Save"), false)
    };
    let user_id = account.user_id.clone();
    let profile = section(t, tr!("Profile"))
        .child(
            row()
                .gap(20.0)
                .center_y()
                .child(avatar(s, t, &account.user_id, if current_name.is_empty() { &account.user_id } else { current_name }, account.avatar.as_ref(), 88.0))
                .child(col().gap(8.0).child(text(tr!("Profile picture")).font(font::BODY_MD_MEDIUM).color(t.text_primary)).child(photo)),
        )
        .child(text(tr!("Display name")).font(font::BODY_MD_MEDIUM).color(t.text_primary))
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    field(t, "settings-display-name", &view.display_name, tr!("Display name"), font::BODY_MD)
                        .grow(1.0)
                        .shrink()
                        .on_edit_opt(|s: &mut State| view_mut(s).map(|v| &mut v.display_name))
                        .on_submit(save_name),
                )
                .child(save),
        )
        .child(text(tr!("Username")).font(font::BODY_MD_MEDIUM).color(t.text_primary))
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(text(account.user_id.as_ref()).font(font::BODY_MD).color(t.text_secondary).selectable(true))
                .child(icon_button(t, "settings-copy-user", &icons::COPY, tr!("Copy user ID"), 32.0).on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.copy(user_id.to_string());
                    s.toast(tr!("User ID copied"), false);
                })),
        );

    let mut manage = section(t, tr!("Account"));
    let mut deactivate = section(t, tr!("Deactivate account"))
        .child(description(t, tr!("Deactivating your account is permanent: you won't be able to sign in again or reuse your user ID, and you will leave every room.")));
    match info {
        None => manage = manage.child(description(t, tr!("Loading account details…"))),
        Some(&AccountInfo { manager: AccountManager::Provider { page }, .. }) => {
            manage = manage.child(description(t, tr!("Your account details, password and sessions are managed by your account provider.")));
            if page {
                manage = manage.child(external(t, "settings-manage-account", tr!("Manage account"), Kind::Secondary, AccountPage::Profile));
                deactivate = deactivate.child(external(t, "settings-deactivate", tr!("Deactivate account"), Kind::Secondary, AccountPage::Deactivate));
            }
        }
        Some(info) if info.manager == AccountManager::Unknown => {
            manage = manage.child(super::fact(t, tr!("Homeserver"), &info.homeserver)).child(unknown_manager(t));
        }
        Some(info) => {
            manage = manage.child(super::fact(t, tr!("Homeserver"), &info.homeserver));
            if info.can_change_password {
                manage = manage.child(button(t, "settings-change-password", tr!("Change password"), Kind::Secondary, false).on_press(|s: &mut State, tx: &mut Tx| {
                    let fresh = || TextEdit::default().secure();
                    set_form(s, Some(Form::Password { old: fresh(), new: fresh(), confirm: fresh() }));
                    tx.focus("settings-password-old", false);
                }));
            } else {
                manage = manage.child(description(t, tr!("Your homeserver doesn't allow changing the password here.")));
            }
            deactivate = deactivate.child(button(t, "settings-deactivate", tr!("Deactivate account"), Kind::Destructive, false).on_press(|s: &mut State, tx: &mut Tx| {
                set_form(s, Some(Form::Deactivate { password: TextEdit::default().secure(), erase: false }));
                tx.focus("settings-deactivate-password", false);
            }));
        }
    }
    col().child(profile).child(manage).child(deactivate)
}

/// Stands in for what depends on who manages the account while the server can't be asked.
pub(super) fn unknown_manager(t: &Theme) -> El {
    col()
        .gap(12.0)
        .child(description(t, tr!("Couldn't check how your homeserver manages accounts.")))
        .child(
            button(t, "settings-reload", tr!("Try again"), Kind::Secondary, false)
                .on_press(|s: &mut State| s.send(Command::Settings(SettingsRequest::Load))),
        )
}

/// A button that opens a page of the OAuth provider's account site.
pub(super) fn external(t: &Theme, key: &str, label: &str, kind: Kind, page: AccountPage) -> El {
    button(t, key, label, kind, false)
        .child(rune::icon(&icons::ARROW_UP_RIGHT, 16.0).color(t.icon_secondary).ml(4.0))
        .on_press(move |s: &mut State| s.send(Command::Settings(SettingsRequest::AccountPage(page.clone()))))
}

fn choose_avatar(_: &mut State, tx: &mut Tx) {
    let options = FileDialogOptions { title: tr!("Choose a profile picture").into(), ..FileDialogOptions::default() }
        .filter(tr!("Images"), &["png", "jpg", "jpeg", "gif", "webp"]);
    tx.open_file(options, |s: &mut State, result, _: &mut Tx| match result {
        Ok(Some(path)) => request(s, SettingsOp::Profile, SettingsRequest::SetAvatar(path)),
        Ok(None) => {}
        Err(err) => s.toast(tr!("Couldn't open the file chooser: {error}", error = err), true),
    });
}

fn save_name(s: &mut State, _: &mut Tx) {
    let Some(name) = view_mut(s).map(|v| v.display_name.text.trim().to_owned()) else { return };
    request(s, SettingsOp::Profile, SettingsRequest::SetDisplayName(name));
}

pub(super) fn password_form(t: &Theme, old: &TextEdit, new: &TextEdit, confirm: &TextEdit, busy: bool) -> El {
    let ready = !old.text.is_empty() && new.text.len() >= 8 && new.text == confirm.text;
    let hint = if !confirm.text.is_empty() && new.text != confirm.text {
        tr!("The new passwords don't match")
    } else {
        tr!("Use at least 8 characters. Your other sessions will be signed out.")
    };
    col()
        .gap(12.0)
        .child(form_heading(t, tr!("Change password"), hint))
        .child(field(t, "settings-password-old", old, tr!("Current password"), font::BODY_MD).on_edit_opt(|s: &mut State| match form_mut(s) {
            Some(Form::Password { old, .. }) => Some(old),
            _ => None,
        }))
        .child(field(t, "settings-password-new", new, tr!("New password"), font::BODY_MD).on_edit_opt(|s: &mut State| match form_mut(s) {
            Some(Form::Password { new, .. }) => Some(new),
            _ => None,
        }))
        .child(
            field(t, "settings-password-confirm", confirm, tr!("Confirm new password"), font::BODY_MD)
                .on_edit_opt(|s: &mut State| match form_mut(s) {
                    Some(Form::Password { confirm, .. }) => Some(confirm),
                    _ => None,
                })
                .on_submit(change_password),
        )
        .child(form_actions(t, tr!("Change password"), Kind::Primary, busy, ready.then_some(change_password as fn(&mut State, &mut Tx))))
}

fn change_password(s: &mut State, _: &mut Tx) {
    let Some(Form::Password { old, new, confirm }) = form_mut(s) else { return };
    if old.text.is_empty() || new.text.len() < 8 || new.text != confirm.text {
        return;
    }
    let (old, new) = (take_secret(old), take_secret(new));
    take_secret(confirm);
    request(s, SettingsOp::Password, SettingsRequest::ChangePassword { old, new });
}

pub(super) fn deactivate_form(t: &Theme, password: &TextEdit, erase: bool, busy: bool) -> El {
    col()
        .gap(12.0)
        .child(form_heading(
            t,
            tr!("Deactivate account?"),
            tr!("This can't be undone. Confirm with your password; you will be signed out everywhere."),
        ))
        .child(
            field(t, "settings-deactivate-password", password, tr!("Password"), font::BODY_MD)
                .on_edit_opt(|s: &mut State| match form_mut(s) {
                    Some(Form::Deactivate { password, .. }) => Some(password),
                    _ => None,
                })
                .on_submit(deactivate),
        )
        .child(super::toggle(
            t,
            "settings-deactivate-erase",
            tr!("Forget the messages I've sent"),
            Some(tr!("Ask the server to hide them from people who join later. Not every server honours this.")),
            erase,
            true,
            |s, on, _| {
                if let Some(Form::Deactivate { erase, .. }) = form_mut(s) {
                    *erase = on;
                }
            },
        ))
        .child(form_actions(t, tr!("Deactivate account"), Kind::Destructive, busy, (!password.text.is_empty()).then_some(deactivate as fn(&mut State, &mut Tx))))
}

fn deactivate(s: &mut State, _: &mut Tx) {
    let Some(Form::Deactivate { password, erase }) = form_mut(s) else { return };
    if password.text.is_empty() {
        return;
    }
    let deactivate = SettingsRequest::Deactivate { password: Some(take_secret(password)), erase: *erase };
    request(s, SettingsOp::Deactivate, deactivate);
}

/// Moves a secret out of its field, leaving the field empty, so only the zeroizing copy remains.
pub(super) fn take_secret(edit: &mut TextEdit) -> Zeroizing<String> {
    let secret = Zeroizing::new(std::mem::take(&mut edit.text));
    edit.replace_text("");
    secret
}
