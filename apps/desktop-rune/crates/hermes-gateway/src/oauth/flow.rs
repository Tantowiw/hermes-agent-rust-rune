//! The pure rules of the RFC 8252 sign-in (Electron `native-oauth.ts`): the PKCE pair, the
//! `state`, the gateway's `/auth/native/*` URLs, the loopback callback and the token sets.
//!
//! The gateway brokers the flow: it is the authorization server to the app and an OAuth client
//! to the upstream provider, at `/auth/native/{authorize,token,refresh}`
//! (`hermes_cli/dashboard_auth/routes.py`). It advertises it in the public `/api/status`
//! `auth_flows` list.

use hermes_platform::Sensitive;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt;
use url::Url;

/// The `/api/status` `auth_flows` entry of the system-browser flow.
pub const NATIVE_FLOW_ID: &str = "native_pkce";
/// How long the browser round trip may take (the server keeps a pending sign-in as long).
pub const LOGIN_TIMEOUT_MS: u64 = 5 * 60 * 1000;
/// Deadline of `POST /auth/native/token`.
pub const TOKEN_TIMEOUT_MS: u64 = 15_000;
/// Deadline of `POST /auth/native/refresh`.
pub const REFRESH_TIMEOUT_MS: u64 = 10_000;
/// Deadline of the public `/api/status` probe.
pub const STATUS_TIMEOUT_MS: u64 = 8_000;
/// An access token this close to its expiry is refreshed before use (the server's cookie floor).
pub const REFRESH_SKEW_SECS: f64 = 60.0;

/// The randomness one sign-in needs: 32 bytes for the PKCE verifier, 24 for the `state`. The core
/// has no random source; the platform supplies one (a CSPRNG). `Debug` prints nothing of it.
#[derive(Clone)]
pub struct LoginSeed {
    verifier: [u8; 32],
    state: [u8; 24],
}

impl LoginSeed {
    pub fn new(verifier: [u8; 32], state: [u8; 24]) -> LoginSeed {
        LoginSeed { verifier, state }
    }
}

impl fmt::Debug for LoginSeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LoginSeed(<redacted>)")
    }
}

/// base64url without padding (RFC 7636 §4).
fn b64url(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// A PKCE verifier and its S256 challenge.
pub(crate) struct Pkce {
    pub verifier: Sensitive<String>,
    pub challenge: String,
}

/// `generatePkcePair`: the verifier is the 32 seed bytes base64url-encoded (43 characters, within
/// RFC 7636's 43..=128), the challenge `base64url(SHA-256(verifier))`.
pub(crate) fn pkce(seed: &LoginSeed) -> Pkce {
    let verifier = b64url(&seed.verifier);
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    Pkce { verifier: Sensitive(verifier), challenge }
}

/// `generateState`: the CSRF `state` for the loopback round trip.
pub(crate) fn state(seed: &LoginSeed) -> Sensitive<String> {
    Sensitive(b64url(&seed.state))
}

/// Whether a gateway's `/api/status` body advertises the system-browser flow.
pub fn status_supports_native(status: &Value) -> bool {
    status.get("auth_flows").and_then(Value::as_array).is_some_and(|f| f.iter().any(|v| v == NATIVE_FLOW_ID))
}

/// `path` on the gateway at `base_url` (a normalized remote base URL: no trailing slash, no
/// query, no userinfo).
pub(crate) fn endpoint(base_url: &str, path: &str) -> String {
    format!("{}{path}", base_url.trim_end_matches('/'))
}

/// The loopback redirect for a listener on `port` (an IP literal, never `localhost`: RFC 8252
/// §8.3, and the gateway refuses anything else).
pub(crate) fn redirect_uri(port: u16) -> String {
    format!("http://127.0.0.1:{port}/callback")
}

/// `buildNativeAuthorizeUrl`: the page the system browser opens.
pub(crate) fn authorize_url(
    base_url: &str,
    challenge: &str,
    redirect_uri: &str,
    state: &str,
    provider: Option<&str>,
) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("code_challenge", challenge);
    query.append_pair("code_challenge_method", "S256");
    query.append_pair("redirect_uri", redirect_uri);
    query.append_pair("state", state);
    if let Some(provider) = provider.filter(|p| !p.is_empty()) {
        query.append_pair("provider", provider);
    }
    format!("{}?{}", endpoint(base_url, "/auth/native/authorize"), query.finish())
}

/// Whether a loopback request carries the redirect (`code` or `error`), rather than browser noise
/// such as `/favicon.ico`.
pub(crate) fn is_callback(target: &str) -> bool {
    ["?code=", "&code=", "?error=", "&error="].iter().any(|k| target.contains(k))
}

/// `parseLoopbackCallback`: the authorization code, once the `state` matches. A mismatch is
/// refused (a forged callback may be injecting someone else's code: RFC 6749 §10.12).
pub(crate) fn parse_callback(target: &str, expected_state: &str) -> Result<Sensitive<String>, String> {
    let base = Url::parse("http://127.0.0.1/").map_err(|e| e.to_string())?;
    let parsed = base.join(target).map_err(|_| "Loopback callback is not a valid URL".to_owned())?;
    let param = |name: &str| parsed.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    if let Some(error) = param("error").filter(|e| !e.is_empty()) {
        let desc = param("error_description").filter(|d| !d.is_empty());
        return Err(match desc {
            Some(desc) => format!("Gateway rejected native login: {error} ({desc})"),
            None => format!("Gateway rejected native login: {error}"),
        });
    }
    let code = param("code").unwrap_or_default();
    if code.is_empty() {
        return Err("Loopback callback missing authorization code".into());
    }
    if expected_state.is_empty() || param("state").as_deref() != Some(expected_state) {
        return Err("Loopback callback state mismatch (possible CSRF)".into());
    }
    Ok(Sensitive(code))
}

/// One sign-in's tokens (`NativeTokenSet`). Stored camelCase in
/// `gateway-connection-tokens.json`; the gateway answers snake_case. `Debug` prints neither token.
#[derive(Clone, PartialEq)]
pub struct TokenSet {
    pub access_token: Sensitive<String>,
    pub refresh_token: Sensitive<String>,
    /// Unix seconds; 0 when unknown (refreshed before use).
    pub expires_at: f64,
    pub provider: String,
    pub user_id: String,
}

impl fmt::Debug for TokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenSet")
            .field("refresh_token", &(!self.refresh_token.0.is_empty()).then_some("<redacted>"))
            .field("expires_at", &self.expires_at)
            .field("provider", &self.provider)
            .field("user_id", &self.user_id)
            .finish_non_exhaustive()
    }
}

/// JavaScript's `String(x || '')` on a JSON field.
fn text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null | Value::Bool(false)) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => String::new(),
        Some(other) => js_string(other),
    }
}

/// JavaScript's `String(x)` for the non-empty values a token field could hold.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(_) | Value::Object(_) | Value::Null => v.to_string(),
    }
}

/// JavaScript's `Number(x)` kept only when finite, else 0.
fn seconds(v: Option<&Value>) -> f64 {
    let n = match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
        Some(Value::Bool(true)) => 1.0,
        _ => 0.0,
    };
    if n.is_finite() { n } else { 0.0 }
}

impl TokenSet {
    fn parse(body: &Value, keys: [&str; 5], missing: &str) -> Result<TokenSet, String> {
        let access = text(body.get(keys[0]));
        if access.is_empty() {
            return Err(missing.to_owned());
        }
        Ok(TokenSet {
            access_token: Sensitive(access),
            refresh_token: Sensitive(text(body.get(keys[1]))),
            expires_at: seconds(body.get(keys[2])),
            provider: text(body.get(keys[3])),
            user_id: text(body.get(keys[4])),
        })
    }

    /// `parseTokenResponse`: a `/auth/native/token` or `/auth/native/refresh` answer.
    pub fn from_response(body: &Value) -> Result<TokenSet, String> {
        let keys = ["access_token", "refresh_token", "expires_at", "provider", "user_id"];
        TokenSet::parse(body, keys, "Gateway token response missing access_token")
    }

    /// `parseStoredTokenSet`: a set as `gateway-connection-tokens.json` keeps it.
    pub fn from_stored(stored: &Value) -> Result<TokenSet, String> {
        let keys = ["accessToken", "refreshToken", "expiresAt", "provider", "userId"];
        TokenSet::parse(stored, keys, "Stored token set missing accessToken")
    }

    /// The stored (camelCase) form. Integral expiries stay integers, as JavaScript writes them.
    pub fn to_stored(&self) -> Sensitive<Value> {
        let expires = if self.expires_at.fract() == 0.0 && self.expires_at.abs() < 9.0e15 {
            json!(self.expires_at as i64)
        } else {
            json!(self.expires_at)
        };
        Sensitive(json!({
            "accessToken": self.access_token.0,
            "refreshToken": self.refresh_token.0,
            "expiresAt": expires,
            "provider": self.provider,
            "userId": self.user_id,
        }))
    }

    /// `tokenNeedsRefresh`: at or near expiry, or of unknown expiry.
    pub fn needs_refresh(&self, now_secs: f64) -> bool {
        self.expires_at <= 0.0 || now_secs >= self.expires_at - REFRESH_SKEW_SECS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pkce_challenge_is_s256_of_the_verifier() {
        // RFC 7636 appendix B.
        let verifier: [u8; 32] = [
            116, 24, 223, 180, 151, 153, 224, 37, 79, 250, 96, 125, 216, 173, 187, 186, 22, 212, 37, 77, 105, 214, 191,
            240, 91, 88, 5, 88, 83, 132, 141, 121,
        ];
        let pair = pkce(&LoginSeed::new(verifier, [0; 24]));
        assert_eq!(pair.verifier.0, "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(pair.challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_eq!(state(&LoginSeed::new([0; 32], [255; 24])).0.len(), 32);
    }

    #[test]
    fn the_authorize_url_keeps_the_path_prefix_and_encodes_like_url_search_params() {
        let url = authorize_url("https://gw.example/hermes", "ch", "http://127.0.0.1:5/callback", "s t", Some("nous"));
        assert_eq!(
            url,
            "https://gw.example/hermes/auth/native/authorize?code_challenge=ch&code_challenge_method=S256\
             &redirect_uri=http%3A%2F%2F127.0.0.1%3A5%2Fcallback&state=s+t&provider=nous"
        );
        assert!(!authorize_url("http://h", "c", "r", "s", None).contains("provider"));
    }

    #[test]
    fn a_callback_needs_the_code_and_the_same_state() {
        assert_eq!(parse_callback("/callback?code=abc&state=xyz", "xyz").map(|c| c.0), Ok("abc".into()));
        assert_eq!(
            parse_callback("/callback?code=abc&state=forged", "xyz").map(|c| c.0),
            Err("Loopback callback state mismatch (possible CSRF)".into())
        );
        assert!(parse_callback("/callback?code=abc", "").is_err(), "an empty expected state never matches");
        assert_eq!(
            parse_callback("/callback?state=xyz", "xyz").map(|c| c.0),
            Err("Loopback callback missing authorization code".into())
        );
        assert_eq!(
            parse_callback("/callback?error=access_denied&error_description=no+way", "xyz").map(|c| c.0),
            Err("Gateway rejected native login: access_denied (no way)".into())
        );
        assert!(is_callback("/callback?code=1") && is_callback("/x?a=1&error=2"));
        assert!(!is_callback("/favicon.ico") && !is_callback("/callback?mycode=1"));
    }

    #[test]
    fn token_sets_parse_both_spellings_and_store_camel_case() {
        let set = TokenSet::from_response(&json!({"access_token": "a", "refresh_token": "r", "token_type": "Bearer",
            "expires_at": 9000, "provider": "nous", "user_id": "u"}))
        .expect("set");
        assert_eq!(
            set.to_stored().0,
            json!({"accessToken": "a", "refreshToken": "r", "expiresAt": 9000, "provider": "nous", "userId": "u"})
        );
        assert_eq!(TokenSet::from_stored(&set.to_stored().0), Ok(set.clone()));
        assert!(TokenSet::from_response(&json!({})).is_err());
        assert!(TokenSet::from_stored(&json!({"access_token": "snake"})).is_err(), "the stored form is camelCase");
        let odd = TokenSet::from_response(&json!({"access_token": "a", "expires_at": "soon"})).expect("set");
        assert_eq!(odd.expires_at, 0.0);
        let text = format!("{set:?}");
        assert!(!text.contains("\"a\"") && !text.contains("\"r\""), "{text}");
    }

    #[test]
    fn a_token_is_refreshed_near_or_past_expiry_and_when_its_expiry_is_unknown() {
        let set = |expires_at| TokenSet {
            access_token: Sensitive("a".into()),
            refresh_token: Sensitive("r".into()),
            expires_at,
            provider: String::new(),
            user_id: String::new(),
        };
        assert!(!set(1_000.0).needs_refresh(939.0));
        assert!(set(1_000.0).needs_refresh(940.0));
        assert!(set(0.0).needs_refresh(0.0));
    }

    #[test]
    fn only_a_status_that_lists_native_pkce_supports_the_flow() {
        assert!(status_supports_native(&json!({"auth_required": true, "auth_flows": ["cookie", "native_pkce"]})));
        assert!(!status_supports_native(&json!({"auth_required": true})));
        assert!(!status_supports_native(&json!({"auth_flows": "native_pkce"})));
    }
}
