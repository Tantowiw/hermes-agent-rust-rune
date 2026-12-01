//! The saved-gateways registry (Electron `connection-registry.ts`, v2): `normalizeRegistry` and the
//! operations on a normalized registry.
//!
//! A normalized registry has exactly one `local` entry, unique labels (suffixed, never dropped),
//! `primary` and `lastUsed` naming entries, and malformed entries kept in `quarantined` as user
//! data rather than lost.

use crate::address::{host_label_from_base_url, normalize_remote_headers, normalize_ssh_config};
use crate::js::{falsy, str_of, trimmed};
use crate::{StoreError, invalid};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub const REGISTRY_VERSION: u64 = 2;
pub const LOCAL_CONNECTION_ID: &str = "local";
/// The name both apps give the local gateway's entry when the file has none: a client shows it in
/// its own language (a name the user changed is shown as written).
pub const LOCAL_DEFAULT_LABEL: &str = "This device";
pub const QUARANTINE_CAP: usize = 20;
pub const LABEL_MAX: usize = 64;
pub const KINDS: &[&str] = &["local", "remote", "cloud", "ssh"];

/// The registry keys a store document carries (beside `revision` and carried keys).
pub const REGISTRY_KEYS: &[&str] = &["version", "primary", "launchMode", "lastUsed", "connections", "quarantined"];

/// The key two names collide on (Electron compares them trimmed and case-folded).
pub fn label_key(label: &str) -> String {
    label.trim().to_lowercase()
}

fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `uniqueLabel`: the label, or `"<label> 2"`, `"<label> 3"`, ... when taken.
pub(crate) fn unique_label(candidate: &str, taken: &HashSet<String>) -> String {
    let base = take_chars(candidate.trim(), LABEL_MAX - 4);
    if !taken.contains(&label_key(&base)) {
        return base;
    }
    let mut n: u64 = 2;
    loop {
        let label = format!("{base} {n}");
        if !taken.contains(&label_key(&label)) {
            return label;
        }
        n += 1;
    }
}

fn label_slug(label: &str) -> String {
    let lower = label.trim().to_lowercase();
    let mut slug = String::new();
    let mut gap = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !slug.is_empty() {
                slug.push('-');
            }
            gap = false;
            slug.push(c);
        } else {
            gap = true;
        }
    }
    // Cut after joining, as `.strip('-')[:48]` does: the cut may end on a dash.
    let slug = take_chars(&slug, 48);
    if slug.is_empty() { "connection".into() } else { slug }
}

/// `connectionIdForLabel`: a slug of the label not yet taken (and never `local`).
pub(crate) fn connection_id_for_label<'a>(label: &str, taken: impl IntoIterator<Item = &'a str>) -> String {
    let used: HashSet<&str> = taken.into_iter().collect();
    let base = label_slug(label);
    if !used.contains(base.as_str()) && base != LOCAL_CONNECTION_ID {
        return base;
    }
    let mut n: u64 = 2;
    loop {
        let id = format!("{base}-{n}");
        if !used.contains(id.as_str()) && id != LOCAL_CONNECTION_ID {
            return id;
        }
        n += 1;
    }
}

/// `storedAuthMode`: a cloud entry without a token signs in with OAuth.
pub(crate) fn stored_auth_mode(kind: &str, auth_mode: Option<&Value>, token: Option<&Value>) -> &'static str {
    if kind == "cloud" && falsy(token) {
        return "oauth";
    }
    if auth_mode.and_then(Value::as_str) == Some("oauth") { "oauth" } else { "token" }
}

fn local_entry(label: &str) -> Value {
    json!({"id": LOCAL_CONNECTION_ID, "kind": "local", "label": label})
}

#[derive(Default)]
struct Normalizer {
    labels: HashSet<String>,
    ids: HashSet<String>,
    connections: Vec<Value>,
    quarantined: Vec<Value>,
}

impl Normalizer {
    fn quarantine(&mut self, reason: &str, entry: Value) {
        if self.quarantined.len() < QUARANTINE_CAP {
            self.quarantined.push(json!({"reason": reason, "entry": entry}));
        }
    }

    fn add(&mut self, item: &Value) {
        if falsy(Some(item)) {
            return; // null / false / "" / 0 carry no user data
        }
        match item {
            // A JS array is an object without a kind.
            Value::Array(_) => self.quarantine("entry-unrecognized-kind", item.clone()),
            Value::Object(entry) => self.add_entry(entry),
            _ => self.quarantine("entry-malformed", item.clone()),
        }
    }

    fn add_entry(&mut self, entry: &Map<String, Value>) {
        let Some(kind) = entry.get("kind").and_then(Value::as_str).filter(|k| KINDS.contains(k)) else {
            self.quarantine("entry-unrecognized-kind", Value::Object(entry.clone()));
            return;
        };
        let mut label = trimmed(entry.get("label"));
        if label.is_empty() {
            label = if kind == "ssh" {
                if falsy(entry.get("host")) { "ssh".into() } else { str_of(entry.get("host")) }
            } else {
                host_label_from_base_url(&str_of(entry.get("url"))).unwrap_or_else(|| kind.to_owned())
            };
        }
        let label = unique_label(&label, &self.labels);
        let mut id = if kind == "local" { LOCAL_CONNECTION_ID.to_owned() } else { trimmed(entry.get("id")) };
        if id.is_empty() || (self.ids.contains(&id) && kind != "local") {
            id = connection_id_for_label(&label, self.ids.iter().map(String::as_str));
        }
        if self.ids.contains(&id) {
            return; // a second local entry
        }
        self.labels.insert(label_key(&label));
        self.ids.insert(id.clone());
        let mut clean = Map::new();
        clean.insert("id".into(), json!(id));
        clean.insert("kind".into(), json!(kind));
        clean.insert("label".into(), json!(label));
        let failed = match kind {
            "remote" | "cloud" => clean_remote(&mut clean, entry, kind),
            "ssh" => clean_ssh(&mut clean, entry),
            _ => None,
        };
        match failed {
            Some(reason) => self.quarantine(reason, Value::Object(entry.clone())),
            None => self.connections.push(Value::Object(clean)),
        }
    }
}

fn clean_remote(clean: &mut Map<String, Value>, entry: &Map<String, Value>, kind: &str) -> Option<&'static str> {
    let url = trimmed(entry.get("url"));
    if url.is_empty() {
        return Some("entry-missing-url");
    }
    clean.insert("url".into(), json!(url));
    clean.insert("authMode".into(), json!(stored_auth_mode(kind, entry.get("authMode"), entry.get("token"))));
    if let Some(token) = entry.get("token") {
        clean.insert("token".into(), token.clone());
    }
    let headers = normalize_remote_headers(entry.get("headers"));
    if !headers.is_empty() {
        clean.insert("headers".into(), Value::Object(headers));
    }
    if kind == "cloud" {
        for field in ["name", "org"] {
            let value = trimmed(entry.get(field));
            if !value.is_empty() {
                clean.insert(field.into(), json!(value));
            }
        }
    }
    None
}

fn clean_ssh(clean: &mut Map<String, Value>, entry: &Map<String, Value>) -> Option<&'static str> {
    let mut as_ssh = entry.clone();
    as_ssh.insert("mode".into(), json!("ssh"));
    let Some(ssh) = normalize_ssh_config(&as_ssh) else { return Some("entry-missing-ssh-host") };
    clean.extend(ssh.into_iter().filter(|(k, _)| k != "mode"));
    if let Some(token) = entry.get("token") {
        clean.insert("token".into(), token.clone());
    }
    None
}

/// `normalizeRegistry`: any parsed document (or nothing) to a normalized registry.
pub fn normalize(raw: Option<&Value>) -> Value {
    let empty = Map::new();
    let parsed = raw.and_then(Value::as_object).unwrap_or(&empty);
    let mut norm = Normalizer::default();
    if let Some(Value::Array(prior)) = parsed.get("quarantined") {
        for item in prior {
            if let Some(entry) = item.as_object().and_then(|q| q.get("entry")) {
                let reason = str_of(item.get("reason"));
                norm.quarantine(if reason.is_empty() { "unknown" } else { &reason }, entry.clone());
            }
        }
    }
    if let Some(Value::Array(items)) = parsed.get("connections") {
        for item in items {
            norm.add(item);
        }
    }
    let mut connections = norm.connections;
    if !connections.iter().any(|c| c["kind"] == "local") {
        connections.insert(0, local_entry(LOCAL_DEFAULT_LABEL));
    }
    let ids: HashSet<&str> = connections.iter().filter_map(|c| c["id"].as_str()).collect();
    let stored_primary = trimmed(parsed.get("primary"));
    let primary = if ids.contains(stored_primary.as_str()) { stored_primary } else { LOCAL_CONNECTION_ID.into() };
    let stored_last = trimmed(parsed.get("lastUsed"));
    let last_used = if ids.contains(stored_last.as_str()) { stored_last } else { primary.clone() };
    let launch_mode =
        if parsed.get("launchMode").and_then(Value::as_str) == Some("last-used") { "last-used" } else { "primary" };
    let mut out = Map::new();
    out.insert("version".into(), json!(REGISTRY_VERSION));
    out.insert("primary".into(), json!(primary));
    out.insert("launchMode".into(), json!(launch_mode));
    out.insert("lastUsed".into(), json!(last_used));
    out.insert("connections".into(), Value::Array(connections));
    if !norm.quarantined.is_empty() {
        out.insert("quarantined".into(), Value::Array(norm.quarantined));
    }
    Value::Object(out)
}

/// The entries of a normalized registry.
pub fn connections(registry: &Value) -> &[Value] {
    registry["connections"].as_array().map_or(&[], Vec::as_slice)
}

/// The entry with `id`.
pub fn find<'a>(registry: &'a Value, id: &str) -> Option<&'a Value> {
    connections(registry).iter().find(|c| c["id"] == id)
}

fn require<'a>(registry: &'a Value, id: &str) -> Result<&'a Value, StoreError> {
    find(registry, id).ok_or_else(|| StoreError::NoSuchConnection(id.to_owned()))
}

fn with(registry: &Value, key: &str, value: Value) -> Value {
    let mut out = registry.clone();
    out[key] = value;
    out
}

/// Insert `entry`, or replace the entry with its id in place.
pub fn upsert(registry: &Value, entry: Value) -> Value {
    let mut list = connections(registry).to_vec();
    match list.iter_mut().find(|c| c["id"] == entry["id"]) {
        Some(slot) => *slot = entry,
        None => list.push(entry),
    }
    with(registry, "connections", Value::Array(list))
}

/// Remove an entry; `primary` / `lastUsed` that named it fall back. The local entry stays.
pub fn remove(registry: &Value, id: &str) -> Result<Value, StoreError> {
    let Some(target) = find(registry, id) else { return Ok(registry.clone()) };
    if target["kind"] == "local" {
        return Err(invalid("The local connection cannot be removed."));
    }
    let primary = if registry["primary"] == id { json!(LOCAL_CONNECTION_ID) } else { registry["primary"].clone() };
    let last_used = if registry["lastUsed"] == id { primary.clone() } else { registry["lastUsed"].clone() };
    let list: Vec<Value> = connections(registry).iter().filter(|c| c["id"] != id).cloned().collect();
    let out = with(registry, "primary", primary);
    let out = with(&out, "lastUsed", last_used);
    Ok(with(&out, "connections", Value::Array(list)))
}

pub fn set_primary(registry: &Value, id: &str) -> Result<Value, StoreError> {
    require(registry, id)?;
    Ok(with(registry, "primary", json!(id)))
}

pub fn set_last_used(registry: &Value, id: &str) -> Result<Value, StoreError> {
    require(registry, id)?;
    Ok(with(registry, "lastUsed", json!(id)))
}

/// `"primary"` or `"last-used"`: which connection the app opens on launch.
pub fn set_launch_mode(registry: &Value, mode: &str) -> Result<Value, StoreError> {
    if mode != "last-used" && mode != "primary" {
        return Err(invalid(format!("Unknown connection launch mode \"{mode}\".")));
    }
    Ok(with(registry, "launchMode", json!(mode)))
}

/// Ids whose OAuth sign-in no longer belongs to them after `before` → `after`: removed, or
/// re-pointed (`url` / `authMode` changed).
pub fn signed_in_ids_gone(before: &Value, after: &Value) -> Vec<String> {
    connections(before)
        .iter()
        .filter(|c| match find(after, c["id"].as_str().unwrap_or_default()) {
            None => true,
            Some(now) => ["url", "authMode"].iter().any(|k| c.get(k) != now.get(k)),
        })
        .filter_map(|c| c["id"].as_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_unique_labels() {
        assert_eq!(label_slug("  My Home-Lab!! "), "my-home-lab");
        assert_eq!(label_slug("!!!"), "connection");
        assert_eq!(connection_id_for_label("Local", ["x"]), "local-2");
        let taken: HashSet<String> = ["box".to_owned(), "box 2".to_owned()].into();
        assert_eq!(unique_label("Box", &taken), "Box 3");
    }

    #[test]
    fn removing_the_primary_falls_back_to_local() {
        let reg = normalize(Some(&json!({"primary": "a", "lastUsed": "a", "connections": [
            {"id": "a", "kind": "remote", "label": "A", "url": "http://a"}]})));
        let out = remove(&reg, "a").expect("removed");
        assert_eq!((out["primary"].as_str(), out["lastUsed"].as_str()), (Some("local"), Some("local")));
        assert!(remove(&reg, "local").is_err());
        assert_eq!(signed_in_ids_gone(&reg, &out), ["a"]);
    }
}
