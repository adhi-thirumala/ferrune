//! Message search: beside the open room, in that room or everywhere, and as a dialog when no
//! room is open.

use std::{borrow::Cow, sync::Arc};

use ferrune_core::{Command, Highlighted, Indexing, SearchHit, SearchQuery, SearchRequest, SearchUpdate};
use ferrune_l10n::{language, tr, trn};
use rune::{Cursor, El, Key, KeyEvent, ScrollPos, ScrollSpec, Span, TextEdit, Tx, col, el, icon, rich, row, text};

use crate::{
    app::{RoomView, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        navigate,
        room_info::{self, Panel},
        time,
        widgets::{Kind, avatar, button, field, icon_button},
    },
};

const FIELD: &str = "search-query";
const RESULTS: &str = "search-results";
/// A result's height before it is measured.
const HIT_H: f32 = 88.0;
/// Start loading the next page this close to the end.
const LOAD_MARGIN: f32 = 800.0;

#[derive(Default)]
pub struct SearchState {
    pub field: TextEdit,
    /// Search every room instead of the open one.
    pub everywhere: bool,
    /// The search shows in a dialog.
    pub dialog: bool,
    /// The search `hits` answer, or will once `status` is no longer [`Status::Searching`].
    pub query: Option<SearchQuery>,
    /// Newest first.
    pub hits: Vec<SearchHit>,
    pub version: u64,
    pub status: Status,
    /// Why results from unencrypted rooms may be missing.
    pub server_error: Option<Arc<str>>,
    pub indexing: Indexing,
}

#[derive(Default, PartialEq)]
pub enum Status {
    /// Nothing more to load.
    #[default]
    Complete,
    /// Waiting for the first page; `hits` are still the previous search's.
    Searching,
    /// More can be loaded.
    More,
    LoadingMore,
    Failed(String),
}

impl SearchState {
    fn clear(&mut self) {
        self.query = None;
        self.hits.clear();
        self.version += 1;
        self.status = Status::Complete;
        self.server_error = None;
    }

    /// Whether messages the search should cover aren't indexed yet.
    fn is_indexing(&self, room: Option<&str>) -> bool {
        match room.filter(|_| !self.everywhere) {
            Some(room) => self.indexing.rooms.iter().any(|id| **id == *room),
            None => !self.indexing.rooms.is_empty(),
        }
    }
}

fn state_mut(s: &mut State) -> Option<&mut SearchState> {
    s.session_mut().map(|session| &mut session.features.search)
}

fn hit_at(s: &State, i: usize) -> Option<&SearchHit> {
    s.session()?.features.search.hits.get(i)
}

pub fn apply(s: &mut State, update: SearchUpdate, tx: &mut Tx) {
    let Some(search) = state_mut(s) else { return };
    match update {
        // An addition that comes while waiting for the first page is a previous search's.
        SearchUpdate::Page { query, append, hits, more, server_error }
            if search.query.as_ref() == Some(&query) && (!append || search.status != Status::Searching) =>
        {
            if !append {
                search.hits.clear();
                tx.scroll_to_y(RESULTS, 0.0);
            }
            search.hits.extend(hits);
            // Older messages turn up later while rooms are being indexed, and an edited message
            // is found by when it was edited.
            search.hits.sort_by_key(|hit| std::cmp::Reverse(hit.ts));
            search.version += 1;
            search.status = if more { Status::More } else { Status::Complete };
            search.server_error = server_error;
        }
        SearchUpdate::Failed { query, error } if search.query.as_ref() == Some(&query) => {
            search.status = Status::Failed(error);
        }
        SearchUpdate::Changed { event, text } => {
            let Some(at) = search.hits.iter().position(|hit| hit.event == event) else { return };
            match text {
                Some(text) => search.hits[at].text = text,
                None => drop(search.hits.remove(at)),
            }
            search.version += 1;
        }
        SearchUpdate::Indexing(indexing) => search.indexing = indexing,
        SearchUpdate::Page { .. } | SearchUpdate::Failed { .. } => {}
    }
}

/// Searches for what the field holds, in the chosen scope.
fn start(s: &mut State) {
    let Some(session) = s.session_mut() else { return };
    let search = &mut session.features.search;
    let typed = &search.field.text;
    if typed.trim().is_empty() {
        search.clear();
        s.send(Command::Search(SearchRequest::Stop));
        return;
    }
    let room = session.room.as_ref().filter(|_| !search.everywhere).map(|room| room.id.clone());
    let query = SearchQuery { room, text: typed.as_str().into() };
    search.query = Some(query.clone());
    search.status = Status::Searching;
    s.send(Command::Search(SearchRequest::Start(query)));
}

/// Opens search beside the open room, or in a dialog over everything when there is none.
/// `typed` starts a search for it.
fn open(s: &mut State, everywhere: bool, typed: Option<String>, tx: &mut Tx) {
    let Some(session) = s.session_mut() else { return };
    let search = &mut session.features.search;
    let room = session.room.as_ref().filter(|room| room.details.as_ref().is_none_or(|details| !details.is_invite));
    search.dialog = room.is_none();
    search.everywhere = everywhere || search.dialog;
    // What was searched in another room is of no use here.
    let scope = room.filter(|_| !search.everywhere).map(|room| &room.id);
    if search.query.as_ref().is_some_and(|query| query.room.as_ref() != scope) {
        search.field.replace_text("");
        search.clear();
    }
    if !search.dialog {
        room_info::show(s, Panel::Search);
    }
    if let Some(typed) = typed
        && let Some(search) = state_mut(s)
    {
        search.field.replace_text(&typed);
        start(s);
    }
    tx.focus_when_shown(FIELD, false);
}

/// ⌘/Ctrl+F: search the open room. Leaves the key to dialogs that are open.
pub fn shortcut(s: &mut State, tx: &mut Tx) -> bool {
    let Some(session) = s.session() else { return false };
    let covered = session.settings.is_some()
        || session.dialog.is_some()
        || session.room_dialog.is_some()
        || session.verification.is_some()
        || session.switcher.is_some()
        || session.lightbox.is_some();
    if covered {
        return false;
    }
    open(s, false, None, tx);
    true
}

fn set_everywhere(s: &mut State, everywhere: bool) {
    let Some(search) = state_mut(s).filter(|search| search.everywhere != everywhere) else { return };
    search.everywhere = everywhere;
    search.clear();
    start(s);
}

fn close_dialog(s: &mut State) {
    if let Some(search) = state_mut(s) {
        search.dialog = false;
    }
}

/// Shows the message, keeping a search of all rooms beside it to go through its results.
fn pick(s: &mut State, room: Arc<str>, event: Arc<str>, tx: &mut Tx) {
    close_dialog(s);
    navigate::to_event(s, room, event, tx);
    if state_mut(s).is_some_and(|search| search.everywhere) {
        room_info::show(s, Panel::Search);
    }
}

/// The room header's search button.
pub fn header_button(t: &Theme, view: &RoomView) -> Option<El> {
    if view.details.as_ref().is_none_or(|details| details.is_invite) {
        return None;
    }
    let is_open = view.right.open == Panel::Search;
    let mut b = icon_button(t, "room-search-messages", &icons::SEARCH, tr!("Search messages"), 32.0).a11y_selected(is_open).on_press(
        move |s: &mut State, tx: &mut Tx| if is_open { room_info::show(s, Panel::Closed) } else { open(s, false, None, tx) },
    );
    if is_open {
        b = b.fill(t.bg_tertiary_selected);
    }
    Some(b)
}

/// Offers to look for what was typed above the room list in messages instead of room names.
pub fn room_list_entry(t: &Theme, session: &Session) -> Option<El> {
    let typed = session.search.text.trim();
    if typed.is_empty() {
        return None;
    }
    let label = tr!("Search messages for “{query}”", query = typed);
    let typed = typed.to_owned();
    Some(
        row()
            .key("room-list-search-messages")
            .role("button")
            .label(label.as_str())
            .focusable(true)
            .cursor(Cursor::Pointer)
            .h(44.0)
            .mx(8.0)
            .px(14.0)
            .gap(18.0)
            .center_y()
            .radius(12.0)
            .hover_fill(t.bg_tertiary_hovered)
            .child(icon(&icons::SEARCH, 20.0).color(t.icon_secondary))
            .child(text(label).font(font::BODY_MD_MEDIUM).color(t.text_primary).grow(1.0).shrink().truncate())
            .on_press(move |s: &mut State, tx: &mut Tx| open(s, true, Some(typed.clone()), tx)),
    )
}

/// The search panel beside the room.
pub fn panel(s: &State, session: &Session, t: &Theme) -> El {
    col()
        .key("search-panel")
        .w_full()
        .h_full()
        .on_key_preview(|s: &mut State, key: &KeyEvent, tx: &mut Tx| {
            let close = key.key == Key::Escape;
            if close {
                room_info::show(s, Panel::Closed);
                tx.focus("composer", false);
            }
            close
        })
        .child(room_info::panel_header(t, tr!("Search"), None))
        .child(body(s, session, t))
}

/// The feature's dialogs and menus, above the window.
pub fn layer(s: &State, session: &Session, t: &Theme, layer: &mut Vec<El>) {
    if !session.features.search.dialog {
        return;
    }
    rune_kit::Dialog::new("search-dialog", tr!("Search messages"))
        .open(true)
        .width(600.0)
        .fit()
        .on_close(close_dialog)
        .child(col().w_full().h(560.0).child(body(s, session, t)))
        .build(&t.kit(), layer);
}

fn body(s: &State, session: &Session, t: &Theme) -> El {
    let search = &session.features.search;
    let room = session.room.as_ref().filter(|_| !search.dialog);
    let mut input = row().w_full().center_y().child(
        field(t, FIELD, &search.field, tr!("Search messages…"), font::BODY_MD)
            .autofocus()
            .pl(36.0)
            .pr(36.0)
            .on_edit_opt(|s: &mut State| state_mut(s).map(|search| &mut search.field))
            .on_input_change(|s: &mut State, _: &mut Tx| start(s))
            .on_submit(|s: &mut State, _: &mut Tx| start(s)),
    );
    input = input.child(icon(&icons::SEARCH, 20.0).color(t.icon_secondary).absolute(10.0, 10.0));
    if !search.field.text.is_empty() {
        input = input.child(
            icon_button(t, "search-clear", &icons::CLOSE, tr!("Clear search"), 28.0).pin(None, Some(6.0), Some(6.0), None).on_press(
                |s: &mut State, tx: &mut Tx| {
                    if let Some(search) = state_mut(s) {
                        search.field.replace_text("");
                    }
                    start(s);
                    tx.focus(FIELD, false);
                },
            ),
        );
    }
    let mut top = col().w_full().px(16.0).pt(12.0).pb(8.0).gap(10.0).child(input);
    if room.is_some() {
        let scopes = [(false, tr!("This room")), (true, tr!("All rooms"))];
        top = top.child(
            row()
                .role("radiogroup")
                .label(tr!("Where to search"))
                .gap(8.0)
                .children(scopes.map(|(everywhere, label)| scope(t, label, everywhere, search.everywhere == everywhere))),
        );
    }
    let room = room.map(|room| &*room.id);
    if search.query.is_some() {
        if search.is_indexing(room) {
            top = top.child(note(t, &icons::HISTORY, indexing_text(search, room)));
        }
        if let Some(error) = &search.server_error {
            let line = tr!("Your homeserver couldn't search unencrypted rooms, so only messages already loaded on this device are shown: {error}", error);
            top = top.child(note(t, &icons::WARNING, line));
        }
    }
    col().w_full().grow(1.0).min_h(0.0).child(top).child(results(s, search, room, t))
}

fn indexing_text(search: &SearchState, room: Option<&str>) -> String {
    if room.is_some() && !search.everywhere {
        return tr!("Still indexing this room's older messages. More results may appear.").into();
    }
    let total = search.indexing.total;
    let done = total.saturating_sub(search.indexing.rooms.len() as u32);
    trn!(
        "Still indexing older messages: {done} of {n} encrypted rooms done. More results may appear.",
        "Still indexing older messages: {done} of {n} encrypted rooms done. More results may appear.",
        total,
        done
    )
}

fn scope(t: &Theme, label: &'static str, everywhere: bool, selected: bool) -> El {
    let (fill, color, border) = if selected {
        (t.bg_action_primary, t.text_on_solid, t.bg_action_primary)
    } else {
        (t.bg_canvas, t.text_primary, t.border_interactive_secondary)
    };
    row()
        .key(if everywhere { "search-scope-all" } else { "search-scope-room" })
        .role("radio")
        .label(label)
        .checked(selected)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(28.0)
        .px(12.0)
        .radius(14.0)
        .center()
        .fill(fill)
        .border(1.0, border)
        .hover_fill(if selected { t.bg_action_primary_hovered } else { t.bg_tertiary_hovered })
        .child(text(label).font(font::BODY_SM_MEDIUM).color(color))
        .on_press(move |s: &mut State| set_everywhere(s, everywhere))
}

fn note(t: &Theme, glyph: &'static rune::Icon, line: String) -> El {
    row()
        .role("status")
        .w_full()
        .gap(8.0)
        .px(10.0)
        .py(8.0)
        .items_start()
        .radius(8.0)
        .fill(t.bg_subtle_secondary)
        .child(icon(glyph, 16.0).color(t.icon_secondary))
        .child(text(line).font(font::BODY_SM).color(t.text_secondary).grow(1.0).shrink().wrap())
}

/// The list, or why there is none.
fn results(s: &State, search: &SearchState, room: Option<&str>, t: &Theme) -> El {
    let message = |title: String, detail: &'static str| {
        col()
            .role("status")
            .grow(1.0)
            .w_full()
            .center()
            .padding(24.0)
            .gap(6.0)
            .child(text(title).font(font::BODY_MD_SEMI).color(t.text_primary).wrap().align(rune::Align::Center))
            .child(text(detail).font(font::BODY_MD).color(t.text_secondary).wrap().align(rune::Align::Center))
    };
    if let Status::Failed(error) = &search.status {
        return message(tr!("Couldn't search messages: {error}", error), tr!("Trying again may help."))
            .child(button(t, "search-retry", tr!("Try again"), Kind::Secondary, false).mt(8.0).on_press(start));
    }
    let Some(query) = &search.query else {
        let detail = match room.filter(|_| !search.everywhere) {
            Some(_) => tr!("Find messages in this room by the words in them."),
            None => tr!("Find messages in all your rooms by the words in them."),
        };
        return message(tr!("Search messages").into(), detail);
    };
    if search.hits.is_empty() {
        if search.status == Status::Searching {
            return col()
                .role("status")
                .grow(1.0)
                .w_full()
                .center()
                .gap(12.0)
                .child(rune_kit::Spinner::new().size(24.0).build(&t.kit()))
                .child(text(tr!("Searching…")).font(font::BODY_MD).color(t.text_secondary));
        }
        let detail = if search.is_indexing(room) {
            tr!("Older messages are still being indexed and will appear here if they match.")
        } else {
            tr!("Check the spelling, or try fewer or different words.")
        };
        return message(tr!("No messages match “{query}”", query = query.text.trim()), detail);
    }
    let rows = col()
        .key("search-rows")
        .w_full()
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            search.hits.len(),
            HIT_H,
            |s: &State, i| match hit_at(s, i) {
                Some(hit) => Cow::Owned(format!("search-hit-{}", hit.event)),
                None => Cow::Borrowed("search-hit-missing"),
            },
            |s: &State, i| {
                let t = Theme::get(s.dark.get());
                match hit_at(s, i) {
                    Some(hit) => hit_row(s, t, hit),
                    None => el().h(HIT_H),
                }
            },
        )
        .virtual_rows_version((search.version, search.everywhere, s.dark.get(), language() as u8));
    let mut list = col()
        .key(RESULTS)
        .role("list")
        .label(tr!("Search results"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .pb(8.0)
        // The previous search's results stay, faded, until the new ones arrive.
        .opacity(if search.status == Status::Searching { 0.5 } else { 1.0 })
        .scroll(ScrollSpec::default())
        .on_scroll_offset_state(|s: &mut State, pos: ScrollPos, _: &mut Tx| {
            let near_end = pos.max[1] - pos.offset[1] < LOAD_MARGIN;
            let Some(search) = state_mut(s).filter(|search| near_end && search.status == Status::More) else { return };
            search.status = Status::LoadingMore;
            s.send(Command::Search(SearchRequest::More));
        })
        .child(rows);
    if search.status == Status::LoadingMore {
        list = list.child(
            row().role("status").h(40.0).w_full().center().child(text(tr!("Loading more results…")).font(font::BODY_SM).color(t.text_secondary)),
        );
    }
    list
}

fn hit_row(s: &State, t: &Theme, hit: &SearchHit) -> El {
    let everywhere = s.session().is_some_and(|session| session.features.search.everywhere);
    let sent = time::seen(hit.ts);
    let label = if everywhere {
        tr!("{sender} in {room}, {time}: {message}", sender = hit.sender_name, room = hit.room_name, time = sent, message = hit.text.text)
    } else {
        tr!("{sender}, {time}: {message}", sender = hit.sender_name, time = sent, message = hit.text.text)
    };
    let mut content = col().grow(1.0).shrink().gap(2.0).child(
        row()
            .gap(8.0)
            .center_y()
            .child(text(hit.sender_name.as_ref()).font(font::BODY_MD_SEMI).color(t.id_color(&hit.sender).0).grow(1.0).shrink().truncate())
            .child(text(sent).font(font::BODY_XS).color(t.text_secondary)),
    );
    if everywhere {
        content = content.child(
            row()
                .gap(6.0)
                .center_y()
                .child(avatar(s, t, &hit.room, &hit.room_name, hit.room_avatar.as_ref(), 16.0))
                .child(text(hit.room_name.as_ref()).font(font::BODY_SM).color(t.text_secondary).shrink().truncate()),
        );
    }
    let (room, event) = (hit.room.clone(), hit.event.clone());
    row()
        .role("listitem")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .mx(8.0)
        .my(2.0)
        .px(8.0)
        .py(10.0)
        .gap(12.0)
        .items_start()
        .radius(12.0)
        .hover_fill(t.bg_tertiary_hovered)
        .child(avatar(s, t, &hit.sender, &hit.sender_name, hit.sender_avatar.as_ref(), 32.0))
        .child(content.child(highlighted(t, &hit.text)))
        .on_press(move |s: &mut State, tx: &mut Tx| pick(s, room.clone(), event.clone(), tx))
}

/// The message with the words that matched on Element's accent highlight.
fn highlighted(t: &Theme, message: &Highlighted) -> El {
    let spans = message
        .matches
        .iter()
        .map(|range| Span::new(range.start as usize, range.end as usize).color(t.text_on_solid).bg(t.bg_accent, 2.0))
        .collect::<Vec<_>>();
    rich(message.text.as_ref(), spans).font(font::BODY_MD).color(t.text_primary).wrap().max_lines(4)
}

#[cfg(test)]
mod tests {
    use rune::{
        Env, Mods, Runtime,
        a11y::{Action, ActionData},
    };

    use super::*;
    use crate::ui::{self, scenes::SCENES};

    const DESIGN: &str = "!design:example.org";
    const BOB: &str = "!bob:example.org";

    fn scene(name: &str) -> Runtime<State> {
        let mut state = State::new(None, crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into()));
        SCENES.iter().find(|(scene, _)| *scene == name).expect("scene").1(&mut state);
        let mut rt = Runtime::new(state, ui::view, (1280.0, 820.0), Env { system_dark: false, scale: 1.0 });
        rt.frame(0.0);
        rt
    }

    fn search(rt: &Runtime<State>) -> &SearchState {
        &rt.state.session().expect("session").features.search
    }

    fn panel_open(rt: &Runtime<State>) -> bool {
        rt.state.session().and_then(|s| s.room.as_ref()).is_some_and(|room| room.right.open == Panel::Search)
    }

    fn command_f(rt: &mut Runtime<State>) {
        let key = KeyEvent { key: Key::Command('f'), mods: Mods { cmd: true, ..Mods::default() } };
        rt.update(move |s, tx| {
            ui::on_key(s, &key, tx);
        });
        rt.frame(0.0);
    }

    fn act(rt: &mut Runtime<State>, key: &str, action: Action, data: Option<ActionData>) {
        assert!(rt.accessibility_action(key, action, data), "{key} is there");
        rt.frame(0.0);
    }

    fn typed(rt: &mut Runtime<State>, text: &str) {
        act(rt, FIELD, Action::SetValue, Some(ActionData::Value(text.into())));
    }

    fn hit(room: &str, event: &str, ts: i64) -> SearchHit {
        SearchHit {
            room: room.into(),
            room_name: "Room".into(),
            room_avatar: None,
            event: event.into(),
            sender: "@bob:example.org".into(),
            sender_name: "Bob".into(),
            sender_avatar: None,
            ts,
            text: Highlighted { text: event.into(), matches: Box::new([]) },
        }
    }

    fn answer(rt: &mut Runtime<State>, query: SearchQuery, append: bool, hits: Vec<SearchHit>, more: bool) {
        rt.update(move |s, tx| apply(s, SearchUpdate::Page { query, append, hits, more, server_error: None }, tx));
        rt.frame(0.0);
    }

    fn found(rt: &Runtime<State>) -> Vec<&str> {
        search(rt).hits.iter().map(|hit| &*hit.event).collect()
    }

    #[test]
    fn command_f_searches_the_open_room_and_escape_returns() {
        let mut rt = scene("home");
        command_f(&mut rt);
        assert!(panel_open(&rt));
        typed(&mut rt, "lunch");
        assert_eq!(search(&rt).query, Some(SearchQuery { room: Some(DESIGN.into()), text: "lunch".into() }));
        act(&mut rt, "search-scope-all", Action::Click, None);
        assert_eq!(search(&rt).query, Some(SearchQuery { room: None, text: "lunch".into() }));

        act(&mut rt, FIELD, Action::Focus, None);
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(0.0);
        assert!(!panel_open(&rt));
    }

    #[test]
    fn late_answers_to_a_previous_search_are_ignored() {
        let mut rt = scene("home");
        command_f(&mut rt);
        typed(&mut rt, "lunch");
        let lunch = search(&rt).query.clone().expect("searching");
        answer(&mut rt, lunch.clone(), false, vec![hit(DESIGN, "$1", 10), hit(DESIGN, "$2", 5)], true);
        // Older messages indexed later, and one that belongs between.
        answer(&mut rt, lunch.clone(), true, vec![hit(DESIGN, "$3", 7)], false);
        assert_eq!(found(&rt), ["$1", "$3", "$2"]);

        typed(&mut rt, "dinner");
        answer(&mut rt, lunch.clone(), true, vec![hit(DESIGN, "$4", 1)], false);
        assert_eq!(found(&rt), ["$1", "$3", "$2"], "kept until dinner is answered");
        // The same search again: what the run before still sends isn't its first page.
        typed(&mut rt, "lunch");
        answer(&mut rt, lunch.clone(), true, vec![hit(DESIGN, "$4", 1)], false);
        answer(&mut rt, lunch, false, vec![hit(DESIGN, "$1", 10)], false);
        assert_eq!(found(&rt), ["$1"]);
    }

    #[test]
    fn deleted_results_disappear_and_edited_ones_change() {
        let mut rt = scene("search");
        let (gone, edited) = (search(&rt).hits[0].event.clone(), search(&rt).hits[1].event.clone());
        let text = Highlighted { text: "new text".into(), matches: Box::new([]) };
        let (deleted, changed) = (gone.clone(), edited.clone());
        rt.update(move |s, tx| {
            apply(s, SearchUpdate::Changed { event: deleted, text: None }, tx);
            apply(s, SearchUpdate::Changed { event: changed, text: Some(text) }, tx);
        });
        rt.frame(0.0);
        assert!(!found(&rt).contains(&&*gone));
        assert_eq!(&*search(&rt).hits.iter().find(|hit| hit.event == edited).expect("still found").text.text, "new text");
    }

    #[test]
    fn searching_from_the_room_list_without_a_room_goes_through_results() {
        let mut rt = scene("search-room-list");
        rt.update(|s, _| s.session_mut().expect("session").room = None);
        rt.frame(0.0);
        act(&mut rt, "room-list-search-messages", Action::Click, None);
        assert!(search(&rt).dialog);
        let query = search(&rt).query.clone().expect("searches for what was typed");
        assert_eq!(query, SearchQuery { room: None, text: "bo".into() });
        answer(&mut rt, query, false, vec![hit(BOB, "$1", 10), hit(DESIGN, "$2", 5)], false);

        act(&mut rt, "search-hit-$1", Action::Click, None);
        assert_eq!(rt.state.session().and_then(|s| s.selected.as_deref()), Some(BOB));
        assert!(!search(&rt).dialog);
        assert_eq!(found(&rt), ["$1", "$2"]);
        assert!(panel_open(&rt), "the results stay beside the room");

        // Searching just this room starts afresh.
        command_f(&mut rt);
        assert!(!search(&rt).everywhere && search(&rt).hits.is_empty() && search(&rt).field.text.is_empty());
    }
}
