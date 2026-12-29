//! One timeline row: Element's modern, IRC and bubble layouts with grouped senders, reply
//! quotes, media, reactions, receipts and the hover action bar.

use std::{sync::Arc, time::Duration};

use ferrune_core::{
    Command,
    vm::{
        Block, Content, EventRow, Inline, InlineStyle, Media, MediaSize, ReadReceipt, ReplyPreview, RichText, SendState, Shield,
        StateKind, TextKind, TimelineRow,
    },
};
use ferrune_l10n::{tr, trn};
use rune::{Align, Color, Cursor, El, Link, ScrollSpec, Side, Span, SurfaceFit, TextStyle, Tx, TxHandler, col, el, icon, rich, row, text};
use rune_kit::Dialog;

use crate::{
    app::{RoomView, State},
    desktop::{MessageLayout, Preferences},
    icons,
    theme::{Theme, font},
    ui::{
        composer, downloads,
        emoji_picker::{self, Target},
        lightbox, location, message_menu, navigate, player, polls, stickers, threads, time, uploads, url_preview,
        widgets::avatar,
    },
};

/// Messages from one sender closer together than this share a header.
const GROUP_MS: i64 = 5 * 60 * 1000;
const GUTTER: f32 = 56.0;
/// Send state, receipts and the shield, right of the message.
const TRAILING: f32 = 64.0;
/// The IRC layout's right-aligned sender column.
const IRC_NAME: f32 = 120.0;
const BAR_H: f32 = 32.0;
const BAR_BUTTON: f32 = 28.0;
const BAR_GAP: f32 = 2.0;
const BAR_PAD: f32 = 4.0;
/// Message lists at least this wide have room for every action beside the sender's name.
const FULL_BAR_FROM: f32 = 680.0;
/// The least room for a sender's name and the time beside the action bar.
const MIN_HEADER: f32 = 96.0;
/// How long the pointer may cross other messages on its way to the action bar.
const HOVER_HANDOVER: Duration = Duration::from_millis(200);
pub(super) const QUICK_REACTIONS: usize = 5;

/// The chosen timeline layout, with the per-layout measurements and type in one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Modern { compact: bool },
    Irc,
    Bubbles,
}

impl Layout {
    fn of(s: &State) -> Self {
        match s.desktop.prefs.message_layout {
            MessageLayout::Modern => Self::Modern { compact: s.desktop.prefs.compact_messages },
            MessageLayout::Irc => Self::Irc,
            MessageLayout::Bubbles => Self::Bubbles,
        }
    }

    /// The body text style: compact Modern and IRC use the smaller scale.
    fn text(self) -> TextStyle {
        match self {
            Self::Modern { compact: false } | Self::Bubbles => font::MESSAGE,
            Self::Modern { compact: true } | Self::Irc => font::BODY_MD,
        }
    }

    /// Top and bottom padding of a message row.
    fn padding(self, grouped: bool) -> (f32, f32) {
        match self {
            Self::Modern { compact: false } => (if grouped { 2.0 } else { 12.0 }, 2.0),
            Self::Modern { compact: true } => (if grouped { 1.0 } else { 8.0 }, 1.0),
            Self::Irc => (if grouped { 1.0 } else { 3.0 }, 1.0),
            Self::Bubbles => (if grouped { 2.0 } else { 10.0 }, 2.0),
        }
    }

    /// Gap between a message's parts (reply, text, reactions…).
    fn gap(self) -> f32 {
        match self {
            Self::Modern { compact: true } | Self::Irc => 2.0,
            Self::Modern { compact: false } | Self::Bubbles => 4.0,
        }
    }

    /// Width of the trailing column (send state, receipts, shield); bubbles carry it below.
    fn trailing_width(self) -> f32 {
        match self {
            Self::Modern { .. } => TRAILING,
            Self::Irc => 48.0,
            Self::Bubbles => 0.0,
        }
    }
}

/// The decisions one row's layout makes, so its builders never re-read the preferences.
#[derive(Clone, Copy)]
struct RowStyle {
    layout: Layout,
    grouped: bool,
    own: bool,
    hovered: bool,
    avatars: bool,
    receipts: bool,
    timestamps: bool,
}

impl RowStyle {
    fn new(s: &State, event: &EventRow, grouped: bool, hovered: bool) -> Self {
        let prefs = &s.desktop.prefs;
        Self {
            layout: Layout::of(s),
            grouped,
            own: event.own,
            hovered,
            avatars: prefs.show_avatars,
            receipts: prefs.show_read_receipts,
            timestamps: prefs.always_show_timestamps,
        }
    }
}

/// Colours message text uses; inside an own bubble it sits on the accent fill.
#[derive(Clone, Copy)]
struct Ink {
    text: Color,
    secondary: Color,
    link: Color,
    accent: Color,
    code_bg: Color,
}

impl Ink {
    fn plain(t: &Theme) -> Self {
        Self { text: t.text_primary, secondary: t.text_secondary, link: t.text_link, accent: t.text_accent, code_bg: t.bg_subtle_secondary }
    }

    fn on_accent(t: &Theme) -> Self {
        Self {
            text: t.text_on_solid,
            secondary: t.text_on_solid,
            link: t.text_on_solid,
            accent: t.text_on_solid,
            code_bg: t.bg_canvas.alpha(0.2),
        }
    }
}

pub fn row_key(row: &TimelineRow) -> std::borrow::Cow<'_, str> {
    match row {
        TimelineRow::Event(event) => std::borrow::Cow::Borrowed(&event.id),
        TimelineRow::DateDivider { ts } => std::borrow::Cow::Owned(format!("date-{ts}")),
        TimelineRow::ReadMarker => std::borrow::Cow::Borrowed("read-marker"),
        TimelineRow::Start => std::borrow::Cow::Borrowed("timeline-start"),
    }
}

pub fn timeline_row(s: &State, view: &RoomView, index: usize, t: &Theme) -> El {
    let Some(item) = view.items.get(index) else { return el() };
    let unread = navigate::starts_unread(view, index).then(|| divider(tr!("New messages"), t.text_accent, t.border_accent_subtle));
    let highlight = navigate::highlight(t, view, crate::app::event(item).and_then(|event| event.event_id.as_deref()));
    // A selection finds its ends by their path in the row, so what comes and goes around the
    // text must not change it: the row always nests alike, and the text's parents have keys.
    let row = col().key("row").w_full().children(highlight).child(item_row(s, view, item, index, t));
    // The action bar may reach over the rows around it.
    let order = i16::from(crate::app::event(item).is_some_and(|event| is_hovered(view, event)));
    col().w_full().paint_order(order).children(unread).child(row)
}

fn item_row(s: &State, view: &RoomView, item: &Arc<TimelineRow>, index: usize, t: &Theme) -> El {
    match &**item {
        TimelineRow::DateDivider { ts } => divider(&time::divider(*ts), t.text_secondary, t.separator),
        // The account's marker moves while the room is open; the view keeps its own divider.
        TimelineRow::ReadMarker => el(),
        TimelineRow::Start => crate::ui::room_settings::timeline_start(t, view),
        TimelineRow::Event(event) if !event.is_message() => {
            if state_visible(&s.desktop.prefs, event) { state_row(s, t, event) } else { el() }
        }
        TimelineRow::Event(event) => {
            let grouped = grouped(s, view, index, event);
            message_row(s, view, item, event, grouped, t)
        }
    }
}

/// Whether a state row is shown under the person's visibility toggles.
pub(super) fn state_visible(prefs: &Preferences, event: &EventRow) -> bool {
    match &event.content {
        Content::State { kind: StateKind::Membership, .. } => prefs.show_join_leave,
        Content::State { kind: StateKind::Avatar, .. } => prefs.show_avatar_changes,
        Content::State { kind: StateKind::DisplayName, .. } => prefs.show_name_changes,
        _ => true,
    }
}

/// Groups a message with the sender's previous visible message within five minutes, unless the
/// "New messages" divider is between them.
fn grouped(s: &State, view: &RoomView, index: usize, event: &EventRow) -> bool {
    let mut at = index;
    while !navigate::starts_unread(view, at)
        && let Some(prev) = at.checked_sub(1).and_then(|i| view.items.get(i))
    {
        at -= 1;
        match &**prev {
            TimelineRow::ReadMarker => {}
            TimelineRow::Event(prev) if !prev.is_message() && !state_visible(&s.desktop.prefs, prev) => {}
            TimelineRow::Event(prev) => {
                return prev.is_message() && prev.sender == event.sender && event.ts - prev.ts < GROUP_MS;
            }
            _ => return false,
        }
    }
    false
}

fn divider(label: &str, ink: Color, line: Color) -> El {
    row()
        .role("separator")
        .label(label)
        .px(16.0)
        .py(12.0)
        .gap(12.0)
        .center_y()
        .child(el().h(1.0).grow(1.0).fill(line))
        .child(text(label).font(font::BODY_SM_SEMI).color(ink))
        .child(el().h(1.0).grow(1.0).fill(line))
}

fn state_row(s: &State, t: &Theme, event: &EventRow) -> El {
    let Content::State { text: line, .. } = &event.content else { return el() };
    match Layout::of(s) {
        Layout::Modern { compact } => row()
            .key(event.id.as_ref())
            .pl(GUTTER + 16.0)
            .pr(16.0)
            .py(if compact { 1.0 } else { 2.0 })
            .child(text(line.as_ref()).font(font::BODY_SM).color(t.text_secondary).wrap().grow(1.0).shrink()),
        Layout::Irc => row()
            .key(event.id.as_ref())
            .px(16.0)
            .py(1.0)
            .gap(8.0)
            .child(text(time::clock(event.ts)).font(font::BODY_XS).color(t.text_secondary).w(64.0).shrink())
            .child(el().w(IRC_NAME).shrink())
            .child(text(line.as_ref()).font(font::BODY_SM).color(t.text_secondary).wrap().grow(1.0).shrink()),
        Layout::Bubbles => row()
            .key(event.id.as_ref())
            .w_full()
            .justify_center()
            .px(16.0)
            .py(4.0)
            .child(text(line.as_ref()).font(font::BODY_SM).color(t.text_secondary).wrap().align(Align::Center)),
    }
}

/// Whether the row is under the pointer or has its menu open, and so shows its action bar.
fn is_hovered(view: &RoomView, event: &EventRow) -> bool {
    view.hover.as_deref() == Some(&*event.id) || view.menu.as_deref() == Some(&*event.id)
}

fn message_row(s: &State, view: &RoomView, item: &Arc<TimelineRow>, event: &EventRow, grouped: bool, t: &Theme) -> El {
    let style = RowStyle::new(s, event, grouped, is_hovered(view, event));
    match style.layout {
        Layout::Modern { .. } => modern_row(s, view, item, event, &style, t),
        Layout::Irc => irc_row(s, view, item, event, &style, t),
        Layout::Bubbles => bubble_row(s, view, item, event, &style, t),
    }
}

/// The row's frame: key, semantics, padding, hover fill and hover tracking.
fn row_frame(view: &RoomView, event: &EventRow, style: &RowStyle, t: &Theme) -> El {
    let (id, hover_view) = (event.id.clone(), view.id.clone());
    let (pt, pb) = style.layout.padding(style.grouped);
    let fill = if !style.hovered {
        Color::TRANSPARENT
    } else if style.layout == Layout::Bubbles {
        t.bg_subtle_primary
    } else {
        t.bg_subtle_secondary
    };
    let frame = row()
        .key(event.id.as_ref())
        .role("article")
        .label(tr!("{sender}: {message}", sender = event.sender_name, message = event.content.summary()))
        .pl(16.0)
        .pr(16.0)
        .pt(pt)
        .pb(pb)
        .fill(fill)
        // The first message lights up at once; from there the pointer may cut across others to
        // reach the action bar.
        .hover_delays(if view.hover.is_some() { HOVER_HANDOVER } else { Duration::ZERO }, HOVER_HANDOVER + Duration::from_millis(50))
        .on_hover_change(move |s: &mut State, inside: bool, _: &mut Tx| {
            if let Some(view) = s.view_mut(&hover_view) {
                if inside {
                    view.hover = Some(id.clone());
                } else if view.hover.as_deref() == Some(&*id) {
                    view.hover = None;
                }
            }
        });
    opens_menu(frame, view, event)
}

/// Opens the message's menu on a right-click of `e`.
fn opens_menu(e: El, view: &RoomView, event: &EventRow) -> El {
    let (view_id, row_id) = (view.id.clone(), event.id.clone());
    e.on_secondary_press(move |s: &mut State, press: rune::PointerPress, _: &mut Tx| {
        message_menu::context(s, &view_id, &row_id, press);
    })
}

/// The height of [`header`], its name's line.
const HEADER_H: f32 = 20.0;

/// Sender name and timestamp above a message's body.
fn header(t: &Theme, event: &EventRow, ink: Ink) -> El {
    let (name_color, _) = t.id_color(&event.sender);
    row()
        .gap(8.0)
        .center_y()
        .child(text(event.sender_name.as_ref()).font(font::BODY_MD_SEMI).color(name_color).shrink().truncate())
        .child(text(time::clock(event.ts)).font(font::BODY_XS).color(ink.secondary))
}

fn edited(ink: Ink) -> El {
    text(tr!("(edited)")).font(font::BODY_XS).color(ink.secondary)
}

/// The modern layout: avatar gutter, header, body and trailing column.
fn modern_row(s: &State, view: &RoomView, item: &Arc<TimelineRow>, event: &EventRow, style: &RowStyle, t: &Theme) -> El {
    let ink = Ink::plain(t);
    let gutter = if style.grouped {
        let shown = style.hovered || style.timestamps;
        let stamp = text(time::clock(event.ts)).font(font::BODY_XS).color(t.text_secondary).opacity(if shown { 1.0 } else { 0.0 });
        el().w(GUTTER).pt(4.0).child(stamp)
    } else if style.avatars {
        el().w(GUTTER).pt(2.0).child(avatar(s, t, &event.sender, &event.sender_name, event.sender_avatar.as_ref(), 32.0))
    } else {
        el().w(GUTTER).pt(2.0)
    };
    let trailing = trailing(s, t, view, event, style, ink);
    let bar = style.hovered.then(|| action_bar(s, t, view, item, event, style));
    // Beside a header, the bar also keeps off what trails the message.
    let clear = if trailing.is_some() { 16.0 + style.layout.trailing_width() + 8.0 } else { 16.0 };
    let beside = bar.as_ref().filter(|_| !style.grouped).and_then(|(_, width)| beside_header(s, view, *width, 16.0 + GUTTER, clear));
    let mut body = col().grow(1.0).shrink().gap(style.layout.gap());
    if !style.grouped {
        body = body.child(header(t, event, ink).max_w(beside.unwrap_or(f32::INFINITY)));
    }
    let body = message_body(body, s, t, view, event, style, ink);
    let mut frame = row_frame(view, event, style, t).child(gutter).child(body);
    frame = frame.child(trailing.unwrap_or_else(row).w(style.layout.trailing_width()));
    let Some((bar, _)) = bar else { return frame };
    let (top, _) = style.layout.padding(style.grouped);
    let (top, right) = if beside.is_some() { (top + HEADER_H + style.layout.gap(), clear) } else { (top, 16.0) };
    frame.children(hang_bar(s, view, event, style, bar, top, right))
}

fn message_body(mut body: El, s: &State, t: &Theme, view: &RoomView, event: &EventRow, style: &RowStyle, ink: Ink) -> El {
    if let Some(reply) = &event.reply {
        body = body.child(reply_quote(s, t, view, event, reply, style, ink));
    }
    body = body
        .child(content(s, t, view, event, style, ink))
        .children(uploads::progress(t, view, event))
        .children(url_preview::below(s, t, view, event));
    if event.edited {
        body = body.child(edited(ink));
    }
    if let Some(chip) = thread_chip(view, event, t) {
        body = body.child(chip);
    }
    if !event.reactions.is_empty() {
        body = body.child(reactions(t, view, event));
    }
    body
}

/// The IRC layout: timestamp, right-aligned sender and the message on one line.
fn irc_row(s: &State, view: &RoomView, item: &Arc<TimelineRow>, event: &EventRow, style: &RowStyle, t: &Theme) -> El {
    let ink = Ink::plain(t);
    let stamp = text(time::clock(event.ts)).font(font::BODY_XS).color(t.text_secondary).w(64.0).shrink();
    let name = if style.grouped {
        el().w(IRC_NAME).shrink()
    } else {
        let (color, _) = t.id_color(&event.sender);
        row()
            .w(IRC_NAME)
            .shrink()
            .justify_end()
            .child(text(event.sender_name.as_ref()).font(font::BODY_SM_SEMI).color(color).truncate())
    };
    let body = col().grow(1.0).shrink().min_w(0.0).gap(style.layout.gap());
    let body = message_body(body, s, t, view, event, style, ink);
    let mut frame = row_frame(view, event, style, t).gap(8.0).child(stamp).child(name).child(body);
    frame = frame.child(trailing(s, t, view, event, style, ink).unwrap_or_else(row).w(style.layout.trailing_width()));
    if !style.hovered {
        return frame;
    }
    let (bar, _) = action_bar(s, t, view, item, event, style);
    let (top, _) = style.layout.padding(style.grouped);
    frame.children(hang_bar(s, view, event, style, bar, top, 16.0))
}

/// The bubbles layout: own messages on the right in the accent colour, others on the left.
fn bubble_row(s: &State, view: &RoomView, item: &Arc<TimelineRow>, event: &EventRow, style: &RowStyle, t: &Theme) -> El {
    let own = style.own;
    // Only text knows how to sit on the accent fill; cards, media and polls keep a neutral bubble.
    let accent = own && matches!(event.content, Content::Text { .. });
    let ink = if accent { Ink::on_accent(t) } else { Ink::plain(t) };
    let mut bubble = col()
        .key("bubble")
        .gap(style.layout.gap())
        .padding(10.0)
        .radius(16.0)
        .fill(if accent { t.bg_accent } else { t.bg_subtle_secondary })
        // The column around it sets the limit, or the window where that is narrower.
        .max_w_full();
    if let Some(reply) = &event.reply {
        bubble = bubble.child(reply_quote(s, t, view, event, reply, style, ink));
    }
    bubble = bubble.child(content(s, t, view, event, style, ink)).children(uploads::progress(t, view, event));
    if event.edited {
        bubble = bubble.child(edited(ink));
    }
    let mut column = col().gap(style.layout.gap()).max_w(560.0).shrink().min_w(0.0);
    if own {
        column = column.items_end();
    }
    let bar = style.hovered.then(|| action_bar(s, t, view, item, event, style));
    // Own headers are on the right, where the bar is.
    let left = 16.0 + if style.avatars { 32.0 + 8.0 } else { 0.0 };
    let beside = bar.as_ref().filter(|_| !style.grouped && !own).and_then(|(_, width)| beside_header(s, view, *width, left, 16.0));
    if !style.grouped {
        column = column.child(header(t, event, Ink::plain(t)).max_w(beside.unwrap_or(f32::INFINITY)));
    } else if style.timestamps {
        column = column.child(text(time::clock(event.ts)).font(font::BODY_XS).color(t.text_secondary));
    }
    column = column.child(bubble).children(url_preview::below(s, t, view, event));
    if let Some(chip) = thread_chip(view, event, t) {
        column = column.child(chip);
    }
    if !event.reactions.is_empty() {
        column = column.child(reactions(t, view, event));
    }
    if let Some(bar) = trailing(s, t, view, event, style, Ink::plain(t)) {
        column = column.child(bar);
    }
    // Later messages of a group keep the avatar's space, so their bubbles line up.
    let avatar_el = style.avatars.then(|| {
        let space = el().pt(2.0).w(32.0);
        if style.grouped { space } else { space.child(avatar(s, t, &event.sender, &event.sender_name, event.sender_avatar.as_ref(), 32.0)) }
    });
    let frame = row_frame(view, event, style, t).gap(8.0).items_start();
    let frame = if own { frame.justify_end() } else { frame.justify_start() };
    let frame = match (own, avatar_el) {
        (true, Some(avatar)) => frame.child(column).child(avatar),
        (true, None) => frame.child(column),
        (false, Some(avatar)) => frame.child(avatar).child(column),
        (false, None) => frame.child(column),
    };
    let Some((bar, _)) = bar else { return frame };
    let (top, _) = style.layout.padding(style.grouped);
    let top = if beside.is_some() { top + HEADER_H + style.layout.gap() } else { top };
    frame.children(hang_bar(s, view, event, style, bar, top, 16.0))
}

/// Send state, receipts and the shield beside or below a message; `None` when there is nothing.
fn trailing(s: &State, t: &Theme, view: &RoomView, event: &EventRow, style: &RowStyle, ink: Ink) -> Option<El> {
    let mut bar = row().gap(4.0).justify_end().items_start().pt(2.0);
    let mut any = false;
    match &event.send {
        // The upload's own line says it.
        SendState::Sending | SendState::Uploading { .. } | SendState::Failed { .. } if uploads::is_upload(event) => {}
        SendState::Sending | SendState::Uploading { .. } => {
            bar = bar.child(text(tr!("Sending…")).font(font::BODY_XS).color(ink.secondary));
            any = true;
        }
        SendState::Failed { recoverable, reason } => {
            let (item, view_id) = (event.item.clone(), view.id.clone());
            bar = bar.child(
                row()
                    .key(format!("{}-retry", event.id))
                    .role("button")
                    .label(tr!("Failed to send. Retry"))
                    .help(tr!("Failed to send: {reason}", reason))
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .gap(4.0)
                    .center_y()
                    .child(icon(&icons::ERROR, 14.0).color(t.icon_critical))
                    .child(text(if *recoverable { tr!("Retry") } else { tr!(ctx: "message", "Failed") }).font(font::BODY_XS).color(t.text_critical))
                    .on_press(move |s: &mut State| s.send_in(&view_id, Command::RetrySend(item.clone()))),
            );
            any = true;
        }
        SendState::Remote | SendState::Sent if style.receipts && !event.receipts.is_empty() => {
            bar = bar.child(receipts(s, t, view, event));
            any = true;
        }
        SendState::Remote | SendState::Sent => {}
    }
    match event.shield {
        Shield::None => {}
        Shield::Grey(why) => {
            bar = bar.child(icon(&icons::INFO, 14.0).color(t.icon_tertiary).help(why));
            any = true;
        }
        Shield::Red(why) => {
            bar = bar.child(icon(&icons::ERROR_SOLID, 14.0).color(t.icon_critical).help(why));
            any = true;
        }
    }
    any.then_some(bar)
}

/// The root's thread summary, below its message in the room timeline.
fn thread_chip(view: &RoomView, event: &EventRow, t: &Theme) -> Option<El> {
    let (Some(thread), Some(root), false) = (&event.thread, &event.event_id, view.is_thread) else { return None };
    let root = root.clone();
    Some(
        row()
            .key(format!("{}-thread", event.id))
            .role("button")
            .label(trn!("Open thread, {n} reply", "Open thread, {n} replies", thread.replies))
            .focusable(true)
            .cursor(Cursor::Pointer)
            .gap(6.0)
            .center_y()
            .px(8.0)
            .py(4.0)
            .radius(8.0)
            .fill(t.bg_subtle_secondary)
            .hover_fill(t.bg_tertiary_hovered)
            .self_start()
            .max_w(560.0)
            .child(icon(&icons::THREADS, 16.0).color(t.icon_secondary))
            .child(text(trn!("{n} reply", "{n} replies", thread.replies)).font(font::BODY_SM_SEMI).color(t.text_primary))
            .child(text(thread.latest.as_deref().unwrap_or("")).font(font::BODY_SM).color(t.text_secondary).shrink().truncate())
            .on_press(move |s: &mut State, tx: &mut Tx| threads::open(s, root.clone(), tx)),
    )
}

/// Receipts listed in the hover card before "and N more".
const RECEIPTS_SHOWN: usize = 6;

fn receipts_key(id: &str) -> String {
    format!("{id}-receipts")
}

fn seen_by(n: usize) -> String {
    trn!("Seen by {n} person", "Seen by {n} people", n)
}

/// A receipt sender's name and avatar, from the profile cache or their user ID.
fn profile<'a>(room: Option<&'a RoomView>, user: &'a str) -> (&'a str, Option<&'a ferrune_core::vm::MediaRef>) {
    match room.and_then(|room| room.profiles.get(user)).and_then(Option::as_ref) {
        Some(member) => (&member.name, member.avatar.as_ref()),
        None => (user.trim_start_matches('@'), None),
    }
}

/// Asks the engine for the names and avatars of receipt senders it hasn't looked up yet.
fn request_profiles(s: &mut State, receipts: &[ReadReceipt]) {
    let Some(room) = s.room_mut() else { return };
    let missing: Box<[Arc<str>]> = receipts.iter().filter(|r| !room.profiles.contains_key(&r.user)).map(|r| r.user.clone()).collect();
    if missing.is_empty() {
        return;
    }
    room.profiles.extend(missing.iter().map(|user| (user.clone(), None)));
    s.send(Command::Profiles(missing));
}

/// Up to three receipt avatars: hovering shows who has seen the message, pressing lists all.
fn receipts(s: &State, t: &Theme, view: &RoomView, event: &EventRow) -> El {
    // Threads share the open room's profile cache.
    let room = s.session().and_then(|s| s.room.as_ref());
    let (id, view_id, hover_receipts, all) = (event.id.clone(), view.id.clone(), event.receipts.clone(), event.receipts.clone());
    let mut group = row()
        .key(receipts_key(&event.id))
        .role("button")
        .label(seen_by(event.receipts.len()))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .on_hover_change(move |s: &mut State, inside: bool, _: &mut Tx| {
            if let Some(view) = s.view_mut(&view_id) {
                if inside {
                    view.receipts_hover = Some(id.clone());
                } else if view.receipts_hover.as_deref() == Some(&*id) {
                    view.receipts_hover = None;
                }
            }
            if inside {
                request_profiles(s, &hover_receipts);
            }
        })
        .on_press(move |s: &mut State| {
            request_profiles(s, &all);
            if let Some(room) = s.room_mut() {
                room.receipts_hover = None;
                if let Some(thread) = room.right.thread.as_deref_mut() {
                    thread.receipts_hover = None;
                }
                room.receipts_dialog = Some(all.clone());
            }
        });
    for (i, receipt) in event.receipts.iter().take(3).enumerate() {
        let (name, media) = profile(room, &receipt.user);
        group = group.child(el().ml(if i == 0 { 0.0 } else { -6.0 }).child(avatar(s, t, &receipt.user, name, media, 14.0)));
    }
    group
}

/// One person in the receipts card or dialog: avatar, name and when they read it.
fn receipt_row(s: &State, t: &Theme, room: Option<&RoomView>, receipt: &ReadReceipt, size: f32) -> El {
    let (name, media) = profile(room, &receipt.user);
    let mut who = col().grow(1.0).shrink().child(text(name).font(font::BODY_MD_MEDIUM).color(t.text_primary).truncate());
    if size > 24.0 {
        who = who.child(text(receipt.user.as_ref()).font(font::BODY_SM).color(t.text_secondary).truncate());
    }
    let mut line = row().gap(8.0).center_y().child(avatar(s, t, &receipt.user, name, media, size)).child(who);
    if let Some(ts) = receipt.ts {
        line = line.child(text(time::seen(ts)).font(font::BODY_XS).color(t.text_secondary));
    }
    line
}

/// The hovered message's "Seen by" card and the full receipts dialog.
pub fn receipts_layer(s: &State, t: &Theme, room: &RoomView, layer: &mut Vec<El>) {
    if !s.desktop.prefs.show_read_receipts {
        return;
    }
    for view in std::iter::once(room).chain(room.right.thread.as_deref()) {
        let Some(id) = &view.receipts_hover else { continue };
        let Some(event) = view.items.iter().find_map(|row| crate::app::event(row).filter(|e| e.id == *id)) else { continue };
        let n = event.receipts.len();
        let mut card = col()
            .key("receipts-card")
            .role("tooltip")
            .anchored(receipts_key(id), Side::Bottom, Align::End, 6.0)
            .w(260.0)
            .padding(12.0)
            .gap(8.0)
            .radius(12.0)
            .fill(t.bg_canvas_level1)
            .border(1.0, t.separator)
            .shadow(4.0, 24.0, Color::BLACK.alpha(if t.dark { 0.5 } else { 0.15 }))
            .child(text(seen_by(n)).font(font::BODY_SM_SEMI).color(t.text_secondary))
            .children(event.receipts.iter().take(RECEIPTS_SHOWN).map(|r| receipt_row(s, t, Some(room), r, 20.0)));
        if n > RECEIPTS_SHOWN {
            card = card.child(text(trn!("and {n} more · click to see all", "and {n} more · click to see all", n - RECEIPTS_SHOWN)).font(font::BODY_XS).color(t.text_secondary));
        }
        layer.push(card);
    }
    if let Some(receipts) = &room.receipts_dialog {
        let list = col()
            .key("receipts-list")
            .role("list")
            .gap(12.0)
            .max_h(420.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .children(receipts.iter().map(|r| receipt_row(s, t, Some(room), r, 32.0).role("listitem")));
        Dialog::new("receipts", seen_by(receipts.len()))
            .child(list)
            .open(true)
            .body_padded(true)
            .width(420.0)
            .fit()
            .on_close(|s: &mut State| {
                if let Some(room) = s.room_mut() {
                    room.receipts_dialog = None;
                }
            })
            .build(&t.kit(), layer);
    }
}

/// The message a reply answers; pressing it goes there.
fn reply_quote(s: &State, t: &Theme, view: &RoomView, event: &EventRow, reply: &ReplyPreview, style: &RowStyle, ink: Ink) -> El {
    let name = reply.sender_name.as_deref().unwrap_or("…");
    let in_bubble = style.layout == Layout::Bubbles;
    let own_bubble = in_bubble && style.own;
    let (name_color, _) = if own_bubble { (ink.text, Color::TRANSPARENT) } else { t.id_color(name) };
    let fill = if own_bubble { t.bg_canvas.alpha(0.18) } else if in_bubble { t.bg_canvas } else { t.bg_subtle_secondary };
    let (view_id, target) = (view.id.clone(), reply.event_id.clone());
    let mut quote = row()
        .key(format!("{}-quote", event.id))
        .role("button")
        .label(tr!("Go to the message by {name} this replies to", name))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover_fill(if own_bubble { t.bg_canvas.alpha(0.28) } else { t.bg_tertiary_hovered })
        .on_press(move |s: &mut State, tx: &mut Tx| navigate::to_reply(s, &view_id, target.clone(), tx))
        .gap(8.0)
        .pl(10.0)
        .py(4.0)
        .pr(12.0)
        .radius(8.0)
        .fill(fill)
        .border_sides([0.0, 0.0, 0.0, 3.0], if own_bubble { ink.secondary } else { t.border_interactive_secondary })
        .max_w(560.0)
        .shrink()
        .min_w(0.0);
    if style.avatars && style.layout != Layout::Irc {
        quote = quote.child(avatar(s, t, name, name, reply.sender_avatar.as_ref(), 16.0));
    }
    let quote = quote
        .child(text(name).font(font::BODY_SM_SEMI).color(name_color))
        .child(text(reply.text.as_deref().unwrap_or(tr!("Loading…"))).font(font::BODY_SM).color(ink.secondary).shrink().truncate());
    // The row lets the quote shrink where the window is narrower than its text.
    row().max_w_full().child(quote)
}

fn reactions(t: &Theme, view: &RoomView, event: &EventRow) -> El {
    row().gap(4.0).flex_wrap().children(event.reactions.iter().enumerate().map(|(i, reaction)| {
        let (item, view_id) = (event.item.clone(), view.id.clone());
        let key = reaction.key.clone();
        let mine = reaction.mine;
        let senders = reaction.senders.iter().map(|s| s.as_ref()).collect::<Vec<_>>().join(", ");
        row()
            .key(format!("{}-reaction-{i}", event.id))
            .role("button")
            .label(tr!("{senders} reacted with {emoji}", senders, emoji = reaction.key))
            .help(tr!("Reacted with {emoji} by {senders}", emoji = reaction.key, senders))
            .a11y_selected(reaction.mine)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .h(26.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(13.0)
            .fill(if reaction.mine { t.bg_accent_subtle } else { t.bg_subtle_secondary })
            .border(1.0, if reaction.mine { t.border_accent_subtle } else { Color::TRANSPARENT })
            .hover_fill(t.bg_tertiary_hovered)
            .child(text(reaction.key.as_ref()).font(font::BODY_MD))
            .child(text(reaction.count.to_string()).font(font::BODY_SM_MEDIUM).color(if reaction.mine { t.text_accent } else { t.text_secondary }))
            .on_press(move |s: &mut State| {
                if !mine && let Some(emoji) = emojis::get(&key) {
                    emoji_picker::remember(s, emoji);
                }
                s.send_in(&view_id, Command::React { item: item.clone(), key: key.to_string() });
            })
    }))
}

type Run = Box<dyn Fn(&mut State, &mut Tx)>;

/// Something to do with a message, offered in its action bar and its menu.
pub(super) struct Action {
    key: &'static str,
    pub glyph: &'static rune::Icon,
    pub label: &'static str,
    /// Stays in the short bar of a narrow message list.
    primary: bool,
    pub danger: bool,
    pub run: Run,
}

impl Action {
    fn new(key: &'static str, glyph: &'static rune::Icon, label: &'static str, run: impl Fn(&mut State, &mut Tx) + 'static) -> Self {
        Self { key, glyph, label, primary: false, danger: false, run: Box::new(run) }
    }

    fn primary(self) -> Self {
        Self { primary: true, ..self }
    }
}

/// What can be done with a message, besides the quick reactions.
pub(super) fn actions(s: &State, view: &RoomView, item: &Arc<TimelineRow>, event: &EventRow) -> Vec<Action> {
    // A thread view has no details of its own; the room's govern what may be done.
    let details = s.session().and_then(|s| s.room.as_ref()).and_then(|room| room.details.as_ref());
    let mut actions = Vec::new();
    // The emoji picker reacts in the room's timeline, not a thread's.
    if !view.is_thread {
        let (item, row) = (event.item.clone(), event.id.clone());
        actions.push(
            Action::new("react", &icons::REACTION_ADD, tr!("React"), move |s, tx| {
                emoji_picker::open(s, Target::React { item: item.clone(), row: row.clone() }, tx);
            })
            .primary(),
        );
    }
    if event.can_reply {
        let (reply, view_id) = (item.clone(), view.id.clone());
        actions.push(Action::new("reply", &icons::REPLY, tr!("Reply"), move |s, tx| composer::reply(s, &view_id, reply.clone(), tx)).primary());
    }
    if let (false, true, Some(root)) = (view.is_thread, event.can_reply, event.event_id.clone()) {
        actions.push(Action::new("thread", &icons::THREADS, tr!("Reply in thread"), move |s, tx| threads::open(s, root.clone(), tx)).primary());
    }
    if event.editable {
        let (edit, view_id) = (item.clone(), view.id.clone());
        if let Content::Poll(poll) = &event.content {
            if poll.can_edit {
                actions.push(Action::new("edit", &icons::EDIT, tr!("Edit poll"), move |s, _| {
                    if let Some(event) = crate::app::event(&edit) {
                        polls::edit(s, &view_id, event);
                    }
                }));
            }
        } else {
            actions.push(Action::new("edit", &icons::EDIT, tr!("Edit"), move |s, tx| composer::edit(s, &view_id, edit.clone(), tx)));
        }
    }
    if let (Some(details), Some(event_id)) = (details.filter(|d| d.perms.pin), event.event_id.clone()) {
        let pinned = details.pinned.contains(&event_id);
        let (glyph, label) = if pinned { (&icons::UNPIN, tr!("Unpin")) } else { (&icons::PIN, tr!("Pin")) };
        actions.push(Action::new("pin", glyph, label, move |s, _| s.send(Command::Pin { event: event_id.clone(), pinned: !pinned })));
    }
    let can_delete = event.own || details.is_some_and(|d| d.can_redact_others);
    if can_delete && !matches!(event.content, Content::Redacted) {
        let (view_id, row_id) = (view.id.clone(), event.id.clone());
        let remove = Action::new("delete", &icons::DELETE, tr!(ctx: "a message", "Remove"), move |s, _| message_menu::open_remove(s, &view_id, &row_id));
        actions.push(Action { danger: true, ..remove });
    }
    if let Content::Sticker(media) = &event.content {
        let media = media.clone();
        actions.push(Action::new("add-sticker", &icons::STICKER, tr!("Add to my stickers"), move |s, _| stickers::add_received(s, &media)));
    }
    let copy = event.content.summary();
    actions.push(Action::new("copy", &icons::COPY, tr!("Copy text"), move |_, tx| {
        tx.copy(copy.to_string());
    }));
    actions
}

pub(super) fn quick_reactions(s: &State, t: &Theme, view: &RoomView, event: &EventRow, key: &str, count: usize) -> impl Iterator<Item = El> {
    const DEFAULTS: [&str; QUICK_REACTIONS] = ["👍", "❤️", "😂", "😮", "🎉"];
    let recent = s.session().map_or(&[][..], |session| session.emoji.recent.as_slice());
    let defaults = DEFAULTS.into_iter().filter_map(emojis::get).filter(move |emoji| !recent.contains(emoji));
    recent.iter().copied().chain(defaults).take(count).enumerate().map(move |(i, choice)| {
        let (item, view_id) = (event.item.clone(), view.id.clone());
        let emoji = choice.as_str();
        el().key(format!("{key}-quick-{i}"))
            .role("button")
            .label(tr!("React with {emoji}", emoji))
            .focusable(true)
            .cursor(Cursor::Pointer)
            .size(BAR_BUTTON, BAR_BUTTON)
            .radius(6.0)
            .center()
            .hover_fill(t.bg_tertiary_hovered)
            .child(text(emoji).font(font::BODY_LG))
            .on_press(move |s: &mut State| {
                message_menu::close_menu(s);
                emoji_picker::remember(s, choice);
                s.send_in(&view_id, Command::React { item: item.clone(), key: emoji.to_owned() });
            })
    })
}

/// The hovered message's action bar and its width: every action, or the few most used where the
/// message list is narrow. The menu behind "More" always has them all.
fn action_bar(s: &State, t: &Theme, view: &RoomView, item: &Arc<TimelineRow>, event: &EventRow, style: &RowStyle) -> (El, f32) {
    let short = list_width(s, view) < FULL_BAR_FROM;
    let reactions = match (short, view.is_thread) {
        (false, _) => QUICK_REACTIONS,
        // In place of the picker.
        (true, true) => 1,
        (true, false) => 0,
    };
    let mut buttons: Vec<El> = quick_reactions(s, t, view, event, &event.id, reactions).collect();
    for action in actions(s, view, item, event).into_iter().filter(|action| action.primary || !short) {
        buttons.push(
            el().key(format!("{}-{}", event.id, action.key))
                .role("button")
                .label(action.label)
                .help(action.label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .size(BAR_BUTTON, BAR_BUTTON)
                .radius(6.0)
                .center()
                .hover_fill(t.bg_tertiary_hovered)
                .child(icon(action.glyph, 18.0).color(t.icon_secondary))
                .on_press(action.run),
        );
    }
    buttons.push(message_menu::button(t, view, event));
    let width = buttons.len() as f32 * (BAR_BUTTON + BAR_GAP) - BAR_GAP + 2.0 * BAR_PAD;
    // A bubble of a group says when it was sent here: a line of its own would move the message
    // from under the pointer.
    let clock = (style.layout == Layout::Bubbles && style.grouped && !style.timestamps)
        .then(|| text(time::clock(event.ts)).font(font::BODY_XS).color(t.text_secondary).px(4.0));
    let bar = row()
        .key(format!("{}-actions", event.id))
        .role("toolbar")
        .h(BAR_H)
        .px(BAR_PAD)
        .gap(BAR_GAP)
        .center_y()
        .radius(8.0)
        .fill(t.bg_canvas)
        .border(1.0, t.separator)
        .shadow(2.0, 8.0, Color::BLACK.alpha(if t.dark { 0.4 } else { 0.08 }))
        .children(clock)
        .children(buttons)
        // Between its buttons the bar is still the bar, not the message under it.
        .on_press(TxHandler::any(|tx| tx.live_only()))
        .preserve_focus_on_press(true);
    (opens_menu(bar, view, event), width)
}

/// How much of the width of `view`'s message list the window shows.
fn list_width(s: &State, view: &RoomView) -> f32 {
    let (room, thread) = s.list_widths.get();
    if view.is_thread { thread } else { room }
}

/// The room a header has left of an action bar `bar` wide, when both fit on the header's line:
/// the header starts `left` points into the row and the bar ends `right` points before its end.
fn beside_header(s: &State, view: &RoomView, bar: f32, left: f32, right: f32) -> Option<f32> {
    Some(list_width(s, view) - left - right - bar - 8.0).filter(|room| *room >= MIN_HEADER)
}

/// The action bar in its place on a row, and what it is placed by: on top of the part of the row
/// from `top` points down, or under the row where the message list has no space above.
fn hang_bar(s: &State, view: &RoomView, event: &EventRow, style: &RowStyle, bar: El, top: f32, right: f32) -> [El; 2] {
    let clear = format!("{}-{}-clear", view.id, event.id);
    let (_, bottom) = style.layout.padding(style.grouped);
    let list = if view.is_thread { "thread-timeline" } else { "timeline" };
    [
        el().key(clear.clone()).pin(Some(0.0), Some(top), None, Some(bottom)).w((list_width(s, view) - right).max(0.0)),
        // A message taller than the list keeps its bar out of view rather than over it.
        bar.anchored(clear, Side::Top, Align::End, 0.0).anchored_in(list).anchored_margin(0.0).anchored_shift(false),
    ]
}

fn content(s: &State, t: &Theme, view: &RoomView, event: &EventRow, style: &RowStyle, ink: Ink) -> El {
    match &event.content {
        Content::Text { kind, body, only_emoji } => {
            let color = if *kind == TextKind::Notice { ink.secondary } else { ink.text };
            if *only_emoji {
                return text(body.plain()).key("text").font(font::MESSAGE_EMOJI).color(ink.text).selectable(true);
            }
            let rendered = rich_text_in(t, body, ink, style.layout.text());
            if *kind == TextKind::Emote {
                return row()
                    .gap(4.0)
                    .child(text(format!("* {}", event.sender_name)).font(style.layout.text()).color(color))
                    .child(rendered.grow(1.0).shrink());
            }
            rendered
        }
        Content::Image(media) | Content::Sticker(media) => image(s, t, event, media, false, style, ink),
        Content::Video(media) => image(s, t, event, media, true, style, ink),
        Content::Audio(media) => col()
            .gap(4.0)
            .child(player::audio(s, t, view, event, media))
            .children(media.caption.as_ref().map(|caption| rich_text_in(t, caption, ink, style.layout.text()))),
        Content::File(media) => file(t, media),
        Content::Location(shared) => location::content(s, t, view, event, shared),
        Content::LiveLocation(share) => location::live(s, t, view, event, share),
        Content::Poll(poll) => polls::content(s, t, view, event, poll),
        Content::Redacted => muted_line_ink(t, &icons::DELETE, tr!("Message deleted"), style, ink),
        Content::Undecryptable { reason } => muted_line_ink(t, &icons::LOCK_SOLID, reason, style, ink),
        Content::Call(line) => muted_line_ink(t, &icons::VIDEO_CALL_SOLID, line, style, ink),
        Content::Unsupported(line) => muted_line_ink(t, &icons::INFO, line, style, ink),
        Content::State { text: line, .. } => muted_line_ink(t, &icons::INFO, line, style, ink),
    }
}

pub(super) fn muted_line(t: &Theme, glyph: &'static rune::Icon, line: &str) -> El {
    row()
        .gap(6.0)
        .center_y()
        .child(icon(glyph, 16.0).color(t.icon_tertiary))
        .child(text(line).font(font::MESSAGE.italic()).color(t.text_secondary).wrap().shrink())
}

fn muted_line_ink(t: &Theme, glyph: &'static rune::Icon, line: &str, style: &RowStyle, ink: Ink) -> El {
    row()
        .gap(6.0)
        .center_y()
        .child(icon(glyph, 16.0).color(if style.layout == Layout::Bubbles && style.own { ink.secondary } else { t.icon_tertiary }))
        .child(text(line).font(style.layout.text().italic()).color(ink.secondary).wrap().shrink())
}

fn image(s: &State, t: &Theme, event: &EventRow, media: &Media, video: bool, style: &RowStyle, ink: Ink) -> El {
    let (w, h) = fit(media.width.unwrap_or(320), media.height.unwrap_or(240), 360.0, 320.0);
    let source = media.thumbnail.as_ref().unwrap_or(&media.source);
    let px = (w.max(h) * 2.0) as u32;
    let id = event.id.clone();
    let mut frame = el()
        .key(format!("{}-media", event.id))
        .role("button")
        .label(media.name.as_ref())
        .help(tr!(ctx: "image", "View"))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(w, h)
        .radius(12.0)
        .clip_rounded(12.0)
        .fill(t.bg_subtle_secondary)
        .center()
        .on_press(move |s: &mut State| lightbox::open(s, &id));
    if let Some(pixels) = s.images.pixels(s.engine.as_ref(), source, MediaSize::Thumbnail(px)) {
        frame = frame.pixels_fit(&pixels, SurfaceFit::Fill);
    } else if s.images.failed(source, MediaSize::Thumbnail(px)) {
        frame = frame.child(icon(&icons::IMAGE, 32.0).color(t.icon_tertiary));
    }
    if video {
        frame = frame.child(
            el().size(48.0, 48.0).radius(24.0).fill(Color::BLACK.alpha(0.55)).center().child(icon(&icons::PLAY_SOLID, 24.0).color(Color::WHITE)),
        );
        if let Some(ms) = media.duration_ms {
            frame = frame.child(
                el().pin(Some(8.0), None, None, Some(8.0))
                    .px(6.0)
                    .h(20.0)
                    .radius(6.0)
                    .center()
                    .fill(Color::BLACK.alpha(0.55))
                    .child(text(time::length(ms as f64 / 1000.0)).font(font::BODY_XS).color(Color::WHITE)),
            );
        }
    }
    let mut column = col().gap(4.0).child(frame);
    if let Some(caption) = &media.caption {
        column = column.child(rich_text_in(t, caption, ink, style.layout.text()));
    }
    column
}

pub(super) fn fit(w: u32, h: u32, max_w: f32, max_h: f32) -> (f32, f32) {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let scale = (max_w / w).min(max_h / h).min(1.0);
    ((w * scale).max(48.0), (h * scale).max(48.0))
}

pub(super) fn file(t: &Theme, media: &Media) -> El {
    let size = media.size.map(ferrune_core::file_size).unwrap_or_default();
    let mut card = row()
        .gap(12.0)
        .padding(12.0)
        .radius(12.0)
        .fill(t.bg_subtle_secondary)
        .max_w(420.0)
        .center_y()
        .child(el().size(40.0, 40.0).radius(20.0).fill(t.bg_canvas).center().child(icon(&icons::DOCUMENT, 22.0).color(t.icon_primary)))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .child(text(media.name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).truncate())
                .child(text(size).font(font::BODY_SM).color(t.text_secondary)),
        );
    card = card.child(download_button(t, &format!("download-{}", media.source.key()), media, 32.0));
    card
}

/// Asks where to save `media`, and saves it there.
pub(super) fn download_button(t: &Theme, key: &str, media: &Media, size: f32) -> El {
    let source = media.source.clone();
    let name = media.name.clone();
    el().key(key)
        .role("button")
        .label(tr!("Download"))
        .help(tr!("Download"))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(size, size)
        .radius(size / 2.0)
        .center()
        .hover_fill(t.bg_tertiary_hovered)
        .child(icon(&icons::DOWNLOAD, 20.0).color(t.icon_secondary))
        .on_press(move |_: &mut State, tx: &mut Tx| downloads::save_as(source.clone(), &name, tx))
}

/// Formatted message text as Rune rich text blocks.
fn rich_text_in(t: &Theme, rich: &RichText, ink: Ink, body: TextStyle) -> El {
    if let [Block::Paragraph(inline)] = &*rich.blocks {
        return inline_el(inline, body, ink).key("text");
    }
    col().key("text").gap(6.0).children(rich.blocks.iter().map(|block| block_el(t, block, ink, body)))
}

fn block_el(t: &Theme, block: &Block, ink: Ink, body: TextStyle) -> El {
    match block {
        Block::Paragraph(inline) => inline_el(inline, body, ink),
        Block::Heading(level, inline) => {
            let style = match level {
                1 => font::HEADING_MD,
                2 => font::HEADING_SM,
                _ => font::BODY_LG_SEMI,
            };
            inline_el(inline, style, ink)
        }
        Block::Quote(blocks) => col()
            .gap(4.0)
            .pl(12.0)
            .border_sides([0.0, 0.0, 0.0, 3.0], ink.secondary)
            .children(blocks.iter().map(|b| block_el(t, b, Ink { text: ink.secondary, ..ink }, body))),
        Block::Code { text: code, .. } => el()
            .padding(12.0)
            .radius(8.0)
            .fill(ink.code_bg)
            .max_w_full()
            .child(text(code.as_ref()).font(font::CODE).color(ink.text).wrap().selectable(true)),
        Block::List { start, items } => col().gap(2.0).children(items.iter().enumerate().map(|(i, item)| {
            let marker = match start {
                Some(n) => format!("{}.", n + i as u64),
                None => "•".to_owned(),
            };
            row()
                .gap(8.0)
                .child(text(marker).font(body).color(ink.secondary).w(20.0))
                .child(col().grow(1.0).shrink().gap(2.0).children(item.iter().map(|b| block_el(t, b, ink, body))))
        })),
        Block::Rule => el().h(1.0).fill(t.separator).my(4.0),
    }
}

fn inline_el(inline: &Inline, style: TextStyle, ink: Ink) -> El {
    let mut spans = Vec::with_capacity(inline.spans.len());
    let mut links = Vec::new();
    let mut strikes = Vec::new();
    for span in &*inline.spans {
        let (start, end) = (span.range.start as usize, span.range.end as usize);
        let base = Span::new(start, end);
        match &span.style {
            InlineStyle::Bold => spans.push(base.bold()),
            InlineStyle::Italic => spans.push(base.italic()),
            InlineStyle::Underline => spans.push(base.underline(ink.text)),
            InlineStyle::Strike => strikes.push((start, end, None)),
            InlineStyle::Code => spans.push(base.mono().bg(ink.code_bg, 2.0)),
            InlineStyle::Superscript | InlineStyle::Subscript => spans.push(base.size(style.size * 0.75)),
            InlineStyle::Spoiler => spans.push(base.color(ink.text).bg(ink.text, 1.0)),
            InlineStyle::Color(rgb) => spans.push(base.color(Color::srgb(*rgb))),
            InlineStyle::Link(url) => {
                spans.push(base.color(ink.link).underline(ink.link));
                links.push(Link::new(start..end, url.as_ref()));
            }
            InlineStyle::Mention(target) => {
                spans.push(base.color(ink.accent).weight(600.0).bg(ink.code_bg, 2.0));
                links.push(Link::new(start..end, target.as_ref()));
            }
        }
    }
    let mut el = rich(inline.text.as_ref(), spans).font(style).color(ink.text).wrap().selectable(true);
    for link in links {
        el = el.link(link);
    }
    if !strikes.is_empty() {
        el = el.strikes(strikes);
    }
    el.on_link(|s: &mut State, target: &str, tx: &mut Tx| {
        if ruma::MatrixToUri::parse(target).is_ok() || ruma::MatrixUri::parse(target).is_ok() {
            s.send(Command::OpenLink(target.to_owned()));
        } else {
            tx.open_url(target).ok();
        }
    })
}

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime};

    use super::*;
    use crate::{app::ComposerMode, ui::{self, scenes::SCENES}};

    const LAYOUTS: [MessageLayout; 3] = [MessageLayout::Modern, MessageLayout::Irc, MessageLayout::Bubbles];
    const LINKS: [&str; 5] = ["l1", "l2", "l3", "l4", "l5"];

    fn window(scene: &str, layout: MessageLayout, size: (f32, f32)) -> Runtime<State> {
        let mut state = State::new(None, crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into()));
        SCENES.iter().find(|(name, _)| *name == scene).expect("scene").1(&mut state);
        state.desktop.prefs.message_layout = layout;
        let room = state.room_mut().expect("the room");
        room.hover = None;
        if let Some(thread) = &mut room.right.thread {
            thread.hover = None;
        }
        let mut rt = Runtime::new(state, ui::view, size, Env { system_dark: false, scale: 1.0 });
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Runtime<State>) {
        // A hover waiting to be handed over isn't a frame to draw, so rest comes no sooner than it.
        for frame in 0..100 {
            if !rt.frame(1.0 / 15.0) && frame >= 5 {
                return;
            }
        }
        panic!("the view never came to rest");
    }

    /// The element `key` inside the message list `list`.
    fn rect(rt: &Runtime<State>, list: &str, key: &str) -> Option<[f32; 4]> {
        let within = format!("/{list}/");
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && e.path.contains(&within)).map(|e| e.rect)
    }

    /// Where the text that holds message `id`'s link is drawn.
    fn text_rect(rt: &Runtime<State>, list: &str, id: &str) -> [f32; 4] {
        let within = format!("/{list}/");
        let elements = rt.elements();
        let link = elements.iter().find(|e| e.key.as_deref() == Some(&*url(id)) && e.path.contains(&within)).expect("the link");
        let (path, _) = link.path.rsplit_once("#link-").expect("a link in a text");
        elements.iter().find(|e| e.path == path).expect("its text").rect
    }

    fn url(id: &str) -> String {
        format!("https://example.org/design/{id}/room-list-and-timeline")
    }

    fn overlap(a: [f32; 4], b: [f32; 4]) -> bool {
        a[0] < b[0] + b[2] - 0.5 && b[0] < a[0] + a[2] - 0.5 && a[1] < b[1] + b[3] - 0.5 && b[1] < a[1] + a[3] - 0.5
    }

    fn inside(inner: [f32; 4], outer: [f32; 4]) -> bool {
        inner[0] >= outer[0] - 0.5
            && inner[1] >= outer[1] - 0.5
            && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5
            && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5
    }

    /// Scrolls to message `id`, points at the right end of the first line of its link and lets
    /// the bar show.
    fn point_at_link(rt: &mut Runtime<State>, list: &'static str, id: &'static str) -> (f32, f32) {
        rt.pointer_leave();
        rt.update(move |_: &mut State, tx: &mut Tx| tx.scroll_center_in_instant(list, id));
        settle(rt);
        let (link, text) = (rect(rt, list, &url(id)).expect("the link"), text_rect(rt, list, id));
        let y = link[1] + 8.0;
        let mut x = (link[0] + link[2]).min(text[0] + text[2]) - 2.0;
        loop {
            assert!(x > link[0], "{id}: no link on the first line");
            rt.pointer_move(x, y);
            rt.frame(0.0);
            if rt.cursor() == Cursor::Pointer {
                break;
            }
            x -= 8.0;
        }
        settle(rt);
        (x, y)
    }

    fn click(rt: &mut Runtime<State>, (x, y): (f32, f32)) {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    fn labels(rt: &Runtime<State>, within: &str) -> Vec<String> {
        let within = format!("/{within}/");
        rt.elements().into_iter().filter(|e| e.path.contains(&within) && matches!(e.role, "button" | "menuitem")).filter_map(|e| e.accessible_name).collect()
    }

    /// Presses "More" in the bar of message `id`, and says whether its menu opened.
    fn more(rt: &mut Runtime<State>, list: &str, id: &str) -> bool {
        let [x, y, w, h] = rect(rt, list, &format!("message-menu-{id}-trigger")).expect("the More button");
        rt.pointer_move(x + w / 2.0, y + h / 2.0);
        click(rt, (x + w / 2.0, y + h / 2.0));
        !labels(rt, &format!("message-menu-{id}-menu")).is_empty()
    }

    /// Hovers and clicks every link of `list`, checking the bar against all the message shows.
    fn check_links(scene: &str, layout: MessageLayout, width: f32, list: &'static str) {
        let mut rt = window(scene, layout, (width, 1000.0));
        for id in LINKS {
            let at = point_at_link(&mut rt, list, id);
            let context = format!("{scene} {layout:?} at {width}, {id}");
            let bar = rect(&rt, list, &format!("{id}-actions")).unwrap_or_else(|| panic!("{context}: no bar"));
            let content = [url(id), format!("{id}-quote"), format!("{id}-reaction-0")];
            let content = content.iter().filter_map(|key| rect(&rt, list, key)).chain([text_rect(&rt, list, id)]);
            for part in content {
                assert!(!overlap(bar, part), "{context}: the bar {bar:?} covers {part:?}");
            }
            let shown = rect(&rt, "root", list).expect("the list");
            assert!(inside(bar, shown) && inside(bar, [0.0, 0.0, width, 1000.0]), "{context}: the bar {bar:?} is cut off");
            click(&mut rt, at);
            assert_eq!(rt.take_url_requests(), [url(id)], "{context}");
        }
    }

    #[test]
    fn the_action_bar_keeps_off_the_message_and_its_links() {
        for layout in LAYOUTS {
            check_links("links", layout, 720.0, "timeline");
            check_links("links", layout, 1280.0, "timeline");
            check_links("links-thread", layout, 720.0, "thread-timeline");
        }
    }

    #[test]
    fn the_pointer_reaches_the_bar_across_the_message_above() {
        for layout in LAYOUTS {
            for width in [720.0, 1280.0] {
                let mut rt = window("links", layout, (width, 1000.0));
                point_at_link(&mut rt, "timeline", "l2");
                let text = text_rect(&rt, "timeline", "l2");
                let from = [text[0] + 4.0, text[1] + 8.0];
                rt.pointer_move(from[0], from[1]);
                settle(&mut rt);
                let bar = rect(&rt, "timeline", "l2-actions").expect("the bar");
                // Between two buttons.
                let to = [bar[0] + bar[2] / 2.0, bar[1] + bar[3] / 2.0];
                for step in 1..=8 {
                    let k = step as f32 / 8.0;
                    rt.pointer_move(from[0] + (to[0] - from[0]) * k, from[1] + (to[1] - from[1]) * k);
                    rt.frame(1.0 / 60.0);
                }
                settle(&mut rt);
                assert_eq!(rect(&rt, "timeline", "l2-actions"), Some(bar), "{layout:?} at {width}");
                assert!(more(&mut rt, "timeline", "l2"), "{layout:?} at {width}: More opens the menu");
            }
        }
    }

    #[test]
    fn the_bar_goes_below_a_message_at_the_top_of_the_list() {
        for layout in LAYOUTS {
            let mut rt = window("links", layout, (720.0, 480.0));
            rt.update(|_, tx: &mut Tx| tx.scroll_key_to("l2", 0.0));
            settle(&mut rt);
            let text = text_rect(&rt, "timeline", "l2");
            rt.pointer_move(text[0] + 4.0, text[1] + 8.0);
            settle(&mut rt);
            let bar = rect(&rt, "timeline", "l2-actions").expect("the bar");
            assert!(!overlap(bar, text), "{layout:?}: the bar {bar:?} covers {text:?}");
            assert!(inside(bar, rect(&rt, "root", "timeline").expect("the list")), "{layout:?}: the bar {bar:?} is cut off");
            // The message below doesn't take what is pressed on it.
            assert!(more(&mut rt, "timeline", "l2"), "{layout:?}: More opens the menu");
        }
    }

    #[test]
    fn a_narrow_list_has_a_short_bar_and_the_rest_in_its_menu() {
        for (scene, list) in [("links", "timeline"), ("links-thread", "thread-timeline")] {
            for id in ["l2", "l4"] {
                let shown = |width: f32| {
                    let mut rt = window(scene, MessageLayout::Modern, (width, 1000.0));
                    point_at_link(&mut rt, list, id);
                    let bar = labels(&rt, &format!("{id}-actions"));
                    assert!(more(&mut rt, list, id));
                    (bar, labels(&rt, &format!("message-menu-{id}-menu")))
                };
                let (short, menu) = shown(720.0);
                assert!(short.len() <= 4, "{short:?}");
                let (bar, _) = shown(1280.0);
                for action in bar.iter().filter(|label| *label != tr!("More actions")) {
                    assert!(menu.contains(action), "{action} is missing from {menu:?}");
                }
            }
        }
        let mut rt = window("links", MessageLayout::Modern, (1280.0, 1000.0));
        point_at_link(&mut rt, "timeline", "l4");
        assert!(labels(&rt, "l4-actions").len() > 10, "a wide list keeps every action in the bar");
    }

    #[test]
    fn a_drag_over_other_messages_brings_up_no_bar_on_them() {
        for layout in LAYOUTS {
            let mut rt = window("links", layout, (1280.0, 1000.0));
            point_at_link(&mut rt, "timeline", "l2");
            let end = |rt: &Runtime<State>, id: &str| {
                let [x, y, w, h] = text_rect(rt, "timeline", id);
                (x + w - 2.0, y + h - 6.0)
            };
            let (from, to) = (end(&rt, "l2"), end(&rt, "l4"));
            rt.pointer_move(from.0, from.1);
            rt.pointer_down(from.0, from.1);
            settle(&mut rt);
            rt.pointer_move(to.0, to.1);
            settle(&mut rt);
            assert_eq!(rect(&rt, "timeline", "l4-actions"), None, "{layout:?}");
            rt.pointer_up(to.0, to.1);
            settle(&mut rt);
            rt.pointer_move(to.0 - 1.0, to.1);
            settle(&mut rt);
            assert!(rect(&rt, "timeline", "l4-actions").is_some(), "{layout:?}: the bar is back after the drag");
        }
    }

    #[test]
    fn quick_reactions_follow_the_five_most_recent_choices() {
        use rune::a11y::{Action, ActionData};

        let mut rt = window("links", MessageLayout::Modern, (1280.0, 1000.0));
        let choices = |emoji: [&str; 5]| emoji.map(|emoji| tr!("React with {emoji}", emoji));
        point_at_link(&mut rt, "timeline", "l2");
        assert!(rt.accessibility_action("l2-quick-4", Action::Click, None));
        settle(&mut rt);
        assert!(labels(&rt, "l2-actions").starts_with(&choices(["🎉", "👍", "❤️", "😂", "😮"])));

        for (name, emoji) in [("rocket", "🚀"), ("pizza", "🍕"), ("taco", "🌮"), ("penguin", "🐧"), ("koala", "🐨")] {
            assert!(rt.accessibility_action("emoji-button", Action::Click, None));
            settle(&mut rt);
            assert!(rt.accessibility_action("emoji-search", Action::SetValue, Some(ActionData::Value(name.into()))));
            settle(&mut rt);
            assert!(rt.accessibility_action(&format!("emoji-{emoji}"), Action::Click, None));
            settle(&mut rt);
        }
        point_at_link(&mut rt, "timeline", "l2");
        let expected = choices(["🐨", "🐧", "🌮", "🍕", "🚀"]);
        assert!(labels(&rt, "l2-actions").starts_with(&expected));
        assert!(more(&mut rt, "timeline", "l2"));
        assert!(labels(&rt, "message-menu-l2-menu").starts_with(&expected));
        assert!(rt.accessibility_action("message-menu-l2-quick-3", Action::Click, None));
        settle(&mut rt);
        assert!(labels(&rt, "message-menu-l2-menu").is_empty());
        point_at_link(&mut rt, "timeline", "l2");
        assert!(labels(&rt, "l2-actions").starts_with(&choices(["🍕", "🐨", "🐧", "🌮", "🚀"])));
    }

    #[test]
    fn a_restored_session_shows_the_last_five_distinct_emoji() {
        let mut rt = window("links", MessageLayout::Modern, (1280.0, 1000.0));
        rt.update(|s, tx| {
            let session = s.session_mut().unwrap();
            let account = session.account.clone();
            let room = session.room.take().unwrap();
            let recent_emoji = ["🐧", "❤️", "unknown", "🐧", "🚀", "🌮", "🍕", "🎉"].map(String::from).into();
            s.apply(ferrune_core::Event::LoggedIn { account, recent_emoji }, tx);
            s.open_room(room.id.clone(), tx);
            *s.room_mut().unwrap() = room;
        });
        point_at_link(&mut rt, "timeline", "l2");
        let expected = ["🐧", "❤️", "🚀", "🌮", "🍕"].map(|emoji| tr!("React with {emoji}", emoji));
        assert!(labels(&rt, "l2-actions").starts_with(&expected));
        assert!(more(&mut rt, "timeline", "l2"));
        assert!(labels(&rt, "message-menu-l2-menu").starts_with(&expected));
    }

    #[test]
    fn replying_from_the_menu_puts_the_caret_in_the_composer() {
        let mut rt = window("links", MessageLayout::Modern, (720.0, 1000.0));
        point_at_link(&mut rt, "timeline", "l2");
        assert!(more(&mut rt, "timeline", "l2"));
        rt.click_by_role_in("message-menu-l2-menu", "menuitem", tr!("Reply"));
        settle(&mut rt);
        let room = rt.state.room_mut().expect("the room");
        assert!(matches!(&room.mode, ComposerMode::Reply(row) if &*row_key(row) == "l2"));
        assert!(room.composer.focused);
        assert!(labels(&rt, "message-menu-l2-menu").is_empty(), "the menu closes");
    }
}
