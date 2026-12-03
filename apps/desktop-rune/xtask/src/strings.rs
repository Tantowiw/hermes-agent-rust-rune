//! `cargo xtask check-strings`: every sentence a view shows comes from the catalog, and the model
//! and the bridge say what they say as messages, not English.
//!
//! **Views** (`crates/hermes-ui/src` and the app's wiring in `apps/hermes-desktop/src`, every
//! `.rs` below them):
//! - a string literal given to what shows text (`text(…)`, `.label(…)`, `.placeholder(…)`,
//!   `.help(…)`, `.description(…)`, `muted(…)`, the label of `button`/`link`/`action`), directly or
//!   as the template of a `format!` there, is a finding as soon as it holds a letter of any script:
//!   `text("save")`, `text("保存")` and `text("Сохранить")` alike;
//! - anywhere else in a view, a literal that reads like text is a finding: it has a letter and a
//!   space, a capital, a letter outside ASCII, or a character no key or identifier uses (`…`);
//!   keys, roles and identifiers (`"session-rows"`, `"alert"`, `"composer.send"`) pass;
//! - a `format!` template in a display position that joins two values or more (`"{}: {}"`,
//!   `"{}{note}"`) builds a sentence from pieces, and is a finding too.
//!
//! **Model and bridge** (`crates/hermes-model/src`, `platform/native/src`): a literal that reads
//! like text given to `Text::raw`, `Text::Raw` or `Failure::new`, or to a function of the same
//! file that hands its first parameter to one of them (`fn failure(m: String) -> Failure {
//! Failure::new(m) }`), is English the user would read as is; it belongs in the catalog as a
//! `msg!`.
//!
//! A literal is not user text inside `expect`, `panic!`, `unreachable!`, `assert*!`, `env!`,
//! `include_str!`, `tracing`/log macros or a `#[cfg(test)] mod`; tests and fixture scenes
//! (`tests.rs`, `scenes.rs`, `tests/`, `scenes/`) are not scanned. A literal that must stay is marked with a
//! `// i18n-ok: <why>` comment on its line.
//!
//! **Not detected** (said here so nobody counts on it): a sentence built at run time from pieces
//! that are each fine (`["sa", "ve"].concat()`, `push_str` of several messages, `char`s), text that
//! reaches a view through a variable or a helper this check does not list, `Debug` output shown
//! to a user, and English a driver writes into a `String` that a view later shows (the driver
//! sentences the plan's log lists).

use crate::portable::workspace_root;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Directories whose `.rs` files are views.
const VIEW_DIRS: &[&str] = &["crates/hermes-ui/src", "apps/hermes-desktop/src"];
/// Directories of the model and the bridge: what they hand a view as `Text`.
const SAID_DIRS: &[&str] = &["crates/hermes-model/src", "platform/native/src"];
/// Files that hold fixtures or tests, not views.
const SKIP_FILES: &[&str] = &["tests.rs", "scenes.rs"];
/// Directories of tests.
const SKIP_DIRS: &[&str] = &["tests", "scenes"];

/// Calls whose first argument is shown as it is.
const SHOWN_FIRST: &[&str] = &["text", "label", "placeholder", "help", "help_when_truncated", "description", "muted"];
/// Calls whose second argument is shown (the first is a key).
const SHOWN_SECOND: &[&str] = &["button", "link", "action"];
/// Calls (and macros, with their `!`) whose literals nobody reads in the app.
const NOT_SHOWN: &[&str] = &[
    "expect",
    "expect_err",
    "panic!",
    "unreachable!",
    "todo!",
    "unimplemented!",
    "assert!",
    "assert_eq!",
    "assert_ne!",
    "debug_assert!",
    "debug_assert_eq!",
    "debug_assert_ne!",
    "env!",
    "option_env!",
    "include_str!",
    "include_bytes!",
    "trace!",
    "debug!",
    "info!",
    "warn!",
    "error!",
    "event!",
];
/// Calls in the model and the bridge whose first argument a view shows as it is.
const SAID_RAW: &[&str] = &["Text::raw", "Text::Raw", "Failure::new"];
/// Macros whose first argument is a format template.
const FORMATS: &[&str] = &["format!", "format_args!", "write!", "writeln!"];

pub(crate) fn check_strings() -> ExitCode {
    let root = workspace_root();
    match scan(&root) {
        Ok(findings) if findings.is_empty() => {
            println!(
                "check-strings: ok (no view holds a sentence of its own, no model or bridge hands one in English)"
            );
            ExitCode::SUCCESS
        }
        Ok(findings) => {
            println!("check-strings: FAILED: {} sentence(s) outside the catalog:", findings.len());
            for f in &findings {
                println!("  {}:{}: {:?} ({})", f.file.display(), f.line, f.text, f.why);
            }
            println!(
                "  put each in crates/hermes-text/i18n/ and use t!/tf!/tn!/msg!, or mark the line `// i18n-ok: why`"
            );
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("check-strings: {e}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Finding {
    file: PathBuf,
    line: usize,
    text: String,
    why: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    View,
    Said,
}

fn scan(root: &Path) -> Result<Vec<Finding>, String> {
    let mut findings = Vec::new();
    for (dirs, kind) in [(VIEW_DIRS, Kind::View), (SAID_DIRS, Kind::Said)] {
        for dir in dirs {
            let mut files = Vec::new();
            rust_files(&root.join(dir), &mut files)?;
            files.sort();
            for path in files {
                let source =
                    std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                let shown = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
                findings.extend(match kind {
                    Kind::View => findings_in(&shown, &source),
                    Kind::Said => said_findings_in(&shown, &source),
                });
            }
        }
    }
    Ok(findings)
}

/// Every `.rs` file below `dir`, but tests and fixtures.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| format!("cannot read {}: {e}", dir.display()))?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if path.is_dir() {
            if !SKIP_DIRS.contains(&name) {
                rust_files(&path, out)?;
            }
        } else if name.ends_with(".rs") && !SKIP_FILES.contains(&name) {
            out.push(path);
        }
    }
    Ok(())
}

/// The sentences in one view's source.
fn findings_in(file: &Path, source: &str) -> Vec<Finding> {
    literals_in_context(source)
        .into_iter()
        .filter(|l| !l.exempt)
        .filter_map(|l| {
            let why = if l.shown && l.format_template {
                if placeholders(&l.text) >= 2 {
                    Some("builds a sentence from pieces")
                } else if has_letter(&strip_placeholders(&l.text)) {
                    Some("shown as written")
                } else {
                    None
                }
            } else if l.shown && has_letter(&l.text) {
                Some("shown as written")
            } else if reads_like_text(&strip_placeholders(&l.text)) {
                Some("reads like text")
            } else {
                None
            }?;
            Some(Finding { file: file.to_path_buf(), line: l.line, text: l.text, why })
        })
        .collect()
}

/// English the model or the bridge hands a view as text that came from elsewhere.
fn said_findings_in(file: &Path, source: &str) -> Vec<Finding> {
    literals_in_context(source)
        .into_iter()
        .filter(|l| !l.exempt && l.said_raw && reads_like_text(&strip_placeholders(&l.text)))
        .map(|l| Finding {
            file: file.to_path_buf(),
            line: l.line,
            text: l.text,
            why: "English handed to a view as is",
        })
        .collect()
}

fn has_letter(text: &str) -> bool {
    text.chars().any(char::is_alphabetic)
}

/// A literal a person would read: a letter, and a space, a capital (any script), a letter outside
/// ASCII, or a character that no key, role or identifier has.
fn reads_like_text(text: &str) -> bool {
    has_letter(text)
        && text.chars().any(|c| {
            c.is_whitespace()
                || c.is_uppercase()
                || (c.is_alphabetic() && !c.is_ascii())
                || !(c.is_ascii_alphanumeric() || "_-.:/{}=#@?&%+*,;()[]<>|$^~'\"\\".contains(c))
        })
}

fn placeholders(template: &str) -> usize {
    template.replace("{{", "").replace("}}", "").matches('{').count()
}

/// A format template without its `{…}` placeholders (`{{`/`}}` are literal braces).
fn strip_placeholders(template: &str) -> String {
    let (mut out, mut depth) = (String::new(), 0usize);
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') && depth == 0 => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') && depth == 0 => {
                chars.next();
                out.push('}');
            }
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

// ── the source as tokens ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Punct(char),
    /// A string literal, decoded; `text` is false for byte and C strings, which no view shows.
    Str {
        value: String,
        text: bool,
    },
    /// A char literal or a lifetime: nothing to read.
    Other,
}

#[derive(Debug, Clone)]
struct Token {
    tok: Tok,
    line: usize,
}

/// Rust source as tokens, without whitespace; comments are returned beside them as
/// `(line, text)`.
fn tokens(source: &str) -> (Vec<Token>, Vec<(usize, String)>) {
    let chars: Vec<char> = source.chars().collect();
    let (mut out, mut comments, mut i, mut line) = (Vec::new(), Vec::new(), 0usize, 1usize);
    let at = |i: usize| chars.get(i).copied();
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\n' => {
                line += 1;
                i += 1;
            }
            c if c.is_whitespace() => i += 1,
            '/' if at(i + 1) == Some('/') => {
                let start = i;
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                comments.push((line, chars[start..i].iter().collect()));
            }
            '/' if at(i + 1) == Some('*') => {
                // Block comments nest.
                let (start, start_line) = (i, line);
                let mut depth = 0usize;
                while i < chars.len() {
                    if chars[i] == '/' && at(i + 1) == Some('*') {
                        depth += 1;
                        i += 2;
                    } else if chars[i] == '*' && at(i + 1) == Some('/') {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        line += usize::from(chars[i] == '\n');
                        i += 1;
                    }
                }
                comments.push((start_line, chars[start..i.min(chars.len())].iter().collect()));
            }
            '"' => {
                let start_line = line;
                let value = quoted(&chars, &mut i, &mut line);
                out.push(Token { tok: Tok::Str { value, text: true }, line: start_line });
            }
            '\'' => {
                // A char literal (`'x'`, `'\n'`, `'\u{1F600}'`) or a lifetime or label (`'a`).
                if at(i + 1) == Some('\\') {
                    i += 2;
                    while i < chars.len() && chars[i] != '\'' {
                        i += 1;
                    }
                    i += 1;
                } else if at(i + 2) == Some('\'') {
                    i += 3;
                } else {
                    i += 1;
                    while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                        i += 1;
                    }
                }
                out.push(Token { tok: Tok::Other, line });
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                // A string prefix: b"", br"", c"", cr"", r"", r#""#.
                let raw = word.ends_with('r') && matches!(word.as_str(), "r" | "br" | "cr");
                let text = !word.starts_with('b') && !word.starts_with('c');
                if raw && matches!(at(i), Some('"' | '#')) {
                    let hashes = chars[i..].iter().take_while(|c| **c == '#').count();
                    if at(i + hashes) == Some('"') {
                        let start_line = line;
                        i += hashes + 1;
                        let mut value = String::new();
                        while i < chars.len() {
                            if chars[i] == '"'
                                && chars[i + 1..].iter().take(hashes).filter(|c| **c == '#').count() == hashes
                            {
                                i += 1 + hashes;
                                break;
                            }
                            line += usize::from(chars[i] == '\n');
                            value.push(chars[i]);
                            i += 1;
                        }
                        out.push(Token { tok: Tok::Str { value, text }, line: start_line });
                        continue;
                    }
                }
                if matches!(word.as_str(), "b" | "c") && at(i) == Some('"') {
                    let start_line = line;
                    let value = quoted(&chars, &mut i, &mut line);
                    out.push(Token { tok: Tok::Str { value, text: false }, line: start_line });
                    continue;
                }
                if word == "b" && at(i) == Some('\'') {
                    // A byte literal: the char-literal branch reads it next.
                    continue;
                }
                out.push(Token { tok: Tok::Ident(word), line });
            }
            c if c.is_ascii_digit() => {
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                out.push(Token { tok: Tok::Other, line });
            }
            c => {
                out.push(Token { tok: Tok::Punct(c), line });
                i += 1;
            }
        }
    }
    (out, comments)
}

/// A `"…"` literal starting at `chars[*i]`, decoded; `*i` ends past its closing quote.
fn quoted(chars: &[char], i: &mut usize, line: &mut usize) -> String {
    *i += 1;
    let mut value = String::new();
    while *i < chars.len() && chars[*i] != '"' {
        if chars[*i] == '\\' && *i + 1 < chars.len() {
            let escaped = chars[*i + 1];
            *i += 2;
            match escaped {
                // A line continuation swallows the break and the next line's indent.
                '\n' => {
                    *line += 1;
                    while *i < chars.len() && chars[*i].is_whitespace() {
                        *line += usize::from(chars[*i] == '\n');
                        *i += 1;
                    }
                }
                'n' => value.push('\n'),
                't' => value.push('\t'),
                'r' => value.push('\r'),
                '0' => value.push('\0'),
                'x' => {
                    let hex: String = chars[*i..(*i + 2).min(chars.len())].iter().collect();
                    value.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                    *i += 2;
                }
                'u' if chars.get(*i) == Some(&'{') => {
                    let end = chars[*i..].iter().position(|c| *c == '}').map_or(chars.len(), |p| *i + p);
                    let hex: String = chars[*i + 1..end].iter().filter(|c| **c != '_').collect();
                    value.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                    *i = end + 1;
                }
                other => value.push(other),
            }
            continue;
        }
        *line += usize::from(chars[*i] == '\n');
        value.push(chars[*i]);
        *i += 1;
    }
    *i += 1;
    value
}

/// A string literal and what surrounds it.
#[derive(Debug)]
struct Literal {
    line: usize,
    text: String,
    /// A view shows it as it is (an argument of what shows text, maybe as a format's template).
    shown: bool,
    /// It is the template of a `format!` (its placeholders are values, not words).
    format_template: bool,
    /// The model or the bridge hands it to a view as text from elsewhere.
    said_raw: bool,
    /// Nobody reads it in the app, or it is marked `// i18n-ok:`.
    exempt: bool,
}

/// One open `(`, `[` or `{`: the call it belongs to (`""` for none) and which argument is being
/// read.
struct Frame {
    call: String,
    arg: usize,
}

/// The functions of a file that hand their first parameter to one of [`SAID_RAW`]: a literal given
/// to one of them is handed to a view as is too.
fn raw_wrappers(toks: &[Token]) -> Vec<String> {
    let ident = |k: usize| match toks.get(k).map(|t| &t.tok) {
        Some(Tok::Ident(name)) => Some(name.as_str()),
        _ => None,
    };
    let mut out = Vec::new();
    for i in 0..toks.len() {
        let (Some("fn"), Some(name)) = (ident(i), ident(i + 1)) else { continue };
        let Some(open) = (i + 2..toks.len()).find(|&k| toks[k].tok == Tok::Punct('(')) else { continue };
        let (Some(param), Some(Tok::Punct(':'))) = (ident(open + 1), toks.get(open + 2).map(|t| &t.tok)) else {
            continue;
        };
        let Some(body) = (open..toks.len()).find(|&k| toks[k].tok == Tok::Punct('{')) else { continue };
        let mut depth = 0usize;
        for k in body..toks.len() {
            match toks[k].tok {
                Tok::Punct('{') => depth += 1,
                Tok::Punct('}') => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                Tok::Punct('(') if SAID_RAW.contains(&call_before(toks, k).as_str()) && ident(k + 1) == Some(param) => {
                    out.push(name.to_owned());
                    break;
                }
                _ => {}
            }
        }
    }
    out
}

fn literals_in_context(source: &str) -> Vec<Literal> {
    let (toks, comments) = tokens(source);
    let wrappers = raw_wrappers(&toks);
    let marked: Vec<usize> = comments.iter().filter(|(_, c)| c.contains("i18n-ok:")).map(|(l, _)| *l).collect();
    let mut out = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        if let Some(end) = test_module_end(&toks, i) {
            i = end;
            continue;
        }
        match &toks[i].tok {
            Tok::Punct(open @ ('(' | '[' | '{')) => {
                // `name(`, `name!(`, `Path::name(`, `.name(`: the call this delimiter opens.
                let call =
                    if *open == '{' && !is_macro_brace(&toks, i) { String::new() } else { call_before(&toks, i) };
                stack.push(Frame { call, arg: 0 });
            }
            Tok::Punct(')' | ']' | '}') => {
                stack.pop();
            }
            Tok::Punct(',') => {
                if let Some(top) = stack.last_mut() {
                    top.arg += 1;
                }
            }
            Tok::Str { value, text: true } => {
                let line = toks[i].line;
                let calls = || stack.iter().map(|f| f.call.as_str());
                let exempt = marked.contains(&line) || calls().any(|c| NOT_SHOWN.contains(&c) || is_log(c));
                let top = stack.last();
                let at = |f: Option<&Frame>, names: &[&str], arg: usize| {
                    f.is_some_and(|f| f.arg == arg && names.contains(&last_segment(&f.call)))
                };
                let display = |f: Option<&Frame>| at(f, SHOWN_FIRST, 0) || at(f, SHOWN_SECOND, 1);
                let format_template = top.is_some_and(|f| FORMATS.contains(&f.call.as_str()) && f.arg == 0);
                let parent = stack.len().checked_sub(2).map(|p| &stack[p]);
                let shown = display(top) || (format_template && display(parent));
                let said_raw = top.is_some_and(|f| {
                    f.arg == 0
                        && (SAID_RAW.contains(&f.call.as_str()) || wrappers.iter().any(|w| w == last_segment(&f.call)))
                });
                out.push(Literal { line, text: value.clone(), shown, format_template, said_raw, exempt });
            }
            _ => {}
        }
        i += 1;
    }
    out
}

fn last_segment(call: &str) -> &str {
    call.rsplit("::").next().unwrap_or(call)
}

/// `tracing::info!`, `log::warn!` and the like.
fn is_log(call: &str) -> bool {
    (call.starts_with("tracing::") || call.starts_with("log::")) && call.ends_with('!')
}

/// The call that the delimiter at `i` opens: `name`, `name!`, `a::b::name`; `""` when none.
fn call_before(toks: &[Token], i: usize) -> String {
    let mut j = i;
    let mut bang = false;
    if j > 0 && toks[j - 1].tok == Tok::Punct('!') {
        bang = true;
        j -= 1;
    }
    let Some(Tok::Ident(name)) = j.checked_sub(1).map(|k| &toks[k].tok) else { return String::new() };
    let mut parts = vec![name.clone()];
    let mut k = j - 1;
    // `a::b::name`
    while k >= 3 && toks[k - 1].tok == Tok::Punct(':') && toks[k - 2].tok == Tok::Punct(':') {
        let Tok::Ident(segment) = &toks[k - 3].tok else { break };
        parts.insert(0, segment.clone());
        k -= 3;
    }
    let mut call = parts.join("::");
    if bang {
        call.push('!');
    }
    call
}

/// `name! {` is a macro call; any other `{` is a block.
fn is_macro_brace(toks: &[Token], i: usize) -> bool {
    i >= 2 && toks[i - 1].tok == Tok::Punct('!') && matches!(toks[i - 2].tok, Tok::Ident(_))
}

/// At `#[cfg(test)]` followed by `mod name { … }`: the index past the module's closing brace.
fn test_module_end(toks: &[Token], i: usize) -> Option<usize> {
    let attr = [Tok::Punct('#'), Tok::Punct('['), Tok::Ident("cfg".into()), Tok::Punct('('), Tok::Ident("test".into())];
    let tail = [Tok::Punct(')'), Tok::Punct(']')];
    let is =
        |at: usize, want: &[Tok]| want.iter().enumerate().all(|(n, t)| toks.get(at + n).map(|x| &x.tok) == Some(t));
    if !is(i, &attr) || !is(i + attr.len(), &tail) {
        return None;
    }
    let mut j = i + attr.len() + tail.len();
    if toks.get(j).map(|t| &t.tok) == Some(&Tok::Ident("pub".into())) {
        j += 1;
    }
    if toks.get(j).map(|t| &t.tok) != Some(&Tok::Ident("mod".into()))
        || toks.get(j + 2).map(|t| &t.tok) != Some(&Tok::Punct('{'))
    {
        return None;
    }
    let mut depth = 0usize;
    for (k, t) in toks.iter().enumerate().skip(j + 2) {
        match t.tok {
            Tok::Punct('{') => depth += 1,
            Tok::Punct('}') => {
                depth -= 1;
                if depth == 0 {
                    return Some(k + 1);
                }
            }
            _ => {}
        }
    }
    Some(toks.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(source: &str) -> Vec<String> {
        findings_in(Path::new("view.rs"), source).into_iter().map(|f| f.text).collect()
    }

    fn said(source: &str) -> Vec<String> {
        said_findings_in(Path::new("model.rs"), source).into_iter().map(|f| f.text).collect()
    }

    #[test]
    fn a_sentence_in_a_view_is_a_finding_and_a_key_a_role_or_an_identifier_is_not() {
        assert_eq!(found(r#"text("Save the file")"#), ["Save the file"]);
        assert_eq!(found(r#"button("save", "Save", dark, f)"#), ["Save"]);
        assert_eq!(found(r#"let x = format!("{n} messages");"#), ["{n} messages"]);
        assert_eq!(found(r#".label(format!("{title}, running"))"#), ["{title}, running"]);
        assert!(found(r#"el().key("session-rows").role("button").label(t!(s, "chat.save"))"#).is_empty());
        assert!(found(r#"format!("session-{}", id)"#).is_empty());
        assert!(found(r#"let glyph = "▾";"#).is_empty(), "a bare glyph has no words");
        assert!(found(r#"let sep = " ";"#).is_empty(), "a space is a separator, not a sentence");
        assert!(found(r#"let v = env!("CARGO_PKG_VERSION");"#).is_empty());
    }

    #[test]
    fn what_a_view_shows_is_a_finding_in_any_script_and_any_case() {
        // One lowercase word, CJK without spaces, a capital outside ASCII: shown as written.
        assert_eq!(found(r#"text("loading")"#), ["loading"]);
        assert_eq!(found(r#"button("save", "cancel", dark, f)"#), ["cancel"]);
        assert_eq!(found(r#"text("保存しますか")"#), ["保存しますか"]);
        assert_eq!(found(r#".placeholder("Über", color)"#), ["Über"]);
        assert_eq!(found(r#"muted("сохранить", dark)"#), ["сохранить"]);
        // Anywhere else in a view, what reads like text.
        assert_eq!(found(r#"let a = "保存しますか";"#), ["保存しますか"]);
        assert_eq!(found(r#"let a = "Сохранить";"#), ["Сохранить"]);
        assert_eq!(found(r#"let a = "loading…";"#), ["loading…"]);
        // Escapes are what they are: a line break is a space between words.
        assert_eq!(found(r#"let a = "could\nnot\tsave";"#), ["could\nnot\tsave"]);
        assert_eq!(found(r#"let a = "\u{4FDD}\u{5B58}";"#), ["保存"]);
        // A key is still a key, even beside a shown argument.
        assert!(found(r#"button("save-draft", t!(s, "x"), dark, f)"#).is_empty());
        assert!(found(r#"text(t!(s, "chat.save")).key("title")"#).is_empty());
    }

    #[test]
    fn a_sentence_built_from_pieces_where_it_is_shown_is_a_finding() {
        assert_eq!(found(r#"text(format!("{}: {}", what, why))"#), ["{}: {}"]);
        assert_eq!(found(r#"text(format!("{}{note}", name))"#), ["{}{note}"]);
        assert!(found(r#"text(format!("{n}"))"#).is_empty(), "one value is a value");
        assert!(found(r#"el().key(format!("{}-{}", a, b))"#).is_empty(), "a key built from two ids");
    }

    #[test]
    fn what_a_user_never_reads_is_not_a_finding_but_only_where_the_literal_is() {
        assert!(found("// say \"Hello there\" to the user").is_empty());
        assert!(found("/// the \"Run now\" button").is_empty());
        assert!(found(r#"let v = value.expect("an envelope");"#).is_empty());
        assert!(found(r#"panic!("not a button");"#).is_empty());
        assert!(found(r#"assert_eq!(x, "Some words");"#).is_empty());
        assert!(found(r#"tracing::warn!("could not read");"#).is_empty());
        assert!(found(r#"#[derive(Debug)] struct A; // "x y""#).is_empty());
        assert!(found(r#"text(format!("{icon} {}", name)) // i18n-ok: an icon and a name"#).is_empty());
        assert!(found("let c = 'A'; let d = '\\n'; fn f<'a>(x: &'a str) {}").is_empty(), "chars and lifetimes");
        // The exemption is the call around the literal, not a word elsewhere on its line.
        assert_eq!(found(r#"text("Save the file").on_press(|s| s.assert_ready())"#), ["Save the file"]);
        assert_eq!(found(r#"text("Save").on_press(|s| s.x.expect(1))"#), ["Save"]);
        // A literal that holds the marker is not a marker.
        assert_eq!(found(r#"text("Hello // i18n-ok: no")"#), ["Hello // i18n-ok: no"]);
    }

    #[test]
    fn only_a_test_module_is_skipped_and_every_kind_of_literal_is_read() {
        assert_eq!(found("text(\"Before\");\n#[cfg(test)]\nmod tests { fn f() { text(\"After\"); } }"), ["Before"]);
        // `#[cfg(test)]` on anything but a module skips nothing after it.
        assert_eq!(found("#[cfg(test)]\nfn helper() {}\nfn view() { text(\"Later\"); }"), ["Later"]);
        assert_eq!(
            found("#[cfg(test)]\nmod tests { }\nfn view() { text(\"After the module\"); }"),
            ["After the module"]
        );
        assert_eq!(found("let x = r#\"Say \"hi\" now\"#;"), ["Say \"hi\" now"]);
        assert_eq!(found("let x = \"first \\\n         second\";"), ["first second"]);
        // A raw byte string with a quote inside does not hide what follows; byte and C strings
        // are not shown.
        assert_eq!(found("let a = br\"a\\\"; text(\"Hidden Sentence\");"), ["Hidden Sentence"]);
        assert!(found(r#"let a = b"Some Bytes"; let c = c"Some C";"#).is_empty());
        // Nested block comments end where they end.
        assert_eq!(found("/* a /* b */ \"Not Code\" */ text(\"Code\")"), ["Code"]);
        // The line of a finding is the line its literal starts on.
        let at = findings_in(Path::new("v.rs"), "fn f() {\n    let a = 1;\n    text(\"Two words\");\n}");
        assert_eq!(at.iter().map(|f| f.line).collect::<Vec<_>>(), [3]);
        // A `//` inside a string is not a comment.
        assert_eq!(found(r#"text("See https://example.com now")"#), ["See https://example.com now"]);
    }

    #[test]
    fn the_scan_reaches_every_folder_below_a_view_directory() {
        let root = std::env::temp_dir().join(format!("hermes-check-strings-{}", std::process::id()));
        let nested = root.join("crates/hermes-ui/src/composer");
        std::fs::create_dir_all(&nested).expect("dirs");
        std::fs::create_dir_all(root.join("crates/hermes-ui/src/tests")).expect("dirs");
        for dir in ["apps/hermes-desktop/src", "crates/hermes-model/src", "platform/native/src"] {
            std::fs::create_dir_all(root.join(dir)).expect("dirs");
        }
        std::fs::write(nested.join("field.rs"), "fn v() { text(\"Deep Sentence\"); }").expect("write");
        std::fs::write(root.join("crates/hermes-ui/src/tests/x.rs"), "fn t() { text(\"In A Test\"); }").expect("write");
        std::fs::write(root.join("crates/hermes-model/src/lib.rs"), "fn f() { Failure::new(\"not connected\"); }")
            .expect("write");
        let findings = scan(&root).expect("scans");
        let _ = std::fs::remove_dir_all(&root);
        let texts: Vec<&str> = findings.iter().map(|f| f.text.as_str()).collect();
        assert_eq!(texts, ["Deep Sentence", "not connected"]);
    }

    #[test]
    fn the_model_and_the_bridge_hand_no_english_to_a_view_as_text_from_elsewhere() {
        assert_eq!(said(r#"Err(Failure::new("not connected"))"#), ["not connected"]);
        assert_eq!(said(r#"let t = Text::raw("the turn failed");"#), ["the turn failed"]);
        assert_eq!(said(r#"Text::Raw("Saved".into())"#), ["Saved"]);
        // What came from elsewhere, a key, and the English beside a message (for logs) are fine.
        assert!(said(r#"Text::raw(message.clone())"#).is_empty());
        assert!(said(r#"Failure::said(msg!("call.dropped"), "the connection dropped")"#).is_empty());
        assert!(said(r#"Failure::new("timeout")"#).is_empty(), "a code word, not a sentence");
        // A wrapper of the same file hands its parameter on: what it is given is handed on too.
        let wrapped = r#"fn failure(message: impl Into<String>) -> Failure { Failure::new(message.into()) }
            fn f() -> Failure { failure("the probe stopped") }
            fn g(x: &str) -> Failure { Failure::new(x.to_owned()) }
            fn h() { other("not a wrapper call"); g2("x y"); }"#;
        assert_eq!(said(wrapped), ["the probe stopped"]);
        assert!(said("#[cfg(test)]\nmod tests { fn t() { Failure::new(\"boom here\"); } }").is_empty());
    }

    #[test]
    fn the_views_of_this_repository_hold_no_sentence_of_their_own() {
        let findings = scan(&workspace_root()).expect("scans");
        assert!(findings.is_empty(), "{findings:#?}");
    }
}
