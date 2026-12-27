//! The window: login, or Element's three-column layout with its overlays.

pub mod autocomplete;
pub mod call;
pub mod commands;
pub mod composer;
mod composer_dialogs;
pub mod create_room;
pub mod downloads;
pub mod emoji_picker;
pub mod format;
pub mod history;
pub mod knocks;
pub mod lightbox;
pub mod location;
pub mod login;
mod members;
mod message;
pub mod message_menu;
pub mod navigate;
pub mod player;
pub mod polls;
mod room;
pub mod room_info;
pub mod room_settings;
mod rooms;
pub mod scenes;
pub mod search;
pub mod security;
pub mod settings;
pub mod spaces;
pub mod stickers;
pub mod switcher;
pub mod threads;
mod time;
#[cfg(any(windows, target_os = "macos", test))]
pub mod update;
pub mod uploads;
pub mod url_preview;
pub mod voice;
mod widgets;

use ferrune_l10n::tr;
use rune::{Cx, El, Key, KeyEvent, Tx, col, el, icon, row, text};

use crate::{
    app::{Dialog, Phase, Session, State},
    desktop, icons,
    theme::{Theme, font},
    ui::widgets::avatar,
};

/// Each feature's own state, for the signed-in session.
#[derive(Default)]
pub struct Features {
    pub composer: composer::ComposerState,
    pub downloads: downloads::DownloadsState,
    pub history: history::HistoryState,
    pub knocks: knocks::KnockState,
    pub location: location::LocationState,
    pub message_menu: message_menu::MenuState,
    pub player: player::PlayerState,
    pub polls: polls::PollState,
    pub room_settings: room_settings::RoomSettingsState,
    pub search: search::SearchState,
    pub security: security::SecurityState,
    pub spaces: spaces::SpacesState,
    pub stickers: stickers::StickerState,
    pub url_previews: url_preview::PreviewState,
    pub voice: voice::VoiceState,
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let prefs = &s.desktop.prefs;
    let dark = prefs.theme.dark(cx.system_dark());
    s.dark.set(dark);
    location::wake_at_expiry(s, cx);
    time::set_24_hour(prefs.time_format.uses_24_hour(cx.uses_24_hour_time()));
    cx.zoom(f32::from(prefs.font_size) / f32::from(desktop::DEFAULT_FONT_SIZE));
    s.scale.set(cx.env().scale);
    s.window_width.set(cx.window_width());
    let shown = |list: &str| {
        let (x, w) = cx.layout_with(list, |[x, _, w, _]| (x, w)).unwrap_or_default();
        w.min(cx.window_width() - x)
    };
    s.list_widths.set((shown("timeline"), shown("thread-timeline")));
    let t = Theme::get(dark);
    // Overlays (menus, dialogs, viewers) stack above the window in this order.
    let mut layer = Vec::new();
    #[cfg(any(windows, target_os = "macos", test))]
    layer.extend(update::popup(s, t));
    let body = match &s.phase {
        Phase::Starting => splash(t),
        Phase::RestoreFailed(err) => login::restore_failed(err, t),
        Phase::Login(login) => login::view(s, login, t),
        Phase::Session(session) => shell(s, session, t, &mut layer),
    };
    // Where the message lists end, whatever the composers below them hold.
    let ends = ["timeline", "thread-timeline"].map(|list| cx.layout_with(list, |[_, y, _, h]| y + h));
    let lists_end = ends.into_iter().flatten().reduce(f32::min);
    layer.extend(toasts(s, t, cx.window_height(), lists_end));
    if let Some(menu) = &s.popup_menu {
        let menu = rune_kit::Menu::from_popup_menu("popup-menu", menu, |s: &mut State, picked, tx: &mut Tx| {
            s.popup_menu = None;
            tx.resolve_popup_menu(picked);
        });
        drop(menu.build(&t.kit(), &mut layer));
    }
    rune_kit::root(el().key("root").w_full().h_full().fill(t.bg_canvas).on_any_press(desktop::on_any_press).child(body), layer)
}

fn splash(t: &Theme) -> El {
    col()
        .w_full()
        .h_full()
        .center()
        .child(icon(&icons::FERRUNE, 128.0))
        .child(text("Ferrune").font(font::HEADING_MD).color(t.text_primary))
}

fn shell(s: &State, session: &Session, t: &Theme, layer: &mut Vec<El>) -> El {
    let main = if let Some(call) = call::view(s, session) {
        call
    } else if let Some(view) = &session.room {
        match &session.space_home {
            // The space is open as the engine's room only so its members panel can serve it; the
            // space home stays on screen behind the panel.
            Some(home) if home.id == view.id => spaces::home(s, session, home, t),
            _ => room::view(s, session, view, t),
        }
    } else if let Some(preview) = knocks::preview(s, session, t) {
        preview
    } else if let Some(home) = &session.space_home {
        spaces::home(s, session, home, t)
    } else {
        empty_room(t, session)
    };
    let mut shell = row()
        .key("shell")
        .w_full()
        .h_full()
        .child(rooms::space_bar(s, session, t))
        .child(rooms::panel(s, session, t))
        .child(main)
        .child(rooms::resize_handle(s, t));
    if let Some(panel) = room_info::panel(s, session, t) {
        shell = shell.child(panel);
    }
    if let Some(room) = &session.room {
        message::receipts_layer(s, t, room, layer);
    }
    if let Some(card) = call::return_card(s, session, t) {
        shell = shell.child(card);
    }
    if let Some(rings) = call::rings(s, session, t) {
        layer.push(rings);
    }
    call::picker(t, &s.calls, layer);
    for feature in [
        composer::layer,
        history::layer,
        knocks::layer,
        location::layer,
        message_menu::layer,
        polls::layer,
        room_settings::layer,
        search::layer,
        spaces::layer,
        stickers::layer,
    ] {
        feature(s, session, t, layer);
    }
    if session.compose_menu {
        create_room::compose_menu(t, session, layer);
    }
    if let Some(dialog) = &session.room_dialog {
        create_room::dialog(s, t, dialog, layer);
    }
    if session.account_menu {
        account_menu(s, t, session, layer);
    }
    if let Some(view) = &session.switcher {
        switcher::view(s, t, view, layer);
    }
    if let Some(room) = session.room_menu.as_ref().and_then(|id| session.rooms.iter().find(|r| r.id == *id)) {
        rooms::room_menu(t, room, layer);
    }
    if session.emoji.picker.is_some() {
        layer.push(emoji_picker::view(t, &session.emoji));
    }
    if let Some(lightbox) = &session.lightbox {
        layer.push(lightbox::view(s, t, lightbox));
    }
    if let Some(view) = &session.settings {
        settings::view(s, session, view, t, layer);
    }
    if let Some(dialog) = &session.dialog {
        security::dialog(t, session, dialog, layer);
    } else if let Some(verification) = &session.verification {
        security::verification(s, t, session, verification, layer);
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
        .child(text(tr!("Welcome, {name}", name)).font(font::HEADING_MD).color(t.text_primary))
        .child(text(tr!("Pick a conversation from the list to start chatting.")).font(font::BODY_MD).color(t.text_secondary))
}

fn close_account_menu(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.account_menu = false;
    }
}

fn account_menu(s: &State, t: &Theme, session: &Session, layer: &mut Vec<El>) {
    let name = session.account.display_name.as_deref().unwrap_or(&session.account.user_id);
    let header = row()
        .px(12.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .child(avatar(s, t, &session.account.user_id, name, session.account.avatar.as_ref(), 32.0))
        .child(
            col()
                .gap(2.0)
                .child(text(name).font(font::BODY_MD_SEMI).color(t.text_primary))
                .child(text(session.account.user_id.as_ref()).font(font::BODY_SM).color(t.text_secondary)),
        );
    let item = |label: &'static str, glyph: &'static rune::Icon| {
        rune_kit::MenuItem::new(label).icon(glyph).on_select(close_account_menu)
    };
    let mut menu = rune_kit::Menu::new("account")
        .placement(rune_kit::Placement::RightStart)
        .gutter(4.0)
        .min_width(200.0)
        .open(true)
        .on_close(close_account_menu)
        .custom(header)
        .separator()
        .item(item(tr!("All settings"), &icons::SETTINGS).on_select(|s: &mut State| settings::open(s, settings::Tab::Account)))
        .item(item(tr!("Verify this device"), &icons::VERIFIED).on_select(security::verify_this_device));
    menu = menu.item(item(tr!("Rooms you've left"), &icons::HISTORY).on_select(room_settings::open_left));
    match session.security.recovery {
        ferrune_core::vm::Recovery::Disabled => {
            menu = menu.item(item(tr!("Set up recovery"), &icons::KEY).on_select(|s: &mut State| s.send(ferrune_core::Command::EnableRecovery)));
        }
        ferrune_core::vm::Recovery::Enabled => {
            menu = menu.item(item(tr!("Change recovery key"), &icons::KEY).on_select(|s: &mut State| s.send(ferrune_core::Command::ResetRecoveryKey)));
        }
        _ => {}
    }
    menu.item(
        item(tr!("Sign out"), &icons::SIGN_OUT).danger(true).on_select(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.dialog = Some(Dialog::ConfirmLogout);
            }
        }),
    )
    .build_overlay(&t.kit(), layer);
}

/// The bottom right corner: toasts, and below them the downloads.
fn toasts(s: &State, t: &Theme, window_h: f32, lists_end: Option<f32>) -> Option<El> {
    // Leaves room for the update popup in the top corner.
    let downloads = s.session().and_then(|session| downloads::popup(session, t, (window_h - 360.0).clamp(80.0, 264.0)));
    if s.toasts.is_empty() && downloads.is_none() {
        return None;
    }
    let bottom = match s.session() {
        // Downloads stay a while, so not over the video controls, or the composer and the
        // button to the latest message.
        Some(session) if downloads.is_some() && session.lightbox.is_some() => 76.0,
        Some(session) if downloads.is_some() && session.room.is_some() => lists_end.map_or(124.0, |end| (window_h - end + 64.0).min(window_h - 200.0)),
        _ => 24.0,
    };
    let kit = t.kit();
    let mut region = rune_kit::ToastRegion::new().pin(None, None, Some(24.0), Some(bottom)).gap(8.0);
    for toast in &s.toasts {
        let id = toast.id;
        let base = rune_kit::Toast::new(format!("toast-{id}"), toast.text.as_str())
            .wrap_title(true)
            .width(360.0)
            .on_close(move |s: &mut State| s.dismiss_toast(id));
        let toast = if toast.error {
            base.role("alert").lead(icon(&icons::ERROR, 16.0).color(t.icon_critical))
        } else {
            base.icon(&kit, &icons::INFO)
        };
        region = region.toast(toast.build(&kit));
    }
    if let Some(downloads) = downloads {
        region = region.toast(downloads);
    }
    // They work over the media viewer and dialogs too.
    Some(region.build(&kit).modal_exempt(true))
}

/// Runs before each frame: follows what plays, records and downloads, and hands the focus back
/// after a click.
pub fn poll(s: &mut State, _clock: f64, tx: &mut Tx) -> bool {
    // All always run.
    player::poll(s, tx) | voice::poll(s, tx) | downloads::poll(s, tx) | desktop::poll(s, tx)
}

/// Window-wide shortcuts, as in Element: ⌘/Ctrl+K opens the quick switcher, ⌘/Ctrl+F searches
/// the open room, ⌘/Ctrl with + and - zooms, Escape backs out of replies, edits and menus, and the
/// arrows scroll the messages.
pub fn on_key(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    // + is a shifted = on many keyboards.
    let larger = key.is_command('+') || key.is_command('=');
    if larger || key.is_command('-') {
        s.desktop.zoom(larger, tx);
        return true;
    }
    if key.is_command('k') {
        switcher::toggle(s);
        return true;
    }
    if lightbox::on_key(s, key, tx) {
        return true;
    }
    if key.is_command('f') && !key.mods.shift {
        return search::shortcut(s, tx);
    }
    match &key.key {
        Key::Escape => {
            let Some(session) = s.session_mut() else { return false };
            if session.account_menu || session.room_menu.is_some() {
                session.account_menu = false;
                session.room_menu = None;
                return true;
            }
            if let Some(view) = &mut session.settings {
                if std::mem::take(&mut view.language_open) {
                    return true;
                }
                if view.form.take().is_none() {
                    session.settings = None;
                }
                return true;
            }
            composer::escape(s)
        }
        _ => navigate::on_key(s, key, tx),
    }
}

#[cfg(test)]
fn settle(rt: &mut rune::Runtime<State>) {
    for _ in 0..600 {
        if !rt.frame(1.0 / 60.0) {
            return;
        }
    }
    panic!("the view never came to rest");
}
