//! Message formatting in the composer: the toolbar's actions on Markdown source and on rich
//! text, and conversions between what the editor holds and what a message says.
//!
//! The composer's [`TextEdit`] is either Markdown source or, when [`TextEdit::is_rich`], a
//! rich text document. In both, a mention is a pill whose id is the user's ID.

use std::{ops::Range, sync::Arc};

use ferrune_core::{BodyText, MessageBody, markdown_to_html, vm::RichText};
use ferrune_l10n::{Msg, msg, tr};
use rune::{Block, Icon, Mark, MarkRange, TextEdit};
use ruma::{MatrixToUri, UserId, matrix_uri::MatrixId};

use crate::icons;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Bold,
    Italic,
    Underline,
    Strike,
    Code,
    CodeBlock,
    Quote,
    Bullets,
    Numbers,
    /// Opens the link dialog rather than changing the text itself.
    Link,
}

impl Format {
    pub const ALL: [Format; 10] = [
        Format::Bold,
        Format::Italic,
        Format::Underline,
        Format::Strike,
        Format::Bullets,
        Format::Numbers,
        Format::Quote,
        Format::Code,
        Format::CodeBlock,
        Format::Link,
    ];

    pub fn label(self) -> Msg {
        match self {
            Format::Bold => msg!(ctx: "formatting", "Bold"),
            Format::Italic => msg!(ctx: "formatting", "Italic"),
            Format::Underline => msg!(ctx: "formatting", "Underline"),
            Format::Strike => msg!(ctx: "formatting", "Strikethrough"),
            Format::Code => msg!(ctx: "formatting", "Code"),
            Format::CodeBlock => msg!(ctx: "formatting", "Code block"),
            Format::Quote => msg!(ctx: "formatting", "Quote"),
            Format::Bullets => msg!(ctx: "formatting", "Bulleted list"),
            Format::Numbers => msg!(ctx: "formatting", "Numbered list"),
            Format::Link => msg!(ctx: "formatting", "Link"),
        }
    }

    pub fn icon(self) -> &'static Icon {
        match self {
            Format::Bold => &icons::BOLD,
            Format::Italic => &icons::ITALIC,
            Format::Underline => &icons::UNDERLINE,
            Format::Strike => &icons::STRIKETHROUGH,
            Format::Code => &icons::INLINE_CODE,
            Format::CodeBlock => &icons::CODE,
            Format::Quote => &icons::QUOTE,
            Format::Bullets => &icons::LIST_BULLETED,
            Format::Numbers => &icons::LIST_NUMBERED,
            Format::Link => &icons::LINK,
        }
    }

    /// The key that applies it with Ctrl or ⌘ held, and whether Shift is too, as in Element.
    pub fn shortcut(self) -> Option<(char, bool)> {
        match self {
            Format::Bold => Some(('b', false)),
            Format::Italic => Some(('i', false)),
            Format::Underline => Some(('u', false)),
            Format::Code => Some(('e', false)),
            Format::Strike => Some(('x', true)),
            Format::Numbers => Some(('7', true)),
            Format::Bullets => Some(('8', true)),
            Format::Quote => Some(('>', true)),
            Format::Link => Some(('l', true)),
            Format::CodeBlock => None,
        }
    }

    /// The label with its shortcut, for the button's tooltip.
    pub fn help(self) -> String {
        match self.shortcut() {
            None => self.label().tr().to_owned(),
            Some((key, shift)) => {
                let key = key.to_ascii_uppercase();
                let keys = match (cfg!(target_os = "macos"), shift) {
                    (true, true) => format!("⇧⌘{key}"),
                    (true, false) => format!("⌘{key}"),
                    (false, true) => tr!("Ctrl+Shift+{key}", key),
                    (false, false) => tr!("Ctrl+{key}", key),
                };
                tr!("{label} ({keys})", label = self.label().tr(), keys)
            }
        }
    }

    /// The Markdown around inline text in this format.
    fn markers(self) -> Option<(&'static str, &'static str)> {
        match self {
            Format::Bold => Some(("**", "**")),
            Format::Italic => Some(("_", "_")),
            Format::Underline => Some(("<u>", "</u>")),
            Format::Strike => Some(("~~", "~~")),
            Format::Code => Some(("`", "`")),
            _ => None,
        }
    }
}

/// Applies `format` to the selection, or takes it off when the selection already has it.
pub fn toggle(edit: &mut TextEdit, format: Format) {
    if edit.is_rich() {
        match format {
            Format::Bold => edit.toggle_mark(Mark::Bold),
            Format::Italic => edit.toggle_mark(Mark::Italic),
            Format::Underline => edit.toggle_mark(Mark::Underline),
            Format::Strike => edit.toggle_mark(Mark::Strike),
            Format::Code => edit.toggle_mark(Mark::Code),
            Format::CodeBlock => edit.toggle_block(Block::Code),
            Format::Quote => edit.toggle_block(Block::Quote),
            Format::Bullets => edit.toggle_block(Block::Bullet(0)),
            Format::Numbers => edit.toggle_block(Block::Numbered(0)),
            Format::Link => {}
        }
        return;
    }
    let (start, end) = edit.range();
    let change = match format {
        Format::Code if edit.text[start..end].contains('\n') => toggle_fence(&edit.text, start..end),
        Format::CodeBlock => toggle_fence(&edit.text, start..end),
        Format::Quote | Format::Bullets | Format::Numbers => toggle_lines(&edit.text, start..end, format),
        Format::Link => return,
        inline => {
            let (open, close) = inline.markers().expect("the other formats are matched above");
            toggle_inline(&edit.text, start..end, open, close)
        }
    };
    change.apply(edit);
}

/// Whether the selection has `format`, for the toolbar's pressed state.
pub fn is_active(edit: &TextEdit, format: Format) -> bool {
    if edit.is_rich() {
        return match format {
            Format::Bold => edit.has_mark(&Mark::Bold),
            Format::Italic => edit.has_mark(&Mark::Italic),
            Format::Underline => edit.has_mark(&Mark::Underline),
            Format::Strike => edit.has_mark(&Mark::Strike),
            Format::Code => edit.has_mark(&Mark::Code),
            Format::CodeBlock => edit.active_block() == Block::Code,
            Format::Quote => edit.active_block() == Block::Quote,
            Format::Bullets => matches!(edit.active_block(), Block::Bullet(_)),
            Format::Numbers => matches!(edit.active_block(), Block::Numbered(_)),
            Format::Link => edit.active_link().is_some(),
        };
    }
    let (start, end) = edit.range();
    let text = edit.text.as_str();
    match format {
        Format::CodeBlock => fence_around(text, start..end).is_some(),
        Format::Quote | Format::Bullets | Format::Numbers => {
            let lines = whole_lines(text, start..end);
            !lines.is_empty() && text[lines].split('\n').filter(|line| !line.trim().is_empty()).all(|line| line_marker(line, format).is_some())
        }
        Format::Link => link_at(text, start..end).is_some(),
        inline => {
            let (open, close) = inline.markers().expect("the other formats are matched above");
            let segments = segments(text, start..end);
            !segments.is_empty() && segments.into_iter().all(|segment| markers_around(text, segment, open, close).is_some())
        }
    }
}

/// Edits to Markdown source, in order and apart from each other, and the selection after them.
#[derive(Debug, PartialEq)]
struct Change {
    splices: Vec<(Range<usize>, String)>,
    select: Range<usize>,
}

impl Change {
    /// Splices with the selection staying on the text it covered. Text put in at the
    /// selection's start ends up before it, and at its end, after it.
    fn new(splices: Vec<(Range<usize>, String)>, select: Range<usize>) -> Self {
        let shift = |at: usize, inserts_before: bool| {
            let mut to = at;
            for (range, with) in &splices {
                let before = range.end < at || (range.end == at && (!range.is_empty() || inserts_before));
                if inserts_before && range.start == at && !range.is_empty() {
                    // Replacing what the selection starts with, such as a list marker.
                    to += with.len();
                } else if before {
                    to = to + with.len() - range.len();
                } else if range.start < at {
                    to = to - (at - range.start) + with.len();
                }
            }
            to
        };
        let start = shift(select.start, true);
        let select = start..shift(select.end, select.is_empty()).max(start);
        Self { splices, select }
    }

    /// Applies the edits as one undo step. Pills outside the spliced ranges are kept.
    fn apply(self, edit: &mut TextEdit) {
        edit.undo_group(|edit| {
            for (range, with) in self.splices.into_iter().rev() {
                edit.set_selection(range.start, range.end);
                edit.insert(&with);
            }
        });
        edit.set_selection(self.select.start, self.select.end);
    }
}

const INLINE: [Format; 5] = [Format::Bold, Format::Italic, Format::Underline, Format::Strike, Format::Code];

/// The parts of the selection inline markers go around: they work within a paragraph only, not
/// across a blank line, and not across the markers of list items, quotes and headings.
fn segments(text: &str, selection: Range<usize>) -> Vec<Range<usize>> {
    let selection = match selection.is_empty() {
        true => word_at(text, selection.start),
        false => selection,
    };
    let selected = &text[selection.clone()];
    let by_line = text[whole_lines(text, selection.clone())].split('\n').any(|line| block_marker(line) > 0);
    let mut out = Vec::new();
    let mut at = selection.start;
    for part in selected.split(if by_line { "\n" } else { "\n\n" }) {
        let mut start = at;
        at += part.len() + if by_line { 1 } else { 2 };
        if by_line {
            // A selection that starts within a line's marker starts after it.
            let line = text[..start].rfind('\n').map_or(0, |nl| nl + 1);
            let end = text[line..].find('\n').map_or(text.len(), |nl| line + nl);
            start = start.max(line + block_marker(&text[line..end])).min(selection.start.max(start) + part.len());
        }
        let end = at - if by_line { 1 } else { 2 };
        let covered = &text[start.min(end)..end];
        let start = start + (covered.len() - covered.trim_start().len());
        let end = start + covered.trim().len();
        if start < end {
            out.push(start..end);
        }
    }
    out
}

/// How many bytes of `line` are its list, quote or heading marker.
fn block_marker(line: &str) -> usize {
    let indent = line.len() - line.trim_start().len();
    let rest = &line[indent..];
    let marker = if rest.starts_with(['-', '*', '+']) || rest.starts_with('>') {
        1
    } else if rest.starts_with('#') {
        rest.len() - rest.trim_start_matches('#').len()
    } else {
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits > 0 && rest[digits..].starts_with(['.', ')']) { digits + 1 } else { 0 }
    };
    match marker {
        0 => 0,
        _ if rest[marker..].starts_with(' ') => indent + marker + 1,
        _ if rest.starts_with('>') => indent + marker,
        _ => 0,
    }
}

/// The word around `at`, or an empty range there.
fn word_at(text: &str, at: usize) -> Range<usize> {
    let word = |c: char| c.is_alphanumeric() || c == '\'';
    let start = text[..at].char_indices().rev().take_while(|&(_, c)| word(c)).last().map_or(at, |(i, _)| i);
    let end = text[at..].char_indices().find(|&(_, c)| !word(c)).map_or(text.len(), |(i, _)| at + i);
    start..end
}

/// The other inline formats' markers.
fn others(open: &str) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
    INLINE.iter().filter_map(|format| format.markers()).filter(move |(other, _)| *other != open)
}

/// `segment` without the inline markers at its edges.
fn core(text: &str, segment: Range<usize>) -> Range<usize> {
    let Range { mut start, mut end } = segment.clone();
    let all = || INLINE.iter().filter_map(|format| format.markers());
    while let Some((open, _)) = all().find(|(open, _)| text[start..end].starts_with(open)) {
        start += open.len();
    }
    while let Some((_, close)) = all().find(|(_, close)| text[start..end].ends_with(close)) {
        end -= close.len();
    }
    if start < end { start..end } else { segment }
}

/// The marker pairs in the paragraph or list item around `at`, in order.
fn pairs(text: &str, at: usize, open: &str, close: &str) -> Vec<(Range<usize>, Range<usize>)> {
    let line = whole_lines(text, at..at);
    let bounds = match block_marker(&text[line.clone()]) {
        0 => text[..at].rfind("\n\n").map_or(0, |i| i + 2)..text[at..].find("\n\n").map_or(text.len(), |i| at + i),
        _ => line,
    };
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let marks_at = |marker: &str, i: usize| {
        let (before, after) = (text[..i].chars().next_back(), text[i + marker.len()..].chars().next());
        match marker {
            // Next to another of its kind it belongs to a longer marker, and within a word an
            // underscore is just that.
            "_" => before != Some('_') && after != Some('_') && !(word(before) && word(after)),
            "`" => before != Some('`') && after != Some('`'),
            _ => true,
        }
    };
    let mut out = Vec::new();
    let mut opened: Option<Range<usize>> = None;
    let mut i = bounds.start;
    while let Some(c) = text[i..bounds.end].chars().next() {
        let rest = &text[i..bounds.end];
        if let Some(o) = opened.clone()
            && rest.starts_with(close)
            && marks_at(close, i)
            && !text[..i].ends_with(char::is_whitespace)
        {
            i += close.len();
            // A pair with nothing in it isn't one.
            if o.end < i - close.len() {
                out.push((o, i - close.len()..i));
                opened = None;
            }
        } else if opened.is_none() && rest.starts_with(open) && marks_at(open, i) && !rest[open.len()..].starts_with(char::is_whitespace) {
            opened = Some(i..i + open.len());
            i += open.len();
        } else {
            i += c.len_utf8();
        }
    }
    out
}

/// The markers that format all of `segment`.
fn markers_around(text: &str, segment: Range<usize>, open: &str, close: &str) -> Option<(Range<usize>, Range<usize>)> {
    let core = core(text, segment);
    pairs(text, core.start, open, close).into_iter().find(|(o, c)| o.end <= core.start && core.end <= c.start)
}

/// Takes the format given by the markers `o` and `c` off `segment` only.
fn unformat(text: &str, segment: Range<usize>, (o, c): (Range<usize>, Range<usize>), open: &str, close: &str) -> Vec<(Range<usize>, String)> {
    let core = core(text, segment);
    let (left, right) = (&text[o.end..core.start], &text[core.end..c.start]);
    let blank = |part: &str| others(open).fold(part.to_owned(), |part, (o, c)| part.replace(o, "").replace(c, "")).trim().is_empty();
    // Splitting another format's text would leave its markers crossing these.
    let whole = |part: &str| {
        others(open).all(|(o, c)| if o == c { part.matches(o).count() % 2 == 0 } else { part.matches(o).count() == part.matches(c).count() })
    };
    let mut splices = Vec::with_capacity(4);
    let split = whole(left) && whole(right);
    if split && !blank(left) {
        let at = o.end + left.trim_end().len();
        splices.push((at..at, close.to_owned()));
    } else {
        splices.push((o, String::new()));
    }
    if split && !blank(right) {
        let at = c.start - right.trim_start().len();
        splices.push((at..at, open.to_owned()));
    } else {
        splices.push((c, String::new()));
    }
    splices
}

/// Formats `segment`, joining it with formatted text it touches.
fn enclose(text: &str, segment: Range<usize>, open: &str, close: &str) -> Vec<(Range<usize>, String)> {
    let touched: Vec<_> =
        pairs(text, segment.start, open, close).into_iter().filter(|(o, c)| o.start < segment.end && segment.start < c.end).collect();
    let start = touched.first().map_or(segment.start, |(o, _)| o.start.min(segment.start));
    let end = touched.last().map_or(segment.end, |(_, c)| c.end.max(segment.end));
    let mut splices = vec![(start..start, open.to_owned())];
    for (o, c) in touched {
        splices.extend([(o, String::new()), (c, String::new())]);
    }
    splices.push((end..end, close.to_owned()));
    splices
}

fn toggle_inline(text: &str, selection: Range<usize>, open: &str, close: &str) -> Change {
    let segments = segments(text, selection.clone());
    if segments.is_empty() {
        let at = selection.end;
        // Between a pair of markers with nothing in them yet: take the pair out again.
        if text[..at].ends_with(open) && text[at..].starts_with(close) {
            let around = at - open.len()..at + close.len();
            return Change { select: around.start..around.start, splices: vec![(around, String::new())] };
        }
        return Change { splices: vec![(at..at, format!("{open}{close}"))], select: at + open.len()..at + open.len() };
    }
    let found: Vec<_> = segments.iter().map(|segment| markers_around(text, segment.clone(), open, close)).collect();
    let remove = found.iter().all(Option::is_some);
    let mut splices = Vec::with_capacity(segments.len() * 2);
    for (segment, markers) in segments.iter().zip(found) {
        match markers {
            Some(markers) if remove => splices.extend(unformat(text, segment.clone(), markers, open, close)),
            // Already formatted among parts that aren't.
            Some(_) => {}
            None => splices.extend(enclose(text, segment.clone(), open, close)),
        }
    }
    let covered = match selection.is_empty() {
        true => selection,
        false => segments[0].start..segments[segments.len() - 1].end,
    };
    Change::new(splices, covered)
}

/// The lines `selection` touches, whole and without the last line break. A selection that ends
/// at the start of a line doesn't touch it.
fn whole_lines(text: &str, selection: Range<usize>) -> Range<usize> {
    let start = text[..selection.start].rfind('\n').map_or(0, |nl| nl + 1);
    let last = if selection.end > selection.start && text[..selection.end].ends_with('\n') { selection.end - 1 } else { selection.end };
    let end = text[last..].find('\n').map_or(text.len(), |nl| last + nl);
    start..end.max(start)
}

/// How many bytes at the start of `line` mark it as `format`.
fn line_marker(line: &str, format: Format) -> Option<usize> {
    let rest = line.trim_start();
    let matches = match format {
        Format::Quote => rest.starts_with('>'),
        Format::Bullets => rest.starts_with(['-', '*', '+']),
        Format::Numbers => rest.starts_with(|c: char| c.is_ascii_digit()),
        _ => false,
    };
    matches.then(|| block_marker(line)).filter(|len| *len > 0)
}

/// Turns the selected lines into quotes or list items, or back into plain lines.
fn toggle_lines(text: &str, selection: Range<usize>, format: Format) -> Change {
    let lines = whole_lines(text, selection.clone());
    let blank = text[lines.clone()].trim().is_empty();
    let remove = !blank && text[lines.clone()].split('\n').filter(|line| !line.trim().is_empty()).all(|line| line_marker(line, format).is_some());
    let mut splices = Vec::new();
    let mut at = lines.start;
    let mut number = 0;
    for line in text[lines.clone()].split('\n') {
        let start = at;
        at += line.len() + 1;
        if remove {
            if let Some(len) = line_marker(line, format) {
                splices.push((start..start + len, String::new()));
            }
            continue;
        }
        // Blank lines within a quote belong to it; a list skips them.
        if line.trim().is_empty() && !blank && format != Format::Quote {
            continue;
        }
        let replaces = match format {
            Format::Quote => 0,
            _ => line_marker(line, Format::Bullets).or_else(|| line_marker(line, Format::Numbers)).unwrap_or(0),
        };
        number += 1;
        let marker = match format {
            Format::Quote => "> ".to_owned(),
            Format::Bullets => "- ".to_owned(),
            _ => format!("{number}. "),
        };
        splices.push((start..start + replaces, marker));
    }
    // Markdown continues a quote or list into the text after it without a blank line between.
    if !remove && text[lines.end..].starts_with('\n') && !text[lines.end + 1..].starts_with('\n') && text.len() > lines.end + 1 {
        let next = &text[lines.end + 1..];
        if line_marker(&next[..next.find('\n').unwrap_or(next.len())], format).is_none() {
            splices.push((lines.end..lines.end, "\n".to_owned()));
        }
    }
    let mut change = Change::new(splices, if selection.is_empty() { selection.clone() } else { lines });
    if selection.is_empty() && blank && !remove {
        // The caret goes after the marker of the line it starts.
        change.select = change.select.end..change.select.end;
    }
    change
}

/// The fence lines, line breaks included, of the code block `selection` is all of or lies in.
fn fence_around(text: &str, selection: Range<usize>) -> Option<(Range<usize>, Range<usize>)> {
    let mut open: Option<Range<usize>> = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let start = at;
        at += line.len();
        if !line.starts_with("```") {
            continue;
        }
        match open.take() {
            None => open = Some(start..at),
            Some(first) => {
                let end = start + line.trim_end_matches('\n').len();
                if first.start <= selection.start && selection.start <= end && selection.end <= at {
                    // The break before the closing fence goes with it.
                    return Some((first.clone(), start.saturating_sub(1).max(first.end)..end));
                }
            }
        }
    }
    None
}

fn toggle_fence(text: &str, selection: Range<usize>) -> Change {
    if let Some((open, close)) = fence_around(text, selection.clone()) {
        let inside = selection.start.clamp(open.end, close.start)..selection.end.clamp(open.end, close.start);
        return Change::new(vec![(open, String::new()), (close, String::new())], inside);
    }
    let lines = whole_lines(text, selection.clone());
    let after = if text[lines.end..].is_empty() { "\n```" } else { "\n```\n" };
    // A following line keeps its own break: the fence only needs one of them.
    let after = if text[lines.end..].starts_with('\n') { "\n```" } else { after };
    let caret = lines.is_empty() || selection.is_empty();
    let covered = if caret { selection } else { lines.clone() };
    let mut change = Change::new(vec![(lines.start..lines.start, "```\n".to_owned()), (lines.end..lines.end, after.to_owned())], covered);
    if lines.is_empty() {
        // Both fences went in at the caret, which belongs between them.
        change.select = lines.start + 4..lines.start + 4;
    }
    change
}

/// A Markdown link: all of it, its text and its address.
#[derive(Debug, PartialEq)]
struct SourceLink {
    range: Range<usize>,
    text: String,
    url: String,
}

/// The Markdown link `selection` lies in.
fn link_at(text: &str, selection: Range<usize>) -> Option<SourceLink> {
    let mut opens = Vec::new();
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '[' => opens.push(at),
            ']' => {
                let Some(start) = opens.pop() else { continue };
                if start > selection.start || !text[at..].starts_with("](") { continue; }
                let address = &text[at + 2..];
                let Some(len) = (if address.starts_with('<') {
                    address.find(">)").map(|i| i + 1)
                } else {
                    address.find(')')
                }) else { continue };
                let end = at + 3 + len;
                if selection.end <= end {
                    let url = &address[..len];
                    let url = url.strip_prefix('<').and_then(|s| s.strip_suffix('>')).unwrap_or(url);
                    return Some(SourceLink { range: start..end, text: text[start + 1..at].to_owned(), url: url.to_owned() });
                }
            }
            _ => {}
        }
    }
    None
}

/// What the link dialog starts from.
#[derive(Debug, PartialEq)]
pub struct LinkTarget {
    /// What the link replaces.
    pub range: Range<usize>,
    pub text: String,
    /// The address, when there already is a link.
    pub url: Option<String>,
}

pub fn link_target(edit: &TextEdit) -> LinkTarget {
    let (start, end) = edit.range();
    if edit.is_rich() {
        let link = edit.marks().iter().find(|mark| matches!(mark.mark, Mark::Link(_)) && mark.start <= start && end <= mark.end);
        return match link {
            Some(link) => LinkTarget { range: link.range(), text: edit.text[link.range()].to_owned(), url: link.mark.link_url().map(str::to_owned) },
            None => LinkTarget { range: start..end, text: edit.text[start..end].to_owned(), url: None },
        };
    }
    match link_at(&edit.text, start..end) {
        Some(link) => LinkTarget { range: link.range, text: link.text, url: Some(link.url) },
        None => LinkTarget { range: start..end, text: edit.text[start..end].to_owned(), url: None },
    }
}

/// Puts a link in place of `range`; without a `url`, just the text.
pub fn set_link(edit: &mut TextEdit, range: Range<usize>, label: &str, url: Option<&str>) {
    let label = label.replace('\n', " ");
    let rich = edit.is_rich();
    edit.undo_group(|edit| {
        edit.set_selection(range.start, range.end);
        if rich {
            // Keep the formatting of text that stays the same.
            if edit.selected() != label {
                edit.insert(&label);
                edit.set_selection(range.start, range.start + label.len());
            }
            edit.set_link(url);
            edit.set_caret(range.start + label.len());
            return;
        }
        match url {
            Some(url) if url.contains([' ', '(', ')']) => edit.insert(&format!("[{label}](<{url}>)")),
            Some(url) => edit.insert(&format!("[{label}]({url})")),
            None => edit.insert(&label),
        }
    });
}

/// `address` as a link's URL: `https://` is added to a bare host name, as Element does.
pub fn link_url(address: &str) -> String {
    let address = address.trim();
    let has_scheme = address.split_once(':').is_some_and(|(scheme, _)| {
        scheme.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    });
    match (has_scheme, address.contains('@')) {
        (true, _) => address.to_owned(),
        (false, true) => format!("mailto:{address}"),
        (false, false) => format!("https://{address}"),
    }
}

/// The user a matrix.to link points at.
fn mentioned(url: &str) -> Option<String> {
    match MatrixToUri::parse(url).ok()?.id() {
        MatrixId::User(user) => Some(user.to_string()),
        _ => None,
    }
}

fn mention_link(user: &str) -> Option<String> {
    <&UserId>::try_from(user).ok().map(|user| user.matrix_to_uri().to_string())
}

/// Whether the rich text has nothing Markdown or HTML would need to say.
fn unformatted(edit: &TextEdit) -> bool {
    edit.marks().is_empty() && edit.blocks().iter().all(|block| *block == Block::Paragraph)
}

/// The Markdown source, with each mention as a link to its user.
pub fn markdown(edit: &TextEdit) -> String {
    if edit.is_rich() {
        return RichText::from_html(&html(edit)).to_markdown();
    }
    let mut out = String::with_capacity(edit.text.len());
    let mut at = 0;
    for (range, user) in edit.pills() {
        out.push_str(&edit.text[at..range.start]);
        let label = &edit.text[range.clone()];
        match mention_link(user) {
            Some(link) => {
                out.push('[');
                for c in label.chars() {
                    if matches!(c, '[' | ']' | '\\' | '*' | '_' | '`' | '<') {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push_str("](");
                out.push_str(&link);
                out.push(')');
            }
            None => out.push_str(label),
        }
        at = range.end;
    }
    out.push_str(&edit.text[at..]);
    out
}

/// The rich text as message HTML, with each mention as a link to its user.
pub fn html(edit: &TextEdit) -> String {
    let marks = edit.marks().iter().filter_map(|mark| {
        let kind = match mark.mark.pill_id() {
            Some(user) => Mark::Link(mention_link(user)?),
            None => mark.mark.clone(),
        };
        Some(MarkRange::new(mark.range(), kind))
    });
    TextEdit::from_parts(edit.text.as_str(), marks.collect(), edit.blocks().to_vec()).with_soft_breaks(edit.soft_breaks().to_vec()).to_html()
}

/// What the editor holds as a message, and the users it mentions.
pub fn compose(edit: &TextEdit) -> (MessageBody, Box<[Arc<str>]>) {
    let mut mentions: Vec<Arc<str>> = Vec::new();
    for (_, user) in edit.pills() {
        if mention_link(user).is_some() && !mentions.iter().any(|known| **known == *user) {
            mentions.push(user.into());
        }
    }
    let text = if !edit.is_rich() {
        let source = markdown(edit).trim().to_owned();
        let plain = (!mentions.is_empty()).then(|| edit.text.trim().to_owned());
        BodyText::Markdown { source, plain }
    } else if unformatted(edit) {
        BodyText::Plain(edit.text.trim().to_owned())
    } else {
        // Blank lines around the message would be paragraphs of their own.
        let mut edit = edit.clone();
        let end = edit.text.trim_end().len();
        edit.set_selection(end, edit.text.len());
        edit.insert("");
        let start = edit.text.len() - edit.text.trim_start().len();
        edit.set_selection(0, start);
        edit.insert("");
        let html = html(&edit);
        let plain = RichText::from_html(&html).to_readable_markdown();
        // The specification asks for inline content without a paragraph around it.
        let inline = html.strip_prefix("<p>").and_then(|rest| rest.strip_suffix("</p>")).filter(|rest| !rest.contains("<p>"));
        let html = inline.map(str::to_owned).unwrap_or(html);
        BodyText::Html { html, plain }
    };
    (MessageBody::new(text), mentions.into())
}

/// The text with each mention as the user's ID, which is what commands take.
pub fn text_with_ids(edit: &TextEdit) -> String {
    let mut out = String::with_capacity(edit.text.len());
    let mut at = 0;
    for (range, user) in edit.pills() {
        out.push_str(&edit.text[at..range.start]);
        out.push_str(user);
        at = range.end;
    }
    out.push_str(&edit.text[at..]);
    out
}

/// A copy of the editor without its first `bytes`.
pub fn without_start(edit: &TextEdit, bytes: usize) -> TextEdit {
    let mut rest = edit.clone();
    rest.set_selection(0, bytes);
    rest.insert("");
    rest
}

/// Where the text is code, which has no spelling.
pub fn code_ranges(edit: &TextEdit) -> Vec<Range<usize>> {
    if edit.is_rich() {
        let marks = edit.marks().iter().filter(|mark| mark.mark == Mark::Code).map(MarkRange::range);
        let blocks = edit.paragraphs().into_iter().filter(|paragraph| paragraph.block == Block::Code).map(|paragraph| paragraph.range);
        return marks.chain(blocks).collect();
    }
    // Runs of backticks open and close code in turn; one left open runs to the end.
    let mut out = Vec::new();
    let mut open = None;
    let mut at = 0;
    for run in edit.text.split_inclusive(|c| c != '`') {
        let ticks = run.len() - run.trim_start_matches('`').len();
        if ticks > 0 {
            match open.take() {
                None => open = Some(at),
                Some(start) => out.push(start..at + ticks),
            }
        }
        at += run.len();
    }
    out.extend(open.map(|start| start..edit.text.len()));
    out
}

/// An editor over Markdown `source`, whose links to users become pills.
fn from_markdown(source: &str) -> TextEdit {
    const LINK: &str = "](https://matrix.to/#/";
    let mut text = String::with_capacity(source.len());
    let mut pills = Vec::new();
    let mut at = 0;
    for (middle, _) in source.match_indices(LINK) {
        if middle < at {
            continue;
        }
        let url = middle + 2;
        let Some(end) = source[url..].find(')').map(|i| url + i) else { break };
        // The bracket that opens the label isn't one the label escapes.
        let Some(start) = source[at..middle].rmatch_indices('[').map(|(i, _)| at + i).find(|&i| !source[..i].ends_with('\\')) else { continue };
        let Some(user) = mentioned(&source[url..end]) else { continue };
        text.push_str(&source[at..start]);
        let label = text.len();
        let mut chars = source[start + 1..middle].chars();
        while let Some(c) = chars.next() {
            text.push(if c == '\\' { chars.next().unwrap_or(c) } else { c });
        }
        pills.push(MarkRange::new(label..text.len(), Mark::Pill(user)));
        at = end + 1;
    }
    text.push_str(&source[at..]);
    let mut edit = TextEdit::new(text);
    edit.set_marks(pills);
    edit
}

/// A rich text editor over message HTML, whose links to users become pills.
fn from_html(html: &str) -> TextEdit {
    let mut edit = TextEdit::from_html(html);
    let marks = edit
        .marks()
        .iter()
        .map(|mark| match mark.mark.link_url().and_then(mentioned) {
            Some(user) => MarkRange::new(mark.range(), Mark::Pill(user)),
            None => mark.clone(),
        })
        .collect();
    edit.set_marks(marks);
    edit
}

/// An editor holding a stored draft: Markdown, and the HTML it was written as if it was rich.
pub fn restore(source: &str, html: Option<&str>, rich: bool) -> TextEdit {
    match (rich, html) {
        (true, Some(html)) => from_html(html),
        _ => convert(from_markdown(source), rich),
    }
}

/// An editor holding what `body` says, to edit a message.
pub fn edit(body: &RichText, rich: bool) -> TextEdit {
    match (body.as_unformatted(), rich) {
        (Some(text), true) => TextEdit::new(text).rich(),
        (Some(text), false) => TextEdit::new(text),
        (None, true) => from_html(&body.to_html()),
        (None, false) => from_markdown(&body.to_markdown()),
    }
}

/// The same message in the other editor when `edit` isn't in the wanted one, keeping focus.
pub fn convert(edit: TextEdit, rich: bool) -> TextEdit {
    if edit.is_rich() == rich {
        return edit;
    }
    let mut out = match (rich, unformatted(&edit)) {
        (true, _) => match markdown_to_html(&markdown(&edit)) {
            Some(html) => from_html(&html),
            None => TextEdit::new(edit.text.as_str()).rich(),
        },
        (false, _) => from_markdown(&markdown(&edit)),
    };
    out.focused = edit.focused;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` with its selection between `|`s (one `|`: a caret).
    fn marked(text: &str) -> TextEdit {
        let start = text.find('|').expect("a selection");
        let end = text.rfind('|').expect("a selection");
        let mut edit = TextEdit::new(text.replace('|', ""));
        edit.set_selection(start, if end > start { end - 1 } else { start });
        edit
    }

    fn shown(edit: &TextEdit) -> String {
        let (start, end) = edit.range();
        let text = &edit.text;
        match start == end {
            true => format!("{}|{}", &text[..start], &text[start..]),
            false => format!("{}|{}|{}", &text[..start], &text[start..end], &text[end..]),
        }
    }

    #[track_caller]
    fn toggled(from: &str, format: Format, to: &str) {
        let mut edit = marked(from);
        toggle(&mut edit, format);
        assert_eq!(shown(&edit), to, "{format:?} on {from:?}");
    }

    /// Checks both directions, and that the toolbar shows the format while it applies.
    #[track_caller]
    fn both_ways(plain: &str, format: Format, formatted: &str) {
        toggled(plain, format, formatted);
        toggled(formatted, format, plain);
        assert!(!is_active(&marked(plain), format), "{format:?} in {plain:?}");
        assert!(is_active(&marked(formatted), format), "{format:?} in {formatted:?}");
    }

    #[test]
    fn inline_formats_wrap_and_unwrap_the_selection() {
        both_ways("say |hello| now", Format::Bold, "say **|hello|** now");
        both_ways("say |hello| now", Format::Italic, "say _|hello|_ now");
        both_ways("say |hello| now", Format::Underline, "say <u>|hello|</u> now");
        both_ways("say |hello| now", Format::Strike, "say ~~|hello|~~ now");
        both_ways("say |hello| now", Format::Code, "say `|hello|` now");
        both_ways("|é|", Format::Bold, "**|é|**");
    }

    #[test]
    fn markers_inside_the_selection_are_removed_too() {
        toggled("say |**hello**| now", Format::Bold, "say |hello| now");
        toggled("|_a_ and _b_|", Format::Bold, "**|_a_ and _b_|**");
    }

    #[test]
    fn spaces_at_the_edges_stay_outside() {
        toggled("say| hello |now", Format::Bold, "say **|hello|** now");
    }

    #[test]
    fn formats_nest_and_come_off_through_each_other() {
        toggled("_|both|_", Format::Bold, "_**|both|**_");
        toggled("**_|both|_**", Format::Bold, "_|both|_");
        toggled("|**_both_**|", Format::Italic, "|**both**|");
        // An italic underscore isn't half of a bold marker.
        assert!(!is_active(&marked("__|x|__"), Format::Italic));
    }

    #[test]
    fn partly_formatted_selections_join_or_split() {
        toggled("|**a** b|", Format::Bold, "**|a b|**");
        toggled("|_a_ b _c_|", Format::Italic, "_|a b c|_");
        toggled("**a|** b| c", Format::Bold, "**a| b|** c");
        toggled("**say |hello| now**", Format::Bold, "**say** |hello| **now**");
        toggled("**|say| hello**", Format::Bold, "|say| **hello**");
        // Splitting here would leave the italics half inside.
        toggled("**a _|b| c_**", Format::Bold, "a _|b| c_");
        // Not markers at all.
        toggled("|snake_case_name|", Format::Italic, "_|snake_case_name|_");
        toggled("|2 ** 3|", Format::Bold, "**|2 ** 3|**");
    }

    #[test]
    fn a_caret_formats_its_word_or_opens_an_empty_pair() {
        both_ways("one tw|o three", Format::Bold, "one **tw|o** three");
        toggled("one | three", Format::Bold, "one **|** three");
        toggled("one **|** three", Format::Bold, "one | three");
        toggled("|", Format::Code, "`|`");
        toggled("`|`", Format::Code, "|");
    }

    #[test]
    fn paragraphs_and_list_items_are_wrapped_one_by_one() {
        both_ways("|one\ntwo|", Format::Bold, "**|one\ntwo|**");
        both_ways("|one\n\ntwo|", Format::Bold, "**|one**\n\n**two|**");
        toggled("|- one\n- two|", Format::Bold, "- **|one**\n- **two|**");
        toggled("- **|one**\n- **two|**", Format::Bold, "- |one\n- two|");
        // Partly formatted: the rest joins in.
        toggled("|**one**\n\ntwo|", Format::Bold, "|**one**\n\n**two|**");
    }

    #[test]
    fn quotes_and_lists_mark_whole_lines() {
        toggled("one\ntw|o\nthree", Format::Quote, "one\n> tw|o\n\nthree");
        both_ways("|one\ntwo|", Format::Quote, "> |one\n> two|");
        both_ways("|one\ntwo|", Format::Bullets, "- |one\n- two|");
        both_ways("|one\ntwo|", Format::Numbers, "1. |one\n2. two|");
        toggled("|", Format::Bullets, "- |");
        // Switching kinds replaces the markers.
        toggled("- |one\n- two|", Format::Numbers, "1. |one\n2. two|");
        // A selection that ends where the next line starts leaves that line alone.
        toggled("|one\n|two", Format::Quote, "> |one|\n\ntwo");
        toggled("|a\n\nb|", Format::Numbers, "1. |a\n\n2. b|");
    }

    #[test]
    fn code_blocks_fence_whole_lines() {
        toggled("|```\nx\n```\n|next", Format::CodeBlock, "|x|\nnext");
        assert!(fence_around("```\nx\n```\nnext", 10..10).is_none());
        both_ways("|let x;\nlet y;|", Format::CodeBlock, "```\n|let x;\nlet y;|\n```");
        toggled("|let x;\nlet y;|", Format::Code, "```\n|let x;\nlet y;|\n```");
        toggled("|", Format::CodeBlock, "```\n|\n```");
        toggled("a\n|b|\nc", Format::CodeBlock, "a\n```\n|b|\n```\nc");
        toggled("|```rust\nfn x() {}\n```|", Format::CodeBlock, "|fn x() {}|");
    }

    #[test]
    fn toggling_is_one_undo_step_and_keeps_mentions() {
        let mut edit = TextEdit::new("hi ");
        edit.insert_pill("@bob:example.org", "Bob");
        edit.set_selection(0, edit.text.len());
        toggle(&mut edit, Format::Bold);
        assert_eq!(edit.text, "**hi Bob**");
        assert_eq!(edit.pills().map(|(range, user)| (&edit.text[range], user)).collect::<Vec<_>>(), [("Bob", "@bob:example.org")]);
        edit.undo();
        assert_eq!(edit.text, "hi Bob");
        assert_eq!(edit.pills().count(), 1);
    }

    #[test]
    fn links_are_made_changed_and_removed() {
        assert_eq!(link_url("3dprinter:8080"), "https://3dprinter:8080");
        assert_eq!(link_url("tel:123"), "tel:123");
        for source in [r"foo](bar) [|x|](https://e.org)", r"[a\[|x|\]](https://e.org)"] {
            let target = link_target(&marked(source));
            assert_eq!(target.url.as_deref(), Some("https://e.org"));
        }
        assert_eq!(link_target(&marked(r"\[|x|](https://e.org)")).url, None);
        let mut edit = marked("see |the docs| now");
        let target = link_target(&edit);
        assert_eq!((target.text.as_str(), target.url.as_deref()), ("the docs", None));
        set_link(&mut edit, target.range, "the docs", Some("https://example.org"));
        assert_eq!(edit.text, "see [the docs](https://example.org) now");

        edit.set_caret(8);
        let target = link_target(&edit);
        assert_eq!((target.text.as_str(), target.url.as_deref()), ("the docs", Some("https://example.org")));
        set_link(&mut edit, target.range, "the docs", None);
        assert_eq!(edit.text, "see the docs now");

        assert_eq!(link_url("example.org/a"), "https://example.org/a");
        assert_eq!(link_url("http://example.org"), "http://example.org");
        assert_eq!(link_url("bob@example.org"), "mailto:bob@example.org");
    }

    #[test]
    fn rich_text_sends_html_and_a_markdown_fallback() {
        let mut edit = TextEdit::new("hi Bob").rich();
        edit.replace_with_pill(3..6, "@bob:example.org", "Bob");
        edit.set_selection(0, 2);
        toggle(&mut edit, Format::Bold);
        let (body, mentions) = compose(&edit);
        assert_eq!(
            body.text,
            BodyText::Html {
                html: "<strong>hi</strong> <a href=\"https://matrix.to/#/@bob:example.org\">Bob</a>".into(),
                plain: "**hi** Bob".into()
            }
        );
        assert_eq!(&*mentions, [Arc::<str>::from("@bob:example.org")]);
        // Unformatted rich text is a plain message, whatever Markdown would make of it.
        let (body, _) = compose(&TextEdit::new("2 * 3 * 4\n").rich());
        assert_eq!(body.text, BodyText::Plain("2 * 3 * 4".into()));
    }

    #[test]
    fn messages_and_drafts_round_trip_through_both_editors() {
        let html = "<strong>hi</strong> <a href=\"https://matrix.to/#/@bob:example.org\">Bob [x]</a>, <em>see</em> <a href=\"https://example.org\">this</a>";
        let body = RichText::from_html(html);
        for rich in [false, true] {
            let edit = edit(&body, rich);
            assert_eq!(edit.pills().map(|(range, user)| (&edit.text[range], user)).collect::<Vec<_>>(), [("Bob [x]", "@bob:example.org")]);
            let (message, mentions) = compose(&edit);
            let sent = match message.text {
                BodyText::Html { html, .. } => html,
                BodyText::Markdown { source, .. } => markdown_to_html(&source).expect("formatted"),
                BodyText::Plain(text) => panic!("lost its formatting: {text}"),
            };
            assert_eq!(RichText::from_html(&sent).to_html(), body.to_html(), "rich: {rich}");
            assert_eq!(mentions.len(), 1);

            let stored = rich.then(|| super::html(&edit));
            for reopened_rich in [false, true] {
                let reopened = restore(&markdown(&edit), stored.as_deref(), reopened_rich);
                assert_eq!(reopened.is_rich(), reopened_rich);
                assert_eq!(markdown(&reopened), markdown(&edit), "stored rich: {rich}, reopened rich: {reopened_rich}");
            }
        }
    }

    #[test]
    fn code_is_left_out_of_spell_checking() {
        let edit = TextEdit::new("a `bb` c ```dd\nee``` f");
        let code: Vec<&str> = code_ranges(&edit).into_iter().map(|range| &edit.text[range]).collect();
        assert_eq!(code, ["`bb`", "```dd\nee```"]);
        let mut rich = TextEdit::new("a bb c").rich();
        rich.set_selection(2, 4);
        toggle(&mut rich, Format::Code);
        let code: Vec<&str> = code_ranges(&rich).into_iter().map(|range| &rich.text[range]).collect();
        assert_eq!(code, ["bb"]);
    }

    #[test]
    fn switching_editors_keeps_blocks() {
        let edit = convert(TextEdit::new("- one\n- **two**\n\n> quote"), true);
        assert_eq!(edit.text, "one\ntwo\nquote");
        assert_eq!(edit.blocks(), [Block::Bullet(0), Block::Bullet(0), Block::Quote]);
        assert_eq!(convert(edit, false).text, "- one\n- **two**\n\n> quote");
    }
}
