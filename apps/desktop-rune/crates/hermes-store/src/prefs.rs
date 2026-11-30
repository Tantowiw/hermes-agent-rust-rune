//! Machine-level UI preferences (`ui-preferences.json`):
//! `{"version": 1, "generation": <id>, "revision": N, "values": {<key>: <string>}}`.
//!
//! A write merges per key (`None` deletes) and bumps `revision`. `generation` names one store's
//! lifetime: a write that finds no readable store starts a new one. A `seed` write (a client's
//! first contact with a generation) only adds keys the store lacks, so no client overwrites
//! another's values; a seed with nothing to add writes nothing. Only keys under the Desktop prefixes exist.

use crate::doc::Read;
use crate::{StoreError, invalid};
use serde_json::{Map, Value, json};

pub const PREFS_VERSION: u64 = 1;
pub const KEY_PREFIXES: &[&str] = &["hermes.desktop.", "hermes-desktop-", "hermes-onboarding-"];
pub const MAX_KEY_CHARS: usize = 256;
pub const MAX_VALUE_CHARS: usize = 256 * 1024;
pub const MAX_KEYS: usize = 512;
pub const MAX_TOTAL_CHARS: usize = 2 * 1024 * 1024;

/// What a reader sees.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub exists: bool,
    pub revision: i64,
    /// Only string values; anything else in the file is ignored.
    pub values: Map<String, Value>,
    /// Empty when the store has none yet.
    pub generation: String,
}

pub fn snapshot(read: &Read) -> Snapshot {
    let Some(doc) = read.doc() else { return Snapshot::default() };
    let values = doc
        .get("values")
        .and_then(Value::as_object)
        .map(|v| v.iter().filter(|(_, v)| v.is_string()).map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    Snapshot {
        exists: true,
        revision: read.revision(),
        values,
        generation: doc.get("generation").and_then(Value::as_str).unwrap_or_default().to_owned(),
    }
}

pub fn validate(changes: &[(String, Option<String>)]) -> Result<(), StoreError> {
    for (key, value) in changes {
        if !KEY_PREFIXES.iter().any(|p| key.starts_with(p)) || key.chars().count() > MAX_KEY_CHARS {
            return Err(invalid(format!("unsupported preference key: {key:?}")));
        }
        if value.as_ref().is_some_and(|v| v.chars().count() > MAX_VALUE_CHARS) {
            return Err(invalid(format!("unsupported value for {key}")));
        }
    }
    Ok(())
}

fn merge(current: &Map<String, Value>, changes: &[(String, Option<String>)], seed: bool) -> Map<String, Value> {
    let mut values = current.clone();
    for (key, value) in changes {
        match (seed, value) {
            (true, Some(v)) => {
                values.entry(key.clone()).or_insert_with(|| json!(v));
            }
            (true, None) => {}
            (false, None) => {
                values.remove(key);
            }
            (false, Some(v)) => {
                values.insert(key.clone(), json!(v));
            }
        }
    }
    values
}

/// The document to land for `changes`, and the snapshot after it; `None` when nothing changes
/// (the caller returns the current snapshot). `new_generation` names the store if this write
/// starts one.
pub fn plan_write(
    read: &Read,
    changes: &[(String, Option<String>)],
    seed: bool,
    new_generation: &str,
) -> Result<Option<(Value, Snapshot)>, StoreError> {
    validate(changes)?;
    let current = snapshot(read);
    let values = merge(&current.values, changes, seed);
    let total: usize =
        values.iter().map(|(k, v)| k.chars().count() + v.as_str().map_or(0, |s| s.chars().count())).sum();
    if values.len() > MAX_KEYS || total > MAX_TOTAL_CHARS {
        return Err(invalid("preferences store is full"));
    }
    if values == current.values && (current.exists || values.is_empty()) {
        return Ok(None);
    }
    let revision = current.revision + 1;
    let generation = if current.generation.is_empty() { new_generation.to_owned() } else { current.generation };
    let doc = json!({"version": PREFS_VERSION, "generation": generation, "revision": revision, "values": values});
    Ok(Some((doc, Snapshot { exists: true, revision, values, generation })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(k: &str, v: Option<&str>) -> (String, Option<String>) {
        (k.to_owned(), v.map(str::to_owned))
    }

    #[test]
    fn a_seed_only_fills_what_the_store_lacks() {
        let read = Read::parse(
            br#"{"version": 1, "generation": "g1", "revision": 3,
            "values": {"hermes.desktop.theme": "dark", "hermes.desktop.n": 5}}"#,
        );
        let changes = [change("hermes.desktop.theme", Some("light")), change("hermes.desktop.font", Some("14"))];
        let (doc, snap) = plan_write(&read, &changes, true, "new").expect("ok").expect("changed");
        assert_eq!(doc["values"]["hermes.desktop.theme"], "dark", "seed never overwrites");
        assert_eq!(doc["values"]["hermes.desktop.font"], "14");
        assert_eq!((snap.revision, snap.generation.as_str()), (4, "g1"));
        assert!(doc["values"].get("hermes.desktop.n").is_none(), "non-string values are not preferences");
    }

    #[test]
    fn a_seed_creates_no_store_and_a_write_starts_a_generation() {
        assert_eq!(plan_write(&Read::Missing, &[change("hermes.desktop.x", None)], true, "g").expect("ok"), None);
        let (doc, _) = plan_write(&Read::Corrupt, &[change("hermes.desktop.x", Some("1"))], false, "g2")
            .expect("ok")
            .expect("changed");
        assert_eq!((doc["generation"].as_str(), doc["revision"].as_i64()), (Some("g2"), Some(1)));
        assert!(plan_write(&Read::Missing, &[change("other.key", Some("1"))], false, "g").is_err());
    }
}
