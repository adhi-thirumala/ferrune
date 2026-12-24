//! The commands on small workspaces, and the check on Ferrune's own.

use std::{fs, path::Path};

use ferrune_l10n::{
    Language,
    po::{self, Entry},
};
use ferrune_l10n_tool::{PO, check, extract, po_file, update};
use tempfile::TempDir;

/// A workspace whose one source file is `source`, with PO files that are up to date.
fn workspace(source: &str) -> TempDir {
    let root = tempfile::tempdir().expect("a folder");
    write_source(root.path(), source);
    fs::create_dir_all(root.path().join(PO)).expect("a folder");
    update(root.path()).expect("the first update");
    root
}

fn write_source(root: &Path, source: &str) {
    let folder = root.join("crates/app/src");
    fs::create_dir_all(&folder).expect("a folder");
    fs::write(folder.join("main.rs"), source).expect("the source");
}

/// Replaces `from`, which must be there, in the file of `language`.
fn edit(root: &Path, language: Language, from: &str, to: &str) {
    let path = po_file(root, language);
    let source = fs::read_to_string(&path).expect("a PO file");
    assert!(source.contains(from), "{from:?} isn't in {source}");
    fs::write(path, source.replacen(from, to, 1)).expect("the PO file");
}

fn entries(root: &Path, language: Language) -> Vec<Entry> {
    po::parse(&fs::read_to_string(po_file(root, language)).expect("a PO file")).expect("a valid PO file")
}

fn entry(root: &Path, language: Language, id: &str) -> Entry {
    entries(root, language).into_iter().find(|entry| entry.id == id).expect("the message")
}

/// The only problem there is.
fn problem(root: &Path) -> String {
    let problems = check(root);
    assert_eq!(problems.len(), 1, "{problems:?}");
    problems.concat()
}

const SOURCE: &str = r#"
fn main() {
    tr!("{who} left", who);
    trn!("{n} vote", "{n} votes", 3);
}
"#;

#[test]
fn ferrunes_translations_are_in_order() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("the workspace");
    let problems = check(root);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn messages_are_found_wherever_they_stand() {
    let root = workspace(
        r##"
        //! Not this: tr!("module documentation")
        /// Nor this: tr!("documentation")
        const NAME: Msg = msg!(ctx: "theme", "Dark");
        fn main() {
            // tr!("comment")
            let text = "tr!(\"string\")";
            println!("{} {}", tr!("in format!"), vec![Some(tr!("deep inside"))].len());
            ferrune_l10n::tr!(
                "over
several \"lines\"",
            );
            let _ = tr!(r#"raw "text""#);
            tr!("{outer}", outer = tr!("nested"));
            trn!(ctx: "poll", "{n} vote", "{n} votes", count, who = tr!("Dark"));
            tr!("in format!");
            other_tr!("another macro");
        }
        "##,
    );
    let found = extract(root.path()).expect("valid sources");
    let found: Vec<_> = found.iter().map(|m| (m.context.as_deref(), m.id.as_str(), m.plural.as_deref())).collect();
    assert_eq!(
        found,
        [
            (Some("theme"), "Dark", None),
            (None, "in format!", None),
            (None, "deep inside", None),
            (None, "over\nseveral \"lines\"", None),
            (None, "raw \"text\"", None),
            (None, "{outer}", None),
            (None, "nested", None),
            (Some("poll"), "{n} vote", Some("{n} votes")),
            (None, "Dark", None),
        ],
    );
    assert_eq!(check(root.path()), [""; 0], "what is written reads back the same");
}

#[test]
fn a_message_has_one_plural() {
    let root = tempfile::tempdir().expect("a folder");
    write_source(root.path(), r#"fn main() { tr!("{n} vote", n); trn!("{n} vote", "{n} votes", 2); }"#);
    let err = extract(root.path()).expect_err("translators see one message");
    assert!(err.contains("main.rs:1") && err.contains("another plural"), "{err}");
}

#[test]
fn check_fails_on_a_message_missing_from_the_template() {
    let root = workspace(SOURCE);
    write_source(root.path(), &SOURCE.replace("{who} left", "{who} has left"));
    let problem = problem(root.path());
    assert!(problem.contains("{who} has left") && problem.contains("isn't in the template"), "{problem}");
}

#[test]
fn check_fails_on_broken_placeholders() {
    let left = "msgid \"{who} left\"\nmsgstr \"";
    for (text, expected) in [("Weg", "missing placeholder {who}"), ("{who} {wer}", "unknown placeholder {wer}"), ("{who} {", "a brace")] {
        let root = workspace(SOURCE);
        edit(root.path(), Language::German, left, &format!("{left}{text}"));
        let problem = problem(root.path());
        assert!(problem.contains("de.po") && problem.contains(expected), "{problem}");
    }
    // A form for one number only can do without it; one for more can't.
    let root = workspace(SOURCE);
    edit(root.path(), Language::Polish, "msgstr[0] \"\"\nmsgstr[1] \"\"\nmsgstr[2] \"\"", "msgstr[0] \"jeden\"\nmsgstr[1] \"{n} głosy\"\nmsgstr[2] \"{n} głosów\"");
    assert_eq!(check(root.path()), [""; 0]);
    edit(root.path(), Language::French, "msgstr[0] \"\"\nmsgstr[1] \"\"", "msgstr[0] \"un vote\"\nmsgstr[1] \"{n} votes\"");
    let problem = problem(root.path());
    assert!(problem.contains("fr.po") && problem.contains("missing placeholder {n}"), "{problem}");
}

#[test]
fn check_fails_on_the_wrong_number_of_plural_forms() {
    let root = workspace(SOURCE);
    edit(root.path(), Language::Polish, "msgstr[2] \"\"\n", "");
    let problem = problem(root.path());
    assert!(problem.contains("pl.po") && problem.contains("2 plural forms where Polski has 3"), "{problem}");

    let root = workspace(SOURCE);
    edit(root.path(), Language::Japanese, "msgstr[0] \"\"\n", "msgstr[0] \"{n}票\"\nmsgstr[1] \"{n}票\"\n");
    assert!(self::problem(root.path()).contains("2 plural forms where 日本語 has 1"));

    let root = workspace(SOURCE);
    edit(root.path(), Language::German, "nplurals=2", "nplurals=3");
    assert!(self::problem(root.path()).contains("the header needs the line"));
}

#[test]
fn check_fails_on_an_invalid_po_file() {
    for (from, to, expected) in [
        ("msgid \"{who} left\"", "msgid \"{who} left", "de.po:11: expected a quoted string"),
        ("msgid \"{who} left\"", "msgid \"{who} \\left\"", "unknown escape \\l"),
        ("msgid \"{who} left\"\n", "", "fields out of order"),
        ("msgid \"{who} left\"\nmsgstr \"\"\n", "msgid \"{who} left\"\nmsgstr \"\"\n\nmsgid \"{who} left\"\nmsgstr \"\"\n", "is there twice"),
        ("msgstr[1] \"\"\n", "msgstr[1] \"\"\n<<<<<<< HEAD\n", "not a PO keyword"),
        ("msgstr[1] \"\"\n", "msgstr[1] \"\"\n\nmsgid \"End\"\n", "the last entry has no msgstr"),
    ] {
        let root = workspace(SOURCE);
        edit(root.path(), Language::German, from, to);
        let problem = problem(root.path());
        assert!(problem.contains(expected), "{problem}");
    }
}

#[test]
fn update_keeps_translations_and_marks_changed_ones() {
    let root = workspace(SOURCE);
    let path = root.path();
    edit(path, Language::German, "#: crates/app/src/main.rs\nmsgid \"{who} left\"\nmsgstr \"\"", "# Informal\n#: crates/app/src/main.rs\nmsgid \"{who} left\"\nmsgstr \"{who} ist weg\"");
    edit(path, Language::German, "msgstr[0] \"\"\nmsgstr[1] \"\"", "msgstr[0] \"{n} Stimme\"\nmsgstr[1] \"{n} Stimmen\"");

    write_source(path, &SOURCE.replace("{who} left", "{who} left the room").replace("fn main() {", "fn main() { tr!(\"Vote\");"));
    update(path).expect("an update");
    assert_eq!(entry(path, Language::German, "{n} vote").text, ["{n} Stimme", "{n} Stimmen"]);
    assert_eq!(entry(path, Language::German, "Vote").text, [""]);
    let changed = entry(path, Language::German, "{who} left the room");
    assert!(changed.is_fuzzy());
    assert_eq!(changed.text, ["{who} ist weg"]);
    assert_eq!(changed.comments, ["Informal"]);
    assert_eq!(changed.previous, ["msgid \"{who} left\""]);
    assert!(entries(path, Language::German).iter().all(|entry| entry.id != "{who} left"));
    assert_eq!(check(path), [""; 0], "a fuzzy translation doesn't fail the check");

    let before = fs::read_to_string(po_file(path, Language::German)).expect("a PO file");
    update(path).expect("an update");
    assert_eq!(fs::read_to_string(po_file(path, Language::German)).expect("a PO file"), before, "nothing left to do");
}

#[test]
fn update_leaves_everything_alone_when_a_file_is_broken() {
    let root = workspace(SOURCE);
    edit(root.path(), Language::Polish, "msgid \"{who} left\"", "msgid {who} left");
    write_source(root.path(), r#"fn main() { tr!("New"); }"#);
    let err = update(root.path()).expect_err("the Polish file can't be read");
    assert!(err.contains("pl.po:"), "{err}");
    assert!(entries(root.path(), Language::German).iter().any(|entry| entry.id == "{who} left"));
}
