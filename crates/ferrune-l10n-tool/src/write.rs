//! Entries as PO source.

use std::fmt::Write;

use ferrune_l10n::po::Entry;

pub(crate) fn write(entries: &[Entry]) -> String {
    let mut out = String::new();
    for entry in entries {
        if !out.is_empty() {
            out.push('\n');
        }
        for comment in &entry.comments {
            line(&mut out, format!("# {comment}").trim_end());
        }
        for file in &entry.references {
            line(&mut out, &format!("#: {file}"));
        }
        if !entry.flags.is_empty() {
            line(&mut out, &format!("#, {}", entry.flags.join(", ")));
        }
        for previous in &entry.previous {
            line(&mut out, &format!("#| {previous}"));
        }
        for source in source(entry) {
            line(&mut out, &source);
        }
        for (form, text) in entry.text.iter().enumerate() {
            let keyword = if entry.plural.is_some() { format!("msgstr[{form}]") } else { "msgstr".into() };
            field(&keyword, text).iter().for_each(|text| line(&mut out, text));
        }
    }
    out
}

/// The lines that say which message `entry` is.
pub(crate) fn source(entry: &Entry) -> Vec<String> {
    let context = entry.context.iter().flat_map(|context| field("msgctxt", context));
    let id = field("msgid", &entry.id);
    context.chain(id).chain(entry.plural.iter().flat_map(|plural| field("msgid_plural", plural))).collect()
}

/// `text` after its keyword; text of several lines starts below it, a string for each.
fn field(keyword: &str, text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    match lines[..] {
        [] => vec![format!("{keyword} \"\"")],
        [only] if !only.ends_with('\n') => vec![format!("{keyword} {}", quote(only))],
        _ => std::iter::once(format!("{keyword} \"\"")).chain(lines.into_iter().map(quote)).collect(),
    }
}

fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => write!(out, "\\{c}").expect("a string takes any text"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn line(out: &mut String, text: &str) {
    out.push_str(text);
    out.push('\n');
}
