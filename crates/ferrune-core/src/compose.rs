//! What the composer sends, and message text converted between Markdown, HTML and
//! [`RichText`]. Everything here is pure, so the UI may call it while handling a key.

use std::fmt::Write;

use matrix_sdk::ruma::events::{
    Mentions,
    room::message::{
        EmoteMessageEventContent, FormattedBody, MessageType, RoomMessageEventContentWithoutRelation, TextMessageEventContent,
    },
};
use pulldown_cmark::{Event, Options, Parser};
use ruma::{
    UserId,
    html::{Html, SanitizerConfig},
};

use crate::{
    html,
    vm::{Block, Inline, InlineStyle, RichText},
};

/// A message as the composer wrote it. Plain strings convert into Markdown messages.
#[derive(Clone, Debug, PartialEq)]
pub struct MessageBody {
    pub text: BodyText,
    /// Sent as an `m.emote`: "* Alice waves".
    pub emote: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BodyText {
    /// `plain` is the unformatted fallback where it isn't the source itself: mentions, links
    /// in `source`, read as names there.
    Markdown { source: String, plain: Option<String> },
    /// Sent as it is, Markdown syntax included.
    Plain(String),
    /// Sanitized to what the Matrix specification allows before it is sent.
    Html { html: String, plain: String },
}

impl MessageBody {
    pub fn new(text: BodyText) -> Self {
        Self { text, emote: false }
    }

    pub fn plain(text: impl Into<String>) -> Self {
        Self::new(BodyText::Plain(text.into()))
    }

    pub fn emote(self) -> Self {
        Self { emote: true, ..self }
    }

    pub fn is_empty(&self) -> bool {
        match &self.text {
            BodyText::Markdown { source: text, .. } | BodyText::Plain(text) | BodyText::Html { plain: text, .. } => {
                text.trim().is_empty()
            }
        }
    }

    /// The plain body and, when the message is formatted, its HTML.
    fn into_parts(self) -> (String, Option<FormattedBody>) {
        match self.text {
            BodyText::Markdown { source, plain } => {
                let html = markdown_to_html(&source).map(FormattedBody::html);
                (plain.unwrap_or(source), html)
            }
            BodyText::Plain(text) => (text, None),
            BodyText::Html { html, plain } => {
                let html = Html::parse(&html);
                // Their text is code, not something to read.
                html.sanitize_with(&SanitizerConfig::compat().remove_reply_fallback().remove_elements(["script", "style"]));
                (plain, Some(FormattedBody::html(html.to_string())))
            }
        }
    }

    pub(crate) fn into_caption(self) -> TextMessageEventContent {
        let (body, formatted) = self.into_parts();
        let mut content = TextMessageEventContent::plain(body);
        content.formatted = formatted;
        content
    }

    pub(crate) fn into_content(self, mentions: &[impl AsRef<str>]) -> RoomMessageEventContentWithoutRelation {
        let emote = self.emote;
        let (body, formatted) = self.into_parts();
        let message = if emote {
            let mut content = EmoteMessageEventContent::plain(body);
            content.formatted = formatted;
            MessageType::Emote(content)
        } else {
            let mut content = TextMessageEventContent::plain(body);
            content.formatted = formatted;
            MessageType::Text(content)
        };
        RoomMessageEventContentWithoutRelation::new(message).add_mentions(mentions_of(mentions))
    }
}

impl From<String> for MessageBody {
    fn from(source: String) -> Self {
        Self::new(BodyText::Markdown { source, plain: None })
    }
}

impl From<&str> for MessageBody {
    fn from(source: &str) -> Self {
        source.to_owned().into()
    }
}

pub(crate) fn mentions_of(users: &[impl AsRef<str>]) -> Mentions {
    Mentions::with_user_ids(users.iter().filter_map(|id| UserId::parse(id.as_ref()).ok()))
}

/// The HTML of a Markdown message, or `None` when it has no formatting to send.
///
/// As in Element, only a few inline HTML tags work in Markdown; any other tag-like text, such
/// as `Vec<String>`, stays text.
pub fn markdown_to_html(source: &str) -> Option<String> {
    FormattedBody::markdown(escape_tags(source)).map(|formatted| formatted.body)
}

/// Inline HTML that keeps its meaning within Markdown: what Markdown has no syntax for.
const TAGS: [&str; 7] = ["u", "sub", "sup", "del", "s", "br", "span"];

/// `source` with a backslash before every `<` that would open or close a tag not in [`TAGS`].
fn escape_tags(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut at = 0;
    for (event, range) in Parser::new_ext(source, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH).into_offset_iter() {
        if !matches!(event, Event::Html(_) | Event::InlineHtml(_)) || range.start < at {
            continue;
        }
        for (i, _) in source[range.clone()].match_indices('<') {
            let start = range.start + i;
            let name = source[start + 1..].trim_start_matches('/');
            let name = &name[..name.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(name.len())];
            if !TAGS.iter().any(|tag| tag.eq_ignore_ascii_case(name)) {
                out.push_str(&source[at..start]);
                out.push('\\');
                at = start;
            }
        }
    }
    out.push_str(&source[at..]);
    out
}

impl RichText {
    /// Sanitized message HTML as blocks of styled text.
    pub fn from_html(html: &str) -> Self {
        html::to_rich(html)
    }

    /// Text without any formatting, as a message sent without HTML has: one paragraph whose
    /// only links are bare URLs. Such text is its own source, and must not be escaped.
    pub fn as_unformatted(&self) -> Option<&str> {
        match &*self.blocks {
            [] => Some(""),
            [Block::Paragraph(inline)] => {
                inline.spans.iter().all(|span| is_bare_link(inline, span.range.start as usize..span.range.end as usize, &span.style)).then_some(&*inline.text)
            }
            _ => None,
        }
    }

    /// Markdown that renders as this text. Mentions become matrix.to links.
    pub fn to_markdown(&self) -> String {
        blocks_to_markdown(&self.blocks, true)
    }

    /// Like [`Self::to_markdown`] for reading: mentions are just their names.
    pub fn to_readable_markdown(&self) -> String {
        blocks_to_markdown(&self.blocks, false)
    }

    /// Message HTML that renders as this text.
    pub fn to_html(&self) -> String {
        let mut out = String::new();
        self.blocks.iter().for_each(|block| block_to_html(block, &mut out));
        out
    }
}

fn is_bare_link(inline: &Inline, range: std::ops::Range<usize>, style: &InlineStyle) -> bool {
    matches!(style, InlineStyle::Link(url) if **url == inline.text[range])
}

fn blocks_to_markdown(blocks: &[Block], mentions: bool) -> String {
    let mut out = String::new();
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        out.push_str(&block_to_markdown(block, mentions));
    }
    out
}

fn block_to_markdown(block: &Block, mentions: bool) -> String {
    match block {
        Block::Paragraph(inline) => inline_to_markdown(inline, mentions),
        Block::Heading(level, inline) => format!("{} {}", "#".repeat(usize::from(*level).max(1)), inline_to_markdown(inline, mentions)),
        Block::Quote(blocks) => {
            let inner = blocks_to_markdown(blocks, mentions);
            let lines: Vec<String> = inner.split('\n').map(|line| if line.is_empty() { ">".to_owned() } else { format!("> {line}") }).collect();
            lines.join("\n")
        }
        Block::Code { language, text } => {
            let fence = "`".repeat(longest_run(text, '`').max(2) + 1);
            format!("{fence}{}\n{text}\n{fence}", language.as_deref().unwrap_or_default())
        }
        Block::List { start, items } => {
            let mut out = String::new();
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                let marker = match start {
                    Some(first) => format!("{}. ", first + i as u64),
                    None => "- ".to_owned(),
                };
                for (n, block) in item.iter().enumerate() {
                    // A nested list continues its item; other blocks need a blank line.
                    if n > 0 {
                        out.push_str(if matches!(block, Block::List { .. }) { "\n" } else { "\n\n" });
                    }
                    for (line_no, line) in block_to_markdown(block, mentions).split('\n').enumerate() {
                        if line_no > 0 {
                            out.push('\n');
                        }
                        match (n, line_no) {
                            (0, 0) => out.push_str(&marker),
                            _ if line.is_empty() => {}
                            _ => out.extend(std::iter::repeat_n(' ', marker.len())),
                        }
                        out.push_str(line);
                    }
                }
                if item.is_empty() {
                    out.push_str(marker.trim_end());
                }
            }
            out
        }
        Block::Rule => "---".to_owned(),
    }
}

fn longest_run(text: &str, c: char) -> usize {
    text.split(|other| other != c).map(str::len).max().unwrap_or(0)
}

/// The spans of `inline` as a properly nested walk: calls `text` with each stretch between
/// boundaries and whether it lies in code, and `edge` where a span opens (`true`) or closes.
fn walk_spans(inline: &Inline, trim: bool, out: &mut String, edge: impl Fn(&InlineStyle, &str, bool, &mut String), text: impl Fn(&str, Verbatim, usize, &mut String)) {
    struct Open<'a> {
        end: usize,
        style: &'a InlineStyle,
        covered: &'a str,
        verbatim: Verbatim,
    }
    let all = &*inline.text;
    let mut spans: Vec<(usize, usize, usize, &InlineStyle)> = inline
        .spans
        .iter()
        .enumerate()
        .filter_map(|(i, span)| {
            let (mut start, mut end) = (span.range.start as usize, span.range.end as usize);
            // Emphasis markers must touch text: leave the spaces at a span's edges outside it.
            if trim && !matches!(span.style, InlineStyle::Code) {
                let covered = &all[start..end];
                start += covered.len() - covered.trim_start().len();
                end = start + covered.trim().len();
            }
            (start < end).then_some((start, end, i, &span.style))
        })
        .collect();
    // Outer spans first: they are longer, and were recorded after what they contain.
    spans.sort_by_key(|&(start, end, i, _)| (start, std::cmp::Reverse(end), std::cmp::Reverse(i)));
    let mut spans = spans.into_iter().peekable();
    let mut open: Vec<Open> = Vec::new();
    let mut at = 0;
    loop {
        let next_open = spans.peek().map(|span| span.0);
        let next_close = open.last().map(|span| span.end);
        let to = [next_open, next_close].into_iter().flatten().min().unwrap_or(all.len());
        if to > at {
            text(&all[at..to], open.last().map_or(Verbatim::No, |span| span.verbatim), at, out);
            at = to;
        }
        if next_close == Some(at) && let Some(span) = open.pop() {
            edge(span.style, span.covered, false, out);
        } else if next_open == Some(at) && let Some((start, end, _, style)) = spans.next() {
            // A span can't outlast the one around it.
            let end = open.last().map_or(end, |outer| end.min(outer.end));
            let covered = &all[start..end];
            let verbatim = match (open.last().map_or(Verbatim::No, |outer| outer.verbatim), style) {
                (Verbatim::No, InlineStyle::Code) => Verbatim::Code,
                (Verbatim::No, InlineStyle::Link(url)) if **url == *covered => Verbatim::Url,
                (outer, _) => outer,
            };
            edge(style, covered, true, out);
            open.push(Open { end, style, covered, verbatim });
        } else {
            break;
        }
    }
}

/// Whether text is written without escaping it.
#[derive(Clone, Copy, PartialEq)]
enum Verbatim {
    No,
    Code,
    Url,
}

fn inline_to_markdown(inline: &Inline, mentions: bool) -> String {
    let mut out = String::with_capacity(inline.text.len() + 16);
    walk_spans(
        inline,
        true,
        &mut out,
        |style, covered, opens, out| {
            let (open, close) = match style {
                InlineStyle::Bold => ("**", "**"),
                InlineStyle::Italic => ("*", "*"),
                InlineStyle::Strike => ("~~", "~~"),
                InlineStyle::Underline => ("<u>", "</u>"),
                InlineStyle::Superscript => ("<sup>", "</sup>"),
                InlineStyle::Subscript => ("<sub>", "</sub>"),
                InlineStyle::Spoiler => ("<span data-mx-spoiler>", "</span>"),
                InlineStyle::Color(rgb) => {
                    if opens {
                        write!(out, "<span data-mx-color=\"#{rgb:06x}\">").expect("writing to a String");
                        return;
                    }
                    ("", "</span>")
                }
                InlineStyle::Code => {
                    let run = longest_run(covered, '`');
                    let pad = covered.starts_with('`') || covered.ends_with('`');
                    if !opens && pad {
                        out.push(' ');
                    }
                    out.extend(std::iter::repeat_n('`', run + 1));
                    if opens && pad {
                        out.push(' ');
                    }
                    return;
                }
                InlineStyle::Link(url) if **url == *covered => return,
                InlineStyle::Mention(_) if !mentions => return,
                InlineStyle::Link(url) | InlineStyle::Mention(url) => {
                    if opens {
                        out.push('[');
                    } else if url.contains([' ', '(', ')', '<', '>']) {
                        write!(out, "](<{}>)", url.replace('<', "%3C").replace('>', "%3E")).expect("writing to a String");
                    } else {
                        write!(out, "]({url})").expect("writing to a String");
                    }
                    return;
                }
            };
            out.push_str(if opens { open } else { close });
        },
        |text, verbatim, at, out| match verbatim {
            Verbatim::No => escape_markdown(&inline.text, at..at + text.len(), out),
            Verbatim::Code | Verbatim::Url => out.push_str(text),
        },
    );
    out
}

/// Appends bytes `range` of `text` so that Markdown reads them literally.
fn escape_markdown(text: &str, range: std::ops::Range<usize>, out: &mut String) {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    for (i, c) in text[range.clone()].char_indices() {
        let at = range.start + i;
        let (before, after) = (&text[..at], &text[at + c.len_utf8()..]);
        let line_start = || before[before.rfind('\n').map_or(0, |nl| nl + 1)..].trim_start().is_empty();
        let escape = match c {
            '\\' | '*' | '[' | ']' | '`' | '<' | '~' | '&' => true,
            // Within a word an underscore is just that.
            '_' => !(word(before.chars().next_back()) && word(after.chars().next())),
            '>' | '#' | '=' => line_start(),
            '-' | '+' => after.starts_with([' ', '-']) && line_start(),
            '.' | ')' => {
                let line = before[before.rfind('\n').map_or(0, |nl| nl + 1)..].trim_start();
                after.starts_with(' ') && !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit())
            }
            _ => false,
        };
        if escape {
            out.push('\\');
        }
        out.push(c);
    }
}

fn block_to_html(block: &Block, out: &mut String) {
    let wrap = |tag: &str, inline: &Inline, out: &mut String| {
        write!(out, "<{tag}>").expect("writing to a String");
        inline_to_html(inline, out);
        write!(out, "</{tag}>").expect("writing to a String");
    };
    match block {
        Block::Paragraph(inline) => wrap("p", inline, out),
        Block::Heading(level, inline) => wrap(&format!("h{level}"), inline, out),
        Block::Quote(blocks) => {
            out.push_str("<blockquote>");
            blocks.iter().for_each(|block| block_to_html(block, out));
            out.push_str("</blockquote>");
        }
        Block::Code { language, text } => {
            match language {
                Some(language) => {
                    out.push_str("<pre><code class=\"language-");
                    escape_html(language, out);
                    out.push_str("\">");
                }
                None => out.push_str("<pre><code>"),
            }
            escape_html(text, out);
            out.push_str("</code></pre>");
        }
        Block::List { start, items } => {
            match start {
                Some(1) => out.push_str("<ol>"),
                Some(start) => write!(out, "<ol start=\"{start}\">").expect("writing to a String"),
                None => out.push_str("<ul>"),
            }
            for item in items {
                out.push_str("<li>");
                item.iter().for_each(|block| block_to_html(block, out));
                out.push_str("</li>");
            }
            out.push_str(if start.is_some() { "</ol>" } else { "</ul>" });
        }
        Block::Rule => out.push_str("<hr>"),
    }
}

fn inline_to_html(inline: &Inline, out: &mut String) {
    walk_spans(
        inline,
        false,
        out,
        |style, _, opens, out| {
            let tag = match style {
                InlineStyle::Bold => "strong",
                InlineStyle::Italic => "em",
                InlineStyle::Underline => "u",
                InlineStyle::Strike => "del",
                InlineStyle::Code => "code",
                InlineStyle::Superscript => "sup",
                InlineStyle::Subscript => "sub",
                InlineStyle::Spoiler | InlineStyle::Color(_) => "span",
                InlineStyle::Link(_) | InlineStyle::Mention(_) => "a",
            };
            if !opens {
                write!(out, "</{tag}>").expect("writing to a String");
                return;
            }
            write!(out, "<{tag}").expect("writing to a String");
            match style {
                InlineStyle::Spoiler => out.push_str(" data-mx-spoiler"),
                InlineStyle::Color(rgb) => write!(out, " data-mx-color=\"#{rgb:06x}\"").expect("writing to a String"),
                InlineStyle::Link(url) | InlineStyle::Mention(url) => {
                    out.push_str(" href=\"");
                    escape_html(url, out);
                    out.push('"');
                }
                _ => {}
            }
            out.push('>');
        },
        |text, _, _, out| {
            for (i, line) in text.split('\n').enumerate() {
                if i > 0 {
                    out.push_str("<br>");
                }
                escape_html(line, out);
            }
        },
    );
}

/// Appends `text` escaped for HTML text and double-quoted attributes.
pub fn escape_html(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html_of(body: impl Into<MessageBody>) -> Option<String> {
        body.into().into_parts().1.map(|formatted| formatted.body)
    }

    /// `html` as Markdown, checked to render as the same text again.
    fn round_trip(html: &str) -> String {
        let rich = RichText::from_html(html);
        let markdown = rich.to_markdown();
        let again = RichText::from_html(&markdown_to_html(&markdown).unwrap_or_else(|| panic!("{markdown:?} has no formatting")));
        assert_eq!(again.to_html(), rich.to_html(), "{markdown:?}");
        markdown
    }

    #[test]
    fn markdown_sends_html_only_when_formatted() {
        assert_eq!(html_of("just text\nover two lines"), None);
        assert_eq!(html_of("**bold**").as_deref(), Some("<strong>bold</strong>"));
        assert_eq!(html_of(MessageBody::plain("**not bold**")), None);
    }

    #[test]
    fn tag_like_text_survives_and_supported_tags_work() {
        assert_eq!(html_of("a Vec<String> is **fine**").as_deref(), Some("a Vec&lt;String&gt; is <strong>fine</strong>"));
        assert_eq!(html_of("<u>under</u>").as_deref(), Some("<u>under</u>"));
        assert_eq!(html_of("`<b>` stays code").as_deref(), Some("<code>&lt;b&gt;</code> stays code"));
        let block = html_of("<script>\nalert(1)\n</script>").expect("escaped");
        assert!(block.contains("&lt;script&gt;") && !block.contains("<script>"), "{block}");
    }

    #[test]
    fn typed_html_is_sanitized() {
        let body = MessageBody::new(BodyText::Html { html: "<b onclick=\"x()\">hi</b><script>x()</script>".into(), plain: "hi".into() });
        let html = html_of(body).expect("html");
        assert_eq!(html, "<b>hi</b>");
    }

    #[test]
    fn mentions_read_as_names_in_the_plain_body() {
        let body = MessageBody::new(BodyText::Markdown {
            source: "hi [Bob](https://matrix.to/#/@bob:example.org)".into(),
            plain: Some("hi Bob".into()),
        });
        let (plain, html) = body.into_parts();
        assert_eq!(plain, "hi Bob");
        assert_eq!(html.expect("a link").body, "hi <a href=\"https://matrix.to/#/@bob:example.org\">Bob</a>");
    }

    #[test]
    fn formatted_text_round_trips_through_markdown() {
        assert_eq!(round_trip("a <strong>b <em>c</em></strong> <del>d</del> <u>e</u>"), "a **b *c*** ~~d~~ <u>e</u>");
        assert_eq!(round_trip("<strong>bold </strong>then"), "**bold** then");
        assert_eq!(round_trip("<p>one<br>two</p><p><code>a `b` c</code></p>"), "one\ntwo\n\n``a `b` c``");
        assert_eq!(round_trip("<blockquote><p>q</p><p>r</p></blockquote><p>s</p>"), "> q\n>\n> r\n\ns");
        assert_eq!(round_trip("<ul><li>a<ol><li>b</li></ol></li><li>c</li></ul>"), "- a\n  1. b\n- c");
        assert_eq!(round_trip("<pre><code class=\"language-rust\">let x = \"```\";\n</code></pre>"), "````rust\nlet x = \"```\";\n````");
        assert_eq!(round_trip("<span data-mx-spoiler>secret</span>"), "<span data-mx-spoiler>secret</span>");
        assert_eq!(
            round_trip("hi <a href=\"https://matrix.to/#/@bob:example.org\">Bob</a>"),
            "hi [Bob](https://matrix.to/#/@bob:example.org)"
        );
    }

    #[test]
    fn literal_markdown_characters_are_escaped() {
        assert_eq!(round_trip("<strong>title</strong><br>===<br>&amp;lt;"), "**title**\n\\===\n\\&lt;");
        assert_eq!(round_trip("<strong>x</strong> 2 * 3 * 4 snake_case _y_"), "**x** 2 \\* 3 \\* 4 snake_case \\_y\\_");
        assert_eq!(round_trip("<p># not a heading</p><p>1. not a list</p><p>- nor this</p>"), "\\# not a heading\n\n1\\. not a list\n\n\\- nor this");
    }

    #[test]
    fn unformatted_text_is_its_own_source() {
        let text = "see https://example.org/a_b_c and 2 * 3";
        assert_eq!(RichText::plain_text(text).as_unformatted(), Some(text));
        assert_eq!(RichText::from_html("<b>x</b>").as_unformatted(), None);
    }
}
