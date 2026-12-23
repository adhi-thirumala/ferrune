//! Threads in the right panel: the room's thread list, and an open thread with its own
//! timeline and composer.

use std::{borrow::Cow, sync::Arc};

use ferrune_core::{Command, Event, ThreadSummary, vm::Pagination};
use rune::{Color, Cursor, El, ScrollPos, ScrollSpec, Tx, VisibleRows, col, el, icon, row, text, text_input};

use crate::{
    app::{ComposerMode, RoomView, State, event},
    icons,
    theme::{Theme, font},
    ui::{
        autocomplete,
        message::{row_key, timeline_row},
        navigate,
        polls,
        room_info::{Panel, panel_header, show},
        stickers, time,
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
    let Some(room) = s.room_mut() else { return };
    if room.right.thread.as_ref().is_none_or(|thread| thread.id != root) {
        room.right.thread = Some(Box::new(RoomView::new(root.clone(), true)));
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
            Pagination::ReachedStart => "No threads yet. Reply in a thread to keep a conversation tidy.",
            _ => "Loading threads…",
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
            .virtual_rows_version((right.threads_version, t.dark));
        col()
            .key("thread-list")
            .role("list")
            .label("Threads")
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
    col().w_full().h_full().child(panel_header(t, "Threads", Some(Panel::Info))).child(body)
}

fn thread_row(s: &State, t: &Theme, thread: &ThreadSummary) -> El {
    let replies = format!("{} {}", thread.replies, if thread.replies == 1 { "reply" } else { "replies" });
    let mut footer = row()
        .gap(6.0)
        .center_y()
        .child(icon(&icons::THREADS, 14.0).color(t.icon_secondary))
        .child(text(replies).font(font::BODY_SM_SEMI).color(t.text_primary));
    if let Some(latest) = &thread.latest {
        footer = footer.child(
            text(format!("{}: {}", latest.sender_name, latest.text)).font(font::BODY_SM).color(t.text_secondary).shrink().truncate(),
        );
    }
    let ts = thread.latest.as_ref().map_or(thread.ts, |latest| latest.ts);
    let root = thread.root.clone();
    row()
        .key(format!("thread-row-{}", thread.root))
        .role("listitem")
        .label(format!("{}: {}", thread.sender_name, thread.text))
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

pub fn thread_panel(s: &State, room: &RoomView, thread: &RoomView, t: &Theme) -> El {
    let rows = col()
        .key("thread-timeline-rows")
        .w_full()
        .growth(rune::GrowthSpec::default())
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
        header = header.child(row().h(40.0).center().child(text("Loading…").font(font::BODY_SM).color(t.text_secondary)));
    }
    let timeline = col()
        .key("thread-timeline")
        .role("log")
        .label("Thread")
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
    let mut column = col().w_full().h_full().child(panel_header(t, "Thread", Some(Panel::Threads))).child(timeline);
    let can_send = room.details.as_ref().is_none_or(|d| d.can_send && !d.tombstoned);
    if can_send {
        column = column.child(composer(t, thread));
    }
    column
}

fn open_thread(s: &State) -> Option<&RoomView> {
    s.session()?.room.as_ref()?.right.thread.as_deref()
}

fn composer(t: &Theme, thread: &RoomView) -> El {
    let has_text = !thread.composer.text.trim().is_empty();
    let placeholder = match thread.mode {
        ComposerMode::Edit { .. } => "Edit message",
        _ => "Reply in thread…",
    };
    let mut column = col().px(12.0).pb(12.0).pt(4.0).gap(4.0);
    let banner = match &thread.mode {
        ComposerMode::Normal => None,
        ComposerMode::Reply(target) => event(target).map(|e| (&icons::REPLY, format!("Replying to {}", e.sender_name), e.content.summary())),
        ComposerMode::Edit { row, .. } => event(row).map(|e| (&icons::EDIT, "Editing".to_owned(), e.content.summary())),
    };
    if let Some((glyph, title, summary)) = banner {
        column = column.child(
            row()
                .gap(8.0)
                .px(10.0)
                .py(6.0)
                .center_y()
                .radius(8.0)
                .fill(t.bg_subtle_secondary)
                .child(icon(glyph, 16.0).color(t.icon_secondary))
                .child(text(title).font(font::BODY_SM_SEMI).color(t.text_primary))
                .child(text(summary.to_string()).font(font::BODY_SM).color(t.text_secondary).grow(1.0).shrink().truncate())
                .child(icon_button(t, "thread-mode-cancel", &icons::CLOSE, "Cancel", 24.0).on_press(|s: &mut State| {
                    if let Some(thread) = s.room_mut().and_then(|r| r.right.thread.as_mut()) {
                        if matches!(thread.mode, ComposerMode::Edit { .. }) {
                            thread.composer.replace_text("");
                        }
                        thread.mode = ComposerMode::Normal;
                    }
                })),
        );
    }
    let input = text_input(&thread.composer, font::MESSAGE)
        .key("thread-composer")
        .label(placeholder)
        .placeholder(placeholder, t.text_secondary)
        .color(t.text_primary)
        .grow(1.0)
        .shrink()
        .min_h(24.0)
        .max_h(200.0)
        .py(9.0)
        .on_edit_opt(|s: &mut State| s.room_mut().and_then(|r| r.right.thread.as_mut()).map(|t| &mut t.composer))
        .on_submit(send);
    let send_button = el()
        .key("thread-send")
        .role("button")
        .label("Send reply")
        .help("Send reply")
        .focusable(has_text)
        .disabled(!has_text)
        .size(32.0, 32.0)
        .radius(16.0)
        .center()
        .fill(if has_text { t.bg_accent } else { Color::TRANSPARENT })
        .cursor(if has_text { Cursor::Pointer } else { Cursor::Default })
        .child(icon(&icons::SEND_SOLID, 18.0).color(if has_text { t.icon_on_solid } else { t.icon_tertiary }))
        .on_press(send);
    column.child(
        row()
            .key("thread-composer-box")
            .pl(12.0)
            .pr(6.0)
            .gap(4.0)
            .items_end()
            .min_h(44.0)
            .radius(12.0)
            .fill(t.bg_canvas)
            .border(1.0, t.border_interactive_secondary)
            .child(input)
            .children(polls::button(t, thread).map(|b| b.mb(6.0)))
            .children(stickers::button(t, thread).into_iter().map(|button| button.mb(6.0)))
            .child(send_button.mb(6.0)),
    )
}

fn send(s: &mut State, tx: &mut Tx) {
    let Some(thread) = s.room_mut().and_then(|r| r.right.thread.as_mut()) else { return };
    let (body, mentions) = autocomplete::compose(&thread.composer);
    let body = body.trim().to_owned();
    if body.is_empty() {
        return;
    }
    let command = match std::mem::replace(&mut thread.mode, ComposerMode::Normal) {
        ComposerMode::Normal => Command::Send { body, reply_to: None, mentions },
        ComposerMode::Reply(row) => Command::Send { body, reply_to: event(&row).and_then(|e| e.event_id.clone()), mentions },
        ComposerMode::Edit { item, .. } => Command::Edit { item, body },
    };
    thread.composer.replace_text("");
    s.send(Command::Thread(Box::new(command)));
    tx.scroll_to_bottom("thread-timeline");
}

/// The "Threads" button of the room header, highlighted while the thread panels are open.
pub fn header_button(t: &Theme, room: &RoomView) -> El {
    let open = matches!(room.right.open, Panel::Threads | Panel::Thread);
    let mut b = icon_button(t, "room-threads", &icons::THREADS, "Threads", 32.0)
        .a11y_selected(open)
        .on_press(move |s: &mut State| if open { show(s, Panel::Closed) } else { open_list(s) });
    if open {
        b = b.fill(t.bg_tertiary_selected);
    }
    b
}
