//! What the user typed as an index query, and where its words are in a message.

use std::ops::Range;

use super::Highlighted;

/// The index drops longer words, counted in bytes.
const MAX_WORD: usize = 40;
/// Sorts after every letter that may follow a typed prefix, and is itself a letter, so the
/// index's tokenizer keeps it.
const LAST_LETTER: char = '\u{2FA1D}';
/// Most characters of a message a result shows.
const EXCERPT: usize = 280;
/// A match further into the message than this moves the excerpt's start...
const LEAD_MAX: usize = 100;
/// ...to about this many characters before it.
const LEAD: usize = 40;

struct Word {
    /// Lowercase.
    text: String,
    /// Still being typed, so it matches words that start with it.
    prefix: bool,
}

/// The words of a search. Every one must be in a message for the index to find it, in any
/// order unless quoted; the last may be incomplete.
pub(super) struct Words {
    words: Vec<Word>,
    query: String,
}

/// Runs of letters and digits, as the index's tokenizer splits text.
fn tokens(text: &str) -> impl Iterator<Item = Range<usize>> {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        let start = chars.find(|(_, c)| c.is_alphanumeric())?.0;
        let mut end = text.len();
        while let Some((at, c)) = chars.peek() {
            if !c.is_alphanumeric() {
                end = *at;
                break;
            }
            chars.next();
        }
        Some(start..end)
    })
}

fn lowercase(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

impl Words {
    pub fn parse(typed: &str) -> Self {
        let mut words = Vec::new();
        let mut query = String::new();
        for (i, part) in typed.split('"').enumerate() {
            let quoted = i % 2 == 1;
            let found: Vec<&str> = tokens(part).map(|range| &part[range]).filter(|word| word.len() < MAX_WORD).collect();
            if quoted && !found.is_empty() {
                query.push_str(&format!("+\"{}\" ", found.join(" ")));
            }
            for word in found {
                // Points into `typed`, so it is the last word when nothing follows it.
                let prefix = !quoted && word.as_bytes().as_ptr_range().end == typed.as_bytes().as_ptr_range().end;
                if prefix {
                    query.push_str(&format!("+body:[{word} TO {word}{LAST_LETTER}] "));
                } else if !quoted {
                    query.push_str(&format!("+\"{word}\" "));
                }
                words.push(Word { text: lowercase(word), prefix });
            }
        }
        Self { words, query }
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// The search in the index's query language.
    pub fn index_query(&self) -> &str {
        &self.query
    }

    /// Adds words a server matched, which stemming may have made differ from what was typed.
    pub fn also(&mut self, matched: &[String]) {
        for word in matched {
            let text = lowercase(word);
            if !self.words.iter().any(|known| known.text == text) {
                self.words.push(Word { text, prefix: false });
            }
        }
    }

    fn find(&self, text: &str) -> Vec<Range<usize>> {
        tokens(text)
            .filter_map(|range| {
                let token = &text[range.clone()];
                let lower = lowercase(token);
                if self.words.iter().any(|word| word.text == lower) {
                    return Some(range);
                }
                let typed = self.words.iter().find(|word| word.prefix && lower.starts_with(&word.text))?;
                let len = token.char_indices().nth(typed.text.chars().count()).map_or(token.len(), |(at, _)| at);
                Some(range.start..range.start + len)
            })
            .collect()
    }

    /// The part of `text` around its first match, on one line, with every match marked.
    pub fn excerpt(&self, text: &str) -> Highlighted {
        let mut line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(first) = self.find(&line).first() {
            let before = &line[..first.start];
            let lead = before.chars().count();
            if lead > LEAD_MAX {
                let cut = before.char_indices().nth(lead - LEAD).map_or(0, |(at, _)| at);
                let start = before[cut..].find(' ').map_or(cut, |space| cut + space + 1);
                line.replace_range(..start, "…");
            }
        }
        if let Some((end, _)) = line.char_indices().nth(EXCERPT) {
            line.truncate(end);
            line.truncate(line.trim_end().len());
            line.push('…');
        }
        let matches = self.find(&line).into_iter().map(|range| range.start as u32..range.end as u32).collect();
        Highlighted { text: line.into(), matches }
    }
}

#[cfg(test)]
mod tests {
    use super::Words;

    fn marked(typed: &str, text: &str) -> Vec<String> {
        let shown = Words::parse(typed).excerpt(text);
        shown.matches.iter().map(|range| shown.text[range.start as usize..range.end as usize].to_owned()).collect()
    }

    #[test]
    fn marks_whole_words_and_the_start_of_the_one_being_typed() {
        assert_eq!(marked("release pla", "Release plans: plan the RELEASE, not a prerelease"), ["Release", "pla", "pla", "RELEASE"]);
        // A finished word matches only itself.
        assert_eq!(marked("plan ", "plans, plan"), ["plan"]);
        assert_eq!(marked("\"plan\"", "plans, plan"), ["plan"]);
        assert_eq!(marked("éCO", "Mon école"), ["éco"]);
    }

    #[test]
    fn punctuation_never_reaches_the_query_language() {
        for typed in ["body:x OR -y", "a) AND (b", "C:\\dir\\*", "[x TO", "\"open quote"] {
            let query = Words::parse(typed).index_query().to_owned();
            let bare: String = query.replace("+body:[", "").replace(" TO ", " ").replace("+\"", "");
            assert!(bare.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '"' | ']')), "{typed} became {query}");
        }
        assert!(Words::parse("?! \"\" …").is_empty());
    }

    #[test]
    fn excerpt_shows_a_match_deep_in_a_long_message() {
        let text = format!("{} needle {}", "hay ".repeat(200), "straw ".repeat(200));
        let shown = Words::parse("needle").excerpt(&text);
        let at = shown.matches[0].start as usize;
        assert!(at < 60, "the match is near the start, not at {at}");
        assert!(shown.text.starts_with("…hay") && shown.text.ends_with('…'));
        assert!(shown.text.chars().count() < 300);

        assert_eq!(&*Words::parse("two").excerpt("one\n\n two  three").text, "one two three");
    }

    #[test]
    fn server_matches_are_marked_too() {
        let mut words = Words::parse("running ");
        words.also(&["Runs".into(), "running".into()]);
        assert_eq!(words.excerpt("She runs, he was running").matches.len(), 2);
    }
}
