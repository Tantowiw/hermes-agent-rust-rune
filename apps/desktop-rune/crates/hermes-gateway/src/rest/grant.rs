//! Which ticket a local REST request needs: purpose and profile.
//!
//! One gateway serves every profile of the host, and each ticket is bound to one of them; the
//! gateway answers `403 profile_scope_mismatch` when the request selects another profile than its
//! ticket's (`hermes_cli/dashboard_auth/native_http.py`). The table, from
//! `gateway-ssh-clients.md` § Profiles, as the Electron app applies it (`nativeGrantPurpose`,
//! `nativeGrantRoute`, `scopedProfileOf`, `routedGatewayEndpoint` in
//! `apps/desktop/electron/local-gateway.ts`):
//!
//! | Request | Purpose | Profile |
//! |---|---|---|
//! | `POST /api/profiles` | `native-profile-create` | the launch profile |
//! | `PATCH`/`DELETE /api/profiles/<name>` | `native-profile-registry` | `<name>` |
//! | selects `<name>` (`/api/profiles/<name>/...`, `recents_profile=` on the sidebar, `?profile=`, a JSON body `profile`) | `native-http` | `<name>` |
//! | selects none, or `current` | `native-http` | the launch profile |
//!
//! `/api/profiles/<suffix>` collection routes are method-aware: `GET /api/profiles/active` is the
//! collection, `PATCH /api/profiles/active` renames the profile named `active`.

use hermes_platform::{HttpMethod, TicketPurpose, TicketRequest, TicketScope};
use percent_encoding::percent_decode_str;
use serde_json::Value;
use url::Url;

/// `/api/profiles/<suffix>` collection routes, by method (`hermes_cli/web_routers/profiles.py`;
/// the same table as `PROFILE_COLLECTION_ROUTES` in `native_http.py` and
/// `electron/profile-routes.ts`). Every other method on these paths is the per-profile route of a
/// profile with that name.
const PROFILE_COLLECTION_ROUTES: &[(&str, &[HttpMethod])] = &[
    ("active", &[HttpMethod::Get, HttpMethod::Post]),
    ("import", &[HttpMethod::Post]),
    ("projects/tree", &[HttpMethod::Get]),
    ("sessions", &[HttpMethod::Get]),
    ("sessions/pull-requests", &[HttpMethod::Post]),
    ("sessions/sidebar", &[HttpMethod::Get]),
];

/// The `/api/profiles/` suffix of `path` (trailing slashes dropped), or `""` for any other path.
fn profile_route_suffix(path: &str) -> &str {
    path.trim_end_matches('/').strip_prefix("/api/profiles/").unwrap_or("")
}

/// The collection `method path` serves, or `None` when the path names a profile (or is not a
/// `/api/profiles/` path).
fn profile_collection_route(path: &str, method: HttpMethod) -> Option<&'static str> {
    let suffix = profile_route_suffix(path);
    PROFILE_COLLECTION_ROUTES
        .iter()
        .find(|(name, methods)| *name == suffix && methods.contains(&method))
        .map(|(name, _)| *name)
}

/// The first value of query parameter `key` (`URLSearchParams.get`).
fn query(url: &Url, key: &str) -> Option<String> {
    url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
}

/// The profile the URL itself selects, before any body.
fn url_profile(url: &Url, method: HttpMethod) -> Result<Option<String>, String> {
    let collection = profile_collection_route(url.path(), method);
    if collection == Some("sessions/sidebar") {
        return Ok(query(url, "recents_profile"));
    }
    let segment = profile_route_suffix(url.path()).split('/').next().unwrap_or("");
    if !segment.is_empty() && collection.is_none() {
        // Electron's `decodeURIComponent` throws on a malformed escape; refuse rather than mint
        // for a profile the request did not name.
        let name = percent_decode_str(segment)
            .decode_utf8()
            .map_err(|_| format!("profile route segment {segment:?} is not valid percent-encoded UTF-8"))?;
        return Ok(Some(name.into_owned()));
    }
    Ok(query(url, "profile"))
}

/// A profile name as `routedGatewayEndpoint` accepts it.
fn valid_profile_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The scope for a selected profile: none, empty or `current` is the launch profile.
fn scope_for(selected: Option<&str>) -> Result<TicketScope, String> {
    match selected.map(str::trim) {
        None | Some("" | "current") => Ok(TicketScope::Launch),
        Some(name) if valid_profile_name(name) => Ok(TicketScope::Profile(name.to_owned())),
        Some(name) => Err(format!("invalid profile route {name:?}")),
    }
}

/// The ticket `method url` needs, `body` being its JSON body. An error means the request names a
/// profile no gateway could serve; nothing should be sent.
pub(crate) fn ticket_for(method: HttpMethod, url: &Url, body: Option<&Value>) -> Result<TicketRequest, String> {
    let path = url.path().trim_end_matches('/');
    let ticket = |purpose, scope| Ok(TicketRequest { purpose, scope });
    // The doc's table omits the profile; the gateway does not scope-check a create. Electron
    // routes a `?profile=` or body `profile` here too, which changes nothing the server checks.
    if method == HttpMethod::Post && path == "/api/profiles" {
        return ticket(TicketPurpose::NativeProfileCreate, TicketScope::Launch);
    }
    let suffix = profile_route_suffix(path);
    let registry = matches!(method, HttpMethod::Patch | HttpMethod::Delete)
        && !suffix.is_empty()
        && !suffix.contains('/')
        && profile_collection_route(path, method).is_none();
    let selected = match url_profile(url, method)? {
        Some(p) if !p.trim().is_empty() => Some(p),
        // A session write such as `PATCH /api/sessions/<id>` names its owner in the body alone.
        _ => body.and_then(|b| b.get("profile")).and_then(Value::as_str).map(str::to_owned),
    };
    let scope = scope_for(selected.as_deref())?;
    if registry {
        return ticket(TicketPurpose::NativeProfileRegistry, scope);
    }
    ticket(TicketPurpose::NativeHttp, scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use HttpMethod::*;
    use serde_json::json;

    fn grant(method: HttpMethod, path: &str, body: Option<Value>) -> Result<(TicketPurpose, TicketScope), String> {
        let url = Url::parse(&format!("http://127.0.0.1:9{path}")).unwrap();
        ticket_for(method, &url, body.as_ref()).map(|t| (t.purpose, t.scope))
    }

    fn http(profile: Option<&str>) -> Result<(TicketPurpose, TicketScope), String> {
        Ok((TicketPurpose::NativeHttp, profile.map_or(TicketScope::Launch, |p| TicketScope::Profile(p.into()))))
    }

    #[test]
    fn a_create_mints_for_the_launch_profile_whatever_it_selects() {
        let create = Ok((TicketPurpose::NativeProfileCreate, TicketScope::Launch));
        assert_eq!(grant(Post, "/api/profiles?profile=work", Some(json!({"profile": "x", "name": "n"}))), create);
    }

    #[test]
    fn profile_registry_operations_get_their_own_grants() {
        assert_eq!(grant(Post, "/api/profiles", None), Ok((TicketPurpose::NativeProfileCreate, TicketScope::Launch)));
        assert_eq!(
            grant(Post, "/api/profiles/", Some(json!({"name": "x"}))).unwrap().0,
            TicketPurpose::NativeProfileCreate
        );
        let registry = |p: &str| Ok((TicketPurpose::NativeProfileRegistry, TicketScope::Profile(p.into())));
        assert_eq!(grant(Patch, "/api/profiles/work", None), registry("work"));
        assert_eq!(grant(Delete, "/api/profiles/work/", None), registry("work"));
        // Method-aware: these collections are only GET/POST, so PATCH/DELETE name a profile.
        assert_eq!(grant(Patch, "/api/profiles/active", None), registry("active"));
        assert_eq!(grant(Delete, "/api/profiles/sessions", None), registry("sessions"));
        assert_eq!(grant(Delete, "/api/profiles/import", None), registry("import"));
        // Listing profiles is an ordinary read; a deeper path is a profile REST route.
        assert_eq!(grant(Get, "/api/profiles", None), http(None));
        assert_eq!(grant(Get, "/api/profiles/work", None), http(Some("work")));
        assert_eq!(grant(Patch, "/api/profiles/work/config", None), http(Some("work")));
        assert_eq!(grant(Put, "/api/profiles/work", None), http(Some("work")));
    }

    #[test]
    fn the_profile_comes_from_the_url_before_the_body() {
        assert_eq!(grant(Get, "/api/config?profile=work", None), http(Some("work")));
        assert_eq!(grant(Get, "/api/config?profile=work&profile=other", None), http(Some("work")));
        assert_eq!(grant(Patch, "/api/sessions/s1", Some(json!({"profile": "work"}))), http(Some("work")));
        assert_eq!(grant(Put, "/api/config?profile=a", Some(json!({"profile": "b"}))), http(Some("a")));
        // An empty URL selector falls through to the body.
        assert_eq!(grant(Put, "/api/config?profile=", Some(json!({"profile": "b"}))), http(Some("b")));
        assert_eq!(
            grant(Get, "/api/profiles/sessions/sidebar?recents_profile=work&profile=x", None),
            http(Some("work"))
        );
        assert_eq!(grant(Get, "/api/profiles/sessions?profile=work", None), http(Some("work")));
        assert_eq!(grant(Get, "/api/profiles/active", None), http(None));
        assert_eq!(grant(Post, "/api/profiles/active", Some(json!({"profile": "w"}))), http(Some("w")));
    }

    #[test]
    fn current_or_no_selector_is_the_launch_profile() {
        assert_eq!(grant(Get, "/api/status", None), http(None));
        assert_eq!(grant(Get, "/api/config?profile=current", None), http(None));
        assert_eq!(grant(Get, "/api/config?profile=%20current%20", None), http(None));
        assert_eq!(grant(Post, "/api/x", Some(json!({"profile": 7}))), http(None));
        assert_eq!(grant(Post, "/api/x", Some(json!(["profile"]))), http(None));
    }

    #[test]
    fn selectors_are_decoded_like_a_browser_url() {
        assert_eq!(grant(Get, "/api/profiles/my%2Dwork/skills", None), http(Some("my-work")));
        assert_eq!(grant(Get, "/api/config?profile=my%2Ework", None), http(Some("my.work")));
        assert_eq!(grant(Get, "/api/config?profile=+work+", None), http(Some("work")));
        // Dot segments are resolved before routing, as the server sees the path.
        assert_eq!(grant(Get, "/api/profiles/x/../work/skills", None), http(Some("work")));
    }

    #[test]
    fn a_profile_no_gateway_could_serve_is_refused_before_minting() {
        for path in
            ["/api/config?profile=../etc", "/api/config?profile=-x", "/api/profiles/a%20b/skills", "/api/x?profile=%FF"]
        {
            assert!(grant(Get, path, None).is_err(), "{path}");
        }
        assert!(grant(Delete, "/api/profiles/%E0%A4", None).is_err());
        assert!(grant(Patch, "/api/s", Some(json!({"profile": "a/b"}))).is_err());
    }
}
