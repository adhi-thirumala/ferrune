//! The open room: header, timeline, typing notice and composer.

use std::borrow::Cow;

use ferrune_core::{
    Command,
    vm::{Pagination, RoomDetails},
};
use ferrune_l10n::{tr, trn};
use rune::{
    El, ScrollPos, ScrollSpec, Tx, VisibleRows, col, el, icon, row, text,
};

use crate::{
    app::{RoomView, Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        call, composer, knocks, location,
        message::{row_key, timeline_row},
        navigate,
        room_info, room_settings, search, security, threads,
        widgets::{Kind, avatar, button},
    },
};

/// Start loading older messages this close to the top, and newer ones this close to the end of
/// history.
const PAGINATE_MARGIN: f32 = 800.0;

pub fn view(s: &State, session: &Session, view: &RoomView, t: &Theme) -> El {
    let mut column = col().key("room").grow(1.0).shrink().h_full().min_h(0.0).fill(t.bg_canvas);
    if let Some(details) = &view.details {
        column = column.child(header(s, t, view, details));
        if details.is_invite {
            return column.child(invite(t, details));
        }
        if details.knocked {
            return column.child(knocked(t, details));
        }
        if let Some(banner) = call::banner(s, session, t, details) {
            column = column.child(banner);
        }
        if let Some(banner) = knocks::banner(s, session, t, view) {
            column = column.child(banner);
        }
        if let Some(banner) = location::banner(session, t, view) {
            column = column.child(banner);
        }
        if let Some(banner) = room_info::pinned_banner(t, view) {
            column = column.child(banner);
        }
    } else {
        column = column.child(el().h(64.0).border_sides([0.0, 0.0, 1.0, 0.0], t.separator));
    }
    column = column.child(timeline(s, view, t));
    if !view.typing.names.is_empty() && s.desktop.prefs.show_typing {
        column = column.child(typing_line(t, view));
    }
    column = column.children(security::identity_notice(t, session, view));
    let can_send = view.details.as_ref().is_none_or(|d| d.can_send && !d.tombstoned);
    if !can_send {
        return column.child(room_settings::read_only_bar(t, session, view));
    }
    composer::drop_target(column.child(composer::view(s, session, view, t)), t, view)
}

fn header(s: &State, t: &Theme, view: &RoomView, details: &RoomDetails) -> El {
    let subtitle: Cow<'_, str> = match &details.topic {
        Some(topic) if !topic.is_empty() => Cow::Borrowed(topic.lines().next().unwrap_or_default()),
        _ if details.is_dm => Cow::Borrowed(tr!("Direct message")),
        _ => Cow::Owned(trn!("{n} member", "{n} members", details.joined_members)),
    };
    let mut title = row()
        .gap(6.0)
        .center_y()
        .child(text(details.name.as_ref()).font(font::BODY_LG_SEMI).color(t.text_primary).shrink().truncate());
    if details.encrypted {
        title = title.child(icon(&icons::LOCK_SOLID, 14.0).color(t.icon_tertiary).help(tr!("Messages in this room are end-to-end encrypted")));
    }
    row()
        .key("room-header")
        .h(64.0)
        .px(16.0)
        .gap(12.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.separator)
        .child(avatar(s, t, &details.id, &details.name, details.avatar.as_ref(), 32.0))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .clip_rounded(0.0)
                .child(title)
                .child(text(subtitle).font(font::BODY_SM).color(t.text_secondary).truncate()),
        )
        .children(call::header_buttons(s, t, details))
        .children(search::header_button(t, view))
        .child(threads::header_button(t, view))
        .child(room_info::header_button(t, view))
}

fn knocked(t: &Theme, details: &RoomDetails) -> El {
    let id = details.id.clone();
    col()
        .grow(1.0)
        .center()
        .gap(16.0)
        .padding(32.0)
        .child(icon(&icons::ASK_TO_JOIN, 40.0).color(t.icon_secondary))
        .child(text(tr!("Request to join sent")).font(font::HEADING_SM).color(t.text_primary))
        .child(
            text(tr!("An admin of {room} will need to approve your request before you can join.", room = details.name))
                .font(font::BODY_MD)
                .color(t.text_secondary)
                .wrap()
                .align(rune::Align::Center),
        )
        .child(
            button(t, "knock-cancel", tr!("Cancel request"), Kind::Secondary, true)
                .on_press(move |s: &mut State| s.send(Command::Knock(ferrune_core::KnockRequest::Cancel { room: id.clone() }))),
        )
}

fn invite(t: &Theme, details: &RoomDetails) -> El {
    let invited = match details.inviter.as_deref() {
        Some(who) => tr!("{who} invited you to {room}", who, room = details.name),
        None => tr!("Someone invited you to {room}", room = details.name),
    };
    let (accept, decline) = (details.id.clone(), details.id.clone());
    col().grow(1.0).center().gap(16.0).padding(32.0)
        .child(text(invited).font(font::HEADING_SM).color(t.text_primary).wrap())
        .child(text(tr!("You can accept the invitation to start chatting, or decline it.")).font(font::BODY_MD).color(t.text_secondary))
        .child(
            row()
                .gap(12.0)
                .child(button(t, "invite-decline", tr!("Decline"), Kind::Secondary, true).on_press(move |s: &mut State| room_settings::leave_now(s, decline.clone())))
                .child(button(t, "invite-accept", tr!("Accept"), Kind::Primary, true).on_press(move |s: &mut State| s.send(Command::JoinRoom(accept.clone())))),
        )
}

fn timeline(s: &State, view: &RoomView, t: &Theme) -> El {
    let rows = col()
        .key("timeline-rows")
        .w_full()
        .growth(rune::GrowthSpec::default())
        .selection_group(true)
        .virtual_selection_skip_eager(true)
        .pb(12.0)
        .virtual_rows(
            view.items.len(),
            48.0,
            |s: &State, i| match s.session().and_then(|s| s.room.as_ref()).and_then(|v| v.items.get(i)) {
                Some(row) => Cow::Owned(row_key(row).into_owned()),
                None => Cow::Borrowed("missing"),
            },
            |s: &State, i| {
                let t = Theme::get(s.dark.get());
                match s.session().and_then(|s| s.room.as_ref()) {
                    Some(view) => timeline_row(s, view, i, t),
                    None => el(),
                }
            },
        )
        .virtual_rows_version((view.version, view.hover.clone(), t.dark, s.desktop.revision))
        .on_visible_rows_detail(|s: &mut State, rows: VisibleRows| navigate::on_visible_rows(s, &rows));
    let mut header = col().w_full();
    if view.pagination == Pagination::Loading {
        header = header.child(row().h(40.0).center().child(text(tr!("Loading older messages…")).font(font::BODY_SM).color(t.text_secondary)));
    }
    let scroller = col()
        .key("timeline")
        .role("log")
        .label(tr!("Message list"))
        .grow(1.0)
        .min_h(0.0)
        // History stays put as newer messages load below it.
        .scroll(if view.nav.detached { ScrollSpec::default() } else { ScrollSpec::stick_bottom() })
        .scroll_anchor()
        .on_scroll_offset_state(on_timeline_scroll)
        .child(header)
        .child(rows);
    let stack = el().grow(1.0).min_h(0.0).child(scroller.w_full().h_full());
    stack.children(navigate::top_bar(t, view)).children(navigate::newer_loading(t, view)).children(navigate::latest_button(t, view))
}

fn on_timeline_scroll(s: &mut State, pos: ScrollPos, _: &mut Tx) {
    let Some(view) = s.room_mut() else { return };
    view.at_bottom = pos.max[1] - pos.offset[1] < 8.0;
    page_near_edges(s, pos);
    navigate::on_scroll(s);
}

/// Loads older or newer messages when the timeline at `pos` is close to where its rows end.
pub fn page_near_edges(s: &mut State, pos: ScrollPos) {
    let Some(view) = s.room_mut() else { return };
    let below = pos.max[1] - pos.offset[1];
    let paginate = pos.offset[1] < PAGINATE_MARGIN && view.pagination == Pagination::Idle;
    if paginate {
        view.pagination = Pagination::Loading;
        s.send(Command::Paginate);
    }
    if let Some(view) = s.room_mut().filter(|view| view.nav.detached && view.nav.newer == Pagination::Idle && below < PAGINATE_MARGIN) {
        view.nav.newer = Pagination::Loading;
        s.send(Command::PaginateNewer);
    }
}

fn typing_line(t: &Theme, view: &RoomView) -> El {
    let names = &view.typing.names;
    let line = match names.len() {
        1 => tr!("{name} is typing…", name = names[0]),
        2 => tr!("{first} and {second} are typing…", first = names[0], second = names[1]),
        n => trn!("{name} and {n} other are typing…", "{name} and {n} others are typing…", n - 1, name = names[0]),
    };
    text(line).role("status").font(font::BODY_SM).color(t.text_secondary).px(72.0).py(2.0).truncate()
}

#[cfg(test)]
mod tests {
    use std::{ops::Range, sync::Arc};

    use ferrune_core::vm::{Content, EventRow, ReplyPreview, RichText, TextKind, TimelineRow};
    use rune::{Env, Key, KeyEvent, Mods, Runtime, a11y::Action, clipboard};

    use super::*;
    use crate::{
        desktop::MessageLayout,
        ui::{self, scenes::{SCENES, message}},
    };

    const ROOM: &str = "!design:example.org";
    const THREAD: &str = "$e3";
    const LAYOUTS: [MessageLayout; 3] = [MessageLayout::Modern, MessageLayout::Bubbles, MessageLayout::Irc];

    fn window(scene: &str, layout: MessageLayout) -> Runtime<State> {
        let mut state = State::new(None, crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into()));
        SCENES.iter().find(|(name, _)| *name == scene).expect("scene").1(&mut state);
        state.desktop.prefs.message_layout = layout;
        let mut rt = Runtime::new(state, ui::view, (1280.0, 820.0), Env { system_dark: false, scale: 1.0 });
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..8 {
            rt.frame(0.1);
        }
    }

    /// Where the message text `body` is drawn in the message list `list`.
    fn find(rt: &Runtime<State>, list: &str, body: &str) -> Option<[f32; 4]> {
        let list = format!("/{list}/");
        rt.elements().into_iter().find(|e| e.path.contains(&list) && e.text.as_deref() == Some(body)).map(|e| e.rect)
    }

    fn rect(rt: &Runtime<State>, list: &str, body: &str) -> [f32; 4] {
        find(rt, list, body).unwrap_or_else(|| panic!("{body:?} is not shown"))
    }

    /// Just inside the first line of the text drawn at `rect`.
    fn start([x, y, ..]: [f32; 4]) -> (f32, f32) {
        (x + 1.0, y + 8.0)
    }

    /// Past the end of the last line of the text drawn at `rect`.
    fn end([x, y, w, h]: [f32; 4]) -> (f32, f32) {
        (x + w + 1.0, y + h - 8.0)
    }

    fn press(rt: &mut Runtime<State>, (x, y): (f32, f32)) {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 30.0);
    }

    /// Whether a message is lit up as the one a jump led to.
    fn highlighted(rt: &Runtime<State>) -> bool {
        rt.elements().iter().any(|e| e.key.as_deref().is_some_and(|key| key.starts_with("jump-highlight")))
    }

    fn click(rt: &mut Runtime<State>, key: &str) -> (f32, f32) {
        let at = rt.find(key).unwrap_or_else(|| panic!("no {key}"));
        press(rt, at);
        rt.pointer_up(at.0, at.1);
        settle(rt);
        at
    }

    /// Moves the held pointer the way a hand does, over everything in between.
    fn drag_to(rt: &mut Runtime<State>, from: (f32, f32), to: (f32, f32)) {
        for step in 1..=8 {
            let part = step as f32 / 8.0;
            rt.pointer_move(from.0 + (to.0 - from.0) * part, from.1 + (to.1 - from.1) * part);
            rt.frame(1.0 / 30.0);
        }
    }

    fn drag(rt: &mut Runtime<State>, from: (f32, f32), to: (f32, f32)) {
        press(rt, from);
        drag_to(rt, from, to);
        rt.pointer_up(to.0, to.1);
        settle(rt);
    }

    /// Clicks beside the messages, which clears the selection: a press on it would drag its text.
    fn deselect(rt: &mut Runtime<State>) {
        let [x, y, w, _] = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("room-header")).expect("the header").rect;
        press(rt, (x + w / 2.0, y + 4.0));
        rt.pointer_up(x + w / 2.0, y + 4.0);
        settle(rt);
        assert_eq!(copied(rt), None);
    }

    /// What Ctrl+C (Cmd+C on a Mac) puts on the clipboard.
    fn copied(rt: &mut Runtime<State>) -> Option<String> {
        let clipboard = clipboard::memory();
        rt.use_clipboard(&clipboard);
        rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() } });
        rt.frame(1.0 / 30.0);
        clipboard.text().map(|text| text.to_string())
    }

    fn say(rt: &mut Runtime<State>, id: &str, rows: impl IntoIterator<Item = EventRow>) {
        let rows: Vec<_> = rows.into_iter().map(|row| Arc::new(TimelineRow::Event(Box::new(row)))).collect();
        rt.update(|s, _| {
            let view = s.view_mut(id).expect("the view");
            view.items.extend(rows);
            view.version += 1;
        });
        settle(rt);
    }

    #[test]
    fn a_drag_across_messages_copies_their_text_and_nothing_around_it() {
        // Between them: names, times, a quote, "(edited)", reactions and receipts.
        let bodies = [
            "Can we look at the filter chips together?",
            "The unread one feels a bit heavy in dark mode.",
            "Yes! Let's review it at the sync tomorrow.",
            "Shipped the new room list 🎉",
        ];
        for layout in LAYOUTS {
            let mut rt = window("home", layout);
            assert!(rt.accessibility_action("composer", Action::Focus, None));
            settle(&mut rt);
            let at = bodies.map(|body| rect(&rt, "timeline-rows", body));
            drag(&mut rt, start(at[0]), end(at[1]));
            assert_eq!(copied(&mut rt), Some(bodies[..2].join("\n")), "{layout:?}");
            deselect(&mut rt);
            drag(&mut rt, start(at[0]), end(at[3]));
            assert_eq!(copied(&mut rt), Some(bodies.join("\n")), "{layout:?}");
            deselect(&mut rt);
            drag(&mut rt, end(at[3]), start(at[1]));
            assert_eq!(copied(&mut rt), Some(bodies[1..].join("\n")), "{layout:?}, upwards");
        }
    }

    #[test]
    fn a_drag_selects_across_a_threads_messages() {
        let bodies = ["Can we look at the filter chips together?", "I can join too", "Great, 2pm then?", "Sure, after lunch"];
        for layout in LAYOUTS {
            let mut rt = window("thread", layout);
            let at = bodies.map(|body| rect(&rt, "thread-timeline-rows", body));
            drag(&mut rt, start(at[1]), end(at[3]));
            assert_eq!(copied(&mut rt), Some(bodies[1..].join("\n")), "{layout:?}");
        }
    }

    #[test]
    fn a_selection_survives_hovering_and_new_messages() {
        let bodies = [
            "Can we look at the filter chips together?",
            "The unread one feels a bit heavy in dark mode.",
            "Yes! Let's review it at the sync tomorrow.",
            "Shipped the new room list 🎉",
        ];
        for layout in LAYOUTS {
            let mut rt = window("home", layout);
            // The first message under a sender's name, and one that follows it without.
            for first in [0, 1] {
                let selected = Some(bodies[first..].join("\n"));
                let from = start(rect(&rt, "timeline-rows", bodies[first]));
                press(&mut rt, from);
                let middle = start(rect(&rt, "timeline-rows", bodies[2]));
                drag_to(&mut rt, from, middle);
                say(&mut rt, ROOM, [message(&format!("new-{first}"), "@carol:example.org", "Carol", 0, "Late to the party")]);
                let to = end(rect(&rt, "timeline-rows", bodies[3]));
                drag_to(&mut rt, middle, to);
                rt.pointer_up(to.0, to.1);
                settle(&mut rt);
                assert_eq!(copied(&mut rt), selected, "{layout:?}");
                for over in [bodies[1], bodies[2], "Late to the party", bodies[0]] {
                    let (x, y) = start(rect(&rt, "timeline-rows", over));
                    rt.pointer_move(x, y);
                    settle(&mut rt);
                    assert_eq!(copied(&mut rt), selected, "{layout:?}, over {over:?}");
                }
                // Older messages load above, and one takes over the sender's name.
                rt.update(move |s, _| {
                    let view = s.view_mut(ROOM).expect("the room");
                    let older = message(&format!("old-{first}"), "@bob:example.org", "Bob", 7, "Morning!");
                    view.items.insert(3, Arc::new(TimelineRow::Event(Box::new(older))));
                    view.version += 1;
                });
                settle(&mut rt);
                assert_eq!(copied(&mut rt), selected, "{layout:?}, with older messages");
                deselect(&mut rt);
            }
        }
    }

    #[test]
    fn a_selection_copies_whole_once_its_messages_scroll_away() {
        let line = |i: usize| match i {
            60 => "mockups".to_owned(),
            _ => format!("Line {i:03} of the plan"),
        };
        let expected = (10..=117).map(|i| if i == 60 { "Bring:\nmockups\nsnacks".to_owned() } else { line(i) }).collect::<Vec<_>>().join("\n");
        let room = LAYOUTS.map(|layout| ("home", ROOM, "timeline-rows", layout));
        let thread = ("thread", THREAD, "thread-timeline-rows", MessageLayout::Modern);
        for (scene, id, list, layout) in room.into_iter().chain([thread]) {
            let mut rt = window(scene, layout);
            say(&mut rt, id, (0..120).map(|i| {
                let (sender, name) = if i % 3 == 0 { ("@alice:example.org", "Alice") } else { ("@bob:example.org", "Bob") };
                let mut row = message(&format!("m{i}"), sender, name, 1, &line(i));
                if i == 60 {
                    let body = RichText::from_html("<p>Bring:</p><ul><li>mockups</li><li>snacks</li></ul>");
                    row.content = Content::Text { kind: TextKind::Text, body, only_emoji: false };
                }
                if i == 119 {
                    row.reply = Some(ReplyPreview { event_id: "$m117".into(), sender_name: None, sender_avatar: None, text: None });
                }
                row
            }));
            // The drag starts in a message the person jumped to, whose highlight leaves with it.
            click(&mut rt, "m119-quote");
            assert!(highlighted(&rt));
            let [x, y, ..] = rect(&rt, list, &line(117));
            rt.wheel(x, y, 40.0);
            settle(&mut rt);
            let from = end(rect(&rt, list, &line(117)));
            press(&mut rt, from);
            drag_to(&mut rt, from, (from.0, from.1 - 60.0));
            let scroll_to = |rt: &mut Runtime<State>, i: usize, at: Range<f32>, by: f32| {
                for _ in 0..50 {
                    if find(rt, list, &line(i)).is_some_and(|[_, y, ..]| at.contains(&y)) {
                        return settle(rt);
                    }
                    rt.wheel(from.0, 300.0, by);
                    rt.frame(0.1);
                }
                panic!("{:?} never shows", line(i));
            };
            scroll_to(&mut rt, 10, 200.0..700.0, 300.0);
            assert_eq!(find(&rt, list, &line(117)), None, "the drag's start is not drawn any more");
            let to = start(rect(&rt, list, &line(10)));
            drag_to(&mut rt, (from.0, 300.0), to);
            rt.pointer_up(to.0, to.1);
            settle(&mut rt);
            assert_eq!(copied(&mut rt).as_deref(), Some(&*expected), "{scene}, {layout:?}");
            scroll_to(&mut rt, 60, 100.0..400.0, -300.0);
            assert_eq!([10, 117].map(|i| find(&rt, list, &line(i))), [None, None]);
            assert_eq!(copied(&mut rt).as_deref(), Some(&*expected), "{scene}, {layout:?}, with neither end drawn");
            scroll_to(&mut rt, 117, 200.0..700.0, -300.0);
            assert!(!highlighted(&rt));
            assert_eq!(copied(&mut rt).as_deref(), Some(&*expected), "{scene}, {layout:?}, back at the start");
        }
    }

    #[test]
    fn links_and_quotes_in_messages_still_take_clicks() {
        for layout in LAYOUTS {
            let mut rt = window("home", layout);
            let url = "https://example.org/docs";
            say(&mut rt, ROOM, [message("link", "@carol:example.org", "Carol", 0, "See https://example.org/docs first")]);
            let link = click(&mut rt, url);
            assert_eq!(rt.take_url_requests(), [url], "{layout:?}");
            // Dragging from the link selects instead.
            let up = start(rect(&rt, "timeline-rows", "Shipped the new room list 🎉"));
            drag(&mut rt, link, up);
            assert!(rt.take_url_requests().is_empty());
            assert!(copied(&mut rt).is_some_and(|text| text.starts_with("Shipped the new room list 🎉\nSee https://")), "{layout:?}");

            click(&mut rt, "e4-quote");
            assert!(highlighted(&rt), "{layout:?}");
        }
    }
}
