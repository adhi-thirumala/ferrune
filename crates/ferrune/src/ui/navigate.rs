//! Where the message list stands: jumping to an event (from search, files, pins, permalinks and
//! notifications), the first unread message, and what counts as read.
//!
//! The engine shows one timeline at a time and tags its rows with a generation; see
//! [`Event::TimelineOpened`]. This module folds those events into the view, scrolls once the
//! rows to scroll to exist, and keeps the "New messages" divider where it was when the room was
//! opened, however the account's read marker moves meanwhile.

use std::{ops::Range, sync::Arc};

use ferrune_core::{
    Command, Event, Jump, Landing,
    vm::{Pagination, TimelineRow},
};
use ferrune_l10n::{tr, trn};
use imbl::Vector;
use rune::{Beat, Color, Cursor, El, Key, KeyEvent, Mods, ScrollPos, Sequence, Tx, VisibleRows, WheelCurve, el, icon, row, text};

use crate::{
    app::{Phase, RoomView, State, event},
    desktop::Preferences,
    icons,
    theme::{Theme, font},
    ui::{
        composer, message, room, threads,
        widgets::{badge, icon_button},
    },
};

/// How far an arrow key scrolls the messages, in points.
const LINE: f32 = 50.0;

/// Load a page when fewer rows than this are there to begin with.
const FILL: usize = 30;

/// A view's place in its room's history. A thread's view uses only the landing and highlight.
#[derive(Default)]
pub struct Navigation {
    /// The engine's timeline the rows belong to; 0 before the first.
    generation: u64,
    /// The rows are history around an event, not the newest messages.
    pub detached: bool,
    /// Loading newer messages into that history.
    pub newer: Pagination,
    /// A jump is under way.
    pub loading: bool,
    /// Where to scroll once its row is there.
    landing: Option<Landing>,
    highlight: Option<Highlight>,
    unread: Unread,
    /// The last event marked as fully read, as [`Event::ReadMarker`] names it.
    read_marker: Option<Arc<str>>,
    /// The row the divider is drawn above.
    divider: Option<usize>,
    /// Rows on screen, the first and last perhaps only partly.
    visible: Range<usize>,
    /// The first of them is cut off at the top.
    cut_off: bool,
    /// The last event a receipt was sent for, and whether the read marker moved there too.
    marked: Option<(Arc<str>, bool)>,
}

/// The event a jump went to, marked until it has left the screen.
struct Highlight {
    event: Arc<str>,
    /// Restarts the flash when the same event is jumped to again.
    flash: u64,
    shown: bool,
}

/// Where the unread messages begin.
#[derive(Clone, Debug, Default, PartialEq)]
enum Unread {
    /// The rows don't reach back to the read marker yet.
    #[default]
    Unknown,
    None,
    /// From this event on; `seen` once its divider was on screen.
    From { event: Arc<str>, seen: bool },
}

/// Opens `room` with `event` in view, loading the history around it when needed.
pub fn to_event(s: &mut State, room: Arc<str>, event: Arc<str>, tx: &mut Tx) {
    s.open_room(room.clone(), tx);
    let Some(view) = s.room_mut().filter(|view| view.id == room) else { return };
    // A jump under way would still land later; the engine replaces it with this one.
    if !view.nav.loading && index_of(&view.items, &event).is_some() {
        view.nav.landing = Some(Landing::Event { event, highlight: true });
        settle(view, true, tx);
        return;
    }
    view.nav.loading = true;
    s.send(Command::JumpTo { room, event });
}

/// Shows the message a reply in view `id` (the open room, or its thread) answers.
pub fn to_reply(s: &mut State, id: &str, event: Arc<str>, tx: &mut Tx) {
    if let Some(thread) = s.view_mut(id).filter(|view| view.is_thread)
        && index_of(&thread.items, &event).is_some()
    {
        thread.nav.landing = Some(Landing::Event { event, highlight: true });
        settle(thread, true, tx);
        return;
    }
    if let Some(room) = s.room_mut().map(|room| room.id.clone()) {
        to_event(s, room, event, tx);
    }
}

/// Goes to the first unread message, loading the history around it when needed.
fn to_unread(s: &mut State, tx: &mut Tx) {
    let Some(view) = s.room_mut() else { return };
    if view.nav.divider.is_some() {
        view.nav.landing = Some(Landing::FirstUnread);
        settle(view, true, tx);
    } else {
        view.nav.loading = true;
        s.send(Command::JumpToUnread);
    }
}

/// Goes to the newest message, giving up a jump under way.
fn to_latest(s: &mut State, tx: &mut Tx) {
    let Some(view) = s.room_mut() else { return };
    let (detached, loading) = (view.nav.detached, std::mem::take(&mut view.nav.loading));
    if detached || loading {
        s.send(Command::JumpToLatest);
    }
    if !detached {
        tx.scroll_to_bottom("timeline");
    }
}

/// "Mark as read": forgets the first unread message without going there.
fn dismiss_unread(s: &mut State) {
    let Some(view) = s.room_mut() else { return };
    view.nav.unread = Unread::None;
    view.nav.divider = None;
    view.version += 1;
    if let Some(last) = last_event(&view.items) {
        view.nav.marked = Some((last, true));
    }
    s.send(Command::MarkFullyRead);
}

/// Folds what the engine reports about the open room's timeline into its view.
pub fn apply(s: &mut State, event: Event, tx: &mut Tx) {
    let current = |s: &mut State, room: &str, generation: u64| -> bool {
        s.room_mut().is_some_and(|view| *view.id == *room && view.nav.generation == generation)
    };
    match event {
        Event::TimelineOpened { room, generation, live, landing, read_marker, rows } => {
            let Some(view) = s.room_mut().filter(|view| view.id == room && view.nav.generation < generation) else { return };
            view.items = rows;
            view.pagination = Pagination::Idle;
            view.hover = None;
            view.menu = None;
            view.receipts_hover = None;
            // Where the new rows are scrolled to is only known once they are laid out.
            view.at_bottom = live && landing == Landing::Latest;
            view.nav = Navigation {
                generation,
                detached: !live,
                // A jump into a room that wasn't open yet begins once the room is.
                loading: view.nav.loading && view.nav.generation == 0,
                landing: Some(landing),
                read_marker,
                unread: std::mem::take(&mut view.nav.unread),
                marked: view.nav.marked.take(),
                ..Navigation::default()
            };
            changed(s, tx);
        }
        Event::Timeline { room, generation, diffs } if current(s, &room, generation) => {
            if let Some(view) = s.room_mut() {
                diffs.into_iter().for_each(|diff| diff.apply(&mut view.items));
            }
            changed(s, tx);
        }
        Event::ReadMarker { room, generation, event } if current(s, &room, generation) => {
            if let Some(view) = s.room_mut() {
                view.nav.read_marker = event;
            }
            changed(s, tx);
        }
        Event::Pagination { room, generation, state } if current(s, &room, generation) => {
            if let Some(view) = s.room_mut() {
                view.pagination = state;
            }
        }
        Event::PaginationNewer { room, generation, state } if current(s, &room, generation) => {
            if let Some(view) = s.room_mut() {
                view.nav.newer = state;
            }
            continue_live(s);
        }
        Event::PageLoaded { room, generation, newer } if current(s, &room, generation) => {
            if let Some(view) = s.room_mut() {
                // The live timeline's own word of it may take a moment longer.
                let state = if newer { &mut view.nav.newer } else { &mut view.pagination };
                if *state == Pagination::Loading {
                    *state = Pagination::Idle;
                }
            }
            // A page with nothing to show scrolls nothing, so nothing else would ask for more.
            tx.read_scroll_offset("timeline", |s: &mut State, pos, _| {
                if let Some(pos) = pos {
                    room::page_near_edges(s, pos);
                }
            });
        }
        Event::Jumped { room, jump } => {
            let Some(view) = s.room_mut().filter(|view| view.id == room) else { return };
            view.nav.loading = false;
            match jump {
                Jump::Here(landing) => {
                    view.nav.landing = Some(landing);
                    settle(view, false, tx);
                }
                Jump::Thread { root, event } => {
                    threads::open(s, root, tx);
                    if let Some(thread) = s.room_mut().and_then(|room| room.right.thread.as_deref_mut()) {
                        thread.nav.landing = Some(Landing::Event { event, highlight: true });
                    }
                    settle_thread(s, tx);
                }
                Jump::Failed(why) => {
                    if view.nav.newer == Pagination::Loading {
                        // Reading on from the end of history failed; scrolling there tries again.
                        view.nav.newer = Pagination::Idle;
                    }
                    s.toast(tr!("Couldn't show the message: {why}", why), true);
                }
            }
        }
        _ => {}
    }
}

/// The room view's rows, or what is known about them, changed.
fn changed(s: &mut State, tx: &mut Tx) {
    let State { phase: Phase::Session(session), desktop, .. } = s else { return };
    let Some(view) = &mut session.room else { return };
    view.version += 1;
    locate_unread(view, desktop.focused(), &desktop.prefs);
    settle(view, false, tx);
    if view.items.len() < FILL && view.pagination == Pagination::Idle {
        s.send(Command::Paginate);
    }
    catch_up(s);
}

/// Works out where the unread messages begin, and which row that is now.
fn locate_unread(view: &mut RoomView, focused: bool, prefs: &Preferences) {
    let following = focused && follows(view);
    let nav = &mut view.nav;
    let marker = nav.read_marker.as_ref().and_then(|marker| index_of(&view.items, marker));
    let first = marker.and_then(|at| {
        let mut later = view.items.iter().skip(at + 1).filter_map(|row| event(row));
        let unread = later.find(|event| !event.own && message::state_visible(prefs, event));
        unread.and_then(|event| event.event_id.clone())
    });
    // The marker only moves once the server confirms: until then messages already marked still
    // follow it.
    let unmarked = |first: &str| {
        let marked = nav.marked.as_ref().and_then(|(event, _)| index_of(&view.items, event));
        marked.is_none_or(|marked| index_of(&view.items, first).is_some_and(|first| first > marked))
    };
    let begin = match (&nav.unread, first) {
        (Unread::Unknown, Some(first)) => Some(first),
        (Unread::Unknown, None) => {
            // With the whole room loaded, the marker is on a message this account can't see.
            if marker.is_some() || (view.pagination == Pagination::ReachedStart && !view.items.is_empty()) {
                nav.unread = Unread::None;
            }
            None
        }
        // Messages arriving under the user's eyes are read at once.
        (Unread::None, Some(first)) => (!following && unmarked(&first)).then_some(first),
        // A divider stays put, unless missing messages turned up before it, or the user has
        // read past it and gone away since.
        (Unread::From { event, seen }, Some(first)) => {
            let missed = index_of(&view.items, &first) < index_of(&view.items, event);
            (missed || (*seen && !focused && first != *event && unmarked(&first))).then_some(first)
        }
        (_, None) => None,
    };
    if let Some(event) = begin {
        nav.unread = Unread::From { event, seen: false };
    }
    nav.divider = match &nav.unread {
        Unread::From { event, .. } => index_of(&view.items, event),
        _ => None,
    };
}

/// Scrolls to where the view is headed once the row is there. `glide` when the user can see
/// where from; new rows show at the place at once.
fn settle(view: &mut RoomView, glide: bool, tx: &mut Tx) {
    let scope = if view.is_thread { "thread-timeline" } else { "timeline" };
    let index = match &view.nav.landing {
        None => return,
        Some(Landing::Latest) => {
            view.nav.landing = None;
            return tx.scroll_to_bottom_instant(scope);
        }
        Some(Landing::Event { event, .. }) => index_of(&view.items, event),
        // With no unread message after it, the last read one is as near as it gets.
        Some(Landing::FirstUnread) => {
            view.nav.divider.or_else(|| index_of(&view.items, view.nav.read_marker.as_deref()?))
        }
    };
    let Some(found) = index.and_then(|index| event(&view.items[index])) else { return };
    if glide {
        tx.scroll_center_in(scope, found.id.as_ref());
    } else {
        tx.scroll_center_in_instant(scope, found.id.as_ref());
    }
    if let Some(Landing::Event { event, highlight: true }) = view.nav.landing.take() {
        let flash = view.nav.highlight.as_ref().map_or(0, |last| last.flash + 1);
        view.nav.highlight = Some(Highlight { event, flash, shown: false });
        view.version += 1;
    }
}

/// Goes on towards the event the open thread is headed for, loading more of the thread if it
/// isn't there yet.
pub fn settle_thread(s: &mut State, tx: &mut Tx) {
    let Some(thread) = s.room_mut().and_then(|room| room.right.thread.as_deref_mut()) else { return };
    settle(thread, false, tx);
    if thread.nav.landing.is_some() && !thread.items.is_empty() && thread.pagination == Pagination::Idle {
        thread.pagination = Pagination::Loading;
        s.send(Command::Thread(Box::new(Command::Paginate)));
    }
}

/// The view shows the newest messages and keeps up with them.
fn follows(view: &RoomView) -> bool {
    view.at_bottom && !view.nav.detached
}

/// Marks what the user is looking at as read: when the newest message comes into view, or the
/// window comes to the front with it in view. The read marker stays behind while the first
/// unread message hasn't been seen, so that it can still be found on the next visit.
fn catch_up(s: &mut State) {
    let focused = s.desktop.focused();
    let Some(view) = s.room_mut().filter(|view| focused && follows(view)) else { return };
    let fully = match &view.nav.unread {
        Unread::Unknown => view.nav.read_marker.is_none(),
        Unread::None => true,
        Unread::From { seen, .. } => *seen,
    };
    let mark = last_event(&view.items).map(|last| (last, fully));
    if mark.is_none() || view.nav.marked == mark {
        return;
    }
    view.nav.marked = mark;
    s.send(if fully { Command::MarkFullyRead } else { Command::MarkRead });
}

/// History read to its end goes on in the live timeline.
fn continue_live(s: &mut State) {
    let Some(view) = s.room_mut() else { return };
    if view.nav.detached && view.at_bottom && view.nav.newer == Pagination::ReachedStart {
        // Answered with another timeline, or with a jump to one.
        view.nav.newer = Pagination::Loading;
        s.send(Command::ContinueLive);
    }
}

/// The room was scrolled; `pos` has already gone into the view.
pub fn on_scroll(s: &mut State) {
    continue_live(s);
    catch_up(s);
}

/// Up and Down glide through the messages while nothing is being typed: the thread's with the
/// pointer over one of them, else the room's.
pub fn on_key(s: &State, key: &KeyEvent, tx: &mut Tx) -> bool {
    let by = match key.key {
        Key::Up => -LINE,
        Key::Down => LINE,
        _ => return false,
    };
    // Focus outside the shell is in something open over it.
    let covered = tx.focused_path().is_some_and(|path| !path.split('/').any(|part| part == "shell"));
    if key.mods != Mods::default() || tx.text_focused() || covered {
        return false;
    }
    let Some(room) = s.session().and_then(|s| s.room.as_ref()) else { return false };
    let in_thread = room.right.thread.as_ref().is_some_and(|thread| thread.hover.is_some());
    let timeline = composer::key(in_thread, "timeline");
    tx.read_scroll_offset(timeline.clone(), move |_: &mut State, pos: Option<ScrollPos>, tx: &mut Tx| {
        if let Some(pos) = pos {
            tx.scroll_to_with_hand(timeline, 0.0, pos.offset[1] + by, WheelCurve::FAST_START_SPRING);
        }
    });
    true
}

/// The window came to the front, or left it.
pub fn on_focus(s: &mut State) {
    let focused = s.desktop.focused();
    if let Some(view) = s.room_mut().filter(|_| focused) {
        see_divider(view);
    }
    catch_up(s);
}

/// The room's rows on screen changed; whether the view draws differently for it.
pub fn on_visible_rows(s: &mut State, rows: &VisibleRows) -> bool {
    let focused = s.desktop.focused();
    let Some(view) = s.room_mut() else { return false };
    let before = offers_unread(view);
    view.nav.visible = rows.overlapping.clone();
    view.nav.cut_off = !rows.fully_visible.contains(&rows.overlapping.start);
    if focused {
        see_divider(view);
    }
    let after = offers_unread(view);
    let redraw = leave_highlight(view, &rows.overlapping);
    catch_up(s);
    redraw || before != after
}

/// Like [`on_visible_rows`], for the open thread.
pub fn on_visible_thread_rows(s: &mut State, rows: &VisibleRows) -> bool {
    let thread = s.room_mut().and_then(|room| room.right.thread.as_deref_mut());
    thread.is_some_and(|thread| leave_highlight(thread, &rows.overlapping))
}

/// Notes that the user has seen the divider, if it is on screen. It is at the top of its row, so
/// a row cut off at the top hides it.
fn see_divider(view: &mut RoomView) {
    let Navigation { divider: Some(at), visible, cut_off, unread: Unread::From { seen, .. }, .. } = &mut view.nav else { return };
    if visible.contains(at) && !(*cut_off && *at == visible.start) {
        *seen = true;
    }
}

/// Takes the highlight away once its event has been on screen and left; whether it did.
fn leave_highlight(view: &mut RoomView, visible: &Range<usize>) -> bool {
    let Some(highlight) = &mut view.nav.highlight else { return false };
    if index_of(&view.items, &highlight.event).is_some_and(|at| visible.contains(&at)) {
        highlight.shown = true;
        return false;
    }
    if !highlight.shown {
        return false;
    }
    view.nav.highlight = None;
    view.version += 1;
    true
}

/// Whether unread messages begin above what is on screen, or before what is loaded.
fn offers_unread(view: &RoomView) -> bool {
    let nav = &view.nav;
    if nav.detached || nav.loading {
        return false;
    }
    match &nav.unread {
        Unread::None => false,
        Unread::From { seen, .. } => !seen && nav.divider.is_none_or(|at| at <= nav.visible.start),
        Unread::Unknown => {
            nav.read_marker.is_some() && view.items.len() >= FILL && view.pagination != Pagination::ReachedStart
        }
    }
}

fn index_of(items: &Vector<Arc<TimelineRow>>, id: &str) -> Option<usize> {
    items.iter().rposition(|row| event(row).is_some_and(|event| event.event_id.as_deref() == Some(id)))
}

fn last_event(items: &Vector<Arc<TimelineRow>>) -> Option<Arc<str>> {
    items.iter().rev().find_map(|row| event(row)?.event_id.clone())
}

/// Whether row `index` has the "New messages" divider above it.
pub fn starts_unread(view: &RoomView, index: usize) -> bool {
    view.nav.divider == Some(index)
}

/// The flash behind the event a jump went to: Element's selected-event colours, fading out.
pub fn highlight(t: &Theme, view: &RoomView, event_id: Option<&str>) -> Option<El> {
    static FLASH: [Beat; 3] = [Beat::new(0.0), Beat::new(2.0), Beat::new(3.0).opacity(0.0)];
    let highlight = view.nav.highlight.as_ref().filter(|highlight| Some(&*highlight.event) == event_id)?;
    Some(
        el().key(format!("jump-highlight-{}", highlight.flash))
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(t.bg_accent.alpha(if t.dark { 0.25 } else { 0.12 }))
            .border_sides([0.0, 0.0, 0.0, 4.0], t.bg_accent)
            .sequence(Sequence::new(&FLASH)),
    )
}

/// What floats over the top of the timeline: the way to the first unread message, or word that
/// a jump is loading.
pub fn top_bar(t: &Theme, view: &RoomView) -> Option<El> {
    let content = if view.nav.loading {
        status_pill(t, tr!("Loading message…")).key("jump-loading")
    } else if offers_unread(view) {
        pill(t)
            .key("unread-bar")
            .pr(4.0)
            .gap(4.0)
            .child(
                row()
                    .key("jump-to-unread")
                    .role("button")
                    .label(tr!("Jump to first unread message"))
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .h(34.0)
                    .pl(12.0)
                    .pr(8.0)
                    .gap(6.0)
                    .center_y()
                    .radius(17.0)
                    .hover_fill(t.bg_tertiary_hovered)
                    .child(icon(&icons::ARROW_UP, 18.0).color(t.icon_primary))
                    .child(text(tr!("Jump to first unread")).font(font::BODY_SM_SEMI).color(t.text_primary))
                    .on_press(to_unread),
            )
            .child(icon_button(t, "dismiss-unread", &icons::CLOSE, tr!("Mark as read"), 28.0).on_press(dismiss_unread))
    } else {
        return None;
    };
    Some(row().key("timeline-top-bar").absolute(0.0, 12.0).w_full().center().child(content))
}

/// Word that newer messages are loading, floating over the end of the history on show.
pub fn newer_loading(t: &Theme, view: &RoomView) -> Option<El> {
    let loading = view.nav.detached && view.nav.newer == Pagination::Loading;
    loading.then(|| {
        row()
            .key("newer-loading")
            .pin(Some(0.0), None, Some(0.0), Some(16.0))
            .center()
            .child(status_pill(t, tr!("Loading newer messages…")))
    })
}

fn pill(t: &Theme) -> El {
    row()
        .h(36.0)
        .center_y()
        .radius(18.0)
        .fill(t.bg_canvas)
        .border(1.0, t.border_interactive_secondary)
        .shadow(2.0, 8.0, Color::BLACK.alpha(0.12))
}

fn status_pill(t: &Theme, line: &str) -> El {
    pill(t).role("status").px(16.0).child(text(line).font(font::BODY_SM_MEDIUM).color(t.text_secondary))
}

/// Element's "jump to latest" button, with the number of messages that arrived below.
pub fn latest_button(t: &Theme, view: &RoomView) -> Option<El> {
    if view.at_bottom && !view.nav.detached {
        return None;
    }
    let (unread, mentions) = view.details.as_ref().map_or((0, 0), |d| (d.unread_messages, d.unread_mentions));
    let label = match (unread, mentions) {
        (0, _) => tr!("Jump to latest message").to_owned(),
        (n, 0) => trn!("Jump to latest message, {n} unread message", "Jump to latest message, {n} unread messages", n),
        (unread, n) => trn!("Jump to latest message, {unread} unread, {n} mention", "Jump to latest message, {unread} unread, {n} mentions", n, unread),
    };
    let mut button = el()
        .key("jump-to-latest")
        .role("button")
        .label(label.as_str())
        .help(label.as_str())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .pin(None, None, Some(24.0), Some(16.0))
        .size(40.0, 40.0)
        .radius(20.0)
        .center()
        .fill(t.bg_canvas)
        .border(1.0, t.border_interactive_secondary)
        .shadow(2.0, 8.0, Color::BLACK.alpha(0.12))
        .child(icon(&icons::ARROW_DOWN, 20.0).color(t.icon_primary))
        .on_press(to_latest);
    if unread > 0 {
        button = button.child(row().absolute(-10.0, -12.0).w(60.0).center().child(badge(t, unread, mentions > 0)));
    }
    Some(button)
}

/// The room of the `home` scene with a longer history, as the engine reports it.
pub mod scenes {
    use ferrune_core::vm::EventRow;

    use super::*;
    use crate::ui::scenes::{home, message};

    pub const ROOM: &str = "!design:example.org";

    /// Messages `range` of a conversation, message `n` with the ID `$m{n}`.
    pub fn rows(range: Range<usize>) -> Vector<Arc<TimelineRow>> {
        const LINES: [&str; 4] = [
            "Did anyone look at the contrast of the selected chip?",
            "Yes, it passes in light mode. Dark mode is a bit low.",
            "I'll bump it by one step and post a screenshot.",
            "Thanks! That one has bothered me for a while.",
        ];
        range
            .map(|n| {
                let (user, name) = [("@bob:example.org", "Bob"), ("@carol:example.org", "Carol")][n / 2 % 2];
                let row: EventRow = message(&format!("m{n}"), user, name, 200 - n as i64, LINES[n % LINES.len()]);
                Arc::new(TimelineRow::Event(Box::new(row)))
            })
            .collect()
    }

    pub fn opened(generation: u64, live: bool, landing: Landing, read: Option<usize>, rows: Vector<Arc<TimelineRow>>) -> Event {
        let read_marker = read.map(|n| Arc::from(format!("$m{n}")));
        Event::TimelineOpened { room: ROOM.into(), generation, live, landing, read_marker, rows }
    }

    fn details(s: &mut State, unread: u64, mentions: u64) {
        if let Some(details) = s.room_mut().and_then(|view| view.details.as_mut()) {
            (details.unread_messages, details.unread_mentions) = (unread, mentions);
        }
    }

    /// The room just opened, its last `unread` messages new.
    pub fn unread(s: &mut State, unread: usize) {
        home(s);
        let read = 99 - unread;
        apply(s, opened(1, true, Landing::Latest, Some(read), rows(0..100)), &mut Tx::default());
    }

    /// History around message 40, which a link led to, with new messages waiting below.
    pub fn history(s: &mut State) {
        home(s);
        details(s, 12, 1);
        let landing = Landing::Event { event: "$m40".into(), highlight: true };
        apply(s, opened(1, false, landing, None, rows(36..60)), &mut Tx::default());
    }
}

#[cfg(test)]
mod tests {
    use ferrune_core::{
        VectorDiff,
        vm::{Content, EventRow, StateKind},
    };
    use rune::{App, AppSpec, Env, Runtime, a11y::Action, prefs::Prefs};

    use super::{
        scenes::{ROOM, opened, rows},
        *,
    };
    use crate::{desktop::Desktop, ui};

    /// The Design room as `setup` leaves it, laid out.
    fn room(setup: impl FnOnce(&mut State)) -> Runtime<State> {
        let mut state = State::new(None, Desktop::new(Prefs::memory(), "logs".into()));
        ui::scenes::home(&mut state);
        setup(&mut state);
        let mut rt = Runtime::new(state, ui::view, (1280.0, 820.0), Env { system_dark: false, scale: 1.0 });
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..600 {
            if !rt.frame(1.0 / 60.0) {
                return;
            }
        }
        panic!("the view never came to rest");
    }

    /// The app, keys included, on `scene` with a long conversation in its room.
    fn app(scene: &str) -> Runtime<State> {
        let spec = AppSpec {
            on_key: Some(ui::on_key),
            ..AppSpec::new("Ferrune", (1280.0, 820.0), || State::new(None, Desktop::new(Prefs::memory(), "logs".into())), ui::view)
        };
        let mut rt = App::new(spec).headless_runtime((1280.0, 820.0), Env::default());
        ui::scenes::SCENES.iter().find(|(name, _)| *name == scene).expect("a scene").1(&mut rt.state);
        rt.update(|s, tx| s.apply(opened(1, true, Landing::Latest, None, rows(0..100)), tx));
        settle(&mut rt);
        rt
    }

    /// How far `key` moves the messages up the screen.
    fn scrolled(rt: &mut Runtime<State>, key: Key) -> f32 {
        let top = |rt: &Runtime<State>| span(rt, "m94").expect("on screen").0;
        let before = top(rt);
        rt.key(key.into());
        settle(rt);
        before - top(rt)
    }

    #[test]
    fn arrows_scroll_the_messages_unless_typing() {
        let mut rt = app("home");
        let near = |by: f32, lines: f32| assert!((by - lines * LINE).abs() < 1.0, "{by} is not {lines} lines");
        near(scrolled(&mut rt, Key::Up), -1.0);
        near(scrolled(&mut rt, Key::Up), -1.0);
        near(scrolled(&mut rt, Key::Down), 1.0);
        near(scrolled(&mut rt, Key::Down), 1.0);
        near(scrolled(&mut rt, Key::Down), 0.0);

        // Held down, it moves on every frame and stops soon after.
        let top = |rt: &Runtime<State>| span(rt, "m94").expect("on screen").0;
        let from = top(&rt);
        let mut last = from;
        for frame in 0..24 {
            if frame % 2 == 0 {
                rt.key(Key::Up.into());
            }
            rt.frame(1.0 / 60.0);
            let now = top(&rt);
            assert!(frame == 0 || (now > last && now - last < LINE / 2.0), "frame {frame}: {last} to {now}");
            last = now;
        }
        assert!(last - from > 2.0 * LINE, "{from} to {last}");
        settle(&mut rt);
        assert!(top(&rt) - last <= LINE, "{last} to {}", top(&rt));

        assert!(rt.accessibility_action("composer", Action::Focus, None));
        rt.key(Key::Text("a".into()).into());
        settle(&mut rt);
        near(scrolled(&mut rt, Key::Up), 0.0);
    }

    #[test]
    fn arrows_leave_the_messages_behind_an_open_dialog_or_menu() {
        for scene in ["settings-account", "lightbox", "account-menu", "message-forward", "create-room"] {
            assert_eq!(scrolled(&mut app(scene), Key::Up), 0.0, "{scene}");
        }
        let mut rt = app("home");
        rt.update(|s: &mut State, tx| ui::emoji_picker::open(s, ui::emoji_picker::Target::Composer { view: ROOM.into(), thread: false }, tx));
        settle(&mut rt);
        assert_eq!(scrolled(&mut rt, Key::Up), 0.0, "the emoji picker");
        let mut rt = app("home");
        rt.update(|s: &mut State, _| ui::message_menu::open_menu(s, ROOM, "m98", None));
        settle(&mut rt);
        assert_eq!(scrolled(&mut rt, Key::Up), 0.0, "the message menu");
    }

    fn report(rt: &mut Runtime<State>, event: Event) {
        rt.update(|s, tx| s.apply(event, tx));
        settle(rt);
    }

    fn arrive(rt: &mut Runtime<State>, generation: u64, range: Range<usize>) {
        let diffs = vec![VectorDiff::Append { values: rows(range) }];
        report(rt, Event::Timeline { room: ROOM.into(), generation, diffs });
    }

    fn view(rt: &Runtime<State>) -> &RoomView {
        rt.state.session().and_then(|s| s.room.as_ref()).expect("home opens a room")
    }

    /// Where the element `key` is drawn, if it is on screen: its top and bottom.
    fn span(rt: &Runtime<State>, key: &str) -> Option<(f32, f32)> {
        let rect = |key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect);
        let (list, found) = (rect("timeline")?, rect(key)?);
        let (top, bottom) = (found[1], found[1] + found[3]);
        (bottom > list[1] && top < list[1] + list[3]).then_some((top - list[1], bottom - list[1]))
    }

    fn centred(rt: &Runtime<State>, key: &str) -> bool {
        let height = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("timeline")).expect("the message list").rect[3];
        span(rt, key).is_some_and(|(top, bottom)| ((top + bottom) / 2.0 - height / 2.0).abs() < 40.0)
    }

    /// The event the divider is drawn above.
    fn divider(rt: &Runtime<State>) -> Option<String> {
        let view = view(rt);
        let at = (0..view.items.len()).find(|&at| starts_unread(view, at))?;
        event(&view.items[at]).map(|event| event.id.to_string())
    }

    fn shows(rt: &Runtime<State>, key: &str) -> bool {
        rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        assert!(rt.accessibility_action(key, Action::Click, None), "{key} can be pressed");
        settle(rt);
    }

    #[test]
    fn divider_stays_put_when_the_read_marker_moves() {
        let mut rt = room(|s| scenes::unread(s, 6));
        assert_eq!(divider(&rt).as_deref(), Some("m94"));
        assert!(!shows(&rt, "unread-bar"), "the first unread message is on screen");
        assert_eq!(view(&rt).nav.marked, Some(("$m99".into(), true)), "all of them have been seen");

        // The server confirms, and new messages follow.
        report(&mut rt, Event::ReadMarker { room: ROOM.into(), generation: 1, event: Some("$m99".into()) });
        arrive(&mut rt, 1, 100..102);
        assert_eq!(divider(&rt).as_deref(), Some("m94"));
        assert!(span(&rt, "m101").is_some(), "the list follows the newest message");
    }

    #[test]
    fn divider_goes_before_unread_messages_loaded_later() {
        // Only the newest of the unread messages came with the sync; the rest gets loaded.
        let mut rt = room(|s| apply(s, opened(1, true, Landing::Latest, Some(10), rows(16..17)), &mut Tx::default()));
        assert_eq!(divider(&rt), None);
        let mut values = rows(0..16);
        // The SDK's marker row ends up here when the gap before m16 is filled in.
        values.push_back(Arc::new(TimelineRow::ReadMarker));
        values.append(rows(16..17));
        report(&mut rt, Event::Timeline { room: ROOM.into(), generation: 1, diffs: vec![VectorDiff::Reset { values }] });
        assert_eq!(divider(&rt).as_deref(), Some("m11"));
    }

    #[test]
    fn divider_moves_up_to_unread_messages_that_were_missing() {
        let mut values = rows(0..11);
        values.append(rows(16..17));
        let mut rt = room(|s| apply(s, opened(1, true, Landing::Latest, Some(10), values), &mut Tx::default()));
        assert_eq!(divider(&rt).as_deref(), Some("m16"));
        let diffs = rows(11..16).into_iter().enumerate().map(|(n, value)| VectorDiff::Insert { index: 11 + n, value }).collect();
        report(&mut rt, Event::Timeline { room: ROOM.into(), generation: 1, diffs });
        assert_eq!(divider(&rt).as_deref(), Some("m11"));
    }

    #[test]
    fn messages_read_as_they_arrive_get_no_divider() {
        let mut rt = room(|s| apply(s, opened(1, true, Landing::Latest, Some(99), rows(0..100)), &mut Tx::default()));
        assert_eq!(divider(&rt), None);
        // The marker stays before them until the server has heard they are read.
        arrive(&mut rt, 1, 100..101);
        assert_eq!(divider(&rt), None);
        assert_eq!(view(&rt).nav.marked, Some(("$m100".into(), true)));
    }

    #[test]
    fn messages_arriving_while_away_get_a_divider() {
        let mut rt = room(|s| apply(s, opened(1, true, Landing::Latest, Some(99), rows(0..100)), &mut Tx::default()));
        rt.update(|s, tx| crate::desktop::on_focus(s, false, tx));
        arrive(&mut rt, 1, 100..102);
        assert_eq!(divider(&rt).as_deref(), Some("m100"));
        assert_eq!(view(&rt).nav.marked, Some(("$m99".into(), true)), "nobody has read them");
        rt.update(|s, tx| crate::desktop::on_focus(s, true, tx));
        assert_eq!(view(&rt).nav.marked, Some(("$m101".into(), true)));
        assert_eq!(divider(&rt).as_deref(), Some("m100"));
    }

    #[test]
    fn unread_pill_leads_to_the_divider() {
        let mut rt = room(|s| scenes::unread(s, 60));
        assert!(shows(&rt, "unread-bar"));
        assert_eq!(view(&rt).nav.marked, Some(("$m99".into(), false)), "the marker waits until the user has been there");
        press(&mut rt, "jump-to-unread");
        assert!(centred(&rt, "m40"));
        assert!(!shows(&rt, "unread-bar"));
        press(&mut rt, "jump-to-latest");
        assert!(span(&rt, "m99").is_some());
        assert!(!shows(&rt, "unread-bar"), "it has served its purpose");
        assert_eq!(view(&rt).nav.marked, Some(("$m99".into(), true)));
    }

    #[test]
    fn unread_pill_reaches_messages_that_are_not_loaded() {
        // Read up to message 10, which the live timeline doesn't reach back to.
        let mut rt = room(|s| apply(s, opened(1, true, Landing::Latest, Some(10), rows(50..100)), &mut Tx::default()));
        assert_eq!(divider(&rt), None);
        press(&mut rt, "jump-to-unread");
        assert!(shows(&rt, "jump-loading"));
        report(&mut rt, opened(2, false, Landing::FirstUnread, Some(10), rows(0..40)));
        assert_eq!(divider(&rt).as_deref(), Some("m11"));
        assert!(span(&rt, "m11").is_some());
        assert!(!shows(&rt, "jump-loading"));
    }

    #[test]
    fn dismissing_the_unread_pill_marks_the_room_read() {
        let mut rt = room(|s| scenes::unread(s, 60));
        press(&mut rt, "dismiss-unread");
        assert!(!shows(&rt, "unread-bar"));
        assert_eq!(divider(&rt), None);
        assert_eq!(view(&rt).nav.marked, Some(("$m99".into(), true)));
    }

    #[test]
    fn jump_to_a_loaded_event_scrolls_and_highlights() {
        let mut rt = room(|s| scenes::unread(s, 1));
        rt.update(|s, tx| to_event(s, ROOM.into(), "$m30".into(), tx));
        settle(&mut rt);
        assert!(centred(&rt, "m30"));
        assert!(shows(&rt, "jump-highlight-0"));
        assert!(!view(&rt).nav.loading, "nothing to load");
        press(&mut rt, "jump-to-latest");
        assert!(view(&rt).nav.highlight.is_none(), "scrolling back doesn't flash it again");
    }

    #[test]
    fn rows_of_an_earlier_timeline_never_mix_in() {
        let mut rt = room(|s| scenes::unread(s, 1));
        rt.update(|s, tx| to_event(s, ROOM.into(), "$m240".into(), tx));
        settle(&mut rt);
        assert!(shows(&rt, "jump-loading"));
        let landing = Landing::Event { event: "$m240".into(), highlight: true };
        report(&mut rt, opened(2, false, landing, None, rows(220..260)));
        assert!(centred(&rt, "m240"));
        assert!(shows(&rt, "jump-to-latest"));

        arrive(&mut rt, 1, 100..103);
        report(&mut rt, opened(1, true, Landing::Latest, None, rows(0..5)));
        let ids = view(&rt).items.iter().filter_map(|row| event(row)).map(|e| e.id.to_string());
        assert!(ids.eq((220..260).map(|n| format!("m{n}"))), "only the rows of the jump's timeline");
        assert!(centred(&rt, "m240"));
    }

    #[test]
    fn newer_messages_load_below_without_moving_the_reader() {
        let landing = Landing::Event { event: "$m40".into(), highlight: true };
        let mut rt = room(|_| {});
        report(&mut rt, opened(1, false, landing, None, rows(20..60)));
        assert!(centred(&rt, "m40"));
        let before = span(&rt, "m40").expect("the event is on screen");
        arrive(&mut rt, 1, 60..100);
        let after = span(&rt, "m40").expect("the event is still on screen");
        assert!((before.0 - after.0).abs() < 1.0, "{before:?} became {after:?}");
        let marked = view(&rt).nav.marked.as_ref().map(|(event, _)| &**event);
        assert_eq!(marked, Some("$e5"), "reading history doesn't mark anything read");
    }

    #[test]
    fn a_page_with_nothing_to_show_leads_to_the_next() {
        let mut rt = room(|_| {});
        let landing = Landing::Event { event: "$m22".into(), highlight: true };
        report(&mut rt, opened(1, false, landing, None, rows(20..100)));
        assert_eq!(view(&rt).pagination, Pagination::Loading, "close to the start");
        for _ in 0..2 {
            report(&mut rt, Event::Pagination { room: ROOM.into(), generation: 1, state: Pagination::Idle });
            report(&mut rt, Event::PageLoaded { room: ROOM.into(), generation: 1, newer: false });
            assert_eq!(view(&rt).pagination, Pagination::Loading, "the next page is on its way");
        }
        assert_eq!(view(&rt).nav.newer, Pagination::Idle, "the end is far away");
    }

    #[test]
    fn hidden_events_neither_get_a_divider_nor_split_it_from_a_group() {
        let joined = |n: usize| {
            let content = Content::State { text: "Dave joined the room".into(), kind: StateKind::Membership };
            let row = ui::scenes::message(&format!("s{n}"), "@dave:example.org", "Dave", 1, "");
            Arc::new(TimelineRow::Event(Box::new(EventRow { content, ..row })))
        };
        let open = |values: Vector<Arc<TimelineRow>>| {
            room(|s| {
                s.desktop.prefs.show_join_leave = false;
                apply(s, opened(1, true, Landing::Latest, Some(93), values), &mut Tx::default());
            })
        };
        let mut values = rows(0..94);
        values.push_back(joined(1));
        assert_eq!(divider(&open(values.clone())), None, "nothing to see there");
        values.append(rows(94..96));
        assert_eq!(divider(&open(values)).as_deref(), Some("m94"));
    }

    #[test]
    fn returning_to_the_live_timeline_shows_what_arrived() {
        let mut rt = room(|_| {});
        rt.update(|s, _| scenes::history(s));
        settle(&mut rt);
        assert!(shows(&rt, "jump-to-latest"));
        report(&mut rt, opened(2, true, Landing::Latest, Some(102), rows(0..103)));
        assert!(span(&rt, "m102").is_some());
        assert!(!shows(&rt, "jump-to-latest"));
        assert_eq!(view(&rt).nav.marked, Some(("$m102".into(), true)));
        arrive(&mut rt, 2, 103..104);
        assert!(span(&rt, "m103").is_some(), "it follows the newest message again");
    }

    #[test]
    fn a_failed_jump_stays_and_says_why() {
        let mut rt = room(|s| scenes::unread(s, 1));
        rt.update(|s, tx| to_event(s, ROOM.into(), "$gone".into(), tx));
        report(&mut rt, Event::Jumped { room: ROOM.into(), jump: Jump::Failed("Event not found.".into()) });
        assert!(!shows(&rt, "jump-loading"));
        assert!(span(&rt, "m99").is_some());
        assert!(rt.state.toasts.iter().any(|toast| toast.error && toast.text.contains("Event not found.")));
    }

    #[test]
    fn a_reply_in_a_thread_opens_there() {
        let mut rt = room(|s| scenes::unread(s, 1));
        rt.update(|s, tx| to_event(s, ROOM.into(), "$m210".into(), tx));
        let jump = Jump::Thread { root: "$m50".into(), event: "$m210".into() };
        report(&mut rt, Event::Jumped { room: ROOM.into(), jump });
        let reset = VectorDiff::Reset { values: rows(200..220) };
        report(&mut rt, Event::ThreadTimeline { root: "$m50".into(), diffs: vec![reset] });
        let thread = view(&rt).right.thread.as_deref().expect("the thread is open");
        assert_eq!(&*thread.id, "$m50");
        assert!(shows(&rt, "jump-highlight-0"));
        assert!(thread.nav.landing.is_none(), "it got there");
    }

    #[test]
    fn a_reply_quote_leads_to_its_message() {
        let mut rt = room(|_| {});
        press(&mut rt, "e4-quote");
        assert_eq!(view(&rt).nav.highlight.as_ref().map(|h| &*h.event), Some("$e3"));
    }
}
