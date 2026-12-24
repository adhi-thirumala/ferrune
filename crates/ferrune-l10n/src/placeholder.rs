//! `{name}` placeholders: found, checked at compile time against the values given for them, and
//! filled in.

use std::fmt::{Display, Write};

/// What comes next in a message.
enum Next {
    End,
    /// A placeholder, from its opening brace to after its closing one.
    Placeholder { start: usize, end: usize },
    /// A brace that isn't part of a `{name}`.
    Stray,
}

const fn next(text: &[u8], mut at: usize) -> Next {
    while at < text.len() {
        match text[at] {
            b'}' => return Next::Stray,
            b'{' => {
                let start = at;
                at += 1;
                while at < text.len() && (text[at].is_ascii_lowercase() || text[at].is_ascii_digit() || text[at] == b'_') {
                    at += 1;
                }
                return if at < text.len() && text[at] == b'}' && at > start + 1 {
                    Next::Placeholder { start, end: at + 1 }
                } else {
                    Next::Stray
                };
            }
            _ => at += 1,
        }
    }
    Next::End
}

/// The names of the placeholders in `text`; `None` if it has a brace that isn't part of one.
pub fn placeholders(text: &str) -> Option<Vec<&str>> {
    let mut names = Vec::new();
    let mut at = 0;
    loop {
        match next(text.as_bytes(), at) {
            Next::End => return Some(names),
            Next::Stray => return None,
            Next::Placeholder { start, end } => {
                names.push(&text[start + 1..end - 1]);
                at = end;
            }
        }
    }
}

/// `text` with its placeholders replaced by their values, which are taken as they are, braces
/// included.
#[doc(hidden)]
pub fn fill(text: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(text.len() + 16 * values.len());
    let mut at = 0;
    while let Next::Placeholder { start, end } = next(text.as_bytes(), at) {
        out.push_str(&text[at..start]);
        if let Some((_, value)) = values.iter().find(|(name, _)| *name == &text[start + 1..end - 1]) {
            write!(out, "{value}").expect("a string takes any text");
        }
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

/// Fails the build unless `text` has exactly the placeholders `names`. With `counted`, it may
/// also have `{n}`.
#[doc(hidden)]
pub const fn check(text: &str, names: &[&str], counted: bool) {
    assert!(!text.is_empty(), "there is nothing to translate in an empty message");
    let bytes = text.as_bytes();
    let mut at = 0;
    loop {
        match next(bytes, at) {
            Next::End => break,
            Next::Stray => panic!("a brace that isn't part of a {{name}}: write it into the message through a placeholder"),
            Next::Placeholder { start, end } => {
                let known = counted && same(bytes, start + 1, end - 1, b"n") || {
                    let mut known = false;
                    let mut i = 0;
                    while i < names.len() {
                        known |= same(bytes, start + 1, end - 1, names[i].as_bytes());
                        i += 1;
                    }
                    known
                };
                assert!(known, "a placeholder without a value: add `name = value`");
                at = end;
            }
        }
    }
    let mut i = 0;
    while i < names.len() {
        assert!(!(counted && same(names[i].as_bytes(), 0, names[i].len(), b"n")), "`n` is the count: name the other value differently");
        assert!(has(bytes, names[i].as_bytes()), "a value without a placeholder: every message must have a {{name}} for it");
        i += 1;
    }
}

/// Whether `text` has the placeholder `name`.
const fn has(text: &[u8], name: &[u8]) -> bool {
    let mut at = 0;
    while let Next::Placeholder { start, end } = next(text, at) {
        if same(text, start + 1, end - 1, name) {
            return true;
        }
        at = end;
    }
    false
}

/// Whether `text[start..end]` is `name`.
const fn same(text: &[u8], start: usize, end: usize, name: &[u8]) -> bool {
    if end - start != name.len() {
        return false;
    }
    let mut i = 0;
    while i < name.len() {
        if text[start + i] != name[i] {
            return false;
        }
        i += 1;
    }
    true
}
