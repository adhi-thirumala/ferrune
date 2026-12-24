//! "Forgot password?": an emailed link proves who asks, then a new password is set.

use ferrune_core::{AuthRequest, Command, ResetTicket, Zeroizing};
use ferrune_l10n::tr;
use rune::{El, TextEdit, Tx, col};

use super::{
    MIN_PASSWORD, go, heading, input, label, link, login_mut, looks_like_email, paragraph, password_hint, take_password, url_host,
};
use crate::{
    app::{Login, LoginStep, State},
    theme::Theme,
    ui::{
        settings::toggle,
        widgets::{Kind, button, button_disabled},
    },
};

pub struct Reset {
    pub email: TextEdit,
    pub password: TextEdit,
    pub confirm: TextEdit,
    pub sign_out_devices: bool,
    /// The email last sent, and what to reset the password with once its link was opened.
    pub ticket: Option<ResetTicket>,
}

impl Default for Reset {
    fn default() -> Self {
        Self {
            email: TextEdit::default(),
            password: TextEdit::default().secure(),
            confirm: TextEdit::default().secure(),
            sign_out_devices: false,
            ticket: None,
        }
    }
}

impl Reset {
    fn ready(&self) -> bool {
        self.ticket.is_some() && self.password.text.len() >= MIN_PASSWORD && self.password.text == self.confirm.text
    }
}

/// Starts over with the email address, or asks for the server's own page when it has OAuth.
pub(super) fn open(s: &mut State, tx: &mut Tx) {
    let Some(login) = login_mut(s) else { return };
    let Some(info) = &login.info else { return };
    let (server, oauth) = (info.server.clone(), info.oauth);
    if oauth {
        go(s, LoginStep::Credentials);
        if let Some(login) = login_mut(s) {
            login.busy = true;
        }
        s.send(Command::Auth(AuthRequest::RecoveryPage { server }));
        return;
    }
    go(s, LoginStep::ResetEmail);
    tx.focus("reset-email", false);
}

fn send_email(s: &mut State, _: &mut Tx) {
    request_email(s, None);
}

fn request_email(s: &mut State, resend: Option<ResetTicket>) {
    let Some(login) = login_mut(s) else { return };
    let Some(info) = &login.info else { return };
    let email = login.reset.email.text.trim().to_owned();
    if login.busy || !looks_like_email(&email) {
        return;
    }
    let server = info.server.clone();
    login.busy = true;
    login.error = None;
    s.send(Command::Auth(AuthRequest::RequestPasswordReset { server, email, resend }));
}

fn submit(s: &mut State, _: &mut Tx) {
    let Some(login) = login_mut(s) else { return };
    if login.busy || !login.reset.ready() {
        return;
    }
    let Some(ticket) = login.reset.ticket.clone() else { return };
    // Kept in the form until it worked: the link may not have been opened yet.
    let password = Zeroizing::new(login.reset.password.text.clone());
    let sign_out_devices = login.reset.sign_out_devices;
    login.busy = true;
    login.error = None;
    s.send(Command::Auth(AuthRequest::ResetPassword { ticket, password, sign_out_devices }));
}

pub(super) fn email_sent(login: &mut Login, result: Result<ResetTicket, String>, tx: &mut Tx) {
    login.busy = false;
    match result {
        Ok(ticket) => {
            login.reset.ticket = Some(ticket);
            if login.step == LoginStep::ResetEmail {
                login.step = LoginStep::ResetPassword;
                tx.focus("reset-password", false);
            }
        }
        Err(err) => login.error = Some(err),
    }
}

pub(super) fn done(login: &mut Login, result: Result<(), String>, tx: &mut Tx) {
    login.busy = false;
    match result {
        Ok(()) => {
            take_password(&mut login.reset.password);
            take_password(&mut login.reset.confirm);
            login.reset.ticket = None;
            login.step = LoginStep::Credentials;
            login.error = None;
            login.notice = Some(tr!("Your password has been reset. Sign in with the new one.").into());
            tx.focus("login-user", false);
        }
        Err(err) => login.error = Some(err),
    }
}

pub(super) fn email_step(login: &Login, t: &Theme) -> El {
    let host = login.info.as_ref().map(|info| url_host(&info.server)).unwrap_or_default();
    let send = if login.busy {
        button_disabled(t, "reset-send", tr!("Sending…"), true)
    } else if looks_like_email(login.reset.email.text.trim()) {
        button(t, "reset-send", tr!("Send email"), Kind::Primary, true).on_press(send_email)
    } else {
        button_disabled(t, "reset-send", tr!("Send email"), true)
    };
    col()
        .gap(16.0)
        .child(heading(t, tr!("Reset your password")))
        .child(paragraph(t, tr!("Enter the email address of your account on {host}. The server will send you a link to confirm it's you.", host)))
        .child(label(t, tr!("Email address")))
        .child(
            input(t, "reset-email", &login.reset.email, "you@example.org", |login| &mut login.reset.email)
                .on_input_change(|s: &mut State, _: &mut Tx| super::cancel_if_busy(s))
                .on_submit(send_email),
        )
        .child(send.w_full())
        .child(button(t, "reset-back", tr!("Back to sign in"), Kind::Secondary, true).w_full().on_press(super::back))
}

pub(super) fn password_step(login: &Login, t: &Theme) -> El {
    let reset = &login.reset;
    let email = reset.email.text.trim();
    let explanation = if reset.ticket.as_ref().is_some_and(|ticket| ticket.sent() > 1) {
        tr!("We sent another link to {email}. Open the newest one first, then choose a new password.", email)
    } else {
        tr!("We sent a link to {email}. Open it first, then choose a new password.", email)
    };
    let submit_button = if login.busy {
        button_disabled(t, "reset-submit", tr!("One moment…"), true)
    } else if reset.ready() {
        button(t, "reset-submit", tr!("Reset password"), Kind::Primary, true).on_press(submit)
    } else {
        button_disabled(t, "reset-submit", tr!("Reset password"), true)
    };
    col()
        .gap(16.0)
        .child(heading(t, tr!("Check your email")))
        .child(paragraph(t, explanation))
        .child(label(t, tr!("New password")))
        .child(input(t, "reset-password", &reset.password, tr!("New password"), |login| &mut login.reset.password).on_submit(submit))
        .child(input(t, "reset-confirm", &reset.confirm, tr!("Confirm new password"), |login| &mut login.reset.confirm).on_submit(submit))
        .child(password_hint(t, "reset-password-hint", &reset.password, &reset.confirm))
        .child(toggle(
            t,
            "reset-sign-out",
            tr!("Sign out of all devices"),
            Some(tr!("Encrypted messages are lost on devices that are signed out, unless their keys are backed up.")),
            reset.sign_out_devices,
            true,
            |s, on, _| {
                if let Some(login) = login_mut(s) {
                    login.reset.sign_out_devices = on;
                }
            },
        ))
        .child(submit_button.w_full())
        .child(super::prompt(
            t,
            tr!("Nothing arrived?"),
            link(t, "reset-resend", tr!("Send it again")).on_press(|s: &mut State| {
                let ticket = login_mut(s).and_then(|login| login.reset.ticket.clone());
                request_email(s, ticket);
            }),
        ))
        .child(button(t, "reset-back", tr!("Use another email address"), Kind::Secondary, true).w_full().on_press(super::back))
}
