//! Ferrune's languages. The English text in the source code is the key its translation is looked
//! up by, as in gettext, so a string without a translation shows in English.
//!
//! ```
//! use ferrune_l10n::{Msg, msg, tr, trn};
//!
//! let (who, topic, count) = ("Bob", "{plans}", 3_usize);
//!
//! // Fixed text is a `&'static str`; the lookup allocates nothing.
//! assert_eq!(tr!("Leave room"), "Leave room");
//! // With values it is a `String`. `who` is short for `who = who`.
//! assert_eq!(tr!("{who} changed the topic to {topic}", who, topic), "Bob changed the topic to {plans}");
//! // A count picks the plural form, and is `{n}` in both.
//! assert_eq!(trn!("{n} member", "{n} members", count), "3 members");
//! assert_eq!(trn!("{who} sent {n} file", "{who} sent {n} files", 1, who), "Bob sent 1 file");
//! // `ctx:` sets apart words that are the same in English only; translators see it.
//! assert_eq!(tr!(ctx: "button", "Open"), "Open");
//! assert_eq!(tr!(ctx: "who can join", "Open"), "Open");
//! // `msg!` marks a string to translate later, for a const or for keeping in state.
//! const THEMES: [Msg; 2] = [msg!("Light"), msg!("Dark")];
//! assert_eq!(THEMES[1].tr(), "Dark");
//! ```
//!
//! The build fails if a message's placeholders and values don't match.
//!
//! # Converting strings
//!
//! **Translate** what the person reads: labels, placeholders, tooltips, accessibility labels and
//! descriptions, dialogs, toasts, menus, notifications, and errors shown on screen.
//!
//! **Leave alone** everything else: log lines (`tracing`), element keys, roles and scene names,
//! preference names, protocol strings (event types, Matrix error codes, room versions), what is
//! sent to a server or to other people, identifiers, URLs, the name Ferrune, anything a person or
//! a server wrote, and the text in scenes and tests.
//!
//! **Sentences are whole.** Word order differs, so never join translated pieces or put a
//! translated word into a sentence. `format!("{} {}", who, if left { "left" } else { "joined" })`
//! becomes two messages, `tr!("{who} left", who)` and `tr!("{who} joined", who)`. A sentence drawn
//! in several styles is one message as well: fill it in, then find the styled part in the result.
//! Appended details ("name (region)", "sender: message") are messages with two placeholders.
//!
//! **Counts** go through [`trn!`], also where English happens to have one form, and never through
//! `if n == 1`. A sentence that contains a count is one `trn!`: "Based on 3 votes", not "Based on"
//! and "3 votes". "No votes" for zero is a message of its own.
//!
//! **Text kept for later** must not be translated yet, or it stays in the old language when the
//! person picks another. A `const` or an error in the UI state holds a [`Msg`] (or an enum), and
//! the view calls [`Msg::tr`]. `tr!` itself only takes literals. Toasts, notifications and errors from
//! the engine may be translated when they are made, as they are gone soon.
//!
//! **`ferrune-core`** uses the same macros. View models it builds from a timeline, a thread list
//! or the room list are built again when the language changes (see `language.rs` there), so
//! `tr!` is right for the text in them. Text it writes anywhere else has to be sent again on
//! `Command::LanguageChanged`, or be made by the UI.
//!
//! **Dates and times** come from [`date`], or from `ui/time.rs` in the app, which knows the clock
//! preference.
//!
//! **Context** is for short, ambiguous words ("Open", "Unknown", "Mute"); say where it is in a word
//! or two. Reuse the exact English of an existing message when it means the same.
//!
//! # Translations
//!
//! They are PO files in `po/`, embedded in the app. After changing strings run
//!
//! ```sh
//! cargo run -p ferrune-l10n-tool -- update   # writes po/ferrune.pot and brings po/*.po up to date
//! cargo run -p ferrune-l10n-tool -- check    # also part of `cargo test --workspace`
//! ```
//!
//! Never add messages to the files by hand; fill in `msgstr`. An entry marked `fuzzy` was
//! translated from an earlier English text, and shows in English until someone corrects it and
//! removes the mark. A translation keeps every `{placeholder}`, in any order; a plural form that
//! only ever means one number may leave out `{n}`. After a merge conflict in `po/` take either
//! side and run `update`. So that this loses no work, translate after the conversions are merged,
//! with one person to a language.
//!
//! Look at a screen in another language with `FERRUNE_LANG=de`, which only headless snapshots
//! read. Everything else that has not been told the person's language is in English, tests
//! included; a test that changes it calls `isolate` first (feature `testing`).

mod catalog;
pub mod date;
mod language;
mod placeholder;
pub mod po;

#[cfg(feature = "testing")]
use std::cell::Cell;
use std::sync::atomic::{AtomicU8, Ordering};

pub use language::Language;
pub use placeholder::placeholders;
#[doc(hidden)]
pub use placeholder::{check, fill};

/// The active language's place in [`Language::ALL`].
static ACTIVE: AtomicU8 = AtomicU8::new(Language::English as u8);

/// The language messages are looked up in.
pub fn language() -> Language {
    #[cfg(feature = "testing")]
    if let Some(language) = ISOLATED.get() {
        return language;
    }
    Language::ALL[usize::from(ACTIVE.load(Ordering::Relaxed))]
}

/// Looks messages up in `language` from now on, in the whole process.
pub fn set_language(language: Language) {
    // Reads the PO file here rather than in the middle of a frame.
    catalog::of(language);
    #[cfg(feature = "testing")]
    if ISOLATED.get().is_some() {
        return ISOLATED.set(Some(language));
    }
    ACTIVE.store(language as u8, Ordering::Relaxed);
}

#[cfg(feature = "testing")]
thread_local! {
    static ISOLATED: Cell<Option<Language>> = const { Cell::new(None) };
}

/// Keeps the language [`set_language`] sets on this thread to itself, and out of the tests running
/// beside it, until the guard drops. It is English at first.
#[cfg(feature = "testing")]
#[must_use = "the thread shares the process's language again once this drops"]
pub fn isolate() -> Isolated {
    ISOLATED.set(Some(Language::English));
    Isolated(std::marker::PhantomData)
}

/// See [`isolate`].
#[cfg(feature = "testing")]
pub struct Isolated(std::marker::PhantomData<*const ()>);

#[cfg(feature = "testing")]
impl Drop for Isolated {
    fn drop(&mut self) {
        ISOLATED.set(None);
    }
}

/// A message to translate when it is shown, made with [`msg!`]. It doesn't convert to a string by
/// itself, so its English can't end up on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Msg {
    context: Option<&'static str>,
    text: &'static str,
}

impl Msg {
    #[doc(hidden)]
    pub const fn new(context: Option<&'static str>, text: &'static str) -> Self {
        Self { context, text }
    }

    /// The message in the active language.
    pub fn tr(self) -> &'static str {
        text(self.context, self.text)
    }

    /// The message in English, for log lines only: what a person sees comes from [`Msg::tr`].
    pub fn english(self) -> &'static str {
        self.text
    }
}

/// A count [`trn!`] takes.
pub trait Count {
    #[doc(hidden)]
    fn count(self) -> u64;
}

macro_rules! counts {
    ($($int:ty)*) => {
        $(impl Count for $int {
            fn count(self) -> u64 {
                self as u64
            }
        })*
    };
}

counts!(u8 u16 u32 u64 usize);

/// The type of a plain number like `1`.
impl Count for i32 {
    fn count(self) -> u64 {
        self.unsigned_abs().into()
    }
}

#[doc(hidden)]
pub fn text(context: Option<&'static str>, text: &'static str) -> &'static str {
    catalog::of(language()).and_then(|catalog| catalog.text(context, text)).unwrap_or(text)
}

#[doc(hidden)]
pub fn plural(context: Option<&'static str>, one: &'static str, other: &'static str, n: u64) -> &'static str {
    let language = language();
    let english = if n == 1 { one } else { other };
    catalog::of(language).and_then(|catalog| catalog.plural(context, one, language.plural_form(n))).unwrap_or(english)
}

/// The message in the active language: `tr!("Leave room")` is a `&'static str`, and
/// `tr!("{who} left", who = name)` a `String`. `tr!(ctx: "button", "Open")` adds a context.
/// See the [crate] documentation.
#[macro_export]
macro_rules! tr {
    ($(ctx: $context:literal,)? $text:literal $(,)?) => {{
        const { $crate::check($text, &[], false) };
        $crate::text($crate::__context!($($context)?), $text)
    }};
    ($(ctx: $context:literal,)? $text:literal, $($name:ident $(= $value:expr)?),+ $(,)?) => {{
        const { $crate::check($text, &[$(stringify!($name)),+], false) };
        $crate::fill(
            $crate::text($crate::__context!($($context)?), $text),
            &[$((stringify!($name), &$crate::__value!($name $(= $value)?))),+],
        )
    }};
}

/// The message for a count, as a `String`: `trn!("{n} member", "{n} members", count)`. More
/// placeholders and a context work as in [`tr!`], and both texts need all of them.
/// See the [crate] documentation.
#[macro_export]
macro_rules! trn {
    ($(ctx: $context:literal,)? $one:literal, $other:literal, $count:expr $(, $name:ident $(= $value:expr)?)* $(,)?) => {{
        const {
            $crate::check($one, &[$(stringify!($name)),*], true);
            $crate::check($other, &[$(stringify!($name)),*], true);
        };
        let count = $crate::Count::count($count);
        $crate::fill(
            $crate::plural($crate::__context!($($context)?), $one, $other, count),
            &[("n", &count) $(, (stringify!($name), &$crate::__value!($name $(= $value)?)))*],
        )
    }};
}

/// A [`Msg`]: marks text for translation without translating it yet, as in
/// `const NAME: Msg = msg!("Dark")`. Takes a context as [`tr!`] does, but no placeholders.
#[macro_export]
macro_rules! msg {
    ($(ctx: $context:literal,)? $text:literal $(,)?) => {
        const {
            $crate::check($text, &[], false);
            $crate::Msg::new($crate::__context!($($context)?), $text)
        }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __context {
    () => {
        None
    };
    ($context:literal) => {
        Some($context)
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __value {
    ($name:ident) => {
        $name
    };
    ($name:ident = $value:expr) => {
        $value
    };
}
