//! Asking to join rooms, previewing rooms the user isn't in, and the banner answering those
//! who ask.

use std::sync::Arc;

use ferrune_core::{Command, JoinRequest, JoinRule, KnockRequest, KnockUpdate, RoomPreview};
use ferrune_l10n::{Msg, msg, tr, trn};
use rune::{El, ScrollSpec, TextEdit, Tx, col, icon, row, text};
use rune_kit::Dialog;

use crate::{
    app::{RoomView, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        time,
        widgets::{Kind, avatar, button, button_disabled, field, icon_button},
    },
};

#[derive(Default)]
pub struct KnockState {
    /// An unjoined room opened by link or address, shown in the main pane.
    pub preview: Option<RoomPreview>,
    /// The open room's pending join requests.
    pub requests: Box<[JoinRequest]>,
    /// The room `requests` belongs to.
    pub room: Option<Arc<str>>,
    /// The join requests dialog is open.
    pub list_open: bool,
    /// The optional-message dialog for asking to join a room.
    pub prompt: Option<KnockPrompt>,
}

#[derive(Default)]
pub struct KnockPrompt {
    pub address: Arc<str>,
    pub name: Arc<str>,
    pub via: Box<[Arc<str>]>,
    pub message: TextEdit,
    pub busy: bool,
}

pub fn apply(s: &mut State, update: KnockUpdate, _tx: &mut Tx) {
    let mut close_room = false;
    let mut notice = None;
    let mut previewed = false;
    if let Some(session) = s.session_mut() {
        let state = &mut session.features.knocks;
        match update {
            KnockUpdate::Preview(preview) => {
                state.preview = Some(preview);
                state.list_open = false;
                state.prompt = None;
                previewed = true;
                if session.room.take().is_some() {
                    session.selected = None;
                    close_room = true;
                }
            }
            KnockUpdate::Requests { room, requests } => {
                if state.room.as_deref() != Some(&*room) {
                    state.room = Some(room);
                    state.list_open = false;
                }
                state.requests = requests;
            }
            KnockUpdate::Knocked { room } => {
                state.prompt = None;
                if let Some(preview) = &mut state.preview
                    && preview.id == room
                {
                    preview.knocked = true;
                    preview.can_join = false;
                    preview.can_knock = false;
                }
            }
            KnockUpdate::Answered { room, name, accepted } => {
                notice = Some(if accepted {
                    tr!("Your request to join {name} was accepted. Open the invite to join.", name)
                } else {
                    tr!("Your request to join {name} was declined.", name)
                });
                if let Some(preview) = &mut state.preview
                    && preview.id == room
                {
                    preview.knocked = false;
                    if accepted {
                        preview.invited = true;
                    } else {
                        preview.can_knock = preview.join_rule.is_knock();
                        preview.can_join = preview.join_rule.can_join();
                    }
                }
            }
        }
    }
    if close_room {
        s.send(Command::CloseRoom);
    }
    if previewed {
        // A join attempt that turned into a preview leaves the explore dialog ready again.
        crate::ui::create_room::failed(s);
    }
    if let Some(notice) = notice {
        s.toast(notice, false);
    }
}

/// The engine reported an error; let an open knock prompt be retried.
pub fn failed(s: &mut State) {
    if let Some(prompt) = s.session_mut().and_then(|session| session.features.knocks.prompt.as_mut()) {
        prompt.busy = false;
    }
}

/// A room opened or navigated to: the preview and its dialogs are done.
pub fn navigated(s: &mut State) {
    if let Some(session) = s.session_mut() {
        let state = &mut session.features.knocks;
        state.preview = None;
        state.list_open = false;
        state.prompt = None;
    }
}

/// Opens the optional-message dialog for asking to join `address`.
pub fn ask(s: &mut State, address: Arc<str>, name: Arc<str>, via: Box<[Arc<str>]>) {
    if let Some(session) = s.session_mut() {
        session.features.knocks.prompt =
            Some(KnockPrompt { address, name, via, message: TextEdit::default(), busy: false });
    }
}

/// How a join rule is labelled in previews and directory results.
pub fn join_rule_label(rule: JoinRule) -> Msg {
    match rule {
        JoinRule::Public => msg!("Public"),
        JoinRule::Invite => msg!("Invite only"),
        JoinRule::Knock | JoinRule::KnockRestricted => msg!("Ask to join"),
        JoinRule::Restricted => msg!("Restricted"),
        JoinRule::Other => msg!("Restricted access"),
    }
}

fn dismiss_preview(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.features.knocks.preview = None;
    }
}

fn open_room_now(s: &mut State, id: Arc<str>) {
    if let Some(session) = s.session_mut() {
        session.features.knocks.preview = None;
        session.selected = Some(id.clone());
        session.room = Some(RoomView::new(id.clone(), false));
    }
    s.send(Command::OpenRoom(id));
}

/// The preview of an unjoined room, shown in the main pane.
pub fn preview(s: &State, session: &Session, t: &Theme) -> Option<El> {
    let preview = session.features.knocks.preview.as_ref()?;
    let details = trn!(
        "{n} member · {rule}",
        "{n} members · {rule}",
        preview.members,
        rule = join_rule_label(preview.join_rule).tr()
    );
    let mut body = col()
        .gap(12.0)
        .center()
        .child(avatar(s, t, &preview.id, &preview.name, preview.avatar.as_ref(), 72.0))
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(text(preview.name.as_ref()).font(font::HEADING_MD).color(t.text_primary).wrap())
                .children(preview.is_space.then(|| icon(&icons::SPACE, 18.0).color(t.icon_tertiary))),
        )
        .children(preview.alias.as_ref().map(|alias| text(alias.as_ref()).font(font::BODY_SM).color(t.text_secondary)))
        .child(text(details).font(font::BODY_SM).color(t.text_secondary));
    if let Some(topic) = &preview.topic {
        body = body.child(text(topic.as_ref()).font(font::BODY_MD).color(t.text_secondary).wrap().align(rune::Align::Center));
    }
    body = if preview.knocked {
        let id = preview.id.clone();
        body.child(text(tr!("Request to join sent")).font(font::HEADING_SM).color(t.text_primary))
            .child(
                text(tr!("An admin will need to approve your request before you can join."))
                    .font(font::BODY_MD)
                    .color(t.text_secondary)
                    .wrap()
                    .align(rune::Align::Center),
            )
            .child(button(t, "knocks-preview-cancel", tr!("Cancel request"), Kind::Secondary, true).on_press(move |s: &mut State| {
                s.send(Command::Knock(KnockRequest::Cancel { room: id.clone() }));
                dismiss_preview(s);
            }))
    } else if preview.invited {
        let id = preview.id.clone();
        body.child(
            text(tr!("You've been invited to this room."))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap()
                .align(rune::Align::Center),
        )
        .child(
            button(t, "knocks-preview-invite", tr!("View invitation"), Kind::Primary, true)
                .on_press(move |s: &mut State, _: &mut Tx| open_room_now(s, id.clone())),
        )
    } else if preview.banned {
        body.child(
            text(tr!("You've been banned from this room."))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap()
                .align(rune::Align::Center),
        )
    } else if preview.can_knock {
        let (address, name, via) = (preview.address.clone(), preview.name.clone(), preview.via.clone());
        body.child(
            text(tr!("This room requires approval to join."))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap()
                .align(rune::Align::Center),
        )
        .child(
            button(t, "knocks-preview-ask", tr!("Ask to join"), Kind::Primary, true)
                .on_press(move |s: &mut State| ask(s, address.clone(), name.clone(), via.clone())),
        )
    } else if preview.can_join {
        let (address, via) = (preview.address.clone(), preview.via.clone());
        body.child(button(t, "knocks-preview-join", tr!("Join"), Kind::Primary, true).on_press(move |s: &mut State| {
            s.send(Command::JoinByAddress { address: address.to_string(), via: via.clone() });
        }))
    } else {
        body.child(
            text(tr!("You can't join this room without an invite."))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap()
                .align(rune::Align::Center),
        )
    };
    Some(
        col()
            .key("room-preview")
            .grow(1.0)
            .shrink()
            .h_full()
            .fill(t.bg_canvas)
            .child(
                row()
                    .key("room-preview-header")
                    .h(56.0)
                    .px(16.0)
                    .justify_end()
                    .center_y()
                    .child(icon_button(t, "knocks-preview-close", &icons::CLOSE, tr!("Close preview"), 32.0).on_press(|s: &mut State| dismiss_preview(s))),
            )
            .child(col().grow(1.0).center().padding(32.0).child(col().w_full().max_w(520.0).gap(12.0).center().child(body))),
    )
}

/// The banner above the timeline listing people asking to join.
pub fn banner(_s: &State, session: &Session, t: &Theme, view: &RoomView) -> Option<El> {
    let state = &session.features.knocks;
    if state.room.as_deref() != Some(&*view.id) || state.requests.is_empty() {
        return None;
    }
    if view.details.as_ref().is_some_and(|details| !details.perms.invite) {
        return None;
    }
    let requests = &state.requests;
    let first = requests.iter().find(|request| !request.seen).unwrap_or(&requests[0]);
    let title = if requests.len() == 1 {
        tr!("{name} wants to join", name = first.name.as_ref())
    } else {
        trn!("{n} people want to join", "{n} people want to join", requests.len())
    };
    let (room, approve_user, deny_user) = (view.id.clone(), first.user_id.clone(), first.user_id.clone());
    let mut content = col()
        .grow(1.0)
        .shrink()
        .gap(2.0)
        .child(text(title).font(font::BODY_MD_SEMI).color(t.text_primary).truncate());
    if let Some(reason) = &first.reason {
        content = content.child(text(format!("“{reason}”")).font(font::BODY_SM).color(t.text_secondary).truncate());
    }
    let mut actions = row().gap(8.0).center_y().child(
        button(t, "knocks-approve", tr!("Approve"), Kind::Primary, false).on_press(move |s: &mut State| {
            s.send(Command::Knock(KnockRequest::Approve { room: room.clone(), user: approve_user.clone() }));
        }),
    );
    let room = view.id.clone();
    actions = actions.child(
        button(t, "knocks-deny", tr!("Deny"), Kind::Secondary, false).on_press(move |s: &mut State| {
            s.send(Command::Knock(KnockRequest::Deny { room: room.clone(), user: deny_user.clone(), ban: false }));
        }),
    );
    actions = actions.child(
        button(t, "knocks-view-all", tr!("View all"), Kind::Tertiary, false).on_press(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.features.knocks.list_open = true;
            }
        }),
    );
    Some(
        row()
            .key("knocks-banner")
            .px(16.0)
            .py(10.0)
            .gap(12.0)
            .center_y()
            .fill(t.bg_canvas)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
            .child(el_icon(t))
            .child(content)
            .child(actions),
    )
}

fn el_icon(t: &Theme) -> El {
    icon(&icons::ASK_TO_JOIN, 20.0).color(t.icon_secondary)
}

/// The feature's dialogs and menus, above the window.
pub fn layer(s: &State, session: &Session, t: &Theme, layer: &mut Vec<El>) {
    let state = &session.features.knocks;
    if let Some(prompt) = &state.prompt {
        prompt_dialog(t, prompt, layer);
    }
    if state.list_open
        && let Some(room) = &session.room
        && state.room.as_deref() == Some(&*room.id)
    {
        requests_dialog(s, session, t, room, layer);
    }
}

fn prompt_dialog(t: &Theme, prompt: &KnockPrompt, layer: &mut Vec<El>) {
    let send = if prompt.busy {
        button_disabled(t, "knock-send", tr!("Sending…"), true)
    } else {
        button(t, "knock-send", tr!("Send request"), Kind::Primary, true).on_press(send_knock)
    };
    let body = col()
        .gap(12.0)
        .child(
            text(tr!("Send a request to join this room. An admin will need to approve it."))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(
            field(t, "knock-message", &prompt.message, tr!("Message (optional)"), font::BODY_MD)
                .autofocus()
                .on_edit_opt(|s: &mut State| s.session_mut()?.features.knocks.prompt.as_mut().map(|prompt| &mut prompt.message)),
        )
        .child(
            row()
                .gap(12.0)
                .justify_end()
                .pt(8.0)
                .child(button(t, "knock-cancel", tr!("Cancel"), Kind::Secondary, true).on_press(|s: &mut State| {
                    if let Some(session) = s.session_mut() {
                        session.features.knocks.prompt = None;
                    }
                }))
                .child(send),
        );
    Dialog::new("knock-prompt", tr!("Ask to join {name}", name = prompt.name.as_ref()))
        .open(true)
        .body_padded(true)
        .width(480.0)
        .fit()
        .on_close(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.features.knocks.prompt = None;
            }
        })
        .child(body)
        .build(&t.kit(), layer);
}

fn send_knock(s: &mut State) {
    let Some(session) = s.session_mut() else { return };
    let Some(prompt) = session.features.knocks.prompt.as_mut() else { return };
    if prompt.busy {
        return;
    }
    prompt.busy = true;
    let room = prompt.address.to_string();
    let reason = Some(prompt.message.text.trim().to_owned()).filter(|reason| !reason.is_empty());
    let via = prompt.via.clone();
    s.send(Command::Knock(KnockRequest::Knock { room, reason, via }));
}

fn requests_dialog(s: &State, session: &Session, t: &Theme, room: &RoomView, layer: &mut Vec<El>) {
    let requests = &session.features.knocks.requests;
    let perms = room.details.as_ref().map(|details| details.perms).unwrap_or_default();
    let mut list =
        col().key("knock-requests-list").role("list").label(tr!("Join requests")).gap(4.0).grow(1.0).min_h(0.0).scroll(ScrollSpec::default());
    if requests.is_empty() {
        list = list.child(
            text(tr!("No one is waiting to join.")).font(font::BODY_MD).color(t.text_secondary).py(16.0).align(rune::Align::Center),
        );
    }
    list = list.children(requests.iter().map(|request| request_row(s, t, room, request, perms)));
    Dialog::new("knock-requests", tr!("Join requests"))
        .open(true)
        .body_padded(true)
        .width(640.0)
        .fit()
        .on_close(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.features.knocks.list_open = false;
            }
        })
        .child(col().gap(8.0).h(420.0).child(list))
        .build(&t.kit(), layer);
}

fn request_row(
    s: &State,
    t: &Theme,
    room: &RoomView,
    request: &JoinRequest,
    perms: ferrune_core::vm::Permissions,
) -> El {
    let room_id = room.id.clone();
    let mut actions = row().flex_wrap().gap(8.0);
    if perms.invite {
        let (id, user) = (room_id.clone(), request.user_id.clone());
        actions = actions.child(
            button(t, &format!("knock-approve-{}", request.user_id), tr!("Approve"), Kind::Primary, false).on_press(move |s: &mut State| {
                s.send(Command::Knock(KnockRequest::Approve { room: id.clone(), user: user.clone() }));
            }),
        );
    }
    if perms.kick {
        let (id, user) = (room_id.clone(), request.user_id.clone());
        actions = actions.child(
            button(t, &format!("knock-deny-{}", request.user_id), tr!("Deny"), Kind::Secondary, false).on_press(move |s: &mut State| {
                s.send(Command::Knock(KnockRequest::Deny { room: id.clone(), user: user.clone(), ban: false }));
            }),
        );
    }
    if perms.ban {
        let (id, user) = (room_id.clone(), request.user_id.clone());
        actions = actions.child(
            button(t, &format!("knock-ban-{}", request.user_id), tr!("Deny and ban"), Kind::Destructive, false).on_press(move |s: &mut State| {
                s.send(Command::Knock(KnockRequest::Deny { room: id.clone(), user: user.clone(), ban: true }));
            }),
        );
    }
    if !request.seen {
        let (id, user) = (room_id.clone(), request.user_id.clone());
        actions = actions.child(
            button(t, &format!("knock-seen-{}", request.user_id), tr!("Mark as seen"), Kind::Tertiary, false).on_press(move |s: &mut State| {
                s.send(Command::Knock(KnockRequest::MarkSeen { room: id.clone(), user: user.clone() }));
            }),
        );
    }
    let mut meta = row()
        .gap(8.0)
        .center_y()
        .child(text(request.name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).truncate())
        .child(text(request.user_id.as_ref()).font(font::BODY_SM).color(t.text_secondary).truncate());
    if let Some(ts) = request.ts {
        meta = meta.child(text(time::list(ts)).font(font::BODY_XS).color(t.text_secondary));
    }
    let mut details = col().grow(1.0).shrink().gap(4.0).child(meta);
    if let Some(reason) = &request.reason {
        details = details.child(text(reason.as_ref()).font(font::BODY_SM).color(t.text_secondary).wrap());
    }
    details = details.child(actions);
    row()
        .key(format!("knock-request-{}", request.user_id))
        .role("listitem")
        .label(request.name.as_ref())
        .gap(12.0)
        .py(8.0)
        .center_y()
        .child(avatar(s, t, &request.user_id, &request.name, request.avatar.as_ref(), 40.0))
        .child(details)
}
