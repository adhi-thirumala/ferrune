//! Lookups through the real translations, each test in a language of its own.

use ferrune_l10n::{Language, Msg, date, isolate, language, msg, set_language, tr, trn};
use jiff::civil::date as day;

/// `{n} votes` for each of `counts` in `language`.
fn votes(language: Language, counts: &[u32]) -> Vec<String> {
    let _language = isolate();
    set_language(language);
    counts.iter().map(|&n| trn!("{n} vote", "{n} votes", n)).collect()
}

#[test]
fn counts_pick_the_plural_form_of_the_language() {
    assert_eq!(votes(Language::English, &[0, 1, 2]), ["0 votes", "1 vote", "2 votes"]);
    assert_eq!(votes(Language::French, &[0, 1, 2]), ["0 vote", "1 vote", "2 votes"]);
    assert_eq!(votes(Language::Japanese, &[0, 1, 2]), ["0票", "1票", "2票"]);
    assert_eq!(
        votes(Language::Polish, &[0, 1, 2, 4, 5, 11, 12, 14, 21, 22, 25, 101, 112, 122]),
        [
            "0 głosów", "1 głos", "2 głosy", "4 głosy", "5 głosów", "11 głosów", "12 głosów", "14 głosów", "21 głosów",
            "22 głosy", "25 głosów", "101 głosów", "112 głosów", "122 głosy",
        ],
    );
}

#[test]
fn values_come_through_as_they_are() {
    let _language = isolate();
    for (language, expected) in [
        (Language::English, "{topic} changed the topic to \"{actor} {{}} {\""),
        (Language::German, "{topic} hat das Thema in „{actor} {{}} {“ geändert"),
    ] {
        set_language(language);
        assert_eq!(tr!("{actor} changed the topic to \"{topic}\"", actor = "{topic}", topic = "{actor} {{}} {"), expected);
    }
}

#[test]
fn a_message_without_a_translation_is_english() {
    let _language = isolate();
    set_language(Language::Polish);
    let who = "Bob";
    assert_eq!(tr!("Nobody translated this"), "Nobody translated this");
    assert_eq!(tr!("{who} did not translate this", who), "Bob did not translate this");
    // Polish would take another form for 22, but English decides between its own two.
    assert_eq!(trn!("{n} unknown thing", "{n} unknown things", 22), "22 unknown things");
    assert_eq!(trn!("{n} unknown thing", "{n} unknown things", 1), "1 unknown thing");
    // The context is part of what is looked up.
    assert_eq!(tr!("Cancel"), "Anuluj");
    assert_eq!(tr!(ctx: "nowhere", "Cancel"), "Cancel");
}

#[test]
fn a_kept_message_follows_the_language() {
    const SAVE: Msg = msg!("Save changes");
    let _language = isolate();
    assert_eq!(SAVE.tr(), "Save changes");
    set_language(Language::Spanish);
    assert_eq!(SAVE.tr(), "Guardar cambios");
    set_language(Language::English);
    assert_eq!(SAVE.tr(), "Save changes");
}

#[test]
fn dates_are_written_as_the_language_does() {
    let _language = isolate();
    let wednesday = day(2025, 3, 5);
    let afternoon = jiff::civil::time(14, 5, 0, 0);
    let all = |language| {
        set_language(language);
        [
            date::weekday_with_year(wednesday),
            date::weekday(wednesday),
            date::short_with_year(wednesday),
            date::short_weekday(wednesday).to_owned(),
            date::month(wednesday),
            date::time(afternoon, false),
            date::time(afternoon, true),
        ]
    };
    assert_eq!(all(Language::English), ["Wednesday, 5 March 2025", "Wednesday, 5 March", "5 Mar 2025", "Wed", "March 2025", "2:05 PM", "14:05"]);
    assert_eq!(all(Language::German), ["Mittwoch, 5. März 2025", "Mittwoch, 5. März", "5. März 2025", "Mi", "März 2025", "2:05 PM", "14:05"]);
    // A month next to a day is in the genitive.
    assert_eq!(all(Language::Polish), ["Środa, 5 marca 2025", "Środa, 5 marca", "5 mar 2025", "śr.", "Marzec 2025", "2:05 PM", "14:05"]);
    assert_eq!(all(Language::Japanese), ["2025年3月5日水曜日", "3月5日水曜日", "2025年3月5日", "水", "2025年3月", "午後2:05", "14:05"]);
}

#[test]
fn midnight_and_noon_are_twelve() {
    let at = |hour| date::time(jiff::civil::time(hour, 0, 0, 0), false);
    assert_eq!([at(0), at(11), at(12), at(23)], ["12:00 AM", "11:00 AM", "12:00 PM", "11:00 PM"]);
}

#[test]
fn isolated_languages_stay_on_their_thread() {
    let isolated = isolate();
    set_language(Language::German);
    assert_eq!(std::thread::spawn(language).join().expect("no panic"), Language::English);
    drop(isolated);
    assert_eq!(language(), Language::English);
}

#[test]
fn the_first_language_there_is_wins() {
    let preferred = |tags: &[&str]| Language::preferred(tags);
    assert_eq!(preferred(&["nl-NL", "de-AT", "en-US"]), Language::German);
    assert_eq!(preferred(&["en-GB", "de-DE"]), Language::English);
    assert_eq!(preferred(&["PT"]), Language::BrazilianPortuguese);
    assert_eq!(preferred(&["ja_JP"]), Language::Japanese);
    // Not Japanese, Spanish or Polish, whatever the tags begin with.
    assert_eq!(preferred(&["jam", "est-EE", "x"]), Language::English);
    assert_eq!(preferred(&[]), Language::English);
}
