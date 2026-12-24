//! The web page export: one file that looks like the timeline and works offline.
//!
//! Everything from the room is untrusted. All markup is written here: message formatting comes as
//! [`RichText`], parsed and flattened from the sender's HTML, and every string is escaped. The
//! page also carries a content security policy that allows no scripts and no network.

use std::io::{self, Write};

use ferrune_l10n::{date, tr, trn};
use jiff::civil::Date;
use url::Url;

use super::{
    FileKind,
    export::{About, Body, Clock, Entry, Quote, Saved, Sheet, file_size},
};
use crate::vm::{Block, Inline, InlineStyle, Media, RichText, StyleSpan, TextKind};

/// Messages from one sender closer together than this share a header, as in the timeline.
const GROUP_SECONDS: i64 = 5 * 60;

#[derive(Default)]
pub(super) struct Html {
    day: Option<Date>,
    /// The previous message's sender and time, unless something came between.
    last: Option<(String, i64)>,
    clock: Clock,
}

impl Sheet for Html {
    fn start(&mut self, out: &mut dyn Write, about: &About) -> io::Result<()> {
        self.clock = about.clock;
        let room = escape(&about.room);
        let language = ferrune_l10n::language().tag();
        write!(
            out,
            "<!DOCTYPE html>\n<html lang=\"{language}\">\n<head>\n<meta charset=\"utf-8\">\n\
             <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; \
             img-src 'self' file: data:; media-src 'self' file:; base-uri 'none'; form-action 'none'\">\n\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
             <meta name=\"referrer\" content=\"no-referrer\">\n\
             <title>{room}</title>\n<style>\n{STYLE}</style>\n</head>\n<body>\n<header class=\"top\">\n<h1><bdi>{room}</bdi></h1>\n",
        )?;
        if let Some(topic) = &about.topic {
            writeln!(out, "<p class=\"topic\">{}</p>", escape(topic))?;
        }
        let exported = trn!(
            "Exported by {name} on {date}. Messages: {n}.",
            "Exported by {name} on {date}. Messages: {n}.",
            about.messages,
            name = SLOT,
            date = about.clock.date_time(&about.at),
        );
        let by = format!("<bdi title=\"{}\">{}</bdi>", escape(&about.by_id), escape(&about.by));
        writeln!(out, "<p class=\"about\">{}</p>\n</header>\n<main>", markup(&exported, &by))
    }

    fn entry(&mut self, out: &mut dyn Write, entry: &Entry) -> io::Result<()> {
        let day = entry.at.date();
        if self.day != Some(day) {
            self.day = Some(day);
            self.last = None;
            writeln!(out, "<h2 class=\"day\"><span>{}</span></h2>", escape(&date::weekday_with_year(day)))?;
        }
        let number = entry.number;
        if let Body::State(line) = &entry.body {
            self.last = None;
            return writeln!(out, "<p class=\"state\" id=\"m{number}\">{}{}</p>", escape(line), time(entry, self.clock));
        }
        if let Some((number, uri)) = entry.avatar.as_ref().and_then(|a| Some((a.number, a.data_uri.as_ref()?))) {
            writeln!(out, "<style>.a{number}{{background-image:url({uri});color:transparent}}</style>")?;
        }

        let sender = entry.item.sender.as_str();
        let seconds = entry.at.timestamp().as_second();
        let grouped = self.last.as_ref().is_some_and(|(last, at)| last == sender && seconds - at < GROUP_SECONDS)
            && entry.reply.is_none()
            && entry.thread.is_none();
        self.last = Some((sender.to_owned(), seconds));
        // The timeline picks a sender's colour the same way.
        let color = sender.bytes().map(u32::from).sum::<u32>() % 6;
        let name = escape(&entry.name);
        write!(out, "<article id=\"m{number}\" class=\"m{}\"><div class=\"gutter\">", if grouped { " grouped" } else { "" })?;
        if grouped {
            write!(out, "{}</div><div class=\"body\">", time(entry, self.clock))?;
        } else {
            let initial: String =
                entry.name.chars().find(|c| c.is_alphanumeric()).map_or_else(|| "?".into(), |c| c.to_uppercase().collect());
            let picture = entry.avatar.as_ref().map_or_else(String::new, |a| format!(" a{}", a.number));
            write!(
                out,
                "<span class=\"avatar c{color}{picture}\" aria-hidden=\"true\">{}</span></div><div class=\"body\">\
                 <div class=\"from\"><bdi class=\"name c{color}\" title=\"{}\">{name}</bdi>{}</div>",
                escape(&initial),
                escape(sender),
                time(entry, self.clock),
            )?;
        }
        if let Some(thread) = &entry.thread {
            quote(out, "thread", tr!("In the thread of {name}", name = SLOT), thread)?;
        }
        if let Some(reply) = &entry.reply {
            quote(out, "reply", SLOT.into(), reply)?;
        }
        body(out, &entry.body, &name)?;
        if let Some(edited) = entry.item.edited {
            let at = jiff::Timestamp::from_millisecond(edited).map(|ts| ts.to_zoned_datetime(entry.at.time_zone().clone()));
            let title = at.map(|at| escape(&self.clock.date_time(&at))).unwrap_or_default();
            write!(out, "<span class=\"edited\" title=\"{title}\">{}</span>", escape(tr!("(edited)")))?;
        }
        if entry.item.thread_replies > 0 {
            let replies = trn!("{n} reply in thread", "{n} replies in thread", entry.item.thread_replies);
            write!(out, "<div class=\"replies\">{}</div>", escape(&replies))?;
        }
        if !entry.reactions.is_empty() {
            write!(out, "<ul class=\"reactions\">")?;
            for (key, names) in &entry.reactions {
                write!(out, "<li title=\"{}\"><bdi>{}</bdi> {}</li>", escape(&names.join(", ")), escape(key), names.len())?;
            }
            write!(out, "</ul>")?;
        }
        writeln!(out, "</div></article>")
    }

    fn end(&mut self, out: &mut dyn Write) -> io::Result<()> {
        write!(out, "</main>\n</body>\n</html>\n")
    }
}

fn time(entry: &Entry, clock: Clock) -> String {
    format!(
        "<a class=\"time\" href=\"#m{}\"><time datetime=\"{}\" title=\"{}\">{}</time></a>",
        entry.number,
        entry.at.strftime("%Y-%m-%dT%H:%M:%S%:z"),
        escape(&clock.date_time(&entry.at)),
        escape(&clock.time(&entry.at)),
    )
}

/// Stands for a piece of markup while a message is filled in: a character no text needs, being
/// for private use.
const SLOT: &str = "\u{E000}";

/// `text`, escaped, with `html` in the place of the [`SLOT`].
fn markup(text: &str, html: &str) -> String {
    escape(text).replacen(SLOT, html, 1)
}

/// `lead` has a [`SLOT`] for the name.
fn quote(out: &mut dyn Write, class: &str, lead: String, quote: &Quote) -> io::Result<()> {
    let (open, close) = match quote.number {
        Some(number) => (format!("<a class=\"quote {class}\" href=\"#m{number}\">"), "</a>"),
        None => (format!("<div class=\"quote {class}\">"), "</div>"),
    };
    let name = format!("<b><bdi>{}</bdi></b>", escape(&quote.name));
    write!(out, "{open}{} <bdi>{}</bdi>{close}", markup(&lead, &name), escape(&quote.text))
}

fn body(out: &mut dyn Write, body: &Body, name: &str) -> io::Result<()> {
    match body {
        Body::Text { kind, text, only_emoji } => {
            let class = match kind {
                _ if *only_emoji => "text emoji",
                TextKind::Text => "text",
                TextKind::Emote => "text emote",
                TextKind::Notice => "text notice",
            };
            write!(out, "<div class=\"{class}\">")?;
            if *kind == TextKind::Emote {
                write!(out, "<span class=\"actor\">* <bdi>{name}</bdi></span> ")?;
            }
            rich(out, text)?;
            write!(out, "</div>")
        }
        Body::File { kind, media, saved } => file(out, *kind, media, saved),
        Body::Poll(poll) => {
            let most = poll.answers.iter().filter_map(|(_, votes)| *votes).max().unwrap_or(0).max(1);
            write!(out, "<div class=\"poll\"><p><b>{}</b></p><ul>", escape(&poll.question))?;
            for (answer, votes) in &poll.answers {
                write!(out, "<li><span>{}</span>", escape(answer))?;
                if let Some(votes) = votes {
                    let label = escape(&trn!("{n} vote", "{n} votes", *votes));
                    write!(out, "<span class=\"votes\">{label}</span><meter value=\"{votes}\" max=\"{most}\"></meter>")?;
                }
                write!(out, "</li>")?;
            }
            let state = if poll.ended { tr!("The poll has ended.") } else { tr!("The poll was still open.") };
            write!(out, "</ul><p class=\"note\">{}</p></div>", escape(state))
        }
        Body::Location(location) => {
            let about = location.description.as_ref().unwrap_or(&location.body);
            write!(out, "<div class=\"card\"><div><b>{}</b><br>{}", escape(tr!("Location")), escape(about))?;
            if let Some(place) = location.place {
                let (lat, lon) = (place.latitude(), place.longitude());
                write!(
                    out,
                    "<br><a href=\"https://www.openstreetmap.org/?mlat={lat}&amp;mlon={lon}#map=16/{lat}/{lon}\" \
                     rel=\"noopener noreferrer\" target=\"_blank\">{}</a>",
                    escape(&tr!("Open {latitude}, {longitude} in OpenStreetMap", latitude = lat, longitude = lon)),
                )?;
            }
            write!(out, "</div></div>")
        }
        Body::State(line) | Body::Note(line) => write!(out, "<p class=\"note\">{}</p>", escape(line)),
        Body::Undecryptable(why) => {
            write!(out, "<p class=\"note\">{}</p>", escape(&tr!("Unable to decrypt: {reason}", reason = why)))
        }
        Body::Redacted => write!(out, "<p class=\"note\">{}</p>", escape(tr!("Message deleted"))),
    }
}

fn file(out: &mut dyn Write, kind: FileKind, media: &Media, saved: &Saved) -> io::Result<()> {
    let name = escape(&media.name);
    let size = media.size.map(|size| escape(&file_size(size))).unwrap_or_default();
    match (saved, kind) {
        (Saved::At(path), FileKind::Image) => {
            let href = href(path);
            let size = match (media.width, media.height) {
                (Some(w), Some(h)) if w > 0 && h > 0 => format!(" width=\"{w}\" height=\"{h}\""),
                _ => String::new(),
            };
            write!(out, "<a class=\"picture\" href=\"{href}\"><img src=\"{href}\" alt=\"{name}\" loading=\"lazy\"{size}></a>")?;
        }
        (Saved::At(path), FileKind::Video) => {
            write!(out, "<video controls preload=\"metadata\" src=\"{}\" title=\"{name}\"></video>", href(path))?;
        }
        (Saved::At(path), kind) => {
            write!(out, "<div class=\"card\"><div><a href=\"{}\" download><bdi>{name}</bdi></a>", href(path))?;
            write!(out, "<br><small>{size}</small>")?;
            if kind == FileKind::Audio {
                write!(out, "<br><audio controls preload=\"metadata\" src=\"{}\"></audio>", href(path))?;
            }
            write!(out, "</div></div>")?;
        }
        (Saved::Not(why), _) => {
            write!(out, "<div class=\"card\"><div><b><bdi>{name}</bdi></b><br><small>{size} {}</small></div></div>", escape(why))?;
        }
    }
    if let Some(caption) = &media.caption {
        write!(out, "<div class=\"text\">")?;
        rich(out, caption)?;
        write!(out, "</div>")?;
    }
    Ok(())
}

fn rich(out: &mut dyn Write, text: &RichText) -> io::Result<()> {
    text.blocks.iter().try_for_each(|b| block(out, b))
}

fn block(out: &mut dyn Write, block: &Block) -> io::Result<()> {
    match block {
        Block::Paragraph(text) => {
            write!(out, "<p>")?;
            inline(out, text)?;
            write!(out, "</p>")
        }
        Block::Heading(level, text) => {
            // The page has headings of its own above these.
            let level = (level + 2).clamp(3, 6);
            write!(out, "<h{level}>")?;
            inline(out, text)?;
            write!(out, "</h{level}>")
        }
        Block::Quote(blocks) => {
            write!(out, "<blockquote>")?;
            blocks.iter().try_for_each(|b| self::block(out, b))?;
            write!(out, "</blockquote>")
        }
        Block::Code { text, .. } => write!(out, "<pre><code>{}</code></pre>", escape(text)),
        Block::List { start, items } => {
            match start {
                Some(start) => write!(out, "<ol start=\"{start}\">")?,
                None => write!(out, "<ul>")?,
            }
            for item in items {
                write!(out, "<li>")?;
                item.iter().try_for_each(|b| self::block(out, b))?;
                write!(out, "</li>")?;
            }
            write!(out, "{}", if start.is_some() { "</ol>" } else { "</ul>" })
        }
        Block::Rule => write!(out, "<hr>"),
    }
}

/// Styled text. Spans may overlap, so each stretch between two of their ends gets its own tags.
fn inline(out: &mut dyn Write, inline: &Inline) -> io::Result<()> {
    let text = &*inline.text;
    let mut spans: Vec<&StyleSpan> = inline.spans.iter().collect();
    spans.sort_by_key(|span| span.range.start);
    let mut cuts: Vec<usize> = spans.iter().flat_map(|s| [s.range.start as usize, s.range.end as usize]).collect();
    cuts.extend([0, text.len()]);
    cuts.sort_unstable();
    cuts.dedup();
    let mut upcoming = spans.into_iter().peekable();
    let mut active: Vec<&StyleSpan> = Vec::new();
    for cut in cuts.windows(2) {
        let (from, to) = (cut[0], cut[1]);
        active.retain(|span| span.range.end as usize > from);
        while let Some(span) = upcoming.next_if(|span| span.range.start as usize <= from) {
            active.push(span);
        }
        let mut close = Vec::with_capacity(active.len());
        for span in &active {
            let (open, end) = match &span.style {
                InlineStyle::Bold => ("<b>".into(), "</b>"),
                InlineStyle::Italic => ("<i>".into(), "</i>"),
                InlineStyle::Underline => ("<u>".into(), "</u>"),
                InlineStyle::Strike => ("<s>".into(), "</s>"),
                InlineStyle::Code => ("<code>".into(), "</code>"),
                InlineStyle::Superscript => ("<sup>".into(), "</sup>"),
                InlineStyle::Subscript => ("<sub>".into(), "</sub>"),
                InlineStyle::Spoiler => ("<span class=\"spoiler\" tabindex=\"0\">".into(), "</span>"),
                InlineStyle::Color(rgb) => (format!("<span style=\"color:#{:06x}\">", rgb & 0xFF_FFFF), "</span>"),
                InlineStyle::Link(target) | InlineStyle::Mention(target) => match link(target) {
                    Some(url) => (format!("<a href=\"{url}\" rel=\"noopener noreferrer\" target=\"_blank\">"), "</a>"),
                    None => continue,
                },
            };
            write!(out, "{open}")?;
            close.push(end);
        }
        write!(out, "{}", escape(text.get(from..to).unwrap_or_default()))?;
        close.iter().rev().try_for_each(|end| write!(out, "{end}"))?;
    }
    Ok(())
}

/// A link's address, escaped, if it leads somewhere harmless.
fn link(target: &str) -> Option<String> {
    let url = Url::parse(target).ok()?;
    matches!(url.scheme(), "http" | "https" | "mailto" | "matrix").then(|| escape(url.as_str()))
}

/// A relative path as an address: everything but the plainest characters percent-encoded.
fn href(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(byte.into()),
            byte => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Text for between tags or within a quoted attribute.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// The timeline's look in both themes, with the colours of `theme.rs` in the UI.
const STYLE: &str = include_str!("export.css");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html;

    fn render(text: &RichText) -> String {
        let mut out = Vec::new();
        rich(&mut out, text).expect("writing to memory");
        String::from_utf8(out).expect("UTF-8")
    }

    #[test]
    fn hostile_markup_comes_out_as_text() {
        let html = render(&RichText::plain_text("<script>alert(1)</script> \"'&"));
        assert_eq!(html, "<p>&lt;script&gt;alert(1)&lt;/script&gt; &quot;&#39;&amp;</p>");
        let html = render(&html::to_rich(
            "<b onclick=\"x()\">hi</b><img src=x onerror=alert(1)><a href=\"javascript:alert(1)\">go</a>\
             <span data-mx-color='red\"><script>'>c</span><script>alert(1)</script>",
        ));
        assert!(html.starts_with("<p><b>hi</b>"), "{html}");
        assert!(!html.contains("<script") && !html.contains("onclick") && !html.contains("onerror"), "{html}");
        assert!(!html.contains("href"), "{html}");
    }

    #[test]
    fn only_harmless_links_are_links() {
        // The linkifier takes any scheme.
        assert_eq!(render(&RichText::plain_text("javascript://x/%0aalert(1)")), "<p>javascript://x/%0aalert(1)</p>");
        assert_eq!(link("data:text/html,<script>"), None);
        assert_eq!(link("https://x.org/?a=\"b\"&c").as_deref(), Some("https://x.org/?a=%22b%22&amp;c"));
    }

    #[test]
    fn overlapping_styles_nest_properly() {
        let text = Inline {
            text: "abcdef".into(),
            spans: Box::new([
                StyleSpan { range: 0..4, style: InlineStyle::Bold },
                StyleSpan { range: 2..6, style: InlineStyle::Italic },
            ]),
        };
        let mut out = Vec::new();
        inline(&mut out, &text).expect("writing to memory");
        assert_eq!(String::from_utf8_lossy(&out), "<b>ab</b><b><i>cd</i></b><i>ef</i>");
    }

    #[test]
    fn markup_in_a_sentence_leaves_the_rest_escaped() {
        let sentence = format!("<i>In</i> the \"thread\" of {SLOT}");
        let name = format!("<b>{}</b>", escape(&format!("<Ann>{SLOT}")));
        assert_eq!(markup(&sentence, &name), format!("&lt;i&gt;In&lt;/i&gt; the &quot;thread&quot; of <b>&lt;Ann&gt;{SLOT}</b>"));
    }

    #[test]
    fn attachment_paths_cannot_leave_their_attribute() {
        assert_eq!(href("attachments/a \"b'#?.png"), "attachments/a%20%22b%27%23%3F.png");
    }
}
