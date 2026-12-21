//! Notifications: the account's push rules, which every client of the account follows, and
//! this computer's desktop notification preferences.

use std::sync::Arc;

use ferrune_core::{PushChange, SettingsOp, SettingsRequest};
use rune::{Cursor, El, Tx, col, icon, row, text};

use super::{SettingsData, SettingsView, description, request, section, toggle, view_mut};
use crate::{
    app::State,
    icons,
    theme::{Theme, font},
    ui::widgets::{Kind, button, button_disabled, field},
};

pub(super) fn view(s: &State, data: &SettingsData, view: &SettingsView, t: &Theme) -> El {
    let prefs = &s.desktop.prefs;
    let device = section(t, "This device")
        .child(toggle(t, "settings-desktop-notifications", "Desktop notifications", Some("Show a system notification for new messages while Ferrune isn't in front."), prefs.notifications, true, |s, on, tx| {
            s.desktop.update(|p| p.notifications = on, tx)
        }))
        .child(toggle(t, "settings-notification-previews", "Show message previews", Some("Include what the message says in the notification."), prefs.previews, prefs.notifications, |s, on, tx| {
            s.desktop.update(|p| p.previews = on, tx)
        }))
        .child(toggle(t, "settings-notification-sound", "Play a sound", None, prefs.sound, prefs.notifications, |s, on, tx| {
            s.desktop.update(|p| p.sound = on, tx)
        }));

    let Some(push) = &data.push else {
        return col().child(device).child(section(t, "Account").child(description(t, "Loading notification settings…")));
    };
    let on = push.enabled && view.busy != Some(SettingsOp::Push);
    let account = section(t, "Account").child(toggle(
        t,
        "settings-push-enabled",
        "Enable notifications for this account",
        Some("Turn off to stop notifications on all your devices and sessions."),
        push.enabled,
        view.busy != Some(SettingsOp::Push),
        |s, on, _| set(s, PushChange::Enabled(on)),
    ));
    let defaults = section(t, "Default for every room")
        .child(description(t, "Rooms you haven't set yourself notify you like this. Otherwise you're notified only of mentions and keywords."))
        .child(toggle(t, "settings-push-group", "All messages in group chats", None, push.group_all, on, |s, all, _| set(s, PushChange::GroupAll(all))))
        .child(toggle(t, "settings-push-direct", "All messages in direct chats", None, push.direct_all, on, |s, all, _| set(s, PushChange::DirectAll(all))));
    let mentions = section(t, "Mentions and keywords")
        .child(toggle(t, "settings-push-user-mentions", "Mentions of you", Some("When someone mentions you by name or user ID."), push.user_mentions, on, |s, v, _| {
            set(s, PushChange::UserMentions(v))
        }))
        .child(toggle(t, "settings-push-room-mentions", "@room", Some("When someone notifies the whole room."), push.room_mentions, on, |s, v, _| {
            set(s, PushChange::RoomMentions(v))
        }))
        .child(keywords(t, &push.keywords, view, on));
    let other = section(t, "Other")
        .child(toggle(t, "settings-push-invites", "Invitations", Some("When you're invited to a room."), push.invites, on, |s, v, _| set(s, PushChange::Invites(v))))
        .child(toggle(t, "settings-push-calls", "Calls", Some("When someone starts a call in a room you're in."), push.calls, on, |s, v, _| set(s, PushChange::Calls(v))));
    col().child(device).child(account).child(defaults).child(mentions).child(other)
}

fn set(s: &mut State, change: PushChange) {
    request(s, SettingsOp::Push, SettingsRequest::SetPush(change));
}

fn keywords(t: &Theme, keywords: &[Arc<str>], view: &SettingsView, enabled: bool) -> El {
    let chips = row().gap(8.0).flex_wrap().children(keywords.iter().map(|keyword| {
        let remove = keyword.clone();
        let chip = row()
            .key(format!("settings-keyword-{keyword}"))
            .h(32.0)
            .pl(12.0)
            .pr(8.0)
            .gap(4.0)
            .center_y()
            .radius(16.0)
            .fill(t.bg_subtle_secondary)
            .child(text(keyword.as_ref()).font(font::BODY_MD).color(t.text_primary))
            .child(
                icon(&icons::CLOSE, 16.0)
                    .color(t.icon_secondary)
                    .role("button")
                    .label(format!("Remove {keyword}"))
                    .cursor(Cursor::Pointer),
            );
        if enabled {
            chip.on_press(move |s: &mut State| request(s, SettingsOp::Push, SettingsRequest::RemoveKeyword(remove.clone())))
        } else {
            chip
        }
    }));
    let ready = enabled && !view.keyword.text.trim().is_empty();
    let add = if ready {
        button(t, "settings-keyword-add", "Add", Kind::Secondary, false).on_press(add_keyword)
    } else {
        button_disabled(t, "settings-keyword-add", "Add", false)
    };
    col()
        .gap(8.0)
        .py(8.0)
        .child(text("Keywords").font(font::BODY_MD_MEDIUM).color(if enabled { t.text_primary } else { t.text_disabled }))
        .child(text("Messages containing these words notify you.").font(font::BODY_SM).color(t.text_secondary))
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    field(t, "settings-keyword", &view.keyword, "Add a keyword", font::BODY_MD)
                        .grow(1.0)
                        .shrink()
                        .on_edit_opt(|s: &mut State| view_mut(s).map(|v| &mut v.keyword))
                        .on_submit(add_keyword),
                )
                .child(add),
        )
        .child(chips)
}

fn add_keyword(s: &mut State, _: &mut Tx) {
    let Some(view) = view_mut(s) else { return };
    let keyword = view.keyword.text.trim().to_owned();
    if keyword.is_empty() || view.busy.is_some() {
        return;
    }
    view.keyword.replace_text("");
    request(s, SettingsOp::Push, SettingsRequest::AddKeyword(keyword));
}
