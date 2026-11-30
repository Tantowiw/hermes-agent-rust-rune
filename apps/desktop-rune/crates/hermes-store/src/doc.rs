//! A store file's bytes in, the document a write lands out.
//!
//! Every writer follows the same reading rules: only a missing file is "no store"; an unparseable
//! one (or one that is not a JSON object) is corrupt, which the next write keeps aside as
//! `<file>.corrupt-<ms>` before replacing it; any other read failure refuses the write (the driver
//! reports it as [`crate::StoreError::Busy`]), since merging over an unread file would drop data.

use serde_json::{Map, Value};

/// What a store file held.
#[derive(Clone, Debug, PartialEq)]
pub enum Read {
    /// No file.
    Missing,
    /// A file that is not a JSON object: no store, and kept aside on the next write.
    Corrupt,
    Doc(Map<String, Value>),
}

impl Read {
    /// Parse a file's bytes (a leading BOM is allowed, as Windows editors write one).
    ///
    /// "Corrupt" must mean what it means to the other writers, or this client would replace a store
    /// they read fine. `JSON.parse` and Python's `json` accept an unpaired surrogate escape (Electron
    /// writes one when it cuts a label inside an emoji); `serde_json` does not, so such escapes read
    /// as U+FFFD here.
    pub fn parse(bytes: &[u8]) -> Read {
        let Ok(text) = std::str::from_utf8(bytes) else { return Read::Corrupt };
        let text = text.trim_start_matches('\u{feff}');
        let parsed = serde_json::from_str::<Value>(text).or_else(|e| match replace_lone_surrogates(text) {
            Some(fixed) => serde_json::from_str::<Value>(&fixed),
            None => Err(e),
        });
        match parsed {
            Ok(Value::Object(doc)) => Read::Doc(doc),
            _ => Read::Corrupt,
        }
    }

    /// The document's `version`, when it is an integer.
    pub fn version(&self) -> Option<u64> {
        self.doc().and_then(|d| d.get("version")).and_then(Value::as_u64)
    }

    /// Refuse to rewrite a document a newer Hermes wrote: rewriting it at `max` would drop what
    /// that version added.
    pub fn check_version(&self, max: u64, what: &str) -> Result<(), crate::StoreError> {
        match self.version() {
            Some(v) if v > max => Err(crate::invalid(format!(
                "The {what} store was written by a newer Hermes (version {v}); update this app to change it."
            ))),
            _ => Ok(()),
        }
    }

    pub fn doc(&self) -> Option<&Map<String, Value>> {
        match self {
            Read::Doc(doc) => Some(doc),
            _ => None,
        }
    }

    pub fn is_corrupt(&self) -> bool {
        matches!(self, Read::Corrupt)
    }

    /// The document as a value (`None` without one), for the normalizers.
    pub fn value(&self) -> Option<Value> {
        self.doc().map(|d| Value::Object(d.clone()))
    }

    /// The document's `revision` counter; 0 when absent or not an integer.
    pub fn revision(&self) -> i64 {
        self.doc().and_then(|d| d.get("revision")).and_then(Value::as_i64).unwrap_or(0)
    }
}

/// The bytes a writer lands: two-space JSON and a newline, as Electron writes it.
pub fn to_bytes(doc: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(doc).expect("a JSON value always serializes");
    bytes.push(b'\n');
    bytes
}

/// The next registry document, or `None` when `updated` changes nothing on an existing file.
///
/// Keys this client does not own (`importedFrom`, `importNotices`, `quarantinedOverflow`, and any a
/// newer writer adds) are carried over; the registry keys come from `updated`.
pub fn next_registry_doc(read: &Read, current: &Value, updated: &Value) -> Option<(i64, Value)> {
    if updated == current && read.doc().is_some() {
        return None;
    }
    let revision = read.revision() + 1;
    let mut out = Map::new();
    out.insert("version".into(), Value::from(crate::registry::REGISTRY_VERSION));
    out.insert("revision".into(), Value::from(revision));
    if let Some(doc) = read.doc() {
        for (k, v) in doc {
            if k != "version" && k != "revision" && !crate::registry::REGISTRY_KEYS.contains(&k.as_str()) {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    for k in crate::registry::REGISTRY_KEYS {
        if let Some(v) = updated.get(*k) {
            out.insert((*k).to_owned(), v.clone());
        }
    }
    Some((revision, Value::Object(out)))
}

fn hex4(s: &str) -> Option<u32> {
    s.get(..4).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit())).and_then(|h| u32::from_str_radix(h, 16).ok())
}

/// `text` with every `\\uD800`-`\\uDFFF` escape that is not half of a pair replaced by `\\uFFFD`;
/// `None` when it has none.
fn replace_lone_surrogates(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let esc = &rest[at..];
        let Some(code) = esc.strip_prefix("\\u").and_then(hex4) else {
            // Any other escape (including `\\\\`) is two characters: copy them as they are.
            let len = esc.chars().take(2).map(char::len_utf8).sum::<usize>();
            out.push_str(&esc[..len]);
            rest = &esc[len..];
            continue;
        };
        let paired_low = esc[6..].strip_prefix("\\u").and_then(hex4).filter(|c| (0xDC00..=0xDFFF).contains(c));
        match code {
            0xD800..=0xDBFF if paired_low.is_some() => {
                out.push_str(&esc[..12]);
                rest = &esc[12..];
            }
            0xD800..=0xDFFF => {
                out.push_str("\\uFFFD");
                changed = true;
                rest = &esc[6..];
            }
            _ => {
                out.push_str(&esc[..6]);
                rest = &esc[6..];
            }
        }
    }
    out.push_str(rest);
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_objects_are_documents() {
        assert!(matches!(Read::parse(b"\xef\xbb\xbf{\"revision\": 4}"), Read::Doc(_)));
        assert_eq!(Read::parse(b"{\"revision\": 4}").revision(), 4);
        assert_eq!(Read::parse(b"{\"revision\": true}").revision(), 0);
        assert!(Read::parse(b"[1]").is_corrupt());
        assert!(Read::parse(b"{trunc").is_corrupt());
        assert!(Read::parse(b"\xff\xfe").is_corrupt());
    }

    #[test]
    fn a_label_electron_cut_inside_an_emoji_is_still_a_document() {
        let read = Read::parse(br#"{"connections": [{"label": "Living room \ud83c", "x": "\\ud83c \ud83d\ude00"}]}"#);
        let doc = read.doc().expect("not corrupt");
        assert_eq!(doc["connections"][0]["label"], "Living room \u{fffd}");
        assert_eq!(
            doc["connections"][0]["x"], "\\ud83c \u{1f600}",
            "an escaped backslash and a real pair are untouched"
        );
        assert!(Read::parse(br#"{"a": "\ud83c"#).is_corrupt(), "still truncated");
    }

    #[test]
    fn a_newer_store_is_not_rewritten() {
        assert!(Read::parse(br#"{"version": 3}"#).check_version(2, "x").is_err());
        assert!(Read::parse(br#"{"version": 2}"#).check_version(2, "x").is_ok());
        assert!(Read::Missing.check_version(2, "x").is_ok());
    }

    #[test]
    fn a_registry_write_carries_keys_it_does_not_own() {
        let read = Read::parse(
            br#"{"version": 2, "revision": 7, "importedFrom": ["/x"], "futureKey": 1,
            "connections": [], "quarantined": [{"reason": "r", "entry": {}}]}"#,
        );
        let current = crate::registry::normalize(read.value().as_ref());
        let updated = crate::registry::set_launch_mode(&current, "last-used").expect("mode");
        let (revision, doc) = next_registry_doc(&read, &current, &updated).expect("changed");
        assert_eq!(revision, 8);
        assert_eq!(doc["importedFrom"], json!(["/x"]));
        assert_eq!(doc["futureKey"], 1);
        assert_eq!(doc["launchMode"], "last-used");
        assert_eq!(doc["quarantined"][0]["reason"], "r");
        assert_eq!(next_registry_doc(&read, &current, &current), None);
        assert!(next_registry_doc(&Read::Missing, &current, &current).is_some(), "a missing file is created");
    }
}
