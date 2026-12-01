//! Every sentence the Hermes client shows, as catalogs (`i18n/<area>/<locale>.json`: flat key to
//! message, `en` the source) served by `rune_i18n`.
//!
//! - **Keys are checked when the program is built.** [`key!`] and [`plural!`] turn a name into an
//!   index in a `const`, so a typo is a compile error, and the catalog's own key list is sorted.
//!   A view asks with them directly; the model holds a [`Msg`] made by [`msg!`].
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

use rune_i18n::{I18n, Key, Part, PluralCategory, PluralKey};
use std::fmt;

include!(concat!(env!("OUT_DIR"), "/i18n.rs"));

pub use rune_i18n::{
    I18n as Translator, Key as MessageKey, Part as TemplatePart, PluralKey as PluralMessageKey,
    parts as template_parts, system_languages,
};

/// The key of the saved language in the machine's shared `ui-preferences.json`: under the prefix
/// the file admits, and a name Electron has no use for (Electron keeps its language as
/// `display.language` in the profile's `config.yaml`, which this app does not read yet), so the two
/// apps never read each other's choice.
pub const LOCALE_PREFERENCE: &str = "hermes.desktop.rune.locale.v1";

/// A translator over this program's catalog, in `en` until [`I18n::set_locale`].
pub const fn translator() -> I18n {
    I18n::new(&CATALOG)
}

/// The message `key`, which has no placeholder (checked in a test build): what `t!` asks for.
pub fn text(i18n: &I18n, key: Key) -> &'static str {
    if cfg!(debug_assertions) {
        check_fill(KEYS.get(key.index()).copied().unwrap_or("?"), &[translator().text(key)], &[]);
    }
    i18n.text(key)
}

/// The message `key` with its values: what `tf!` and a [`Msg`] render through. A test build
/// fails on a value the template has no place for, or a placeholder nothing fills (a renamed or
/// dropped `{{name}}` would otherwise render as nothing).
pub fn format(i18n: &I18n, key: Key, args: &[(&str, &dyn fmt::Display)]) -> String {
    if cfg!(debug_assertions) {
        let template = translator().text(key);
        check_fill(KEYS.get(key.index()).copied().unwrap_or("?"), &[template], args);
    }
    i18n.format(key, args)
}

/// The counted message `key` for `count` with its values (`{{count}}` is filled as well), checked
/// as [`format`] is against the source's `.one` and `.other` forms.
pub fn plural_format(i18n: &I18n, key: PluralKey, count: u64, args: &[(&str, &dyn fmt::Display)]) -> String {
    if cfg!(debug_assertions) {
        let source = translator();
        let forms = [source.plural_form(key, PluralCategory::One), source.plural_form(key, PluralCategory::Other)];
        let mut all = args.to_vec();
        all.push(("count", &count));
        let name = PLURALS.iter().copied().find(|base| PluralKey::named(PLURALS, base) == key).unwrap_or("?");
        check_fill(name, &forms, &all);
    }
    i18n.plural_format(key, count, args)
}

/// The `{{names}}` of a template, in order.
pub fn placeholders(template: &str) -> Vec<&str> {
    rune_i18n::parts(template)
        .filter_map(|part| match part {
            Part::Arg(name) => Some(name),
            Part::Text(_) => None,
        })
        .collect()
}

fn check_fill(name: &str, forms: &[&str], args: &[(&str, &dyn fmt::Display)]) {
    let used: Vec<&str> = forms.iter().flat_map(|form| placeholders(form)).collect();
    for placeholder in &used {
        assert!(args.iter().any(|(arg, _)| arg == placeholder), "{name}: nothing fills {{{{{placeholder}}}}}");
    }
    for (arg, _) in args {
        assert!(*arg == "count" || used.contains(arg), "{name}: the value `{arg}` has no place in the message");
    }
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

/// A message to be rendered later: `msg!("edit.busy")`, `msg!("edit.deferred", model = m)`. A value
/// is anything [`Arg`] takes: a string as it is, a number in the language's digits, or a [`Text`]
/// said in the same language as the message around it.
#[macro_export]
macro_rules! msg {
    ($name:literal $(, $arg:ident = $value:expr)* $(,)?) => {
        $crate::Msg::text($crate::key!($name), vec![$((stringify!($arg), $crate::Arg::from($value))),*])
    };
}

/// A sentence of ours, not yet in any language: a key and the values that fill it.
#[derive(Clone, PartialEq, Eq)]
pub struct Msg {
    key: Key,
    args: Vec<(&'static str, Arg)>,
}

/// One value of a [`Msg`].
#[derive(Clone, PartialEq, Eq)]
pub enum Arg {
    /// Shown as it is (a name, what a user typed, what an OS call said).
    Plain(String),
    /// A count or a size: in the digits and grouping of the language.
    Number(i64),
    /// A sentence of its own, said in the language of the message around it.
    Said(Box<Text>),
}

impl From<String> for Arg {
    fn from(value: String) -> Arg {
        Arg::Plain(value)
    }
}

impl From<&String> for Arg {
    fn from(value: &String) -> Arg {
        Arg::Plain(value.clone())
    }
}

impl From<&str> for Arg {
    fn from(value: &str) -> Arg {
        Arg::Plain(value.to_owned())
    }
}

impl From<std::io::Error> for Arg {
    fn from(value: std::io::Error) -> Arg {
        Arg::Plain(value.to_string())
    }
}

impl From<&std::io::Error> for Arg {
    fn from(value: &std::io::Error) -> Arg {
        Arg::Plain(value.to_string())
    }
}

macro_rules! number_args {
    ($($t:ty),*) => {$(
        impl From<$t> for Arg {
            fn from(value: $t) -> Arg {
                Arg::Number(i64::try_from(value).unwrap_or(i64::MAX))
            }
        }
    )*};
}
number_args!(u8, u16, u32, u64, usize, i32, i64);

impl From<Text> for Arg {
    fn from(value: Text) -> Arg {
        Arg::Said(Box::new(value))
    }
}

impl From<Msg> for Arg {
    fn from(value: Msg) -> Arg {
        Arg::Said(Box::new(Text::Msg(value)))
    }
}

impl Arg {
    fn render(&self, i18n: &I18n) -> String {
        match self {
            Arg::Plain(text) => text.clone(),
            Arg::Number(n) => i18n.integer(*n),
            Arg::Said(text) => text.render(i18n),
        }
    }
}

impl Msg {
    pub fn text(key: Key, args: Vec<(&'static str, Arg)>) -> Msg {
        Msg { key, args }
    }

    /// The sentence in `i18n`'s locale.
    pub fn render(&self, i18n: &I18n) -> String {
        let values: Vec<(&'static str, String)> =
            self.args.iter().map(|(name, value)| (*name, value.render(i18n))).collect();
        let borrowed: Vec<(&str, &dyn fmt::Display)> =
            values.iter().map(|(name, value)| (*name, value as &dyn fmt::Display)).collect();
        format(i18n, self.key, &borrowed)
    }

    /// The catalog name of the message (for logs and tests).
    pub fn name(&self) -> &'static str {
        KEYS.get(self.key.index()).copied().unwrap_or("")
    }

    /// The names of the values it carries, in order (for tests that check a template's
    /// placeholders against what its callers fill).
    pub fn arg_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.args.iter().map(|(name, _)| *name)
    }
}

// The values may be what a user wrote or a gateway said: a log gets the name and the lengths.
impl fmt::Debug for Msg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Msg({}", self.name())?;
        for (name, value) in &self.args {
            match value {
                Arg::Plain(text) => write!(f, ", {name}: <{} chars>", text.chars().count())?,
                Arg::Number(_) => write!(f, ", {name}: <number>")?,
                Arg::Said(text) => write!(f, ", {name}: {text:?}")?,
            }
        }
        write!(f, ")")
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
    /// Text we did not write. A sentence of ours is a [`Msg`]: `cargo xtask check-strings`
    /// fails on a literal sentence given here.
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

    /// The catalog name when it is ours, `None` for text from elsewhere (for tests).
    pub fn name(&self) -> Option<&'static str> {
        match self {
            Text::Raw(_) => None,
            Text::Msg(msg) => Some(msg.name()),
        }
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
