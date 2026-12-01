//! `cargo xtask check-strings`: every sentence a view shows comes from the catalog.
//!
//! A string literal in a view (`crates/hermes-ui/src`, and the app's wiring in
//! `apps/hermes-desktop/src`) that reads like text for a person (it has a space, or a capital
//! letter) is a finding: it belongs in `crates/hermes-text/i18n/` and is asked for with `t!`,
//! `tf!`, `tn!` or `msg!`. Keys, roles and identifiers (`"session-rows"`, `"alert"`,
//! `"composer.send"`) have neither, so they pass. A literal that must stay (a glyph beside a name,
//! an `expect` message nobody sees) is marked with `// i18n-ok: <why>` on its line.
//!
//! Not scanned: tests, fixture scenes (`tests.rs`, `scenes.rs`), and everything from the first
//! `#[cfg(test)]` of a file. Lines of `expect(`, `panic!`, `unreachable!`, `assert*!`, `tracing`
//! macros and comments are not user text either.

use crate::portable::workspace_root;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Directories whose `.rs` files are views.
const VIEW_DIRS: &[&str] = &["crates/hermes-ui/src", "apps/hermes-desktop/src"];
/// Files in them that hold fixtures, not views.
const SKIP_FILES: &[&str] = &["tests.rs", "scenes.rs"];

pub(crate) fn check_strings() -> ExitCode {
    let root = workspace_root();
    match scan(&root) {
        Ok(findings) if findings.is_empty() => {
            println!("check-strings: ok (no view holds a sentence of its own)");
            ExitCode::SUCCESS
        }
        Ok(findings) => {
            println!("check-strings: FAILED: {} sentence(s) outside the catalog:", findings.len());
            for f in &findings {
                println!("  {}:{}: {:?}", f.file.display(), f.line, f.text);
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
}

fn scan(root: &Path) -> Result<Vec<Finding>, String> {
    let mut findings = Vec::new();
    for dir in VIEW_DIRS {
        let entries = std::fs::read_dir(root.join(dir)).map_err(|e| format!("cannot read {dir}: {e}"))?;
        let mut files: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        files.sort();
        for path in files {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if !name.ends_with(".rs") || SKIP_FILES.contains(&name) {
                continue;
            }
            let source = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let shown = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            findings.extend(findings_in(&shown, &source));
        }
    }
    Ok(findings)
}

/// The sentences in one file's source, up to its test module.
fn findings_in(file: &Path, source: &str) -> Vec<Finding> {
    let end = source.lines().position(|l| l.trim() == "#[cfg(test)]").unwrap_or(usize::MAX);
    let lines: Vec<&str> = source.lines().collect();
    literals(source)
        .into_iter()
        .filter(|(line, _)| *line <= end)
        .filter(|(line, text)| reads_like_text(text) && !exempt(lines.get(line - 1).copied().unwrap_or_default()))
        .map(|(line, text)| Finding { file: file.to_path_buf(), line, text })
        .collect()
}

/// A literal a person would read: it has a letter or digit, and a space or a capital letter (a lone
/// space is a separator, not a sentence).
fn reads_like_text(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric) && text.chars().any(|c| c.is_whitespace() || c.is_ascii_uppercase())
}

/// Lines whose literals are not for a user.
fn exempt(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("//")
        || trimmed.starts_with("#[")
        || trimmed.starts_with("use ")
        || line.contains("i18n-ok")
        || [
            "expect(",
            "env!(",
            "panic!(",
            "unreachable!",
            "assert",
            "tracing::",
            "debug!(",
            "info!(",
            "warn!(",
            "error!(",
        ]
        .iter()
        .any(|m| line.contains(m))
}

/// The string literals of Rust source with the line each starts on, without comments, char
/// literals and lifetimes; a `{{...}}` in a format string is kept as written.
fn literals(source: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = source.chars().collect();
    let (mut out, mut i, mut line) = (Vec::new(), 0, 1);
    while i < chars.len() {
        match chars[i] {
            '\n' => {
                line += 1;
                i += 1;
            }
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    line += usize::from(chars[i] == '\n');
                    i += 1;
                }
                i += 2;
            }
            'r' if matches!(chars.get(i + 1), Some('"' | '#')) && !prev_is_ident(&chars, i) => {
                let hashes = chars[i + 1..].iter().take_while(|c| **c == '#').count();
                if chars.get(i + 1 + hashes) == Some(&'"') {
                    let start_line = line;
                    i += hashes + 2;
                    let mut text = String::new();
                    while i < chars.len() {
                        if chars[i] == '"' && chars[i + 1..].iter().take(hashes).all(|c| *c == '#') {
                            i += 1 + hashes;
                            break;
                        }
                        line += usize::from(chars[i] == '\n');
                        text.push(chars[i]);
                        i += 1;
                    }
                    out.push((start_line, text));
                } else {
                    i += 1;
                }
            }
            '"' => {
                let start_line = line;
                i += 1;
                let mut text = String::new();
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        // A line continuation swallows the break and the next line's indent.
                        if chars[i + 1] == '\n' {
                            line += 1;
                            i += 2;
                            while i < chars.len() && chars[i].is_whitespace() {
                                line += usize::from(chars[i] == '\n');
                                i += 1;
                            }
                            continue;
                        }
                        text.push(chars[i + 1]);
                        i += 2;
                        continue;
                    }
                    line += usize::from(chars[i] == '\n');
                    text.push(chars[i]);
                    i += 1;
                }
                i += 1;
                out.push((start_line, text));
            }
            '\'' => {
                // A char literal (`'x'`, `'\n'`) or a lifetime: skip either without reading a string.
                if chars.get(i + 1) == Some(&'\\') {
                    i += 2;
                    while i < chars.len() && chars[i] != '\'' {
                        i += 1;
                    }
                    i += 1;
                } else if chars.get(i + 2) == Some(&'\'') {
                    i += 3;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out
}

fn prev_is_ident(chars: &[char], i: usize) -> bool {
    i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(source: &str) -> Vec<String> {
        findings_in(Path::new("view.rs"), source).into_iter().map(|f| f.text).collect()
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
    fn what_a_user_never_reads_is_not_a_finding() {
        assert!(found("// say \"Hello there\" to the user").is_empty());
        assert!(found("/// the \"Run now\" button").is_empty());
        assert!(found(r#"let v = value.expect("an envelope");"#).is_empty());
        assert!(found(r#"panic!("not a button");"#).is_empty());
        assert!(found(r#"assert_eq!(x, "Some words");"#).is_empty());
        assert!(found(r#"tracing::warn!("could not read");"#).is_empty());
        assert!(found(r#"#[derive(Debug)] struct A; // "x y""#).is_empty());
        assert!(found(r#"text(format!("{icon} {}", name)) // i18n-ok: an icon and a name"#).is_empty());
        assert!(found("let c = 'A'; let d = '\\n'; fn f<'a>(x: &'a str) {}").is_empty(), "chars and lifetimes");
    }

    #[test]
    fn nothing_after_the_test_module_starts_counts_and_raw_and_multiline_strings_are_read() {
        assert_eq!(found("text(\"Before\");\n#[cfg(test)]\nmod tests { fn f() { text(\"After\"); } }"), ["Before"]);
        assert_eq!(found("let x = r#\"Say \"hi\" now\"#;"), ["Say \"hi\" now"]);
        assert_eq!(found("let x = \"first \\\n         second\";"), ["first second"]);
        // The line of a finding is the line its literal starts on.
        let at = findings_in(Path::new("v.rs"), "fn f() {\n    let a = 1;\n    text(\"Two words\");\n}");
        assert_eq!(at.iter().map(|f| f.line).collect::<Vec<_>>(), [3]);
        // A `//` inside a string is not a comment.
        assert_eq!(found(r#"text("See https://example.com now")"#), ["See https://example.com now"]);
    }

    #[test]
    fn the_views_of_this_repository_hold_no_sentence_of_their_own() {
        let findings = scan(&workspace_root()).expect("scans");
        assert!(findings.is_empty(), "{findings:#?}");
    }
}
