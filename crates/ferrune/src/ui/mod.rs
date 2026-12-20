//! The window: login, or Element's three-column layout with its overlays.

mod login;
mod menu;
mod message;
mod room;
mod rooms;
pub mod scenes;
mod security;
mod time;
mod widgets;

use rune::{Align, Color, Cursor, Cx, El, Key, KeyEvent, Side, Tx, col, el, icon, row, text};

use crate::{
    app::{Dialog, Phase, Session, State},
    icons,
    theme::{Theme, font},
    ui::menu::{MenuItem, menu},
};

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    s.dark.set(dark);
    let t = Theme::get(dark);
    let body = match &s.phase {
        Phase::Starting => splash(t),
        Phase::Login(login) => login::view(s, login, t),
        Phase::Session(session) => shell(s, session, t),
    };
    let mut root = el().key("root").w_full().h_full().fill(t.bg_canvas).child(body);
    if !s.toasts.is_empty() {
        root = root.child(toasts(s, t));
    }
    root
}

fn splash(t: &Theme) -> El {
    col()
        .w_full()
        .h_full()
        .center()
        .gap(16.0)
        .child(el().size(64.0, 64.0).radius(16.0).fill(t.bg_accent).center().child(icon(&icons::LOCK_SOLID, 32.0).color(t.icon_on_solid)))
        .child(text("Ferrune").font(font::HEADING_MD).color(t.text_primary))
}

fn shell(s: &State, session: &Session, t: &Theme) -> El {
    let main = match &session.room {
        Some(view) => room::view(s, session, view, t),
        None => empty_room(t, session),
    };
    let mut shell = row()
        .key("shell")
        .w_full()
        .h_full()
        .child(rooms::space_bar(s, session, t))
        .child(rooms::panel(s, session, t))
        .child(main);
    if session.account_menu {
        shell = shell.child(account_menu(t, session));
    }
    if let Some(room) = session.room_menu.as_ref().and_then(|id| session.rooms.iter().find(|r| r.id == *id)) {
        shell = shell.child(rooms::room_menu(t, room));
    }
    if let Some(dialog) = &session.dialog {
        shell = shell.child(security::dialog(t, session, dialog));
    } else if let Some(verification) = &session.verification {
        shell = shell.child(security::verification(t, verification));
    }
    shell
}

fn empty_room(t: &Theme, session: &Session) -> El {
    let name = session.account.display_name.as_deref().unwrap_or(&session.account.user_id);
    col()
        .grow(1.0)
        .h_full()
        .center()
        .gap(8.0)
        .fill(t.bg_canvas)
        .child(text(format!("Welcome, {name}")).font(font::HEADING_MD).color(t.text_primary))
        .child(text("Pick a conversation from the list to start chatting.").font(font::BODY_MD).color(t.text_secondary))
}

fn account_menu(t: &Theme, session: &Session) -> El {
    let mut items = vec![MenuItem::new("Verify this device", &icons::VERIFIED, |s| s.send(ferrune_core::Command::VerifyThisDevice))];
    match session.security.recovery {
        ferrune_core::vm::Recovery::Disabled => {
            items.push(MenuItem::new("Set up recovery", &icons::KEY, |s| s.send(ferrune_core::Command::EnableRecovery)));
        }
        ferrune_core::vm::Recovery::Enabled => {
            items.push(MenuItem::new("Change recovery key", &icons::KEY, |s| s.send(ferrune_core::Command::ResetRecoveryKey)));
        }
        _ => {}
    }
    items.push(
        MenuItem::new("Sign out", &icons::SIGN_OUT, |s| {
            if let Some(session) = s.session_mut() {
                session.dialog = Some(Dialog::ConfirmLogout);
            }
        })
        .critical(),
    );
    let header = col()
        .px(16.0)
        .py(8.0)
        .child(text(session.account.display_name.as_deref().unwrap_or(&session.account.user_id)).font(font::BODY_MD_SEMI).color(t.text_primary))
        .child(text(session.account.user_id.as_ref()).font(font::BODY_SM).color(t.text_secondary));
    menu(t, "account-button", Side::Right, Align::Start, Some(header), items, |s| {
        if let Some(session) = s.session_mut() {
            session.account_menu = false;
        }
    })
}

fn toasts(s: &State, t: &Theme) -> El {
    col()
        .key("toasts")
        .role("status")
        .pin(None, None, Some(24.0), Some(24.0))
        .w(360.0)
        .gap(8.0)
        .children(s.toasts.iter().map(|toast| {
            let id = toast.id;
            row()
                .key(format!("toast-{id}"))
                .gap(12.0)
                .padding(12.0)
                .center_y()
                .radius(12.0)
                .fill(if toast.error { t.bg_critical_subtle } else { t.bg_action_primary })
                .shadow(4.0, 16.0, Color::BLACK.alpha(0.2))
                .child(
                    text(toast.text.as_str())
                        .font(font::BODY_MD)
                        .color(if toast.error { t.text_critical } else { t.text_on_solid })
                        .wrap()
                        .grow(1.0)
                        .shrink(),
                )
                .child(
                    el().key(format!("toast-close-{id}"))
                        .role("button")
                        .label("Dismiss")
                        .cursor(Cursor::Pointer)
                        .child(icon(&icons::CLOSE, 16.0).color(if toast.error { t.icon_critical } else { t.icon_on_solid }))
                        .on_press(move |s: &mut State| s.dismiss_toast(id)),
                )
        }))
}

/// Window-wide shortcuts, as in Element: ⌘/Ctrl+K searches rooms, Escape backs out of
/// replies, edits and menus.
pub fn on_key(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    if key.is_command('k') {
        tx.focus("room-search", true);
        return true;
    }
    match &key.key {
        Key::Escape => {
            let Some(session) = s.session_mut() else { return false };
            if session.account_menu || session.room_menu.is_some() {
                session.account_menu = false;
                session.room_menu = None;
                return true;
            }
            match &session.room {
                Some(view) if !matches!(view.mode, crate::app::ComposerMode::Normal) => {
                    room::cancel_mode(s, tx);
                    true
                }
                _ => false,
            }
        }
        _ => false,
    }
}
