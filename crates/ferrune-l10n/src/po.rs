//! PO files, gettext's format for translations: what the app embeds, and what
//! `ferrune-l10n-tool` writes and checks.

use std::collections::HashSet;

use crate::{Language, placeholders};

/// One message of a PO file. The file's header is the one with an empty `id`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// The translator's comments, without the leading `#`.
    pub comments: Vec<String>,
    /// The source files that use the message.
    pub references: Vec<String>,
    /// Such as `fuzzy`: the English changed, and the translation has yet to follow.
    pub flags: Vec<String>,
    /// The English a fuzzy translation was made from, as PO source.
    pub previous: Vec<String>,
    pub context: Option<String>,
    pub id: String,
    pub plural: Option<String>,
    /// The translation: one text, or one for each plural form.
    pub text: Vec<String>,
}

impl Entry {
    /// What tells messages apart.
    pub fn key(&self) -> (Option<&str>, &str) {
        (self.context.as_deref(), &self.id)
    }

    pub fn is_header(&self) -> bool {
        self.id.is_empty() && self.context.is_none()
    }

    pub fn is_fuzzy(&self) -> bool {
        self.flags.iter().any(|flag| flag == "fuzzy")
    }

    /// Has a translation, though it may be a fuzzy one.
    pub fn is_translated(&self) -> bool {
        self.text.iter().any(|text| !text.is_empty())
    }

    /// Why the translation can't be used in `language`, if there is a reason. The app shows
    /// English instead of a flawed translation, and the check fails on it.
    pub fn flaw(&self, language: Language) -> Option<String> {
        if self.plural.is_some() && self.text.len() != language.plural_forms() {
            return Some(format!("{} plural forms where {} has {}", self.text.len(), language.name(), language.plural_forms()));
        }
        if !self.is_translated() {
            return None;
        }
        let english = self.plural.as_ref().unwrap_or(&self.id);
        let Some(expected) = placeholders(english) else {
            return Some("the English has a brace that isn't part of a {name}".into());
        };
        for (form, text) in self.text.iter().enumerate() {
            if text.is_empty() {
                return Some(format!("plural form {form} is empty"));
            }
            let Some(names) = placeholders(text) else {
                return Some(format!("a brace that isn't part of a {{name}} in {text:?}"));
            };
            let counted = self.plural.is_some();
            // A plural message always knows its count, and "one vote" needs no number.
            if let Some(name) = names.iter().find(|name| !expected.contains(name) && !(counted && **name == "n")) {
                return Some(format!("unknown placeholder {{{name}}} in {text:?}"));
            }
            let optional = |name: &str| counted && name == "n" && fits_one_number(language, form);
            if let Some(name) = expected.iter().find(|name| !names.contains(name) && !optional(name)) {
                return Some(format!("missing placeholder {{{name}}} in {text:?}"));
            }
        }
        None
    }
}

/// Whether `form` only ever goes with a single number. The rules repeat every hundred.
fn fits_one_number(language: Language, form: usize) -> bool {
    (0..200).filter(|n| language.plural_form(*n) == form).count() == 1
}

/// Why a PO file can't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invalid {
    pub line: usize,
    pub reason: String,
}

/// The field the lines being read belong to, in the order the fields come in.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Field {
    Comments,
    Context,
    Id,
    Plural,
    Text,
}

/// Reads a PO file. Obsolete entries (`#~`) are left out.
pub fn parse(source: &str) -> Result<Vec<Entry>, Invalid> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut entry = Entry::default();
    let mut field = Field::Comments;
    let mut end = 0;
    for (index, line) in source.lines().enumerate() {
        let line = line.trim();
        end = index + 1;
        let invalid = |reason: &str| Invalid { line: index + 1, reason: reason.into() };
        if line.is_empty() || line.starts_with("#~") {
            continue;
        }
        if line.starts_with('"') {
            let target = match field {
                Field::Comments => return Err(invalid("text that belongs to no field")),
                Field::Context => entry.context.as_mut(),
                Field::Id => Some(&mut entry.id),
                Field::Plural => entry.plural.as_mut(),
                Field::Text => entry.text.last_mut(),
            };
            target.expect("a field starts with its first text").push_str(&unquote(line).map_err(|err| invalid(&err))?);
            continue;
        }
        // Anything after a translation starts the next entry.
        let keyword = line.split([' ', '\t', '[', '"']).next().unwrap_or_default();
        if field == Field::Text && keyword != "msgstr" {
            entries.push(std::mem::take(&mut entry));
            field = Field::Comments;
        }
        if let Some(comment) = line.strip_prefix('#') {
            if field != Field::Comments {
                return Err(invalid("a comment in the middle of an entry"));
            }
            match comment.split_at_checked(1) {
                Some((":", files)) => entry.references.extend(files.split_whitespace().map(str::to_owned)),
                Some((",", flags)) => entry.flags.extend(flags.split(',').map(|flag| flag.trim().to_owned())),
                Some(("|", previous)) => entry.previous.push(previous.trim().to_owned()),
                // Extracted comments come from the template.
                Some((".", _)) => {}
                _ => entry.comments.push(comment.trim_start().to_owned()),
            }
            continue;
        }
        let rest = line[keyword.len()..].trim_start();
        let (next, rest) = match keyword {
            "msgctxt" => (Field::Context, rest),
            "msgid" => (Field::Id, rest),
            "msgid_plural" => (Field::Plural, rest),
            "msgstr" => match (rest.strip_prefix('['), &entry.plural) {
                (None, None) if entry.text.is_empty() => (Field::Text, rest),
                (Some(form), Some(_)) => {
                    let (form, rest) = form.split_once(']').ok_or_else(|| invalid("msgstr[ without its ]"))?;
                    if form.parse() != Ok(entry.text.len()) {
                        return Err(invalid("plural forms must be numbered from 0 up"));
                    }
                    (Field::Text, rest.trim_start())
                }
                (None, None) => return Err(invalid("a second msgstr")),
                (None, Some(_)) => return Err(invalid("a message with a plural needs msgstr[0] and so on")),
                (Some(_), None) => return Err(invalid("msgstr[] in a message without a plural")),
            },
            _ => return Err(invalid("not a PO keyword")),
        };
        let in_order = next > field || next == Field::Text && field == Field::Text;
        if !in_order || next > Field::Id && field < Field::Id {
            return Err(invalid("fields out of order"));
        }
        field = next;
        let value = unquote(rest).map_err(|err| invalid(&err))?;
        match field {
            Field::Comments => {}
            Field::Context => entry.context = Some(value),
            Field::Id => entry.id = value,
            Field::Plural => entry.plural = Some(value),
            Field::Text => entry.text.push(value),
        }
    }
    match field {
        Field::Text => entries.push(entry),
        // Comments after the last entry belong to nothing.
        Field::Comments => {}
        _ => return Err(Invalid { line: end, reason: "the last entry has no msgstr".into() }),
    }
    let mut seen = HashSet::new();
    if let Some(entry) = entries.iter().find(|entry| !seen.insert(entry.key())) {
        return Err(Invalid { line: end, reason: format!("{:?} is there twice", entry.id) });
    }
    Ok(entries)
}

/// The text of a quoted string.
fn unquote(quoted: &str) -> Result<String, String> {
    let inner = quoted.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).ok_or("expected a quoted string")?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Err("a quote inside a string needs a backslash".into()),
            '\\' => out.push(match chars.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                Some(c @ ('"' | '\\')) => c,
                Some(c) => return Err(format!("unknown escape \\{c}")),
                None => return Err("the closing quote is escaped".into()),
            }),
            c => out.push(c),
        }
    }
    Ok(out)
}
