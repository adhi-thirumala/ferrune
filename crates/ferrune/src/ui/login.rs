//! Sign-in: pick a homeserver, then OAuth (Matrix Authentication Service) or a password.

use ferrune_core::{AuthUpdate, Command, Zeroizing};
use rune::{Cursor, El, Tx, col, icon, row, text};

use crate::{
    app::{Login, LoginStep, Phase, State},
    icons,
    theme::{Theme, font},
    ui::widgets::{Kind, button, button_disabled, field},
};

fn login_mut(s: &mut State) -> Option<&mut Login> {
    match &mut s.phase {
        Phase::Login(login) => Some(login),
        _ => None,
    }
}

pub fn apply(_s: &mut State, update: AuthUpdate, _tx: &mut Tx) {
    match update {}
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
    let command = Command::LoginPassword {
        server: info.server.to_string(),
        user,
        password: Zeroizing::new(std::mem::take(&mut login.password.text)),
    };
    login.password.replace_text("");
    login.busy = true;
    login.error = None;
    s.send(command);
}

fn sign_in_oauth(s: &mut State, _: &mut Tx) {
    let Some(login) = login_mut(s) else { return };
    let Some(info) = &login.info else { return };
    let command = Command::LoginOAuth { server: info.server.to_string() };
    login.step = LoginStep::Browser;
    login.error = None;
    s.send(command);
}

fn back(s: &mut State, tx: &mut Tx) {
    if let Some(login) = login_mut(s) {
        if login.step == LoginStep::Browser {
            login.step = LoginStep::Credentials;
            s.send(Command::CancelLogin);
            return;
        }
        login.step = LoginStep::Server;
        login.info = None;
        login.error = None;
        login.busy = false;
        tx.focus("login-server", false);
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
        .child(text("Couldn't open your session").font(font::HEADING_MD).color(t.text_primary))
        .child(
            text("Ferrune couldn't read your saved sign-in from the system keyring. Your messages and keys are still on this device; make sure the keyring is unlocked and try again.")
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(callout(t, err, true))
        .child(button(t, "restore-retry", "Try again", Kind::Primary, true).on_press(|s: &mut State| {
            s.phase = Phase::Starting;
            s.send(Command::Restore);
        }))
        .child(button(t, "restore-sign-in", "Sign in instead", Kind::Secondary, true).on_press(|s: &mut State| {
            s.phase = Phase::Login(Box::new(Login::new(None)));
        }));
    col().w_full().h_full().center().child(card)
}

pub fn view(login: &Login, t: &Theme) -> El {
    let card = match login.step {
        LoginStep::Server => server_step(login, t),
        LoginStep::Credentials => credentials_step(login, t),
        LoginStep::Browser => browser_step(login, t),
    };
    let mut column = col().key("login-card").w(440.0).gap(24.0).padding(40.0).radius(16.0).fill(t.bg_canvas).border(1.0, t.separator);
    column = column.child(
        row().gap(12.0).center_y().child(
            rune::el().size(40.0, 40.0).radius(12.0).fill(t.bg_accent).center().child(icon(&icons::LOCK_SOLID, 22.0).color(t.icon_on_solid)),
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
    col().w_full().h_full().center().fill(t.bg_subtle_secondary).child(column)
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
        button_disabled(t, "login-continue", if login.busy { "Checking…" } else { "Continue" }, true)
    } else {
        button(t, "login-continue", "Continue", Kind::Primary, true).on_press(resolve)
    };
    col()
        .gap(16.0)
        .child(text("Sign in").font(font::HEADING_LG).color(t.text_primary))
        .child(text("Where does your account live? Enter your homeserver, like matrix.org or your organisation's server.").font(font::BODY_MD).color(t.text_secondary).wrap())
        .child(label(t, "Homeserver"))
        .child(field(t, "login-server", &login.server, "matrix.org", font::BODY_LG).on_edit_opt(|s: &mut State| login_mut(s).map(|l| &mut l.server)).on_submit(resolve))
        .child(continue_button.w_full())
}

fn credentials_step(login: &Login, t: &Theme) -> El {
    let Some(info) = &login.info else { return col() };
    let host = url_host(&info.server);
    let mut column = col()
        .gap(16.0)
        .child(text("Sign in").font(font::HEADING_LG).color(t.text_primary))
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(text(format!("to {host}")).font(font::BODY_LG).color(t.text_secondary).grow(1.0).shrink().truncate())
                .child(link(t, "login-change", "Change").on_press(back)),
        );
    if info.oauth {
        column = column.child(
            button(t, "login-oauth", &format!("Continue with {host}"), Kind::Primary, true).w_full().on_press(sign_in_oauth),
        );
    }
    if info.password {
        if info.oauth {
            column = column.child(text("or sign in with a password").font(font::BODY_SM).color(t.text_secondary).self_center());
        }
        let ready = !login.busy && !login.user.text.trim().is_empty() && !login.password.text.is_empty();
        let submit = if ready {
            button(t, "login-submit", "Sign in", if info.oauth { Kind::Secondary } else { Kind::Primary }, true).on_press(sign_in)
        } else {
            button_disabled(t, "login-submit", if login.busy { "Signing in…" } else { "Sign in" }, true)
        };
        column = column
            .child(label(t, "Username"))
            .child(field(t, "login-user", &login.user, "Username or @user:server", font::BODY_LG).on_edit_opt(|s: &mut State| login_mut(s).map(|l| &mut l.user)))
            .child(label(t, "Password"))
            .child(field(t, "login-password", &login.password, "Password", font::BODY_LG).on_edit_opt(|s: &mut State| login_mut(s).map(|l| &mut l.password)).on_submit(sign_in))
            .child(submit.w_full());
    }
    column
}

fn browser_step(login: &Login, t: &Theme) -> El {
    let host = login.info.as_ref().map(|i| url_host(&i.server)).unwrap_or_default();
    col()
        .gap(16.0)
        .child(text("Continue in your browser").font(font::HEADING_LG).color(t.text_primary))
        .child(
            text(format!("Finish signing in to {host} in the browser window that just opened, then come back here."))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(button(t, "login-cancel", "Cancel", Kind::Secondary, true).w_full().on_press(back))
}

fn label(t: &Theme, label: &str) -> El {
    text(label).font(font::BODY_SM_MEDIUM).color(t.text_primary).mb(-8.0)
}

fn link(t: &Theme, key: &str, label: &str) -> El {
    text(label).key(key).role("button").focusable(true).cursor(Cursor::Pointer).font(font::BODY_MD_SEMI).color(t.text_link)
}

fn url_host(server: &str) -> String {
    url::Url::parse(server).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_else(|| server.to_owned())
}
