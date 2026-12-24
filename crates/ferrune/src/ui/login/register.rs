//! Creating an account: the form, then the steps the server asks for one by one.

use ferrune_core::{
    AuthRequest, BrowserTask, Command, EmailNeed, NewAccount, Policy, RegisterFailure, RegisterField, Stage, StageReply,
    UsernameCheck, Zeroizing,
};
use ferrune_l10n::tr;
use rune::{El, TextEdit, Tx, col, icon, row, text};

use super::{
    MIN_PASSWORD, change_server, credentials, go, heading, hint, input, label, link, login_mut, looks_like_email, password_hint,
    paragraph, sso_buttons, url_host,
};
use crate::{
    app::{Login, LoginStep, State},
    icons,
    theme::{Theme, font},
    ui::{
        settings::toggle,
        widgets::{Kind, button, button_disabled},
    },
};

/// The "Create account" form and where the registration stands.
pub struct Registration {
    pub username: TextEdit,
    pub password: TextEdit,
    pub confirm: TextEdit,
    pub email: TextEdit,
    /// Whether the server allows new accounts; `None` while asking.
    pub allowed: Option<Result<EmailNeed, String>>,
    /// The server's word on the username as it is now.
    pub check: Option<UsernameCheck>,
    /// The field the server turned down, until it's edited.
    pub failure: Option<RegisterFailure>,
    /// What the server waits for, once the form is sent.
    pub stage: Option<Stage>,
    pub token: TextEdit,
    pub accepted: bool,
}

impl Default for Registration {
    fn default() -> Self {
        Self {
            username: TextEdit::default(),
            password: TextEdit::default().secure(),
            confirm: TextEdit::default().secure(),
            email: TextEdit::default(),
            allowed: None,
            check: None,
            failure: None,
            stage: None,
            token: TextEdit::default(),
            accepted: false,
        }
    }
}

impl Registration {
    fn failed(&self, field: RegisterField) -> Option<&str> {
        self.failure.as_ref().filter(|failure| failure.field == Some(field)).map(|failure| failure.message.as_str())
    }

    fn edited(&mut self, field: RegisterField) {
        self.failure.take_if(|failure| failure.field == Some(field));
    }

    /// Whether the form can be sent.
    fn ready(&self) -> bool {
        let Some(Ok(need)) = &self.allowed else { return false };
        let email = self.email.text.trim();
        let email_fits = match need {
            EmailNeed::None => true,
            EmailNeed::Optional => email.is_empty() || looks_like_email(email),
            EmailNeed::Required => looks_like_email(email),
        };
        valid_username(self.username.text.trim())
            && !matches!(self.check, Some(UsernameCheck::Taken | UsernameCheck::Invalid(_)))
            && self.password.text.len() >= MIN_PASSWORD
            && self.password.text == self.confirm.text
            && email_fits
    }
}

/// Matrix's rules for the local part of new user IDs.
fn valid_username(username: &str) -> bool {
    !username.is_empty() && username.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'=' | b'-' | b'/' | b'+'))
}

/// Shows the form for the chosen server, or its own page when it has OAuth.
pub(super) fn open(s: &mut State, tx: &mut Tx) {
    let Some(login) = login_mut(s) else { return };
    let Some(info) = &login.info else { return };
    let (server, oauth) = (info.server.clone(), info.oauth);
    login.creating = true;
    if oauth {
        go(s, LoginStep::Browser);
        s.send(Command::Auth(AuthRequest::RegisterOAuth { server }));
        return;
    }
    login.register.allowed = None;
    login.register.check = None;
    login.register.failure = None;
    go(s, LoginStep::Register);
    s.send(Command::Auth(AuthRequest::LoadRegistration { server }));
    check_username(s);
    tx.focus("register-username", false);
}

fn username_changed(s: &mut State, _: &mut Tx) {
    if let Some(login) = login_mut(s) {
        login.register.check = None;
        login.register.edited(RegisterField::Username);
    }
    check_username(s);
}

fn check_username(s: &mut State) {
    let Some(login) = login_mut(s) else { return };
    let Some(info) = &login.info else { return };
    let username = login.register.username.text.trim();
    if valid_username(username) {
        let request = AuthRequest::CheckUsername { server: info.server.clone(), username: username.to_owned() };
        s.send(Command::Auth(request));
    }
}

fn submit(s: &mut State, _: &mut Tx) {
    let Some(login) = login_mut(s) else { return };
    let Some(info) = &login.info else { return };
    let form = &mut login.register;
    if login.busy || !form.ready() {
        return;
    }
    form.failure = None;
    let email = form.email.text.trim();
    // The form keeps the password in its secure field: the server may turn something else down.
    let account = NewAccount {
        server: info.server.clone(),
        username: form.username.text.trim().to_owned(),
        password: Zeroizing::new(form.password.text.clone()),
        email: (form.allowed != Some(Ok(EmailNeed::None)) && !email.is_empty()).then(|| email.to_owned()),
    };
    login.busy = true;
    login.error = None;
    s.send(Command::Auth(AuthRequest::Register(account)));
}

/// The server has a step for the user.
pub(super) fn show_stage(login: &mut Login, stage: Stage, error: Option<String>, tx: &mut Tx) {
    login.step = LoginStep::Stage;
    login.busy = false;
    login.error = error;
    login.register.accepted = false;
    login.register.token.replace_text("");
    if stage == Stage::Token {
        tx.focus("register-token", false);
    }
    login.register.stage = Some(stage);
}

/// Back to the form, which says what to change.
pub(super) fn failed(login: &mut Login, failure: RegisterFailure, tx: &mut Tx) {
    login.step = LoginStep::Register;
    login.busy = false;
    login.register.stage = None;
    let Some(field) = failure.field else {
        login.error = Some(failure.message);
        return;
    };
    login.error = None;
    tx.focus(
        match field {
            RegisterField::Username => "register-username",
            RegisterField::Password => "register-password",
            RegisterField::Email => "register-email",
        },
        false,
    );
    if field == RegisterField::Email && login.register.allowed == Some(Ok(EmailNeed::None)) {
        login.register.allowed = Some(Ok(EmailNeed::Required));
    }
    login.register.failure = Some(failure);
}

fn reply(s: &mut State, reply: StageReply) {
    let Some(login) = login_mut(s).filter(|login| !login.busy) else { return };
    login.busy = true;
    login.error = None;
    s.send(Command::Auth(AuthRequest::Stage(reply)));
}

fn send_token(s: &mut State, _: &mut Tx) {
    let Some(login) = login_mut(s) else { return };
    let token = login.register.token.text.trim().to_owned();
    if !token.is_empty() {
        reply(s, StageReply::Token(Zeroizing::new(token)));
    }
}

fn proceed(s: &mut State, _: &mut Tx) {
    reply(s, StageReply::Continue);
}

pub(super) fn form(s: &State, login: &Login, t: &Theme) -> El {
    let Some(info) = &login.info else { return col() };
    let host = url_host(&info.server);
    let form = &login.register;
    let mut column = col().gap(16.0).child(heading(t, tr!("Create account"))).child(change_server(t, tr!("on {host}", host)));
    let need = match &form.allowed {
        None => {
            return column.child(
                paragraph(t, tr!("Checking whether {host} allows new accounts…", host)).key("register-loading").role("status"),
            );
        }
        // Single sign-on creates accounts of its own.
        Some(Err(_)) if info.sso.is_some() => return column.children(sso_buttons(s, login, t, true)).child(sign_in_instead(t)),
        Some(Err(error)) => {
            return column
                .child(super::callout(t, error, true))
                .child(
                    button(t, "register-other-server", tr!("Choose another server"), Kind::Primary, true)
                        .w_full()
                        .on_press(super::back),
                )
                .child(sign_in_instead(t));
        }
        Some(Ok(need)) => *need,
    };
    let username = form.username.text.trim();
    let (message, color) = match (form.failed(RegisterField::Username), &form.check) {
        (Some(failure), _) => (failure.to_owned(), t.text_critical),
        _ if username.is_empty() => (tr!("Others find you by it. It can't be changed later.").to_owned(), t.text_secondary),
        _ if !valid_username(username) => {
            (tr!("Use only lowercase letters, digits and the characters . _ = - / +").to_owned(), t.text_critical)
        }
        (None, None) => (tr!("Checking…").to_owned(), t.text_secondary),
        (None, Some(UsernameCheck::Available)) => (tr!("{username} is available.", username), t.text_success),
        (None, Some(UsernameCheck::Taken)) => (tr!("Someone already has that username. Try another.").to_owned(), t.text_critical),
        (None, Some(UsernameCheck::Invalid(reason))) => (reason.clone(), t.text_critical),
        (None, Some(UsernameCheck::Unknown)) => {
            (tr!("The server couldn't say whether it's free. You can still try it.").to_owned(), t.text_secondary)
        }
    };
    column = column
        .child(label(t, tr!("Username")))
        .child(
            input(t, "register-username", &form.username, tr!("Username"), |login| &mut login.register.username)
                .invalid(color == t.text_critical)
                .described_by("register-username-hint")
                .on_input_change(username_changed)
                .on_submit(submit),
        )
        .child(hint(t, "register-username-hint", &message, color))
        .child(label(t, tr!("Password")))
        .child(
            input(t, "register-password", &form.password, tr!("Password"), |login| &mut login.register.password)
                .on_input_change(|s: &mut State, _: &mut Tx| {
                    if let Some(login) = login_mut(s) {
                        login.register.edited(RegisterField::Password);
                    }
                })
                .on_submit(submit),
        )
        .child(
            input(t, "register-confirm", &form.confirm, tr!("Confirm password"), |login| &mut login.register.confirm).on_submit(submit),
        )
        .child(match form.failed(RegisterField::Password) {
            Some(failure) => hint(t, "register-password-hint", failure, t.text_critical),
            None => password_hint(t, "register-password-hint", &form.password, &form.confirm),
        });
    if need != EmailNeed::None {
        let explanation = match need {
            EmailNeed::Required => tr!("The server sends a link to it to confirm it's yours."),
            _ => tr!("It lets you reset your password. The server sends a link to it to confirm it's yours."),
        };
        column = column
            .child(label(t, if need == EmailNeed::Required { tr!("Email address") } else { tr!("Email address (optional)") }))
            .child(
                input(t, "register-email", &form.email, "you@example.org", |login| &mut login.register.email)
                    .on_input_change(|s: &mut State, _: &mut Tx| {
                        if let Some(login) = login_mut(s) {
                            login.register.edited(RegisterField::Email);
                        }
                    })
                    .on_submit(submit),
            )
            .child(match form.failed(RegisterField::Email) {
                Some(failure) => hint(t, "register-email-hint", failure, t.text_critical),
                None => hint(t, "register-email-hint", explanation, t.text_secondary),
            });
    }
    column = column.child(
        match (login.busy, form.ready()) {
            (false, true) => button(t, "register-submit", tr!("Create account"), Kind::Primary, true).on_press(submit),
            (true, _) => button_disabled(t, "register-submit", tr!("Creating your account…"), true),
            (false, false) => button_disabled(t, "register-submit", tr!("Create account"), true),
        }
        .w_full(),
    );
    if info.sso.is_some() {
        column = column.child(super::or(t)).children(sso_buttons(s, login, t, false));
    }
    column.child(sign_in_instead(t))
}

fn sign_in_instead(t: &Theme) -> El {
    super::prompt(t, tr!("Already have an account?"), link(t, "register-sign-in", tr!("Sign in")).on_press(credentials))
}

pub(super) fn stage(login: &Login, t: &Theme) -> El {
    let Some(stage) = &login.register.stage else { return col() };
    let host = login.info.as_ref().map(|info| url_host(&info.server)).unwrap_or_default();
    let next = |label: &str, ready: bool, action: fn(&mut State, &mut Tx)| {
        if ready && !login.busy {
            button(t, "register-continue", label, Kind::Primary, true).w_full().on_press(action)
        } else {
            button_disabled(t, "register-continue", label, true).w_full()
        }
    };
    let column = col().gap(16.0);
    let column = match stage {
        Stage::Token => column
            .child(heading(t, tr!("Enter your registration token")))
            .child(paragraph(t, tr!("{host} only lets people with a registration token create an account. Its administrator can give you one.", host)))
            .child(label(t, tr!("Registration token")))
            .child(
                input(t, "register-token", &login.register.token, tr!("Registration token"), |login| &mut login.register.token)
                    .on_submit(send_token),
            )
            .child(next(tr!("Continue"), !login.register.token.text.trim().is_empty(), send_token)),
        Stage::Terms(policies) => column
            .child(heading(t, tr!("Review the terms")))
            .child(paragraph(t, tr!("To create an account on {host}, read and accept its policies.", host)))
            .child(col().role("list").gap(8.0).children(policies.iter().enumerate().map(|(i, policy)| policy_link(t, i, policy))))
            .child(toggle(t, "register-accept", tr!("I have read and accept these policies"), None, login.register.accepted, true, |s, on, _| {
                if let Some(login) = login_mut(s) {
                    login.register.accepted = on;
                }
            }))
            .child(next(tr!("Continue"), login.register.accepted, proceed)),
        Stage::Email { address, sent } => column
            .child(heading(t, tr!("Check your email")))
            .child(paragraph(
                t,
                if *sent > 1 {
                    tr!("We sent another link to {address}. Open the newest one, then come back here.", address = address.as_ref())
                } else {
                    tr!("We sent a link to {address}. Open it to confirm the address is yours, then come back here.", address = address.as_ref())
                },
            ))
            .child(next(tr!("I've opened the link"), true, proceed))
            .child(super::prompt(
                t,
                tr!("Nothing arrived?"),
                link(t, "register-resend", tr!("Send it again")).on_press(|s: &mut State| reply(s, StageReply::ResendEmail)),
            )),
        Stage::Browser { task, url } => {
            let url = url.clone();
            let (title, explanation) = match task {
                BrowserTask::Captcha => (tr!("Show that you're human"), tr!("Complete the check on the page that just opened in your browser, then come back here.")),
                BrowserTask::PhoneNumber => {
                    (tr!("Confirm your phone number"), tr!("Confirm your number on the page that just opened in your browser, then come back here."))
                }
                BrowserTask::Other => {
                    (tr!("Continue in your browser"), tr!("The server needs one more step. Finish it on the page that just opened in your browser, then come back here."))
                }
            };
            column
                .child(heading(t, title))
                .child(paragraph(t, explanation))
                .child(next(tr!("I've finished"), true, proceed))
                .child(super::prompt(
                    t,
                    tr!("No page opened?"),
                    link(t, "register-open-again", tr!("Open it again")).on_press(move |s: &mut State, tx: &mut Tx| super::open_url(s, &url, tx)),
                ))
        }
    };
    column.child(button(t, "register-back", tr!("Back"), Kind::Secondary, true).w_full().on_press(super::back))
}

fn policy_link(t: &Theme, index: usize, policy: &Policy) -> El {
    row()
        .key(format!("register-policy-{index}"))
        .href(&*policy.url)
        .label(&*policy.name)
        .focusable(true)
        .cursor(rune::Cursor::Pointer)
        .gap(6.0)
        .center_y()
        .child(text(&*policy.name).font(font::BODY_MD_SEMI).color(t.text_link).wrap().shrink())
        .child(icon(&icons::POP_OUT, 16.0).color(t.text_link))
}
