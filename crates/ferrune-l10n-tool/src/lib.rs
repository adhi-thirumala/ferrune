//! Extracts the messages of Ferrune's sources, keeps the PO files up to date with them, and
//! checks both. `ferrune-l10n` says how messages are written.

mod extract;
mod write;

use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
};

use ferrune_l10n::{
    Language,
    po::{self, Entry},
};

pub use extract::extract;
use write::write;

/// The folder of the PO files in the workspace.
pub const PO: &str = "crates/ferrune-l10n/po";
const TEMPLATE: &str = "ferrune.pot";

/// The least a removed message has to look like a new one for its translation to be kept as
/// fuzzy: the share of characters they have in common.
const ALIKE: f64 = 0.6;

/// How to fix a template or PO file that is behind the sources.
const UPDATE: &str = "run `cargo run -p ferrune-l10n-tool -- update`";

/// The languages with a PO file.
fn languages() -> impl Iterator<Item = Language> {
    Language::ALL.into_iter().filter(|language| *language != Language::English)
}

/// Where the translation into `language` is, below the workspace `root`.
pub fn po_file(root: &Path, language: Language) -> PathBuf {
    root.join(PO).join(format!("{}.po", language.tag()))
}

/// Writes the template and brings every PO file up to date with it: new messages are added,
/// translations are kept, and one whose English changed is marked fuzzy.
pub fn update(root: &Path) -> Result<(), String> {
    let messages = extract(root)?;
    let mut template = vec![header(None)];
    template.extend(messages.iter().cloned());
    // Read every file before writing any, so a broken one leaves them all as they were.
    let mut files = vec![(root.join(PO).join(TEMPLATE), template)];
    for language in languages() {
        let path = po_file(root, language);
        let old = match fs::read_to_string(&path) {
            Ok(source) => read(&path, &source)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        files.push((path, merge(old, &messages, language)));
    }
    for (path, entries) in files {
        fs::write(&path, write(&entries)).map_err(|err| format!("{}: {err}", path.display()))?;
    }
    Ok(())
}

/// What is wrong with the template and the translations below the workspace `root`.
pub fn check(root: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let path = root.join(PO).join(TEMPLATE);
    match (extract(root), open(&path)) {
        (Ok(messages), Ok(template)) => {
            let known: HashSet<_> = template.iter().map(|entry| (entry.key(), &entry.plural)).collect();
            for message in messages.iter().filter(|message| !known.contains(&(message.key(), &message.plural))) {
                let files = message.references.join(", ");
                problems.push(format!("{files}: {:?} isn't in the template; {UPDATE}", message.id));
            }
        }
        (messages, template) => problems.extend([messages.err(), template.err()].into_iter().flatten()),
    }
    for language in languages() {
        let path = po_file(root, language);
        match open(&path) {
            Ok(entries) => {
                let rule = format!("Plural-Forms: {}", language.plural_rule());
                if !entries.iter().any(|entry| entry.is_header() && entry.text.concat().lines().any(|line| line == rule)) {
                    problems.push(format!("{}: the header needs the line {rule:?}", path.display()));
                }
                let messages = entries.iter().filter(|entry| !entry.is_header());
                problems.extend(messages.filter_map(|entry| {
                    // A fuzzy translation isn't shown, and may not fit the English yet.
                    let flaw = if entry.is_fuzzy() { None } else { entry.flaw(language) }?;
                    Some(format!("{}: {:?}: {flaw}", path.display(), entry.id))
                }));
            }
            Err(err) => problems.push(err),
        }
    }
    problems
}

/// How many messages of each language are translated, and how many there are.
pub fn progress(root: &Path) -> Result<Vec<(Language, usize, usize)>, String> {
    languages()
        .map(|language| {
            let entries = open(&po_file(root, language))?;
            let done = entries.iter().filter(|entry| !entry.is_header() && !entry.is_fuzzy() && entry.is_translated()).count();
            Ok((language, done, entries.iter().filter(|entry| !entry.is_header()).count()))
        })
        .collect()
}

fn open(path: &Path) -> Result<Vec<Entry>, String> {
    let source = fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.display()))?;
    read(path, &source)
}

fn read(path: &Path, source: &str) -> Result<Vec<Entry>, String> {
    po::parse(source).map_err(|err| format!("{}:{}: {}", path.display(), err.line, err.reason))
}

/// `messages` with the translations from `old`.
fn merge(old: Vec<Entry>, messages: &[Entry], language: Language) -> Vec<Entry> {
    let (headers, old): (Vec<_>, Vec<_>) = old.into_iter().partition(Entry::is_header);
    let current: HashSet<_> = messages.iter().map(Entry::key).collect();
    let (kept, removed): (Vec<_>, Vec<_>) = old.into_iter().partition(|entry| current.contains(&entry.key()));
    let mut kept: HashMap<_, _> = kept.iter().map(|entry| (entry.key(), entry)).collect();

    let header = headers.into_iter().next().unwrap_or_else(|| header(Some(language)));
    let merged = messages.iter().map(|message| {
        let new = Entry { text: vec![String::new(); forms(message, language)], ..message.clone() };
        let Some(old) = kept.remove(&message.key()) else {
            return changed(&removed, message).map_or(new, |old| outdated(old, message));
        };
        if old.plural != message.plural {
            // The count's other form was reworded, or the message has only now got one.
            return if old.is_translated() && old.text.len() == forms(message, language) { outdated(old, message) } else { new };
        }
        Entry { references: message.references.clone(), ..old.clone() }
    });
    std::iter::once(header).chain(merged).collect()
}

fn forms(message: &Entry, language: Language) -> usize {
    if message.plural.is_some() { language.plural_forms() } else { 1 }
}

/// The translated entry of `removed` whose English was most likely changed into `message`.
fn changed<'a>(removed: &'a [Entry], message: &Entry) -> Option<&'a Entry> {
    removed
        .iter()
        .filter(|old| old.is_translated() && old.plural.is_some() == message.plural.is_some())
        .map(|old| (old, strsim::normalized_levenshtein(&old.id, &message.id)))
        .filter(|(_, likeness)| *likeness >= ALIKE)
        .max_by(|(_, a), (_, b)| a.total_cmp(b))
        .map(|(old, _)| old)
}

/// `message` with the translation of `old`, marked as in need of correction.
fn outdated(old: &Entry, message: &Entry) -> Entry {
    let mut flags = old.flags.clone();
    let mut previous = old.previous.clone();
    if !old.is_fuzzy() {
        flags.insert(0, "fuzzy".into());
        previous = write::source(old);
    }
    Entry { comments: old.comments.clone(), flags, previous, text: old.text.clone(), ..message.clone() }
}

/// The entry with a file's own facts; the template has no language.
fn header(language: Option<Language>) -> Entry {
    let mut text = String::from("Project-Id-Version: Ferrune\n");
    if let Some(language) = language {
        text += &format!("Language: {}\n", language.tag().replace('-', "_"));
    }
    text += "MIME-Version: 1.0\nContent-Type: text/plain; charset=UTF-8\nContent-Transfer-Encoding: 8bit\n";
    if let Some(language) = language {
        text += &format!("Plural-Forms: {}\n", language.plural_rule());
    }
    Entry { text: vec![text], ..Entry::default() }
}
