//! One saved connection: validating a save (`normalizeConnectionInput` after
//! `mergeConnectionInput`), its secrets, and the public view that never carries one.
//!
//! Secrets are `{"encoding": "plain", "value": ...}` envelopes. A `safeStorage` envelope (one
//! Electron could not decrypt when it imported its old store) is kept verbatim, reads as unset
//! here, and Electron converts it on its next write once its keychain answers.

use crate::address::{
    normalize_remote_base_url, normalize_remote_headers, normalize_ssh_config, sanitize_header_value,
};
use crate::js::{falsy, str_of, trimmed};
use crate::registry::{
    LABEL_MAX, LOCAL_CONNECTION_ID, connection_id_for_label, connections, label_key, stored_auth_mode, upsert,
};
use crate::{StoreError, invalid};
use serde_json::{Map, Value, json};

fn duplicate(message: String, existing: &Value) -> StoreError {
    StoreError::Duplicate { message, label: existing["label"].as_str().unwrap_or_default().to_owned() }
}

fn check_label(label: &str, input_id: Option<&Value>, registry: &Value) -> Result<(), StoreError> {
    if label.is_empty() {
        return Err(invalid(
            "Every connection needs a name. Give this instance a device name (e.g. \"Homelab\", \"Work laptop\").",
        ));
    }
    if label.chars().count() > LABEL_MAX {
        return Err(invalid(format!("Connection name is too long (max {LABEL_MAX} characters).")));
    }
    let key = label_key(label);
    for c in connections(registry) {
        if label_key(c["label"].as_str().unwrap_or_default()) == key && Some(&c["id"]) != input_id {
            let message = format!(
                "A connection named \"{}\" already exists. Connection names must be unique.",
                c["label"].as_str().unwrap_or_default()
            );
            return Err(duplicate(message, c));
        }
    }
    Ok(())
}

fn url_key(value: &str) -> String {
    value.trim().trim_end_matches('/').to_lowercase()
}

fn ssh_key(c: &Map<String, Value>) -> String {
    let lower = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default().to_lowercase();
    let port = c.get("port").filter(|p| !falsy(Some(p))).map_or_else(|| "22".to_owned(), crate::js::string);
    let profile = c.get("remoteProfile").and_then(Value::as_str).unwrap_or_default().trim().to_owned();
    format!("{}@{}:{port}::{profile}", lower("user"), lower("host"))
}

fn ssh_input(data: &Map<String, Value>, id: &Value, label: &str, registry: &Value) -> Result<Value, StoreError> {
    let mut source = Map::new();
    source.insert("mode".into(), json!("ssh"));
    for k in ["host", "user", "port", "keyPath", "remoteHermesPath", "remoteProfile"] {
        source.insert(k.into(), data.get(k).cloned().unwrap_or(Value::Null));
    }
    let mut fields = normalize_ssh_config(&source).ok_or_else(|| invalid("SSH connections need a host."))?;
    fields.remove("mode");
    for c in connections(registry) {
        if c["kind"] == "ssh"
            && &c["id"] != id
            && let Some(obj) = c.as_object()
            && ssh_key(obj) == ssh_key(&fields)
        {
            let message = format!(
                "A connection to this SSH host already exists (\"{}\").",
                c["label"].as_str().unwrap_or_default()
            );
            return Err(duplicate(message, c));
        }
    }
    let mut entry = Map::new();
    entry.insert("id".into(), id.clone());
    entry.insert("kind".into(), json!("ssh"));
    entry.insert("label".into(), json!(label));
    entry.extend(fields);
    if let Some(token) = data.get("token") {
        entry.insert("token".into(), token.clone());
    }
    Ok(Value::Object(entry))
}

fn remote_input(
    data: &Map<String, Value>,
    id: &Value,
    kind: &str,
    label: &str,
    registry: &Value,
) -> Result<Value, StoreError> {
    let url = normalize_remote_base_url(data.get("url"))?;
    for c in connections(registry) {
        let remote_like = c["kind"] == "remote" || c["kind"] == "cloud";
        if remote_like && &c["id"] != id && url_key(c["url"].as_str().unwrap_or_default()) == url_key(&url) {
            let message = format!(
                "A connection to this gateway URL already exists (\"{}\").",
                c["label"].as_str().unwrap_or_default()
            );
            return Err(duplicate(message, c));
        }
    }
    let auth_mode = stored_auth_mode(kind, data.get("authMode"), None);
    let mut entry = Map::new();
    entry.insert("id".into(), id.clone());
    entry.insert("kind".into(), json!(kind));
    entry.insert("label".into(), json!(label));
    entry.insert("url".into(), json!(url));
    entry.insert("authMode".into(), json!(auth_mode));
    if let Some(token) = data.get("token")
        && kind == "remote"
        && auth_mode == "token"
    {
        entry.insert("token".into(), token.clone());
    }
    if data.contains_key("headers") {
        let headers = normalize_remote_headers(data.get("headers"));
        if !headers.is_empty() {
            entry.insert("headers".into(), Value::Object(headers));
        }
    }
    if kind == "cloud" {
        for field in ["name", "org"] {
            let value = trimmed(data.get(field));
            if !value.is_empty() {
                entry.insert(field.into(), json!(value));
            }
        }
    }
    Ok(Value::Object(entry))
}

/// `normalizeConnectionInput`: validate a save payload into a registry entry. A key absent from
/// `data` is TypeScript's `undefined`.
pub fn normalize_input(data: &Map<String, Value>, registry: &Value) -> Result<Value, StoreError> {
    let label = trimmed(data.get("label"));
    let input_id = data.get("id").filter(|v| !falsy(Some(v)));
    check_label(&label, input_id, registry)?;
    let kind = data.get("kind");
    if kind.and_then(Value::as_str) == Some("local") {
        return Ok(json!({"id": LOCAL_CONNECTION_ID, "kind": "local", "label": label}));
    }
    if input_id.and_then(Value::as_str) == Some(LOCAL_CONNECTION_ID) {
        return Err(invalid("The id \"local\" is reserved for the local connection."));
    }
    let id = input_id.cloned().unwrap_or_else(|| {
        json!(connection_id_for_label(&label, connections(registry).iter().filter_map(|c| c["id"].as_str())))
    });
    match kind.and_then(Value::as_str) {
        Some("ssh") => ssh_input(data, &id, &label, registry),
        Some(k @ ("remote" | "cloud")) => remote_input(data, &id, k, &label, registry),
        _ => {
            // TypeScript's `String(kind)`; an absent key is `undefined`.
            let shown = kind.map_or_else(|| "undefined".to_owned(), crate::js::string);
            Err(invalid(format!("Unknown connection kind: {shown}")))
        }
    }
}

/// `mergeConnectionInput`: fields the editor does not carry survive an edit of the same kind.
pub fn merge_input(data: &Map<String, Value>, existing: Option<&Value>) -> Result<Map<String, Value>, StoreError> {
    let Some(existing) = existing.and_then(Value::as_object).filter(|e| e.get("kind") == data.get("kind")) else {
        return Ok(data.clone());
    };
    let mut merged = data.clone();
    let mut inherit = |field: &str| {
        if !merged.contains_key(field)
            && let Some(v) = existing.get(field)
        {
            merged.insert(field.into(), v.clone());
        }
    };
    for field in ["url", "authMode", "org"] {
        inherit(field);
    }
    if data.get("kind").and_then(Value::as_str) == Some("cloud") {
        let same_url = match data.get("url") {
            None => true,
            Some(url) => normalize_remote_base_url(Some(url))? == normalize_remote_base_url(existing.get("url"))?,
        };
        if same_url {
            inherit("name");
        }
    }
    for field in ["host", "keyPath", "remoteHermesPath", "remoteProfile", "headers"] {
        inherit(field);
    }
    if data.get("host").is_none_or(|h| crate::js::string(h).trim().is_empty()) {
        inherit("user");
        inherit("port");
    }
    Ok(merged)
}

/// The plaintext of a stored secret; a `safeStorage` envelope only Electron's keychain opens reads
/// as unset.
pub fn plain(secret: Option<&Value>) -> String {
    match secret {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(e)) if e.get("encoding").and_then(Value::as_str) != Some("safeStorage") => {
            e.get("value").and_then(Value::as_str).unwrap_or_default().to_owned()
        }
        _ => String::new(),
    }
}

fn envelope(value: &str) -> Value {
    json!({"encoding": "plain", "value": value})
}

/// The stored `safeStorage` token Electron could not decrypt, kept by an edit that did not touch
/// it: still a token.
fn kept_envelope(token: Option<&Value>, existing: Option<&Value>) -> bool {
    let Some(Value::Object(t)) = token else { return false };
    t.get("encoding").and_then(Value::as_str) == Some("safeStorage")
        && t.get("value").and_then(Value::as_str).is_some_and(|v| !v.is_empty())
        && existing.and_then(|e| e.get("token")) == token
}

fn token_preview(value: &str) -> Value {
    match value.chars().count() {
        0 => Value::Null,
        1..=8 => json!("set"),
        n => json!(format!("...{}", value.chars().skip(n - 6).collect::<String>())),
    }
}

/// One entry without its secrets: `tokenSet`, `tokenPreview`, `headerNames` instead.
pub fn public_connection(entry: &Value) -> Value {
    let mut out: Map<String, Value> = entry
        .as_object()
        .map(|o| {
            o.iter().filter(|(k, _)| *k != "token" && *k != "headers").map(|(k, v)| (k.clone(), v.clone())).collect()
        })
        .unwrap_or_default();
    let token = plain(entry.get("token"));
    let header_names: Vec<Value> = entry
        .get("headers")
        .and_then(Value::as_object)
        .map(|h| h.keys().map(|k| json!(k)).collect())
        .unwrap_or_default();
    out.insert("tokenSet".into(), json!(!token.is_empty()));
    out.insert("tokenPreview".into(), token_preview(&token));
    out.insert("headerNames".into(), Value::Array(header_names));
    Value::Object(out)
}

/// Electron's `sanitizeConnectionsRegistry`: the registry with no token or header value.
pub fn public_registry(registry: &Value) -> Value {
    let quarantined: Vec<Value> = registry["quarantined"]
        .as_array()
        .map(|q| {
            q.iter()
                .filter(|item| item.is_object())
                .map(|item| {
                    let reason = str_of(item.get("reason"));
                    let label = item["entry"]["label"].as_str().unwrap_or_default();
                    json!({"reason": if reason.is_empty() { "unknown" } else { &reason }, "label": label})
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "version": registry["version"],
        "primary": registry["primary"],
        "launchMode": registry["launchMode"],
        "lastUsed": registry["lastUsed"],
        "secureTokenStorage": true,
        "connections": connections(registry).iter().map(public_connection).collect::<Vec<_>>(),
        "quarantined": quarantined,
    })
}

/// `encryptIncomingRemoteHeaders`: a string is a new value, `null` keeps the stored one, an
/// envelope is stored verbatim, a name missing from `raw` is cleared.
fn incoming_headers(raw: &Map<String, Value>, existing: Option<&Value>) -> Map<String, Value> {
    let stored = existing.and_then(Value::as_object);
    let mut out = Map::new();
    for (name, value) in raw {
        let key = name.trim();
        if key.is_empty() {
            continue;
        }
        match value {
            Value::String(s) if !s.trim().is_empty() => {
                out.insert(key.into(), envelope(s.trim()));
            }
            Value::Null => {
                if let Some(v) = stored.and_then(|s| s.get(key)) {
                    out.insert(key.into(), v.clone());
                }
            }
            Value::Object(_) => {
                out.insert(key.into(), value.clone());
            }
            _ => {}
        }
    }
    out
}

/// Electron `saveRegistryConnection`, on a normalized registry: create or edit one connection.
/// Returns the updated registry and the stored entry. A token-mode remote needs a token.
pub fn save(registry: &Value, payload: &Map<String, Value>) -> Result<(Value, Value), StoreError> {
    let existing = payload
        .get("id")
        .filter(|id| !falsy(Some(id)))
        .and_then(|id| connections(registry).iter().find(|c| &c["id"] == id));
    let mut data = payload.clone();
    data.remove("token");
    let incoming = payload.get("token").and_then(Value::as_str).map(str::trim).unwrap_or_default();
    let token = if incoming.is_empty() {
        existing.and_then(|e| e.get("token")).filter(|t| !t.is_null()).cloned()
    } else {
        Some(envelope(incoming))
    };
    if let Some(token) = token {
        data.insert("token".into(), token);
    }
    if let Some(Value::Object(headers)) = payload.get("headers") {
        data.insert(
            "headers".into(),
            Value::Object(incoming_headers(headers, existing.and_then(|e| e.get("headers")))),
        );
    }
    let entry = normalize_input(&merge_input(&data, existing)?, registry)?;
    if entry["kind"] == "remote"
        && entry["authMode"] != "oauth"
        && plain(entry.get("token")).is_empty()
        && !kept_envelope(entry.get("token"), existing)
    {
        return Err(invalid("Remote gateway session token is required."));
    }
    Ok((upsert(registry, entry.clone()), entry))
}

/// Electron `connectionDialFieldsChanged`: whether an edit changes how the entry is dialed (its
/// address, sign-in, SSH routing, token or headers), as opposed to a rename. A connection in use
/// is dialed again after such an edit, and only then.
pub fn dial_fields_changed(before: &Value, after: &Value) -> bool {
    if before.get("kind") != after.get("kind") {
        return true;
    }
    let fields = ["url", "authMode", "org", "host", "user", "port", "keyPath", "remoteHermesPath", "remoteProfile"];
    let field = |entry: &Value, name: &str| entry.get(name).filter(|v| !v.is_null()).cloned();
    fields.iter().any(|name| field(before, name) != field(after, name))
        || field(before, "token") != field(after, "token")
        || field(before, "headers") != field(after, "headers")
}

/// What dialing an entry needs: its token and header values in plaintext.
pub fn secrets(entry: &Value) -> (Option<String>, Map<String, Value>) {
    let mut headers = Map::new();
    if let Some(stored) = entry.get("headers").and_then(Value::as_object) {
        for (name, secret) in stored {
            let value = sanitize_header_value(&plain(Some(secret)));
            if !value.is_empty() {
                headers.insert(name.clone(), json!(value));
            }
        }
    }
    let token = plain(entry.get("token"));
    (Some(token).filter(|t| !t.is_empty()), headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::normalize;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().expect("object")
    }

    #[test]
    fn a_save_wraps_the_token_and_the_public_view_hides_it() {
        let reg = normalize(None);
        let (reg, entry) = save(
            &reg,
            &obj(json!({"kind": "remote", "label": "Homelab", "url": "10.0.0.5:9119/", "token": " tok-1234567890 "})),
        )
        .expect("saved");
        assert_eq!(entry["token"], json!({"encoding": "plain", "value": "tok-1234567890"}));
        assert_eq!(
            public_connection(&entry),
            json!({"id": "homelab", "kind": "remote", "label": "Homelab", "url": "http://10.0.0.5:9119",
                   "authMode": "token", "tokenSet": true, "tokenPreview": "...567890", "headerNames": []})
        );
        // An edit that omits the token keeps it.
        let (_, edited) =
            save(&reg, &obj(json!({"id": "homelab", "kind": "remote", "label": "Renamed"}))).expect("edit");
        assert_eq!(edited["token"], entry["token"]);
        assert_eq!(edited["url"], "http://10.0.0.5:9119");
    }

    #[test]
    fn a_rename_keeps_the_dial_and_an_address_token_header_or_route_change_does_not() {
        let reg = normalize(None);
        let payload = json!({"kind": "remote", "label": "Lab", "url": "http://lab:1", "token": "tok-1234567890",
            "headers": {"X-Proxy": "p1"}});
        let (reg, lab) = save(&reg, &obj(payload)).expect("saved");
        let edit = |change: Value| {
            let mut p = obj(json!({"id": "lab", "kind": "remote", "label": "Lab", "headers": {"X-Proxy": null}}));
            p.extend(obj(change));
            save(&reg, &p).expect("edited").1
        };
        assert!(!dial_fields_changed(&lab, &edit(json!({"label": "Lab renamed"}))), "a rename");
        assert!(!dial_fields_changed(&lab, &edit(json!({"token": "tok-1234567890"}))), "the same token again");
        assert!(dial_fields_changed(&lab, &edit(json!({"url": "http://lab:2"}))));
        assert!(dial_fields_changed(&lab, &edit(json!({"token": "tok-other-123456"}))));
        assert!(dial_fields_changed(&lab, &edit(json!({"headers": {"X-Proxy": "p2"}}))));
        assert!(dial_fields_changed(&lab, &edit(json!({"authMode": "oauth"}))));
        let reg = normalize(None);
        let (reg, vps) =
            save(&reg, &obj(json!({"kind": "ssh", "label": "V", "host": "v", "keyPath": "~/k"}))).expect("ssh");
        let (_, cleared) =
            save(&reg, &obj(json!({"id": "v", "kind": "ssh", "label": "V", "host": "v", "keyPath": ""})))
                .expect("cleared");
        assert!(dial_fields_changed(&vps, &cleared), "a cleared key path routes differently");
    }

    #[test]
    fn a_token_mode_remote_needs_a_token_but_a_kept_safe_storage_envelope_counts() {
        let reg = normalize(Some(&json!({"connections": [{"id": "c", "kind": "remote", "label": "C",
            "url": "http://c", "token": {"encoding": "safeStorage", "value": "YmxvYg=="}}]})));
        assert!(save(&normalize(None), &obj(json!({"kind": "remote", "label": "T", "url": "http://t"}))).is_err());
        let (_, entry) = save(&reg, &obj(json!({"id": "c", "kind": "remote", "label": "C2"}))).expect("kept");
        assert_eq!(entry["token"]["encoding"], "safeStorage");
        assert_eq!(plain(entry.get("token")), "");
    }
}
