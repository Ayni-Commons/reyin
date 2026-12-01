//! Locale tags and the number, date and boolean conventions of F1 section 7.1.
//!
//! **Provisional (V-F1-1).** The convention table below is conventional
//! knowledge that has not yet been confirmed against CLDR and cited. A wrong
//! entry prints wrong dates, so the table stays marked provisional until a
//! citation is recorded. The set is closed: `en`, `pt-BR`, `de`, `fr`, `es`
//! and the explicit `auto` mode (F2-014).

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{DataError, codes};

/// A supported locale (F2-014), or the explicit `auto` guessing mode.
///
/// ```
/// use reyin_data::LocaleTag;
/// assert_eq!(LocaleTag::parse("pt-BR")?, LocaleTag::PtBr);
/// assert_eq!(LocaleTag::parse("en-US")?, LocaleTag::En);
/// assert!(LocaleTag::parse("pt-br").is_err()); // exact casing only
/// # Ok::<(), reyin_data::DataError>(())
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum LocaleTag {
    /// English (`en`, `en-US` is accepted and written as `en`).
    En,
    /// Brazilian Portuguese.
    PtBr,
    /// German.
    De,
    /// French.
    Fr,
    /// Spanish.
    Es,
    /// Explicit guessing mode: ambiguous values warn (RR-08). Never a default.
    Auto,
}

/// The five concrete locales of F1 section 7.1, in the order used by default.
pub const DEFAULT_LOCALES: [LocaleTag; 5] = [
    LocaleTag::En,
    LocaleTag::PtBr,
    LocaleTag::De,
    LocaleTag::Fr,
    LocaleTag::Es,
];

/// Order of the numeric date parts.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum DateOrder {
    MonthDayYear,
    DayMonthYear,
}

/// The conventions of one concrete locale (provisional, V-F1-1).
#[derive(Copy, Clone, Debug)]
pub(crate) struct Rules {
    pub decimal: char,
    pub groups: &'static [char],
    pub order: DateOrder,
    pub date_sep: char,
    pub twelve_hour: bool,
    pub true_words: &'static [&'static str],
    pub false_words: &'static [&'static str],
}

const EN: Rules = Rules {
    decimal: '.',
    groups: &[','],
    order: DateOrder::MonthDayYear,
    date_sep: '/',
    twelve_hour: true,
    true_words: &[],
    false_words: &[],
};
const PT_BR: Rules = Rules {
    decimal: ',',
    groups: &['.'],
    order: DateOrder::DayMonthYear,
    date_sep: '/',
    twelve_hour: false,
    true_words: &["sim"],
    false_words: &["nao", "não"],
};
const DE: Rules = Rules {
    decimal: ',',
    groups: &['.'],
    order: DateOrder::DayMonthYear,
    date_sep: '.',
    twelve_hour: false,
    true_words: &["ja"],
    false_words: &["nein"],
};
const FR: Rules = Rules {
    decimal: ',',
    // U+202F narrow no-break space, U+00A0 no-break space, plain space.
    groups: &['\u{202F}', '\u{00A0}', ' '],
    order: DateOrder::DayMonthYear,
    date_sep: '/',
    twelve_hour: false,
    true_words: &["oui"],
    false_words: &["non"],
};
const ES: Rules = Rules {
    decimal: ',',
    groups: &['.'],
    order: DateOrder::DayMonthYear,
    date_sep: '/',
    twelve_hour: false,
    true_words: &["si", "sí"],
    false_words: &[],
};

impl LocaleTag {
    /// Parse a tag. `en-US` is accepted as `en`; the casing is exact (F2-014).
    ///
    /// # Errors
    /// `E-OPT-LOCALE` for any other string.
    pub fn parse(s: &str) -> Result<Self, DataError> {
        match s {
            "en" | "en-US" => Ok(Self::En),
            "pt-BR" => Ok(Self::PtBr),
            "de" => Ok(Self::De),
            "fr" => Ok(Self::Fr),
            "es" => Ok(Self::Es),
            "auto" => Ok(Self::Auto),
            other => Err(DataError::format(
                codes::OPT_LOCALE,
                "unsupported locale tag",
                Some(other),
                None,
            )),
        }
    }

    /// The canonical tag text.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::PtBr => "pt-BR",
            Self::De => "de",
            Self::Fr => "fr",
            Self::Es => "es",
            Self::Auto => "auto",
        }
    }

    /// Conventions of a concrete locale; `None` for `auto`.
    pub(crate) const fn rules(self) -> Option<&'static Rules> {
        match self {
            Self::En => Some(&EN),
            Self::PtBr => Some(&PT_BR),
            Self::De => Some(&DE),
            Self::Fr => Some(&FR),
            Self::Es => Some(&ES),
            Self::Auto => None,
        }
    }
}

impl fmt::Display for LocaleTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for LocaleTag {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for LocaleTag {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::parse(&s).map_err(|_| serde::de::Error::custom("unsupported locale tag"))
    }
}

/// Every boolean word (true and false) of the concrete locales, for `auto`.
pub(crate) fn all_locale_words() -> impl Iterator<Item = (&'static str, bool)> {
    [&EN, &PT_BR, &DE, &FR, &ES].into_iter().flat_map(|r| {
        r.true_words
            .iter()
            .map(|w| (*w, true))
            .chain(r.false_words.iter().map(|w| (*w, false)))
    })
}
