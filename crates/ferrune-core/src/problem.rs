//! What went wrong: in the person's language to show, and in English for the log.

use std::fmt::Display;

use ferrune_l10n::{Msg, tr};

/// Why something failed. Any error becomes one with `?` or `into()`, in its own words, and
/// [`problem!`] makes one in ours. It doesn't display by itself, so neither text can end up in
/// the other's place.
#[derive(Clone, Debug)]
pub(crate) struct Problem {
    pub shown: String,
    pub log: String,
}

impl Problem {
    pub fn new(shown: impl Into<String>, log: impl Into<String>) -> Self {
        Self { shown: shown.into(), log: log.into() }
    }

    /// The words of a server, a library or the app, shown as they are.
    pub fn verbatim(words: impl Into<String>) -> Self {
        let words = words.into();
        Self { log: words.clone(), shown: words }
    }

    /// What failed (`context`) with why.
    pub fn during(context: Msg, reason: Self) -> Self {
        Self {
            shown: tr!("{problem}: {reason}", problem = context.tr(), reason = reason.shown),
            log: format!("{}: {}", context.english(), reason.log),
        }
    }
}

impl<E: std::error::Error> From<E> for Problem {
    fn from(err: E) -> Self {
        Self::verbatim(err.to_string())
    }
}

/// A placeholder's value in [`problem!`]: the same in both texts, unless it is a problem itself.
pub(crate) trait Value {
    fn shown(&self) -> impl Display;
    fn log(&self) -> impl Display;
}

impl<T: Display + ?Sized> Value for T {
    fn shown(&self) -> impl Display {
        self
    }

    fn log(&self) -> impl Display {
        self
    }
}

impl Value for Problem {
    fn shown(&self) -> impl Display {
        &self.shown
    }

    fn log(&self) -> impl Display {
        &self.log
    }
}

/// A [`Problem`] in our words, written as the `tr!` that shows it:
/// `problem!(tr!("{alias} is already in use", alias))`.
///
/// The definition doesn't name `tr!`, as the search for messages would take it for a call.
macro_rules! problem {
    ($translate:ident!($text:literal $(,)?)) => {
        $crate::problem::Problem::new(::ferrune_l10n::$translate!($text), $text)
    };
    ($translate:ident!($text:literal, $($name:ident $(= $value:expr)?),+ $(,)?)) => {{
        $(let $name = &$crate::problem::problem!(@value $name $(= $value)?);)+
        $crate::problem::Problem::new(
            ::ferrune_l10n::$translate!($text, $($name = $crate::problem::Value::shown($name)),+),
            format!($text, $($name = $crate::problem::Value::log($name)),+),
        )
    }};
    (@value $name:ident) => {
        $name
    };
    (@value $name:ident = $value:expr) => {
        $value
    };
}
pub(crate) use problem;

#[cfg(test)]
mod tests {
    use ferrune_l10n::{Language, isolate, msg, set_language};

    use super::*;

    #[test]
    fn the_log_stays_english_whatever_is_shown() {
        let _language = isolate();
        set_language(Language::German);
        // Translated already, so this doesn't depend on the state of the other messages.
        let who = "{Bob}";
        let inner = problem!(tr!("{who} left the room", who));
        assert_eq!((&*inner.shown, &*inner.log), ("{Bob} hat den Raum verlassen", "{Bob} left the room"));

        let nested = problem!(tr!("{actor} removed {who}", actor = "Ann", who = inner));
        assert!(nested.shown.contains("{Bob} hat den Raum verlassen"), "{nested:?}");
        assert_eq!(nested.log, "Ann removed {Bob} left the room");

        let whole = Problem::during(msg!("Messages in this room are end-to-end encrypted"), nested);
        assert_eq!(whole.log, "Messages in this room are end-to-end encrypted: Ann removed {Bob} left the room");
        assert!(!whole.shown.contains("Messages in this room"), "{whole:?}");
    }
}
