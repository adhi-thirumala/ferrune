//! The languages Ferrune speaks, and how each counts.

/// A language there are translations for. English is the text in the source code.
///
/// To add one: a variant here, its arms below, its place in [`Language::ALL`], and
/// `cargo run -p ferrune-l10n-tool -- update`, which creates its PO file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Language {
    English,
    German,
    Spanish,
    French,
    Japanese,
    Polish,
    BrazilianPortuguese,
}

impl Language {
    /// Every language in the order of the variants, which is that of their names.
    pub const ALL: [Self; 7] = [
        Self::English,
        Self::German,
        Self::Spanish,
        Self::French,
        Self::Japanese,
        Self::Polish,
        Self::BrazilianPortuguese,
    ];

    /// The language's BCP 47 tag, which also names its PO file.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::German => "de",
            Self::Spanish => "es",
            Self::French => "fr",
            Self::Japanese => "ja",
            Self::Polish => "pl",
            Self::BrazilianPortuguese => "pt-BR",
        }
    }

    /// What the language calls itself.
    pub const fn name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::German => "Deutsch",
            Self::Spanish => "Español",
            Self::French => "Français",
            Self::Japanese => "日本語",
            Self::Polish => "Polski",
            Self::BrazilianPortuguese => "Português (Brasil)",
        }
    }

    /// The language with exactly this [`tag`](Self::tag).
    pub fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|language| language.tag() == tag)
    }

    /// The first of the user's languages, as BCP 47 tags, that there are translations for,
    /// whatever the region: Austrian German is German, and European Portuguese is closer to
    /// Brazilian than to English. English if there is none.
    pub fn preferred(tags: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        fn base(tag: &str) -> &str {
            tag.split(['-', '_']).next().unwrap_or_default()
        }
        tags.into_iter()
            .find_map(|tag| Self::ALL.into_iter().find(|language| base(language.tag()).eq_ignore_ascii_case(base(tag.as_ref()))))
            .unwrap_or(Self::English)
    }

    /// The number of forms a noun takes after a count.
    pub const fn plural_forms(self) -> usize {
        match self {
            Self::Japanese => 1,
            Self::English | Self::German | Self::Spanish | Self::French | Self::BrazilianPortuguese => 2,
            Self::Polish => 3,
        }
    }

    /// The form that goes with `n`, below [`plural_forms`](Self::plural_forms).
    pub const fn plural_form(self, n: u64) -> usize {
        match self {
            Self::Japanese => 0,
            Self::English | Self::German | Self::Spanish => (n != 1) as usize,
            Self::French | Self::BrazilianPortuguese => (n > 1) as usize,
            Self::Polish => match (n, n % 10, n % 100) {
                (1, ..) => 0,
                (_, _, 12..=14) => 2,
                (_, 2..=4, _) => 1,
                _ => 2,
            },
        }
    }

    /// [`plural_form`](Self::plural_form) as the `Plural-Forms` line of the PO file says it, for
    /// translation editors.
    pub const fn plural_rule(self) -> &'static str {
        match self {
            Self::Japanese => "nplurals=1; plural=0;",
            Self::English | Self::German | Self::Spanish => "nplurals=2; plural=(n != 1);",
            Self::French | Self::BrazilianPortuguese => "nplurals=2; plural=(n > 1);",
            Self::Polish => {
                "nplurals=3; plural=(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<12 || n%100>14) ? 1 : 2);"
            }
        }
    }

    /// The language's PO file; `None` for English.
    pub(crate) const fn po(self) -> Option<&'static str> {
        match self {
            Self::English => None,
            Self::German => Some(include_str!("../po/de.po")),
            Self::Spanish => Some(include_str!("../po/es.po")),
            Self::French => Some(include_str!("../po/fr.po")),
            Self::Japanese => Some(include_str!("../po/ja.po")),
            Self::Polish => Some(include_str!("../po/pl.po")),
            Self::BrazilianPortuguese => Some(include_str!("../po/pt-BR.po")),
        }
    }
}
