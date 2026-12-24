//! The embedded translations, read when their language is first used.

use std::{collections::HashMap, sync::OnceLock};

use crate::{Language, po};

type Key = (Option<&'static str>, &'static str);

#[derive(Default)]
pub(crate) struct Catalog {
    texts: HashMap<Key, &'static str>,
    plurals: HashMap<Key, Box<[&'static str]>>,
}

impl Catalog {
    pub fn text(&self, context: Option<&'static str>, text: &'static str) -> Option<&'static str> {
        self.texts.get(&(context, text)).copied()
    }

    pub fn plural(&self, context: Option<&'static str>, one: &'static str, form: usize) -> Option<&'static str> {
        self.plurals.get(&(context, one))?.get(form).copied()
    }

    /// What of `source` can be shown: not what is untranslated, out of date or flawed.
    fn read(source: &str, language: Language) -> Self {
        let mut catalog = Self::default();
        let entries = po::parse(source).unwrap_or_else(|err| {
            tracing::error!("the {} translation is broken in line {}: {}", language.tag(), err.line, err.reason);
            Vec::new()
        });
        for entry in entries {
            if entry.is_header() || entry.is_fuzzy() || !entry.is_translated() || entry.flaw(language).is_some() {
                continue;
            }
            // Catalogs stay for as long as the process runs. Leaking their text lets a lookup
            // hand it out as the `&'static str` the English is.
            let key = (entry.context.map(|context| &*context.leak()), &*entry.id.leak());
            let mut texts = entry.text.into_iter().map(|text| &*text.leak());
            if entry.plural.is_some() {
                catalog.plurals.insert(key, texts.collect());
            } else if let Some(text) = texts.next() {
                catalog.texts.insert(key, text);
            }
        }
        catalog
    }
}

/// The translations into `language`; `None` for English, which needs none.
pub(crate) fn of(language: Language) -> Option<&'static Catalog> {
    static CATALOGS: [OnceLock<Catalog>; Language::ALL.len()] = [const { OnceLock::new() }; Language::ALL.len()];
    let source = language.po()?;
    Some(CATALOGS[language as usize].get_or_init(|| Catalog::read(source, language)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flawed_and_outdated_translations_are_left_out() {
        let catalog = Catalog::read(
            r#"
            msgid "{who} left"
            msgstr "{who} ist weg"

            msgid "{who} joined"
            msgstr "{wer} ist da"

            #, fuzzy
            msgid "Leave"
            msgstr "Links"

            msgid "Open"
            msgstr ""

            msgid "{n} file"
            msgid_plural "{n} files"
            msgstr[0] "{n} Datei"
            "#,
            Language::German,
        );
        assert_eq!(catalog.text(None, "{who} left"), Some("{who} ist weg"));
        for text in ["{who} joined", "Leave", "Open"] {
            assert_eq!(catalog.text(None, text), None, "{text}");
        }
        assert_eq!(catalog.plural(None, "{n} file", 0), None, "German has two forms");
    }

    #[test]
    fn a_broken_file_leaves_english() {
        assert!(Catalog::read("msgid \"Open\"", Language::German).texts.is_empty());
    }
}
