//! What a paste into the message field becomes: a link becomes an `@url:` reference (the one the
//! "Add URL" dialog of Electron inserts, which the gateway resolves) instead of a wall of address
//! text. Only an explicit `http://` or `https://` link is one (`example.com` bare is too easily a
//! file name or a sentence), and none inside a code block or between backticks.
//!
//! The link is quoted with backticks (`@url:\`https://x.org/a\``), as Electron writes it
//! (`quoteRefValue`): the gateway reads a bare reference up to the first character it does not
//! know, so a link followed by `"` or `>` in the pasted text would be read with that character.
//! A link that is already a reference, or the destination of a Markdown link (`[a](https://…)`), is
//! left alone.
//!
//! A paste of more than [`hermes_model::composer::LARGE_PASTE_CHARS`] characters is not inserted at
//! all: the model turns it into an attachment.

const SCHEMES: [&str; 2] = ["https://", "http://"];

/// A link ends at white space or at a character that fences one in prose; brackets and quotes
/// fence a link, parentheses do not (an unbalanced closing one is trimmed below).
fn fences_a_link(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | '[' | ']' | '{' | '}' | '"' | '\'' | '`')
}

/// The spans of `text` where a link is prose, not code: fenced blocks (``` or ~~~, also one still
/// being written) and `inline code`.
fn code_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut fence: Option<(usize, char, usize)> = None; // (start, marker, length)
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start_matches([' ', '\t']);
        let indent = line.len() - trimmed.len();
        let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = marker.map_or(0, |m| trimmed.chars().take_while(|c| *c == m).count());
        if indent <= 3
            && run >= 3
            && let Some(m) = marker
        {
            match fence {
                None => {
                    // Backticks in a backtick fence's info string are not a fence.
                    if !(m == '`' && trimmed[run..].contains('`')) {
                        fence = Some((at, m, run));
                    }
                }
                Some((start, open, len)) if open == m && run >= len && trimmed[run..].trim().is_empty() => {
                    spans.push((start, at + line.len()));
                    fence = None;
                }
                Some(_) => {}
            }
        }
        at += line.len();
    }
    if let Some((start, ..)) = fence {
        spans.push((start, text.len()));
    }
    // Inline code, outside the fences: a run of backticks closes with a run of the same length.
    let mut i = 0;
    let bytes = text.as_bytes();
    while i < bytes.len() {
        if let Some(&(_, end)) = spans.iter().find(|(s, e)| i >= *s && i < *e) {
            i = end;
            continue;
        }
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let run = bytes[i..].iter().take_while(|b| **b == b'`').count();
        let start = i;
        i += run;
        let mut j = i;
        let mut closed = None;
        while j < bytes.len() {
            if bytes[j] == b'`' {
                let n = bytes[j..].iter().take_while(|b| **b == b'`').count();
                if n == run {
                    closed = Some(j + n);
                    break;
                }
                j += n;
            } else {
                j += 1;
            }
        }
        if let Some(end) = closed {
            spans.push((start, end));
            i = end;
        }
    }
    spans
}

/// The destinations of Markdown links (`](…)` after a `[` on the same line): parentheses pair
/// inside one, so a URL with `(b)` keeps its own, and an unclosed `](` takes the rest of the line.
fn link_destinations(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut line_start = 0;
    for line in text.split_inclusive('\n') {
        let mut from = 0;
        while let Some(i) = line[from..].find("](") {
            let at = from + i;
            from = at + 2;
            if !line[..at].contains('[') {
                continue;
            }
            let open = line_start + at + 2;
            let mut depth = 1;
            let mut end = line_start + line.trim_end_matches('\n').len();
            for (j, c) in text[open..end].char_indices() {
                depth += i32::from(c == '(') - i32::from(c == ')');
                if depth == 0 {
                    end = open + j;
                    break;
                }
            }
            spans.push((open, end));
            from = end.saturating_sub(line_start).max(from);
        }
        line_start += line.len();
    }
    spans
}

/// Where the link that starts at `start` ends: before the white space or fence, minus trailing
/// punctuation and a closing parenthesis nothing opened.
fn link_end(text: &str, start: usize) -> usize {
    let mut end = start + text[start..].find(fences_a_link).unwrap_or(text.len() - start);
    loop {
        let link = &text[start..end];
        let Some(last) = link.chars().next_back() else { break };
        let unbalanced = last == ')' && link.matches(')').count() > link.matches('(').count();
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?') || unbalanced {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    end
}

/// `text` with each link written as `@url:<link>`.
pub fn linkify(text: &str) -> String {
    let mut code = code_spans(text);
    code.extend(link_destinations(text));
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len() + 16);
    let mut at = 0;
    while at < text.len() {
        let next = SCHEMES.iter().filter_map(|s| lower[at..].find(s).map(|i| at + i)).min();
        let Some(start) = next else { break };
        let end = link_end(text, start);
        let scheme_len = SCHEMES.iter().find(|s| lower[start..].starts_with(**s)).map_or(0, |s| s.len());
        let in_code = code.iter().any(|(s, e)| start >= *s && start < *e);
        // Already a reference: `@url:https://…`, or the quoted forms `@url:\`…\``, `@url:"…"`.
        let before = &text[..start];
        let already = before.ends_with("@url:")
            || ["`", "\"", "'"].iter().any(|q| before.strip_suffix(q).is_some_and(|b| b.ends_with("@url:")));
        // A scheme with nothing after it is not a link.
        if in_code || already || end <= start + scheme_len {
            out.push_str(&text[at..(start + scheme_len).min(text.len())]);
            at = (start + scheme_len).min(text.len());
            continue;
        }
        out.push_str(&text[at..start]);
        out.push_str("@url:`"); // i18n-ok: the reference syntax the gateway reads
        out.push_str(&text[start..end]);
        out.push('`');
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::linkify;

    #[test]
    fn a_link_becomes_a_quoted_reference_where_it_stands() {
        assert_eq!(linkify("https://example.com/a?b=1"), "@url:`https://example.com/a?b=1`");
        assert_eq!(
            linkify("lihat https://example.com/a dan HTTP://B.ORG/x"),
            "lihat @url:`https://example.com/a` dan @url:`HTTP://B.ORG/x`"
        );
        // Prose punctuation after a link is not part of it; a parenthesis that closes the link is.
        assert_eq!(
            linkify("(https://x.org/a), lalu https://y.org."),
            "(@url:`https://x.org/a`), lalu @url:`https://y.org`."
        );
        assert_eq!(
            linkify("https://en.wikipedia.org/wiki/Rust_(language)"),
            "@url:`https://en.wikipedia.org/wiki/Rust_(language)`"
        );
    }

    #[test]
    fn what_surrounds_a_link_never_becomes_part_of_it() {
        // The gateway reads a bare reference up to a character it does not know: quoted, the
        // quote and the angle bracket stay outside.
        assert_eq!(linkify("\"https://x.org/a\""), "\"@url:`https://x.org/a`\"");
        assert_eq!(linkify("<https://x.org/a>"), "<@url:`https://x.org/a`>");
        assert_eq!(linkify("{\"url\": \"https://api.x.org/v1\"}"), "{\"url\": \"@url:`https://api.x.org/v1`\"}");
    }

    #[test]
    fn a_reference_already_written_and_a_markdown_link_are_left_alone() {
        for same in [
            "@url:https://x.org sudah",
            "@url:`https://x.org/a`",
            "@url:\"https://x.org/a\"",
            "[dokumen](https://x.org/a)",
            "[Rust](https://en.wikipedia.org/wiki/Rust_(language)) bagus",
            "[belum selesai](https://x.org/a",
        ] {
            assert_eq!(linkify(same), same, "{same:?}");
        }
        // A bare link beside a markdown one is still a link.
        assert_eq!(linkify("[a](https://x.org) https://y.org"), "[a](https://x.org) @url:`https://y.org`");
        // `](` with no `[` before it is not a markdown link.
        assert_eq!(linkify("a](https://x.org)"), "a](@url:`https://x.org`)");
    }

    #[test]
    fn what_is_not_a_link_is_left_alone() {
        for same in ["example.com", "ftp://x.org", "https://", "http:// kosong", "tanpa tautan"] {
            assert_eq!(linkify(same), same, "{same:?}");
        }
    }

    #[test]
    fn a_link_in_code_stays_code() {
        assert_eq!(linkify("`https://x.org/a` dan https://y.org"), "`https://x.org/a` dan @url:`https://y.org`");
        assert_eq!(linkify("``a `https://x.org` b``"), "``a `https://x.org` b``");
        let fenced = "sebelum https://a.org\n```\ncurl https://b.org\n```\nsesudah https://c.org";
        assert_eq!(
            linkify(fenced),
            "sebelum @url:`https://a.org`\n```\ncurl https://b.org\n```\nsesudah @url:`https://c.org`"
        );
        // A fence still being written protects the rest.
        assert_eq!(linkify("```sh\ncurl https://b.org"), "```sh\ncurl https://b.org");
        // An unmatched backtick is just a backtick.
        assert_eq!(linkify("a ` https://x.org"), "a ` @url:`https://x.org`");
    }

    #[test]
    fn multibyte_text_around_a_link_survives() {
        assert_eq!(linkify("日本語 https://x.org/日本 続き"), "日本語 @url:`https://x.org/日本` 続き");
    }
}
