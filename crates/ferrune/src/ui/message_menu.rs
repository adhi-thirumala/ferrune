//! The "More" menu of a message: forward, copy link, view source, report.

use std::{collections::HashMap, sync::Arc};

use ferrune_core::{
    ActionRequest, ActionUpdate, Command,
    vm::{Content, EventRow, ItemKey, RoomDetails, RoomSummary, SendState},
};
use ferrune_l10n::tr;
use rune::{Color, Cursor, El, PointerPress, ScrollSpec, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{Dialog, Menu, MenuItem, Placement};

use crate::{
    app::{RoomView, Session, State, event},
    icons,
    theme::{Theme, font},
    ui::widgets::{Kind, avatar, button as push_button, button_disabled as push_button_disabled, field},
};

#[derive(Default)]
pub struct MenuState {
    /// The message menu currently open.
    menu: Option<MenuOpen>,
    /// The forward dialog.
    pub(crate) forward: Option<Forward>,
    /// The view source dialog.
    pub(crate) source: Option<SourceView>,
    /// The report content dialog.
    pub(crate) report: Option<Report>,
    /// The report room dialog, opened from the room info panel.
    pub(crate) report_room: Option<RoomReport>,
    /// The remove-with-reason dialog.
    pub(crate) remove: Option<Remove>,
}

pub(crate) struct MenuOpen {
    pub view: Arc<str>,
    pub row: Arc<str>,
    /// Where a right-click opened the menu; `None` anchors it to the action bar's button.
    pub at: Option<PointerPress>,
}

pub(crate) struct Forward {
    /// The view (room or thread) the message belongs to, for engine requests.
    pub view: Arc<str>,
    pub event_id: Arc<str>,
    pub sender_name: Arc<str>,
    pub preview: Arc<str>,
    pub query: TextEdit,
    pub rooms: Box<[Arc<RoomSummary>]>,
    pub status: HashMap<Arc<str>, ForwardStatus>,
    pub loaded: bool,
}

pub(crate) enum ForwardStatus {
    Sending,
    Sent,
    Failed(Arc<str>),
}

pub(crate) struct SourceView {
    pub event_id: Arc<str>,
    pub room_id: Option<Arc<str>>,
    pub loading: bool,
    pub error: Option<String>,
    pub original: Option<Arc<str>>,
    pub decrypted: Option<Arc<str>>,
    pub tab: SourceTab,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceTab {
    Original,
    Decrypted,
}

pub(crate) struct Report {
    pub view: Arc<str>,
    pub event_id: Arc<str>,
    pub sender: Arc<str>,
    pub reason: TextEdit,
    pub ignore: bool,
    pub busy: bool,
    pub error: Option<String>,
}

pub(crate) struct RoomReport {
    pub room: Arc<str>,
    pub reason: TextEdit,
    pub busy: bool,
    pub error: Option<String>,
}

pub(crate) struct Remove {
    pub view: Arc<str>,
    pub item: ItemKey,
    pub reason: TextEdit,
}

fn forward_mut(s: &mut State) -> Option<&mut Forward> {
    s.session_mut()?.features.message_menu.forward.as_mut()
}

fn source_mut(s: &mut State) -> Option<&mut SourceView> {
    s.session_mut()?.features.message_menu.source.as_mut()
}

fn report_mut(s: &mut State) -> Option<&mut Report> {
    s.session_mut()?.features.message_menu.report.as_mut()
}

fn report_room_mut(s: &mut State) -> Option<&mut RoomReport> {
    s.session_mut()?.features.message_menu.report_room.as_mut()
}

fn remove_mut(s: &mut State) -> Option<&mut Remove> {
    s.session_mut()?.features.message_menu.remove.as_mut()
}

fn view<'a>(s: &'a State, view_id: &str) -> Option<&'a RoomView> {
    let room = s.session()?.room.as_ref()?;
    if *room.id == *view_id {
        Some(room)
    } else {
        room.right.thread.as_deref().filter(|thread| *thread.id == *view_id)
    }
}

fn find_event<'a>(s: &'a State, view_id: &str, row_id: &str) -> Option<&'a EventRow> {
    view(s, view_id)?.items.iter().find_map(|row| event(row).filter(|event| *event.id == *row_id))
}

/// Whether the message has anything the menu can offer.
fn menu_available(event: &EventRow, can_redact_others: bool) -> bool {
    if !event.is_message() || matches!(event.content, Content::Redacted) {
        return false;
    }
    event.event_id.is_some()
        || event.own
        || can_redact_others
        || matches!(event.send, SendState::Sending | SendState::Failed { .. })
}

fn can_forward(event: &EventRow) -> bool {
    event.event_id.is_some()
        && matches!(
            event.content,
            Content::Text { .. }
                | Content::Image(_)
                | Content::Video(_)
                | Content::Audio(_)
                | Content::File(_)
                | Content::Sticker(_)
                | Content::Location { .. }
                | Content::Poll { .. }
        )
}

pub fn apply(s: &mut State, update: ActionUpdate, tx: &mut Tx) {
    match update {
        ActionUpdate::Rooms { query, rooms } => {
            if let Some(forward) = forward_mut(s).filter(|forward| forward.query.text.trim() == query) {
                forward.rooms = rooms;
                forward.loaded = true;
            }
        }
        ActionUpdate::Permalink { result, .. } => match result {
            Ok(link) => {
                tx.copy(link.to_string());
                s.toast(tr!("Link copied"), false);
            }
            Err(err) => s.toast(tr!("Couldn't copy the link: {err}", err), true),
        },
        ActionUpdate::Source { event_id, room_id, result } => {
            if let Some(source) = source_mut(s).filter(|source| source.event_id == event_id) {
                source.loading = false;
                source.room_id = Some(room_id);
                match result {
                    Ok(source_json) => {
                        source.original = Some(source_json.original);
                        source.decrypted = source_json.decrypted;
                        source.error = source_json.error;
                    }
                    Err(err) => source.error = Some(err),
                }
            }
        }
        ActionUpdate::Forwarded { event_id, target, result } => {
            if let Some(forward) = forward_mut(s).filter(|forward| forward.event_id == event_id) {
                let status = match result {
                    Ok(()) => ForwardStatus::Sent,
                    Err(err) => ForwardStatus::Failed(Arc::from(err)),
                };
                forward.status.insert(target, status);
            }
        }
        ActionUpdate::Reported { event_id, result } => {
            let Some((ignore, sender)) =
                report_mut(s).filter(|report| report.event_id == event_id).map(|report| (report.ignore, report.sender.clone()))
            else {
                return;
            };
            match result {
                Ok(()) => {
                    if let Some(session) = s.session_mut() {
                        session.features.message_menu.report = None;
                    }
                    s.toast(tr!("Message reported"), false);
                    if ignore {
                        s.send(Command::IgnoreUser { user: sender, ignore: true });
                    }
                }
                Err(err) => {
                    if let Some(report) = report_mut(s) {
                        report.busy = false;
                        report.error = Some(err);
                    }
                }
            }
        }
        ActionUpdate::RoomReported { room, result } => {
            if !report_room_mut(s).is_some_and(|report| report.room == room) {
                return;
            }
            match result {
                Ok(()) => {
                    if let Some(session) = s.session_mut() {
                        session.features.message_menu.report_room = None;
                    }
                    s.toast(tr!("Room reported"), false);
                }
                Err(err) => {
                    if let Some(report) = report_room_mut(s) {
                        report.busy = false;
                        report.error = Some(err);
                    }
                }
            }
        }
    }
}

/// The action bar's "More" button.
pub fn button(t: &Theme, view: &RoomView, event: &EventRow) -> Option<El> {
    if !menu_available(event, false) {
        return None;
    }
    let open = view.menu.as_deref() == Some(&*event.id);
    let (view_id, row_id) = (view.id.clone(), event.id.clone());
    Some(
        el().key(format!("message-menu-{}-trigger", event.id))
            .role("button")
            .label(tr!("More actions"))
            .help(tr!("More actions"))
            .expanded(open)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .size(28.0, 28.0)
            .radius(6.0)
            .center()
            .hover_fill(t.bg_tertiary_hovered)
            .child(icon(&icons::OVERFLOW_HORIZONTAL, 18.0).color(t.icon_secondary))
            .on_press(move |s: &mut State, _: &mut Tx| {
                if open {
                    close_menu(s);
                } else {
                    open_menu(s, &view_id, &row_id, None);
                }
            }),
    )
}

/// Opens the message menu at a right-click's point.
pub fn context(s: &mut State, view_id: &str, row_id: &str, press: PointerPress) {
    let can_redact = s
        .session()
        .and_then(|session| session.room.as_ref())
        .and_then(|room| room.details.as_ref())
        .is_some_and(|details| details.can_redact_others);
    if find_event(s, view_id, row_id).is_some_and(|event| menu_available(event, can_redact)) {
        open_menu(s, view_id, row_id, Some(press));
    }
}

/// Opens the menu for the message `row_id` in the view `view_id`.
pub fn open_menu(s: &mut State, view_id: &str, row_id: &str, at: Option<PointerPress>) {
    let Some(session) = s.session_mut() else { return };
    session.features.message_menu.menu =
        Some(MenuOpen { view: Arc::from(view_id), row: Arc::from(row_id), at });
    if let Some(room) = session.room.as_mut() {
        room.menu = None;
        if let Some(thread) = room.right.thread.as_deref_mut() {
            thread.menu = None;
        }
        if *room.id == *view_id {
            room.menu = Some(Arc::from(row_id));
        } else if let Some(thread) = room.right.thread.as_deref_mut().filter(|thread| *thread.id == *view_id) {
            thread.menu = Some(Arc::from(row_id));
        }
    }
}

/// Closes the message menu, wherever it was opened from.
pub fn close_menu(s: &mut State) {
    let Some(session) = s.session_mut() else { return };
    session.features.message_menu.menu = None;
    if let Some(room) = session.room.as_mut() {
        room.menu = None;
        if let Some(thread) = room.right.thread.as_deref_mut() {
            thread.menu = None;
        }
    }
}

/// Opens the forward dialog for a message.
pub fn open_forward(s: &mut State, view_id: &str, row_id: &str) {
    let Some(event) = find_event(s, view_id, row_id) else { return };
    let Some(event_id) = event.event_id.clone() else { return };
    let forward = Forward {
        view: Arc::from(view_id),
        event_id,
        sender_name: event.sender_name.clone(),
        preview: event.content.summary(),
        query: TextEdit::default(),
        rooms: Box::default(),
        status: HashMap::new(),
        loaded: false,
    };
    if let Some(session) = s.session_mut() {
        session.features.message_menu.forward = Some(forward);
    }
    s.send_in(view_id, Command::MessageAction(ActionRequest::SearchRooms(String::new())));
}

/// Opens the view source dialog for a message.
pub fn open_source(s: &mut State, view_id: &str, row_id: &str) {
    let Some(event) = find_event(s, view_id, row_id) else { return };
    let Some(event_id) = event.event_id.clone() else { return };
    let source = SourceView {
        event_id: event_id.clone(),
        room_id: s.session().and_then(|session| session.room.as_ref()).map(|room| room.id.clone()),
        loading: true,
        error: None,
        original: None,
        decrypted: None,
        tab: SourceTab::Original,
    };
    if let Some(session) = s.session_mut() {
        session.features.message_menu.source = Some(source);
    }
    s.send_in(view_id, Command::MessageAction(ActionRequest::Source { event_id }));
}

/// Opens the report content dialog for a message.
pub fn open_report(s: &mut State, view_id: &str, row_id: &str) {
    let Some(event) = find_event(s, view_id, row_id) else { return };
    let Some(event_id) = event.event_id.clone() else { return };
    let report = Report {
        view: Arc::from(view_id),
        event_id,
        sender: event.sender.clone(),
        reason: TextEdit::default(),
        ignore: false,
        busy: false,
        error: None,
    };
    if let Some(session) = s.session_mut() {
        session.features.message_menu.report = Some(report);
    }
}

/// Opens the remove message dialog with an optional reason.
pub fn open_remove(s: &mut State, view_id: &str, row_id: &str) {
    let Some(event) = find_event(s, view_id, row_id) else { return };
    let remove = Remove { view: Arc::from(view_id), item: event.item.clone(), reason: TextEdit::default() };
    if let Some(session) = s.session_mut() {
        session.features.message_menu.remove = Some(remove);
    }
}

/// Opens the report room dialog for the open room.
pub fn open_report_room(s: &mut State) {
    let Some(room) = s.session().and_then(|session| session.room.as_ref()).map(|room| room.id.clone()) else {
        return;
    };
    if let Some(session) = s.session_mut() {
        session.features.message_menu.report_room =
            Some(RoomReport { room, reason: TextEdit::default(), busy: false, error: None });
    }
}

/// The feature's dialogs and menus, above the window.
pub fn layer(s: &State, session: &Session, t: &Theme, layer: &mut Vec<El>) {
    let state = &session.features.message_menu;
    if let Some(open) = &state.menu
        && let Some(room) = &session.room
    {
        let view =
            if room.id == open.view { Some(room) } else { room.right.thread.as_deref().filter(|view| view.id == open.view) };
        if let Some(view) = view
            && let Some(row) = view.items.iter().find_map(|row| event(row).filter(|event| event.id == open.row))
        {
            menu(t, view, row, room.details.as_ref(), open, layer);
        }
    }
    if let Some(forward) = &state.forward {
        forward_dialog(s, t, forward, layer);
    }
    if let Some(source) = &state.source {
        source_dialog(t, source, layer);
    }
    if let Some(report) = &state.report {
        report_dialog(t, report, layer);
    }
    if let Some(report) = &state.report_room {
        report_room_dialog(t, report, layer);
    }
    if let Some(remove) = &state.remove {
        remove_dialog(t, remove, layer);
    }
}

fn menu(
    t: &Theme,
    view: &RoomView,
    event: &EventRow,
    details: Option<&RoomDetails>,
    open: &MenuOpen,
    layer: &mut Vec<El>,
) {
    let item = |label: &'static str, glyph: &'static rune::Icon| MenuItem::new(label).icon(glyph);
    let (view_id, row_id) = (view.id.clone(), event.id.clone());
    let can_delete = event.own || details.is_some_and(|details| details.can_redact_others);
    let mut menu = Menu::new(format!("message-menu-{}", event.id))
        .label(tr!("Message actions"))
        .placement(Placement::BottomEnd)
        .gutter(4.0)
        .min_width(200.0)
        .open(true)
        .on_close(close_menu);
    if let Some(at) = open.at {
        menu = menu.at(at.x, at.y);
    }
    let mut entries = false;
    if can_forward(event) {
        let (v, r) = (view_id.clone(), row_id.clone());
        menu = menu.item(item(tr!("Forward"), &icons::FORWARD).on_select(move |s: &mut State| {
            close_menu(s);
            open_forward(s, &v, &r);
        }));
        entries = true;
    }
    if event.event_id.is_some() && !matches!(event.content, Content::Redacted) {
        let event_id = event.event_id.clone().expect("checked above");
        let (v, id) = (view_id.clone(), event_id.clone());
        menu = menu.item(item(tr!("Copy link to message"), &icons::LINK).on_select(move |s: &mut State| {
            close_menu(s);
            s.send_in(&v, Command::MessageAction(ActionRequest::Permalink { event_id: id.clone() }));
        }));
        let (v, r) = (view_id.clone(), row_id.clone());
        menu = menu.item(item(tr!("View source"), &icons::CODE).on_select(move |s: &mut State| {
            close_menu(s);
            open_source(s, &v, &r);
        }));
        entries = true;
    }
    let failed = matches!(event.send, SendState::Failed { .. });
    let sending = matches!(event.send, SendState::Sending);
    if failed || sending {
        if entries {
            menu = menu.separator();
        }
        if failed {
            let (v, key) = (view_id.clone(), event.item.clone());
            menu = menu.item(item(tr!("Resend"), &icons::SEND_SOLID).on_select(move |s: &mut State| {
                close_menu(s);
                s.send_in(&v, Command::RetrySend(key.clone()));
            }));
        }
        let (v, key) = (view_id.clone(), event.item.clone());
        menu = menu.item(item(tr!("Cancel"), &icons::CLOSE).on_select(move |s: &mut State| {
            close_menu(s);
            s.send_in(&v, Command::CancelSend(key.clone()));
        }));
        entries = true;
    }
    let can_remove = can_delete && !matches!(event.content, Content::Redacted);
    let can_report =
        !event.own && event.event_id.is_some() && !matches!(event.content, Content::Redacted | Content::State { .. });
    if can_remove || can_report {
        if entries {
            menu = menu.separator();
        }
        if can_remove {
            let (v, r) = (view_id.clone(), row_id.clone());
            menu = menu.item(item(tr!(ctx: "a message", "Remove"), &icons::DELETE).danger(true).on_select(move |s: &mut State| {
                close_menu(s);
                open_remove(s, &v, &r);
            }));
        }
        if can_report {
            let (v, r) = (view_id.clone(), row_id.clone());
            menu = menu.item(item(tr!("Report content"), &icons::WARNING).on_select(move |s: &mut State| {
                close_menu(s);
                open_report(s, &v, &r);
            }));
        }
    }
    menu.build_overlay(&t.kit(), layer);
}

fn forward_dialog(s: &State, t: &Theme, forward: &Forward, layer: &mut Vec<El>) {
    let view_id = forward.view.clone();
    let search = field(t, "forward-search", &forward.query, tr!("Search for rooms"), font::BODY_MD)
        .autofocus()
        .on_edit_opt(|s: &mut State| forward_mut(s).map(|forward| &mut forward.query))
        .on_input_change(move |s: &mut State, _: &mut Tx| {
            let query = forward_mut(s).map(|forward| forward.query.text.trim().to_owned()).unwrap_or_default();
            s.send_in(&view_id, Command::MessageAction(ActionRequest::SearchRooms(query)));
        });
    let preview = col()
        .gap(2.0)
        .padding(12.0)
        .radius(12.0)
        .fill(t.bg_subtle_secondary)
        .child(text(forward.sender_name.as_ref()).font(font::BODY_SM_SEMI).color(t.text_primary))
        .child(text(forward.preview.as_ref()).font(font::BODY_MD).color(t.text_primary).wrap());
    let list = if !forward.loaded {
        col().grow(1.0).center().child(text(tr!("Loading rooms…")).font(font::BODY_MD).color(t.text_secondary))
    } else if forward.rooms.is_empty() {
        col().grow(1.0).center().child(text(tr!("No rooms match your search")).font(font::BODY_MD).color(t.text_secondary))
    } else {
        col()
            .key("forward-rooms")
            .role("list")
            .gap(2.0)
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .children(forward.rooms.iter().map(|room| forward_room(s, t, forward, room)))
    };
    let body = col()
        .gap(12.0)
        .h(420.0)
        .child(text(tr!("Send this message to another room.")).font(font::BODY_SM).color(t.text_secondary))
        .child(preview)
        .child(search)
        .child(list);
    Dialog::new("forward", tr!("Forward message"))
        .open(true)
        .body_padded(true)
        .width(520.0)
        .fit()
        .on_close(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.features.message_menu.forward = None;
            }
        })
        .child(body)
        .build(&t.kit(), layer);
}

fn forward_room(s: &State, t: &Theme, forward: &Forward, room: &RoomSummary) -> El {
    let target = room.id.clone();
    let event_id = forward.event_id.clone();
    let view_id = forward.view.clone();
    let send = move |s: &mut State| {
        if let Some(forward) = forward_mut(s) {
            forward.status.insert(target.clone(), ForwardStatus::Sending);
        }
        s.send_in(&view_id, Command::MessageAction(ActionRequest::Forward { event_id: event_id.clone(), target: target.clone() }));
    };
    let trailing = match forward.status.get(&room.id) {
        None => push_button(t, &format!("forward-send-{}", room.id), tr!("Send"), Kind::Primary, false).on_press(send.clone()),
        Some(ForwardStatus::Sending) => push_button_disabled(t, &format!("forward-send-{}", room.id), tr!("Sending…"), false),
        Some(ForwardStatus::Sent) => row()
            .key(format!("forward-sent-{}", room.id))
            .role("status")
            .label(tr!(ctx: "message", "Sent"))
            .gap(4.0)
            .center_y()
            .child(icon(&icons::CHECK, 16.0).color(t.icon_success))
            .child(text(tr!(ctx: "message", "Sent")).font(font::BODY_SM_SEMI).color(t.text_secondary)),
        Some(ForwardStatus::Failed(err)) => row()
            .gap(8.0)
            .center_y()
            .child(icon(&icons::ERROR, 16.0).color(t.icon_critical).help(err.as_ref()))
            .child(text(tr!(ctx: "message", "Failed")).font(font::BODY_SM).color(t.text_critical).help(err.as_ref()))
            .child(
                push_button(t, &format!("forward-retry-{}", room.id), tr!("Retry"), Kind::Secondary, false).on_press(send),
            ),
    };
    row()
        .key(format!("forward-room-{}", room.id))
        .role("listitem")
        .label(room.name.as_ref())
        .h(48.0)
        .px(8.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .hover_fill(t.bg_tertiary_hovered)
        .child(avatar(s, t, &room.id, &room.name, room.avatar.as_ref(), 32.0))
        .child(text(room.name.as_ref()).font(font::BODY_MD_MEDIUM).color(t.text_primary).grow(1.0).shrink().truncate())
        .child(trailing)
}

fn source_dialog(t: &Theme, source: &SourceView, layer: &mut Vec<El>) {
    let json = match source.tab {
        SourceTab::Original => source.original.as_deref(),
        SourceTab::Decrypted => source.decrypted.as_deref(),
    };
    let mut body = col().gap(12.0).w(680.0).child(
        row()
            .gap(8.0)
            .child(text(tr!("Event ID")).font(font::BODY_SM_MEDIUM).color(t.text_secondary).min_w(72.0))
            .child(
                text(source.event_id.as_ref())
                    .font(font::CODE)
                    .color(t.text_primary)
                    .selectable(true)
                    .wrap()
                    .grow(1.0)
                    .shrink(),
            ),
    );
    if let Some(room_id) = &source.room_id {
        body = body.child(
            row()
                .gap(8.0)
                .child(text(tr!("Room ID")).font(font::BODY_SM_MEDIUM).color(t.text_secondary).min_w(72.0))
                .child(
                    text(room_id.as_ref())
                        .font(font::CODE)
                        .color(t.text_primary)
                        .selectable(true)
                        .wrap()
                        .grow(1.0)
                        .shrink(),
                ),
        );
    }
    if source.decrypted.is_some() {
        let tabs = row()
            .key("source-tabs")
            .role("tablist")
            .gap(4.0)
            .children([SourceTab::Original, SourceTab::Decrypted].into_iter().map(|tab| {
                let selected = source.tab == tab;
                let (name, label) = match tab {
                    SourceTab::Original => ("Original event", tr!("Original event")),
                    SourceTab::Decrypted => ("Decrypted event", tr!("Decrypted event")),
                };
                row()
                    .key(format!("source-tab-{name}"))
                    .role("tab")
                    .label(label)
                    .checked(selected)
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .h(32.0)
                    .px(12.0)
                    .center_y()
                    .radius(8.0)
                    .fill(if selected { t.bg_tertiary_selected } else { Color::TRANSPARENT })
                    .hover_fill(if selected { t.bg_tertiary_selected } else { t.bg_tertiary_hovered })
                    .child(text(label).font(if selected { font::BODY_MD_SEMI } else { font::BODY_MD_MEDIUM }).color(t.text_primary))
                    .on_press(move |s: &mut State| {
                        if let Some(source) = source_mut(s) {
                            source.tab = tab;
                        }
                    })
            }));
        body = body.child(tabs);
    }
    if let Some(err) = &source.error {
        body = body.child(text(tr!("Couldn't load the event source: {err}", err)).font(font::BODY_SM).color(t.text_critical).wrap());
    }
    let content = if source.loading {
        col().grow(1.0).center().h(320.0).child(text(tr!("Loading event source…")).font(font::BODY_MD).color(t.text_secondary))
    } else if let Some(json) = json {
        col()
            .key("source-json")
            .role("textbox")
            .label(tr!("Event JSON"))
            .h(320.0)
            .padding(12.0)
            .radius(8.0)
            .fill(t.bg_subtle_secondary)
            .scroll(ScrollSpec::default())
            .child(text(json).font(font::CODE).color(t.text_primary).selectable(true).wrap())
    } else {
        col().grow(1.0).center().h(320.0)
    };
    let copy = json.map(str::to_owned);
    let actions = row().justify_end().gap(8.0).child(
        match copy {
            Some(copy) => push_button(t, "source-copy", tr!("Copy"), Kind::Secondary, true).on_press(move |s: &mut State, tx: &mut Tx| {
                tx.copy(copy.clone());
                s.toast(tr!("Event source copied"), false);
            }),
            None => push_button_disabled(t, "source-copy", tr!("Copy"), true),
        },
    );
    body = body.child(content).child(actions);
    Dialog::new("source", tr!("View source"))
        .open(true)
        .body_padded(true)
        .width(760.0)
        .fit()
        .on_close(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.features.message_menu.source = None;
            }
        })
        .child(body)
        .build(&t.kit(), layer);
}

fn report_dialog(t: &Theme, report: &Report, layer: &mut Vec<El>) {
    let submit = if report.busy {
        push_button_disabled(t, "report-submit", tr!("Reporting…"), true)
    } else {
        push_button(t, "report-submit", tr!("Report"), Kind::Destructive, true).on_press(|s: &mut State| {
            let Some((view, event_id, reason)) = report_mut(s).map(|report| {
                report.busy = true;
                report.error = None;
                (report.view.clone(), report.event_id.clone(), report.reason.text.trim().to_owned())
            }) else {
                return;
            };
            s.send_in(&view, Command::MessageAction(ActionRequest::Report { event_id, reason }));
        })
    };
    let mut body = col()
        .gap(12.0)
        .child(
            text(tr!("Report this message to your homeserver's administrators."))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(
            field(t, "report-reason", &report.reason, tr!("Reason (optional)"), font::BODY_MD)
                .autofocus()
                .on_edit_opt(|s: &mut State| report_mut(s).map(|report| &mut report.reason)),
        )
        .child(crate::ui::settings::toggle(
            t,
            "report-ignore",
            tr!("Ignore this user"),
            Some(tr!("Hide their messages from you and stop their notifications.")),
            report.ignore,
            !report.busy,
            |s, on, _| {
                if let Some(report) = report_mut(s) {
                    report.ignore = on;
                }
            },
        ));
    if let Some(err) = &report.error {
        body = body.child(text(tr!("Couldn't report the message: {err}", err)).font(font::BODY_SM).color(t.text_critical).wrap());
    }
    body = body.child(
        row()
            .gap(12.0)
            .justify_end()
            .pt(8.0)
            .child(push_button(t, "report-cancel", tr!("Cancel"), Kind::Secondary, true).on_press(|s: &mut State| {
                if let Some(session) = s.session_mut() {
                    session.features.message_menu.report = None;
                }
            }))
            .child(submit),
    );
    Dialog::new("report", tr!("Report content"))
        .open(true)
        .body_padded(true)
        .width(480.0)
        .fit()
        .on_close(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.features.message_menu.report = None;
            }
        })
        .child(body)
        .build(&t.kit(), layer);
}

fn report_room_dialog(t: &Theme, report: &RoomReport, layer: &mut Vec<El>) {
    let submit = if report.busy {
        push_button_disabled(t, "report-room-submit", tr!("Reporting…"), true)
    } else {
        push_button(t, "report-room-submit", tr!("Report"), Kind::Destructive, true).on_press(|s: &mut State| {
            let Some((room, reason)) = report_room_mut(s).map(|report| {
                report.busy = true;
                report.error = None;
                (report.room.clone(), report.reason.text.trim().to_owned())
            }) else {
                return;
            };
            s.send_in(&room, Command::MessageAction(ActionRequest::ReportRoom { reason }));
        })
    };
    let mut body = col()
        .gap(12.0)
        .child(
            text(tr!("Report this room to your homeserver's administrators."))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(
            field(t, "report-room-reason", &report.reason, tr!("Reason (optional)"), font::BODY_MD)
                .autofocus()
                .on_edit_opt(|s: &mut State| report_room_mut(s).map(|report| &mut report.reason)),
        );
    if let Some(err) = &report.error {
        body = body.child(text(tr!("Couldn't report the room: {err}", err)).font(font::BODY_SM).color(t.text_critical).wrap());
    }
    body = body.child(
        row()
            .gap(12.0)
            .justify_end()
            .pt(8.0)
            .child(push_button(t, "report-room-cancel", tr!("Cancel"), Kind::Secondary, true).on_press(|s: &mut State| {
                if let Some(session) = s.session_mut() {
                    session.features.message_menu.report_room = None;
                }
            }))
            .child(submit),
    );
    Dialog::new("report-room", tr!("Report room"))
        .open(true)
        .body_padded(true)
        .width(480.0)
        .fit()
        .on_close(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.features.message_menu.report_room = None;
            }
        })
        .child(body)
        .build(&t.kit(), layer);
}

fn remove_dialog(t: &Theme, remove: &Remove, layer: &mut Vec<El>) {
    let body = col()
        .gap(12.0)
        .child(
            text(tr!("This removes the message for everyone in the room. You can optionally give a reason."))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(
            field(t, "remove-reason", &remove.reason, tr!("Reason (optional)"), font::BODY_MD)
                .autofocus()
                .on_edit_opt(|s: &mut State| remove_mut(s).map(|remove| &mut remove.reason)),
        )
        .child(
            row()
                .gap(12.0)
                .justify_end()
                .pt(8.0)
                .child(push_button(t, "remove-cancel", tr!("Cancel"), Kind::Secondary, true).on_press(|s: &mut State| {
                    if let Some(session) = s.session_mut() {
                        session.features.message_menu.remove = None;
                    }
                }))
                .child(push_button(t, "remove-submit", tr!(ctx: "a message", "Remove"), Kind::Destructive, true).on_press(|s: &mut State| {
                    let Some((view, item, reason)) = remove_mut(s).map(|remove| {
                        let reason = Some(remove.reason.text.trim().to_owned()).filter(|reason| !reason.is_empty());
                        (remove.view.clone(), remove.item.clone(), reason)
                    }) else {
                        return;
                    };
                    if let Some(session) = s.session_mut() {
                        session.features.message_menu.remove = None;
                    }
                    s.send_in(&view, Command::Redact { item, reason });
                })),
        );
    Dialog::new("remove-message", tr!("Remove message"))
        .open(true)
        .body_padded(true)
        .width(480.0)
        .fit()
        .on_close(|s: &mut State| {
            if let Some(session) = s.session_mut() {
                session.features.message_menu.remove = None;
            }
        })
        .child(body)
        .build(&t.kit(), layer);
}
