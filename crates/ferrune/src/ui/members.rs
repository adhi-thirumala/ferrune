//! The room's people: a searchable, virtualized member list with power level badges, and the
//! user info panel with verification, direct chat, ignore and moderation.

use std::borrow::Cow;

use ferrune_core::{Command, Moderation, Role, RoomMember, vm::RoomDetails};
use ferrune_l10n::{tr, trn};
use rune::{Cursor, El, ScrollSpec, Tx, col, el, icon, row, text};

use crate::{
    app::{RoomView, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        create_room,
        room_info::{Panel, RightPanel, panel_header, show},
        room_settings,
        widgets::{Kind, avatar, button, field},
    },
};

const MEMBER_ROW_H: f32 = 56.0;

/// Recomputes which members match the search field.
pub fn refilter(right: &mut RightPanel) {
    let needle = right.member_search.text.trim().to_lowercase();
    right.matches = right.members.as_deref().map_or_else(Vec::new, |members| {
        members
            .iter()
            .enumerate()
            .filter(|(_, m)| needle.is_empty() || m.name.to_lowercase().contains(&needle) || m.user_id.contains(&needle))
            .map(|(i, _)| i as u32)
            .collect()
    });
    right.members_version += 1;
}

fn member_at(s: &State, i: usize) -> Option<&RoomMember> {
    let right = &s.session()?.room.as_ref()?.right;
    right.members.as_deref()?.get(*right.matches.get(i)? as usize)
}

fn role_label(role: Role) -> Option<&'static str> {
    match role {
        Role::Owner => Some(tr!("Owner")),
        Role::Admin => Some(tr!("Admin")),
        Role::Moderator => Some(tr!("Moderator")),
        Role::User => None,
    }
}

fn role_badge(t: &Theme, role: Role) -> Option<El> {
    let label = role_label(role)?;
    Some(text(label).font(font::BODY_XS).color(t.text_secondary).px(6.0).py(1.0).radius(4.0).fill(t.bg_subtle_secondary))
}

pub fn list_panel(t: &Theme, room: &RoomView, details: &RoomDetails) -> El {
    let right = &room.right;
    let search = field(t, "member-search", &right.member_search, tr!("Search people"), font::BODY_MD)
        .on_edit_opt(|s: &mut State| s.room_mut().map(|r| &mut r.right.member_search))
        .on_input_change(|s: &mut State, _: &mut Tx| {
            if let Some(room) = s.room_mut() {
                refilter(&mut room.right);
            }
        });
    let mut top = col().px(16.0).py(12.0).gap(12.0).child(search);
    if details.perms.invite {
        top = top.child(
            button(t, "members-invite", tr!("Invite"), Kind::Secondary, false).w_full().on_press(create_room::open_invite),
        );
    }
    let body = match &right.members {
        None => col().grow(1.0).center().child(text(tr!("Loading people…")).font(font::BODY_MD).color(t.text_secondary)),
        Some(_) if right.matches.is_empty() => {
            col().grow(1.0).center().child(text(tr!("No people match your search")).font(font::BODY_MD).color(t.text_secondary))
        }
        Some(_) => {
            let rows = col()
                .key("member-rows")
                .w_full()
                .growth(rune::GrowthSpec::default())
                .virtual_rows(
                    right.matches.len(),
                    MEMBER_ROW_H,
                    |s: &State, i| match member_at(s, i) {
                        Some(member) => Cow::Owned(format!("member-{}", member.user_id)),
                        None => Cow::Borrowed("member-missing"),
                    },
                    |s: &State, i| {
                        let t = Theme::get(s.dark.get());
                        match member_at(s, i) {
                            Some(member) => member_row(s, t, member),
                            None => el().h(MEMBER_ROW_H),
                        }
                    },
                )
                .virtual_rows_version((right.members_version, t.dark));
            col().key("member-list").role("list").label(tr!("People")).w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(rows)
        }
    };
    let title = trn!("People ({n})", "People ({n})", details.joined_members);
    col().w_full().h_full().child(panel_header(t, &title, Some(Panel::Info))).child(top).child(body)
}

fn member_row(s: &State, t: &Theme, member: &RoomMember) -> El {
    let mut name = row().gap(6.0).center_y().child(text(member.name.as_ref()).font(font::BODY_MD_MEDIUM).color(t.text_primary).shrink().truncate());
    if let Some(badge) = role_badge(t, member.role) {
        name = name.child(badge);
    }
    let subtitle = if member.invited { Cow::Borrowed(tr!("Invited")) } else { Cow::Borrowed(&*member.user_id) };
    let user = member.user_id.clone();
    row()
        .key(format!("member-row-{}", member.user_id))
        .role("listitem")
        .label(member.name.as_ref())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(MEMBER_ROW_H - 4.0)
        .mx(8.0)
        .my(2.0)
        .px(8.0)
        .gap(12.0)
        .center_y()
        .radius(12.0)
        .opacity(if member.invited { 0.7 } else { 1.0 })
        .hover_fill(t.bg_tertiary_hovered)
        .child(avatar(s, t, &member.user_id, &member.name, member.avatar.as_ref(), 32.0))
        .child(col().grow(1.0).shrink().child(name).child(text(subtitle).font(font::BODY_SM).color(t.text_secondary).truncate()))
        .on_press(move |s: &mut State| show(s, Panel::User(user.clone())))
}

fn action(t: &Theme, key: &str, glyph: &'static rune::Icon, label: &str, critical: bool) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(44.0)
        .px(16.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .hover_fill(if critical { t.bg_critical_subtle } else { t.bg_tertiary_hovered })
        .child(icon(glyph, 20.0).color(if critical { t.icon_critical } else { t.icon_secondary }))
        .child(text(label).font(font::BODY_MD_MEDIUM).color(if critical { t.text_critical } else { t.text_primary }))
}

pub fn user_panel(s: &State, t: &Theme, session: &Session, room: &RoomView, details: &RoomDetails) -> El {
    let header = panel_header(t, "", Some(Panel::Members));
    let Some(user) = &room.right.user else {
        return col()
            .w_full()
            .h_full()
            .child(header)
            .child(col().grow(1.0).center().child(text(tr!("Loading…")).font(font::BODY_MD).color(t.text_secondary)));
    };
    let mut name = row().gap(6.0).center().child(text(user.name.as_ref()).font(font::HEADING_MD).color(t.text_primary).wrap());
    if user.verified == Some(true) {
        name = name.child(icon(&icons::VERIFIED, 20.0).color(t.icon_success).help(tr!("Verified")));
    }
    let mut summary = col()
        .px(24.0)
        .py(24.0)
        .gap(8.0)
        .center_y()
        .child(avatar(s, t, &user.user_id, &user.name, user.avatar.as_ref(), 88.0))
        .child(name)
        .child(text(user.user_id.as_ref()).font(font::BODY_SM).color(t.text_secondary).align(rune::Align::Center).wrap());
    if let Some(badge) = role_badge(t, user.role) {
        summary = summary.child(badge);
    }
    if user.banned {
        summary = summary.child(text(tr!("Banned")).font(font::BODY_SM_SEMI).color(t.text_critical));
    }

    let mut actions = col().px(8.0).gap(2.0);
    if user.member {
        actions = actions.child(room_settings::roles::user_panel_line(t, session, user));
    }
    if !user.is_self {
        if user.verified == Some(false) {
            let id = user.user_id.clone();
            actions = actions.child(action(t, "user-verify", &icons::VERIFIED, tr!("Verify user"), false).on_press(move |s: &mut State| s.send(Command::VerifyUser(id.clone()))));
        }
        let id = user.user_id.clone();
        actions = actions.child(action(t, "user-dm", &icons::CHAT_NEW, tr!("Send message"), false).on_press(move |s: &mut State| s.send(Command::StartDm(id.clone()))));
        if !user.member && !user.banned && details.perms.invite {
            let (room, id) = (details.id.clone(), user.user_id.clone());
            actions = actions.child(
                action(t, "user-invite", &icons::USER_ADD, tr!("Invite"), false)
                    .on_press(move |s: &mut State| s.send(Command::Invite { room: room.clone(), user: id.clone() })),
            );
        }
        let (id, ignored) = (user.user_id.clone(), user.ignored);
        actions = actions.child(
            action(t, "user-ignore", &icons::BLOCK, if ignored { tr!("Unignore") } else { tr!("Ignore") }, !ignored)
                .on_press(move |s: &mut State| s.send(Command::IgnoreUser { user: id.clone(), ignore: !ignored })),
        );
        if user.member && user.can_kick {
            actions = actions.child(moderate(t, user, Moderation::Kick));
        }
        if user.can_ban {
            actions = actions.child(moderate(t, user, if user.banned { Moderation::Unban } else { Moderation::Ban }));
        }
    }
    col()
        .w_full()
        .h_full()
        .child(header)
        .child(col().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).pb(16.0).child(summary).child(actions))
}

fn moderate(t: &Theme, user: &ferrune_core::UserInfo, kind: Moderation) -> El {
    let (key, glyph, label) = match kind {
        Moderation::Kick => ("user-kick", &icons::LEAVE, tr!("Remove from room")),
        Moderation::Ban => ("user-ban", &icons::BLOCK, tr!("Ban from room")),
        Moderation::Unban => ("user-unban", &icons::BLOCK, tr!("Unban")),
    };
    let (id, name) = (user.user_id.clone(), user.name.clone());
    action(t, key, glyph, label, kind != Moderation::Unban)
        .on_press(move |s: &mut State| create_room::open_moderate(s, id.clone(), name.clone(), kind))
}
