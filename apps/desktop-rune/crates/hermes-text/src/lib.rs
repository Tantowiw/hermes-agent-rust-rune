//! Every sentence the Hermes client shows, as catalogs (`i18n/<area>/<locale>.json`: flat key to
//! message, `en` the source) served by `rune_i18n`.
//!
//! - **Keys are checked when the program is built.** [`key!`] and [`plural!`] turn a name into an
//!   index in a `const`, so a typo is a compile error, and the catalog's own key list is sorted.
//! - **A translator is a value.** [`translator`] makes one for a window (its locale is its own, so
//!   two windows, or two tests, can speak two languages at once). Locale 0 is `en`: a message the
//!   current locale lacks falls back to it. Plurals pick the CLDR category of the count; numbers
//!   and lists come from ICU4X's CLDR data.
//! - **The model never holds a sentence of its own.** What it has to say it says as a [`Msg`] (a
//!   key and its values) or, for text that is not ours (what the gateway wrote, what the OS said),
//!   as [`Text::Raw`]; a view renders either with its translator, so a language change reaches
//!   what is already on screen.
//! - **A test locale.** With the `pseudo` feature a locale `pseudo` is derived from `en` at build
//!   time (accented, 40% longer, marked) so layout tests can look for what no longer fits.
//!
//! Text that comes from elsewhere is not translated and is shown inside a sentence that is: the
//! gateway's error text, a session's title and messages, what a failed OS call said. Those
//! diagnostics stay as they were written (`Text::Raw`).

use rune_i18n::{I18n, Key, PluralKey};
use std::fmt;

include!(concat!(env!("OUT_DIR"), "/i18n.rs"));

pub use rune_i18n::{I18n as Translator, Key as MessageKey, PluralKey as PluralMessageKey, system_languages};

/// The key of the saved language in the machine's shared `ui-preferences.json`: under the prefix
/// the file admits, and a name Electron has no use for (its own language is kept in its own
/// store), so the two apps never read each other's choice.
pub const LOCALE_PREFERENCE: &str = "hermes.desktop.rune.locale.v1";

/// A translator over this program's catalog, in `en` until [`I18n::set_locale`].
pub const fn translator() -> I18n {
    I18n::new(&CATALOG)
}

/// The key `name`, checked when the program is built.
#[macro_export]
macro_rules! key {
    ($name:literal) => {
        const { $crate::MessageKey::named($crate::KEYS, $name) }
    };
}

/// The plural base `name` (its `.one` and `.other` messages), checked when the program is built.
#[macro_export]
macro_rules! plural {
    ($name:literal) => {
        const { $crate::PluralMessageKey::named($crate::PLURALS, $name) }
    };
}

/// A message to be rendered later: `msg!("edit.busy")`, `msg!("update.up_to_date", version = v)`.
#[macro_export]
macro_rules! msg {
    ($name:literal $(, $arg:ident = $value:expr)* $(,)?) => {
        $crate::Msg::text($crate::key!($name), vec![$((stringify!($arg), ($value).to_string())),*])
    };
}

/// A counted message: `count!("sidebar.messages", n)`; `{{count}}` is filled in.
#[macro_export]
macro_rules! count {
    ($name:literal, $count:expr $(, $arg:ident = $value:expr)* $(,)?) => {
        $crate::Msg::count($crate::plural!($name), $count, vec![$((stringify!($arg), ($value).to_string())),*])
    };
}

/// A sentence of ours, not yet in any language: a key and the values that fill it.
#[derive(Clone, PartialEq, Eq)]
pub enum Msg {
    Text { key: Key, args: Vec<(&'static str, String)> },
    Count { key: PluralKey, count: u64, args: Vec<(&'static str, String)> },
}

impl Msg {
    pub fn text(key: Key, args: Vec<(&'static str, String)>) -> Msg {
        Msg::Text { key, args }
    }

    pub fn count(key: PluralKey, count: u64, args: Vec<(&'static str, String)>) -> Msg {
        Msg::Count { key, count, args }
    }

    /// The sentence in `i18n`'s locale.
    pub fn render(&self, i18n: &I18n) -> String {
        match self {
            Msg::Text { key, args } => i18n.format(*key, &borrowed(args)),
            Msg::Count { key, count, args } => i18n.plural_format(*key, *count, &borrowed(args)),
        }
    }

    /// The catalog name of the message (for logs and tests).
    pub fn name(&self) -> &'static str {
        match self {
            Msg::Text { key, .. } => KEYS.get(key.index()).copied().unwrap_or(""),
            Msg::Count { key, .. } => PLURALS.get(plural_index(*key)).copied().unwrap_or(""),
        }
    }
}

fn borrowed<'a>(args: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a dyn fmt::Display)> {
    args.iter().map(|(name, value)| (*name, value as &dyn fmt::Display)).collect()
}

fn plural_index(key: PluralKey) -> usize {
    PLURALS.iter().position(|base| PluralKey::named(PLURALS, base) == key).unwrap_or(usize::MAX)
}

// The values may be what a user wrote or a gateway said: a log gets the name and the lengths.
impl fmt::Debug for Msg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lengths: Vec<(&str, usize)> = match self {
            Msg::Text { args, .. } | Msg::Count { args, .. } => {
                args.iter().map(|(name, value)| (*name, value.chars().count())).collect()
            }
        };
        write!(f, "Msg({}, {lengths:?})", self.name())
    }
}

/// What a view shows for a failure or a state: our own sentence, or text that came from
/// elsewhere.
#[derive(Clone, PartialEq, Eq)]
pub enum Text {
    /// Text we did not write (the gateway's error, an OS error): shown as it came.
    Raw(String),
    Msg(Msg),
}

impl Text {
    pub fn raw(text: impl Into<String>) -> Text {
        Text::Raw(text.into())
    }

    /// In the source language (`en`): for logs, and for tests that check what was said.
    pub fn english(&self) -> String {
        self.render(&translator())
    }

    pub fn render(&self, i18n: &I18n) -> String {
        match self {
            Text::Raw(text) => text.clone(),
            Text::Msg(msg) => msg.render(i18n),
        }
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Text {
        Text::Raw(text.to_owned())
    }
}

impl From<Msg> for Text {
    fn from(msg: Msg) -> Text {
        Text::Msg(msg)
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Text::Raw(text) => write!(f, "Raw(<{} chars>)", text.chars().count()),
            Text::Msg(msg) => msg.fmt(f),
        }
    }
}

#[cfg(test)]
mod tests;
