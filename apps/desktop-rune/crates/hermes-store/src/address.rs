//! Where a saved connection dials: remote base URLs, SSH targets, and extra header secrets
//! (Electron `connection-config.ts`).

use crate::js::{str_of, trimmed};
use crate::{StoreError, invalid};
use serde_json::{Map, Value, json};

/// Profile names a remote SSH profile may not take (they collide with system accounts).
const RESERVED_REMOTE_PROFILES: &[&str] = &["hermes", "test", "tmp", "root", "sudo"];

/// Headers a saved connection may never set: the transport owns them.
const FORBIDDEN_HEADERS: &[&str] = &[
    "authorization",
    "connection",
    "content-length",
    "content-type",
    "cookie",
    "host",
    "origin",
    "referer",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "x-hermes-session-token",
];

/// `normalizeRemoteBaseUrl`: scheme-less input gets `http://`; query, fragment and trailing
/// slashes go; only http(s) is accepted.
pub fn normalize_remote_base_url(raw: Option<&Value>) -> Result<String, StoreError> {
    let mut value = trimmed(raw);
    if value.is_empty() {
        return Err(invalid("Remote gateway URL is required."));
    }
    // Users paste "host:port"; only a real `scheme://` prefix opts out of the default.
    if !has_scheme(&value) {
        value = format!("http://{value}");
    }
    let mut parsed = url::Url::parse(&value).map_err(|_| invalid("Remote gateway URL is not valid: Invalid URL"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(invalid(format!("Remote gateway URL must be http:// or https://, got {}:", parsed.scheme())));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(invalid("Remote gateway URL is not valid: Invalid URL"));
    }
    parsed.set_fragment(None);
    parsed.set_query(None);
    let path = parsed.path().trim_end_matches('/').to_owned();
    parsed.set_path(&path);
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
}

/// `^[a-z][a-z0-9+.-]*://`, case-insensitive.
fn has_scheme(value: &str) -> bool {
    let Some((scheme, _)) = value.split_once("://") else { return false };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

/// `hostLabelFromBaseUrl`: `host[:port]` for a label, or `None` when it does not parse.
pub fn host_label_from_base_url(base_url: &str) -> Option<String> {
    let raw = base_url.trim();
    if raw.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    match parsed.port() {
        Some(port) if port != 80 && port != 443 => Some(format!("{host}:{port}")),
        _ => Some(host.to_owned()),
    }
}

/// A header value with line breaks removed, trimmed.
pub fn sanitize_header_value(value: &str) -> String {
    value.replace(['\r', '\n'], "").trim().to_owned()
}

/// A header name a saved connection may carry (a token of RFC 9110, and not one the transport
/// owns); the store drops any other.
pub fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c))
        && !FORBIDDEN_HEADERS.contains(&name.to_ascii_lowercase().as_str())
}

/// `normalizeRemoteHeaders`: valid, allowed names only; a string value becomes a plain envelope,
/// an envelope (`plain` or `safeStorage`) is kept.
pub fn normalize_remote_headers(raw: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(Value::Object(raw)) = raw else { return out };
    for (name, secret) in raw {
        let header = name.trim();
        if !valid_header_name(header) {
            continue;
        }
        match secret {
            Value::String(s) => {
                let value = sanitize_header_value(s);
                if !value.is_empty() {
                    out.insert(header.to_owned(), json!({"encoding": "plain", "value": value}));
                }
            }
            Value::Object(envelope) => {
                let encoding = str_of(envelope.get("encoding"));
                let value = str_of(envelope.get("value"));
                if !value.is_empty() && matches!(encoding.as_str(), "safeStorage" | "plain" | "") {
                    let encoding = if encoding.is_empty() { "plain".to_owned() } else { encoding };
                    out.insert(header.to_owned(), json!({"encoding": encoding, "value": value}));
                }
            }
            _ => {}
        }
    }
    out
}

/// `PROFILE_ID_RE`: `^[a-z0-9][a-z0-9_-]{0,63}$`.
pub fn is_profile_id(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// A decimal port; out-of-range digits saturate so they fail the range check instead of wrapping.
fn parse_port(s: &str) -> u64 {
    s.parse().unwrap_or(u64::MAX)
}

/// `user@host:port` / `[v6]:port` → (host, user, port).
fn split_ssh_host(host: &str) -> (String, String, Option<u64>) {
    let (mut user, mut host) = (String::new(), host.to_owned());
    if let Some(at) = host.find('@').filter(|at| *at > 0) {
        user = host[..at].to_owned();
        host = host[at + 1..].to_owned();
    }
    if let Some(rest) = host.strip_prefix('[')
        && let Some((inner, tail)) = rest.split_once(']')
        && !inner.is_empty()
        && !inner.contains(']')
    {
        if tail.is_empty() {
            return (inner.to_owned(), user, None);
        }
        if let Some(port) = tail.strip_prefix(':').filter(|p| all_digits(p)) {
            return (inner.to_owned(), user, Some(parse_port(port)));
        }
    }
    if host.matches(':').count() == 1
        && let Some((name, port)) = host.split_once(':')
        && all_digits(port)
    {
        return (name.to_owned(), user, Some(parse_port(port)));
    }
    (host, user, None)
}

/// Strip a pasted leading `ssh ` (any case, any run of whitespace).
fn strip_ssh_prefix(host: &str) -> &str {
    match (host.get(..3), host.get(3..)) {
        (Some(head), Some(tail)) if head.eq_ignore_ascii_case("ssh") && tail.starts_with(char::is_whitespace) => {
            tail.trim_start()
        }
        _ => host,
    }
}

/// `normalizeSshConfig`: `{mode: "ssh", host, [user], [port], [keyPath], [remoteHermesPath],
/// [remoteProfile]}`, or `None` without a host. Port 22 is the default and is not stored.
pub fn normalize_ssh_config(entry: &Map<String, Value>) -> Option<Map<String, Value>> {
    if entry.get("mode").and_then(Value::as_str) != Some("ssh") {
        return None;
    }
    let host = trimmed(entry.get("host"));
    let host = strip_ssh_prefix(&host).trim();
    if host.is_empty() {
        return None;
    }
    let (host, parsed_user, parsed_port) = split_ssh_host(host);
    if host.is_empty() {
        return None;
    }
    let mut out = Map::new();
    out.insert("mode".into(), json!("ssh"));
    out.insert("host".into(), json!(host));
    let user = Some(trimmed(entry.get("user"))).filter(|u| !u.is_empty()).unwrap_or(parsed_user);
    if !user.is_empty() {
        out.insert("user".into(), json!(user));
    }
    // `String(port ?? '')`: absent or null is no port.
    let explicit = entry.get("port").map(crate::js::string).map(|s| s.trim().to_owned()).filter(|s| all_digits(s));
    let port = explicit.map(|s| parse_port(&s)).or(parsed_port);
    if let Some(port) = port.filter(|p| (1..=65535).contains(p) && *p != 22) {
        out.insert("port".into(), json!(port));
    }
    for field in ["keyPath", "remoteHermesPath"] {
        let value = trimmed(entry.get(field));
        if !value.is_empty() {
            out.insert(field.into(), json!(value));
        }
    }
    let profile = trimmed(entry.get("remoteProfile"));
    if is_profile_id(&profile) && !RESERVED_REMOTE_PROFILES.contains(&profile.as_str()) {
        out.insert("remoteProfile".into(), json!(profile));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(raw: &str) -> Result<String, StoreError> {
        normalize_remote_base_url(Some(&json!(raw)))
    }

    #[test]
    fn remote_urls_normalize_like_electron() {
        assert_eq!(url("10.0.0.5:9119/").as_deref(), Ok("http://10.0.0.5:9119"));
        assert_eq!(url("HTTPS://Host.Example:443/base//?q=1#f").as_deref(), Ok("https://host.example/base"));
        assert_eq!(url("http://[::1]:80").as_deref(), Ok("http://[::1]"));
        assert!(matches!(url("ftp://x"), Err(StoreError::Invalid(m)) if m.ends_with("got ftp:")));
        assert!(url("  ").is_err());
    }

    #[test]
    fn ssh_targets_split_user_host_and_port() {
        let ssh = |v: Value| normalize_ssh_config(v.as_object().expect("object")).map(Value::Object);
        assert_eq!(
            ssh(json!({"mode": "ssh", "host": "ssh  alice@box.lan:2222", "remoteProfile": "coder"})),
            Some(json!({"mode": "ssh", "host": "box.lan", "user": "alice", "port": 2222, "remoteProfile": "coder"}))
        );
        assert_eq!(
            ssh(json!({"mode": "ssh", "host": "[fe80::1]:22", "port": "2200", "remoteProfile": "root"})),
            Some(json!({"mode": "ssh", "host": "fe80::1", "port": 2200}))
        );
        assert_eq!(ssh(json!({"mode": "ssh", "host": "  "})), None);
        // Not ASCII: the `ssh ` prefix check must not cut inside a character.
        assert_eq!(ssh(json!({"mode": "ssh", "host": "zoë.local"})).expect("host")["host"], "zoë.local");
        assert_eq!(ssh(json!({"mode": "ssh", "host": "naïve@box"})).expect("host")["user"], "naïve");
        assert_eq!(ssh(json!({"mode": "ssh", "host": "h:٣"})).expect("host")["host"], "h:٣");
    }
}
