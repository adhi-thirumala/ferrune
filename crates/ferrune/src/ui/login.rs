//! Before a session: pick a homeserver, then sign in with OAuth (Matrix Authentication Service),
//! single sign-on or a password, create an account, or reset a forgotten password.
//!
//! Leaving a step cancels what the engine is doing for it ([`go`]). Until the engine confirms,
//! whatever it reports was asked for by a step that's gone and is ignored.

mod register;
mod reset;

use ferrune_core::{AuthRequest, AuthUpdate, Brand, Command, IdentityProvider, PROVIDER_ICON, ServerInfo, Zeroizing};
use ferrune_l10n::tr;
use rune::{Color, Cursor, El, Icon, ScrollSpec, SurfaceFit, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize};

pub use register::Registration;
pub use reset::Reset;

use crate::{
    app::{Login, LoginStep, Phase, State},
    icons,
    theme::{Theme, font},
    ui::widgets::{Kind, button, button_disabled, field},
};

/// The shortest password offered to a server, as for changing it in the settings.
const MIN_PASSWORD: usize = 8;

fn login_mut(s: &mut State) -> Option<&mut Login> {
    match &mut s.phase {
        Phase::Login(login) => Some(login),
        _ => None,
    }
}

/// The login screen, if what the engine reports now is for the step it shows.
fn listening(s: &mut State) -> Option<&mut Login> {
    login_mut(s).filter(|login| login.cancelling == 0)
}

/// Shows `step`, giving up on whatever the engine is doing for the current one.
fn go(s: &mut State, step: LoginStep) {
    let Some(login) = login_mut(s) else { return };
    login.step = step;
    login.busy = false;
    login.error = None;
    login.notice = None;
    login.cancelling += 1;
    s.send(Command::CancelLogin);
}

pub fn apply(s: &mut State, update: AuthUpdate, tx: &mut Tx) {
    if matches!(update, AuthUpdate::Cancelled) {
        if let Some(login) = login_mut(s) {
            login.cancelling = login.cancelling.saturating_sub(1);
        }
        return;
    }
    let Some(login) = listening(s) else { return };
    match update {
        AuthUpdate::Cancelled => {}
        AuthUpdate::Registration(allowed) => login.register.allowed = Some(allowed),
        AuthUpdate::Username { username, check } => {
            if login.register.username.text.trim() == username {
                login.register.check = Some(check);
            }
        }
        AuthUpdate::Stage { stage, error } => register::show_stage(login, stage, error, tx),
        AuthUpdate::RegisterFailed(failure) => register::failed(login, failure, tx),
        AuthUpdate::ResetEmail(result) => reset::email_sent(login, result, tx),
        AuthUpdate::PasswordReset(result) => reset::done(login, result, tx),
        AuthUpdate::RecoveryPage(result) => {
            login.busy = false;
            match result {
                Ok(url) => {
                    login.notice = Some(tr!("Reset your password on the page that just opened in your browser, then sign in here.").into());
                    open_url(s, &url, tx);
                }
                Err(err) => login.error = Some(err),
            }
        }
    }
}

/// The engine looked up the server.
pub fn server_found(s: &mut State, result: Result<ServerInfo, String>, tx: &mut Tx) {
    let Some(login) = listening(s) else { return };
    login.busy = false;
    match result {
        Ok(info) => {
            login.info = Some(info);
            login.error = None;
            if login.creating {
                register::open(s, tx);
            } else {
                login.step = LoginStep::Credentials;
                tx.focus("login-user", false);
            }
        }
        Err(err) => login.error = Some(err),
    }
}

pub fn failed(s: &mut State, err: String) {
    let Some(login) = listening(s) else { return };
    login.busy = false;
    login.error = Some(err);
    login.step = match login.step {
        LoginStep::Browser => before_browser(login),
        LoginStep::Stage => LoginStep::Register,
        step => step,
    };
    login.creating = login.step == LoginStep::Register;
}

/// Whether the login screen gave up on the browser page the engine wants to open.
pub fn unwanted_page(s: &mut State) -> bool {
    login_mut(s).is_some_and(|login| login.cancelling > 0)
}

/// Opens a page that signs in or finishes a step; its address is a secret.
fn open_url(s: &mut State, url: &str, tx: &mut Tx) {
    if let Err(err) = tx.open_url_redacted(url) {
        s.toast(tr!("Couldn't open your browser ({error}). Open this link: {url}", error = format!("{err:?}"), url = url), true);
    }
}

fn resolve(s: &mut State, _: &mut Tx) {
    let Some(login) = login_mut(s) else { return };
    let server = login.server.text.trim().to_owned();
    if server.is_empty() || login.busy {
        return;
    }
    login.busy = true;
    login.error = None;
    s.send(Command::ResolveServer(server));
}

fn sign_in(s: &mut State, _: &mut Tx) {
    let Some(login) = login_mut(s) else { return };
    let Some(info) = &login.info else { return };
    let user = login.user.text.trim().to_owned();
    if login.busy || user.is_empty() || login.password.text.is_empty() {
        return;
    }
    let command =
        Command::LoginPassword { server: info.server.to_string(), user, password: take_password(&mut login.password) };
    login.busy = true;
    login.error = None;
    s.send(command);
}

/// Moves a password out of its field, leaving the field empty, so only the zeroizing copy remains.
fn take_password(edit: &mut TextEdit) -> Zeroizing<String> {
    let password = Zeroizing::new(std::mem::take(&mut edit.text));
    edit.replace_text("");
    password
}

fn sign_in_oauth(s: &mut State, _: &mut Tx) {
    let Some(server) = login_mut(s).and_then(|login| login.info.as_ref()).map(|info| info.server.to_string()) else { return };
    go(s, LoginStep::Browser);
    s.send(Command::LoginOAuth { server });
}

fn sign_in_sso(s: &mut State, provider: Option<&IdentityProvider>) {
    let Some(server) = login_mut(s).and_then(|login| login.info.as_ref()).map(|info| info.server.clone()) else { return };
    go(s, LoginStep::Browser);
    s.send(Command::Auth(AuthRequest::Sso { server, provider: provider.map(|provider| provider.id.clone()) }));
}

/// The step the browser was opened from. OAuth servers have no "Create account" form.
fn before_browser(login: &Login) -> LoginStep {
    let oauth = login.info.as_ref().is_some_and(|info| info.oauth);
    if login.creating && !oauth { LoginStep::Register } else { LoginStep::Credentials }
}

fn back(s: &mut State, tx: &mut Tx) {
    let Some(login) = login_mut(s) else { return };
    let step = match login.step {
        LoginStep::Browser => before_browser(login),
        LoginStep::Stage => LoginStep::Register,
        LoginStep::ResetEmail => LoginStep::Credentials,
        LoginStep::ResetPassword => LoginStep::ResetEmail,
        LoginStep::Server | LoginStep::Credentials | LoginStep::Register => LoginStep::Server,
    };
    match step {
        LoginStep::Credentials => credentials(s, tx),
        LoginStep::Server => {
            login.info = None;
            forget_passwords(login);
            go(s, step);
            tx.focus("login-server", false);
        }
        step => go(s, step),
    }
}

/// Shows the ways to sign in to the chosen server.
fn credentials(s: &mut State, tx: &mut Tx) {
    if let Some(login) = login_mut(s) {
        login.creating = false;
        forget_passwords(login);
    }
    go(s, LoginStep::Credentials);
    tx.focus("login-user", false);
}

fn forget_passwords(login: &mut Login) {
    for password in [
        &mut login.password,
        &mut login.register.password,
        &mut login.register.confirm,
        &mut login.reset.password,
        &mut login.reset.confirm,
    ] {
        take_password(password);
    }
}

/// The saved session is there but couldn't be read, usually because the keyring is down or
/// locked: retry, or sign in again (which starts a new session).
pub fn restore_failed(err: &str, t: &Theme) -> El {
    let card = col()
        .key("restore-failed")
        .w(440.0)
        .gap(16.0)
        .padding(40.0)
        .radius(16.0)
        .fill(t.bg_canvas)
        .border(1.0, t.separator)
        .child(text(tr!("Couldn't open your session")).font(font::HEADING_MD).color(t.text_primary))
        .child(
            text(tr!("Ferrune couldn't read your saved sign-in from the system keyring. Your messages and keys are still on this device; make sure the keyring is unlocked and try again."))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(callout(t, err, true))
        .child(button(t, "restore-retry", tr!("Try again"), Kind::Primary, true).on_press(|s: &mut State| {
            s.phase = Phase::Starting;
            s.send(Command::Restore);
        }))
        .child(button(t, "restore-sign-in", tr!("Sign in instead"), Kind::Secondary, true).on_press(|s: &mut State| {
            s.phase = Phase::Login(Box::new(Login::new(None)));
        }));
    col().w_full().h_full().center().child(card)
}

pub fn view(s: &State, login: &Login, t: &Theme) -> El {
    let card = match login.step {
        LoginStep::Server => server_step(login, t),
        LoginStep::Credentials => credentials_step(s, login, t),
        LoginStep::Browser => browser_step(login, t),
        LoginStep::Register => register::form(s, login, t),
        LoginStep::Stage => register::stage(login, t),
        LoginStep::ResetEmail => reset::email_step(login, t),
        LoginStep::ResetPassword => reset::password_step(login, t),
    };
    let mut column = col().key("login-card").w(440.0).gap(24.0).padding(40.0).radius(16.0).fill(t.bg_canvas).border(1.0, t.separator);
    column = column.child(
        row().gap(12.0).center_y().child(
            el().size(40.0, 40.0).radius(12.0).fill(t.bg_accent).center().child(icon(&icons::LOCK_SOLID, 22.0).color(t.icon_on_solid)),
        )
        .child(text("Ferrune").font(font::HEADING_MD).color(t.text_primary)),
    );
    if let Some(notice) = &login.notice {
        column = column.child(callout(t, notice, false));
    }
    column = column.child(card);
    if let Some(error) = &login.error {
        column = column.child(callout(t, error, true));
    }
    // The longer forms don't fit a small window.
    col()
        .key("login")
        .w_full()
        .h_full()
        .fill(t.bg_subtle_secondary)
        .scroll(ScrollSpec::default())
        .child(col().w_full().min_h_frac(1.0).py(24.0).center().child(column))
}

fn callout(t: &Theme, message: &str, error: bool) -> El {
    let (fill, color, glyph) =
        if error { (t.bg_critical_subtle, t.text_critical, &icons::ERROR_SOLID) } else { (t.bg_info_subtle, t.text_primary, &icons::INFO) };
    row()
        .role(if error { "alert" } else { "status" })
        .gap(8.0)
        .padding(12.0)
        .radius(8.0)
        .fill(fill)
        .child(icon(glyph, 20.0).color(color))
        .child(text(message).font(font::BODY_MD).color(color).wrap().grow(1.0).shrink())
}

fn server_step(login: &Login, t: &Theme) -> El {
    let continue_button = if login.busy || login.server.text.trim().is_empty() {
        button_disabled(t, "login-continue", if login.busy { tr!("Checking…") } else { tr!("Continue") }, true)
    } else {
        button(t, "login-continue", tr!("Continue"), Kind::Primary, true).on_press(resolve)
    };
    let (title, explanation, other) = if login.creating {
        (
            tr!("Create account"),
            tr!("Where should your account live? Enter a homeserver, like matrix.org or your organisation's server."),
            prompt(t, tr!("Already have an account?"), link(t, "login-existing", tr!("Sign in")).on_press(|s: &mut State| set_creating(s, false))),
        )
    } else {
        (
            tr!("Sign in"),
            tr!("Where does your account live? Enter your homeserver, like matrix.org or your organisation's server."),
            prompt(t, tr!("New to Matrix?"), link(t, "login-create", tr!("Create an account")).on_press(|s: &mut State| set_creating(s, true))),
        )
    };
    col()
        .gap(16.0)
        .child(heading(t, title))
        .child(paragraph(t, explanation))
        .child(label(t, tr!("Homeserver")))
        .child(
            input(t, "login-server", &login.server, "matrix.org", |login| &mut login.server)
                .on_input_change(|s: &mut State, _: &mut Tx| cancel_if_busy(s))
                .on_submit(resolve),
        )
        .child(continue_button.w_full())
        .child(other)
}

fn set_creating(s: &mut State, creating: bool) {
    if let Some(login) = login_mut(s) {
        login.creating = creating;
        login.error = None;
    }
}

/// An edit made what the engine is working on out of date.
fn cancel_if_busy(s: &mut State) {
    if let Some(step) = login_mut(s).filter(|login| login.busy).map(|login| login.step) {
        go(s, step);
    }
}

fn credentials_step(s: &State, login: &Login, t: &Theme) -> El {
    let Some(info) = &login.info else { return col() };
    let host = url_host(&info.server);
    let mut column = col().gap(16.0).child(heading(t, tr!("Sign in"))).child(change_server(t, tr!("to {host}", host)));
    let forgot = || link(t, "login-forgot", tr!("Forgot password?")).on_press(reset::open);
    if info.oauth {
        column = column.child(
            button(t, "login-oauth", &tr!("Continue with {host}", host), Kind::Primary, true).w_full().on_press(sign_in_oauth),
        );
    }
    if info.password {
        if info.oauth {
            column = column.child(text(tr!("or sign in with a password")).font(font::BODY_SM).color(t.text_secondary).self_center());
        }
        let ready = !login.busy && !login.user.text.trim().is_empty() && !login.password.text.is_empty();
        let submit = if ready {
            button(t, "login-submit", tr!("Sign in"), if info.oauth { Kind::Secondary } else { Kind::Primary }, true).on_press(sign_in)
        } else {
            button_disabled(t, "login-submit", if login.busy { tr!("Signing in…") } else { tr!("Sign in") }, true)
        };
        column = column
            .child(label(t, tr!("Username")))
            .child(input(t, "login-user", &login.user, tr!("Username or @user:server"), |login| &mut login.user))
            .child(label(t, tr!("Password")))
            .child(input(t, "login-password", &login.password, tr!("Password"), |login| &mut login.password).on_submit(sign_in))
            .child(row().child(forgot()))
            .child(submit.w_full());
    }
    // An OAuth server's own single sign-on only leads to the same page.
    if info.sso.is_some() && !info.oauth {
        if info.password {
            column = column.child(or(t));
        }
        column = column.children(sso_buttons(s, login, t, !info.password));
    }
    if info.oauth && !info.password {
        column = column.child(row().child(forgot()));
    }
    column.child(prompt(t, tr!("New to Matrix?"), link(t, "login-create", tr!("Create an account")).on_press(register::open)))
}

/// A button per identity provider, or one for whatever the server offers.
fn sso_buttons(s: &State, login: &Login, t: &Theme, primary: bool) -> Vec<El> {
    let providers = login.info.as_ref().and_then(|info| info.sso.as_deref()).unwrap_or_default();
    if providers.is_empty() {
        let kind = if primary { Kind::Primary } else { Kind::Secondary };
        let button = button(t, "login-sso", tr!("Continue with single sign-on"), kind, true);
        return vec![button.w_full().on_press(|s: &mut State| sign_in_sso(s, None))];
    }
    providers.iter().map(|provider| provider_button(s, t, provider)).collect()
}

fn provider_button(s: &State, t: &Theme, provider: &IdentityProvider) -> El {
    let title = tr!("Continue with {provider}", provider = provider.name);
    let (fill, border, label_text) = (t.bg_canvas, t.border_interactive_secondary, title.clone());
    let mut button = Button::new(title)
        .control_size(ControlSize::Large)
        .variant(ButtonVariant::Outline)
        .skin_with(move |skin| skin.fill(fill).ring(Some((1.0, border))))
        .label_with(move |_, ink| text(label_text).font(font::BODY_LG_SEMI).color(ink));
    if let Some(brand) = provider.brand {
        button = button.leading_with(move |ink| icon(brand_icon(brand), 20.0).color(ink));
    } else if let Some(pixels) = provider.icon.as_ref().and_then(|icon| s.images.pixels(None, icon, PROVIDER_ICON)) {
        button = button.leading(el().size(20.0, 20.0).clip_rounded(4.0).pixels_fit(&pixels, SurfaceFit::Fit));
    }
    let provider = provider.clone();
    button
        .build(&t.kit())
        .key(format!("login-sso-{}", provider.id))
        .w_full()
        .on_press(move |s: &mut State| sign_in_sso(s, Some(&provider)))
}

fn brand_icon(brand: Brand) -> &'static Icon {
    match brand {
        Brand::Apple => &icons::BRAND_APPLE,
        Brand::Facebook => &icons::BRAND_FACEBOOK,
        Brand::GitHub => &icons::BRAND_GITHUB,
        Brand::GitLab => &icons::BRAND_GITLAB,
        Brand::Google => &icons::BRAND_GOOGLE,
        Brand::Twitter => &icons::BRAND_X,
    }
}

fn browser_step(login: &Login, t: &Theme) -> El {
    let host = login.info.as_ref().map(|i| url_host(&i.server)).unwrap_or_default();
    let explanation = if login.creating {
        tr!("Create your account on {host} in the browser window that just opened, then come back here.", host)
    } else {
        tr!("Finish signing in to {host} in the browser window that just opened, then come back here.", host)
    };
    col()
        .gap(16.0)
        .child(heading(t, tr!("Continue in your browser")))
        .child(paragraph(t, explanation))
        .child(button(t, "login-cancel", tr!("Cancel"), Kind::Secondary, true).w_full().on_press(back))
}

/// A text field of the login screen; `edit_of` finds its text in the state.
fn input(t: &Theme, key: &str, edit: &TextEdit, placeholder: &str, edit_of: fn(&mut Login) -> &mut TextEdit) -> El {
    field(t, key, edit, placeholder, font::BODY_LG).on_edit_opt(move |s: &mut State| login_mut(s).map(edit_of))
}

fn heading(t: &Theme, title: &str) -> El {
    text(title).role("heading").font(font::HEADING_LG).color(t.text_primary).wrap()
}

fn paragraph(t: &Theme, message: impl Into<String>) -> El {
    text(message.into()).font(font::BODY_MD).color(t.text_secondary).wrap()
}

fn label(t: &Theme, label: &str) -> El {
    text(label).font(font::BODY_SM_MEDIUM).color(t.text_primary).mb(-8.0)
}

/// What to know about the field above.
fn hint(t: &Theme, key: &str, message: &str, color: Color) -> El {
    let role = if color == t.text_critical { "alert" } else { "status" };
    text(message).key(key).role(role).font(font::BODY_SM).color(color).wrap().mt(-10.0)
}

fn password_hint(t: &Theme, key: &str, password: &TextEdit, confirm: &TextEdit) -> El {
    if !confirm.text.is_empty() && password.text != confirm.text {
        hint(t, key, tr!("The passwords don't match."), t.text_critical)
    } else {
        hint(t, key, tr!("Use at least 8 characters."), t.text_secondary)
    }
}

/// A question with the link that answers it.
fn prompt(t: &Theme, question: &str, link: El) -> El {
    row().gap(6.0).justify_center().child(text(question).font(font::BODY_MD).color(t.text_secondary)).child(link)
}

fn or(t: &Theme) -> El {
    let line = || el().h(1.0).grow(1.0).fill(t.separator);
    row().gap(12.0).center_y().child(line()).child(text(tr!(ctx: "separator", "or")).font(font::BODY_SM).color(t.text_secondary)).child(line())
}

/// Which server the step is about.
fn change_server(t: &Theme, server: String) -> El {
    row()
        .gap(8.0)
        .center_y()
        .child(text(server).font(font::BODY_LG).color(t.text_secondary).grow(1.0).shrink().truncate())
        .child(link(t, "login-change", tr!("Change")).on_press(back))
}

fn link(t: &Theme, key: &str, label: &str) -> El {
    text(label).key(key).role("button").focusable(true).cursor(Cursor::Pointer).font(font::BODY_MD_SEMI).color(t.text_link)
}

/// Enough to catch a slip; the server has the last word.
fn looks_like_email(address: &str) -> bool {
    address.split_once('@').is_some_and(|(user, host)| !user.is_empty() && !host.is_empty())
        && !address.contains(char::is_whitespace)
}

fn url_host(server: &str) -> String {
    url::Url::parse(server).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_else(|| server.to_owned())
}

#[cfg(test)]
mod tests {
    use ferrune_core::{EmailNeed, RegisterFailure, RegisterField, ResetTicket, Stage, UsernameCheck};

    use super::*;

    /// The login screen with no engine: tests play its part.
    fn screen() -> State {
        let mut s = State::new(None, crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into()));
        s.phase = Phase::Login(Box::new(Login::new(None)));
        s
    }

    fn info(oauth: bool) -> Result<ServerInfo, String> {
        Ok(ServerInfo { server: "https://example.org/".into(), password: true, oauth, sso: None })
    }

    fn login(s: &mut State) -> &mut Login {
        login_mut(s).expect("the login screen")
    }

    fn cancelled(s: &mut State) {
        apply(s, AuthUpdate::Cancelled, &mut Tx::default());
    }

    #[test]
    fn answers_to_an_abandoned_step_are_ignored() {
        let (mut s, tx) = (screen(), &mut Tx::default());
        server_found(&mut s, info(false), tx);
        reset::open(&mut s, tx);
        cancelled(&mut s);
        login(&mut s).busy = true;
        back(&mut s, tx);
        // The engine answered before it heard of going back, and again afterwards.
        apply(&mut s, AuthUpdate::ResetEmail(Ok(ResetTicket::preview())), tx);
        failed(&mut s, "too late".into());
        server_found(&mut s, info(true), tx);
        assert!(unwanted_page(&mut s));
        let screen = login(&mut s);
        assert!(screen.step == LoginStep::Credentials && screen.error.is_none() && screen.reset.ticket.is_none());
        assert!(screen.info.as_ref().is_some_and(|info| !info.oauth));

        cancelled(&mut s);
        assert!(!unwanted_page(&mut s));
        failed(&mut s, "wrong password".into());
        assert_eq!(login(&mut s).error.as_deref(), Some("wrong password"));
    }

    #[test]
    fn a_username_check_only_counts_for_the_name_shown() {
        let (mut s, tx) = (screen(), &mut Tx::default());
        login(&mut s).creating = true;
        server_found(&mut s, info(false), tx);
        cancelled(&mut s);
        assert!(login(&mut s).step == LoginStep::Register);
        apply(&mut s, AuthUpdate::Registration(Ok(EmailNeed::None)), tx);
        login(&mut s).register.username.replace_text("alice2");
        apply(&mut s, AuthUpdate::Username { username: "alice".into(), check: UsernameCheck::Taken }, tx);
        assert_eq!(login(&mut s).register.check, None);
        apply(&mut s, AuthUpdate::Username { username: "alice2".into(), check: UsernameCheck::Available }, tx);
        assert_eq!(login(&mut s).register.check, Some(UsernameCheck::Available));
    }

    #[test]
    fn a_refused_registration_returns_to_the_filled_in_form() {
        let (mut s, tx) = (screen(), &mut Tx::default());
        login(&mut s).creating = true;
        server_found(&mut s, info(false), tx);
        cancelled(&mut s);
        login(&mut s).register.password.replace_text("correct horse");
        apply(&mut s, AuthUpdate::Stage { stage: Stage::Token, error: None }, tx);
        assert!(login(&mut s).step == LoginStep::Stage);
        let failure = RegisterFailure { field: Some(RegisterField::Username), message: "Taken.".into() };
        apply(&mut s, AuthUpdate::RegisterFailed(failure), tx);
        let screen = login(&mut s);
        assert!(screen.step == LoginStep::Register && screen.register.password.text == "correct horse");
        assert_eq!(screen.register.failure.as_ref().map(|failure| failure.message.as_str()), Some("Taken."));
    }

    #[test]
    fn a_password_reset_ends_at_signing_in_with_nothing_kept() {
        let (mut s, tx) = (screen(), &mut Tx::default());
        server_found(&mut s, info(false), tx);
        reset::open(&mut s, tx);
        cancelled(&mut s);
        apply(&mut s, AuthUpdate::ResetEmail(Ok(ResetTicket::preview())), tx);
        assert!(login(&mut s).step == LoginStep::ResetPassword);
        login(&mut s).reset.password.replace_text("correct horse");
        apply(&mut s, AuthUpdate::PasswordReset(Err("not yet".into())), tx);
        let screen = login(&mut s);
        assert!(screen.step == LoginStep::ResetPassword && screen.reset.password.text == "correct horse");
        apply(&mut s, AuthUpdate::PasswordReset(Ok(())), tx);
        let screen = login(&mut s);
        assert!(screen.step == LoginStep::Credentials && screen.notice.is_some() && screen.error.is_none());
        assert!(screen.reset.password.text.is_empty() && screen.reset.ticket.is_none());
    }

    #[test]
    fn oauth_registration_that_fails_offers_to_sign_in() {
        let (mut s, tx) = (screen(), &mut Tx::default());
        login(&mut s).creating = true;
        server_found(&mut s, info(true), tx);
        cancelled(&mut s);
        assert!(login(&mut s).step == LoginStep::Browser);
        failed(&mut s, "This server doesn't let apps create accounts.".into());
        let screen = login(&mut s);
        assert!(screen.step == LoginStep::Credentials && !screen.creating && screen.error.is_some());
    }
}
