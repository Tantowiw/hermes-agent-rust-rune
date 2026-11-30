//! OAuth sign-ins for oauth-mode entries (`gateway-connection-tokens.json`):
//! `{"version": 1, "revision": N, "tokens": {<connection id>: NativeTokenSet}, "unbound": {<base url>:
//! NativeTokenSet}, "undecrypted": {<base url>: <safeStorage blob>}}`.
//!
//! Each set carries the `baseUrl` that issued it. A set read for an entry that names another URL
//! now reads as signed out, so one host's tokens are never sent to another.

use crate::address::normalize_remote_base_url;
use crate::doc::Read;
use crate::{StoreError, invalid};
use serde_json::{Map, Value, json};

pub const TOKENS_VERSION: u64 = 1;
const SECTIONS: &[&str] = &["tokens", "unbound", "undecrypted"];

/// A token document with every section present; unknown keys are kept.
#[derive(Clone, Debug, PartialEq)]
pub struct TokenDoc(Map<String, Value>);

impl TokenDoc {
    pub fn from_read(read: &Read) -> TokenDoc {
        let mut doc = read.doc().cloned().unwrap_or_default();
        doc.insert("version".into(), json!(TOKENS_VERSION));
        doc.insert("revision".into(), json!(read.revision()));
        for section in SECTIONS {
            if !doc.get(*section).is_some_and(Value::is_object) {
                doc.insert((*section).into(), json!({}));
            }
        }
        TokenDoc(doc)
    }

    pub fn revision(&self) -> i64 {
        self.0.get("revision").and_then(Value::as_i64).unwrap_or(0)
    }

    fn section(&self, name: &str) -> Option<&Map<String, Value>> {
        self.0.get(name).and_then(Value::as_object)
    }

    fn section_mut(&mut self, name: &str) -> &mut Map<String, Value> {
        let slot = self.0.entry(name).or_insert_with(|| json!({}));
        if !slot.is_object() {
            *slot = json!({});
        }
        slot.as_object_mut().expect("just made an object")
    }

    fn bump(&mut self) {
        let revision = self.revision() + 1;
        self.0.insert("revision".into(), json!(revision));
    }

    pub fn into_value(self) -> Value {
        Value::Object(self.0)
    }

    /// The sign-in for `entry`, only when it was issued by the URL the entry names now.
    pub fn tokens_of(&self, entry: &Value) -> Option<Value> {
        let id = entry["id"].as_str()?;
        let url = entry_url(entry)?;
        let issued_here = |set: &Value| {
            set.get("accessToken").is_some_and(|t| !crate::js::falsy(Some(t)))
                && bound_url(set).as_deref() == Some(&url)
        };
        if let Some(set) = self.section("tokens").and_then(|t| t.get(id)).filter(|s| issued_here(s)) {
            return Some(set.clone());
        }
        let mut set = self.section("unbound")?.get(&url)?.as_object()?.clone();
        set.insert("baseUrl".into(), json!(url));
        let set = Value::Object(set);
        issued_here(&set).then_some(set)
    }

    /// Bind `set` to `id` at `url` (from [`check_sign_in`]); bumps the revision.
    pub fn sign_in(&mut self, id: &str, url: &str, set: &Value) {
        self.forget_url(url);
        let mut bound = set.as_object().cloned().unwrap_or_default();
        bound.insert("baseUrl".into(), json!(url));
        self.section_mut("tokens").insert(id.into(), Value::Object(bound));
        self.bump();
    }

    /// Forget `id`'s sign-in, and any kept for `url` (as Electron's sign-out does, so an imported
    /// blob cannot sign the user back in once a keychain answers).
    pub fn sign_out(&mut self, id: &str, url: Option<&str>) {
        if let Some(url) = url {
            self.forget_url(url);
        }
        self.section_mut("tokens").remove(id);
        self.bump();
    }

    fn forget_url(&mut self, url: &str) {
        self.section_mut("unbound").remove(url);
        self.section_mut("undecrypted").remove(url);
    }

    /// Forget the sign-ins kept under `ids`; `false` (and no change) when none is kept.
    pub fn drop_ids(&mut self, ids: &[String]) -> bool {
        let tokens = self.section_mut("tokens");
        if !ids.iter().any(|id| tokens.contains_key(id)) {
            return false;
        }
        for id in ids {
            tokens.remove(id);
        }
        self.bump();
        true
    }

    /// Ids holding a set whose entry is gone or now names another URL. Computed from the whole
    /// registry, so a cleanup that failed after an earlier write is caught up by the next one.
    pub fn orphans(&self, registry: &Value) -> Vec<String> {
        let Some(tokens) = self.section("tokens") else { return Vec::new() };
        tokens
            .iter()
            .filter(|(id, set)| match crate::registry::find(registry, id) {
                None => true,
                Some(entry) => entry_url(entry).is_some_and(|url| bound_url(set).is_some_and(|b| b != url)),
            })
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// The normalized address an entry dials, or `None` (local and SSH entries, or a bad URL).
pub fn entry_url(entry: &Value) -> Option<String> {
    entry.get("url").filter(|u| !crate::js::falsy(Some(u))).and_then(|u| normalize_remote_base_url(Some(u)).ok())
}

fn bound_url(set: &Value) -> Option<String> {
    set.get("baseUrl").filter(|u| u.is_string()).and_then(|u| normalize_remote_base_url(Some(u)).ok())
}

/// Check a sign-in against the entry as it is now (read under the tokens lock) and return the URL
/// to bind it to. `issued_by` is the URL the set came from: a set whose issuer the entry no longer
/// names is refused, so a re-point that landed during the sign-in never binds one host's tokens to
/// another.
pub fn check_sign_in(entry: &Value, set: &Value, issued_by: &str) -> Result<String, StoreError> {
    if set.get("accessToken").is_none_or(|t| crate::js::falsy(Some(t))) {
        return Err(invalid("A token set needs an accessToken."));
    }
    let label = entry["label"].as_str().unwrap_or_default();
    let url = entry_url(entry).ok_or_else(|| invalid(format!("\"{label}\" has no gateway address to sign in to.")))?;
    if normalize_remote_base_url(Some(&json!(issued_by))).ok().as_deref() != Some(url.as_str()) {
        return Err(invalid(format!("\"{label}\" changed address while signing in; sign in again.")));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_follows_the_url_that_issued_it() {
        let entry =
            json!({"id": "gw", "label": "GW", "kind": "remote", "url": "https://gw.example/", "authMode": "oauth"});
        let mut doc = TokenDoc::from_read(&Read::Missing);
        let set = json!({"accessToken": "a"});
        let url = check_sign_in(&entry, &set, "https://GW.example").expect("ok");
        doc.sign_in("gw", &url, &set);
        assert_eq!(doc.revision(), 1);
        assert_eq!(doc.tokens_of(&entry).map(|s| s["accessToken"].clone()), Some(json!("a")));

        let moved = json!({"id": "gw", "label": "GW", "kind": "remote", "url": "https://other.example"});
        assert_eq!(doc.tokens_of(&moved), None, "a re-pointed entry reads as signed out");
        assert!(check_sign_in(&moved, &json!({"accessToken": "b"}), "https://gw.example").is_err());
        let registry = json!({"connections": [moved]});
        assert_eq!(doc.orphans(&registry), ["gw"]);
        assert!(doc.drop_ids(&["gw".into()]));
        assert!(!doc.drop_ids(&["gw".into()]));
    }

    #[test]
    fn an_unbound_sign_in_serves_the_entry_that_names_its_url() {
        let read = Read::parse(br#"{"unbound": {"https://u.example": {"accessToken": "u"}}}"#);
        let doc = TokenDoc::from_read(&read);
        let entry = json!({"id": "u", "label": "U", "url": "https://u.example"});
        assert_eq!(doc.tokens_of(&entry).map(|s| s["baseUrl"].clone()), Some(json!("https://u.example")));
    }

    #[test]
    fn sign_out_forgets_every_sign_in_kept_for_the_url_and_keeps_the_rest() {
        let read = Read::parse(
            br#"{"version": 1, "revision": 4, "futureKey": [1],
            "tokens": {"gw": {"accessToken": "a", "baseUrl": "https://gw.example"}},
            "unbound": {"https://gw.example": {"accessToken": "u"}},
            "undecrypted": {"https://gw.example": "djEw", "https://keep.example": "djEx"}}"#,
        );
        let mut doc = TokenDoc::from_read(&read);
        doc.sign_out("gw", Some("https://gw.example"));
        let v = doc.into_value();
        assert_eq!(v["tokens"], json!({}));
        assert_eq!(v["unbound"], json!({}));
        assert_eq!(v["undecrypted"], json!({"https://keep.example": "djEx"}));
        assert_eq!(v["futureKey"], json!([1]));
        assert_eq!(v["revision"], 5);
    }
}
