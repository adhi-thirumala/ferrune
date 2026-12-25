//! Threads in the right panel: the room's thread list, and an open thread with its own
//! timeline and composer.

use std::{borrow::Cow, sync::Arc};

use ferrune_core::{Command, Event, ThreadSummary, vm::Pagination};
use ferrune_l10n::{language, tr, trn};
use rune::{Cursor, El, ScrollPos, ScrollSpec, Tx, VisibleRows, col, el, icon, row, text};

use crate::{
    app::{RoomView, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        composer,
        message::{row_key, timeline_row},
        navigate,
        room_info::{Panel, panel_header, show},
        time,
        widgets::{avatar, icon_button},
    },
};

/// Thread list rows, in points.
const THREAD_ROW_H: f32 = 88.0;

pub fn apply(s: &mut State, event: Event, tx: &mut Tx) {
    let Some(room) = s.room_mut() else { return };
    match event {
        Event::ThreadTimeline { root, diffs } => {
            if let Some(thread) = room.right.thread.as_mut().filter(|thread| thread.id == root) {
                diffs.into_iter().for_each(|diff| diff.apply(&mut thread.items));
                thread.version += 1;
            }
            navigate::settle_thread(s, tx);
        }
        Event::ThreadPagination { root, state } => {
            if let Some(thread) = room.right.thread.as_mut().filter(|thread| thread.id == root) {
                thread.pagination = state;
            }
            navigate::settle_thread(s, tx);
        }
        Event::Threads { room: id, diffs } if id == room.id => {
            diffs.into_iter().for_each(|diff| diff.apply(&mut room.right.threads));
            room.right.threads_version += 1;
        }
        Event::ThreadsPagination { room: id, state } if id == room.id => room.right.threads_pagination = state,
        _ => {}
    }
}

/// Opens the thread rooted at `root` in the right panel.
pub fn open(s: &mut State, root: Arc<str>, tx: &mut Tx) {
    let rich = s.desktop.prefs.rich_text;
    let Some(room) = s.room_mut() else { return };
    if room.right.thread.as_ref().is_none_or(|thread| thread.id != root) {
        let mut thread = RoomView::new(root.clone(), true);
        composer::prepare(&mut thread, rich);
        room.right.thread = Some(Box::new(thread));
        s.send(Command::OpenThread(root));
    }
    show(s, Panel::Thread);
    tx.focus("thread-composer", false);
}

/// Opens the room's thread list, loading it the first time.
pub fn open_list(s: &mut State) {
    let Some(room) = s.room_mut() else { return };
    let load = !room.right.threads_requested;
    room.right.threads_requested = true;
    if load {
        s.send(Command::LoadThreads);
    }
    show(s, Panel::Threads);
}

pub fn list_panel(room: &RoomView, t: &Theme) -> El {
    let right = &room.right;
    let body = if right.threads.is_empty() {
        let message = match right.threads_pagination {
            Pagination::ReachedStart => tr!("No threads yet. Reply in a thread to keep a conversation tidy."),
            _ => tr!("Loading threads…"),
        };
        col().grow(1.0).center().padding(24.0).child(text(message).font(font::BODY_MD).color(t.text_secondary).wrap().align(rune::Align::Center))
    } else {
        let rows = col()
            .key("thread-rows")
            .w_full()
            .growth(rune::GrowthSpec::default())
            .virtual_rows(
                right.threads.len(),
                THREAD_ROW_H,
                |s: &State, i| match s.session().and_then(|s| s.room.as_ref()).and_then(|r| r.right.threads.get(i)) {
                    Some(thread) => Cow::Owned(format!("thread-{}", thread.root)),
                    None => Cow::Borrowed("thread-missing"),
                },
                |s: &State, i| {
                    let t = Theme::get(s.dark.get());
                    match s.session().and_then(|s| s.room.as_ref()).and_then(|r| r.right.threads.get(i)) {
                        Some(thread) => thread_row(s, t, thread),
                        None => el().h(THREAD_ROW_H),
                    }
                },
            )
            .virtual_rows_version((right.threads_version, t.dark, language() as u8));
        col()
            .key("thread-list")
            .role("list")
            .label(tr!("Threads"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .on_scroll_offset_state(|s: &mut State, pos: ScrollPos, _: &mut Tx| {
                let near_end = pos.max[1] - pos.offset[1] < THREAD_ROW_H * 4.0;
                let Some(room) = s.room_mut() else { return };
                if near_end && room.right.threads_pagination == Pagination::Idle {
                    room.right.threads_pagination = Pagination::Loading;
                    s.send(Command::LoadThreads);
                }
            })
            .child(rows)
    };
    col().w_full().h_full().child(panel_header(t, tr!("Threads"), Some(Panel::Info))).child(body)
}

fn thread_row(s: &State, t: &Theme, thread: &ThreadSummary) -> El {
    let replies = trn!("{n} reply", "{n} replies", thread.replies);
    let mut footer = row()
        .gap(6.0)
        .center_y()
        .child(icon(&icons::THREADS, 14.0).color(t.icon_secondary))
        .child(text(replies).font(font::BODY_SM_SEMI).color(t.text_primary));
    if let Some(latest) = &thread.latest {
        footer = footer.child(
            text(tr!("{sender}: {message}", sender = latest.sender_name, message = latest.text)).font(font::BODY_SM).color(t.text_secondary).shrink().truncate(),
        );
    }
    let ts = thread.latest.as_ref().map_or(thread.ts, |latest| latest.ts);
    let root = thread.root.clone();
    row()
        .key(format!("thread-row-{}", thread.root))
        .role("listitem")
        .label(tr!("{sender}: {message}", sender = thread.sender_name, message = thread.text))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(THREAD_ROW_H - 4.0)
        .mx(8.0)
        .my(2.0)
        .px(8.0)
        .gap(12.0)
        .items_start()
        .pt(10.0)
        .radius(12.0)
        .hover_fill(t.bg_tertiary_hovered)
        .child(avatar(s, t, &thread.sender, &thread.sender_name, thread.sender_avatar.as_ref(), 32.0))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .gap(4.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(text(thread.sender_name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).grow(1.0).shrink().truncate())
                        .child(text(time::list(ts)).font(font::BODY_XS).color(t.text_secondary)),
                )
                .child(text(thread.text.as_ref()).font(font::BODY_MD).color(t.text_primary).truncate())
                .child(footer),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| open(s, root.clone(), tx))
}

pub fn thread_panel(s: &State, session: &Session, room: &RoomView, thread: &RoomView, t: &Theme) -> El {
    let rows = col()
        .key("thread-timeline-rows")
        .w_full()
        .growth(rune::GrowthSpec::default())
        .selection_group(true)
        .virtual_selection_skip_eager(true)
        .pb(8.0)
        .virtual_rows(
            thread.items.len(),
            48.0,
            |s: &State, i| match open_thread(s).and_then(|thread| thread.items.get(i)) {
                Some(row) => Cow::Owned(row_key(row).into_owned()),
                None => Cow::Borrowed("missing"),
            },
            |s: &State, i| {
                let t = Theme::get(s.dark.get());
                match open_thread(s) {
                    Some(thread) => timeline_row(s, thread, i, t),
                    None => el(),
                }
            },
        )
        .virtual_rows_version((thread.version, thread.hover.clone(), t.dark, s.desktop.revision))
        .on_visible_rows_detail(|s: &mut State, rows: VisibleRows| navigate::on_visible_thread_rows(s, &rows));
    let mut header = col().w_full();
    if thread.pagination == Pagination::Loading {
        header = header.child(row().h(40.0).center().child(text(tr!("Loading…")).font(font::BODY_SM).color(t.text_secondary)));
    }
    let timeline = col()
        .key("thread-timeline")
        .role("log")
        .label(tr!("Thread"))
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::stick_bottom())
        .scroll_anchor()
        .on_scroll_offset_state(|s: &mut State, pos: ScrollPos, _: &mut Tx| {
            let Some(room) = s.room_mut() else { return };
            let Some(thread) = room.right.thread.as_mut() else { return };
            let at_bottom = pos.max[1] - pos.offset[1] < 8.0;
            let became_bottom = at_bottom && !thread.at_bottom;
            thread.at_bottom = at_bottom;
            let paginate = pos.offset[1] < 400.0 && thread.pagination == Pagination::Idle;
            if paginate {
                thread.pagination = Pagination::Loading;
                s.send(Command::Thread(Box::new(Command::Paginate)));
            }
            if became_bottom {
                s.send(Command::Thread(Box::new(Command::MarkRead)));
            }
        })
        .child(header)
        .child(rows);
    let mut column = col().w_full().h_full().child(panel_header(t, tr!("Thread"), Some(Panel::Threads))).child(timeline);
    let can_send = room.details.as_ref().is_none_or(|d| d.can_send && !d.tombstoned);
    if can_send {
        column = composer::drop_target(column.child(composer::view(s, session, thread, t)), t, thread);
    }
    column
}

fn open_thread(s: &State) -> Option<&RoomView> {
    s.session()?.room.as_ref()?.right.thread.as_deref()
}

/// The "Threads" button of the room header, highlighted while the thread panels are open.
pub fn header_button(t: &Theme, room: &RoomView) -> El {
    let open = matches!(room.right.open, Panel::Threads | Panel::Thread);
    let mut b = icon_button(t, "room-threads", &icons::THREADS, tr!("Threads"), 32.0)
        .a11y_selected(open)
        .on_press(move |s: &mut State| if open { show(s, Panel::Closed) } else { open_list(s) });
    if open {
        b = b.fill(t.bg_tertiary_selected);
    }
    b
}
