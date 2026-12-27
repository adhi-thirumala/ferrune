//! Sanitized `org.matrix.custom.html` bodies flattened into [`RichText`].
//!
//! ruma's parser sanitizes to the spec's allow-list and maps tags to [`MatrixElement`]; this
//! walks that tree once, collapsing HTML whitespace outside `<pre>` and dropping reply
//! fallbacks, the way Element renders them.

use std::sync::Arc;

use ruma::html::{
    Html, NodeData, NodeRef,
    matrix::{AnchorUri, MatrixElement},
};

use crate::vm::{Block, Inline, InlineStyle, RichText, StyleSpan};

pub(crate) fn to_rich(html: &str) -> RichText {
    let doc = Html::parse(html);
    doc.sanitize();
    let mut blocks = Blocks::default();
    for child in doc.children() {
        blocks.node(&child);
    }
    RichText { blocks: blocks.finish().into() }
}

#[derive(Default)]
struct Blocks {
    out: Vec<Block>,
    line: Line,
}

impl Blocks {
    fn finish(mut self) -> Vec<Block> {
        self.flush();
        self.out
    }

    fn flush(&mut self) {
        if let Some(inline) = std::mem::take(&mut self.line).finish() {
            self.out.push(Block::Paragraph(inline));
        }
    }

    fn children(&mut self, node: &NodeRef) {
        for child in node.children() {
            self.node(&child);
        }
    }

    fn nested(node: &NodeRef) -> Box<[Block]> {
        let mut inner = Blocks::default();
        inner.children(node);
        inner.finish().into()
    }

    fn node(&mut self, node: &NodeRef) {
        let element = match node.data() {
            NodeData::Text(text) => {
                self.line.push_text(&text.borrow());
                return;
            }
            NodeData::Element(element) => element.to_matrix().element,
            NodeData::Document | NodeData::Other => return,
        };
        match element {
            MatrixElement::MatrixReply => {}
            MatrixElement::H(heading) => {
                self.flush();
                let mut line = Line::default();
                line.children(node);
                if let Some(inline) = line.finish() {
                    self.out.push(Block::Heading(heading.level.value(), inline));
                }
            }
            MatrixElement::Blockquote => {
                self.flush();
                self.out.push(Block::Quote(Self::nested(node)));
            }
            MatrixElement::Pre => {
                self.flush();
                let language = node
                    .children()
                    .find_map(|child| match child.as_element()?.to_matrix().element {
                        MatrixElement::Code(code) => code.language.map(|l| Arc::from(&*l)),
                        _ => None,
                    });
                let mut text = String::new();
                raw_text(node, &mut text);
                if text.ends_with('\n') {
                    text.pop();
                }
                self.out.push(Block::Code { language, text: text.into() });
            }
            MatrixElement::Ul | MatrixElement::Ol(_) => {
                self.flush();
                let start = match &element {
                    MatrixElement::Ol(ol) => Some(ol.start.map_or(1, |s| s.max(0) as u64)),
                    _ => None,
                };
                let items = node
                    .children()
                    .filter(|child| {
                        child.as_element().is_some_and(|e| matches!(e.to_matrix().element, MatrixElement::Li))
                    })
                    .map(|li| Self::nested(&li))
                    .collect();
                self.out.push(Block::List { start, items });
            }
            MatrixElement::Hr => {
                self.flush();
                self.out.push(Block::Rule);
            }
            MatrixElement::P | MatrixElement::Div(_) | MatrixElement::Details | MatrixElement::Summary
            | MatrixElement::Table
            | MatrixElement::Thead
            | MatrixElement::Tbody
            | MatrixElement::Caption
            | MatrixElement::Tr
            | MatrixElement::Li => {
                self.flush();
                self.children(node);
                self.flush();
            }
            _ => self.line.element(node, element),
        }
    }
}

/// One paragraph being assembled, with whitespace collapsed as a browser would.
#[derive(Default)]
struct Line {
    text: String,
    spans: Vec<StyleSpan>,
    pending_space: bool,
}

impl Line {
    fn finish(mut self) -> Option<Inline> {
        let trimmed = self.text.trim_end().len();
        if trimmed == 0 {
            return None;
        }
        self.text.truncate(trimmed);
        let end = trimmed as u32;
        self.spans.retain_mut(|span| {
            span.range.end = span.range.end.min(end);
            span.range.start < span.range.end
        });
        Some(Inline { text: self.text.into(), spans: self.spans.into() })
    }

    fn push_text(&mut self, raw: &str) {
        for (i, word) in raw.split(|c: char| c.is_ascii_whitespace()).enumerate() {
            if i > 0 {
                self.pending_space = true;
            }
            if word.is_empty() {
                continue;
            }
            self.flush_space();
            self.text.push_str(word);
        }
    }

    /// Emits a collapsed space owed from earlier text, so it lands outside the next span.
    fn flush_space(&mut self) {
        if self.pending_space && !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push(' ');
        }
        self.pending_space = false;
    }

    fn children(&mut self, node: &NodeRef) {
        for child in node.children() {
            match child.data() {
                NodeData::Text(text) => self.push_text(&text.borrow()),
                NodeData::Element(element) => self.element(&child, element.to_matrix().element),
                NodeData::Document | NodeData::Other => {}
            }
        }
    }

    fn element(&mut self, node: &NodeRef, element: MatrixElement) {
        let style = match element {
            MatrixElement::Td | MatrixElement::Th => {
                self.children(node);
                self.pending_space = true;
                return;
            }
            MatrixElement::Br => {
                self.text.push('\n');
                self.pending_space = false;
                return;
            }
            MatrixElement::Img(img) => {
                let alt = img.alt.or(img.title).map(|t| t.to_string()).unwrap_or_default();
                self.push_text(&alt);
                return;
            }
            MatrixElement::MatrixReply => return,
            MatrixElement::B | MatrixElement::Strong => Some(InlineStyle::Bold),
            MatrixElement::I | MatrixElement::Em => Some(InlineStyle::Italic),
            MatrixElement::U => Some(InlineStyle::Underline),
            MatrixElement::S | MatrixElement::Del => Some(InlineStyle::Strike),
            MatrixElement::Code(_) => Some(InlineStyle::Code),
            MatrixElement::Sup => Some(InlineStyle::Superscript),
            MatrixElement::Sub => Some(InlineStyle::Subscript),
            MatrixElement::A(anchor) => anchor.href.and_then(|href| match href {
                AnchorUri::Matrix(uri) => Some(InlineStyle::Mention(uri.to_string().into())),
                AnchorUri::MatrixTo(uri) => Some(InlineStyle::Mention(uri.to_string().into())),
                AnchorUri::Other(url) => Some(InlineStyle::Link(Arc::from(&*url))),
                _ => None,
            }),
            MatrixElement::Span(span) if span.spoiler.is_some() => Some(InlineStyle::Spoiler),
            MatrixElement::Span(span) => span.color.as_deref().and_then(parse_color).map(InlineStyle::Color),
            _ => None,
        };
        self.flush_space();
        let start = self.text.len() as u32;
        self.children(node);
        if let Some(style) = style {
            let end = self.text.len() as u32;
            if end > start {
                self.spans.push(StyleSpan { range: start..end, style });
            }
        }
    }
}

fn raw_text(node: &NodeRef, out: &mut String) {
    for child in node.children() {
        match child.data() {
            NodeData::Text(text) => out.push_str(&text.borrow()),
            NodeData::Element(element) if matches!(element.to_matrix().element, MatrixElement::Br) => out.push('\n'),
            NodeData::Element(_) => raw_text(&child, out),
            NodeData::Document | NodeData::Other => {}
        }
    }
}

fn parse_color(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    (hex.len() == 6).then(|| u32::from_str_radix(hex, 16).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_inline(rich: &RichText) -> &Inline {
        match &rich.blocks[0] {
            Block::Paragraph(inline) => inline,
            other => panic!("expected a paragraph, got {other:?}"),
        }
    }

    #[test]
    fn adjacent_table_cells_stay_separate() {
        let rich = to_rich("<table><tr><td>a</td><td><b>b</b></td></tr></table>");
        assert_eq!(&*first_inline(&rich).text, "a b");
    }

    #[test]
    fn styles_cover_their_text_and_whitespace_collapses() {
        let rich = to_rich("<p>Hello   <b>bold\n world</b> and <a href=\"https://example.org\">a link</a></p>");
        let inline = first_inline(&rich);
        assert_eq!(&*inline.text, "Hello bold world and a link");
        let bold = &inline.spans[0];
        assert_eq!(&inline.text[bold.range.start as usize..bold.range.end as usize], "bold world");
        assert_eq!(inline.spans[1].style, InlineStyle::Link("https://example.org".into()));
    }

    #[test]
    fn reply_fallbacks_are_dropped_and_blocks_split() {
        let rich = to_rich(
            "<mx-reply><blockquote>quoted fallback</blockquote></mx-reply>first<blockquote><p>q</p></blockquote>\
             <pre><code class=\"language-rust\">fn x() {}\n</code></pre><ol start=\"3\"><li>a</li><li>b</li></ol>",
        );
        assert_eq!(&*first_inline(&rich).text, "first");
        assert!(matches!(&rich.blocks[1], Block::Quote(inner) if inner.len() == 1));
        match &rich.blocks[2] {
            Block::Code { language, text } => {
                assert_eq!(language.as_deref(), Some("rust"));
                assert_eq!(&**text, "fn x() {}");
            }
            other => panic!("expected code, got {other:?}"),
        }
        assert!(matches!(&rich.blocks[3], Block::List { start: Some(3), items } if items.len() == 2));
    }

    #[test]
    fn user_links_become_mentions() {
        let rich = to_rich("hi <a href=\"https://matrix.to/#/@bob:example.org\">Bob</a>");
        let inline = first_inline(&rich);
        assert!(matches!(&inline.spans[0].style, InlineStyle::Mention(target) if target.contains("@bob:example.org")));
    }
}
