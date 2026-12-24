//! Sessions: this session and the account's other sessions, with renaming, verification and
//! signing out.

use std::sync::Arc;

use ferrune_core::{AccountPage, Command, Device, SettingsOp, SettingsRequest, vm::DeviceTrust};
use ferrune_l10n::{tr, trn};
use rune::{El, TextEdit, Tx, col, el, icon, row, text};

use super::{Form, SettingsView, account::take_secret, description, form_actions, form_heading, form_mut, request, section, set_form};
use crate::{
    app::{Dialog, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        security::verify_this_device,
        time,
        widgets::{Kind, button, field},
    },
};

pub(super) fn view(session: &Session, view: &SettingsView, t: &Theme) -> El {
    let Some(devices) = &session.settings_data.devices else {
        return col().child(section(t, tr!("Current session")).child(description(t, tr!("Loading your sessions…"))));
    };
    let oauth = session.settings_data.account.as_ref().is_some_and(|info| info.oauth);
    // Verifying another session needs this one to be trusted first.
    let can_verify_others = session.security.trust == DeviceTrust::Verified;
    let busy = view.busy.is_some();
    let mut current = section(t, tr!("Current session"));
    let mut others = section(t, tr!("Other sessions")).child(description(
        t,
        tr!("For the best security, verify your sessions and sign out of any you don't recognise or use anymore."),
    ));
    let other_ids: Box<[Arc<str>]> = devices.iter().filter(|d| !d.current).map(|d| d.id.clone()).collect();
    for device in devices.iter() {
        let card = device_card(t, device, oauth, can_verify_others, busy);
        if device.current {
            current = current.child(card);
        } else {
            others = others.child(card);
        }
    }
    if other_ids.is_empty() {
        others = others.child(description(t, tr!("You're not signed in anywhere else.")));
    } else if !oauth && !busy {
        let count = other_ids.len();
        others = others.child(
            button(t, "settings-sign-out-others", &trn!("Sign out of {n} other session", "Sign out of {n} other sessions", count), Kind::Destructive, false)
                .on_press(move |s: &mut State| set_form(s, Some(Form::SignOut { devices: other_ids.clone(), password: None }))),
        );
    }
    col().child(current).child(others)
}

fn device_card(t: &Theme, device: &Device, oauth: bool, can_verify_others: bool, busy: bool) -> El {
    let name = device.name.as_deref().unwrap_or(&device.id);
    let (badge_icon, badge, badge_color) = if device.verified {
        (&icons::VERIFIED, tr!("Verified session"), t.text_success)
    } else {
        (&icons::ERROR, tr!("Unverified session"), t.text_critical)
    };
    let mut details = col()
        .grow(1.0)
        .shrink()
        .gap(4.0)
        .child(text(name).font(font::BODY_LG_SEMI).color(t.text_primary).truncate())
        .child(
            row()
                .gap(4.0)
                .center_y()
                .child(icon(badge_icon, 16.0).color(badge_color))
                .child(text(badge).font(font::BODY_SM_MEDIUM).color(badge_color)),
        )
        .child(text(tr!("Session ID: {id}", id = device.id.as_ref())).font(font::BODY_SM).color(t.text_secondary).selectable(true));
    let mut seen = Vec::new();
    if let Some(ts) = device.last_seen_ts.filter(|_| !device.current) {
        seen.push(tr!("Last activity {time}", time = time::list(ts)));
    }
    if let Some(ip) = &device.last_seen_ip {
        seen.push(ip.to_string());
    }
    if !seen.is_empty() {
        details = details.child(text(seen.join(" · ")).font(font::BODY_SM).color(t.text_secondary));
    }

    let id = device.id.clone();
    let mut actions = row().gap(8.0).flex_wrap();
    if !busy {
        let current_name = name.to_owned();
        let rename_id = id.clone();
        actions = actions.child(button(t, &format!("settings-rename-{id}"), tr!("Rename"), Kind::Secondary, false).on_press(
            move |s: &mut State, tx: &mut Tx| {
                set_form(s, Some(Form::Rename { device: rename_id.clone(), name: TextEdit::new(current_name.as_str()) }));
                tx.focus("settings-rename-name", false);
            },
        ));
    }
    if !device.verified && (device.current || can_verify_others) {
        let verify_id = id.clone();
        let current = device.current;
        actions = actions.child(button(t, &format!("settings-verify-{id}"), tr!("Verify"), Kind::Secondary, false).on_press(move |s: &mut State| {
            if current {
                verify_this_device(s);
            } else {
                s.send(Command::VerifyDevice(verify_id.clone()));
            }
        }));
    }
    if device.current {
        actions = actions.child(button(t, "settings-sign-out-current", tr!("Sign out"), Kind::Tertiary, false).on_press(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.settings = None;
                session.dialog = Some(Dialog::ConfirmLogout);
            }
        }));
    } else if oauth {
        actions = actions.child(button(t, &format!("settings-sign-out-{id}"), tr!("Sign out"), Kind::Tertiary, false).on_press(move |s: &mut State| {
            s.send(Command::Settings(SettingsRequest::AccountPage(AccountPage::SignOut(id.clone()))))
        }));
    } else if !busy {
        actions = actions.child(button(t, &format!("settings-sign-out-{id}"), tr!("Sign out"), Kind::Tertiary, false).on_press(move |s: &mut State| {
            set_form(s, Some(Form::SignOut { devices: Box::new([id.clone()]), password: None }))
        }));
    }
    row()
        .key(format!("settings-session-{}", device.id))
        .w_full()
        .padding(16.0)
        .gap(16.0)
        .radius(12.0)
        .border(1.0, t.separator)
        .child(
            el().size(40.0, 40.0)
                .radius(20.0)
                .fill(t.bg_subtle_secondary)
                .center()
                .child(icon(&icons::COMPUTER, 24.0).color(t.icon_secondary)),
        )
        .child(details.child(actions.pt(8.0)))
}

pub(super) fn rename_form(t: &Theme, name: &TextEdit, busy: bool) -> El {
    col()
        .gap(12.0)
        .child(form_heading(t, tr!("Rename session"), tr!("Other people in encrypted rooms can see the names of your sessions.")))
        .child(
            field(t, "settings-rename-name", name, tr!("Session name"), font::BODY_MD)
                .on_edit_opt(|s: &mut State| match form_mut(s) {
                    Some(Form::Rename { name, .. }) => Some(name),
                    _ => None,
                })
                .on_submit(rename),
        )
        .child(form_actions(t, tr!("Save"), Kind::Primary, busy, (!name.text.trim().is_empty()).then_some(rename as fn(&mut State, &mut Tx))))
}

fn rename(s: &mut State, _: &mut Tx) {
    let Some(Form::Rename { device, name }) = form_mut(s) else { return };
    let name = name.text.trim().to_owned();
    if name.is_empty() {
        return;
    }
    let device = device.clone();
    request(s, SettingsOp::Rename, SettingsRequest::RenameDevice { device, name });
}

pub(super) fn sign_out_form(t: &Theme, count: usize, password: Option<&TextEdit>, busy: bool) -> El {
    let title = trn!("Sign out of this session?", "Sign out of {n} sessions?", count);
    let mut form = col().gap(12.0).child(form_heading(
        t,
        &title,
        if password.is_some() {
            tr!("Confirm it's you with your account password.")
        } else {
            tr!("Signed-out sessions lose access to your encrypted messages unless they're verified again.")
        },
    ));
    let ready = match password {
        Some(password) => {
            form = form.child(
                field(t, "settings-sign-out-password", password, tr!("Password"), font::BODY_MD)
                    .on_edit_opt(|s: &mut State| match form_mut(s) {
                        Some(Form::SignOut { password, .. }) => password.as_mut(),
                        _ => None,
                    })
                    .on_submit(sign_out),
            );
            !password.text.is_empty()
        }
        None => true,
    };
    form.child(form_actions(t, tr!("Sign out"), Kind::Destructive, busy, ready.then_some(sign_out as fn(&mut State, &mut Tx))))
}

fn sign_out(s: &mut State, _: &mut Tx) {
    let Some(Form::SignOut { devices, password }) = form_mut(s) else { return };
    if password.as_ref().is_some_and(|p| p.text.is_empty()) {
        return;
    }
    let sign_out = SettingsRequest::SignOutDevices { devices: devices.clone(), password: password.as_mut().map(take_secret) };
    request(s, SettingsOp::SignOut, sign_out);
}
