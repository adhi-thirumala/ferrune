//! One timeline row: Element's modern layout with grouped senders, reply quotes, media,
//! reactions, receipts and the hover action bar.

use std::sync::Arc;

use ferrune_core::{
    Command,
    vm::{
        Block, Content, EventRow, Inline, InlineStyle, Media, MediaSize, ReplyPreview, RichText, SendState, Shield,
        TextKind, TimelineRow,
    },
};
use rune::{Color, Cursor, El, Link, Span, SurfaceFit, Tx, col, el, icon, rich, row, text};

use crate::{
    app::{ComposerMode, RoomView, State},
    icons,
    theme::{Theme, font},
    ui::{
        emoji_picker::{self, Target},
        lightbox, threads, time,
        widgets::avatar,
    },
};

/// Messages from one sender closer together than this share a header.
const GROUP_MS: i64 = 5 * 60 * 1000;
const GUTTER: f32 = 56.0;
pub const QUICK_REACTIONS: [&str; 5] = ["👍", "❤️", "😂", "😮", "🎉"];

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
    match &**item {
        TimelineRow::DateDivider { ts } => divider(t, &time::divider(*ts)),
        TimelineRow::ReadMarker => el().h(1.0).mx(16.0).my(4.0).fill(t.border_accent_subtle).label("New messages"),
        TimelineRow::Start => el().h(24.0),
        TimelineRow::Event(event) if !event.is_message() => state_row(t, event),
        TimelineRow::Event(event) => {
            let grouped = index.checked_sub(1).and_then(|i| view.items.get(i)).is_some_and(|prev| match &**prev {
                TimelineRow::Event(prev) => {
                    prev.is_message() && prev.sender == event.sender && event.ts - prev.ts < GROUP_MS
                }
                _ => false,
            });
            message_row(s, view, item, event, grouped, t)
        }
    }
}

fn divider(t: &Theme, label: &str) -> El {
    row()
        .role("separator")
        .label(label)
        .px(16.0)
        .py(12.0)
        .gap(12.0)
        .center_y()
        .child(el().h(1.0).grow(1.0).fill(t.separator))
        .child(text(label).font(font::BODY_SM_SEMI).color(t.text_secondary))
        .child(el().h(1.0).grow(1.0).fill(t.separator))
}

fn state_row(t: &Theme, event: &EventRow) -> El {
    let Content::State(line) = &event.content else { return el() };
    row()
        .key(event.id.as_ref())
        .pl(GUTTER + 16.0)
        .pr(16.0)
        .py(2.0)
        .child(text(line.as_ref()).font(font::BODY_SM).color(t.text_secondary).wrap().grow(1.0).shrink())
}

fn message_row(s: &State, view: &RoomView, item: &Arc<TimelineRow>, event: &EventRow, grouped: bool, t: &Theme) -> El {
    let hovered = view.hover.as_deref() == Some(&*event.id) || view.menu.as_deref() == Some(&*event.id);
    let (name_color, _) = t.id_color(&event.sender);

    let gutter = if grouped {
        let stamp = text(time::clock(event.ts)).font(font::BODY_XS).color(t.text_secondary).opacity(if hovered { 1.0 } else { 0.0 });
        el().w(GUTTER).pt(4.0).child(stamp)
    } else {
        el().w(GUTTER).pt(2.0).child(avatar(s, t, &event.sender, &event.sender_name, event.sender_avatar.as_ref(), 32.0))
    };

    let mut body = col().grow(1.0).shrink().gap(4.0);
    if !grouped {
        body = body.child(
            row()
                .gap(8.0)
                .center_y()
                .child(text(event.sender_name.as_ref()).font(font::BODY_MD_SEMI).color(name_color).shrink().truncate())
                .child(text(time::clock(event.ts)).font(font::BODY_XS).color(t.text_secondary)),
        );
    }
    if let Some(reply) = &event.reply {
        body = body.child(reply_quote(s, t, reply));
    }
    body = body.child(content(s, t, event));
    if event.edited {
        body = body.child(text("(edited)").font(font::BODY_XS).color(t.text_secondary));
    }
    if let (Some(thread), Some(root), false) = (&event.thread, &event.event_id, view.is_thread) {
        let replies = format!("{} {}", thread.replies, if thread.replies == 1 { "reply" } else { "replies" });
        let root = root.clone();
        body = body.child(
            row()
                .key(format!("{}-thread", event.id))
                .role("button")
                .label(format!("Open thread, {replies}"))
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
                .child(text(replies).font(font::BODY_SM_SEMI).color(t.text_primary))
                .child(text(thread.latest.as_deref().unwrap_or("")).font(font::BODY_SM).color(t.text_secondary).shrink().truncate())
                .on_press(move |s: &mut State, tx: &mut Tx| threads::open(s, root.clone(), tx)),
        );
    }
    if !event.reactions.is_empty() {
        body = body.child(reactions(t, view, event));
    }

    let mut trailing = row().w(64.0).gap(4.0).justify_end().items_start().pt(2.0);
    match event.send {
        SendState::Sending => trailing = trailing.child(text("Sending…").font(font::BODY_XS).color(t.text_secondary)),
        SendState::Failed { recoverable } => {
            let (item, view_id) = (event.item.clone(), view.id.clone());
            trailing = trailing.child(
                row()
                    .key(format!("{}-retry", event.id))
                    .role("button")
                    .label("Failed to send. Retry")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .gap(4.0)
                    .center_y()
                    .child(icon(&icons::ERROR, 14.0).color(t.icon_critical))
                    .child(text(if recoverable { "Retry" } else { "Failed" }).font(font::BODY_XS).color(t.text_critical))
                    .on_press(move |s: &mut State| s.send_in(&view_id, Command::RetrySend(item.clone()))),
            );
        }
        SendState::Remote | SendState::Sent => {
            for (i, user) in event.receipts.iter().take(3).enumerate() {
                trailing = trailing.child(
                    el().key(format!("{}-receipt-{i}", event.id)).ml(if i == 0 { 0.0 } else { -6.0 }).child(avatar(s, t, user, user.trim_start_matches('@'), None, 14.0)),
                );
            }
        }
    }
    match event.shield {
        Shield::None => {}
        Shield::Grey(why) => trailing = trailing.child(icon(&icons::INFO, 14.0).color(t.icon_tertiary).help(why)),
        Shield::Red(why) => trailing = trailing.child(icon(&icons::ERROR_SOLID, 14.0).color(t.icon_critical).help(why)),
    }

    let (id, hover_view) = (event.id.clone(), view.id.clone());
    let mut row_el = row()
        .key(event.id.as_ref())
        .role("article")
        .label(format!("{}: {}", event.sender_name, event.content.summary()))
        .pl(16.0)
        .pr(16.0)
        .pt(if grouped { 2.0 } else { 12.0 })
        .pb(2.0)
        .fill(if hovered { t.bg_subtle_secondary } else { Color::TRANSPARENT })
        .on_hover_change(move |s: &mut State, inside: bool, _: &mut Tx| {
            if let Some(view) = s.view_mut(&hover_view) {
                if inside {
                    view.hover = Some(id.clone());
                } else if view.hover.as_deref() == Some(&*id) {
                    view.hover = None;
                }
            }
        })
        .child(gutter)
        .child(body)
        .child(trailing);
    if hovered {
        row_el = row_el.child(action_bar(s, t, view, item, event));
    }
    row_el
}

fn reply_quote(s: &State, t: &Theme, reply: &ReplyPreview) -> El {
    let name = reply.sender_name.as_deref().unwrap_or("…");
    let (name_color, _) = t.id_color(name);
    row()
        .gap(8.0)
        .pl(10.0)
        .py(4.0)
        .pr(12.0)
        .radius(8.0)
        .fill(t.bg_subtle_secondary)
        .border_sides([0.0, 0.0, 0.0, 3.0], t.border_interactive_secondary)
        .self_start()
        .max_w(560.0)
        .child(avatar(s, t, name, name, reply.sender_avatar.as_ref(), 16.0))
        .child(text(name).font(font::BODY_SM_SEMI).color(name_color))
        .child(text(reply.text.as_deref().unwrap_or("Loading…")).font(font::BODY_SM).color(t.text_secondary).shrink().truncate())
}

fn reactions(t: &Theme, view: &RoomView, event: &EventRow) -> El {
    row().gap(4.0).flex_wrap().children(event.reactions.iter().enumerate().map(|(i, reaction)| {
        let (item, view_id) = (event.item.clone(), view.id.clone());
        let key = reaction.key.to_string();
        let senders = reaction.senders.iter().map(|s| s.as_ref()).collect::<Vec<_>>().join(", ");
        row()
            .key(format!("{}-reaction-{i}", event.id))
            .role("button")
            .label(format!("{} reacted with {}", senders, reaction.key))
            .help(format!("Reacted with {} by {}", reaction.key, senders))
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
            .on_press(move |s: &mut State| s.send_in(&view_id, Command::React { item: item.clone(), key: key.clone() }))
    }))
}

fn action_bar(s: &State, t: &Theme, view: &RoomView, item: &Arc<TimelineRow>, event: &EventRow) -> El {
    // A thread view has no details of its own; the room's govern what may be done.
    let details = s.session().and_then(|s| s.room.as_ref()).and_then(|room| room.details.as_ref());
    let composer = if view.is_thread { "thread-composer" } else { "composer" };
    let mut bar = row()
        .key(format!("{}-actions", event.id))
        .role("toolbar")
        .pin(None, Some(-14.0), Some(16.0), None)
        .h(32.0)
        .px(4.0)
        .gap(2.0)
        .center_y()
        .radius(8.0)
        .fill(t.bg_canvas)
        .border(1.0, t.separator)
        .shadow(2.0, 8.0, Color::BLACK.alpha(if t.dark { 0.4 } else { 0.08 }));
    for (i, emoji) in QUICK_REACTIONS.iter().enumerate() {
        let (item, view_id) = (event.item.clone(), view.id.clone());
        bar = bar.child(
            el().key(format!("{}-quick-{i}", event.id))
                .role("button")
                .label(format!("React with {emoji}"))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .size(28.0, 28.0)
                .radius(6.0)
                .center()
                .hover_fill(t.bg_tertiary_hovered)
                .child(text(*emoji).font(font::BODY_LG))
                .on_press(move |s: &mut State| s.send_in(&view_id, Command::React { item: item.clone(), key: (*emoji).to_owned() })),
        );
    }
    // The emoji picker reacts in the room's timeline, not a thread's.
    if !view.is_thread {
        let (react_item, react_row) = (event.item.clone(), event.id.clone());
        bar = bar.child(action(t, &format!("{}-react", event.id), &icons::REACTION_ADD, "React", move |s: &mut State, tx: &mut Tx| {
            emoji_picker::open(s, Target::React { item: react_item.clone(), row: react_row.clone() }, tx);
        }));
    }
    if event.can_reply {
        let (reply, view_id) = (item.clone(), view.id.clone());
        bar = bar.child(action(t, &format!("{}-reply", event.id), &icons::REPLY, "Reply", move |s: &mut State, tx: &mut Tx| {
            if let Some(view) = s.view_mut(&view_id) {
                view.mode = ComposerMode::Reply(reply.clone());
            }
            tx.focus(composer, false);
        }));
    }
    if let (false, true, Some(root)) = (view.is_thread, event.can_reply, event.event_id.clone()) {
        bar = bar.child(action(t, &format!("{}-thread", event.id), &icons::THREADS, "Reply in thread", move |s: &mut State, tx: &mut Tx| {
            threads::open(s, root.clone(), tx);
        }));
    }
    if event.editable {
        let edit = item.clone();
        let key = event.item.clone();
        let (body, view_id) = (event.content.summary(), view.id.clone());
        bar = bar.child(action(t, &format!("{}-edit", event.id), &icons::EDIT, "Edit", move |s: &mut State, tx: &mut Tx| {
            if let Some(view) = s.view_mut(&view_id) {
                view.mode = ComposerMode::Edit { item: key.clone(), row: edit.clone() };
                view.composer.replace_text(body.to_string());
            }
            tx.focus(composer, false);
        }));
    }
    if let (Some(details), Some(event_id)) = (details.filter(|d| d.perms.pin), event.event_id.clone()) {
        let pinned = details.pinned.contains(&event_id);
        let (glyph, label) = if pinned { (&icons::UNPIN, "Unpin") } else { (&icons::PIN, "Pin") };
        bar = bar.child(action(t, &format!("{}-pin", event.id), glyph, label, move |s: &mut State, _: &mut Tx| {
            s.send(Command::Pin { event: event_id.clone(), pinned: !pinned });
        }));
    }
    let can_delete = event.own || details.is_some_and(|d| d.can_redact_others);
    if can_delete && !matches!(event.content, Content::Redacted) {
        let (key, view_id) = (event.item.clone(), view.id.clone());
        bar = bar.child(action(t, &format!("{}-delete", event.id), &icons::DELETE, "Remove", move |s: &mut State, _: &mut Tx| {
            s.send_in(&view_id, Command::Redact { item: key.clone(), reason: None });
        }));
    }
    let copy = event.content.summary();
    bar.child(action(t, &format!("{}-copy", event.id), &icons::COPY, "Copy text", move |_: &mut State, tx: &mut Tx| {
        tx.copy(copy.to_string());
    }))
}

fn action(t: &Theme, key: &str, glyph: &'static rune::Icon, label: &str, f: impl Fn(&mut State, &mut Tx) + 'static) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .help(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .hover_fill(t.bg_tertiary_hovered)
        .child(icon(glyph, 18.0).color(t.icon_secondary))
        .on_press(f)
}

fn content(s: &State, t: &Theme, event: &EventRow) -> El {
    match &event.content {
        Content::Text { kind, body, only_emoji } => {
            let color = if *kind == TextKind::Notice { t.text_secondary } else { t.text_primary };
            if *only_emoji {
                return text(body.plain()).font(font::MESSAGE_EMOJI).selectable(true);
            }
            let rendered = rich_text(t, body, color);
            if *kind == TextKind::Emote {
                return row()
                    .gap(4.0)
                    .child(text(format!("* {}", event.sender_name)).font(font::MESSAGE).color(color))
                    .child(rendered.grow(1.0).shrink());
            }
            rendered
        }
        Content::Image(media) | Content::Sticker(media) => image(s, t, event, media, false),
        Content::Video(media) => image(s, t, event, media, true),
        Content::Audio(media) | Content::File(media) => file(t, media),
        Content::Location { body } => muted_line(t, &icons::PIN, body),
        Content::Poll { question, answers } => col()
            .gap(6.0)
            .padding(12.0)
            .radius(12.0)
            .border(1.0, t.separator)
            .max_w(480.0)
            .child(text(question.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).wrap())
            .children(answers.iter().map(|a| text(format!("○  {a}")).font(font::BODY_MD).color(t.text_primary).wrap())),
        Content::Redacted => muted_line(t, &icons::DELETE, "Message deleted"),
        Content::Undecryptable { reason } => muted_line(t, &icons::LOCK_SOLID, reason),
        Content::Call(line) => muted_line(t, &icons::VIDEO_CALL_SOLID, line),
        Content::Unsupported(line) | Content::State(line) => muted_line(t, &icons::INFO, line),
    }
}

fn muted_line(t: &Theme, glyph: &'static rune::Icon, line: &str) -> El {
    row()
        .gap(6.0)
        .center_y()
        .child(icon(glyph, 16.0).color(t.icon_tertiary))
        .child(text(line).font(font::MESSAGE.italic()).color(t.text_secondary).wrap().shrink())
}

fn image(s: &State, t: &Theme, event: &EventRow, media: &Media, video: bool) -> El {
    let (w, h) = fit(media.width.unwrap_or(320), media.height.unwrap_or(240), 360.0, 320.0);
    let source = media.thumbnail.as_ref().unwrap_or(&media.source);
    let px = (w.max(h) * 2.0) as u32;
    let id = event.id.clone();
    let mut frame = el()
        .key(format!("{}-media", event.id))
        .role("button")
        .label(media.name.as_ref())
        .help("View")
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
    }
    let mut column = col().gap(4.0).child(frame);
    if let Some(caption) = &media.caption {
        column = column.child(rich_text(t, caption, t.text_primary));
    }
    column
}

fn fit(w: u32, h: u32, max_w: f32, max_h: f32) -> (f32, f32) {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let scale = (max_w / w).min(max_h / h).min(1.0);
    ((w * scale).max(48.0), (h * scale).max(48.0))
}

fn file(t: &Theme, media: &Media) -> El {
    let size = media.size.map(human_size).unwrap_or_default();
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
    let source = media.source.clone();
    let name = media.name.clone();
    card = card.child(
        el().key(format!("download-{}", media.source.key()))
            .role("button")
            .label("Download")
            .help("Download")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .size(32.0, 32.0)
            .radius(16.0)
            .center()
            .hover_fill(t.bg_tertiary_hovered)
            .child(icon(&icons::DOWNLOAD, 20.0).color(t.icon_secondary))
            .on_press(move |_: &mut State, tx: &mut Tx| {
                let source = source.clone();
                let options = rune::FileDialogOptions { file_name: Some(name.to_string()), ..Default::default() };
                tx.save_file(options, move |s: &mut State, answer, _: &mut Tx| {
                    if let Ok(Some(path)) = answer {
                        s.send(Command::SaveMedia { media: source, path });
                    }
                });
            }),
    );
    card
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Formatted message text as Rune rich text blocks.
pub fn rich_text(t: &Theme, rich: &RichText, color: Color) -> El {
    if let [Block::Paragraph(inline)] = &*rich.blocks {
        return inline_el(t, inline, font::MESSAGE, color);
    }
    col().gap(6.0).children(rich.blocks.iter().map(|block| block_el(t, block, color)))
}

fn block_el(t: &Theme, block: &Block, color: Color) -> El {
    match block {
        Block::Paragraph(inline) => inline_el(t, inline, font::MESSAGE, color),
        Block::Heading(level, inline) => {
            let style = match level {
                1 => font::HEADING_MD,
                2 => font::HEADING_SM,
                _ => font::BODY_LG_SEMI,
            };
            inline_el(t, inline, style, color)
        }
        Block::Quote(blocks) => col()
            .gap(4.0)
            .pl(12.0)
            .border_sides([0.0, 0.0, 0.0, 3.0], t.border_interactive_secondary)
            .children(blocks.iter().map(|b| block_el(t, b, t.text_secondary))),
        Block::Code { text: code, .. } => el()
            .padding(12.0)
            .radius(8.0)
            .fill(t.bg_subtle_secondary)
            .max_w_full()
            .child(text(code.as_ref()).font(font::CODE).color(t.text_primary).wrap().selectable(true)),
        Block::List { start, items } => col().gap(2.0).children(items.iter().enumerate().map(|(i, item)| {
            let marker = match start {
                Some(n) => format!("{}.", n + i as u64),
                None => "•".to_owned(),
            };
            row()
                .gap(8.0)
                .child(text(marker).font(font::MESSAGE).color(t.text_secondary).w(20.0))
                .child(col().grow(1.0).shrink().gap(2.0).children(item.iter().map(|b| block_el(t, b, color))))
        })),
        Block::Rule => el().h(1.0).fill(t.separator).my(4.0),
    }
}

fn inline_el(t: &Theme, inline: &Inline, style: rune::TextStyle, color: Color) -> El {
    let mut spans = Vec::with_capacity(inline.spans.len());
    let mut links = Vec::new();
    let mut strikes = Vec::new();
    for span in &*inline.spans {
        let (start, end) = (span.range.start as usize, span.range.end as usize);
        let base = Span::new(start, end);
        match &span.style {
            InlineStyle::Bold => spans.push(base.bold()),
            InlineStyle::Italic => spans.push(base.italic()),
            InlineStyle::Underline => spans.push(base.underline(color)),
            InlineStyle::Strike => strikes.push((start, end, None)),
            InlineStyle::Code => spans.push(base.mono().bg(t.bg_subtle_secondary, 2.0)),
            InlineStyle::Superscript | InlineStyle::Subscript => spans.push(base.size(style.size * 0.75)),
            InlineStyle::Spoiler => spans.push(base.color(t.text_primary).bg(t.text_primary, 1.0)),
            InlineStyle::Color(rgb) => spans.push(base.color(Color::srgb(*rgb))),
            InlineStyle::Link(url) => {
                spans.push(base.color(t.text_link).underline(t.text_link));
                links.push(Link::new(start..end, url.as_ref()));
            }
            InlineStyle::Mention(target) => {
                spans.push(base.color(t.text_accent).weight(600.0).bg(t.bg_accent_subtle, 2.0));
                links.push(Link::new(start..end, target.as_ref()));
            }
        }
    }
    let mut el = rich(inline.text.as_ref(), spans).font(style).color(color).wrap().selectable(true);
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
