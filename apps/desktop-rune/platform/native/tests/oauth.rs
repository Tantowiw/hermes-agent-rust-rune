//! Remote gateways end to end against a local stand-in for a gated Hermes gateway: the
//! system-browser sign-in (loopback redirect + PKCE), the ticket mint, refreshes, 401s, the token
//! dial, and the shared token store. The "browser" follows the authorize redirect to the app's
//! loopback listener, as a real one does.
//!
//! The stand-in follows `hermes_cli/dashboard_auth/routes.py`: `/api/status` advertises
//! `native_pkce`; `/auth/native/authorize` checks the loopback redirect and redirects back with a
//! one-time code and the app's `state`; `/auth/native/token` redeems the code only with the
//! verifier of its S256 challenge; `/auth/native/refresh` rotates (the old refresh token dies) or
//! answers 401 `session_expired`; `/api/auth/ws-ticket` mints one-use tickets for a live bearer;
//! `/api/ws` admits a ticket or the session token in its query.

// tungstenite fixes the handshake callback's error type (a full HTTP response).
#![allow(clippy::result_large_err)]

mod common;

use base64::Engine as _;
use common::TempDir;
use futures_util::{SinkExt, StreamExt};
use hermes_gateway::{Gateway, GatewayConfig, GatewayEvent, Output, RestError, RestRequest, SignInEvent, Status};
use hermes_native::remote;
use hermes_native::store::Stores;
use hermes_native::{BrowserOpener, Driver};
use hermes_platform::Input;
use hermes_proto::ChannelConfig;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

const PREFIX: &str = "/gw";
const HEADER: (&str, &str) = ("X-Test-Header", "hv");
const SESSION_TOKEN: &str = "sess-tok";

// ---------------------------------------------------------------- the stand-in gateway

#[derive(Default)]
struct State {
    /// Every request: (method, target, lower-cased headers).
    seen: Vec<(String, String, HashMap<String, String>)>,
    /// code -> its S256 challenge.
    codes: HashMap<String, String>,
    live_access: HashSet<String>,
    /// refresh token -> the access token it was issued with.
    live_refresh: HashMap<String, String>,
    tickets: HashSet<String>,
    next: u32,
    /// Answer every refresh with this status instead of rotating.
    refresh_status: Option<u16>,
    /// Refresh tokens presented after they were rotated out (a real provider revokes the session).
    replayed_refresh: Vec<String>,
    /// The WebSocket upgrades: (target, Origin, Sec-WebSocket-Protocol).
    upgrades: Vec<(String, Option<String>, Option<String>)>,
}

impl State {
    fn issue(&mut self) -> Value {
        self.next += 1;
        let (access, refresh) = (format!("at-{}", self.next), format!("rt-{}", self.next));
        self.live_access.insert(access.clone());
        self.live_refresh.insert(refresh.clone(), access.clone());
        json!({"access_token": access, "refresh_token": refresh, "token_type": "Bearer",
               "expires_at": unix_now() + 900, "provider": "mock", "user_id": "u1"})
    }

    fn hits(&self, path: &str) -> usize {
        self.seen.iter().filter(|(_, t, _)| t.split('?').next() == Some(&format!("{PREFIX}{path}"))).count()
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_secs()
}

fn s256(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[derive(Clone)]
struct Mock {
    base: String,
    state: Arc<Mutex<State>>,
}

impl Mock {
    async fn start() -> Mock {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}{PREFIX}", listener.local_addr().expect("addr"));
        let mock = Mock { base, state: Arc::default() };
        let state = mock.state.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                tokio::spawn(serve(tcp, state.clone()));
            }
        });
        mock
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("state")
    }
}

async fn peek_head(tcp: &TcpStream) -> String {
    let mut buf = [0u8; 8192];
    loop {
        let n = tcp.peek(&mut buf).await.expect("peek");
        let head = String::from_utf8_lossy(&buf[..n]).into_owned();
        if head.contains("\r\n\r\n") || n == 0 {
            return head;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

async fn serve(tcp: TcpStream, state: Arc<Mutex<State>>) {
    let head = peek_head(&tcp).await.to_ascii_lowercase();
    if head.contains("upgrade: websocket") {
        websocket(tcp, state).await;
    } else {
        http(tcp, state).await;
    }
}

async fn http(mut tcp: TcpStream, state: Arc<Mutex<State>>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        let n = tcp.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (first.next().unwrap_or_default().to_owned(), first.next().unwrap_or_default().to_owned());
    let headers: HashMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let len = headers.get("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    let mut body = buf[end..].to_vec();
    while body.len() < len {
        let n = tcp.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let (status, extra, reply) = route(&state, &method, &target, &headers, &body);
    let text = reply.to_string();
    let response = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n{text}",
        text.len()
    );
    let _ = tcp.write_all(response.as_bytes()).await;
    let _ = tcp.shutdown().await;
}

fn route(
    state: &Mutex<State>,
    method: &str,
    target: &str,
    headers: &HashMap<String, String>,
    body: &Value,
) -> (u16, String, Value) {
    let mut s = state.lock().expect("state");
    s.seen.push((method.to_owned(), target.to_owned(), headers.clone()));
    let url = url::Url::parse(&format!("http://x{target}")).expect("target");
    let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
    let path = url.path().strip_prefix(PREFIX).unwrap_or("<off the prefix>").to_owned();
    let bearer = headers.get("authorization").and_then(|v| v.strip_prefix("Bearer ")).unwrap_or_default().to_owned();
    let unauthenticated = json!({"error": "unauthenticated", "reason": "invalid_token"});
    match (method, path.as_str()) {
        ("GET", "/api/status") => (200, String::new(), json!({"auth_required": true, "auth_flows": ["native_pkce"]})),
        ("GET", "/auth/native/authorize") => {
            let redirect = query.get("redirect_uri").cloned().unwrap_or_default();
            if query.get("code_challenge_method").map(String::as_str) != Some("S256")
                || !redirect.starts_with("http://127.0.0.1:")
            {
                return (400, String::new(), json!({"detail": "bad authorize request"}));
            }
            s.next += 1;
            let code = format!("code-{}", s.next);
            s.codes.insert(code.clone(), query.get("code_challenge").cloned().unwrap_or_default());
            let mut location = url::Url::parse(&redirect).expect("redirect");
            location
                .query_pairs_mut()
                .append_pair("code", &code)
                .append_pair("state", query.get("state").map_or("", String::as_str));
            (302, format!("location: {location}\r\n"), json!({}))
        }
        ("POST", "/auth/native/token") => {
            let code = body["code"].as_str().unwrap_or_default();
            let verifier = body["code_verifier"].as_str().unwrap_or_default();
            match s.codes.remove(code) {
                Some(challenge) if challenge == s256(verifier) => (200, String::new(), s.issue()),
                _ => (400, String::new(), json!({"detail": "Invalid or expired authorization code."})),
            }
        }
        ("POST", "/auth/native/refresh") => {
            if let Some(status) = s.refresh_status {
                return (status, String::new(), json!({"error": "session_expired", "detail": "no"}));
            }
            let rt = body["refresh_token"].as_str().unwrap_or_default();
            match s.live_refresh.remove(rt) {
                Some(old_access) => {
                    s.live_access.remove(&old_access);
                    (200, String::new(), s.issue())
                }
                None => {
                    s.replayed_refresh.push(rt.to_owned());
                    (401, String::new(), json!({"error": "session_expired", "detail": "reused or unknown"}))
                }
            }
        }
        ("POST", "/api/auth/ws-ticket") if s.live_access.contains(&bearer) => {
            s.next += 1;
            let ticket = format!("tk-{}", s.next);
            s.tickets.insert(ticket.clone());
            (200, String::new(), json!({"ticket": ticket, "ttl_seconds": 30}))
        }
        ("GET", "/api/sessions")
            if s.live_access.contains(&bearer)
                || headers.get("x-hermes-session-token").map(String::as_str) == Some(SESSION_TOKEN) =>
        {
            (200, String::new(), json!({"sessions": []}))
        }
        (_, "/api/auth/ws-ticket" | "/api/sessions") => (401, String::new(), unauthenticated),
        _ => (404, String::new(), json!({"detail": "Not Found"})),
    }
}

async fn websocket(tcp: TcpStream, state: Arc<Mutex<State>>) {
    let check = state.clone();
    let ws = tokio_tungstenite::accept_hdr_async(tcp, move |req: &Request, resp: Response| {
        let target = req.uri().to_string();
        let header = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let mut s = check.lock().expect("state");
        let headers: HashMap<String, String> = req
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        s.seen.push(("GET".into(), target.clone(), headers));
        s.upgrades.push((target.clone(), header("origin"), header("sec-websocket-protocol")));
        let url = url::Url::parse(&format!("http://x{target}")).expect("target");
        let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
        let admitted = url.path() == format!("{PREFIX}/api/ws")
            && (query.get("ticket").is_some_and(|t| s.tickets.remove(t))
                || query.get("token").map(String::as_str) == Some(SESSION_TOKEN));
        if admitted {
            Ok(resp)
        } else {
            let mut refused = ErrorResponse::new(Some("auth".into()));
            *refused.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::UNAUTHORIZED;
            Err(refused)
        }
    })
    .await;
    let Ok(ws) = ws else { return };
    let (mut sink, mut source) = ws.split();
    let ready = json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "gateway.ready", "payload": {"session_authority": true}}});
    if sink.send(Message::text(ready.to_string())).await.is_err() {
        return;
    }
    while let Some(Ok(msg)) = source.next().await {
        let Message::Text(text) = msg else { continue };
        let Ok(frame) = serde_json::from_str::<Value>(&text) else { continue };
        if frame.get("id").is_some() && frame.get("method").is_some() {
            let answer = json!({"jsonrpc": "2.0", "id": frame["id"], "result": {}});
            let _ = sink.send(Message::text(answer.to_string())).await;
        }
    }
}

// ---------------------------------------------------------------- the browser

/// A plain-HTTP `GET` as a browser sends it (the stand-ins speak plain HTTP): the status line, the
/// `location` header, and the body.
async fn get(url: &url::Url, extra: Option<(&str, &str)>) -> Result<(String, Option<String>, String), String> {
    let host = url.host_str().ok_or("no host")?;
    let port = url.port_or_known_default().ok_or("no port")?;
    let mut tcp = TcpStream::connect((host, port)).await.map_err(|e| e.to_string())?;
    let target = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    let extra = extra.map_or_else(String::new, |(k, v)| format!("{k}: {v}\r\n"));
    let request = format!("GET {target} HTTP/1.1\r\nHost: {host}:{port}\r\n{extra}Connection: close\r\n\r\n");
    tcp.write_all(request.as_bytes()).await.map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    tcp.read_to_end(&mut raw).await.map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").ok_or("no response head")?;
    let status = head.lines().next().unwrap_or_default().to_owned();
    let location = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("location"))
        .map(|(_, v)| v.trim().to_owned());
    Ok((status, location, body.to_owned()))
}

/// Follow the authorize redirect to the loopback listener, as a browser does. `tamper`: replace
/// the `state` the gateway sent back. `before`: runs before the redirect is followed.
fn browser(tamper: Option<&'static str>, before: Option<Arc<dyn Fn() + Send + Sync>>) -> BrowserOpener {
    Arc::new(move |url: String| {
        let before = before.clone();
        Box::pin(async move {
            let url = url::Url::parse(&url).map_err(|e| e.to_string())?;
            let (status, location, _) = get(&url, Some(HEADER)).await?;
            let location = location.ok_or_else(|| format!("no redirect ({status})"))?;
            let mut location = url::Url::parse(&location).map_err(|e| e.to_string())?;
            if let Some(forged) = tamper {
                let pairs: Vec<(String, String)> = location
                    .query_pairs()
                    .map(|(k, v)| {
                        let v = if k == "state" { forged.to_owned() } else { v.into_owned() };
                        (k.into_owned(), v)
                    })
                    .collect();
                location.query_pairs_mut().clear().extend_pairs(pairs);
            }
            if let Some(before) = before {
                before();
            }
            // A browser asks for a favicon too; the app must not mistake it for the redirect.
            let mut favicon = location.clone();
            favicon.set_path("/favicon.ico");
            favicon.set_query(None);
            get(&favicon, None).await?;
            let (_, _, page) = get(&location, None).await?;
            assert!(!page.contains("at-") && !page.contains("code-"), "the loopback page shows nothing: {page}");
            Ok(())
        })
    })
}

// ---------------------------------------------------------------- the app

struct Rig {
    gw: Gateway,
    driver: Driver,
    rx: mpsc::UnboundedReceiver<Input>,
    events: Vec<GatewayEvent>,
    stores: Stores,
    id: String,
}

impl Rig {
    /// The saved connection `id`, dialed as the app would: one snapshot, one target.
    fn new(stores: &Stores, id: &str, opener: BrowserOpener) -> Rig {
        let snapshot = stores.dial_snapshot(id).expect("snapshot");
        let target = remote::target(&snapshot).expect("target");
        let (tx, rx) = mpsc::unbounded_channel();
        let driver = Driver::new(tx).with_browser(opener).with_stores(stores.clone());
        let wall = remote::wall_clock(driver.wall_clock());
        let gw = Gateway::remote(GatewayConfig::new(ChannelConfig::new(None)), target, wall);
        Rig { gw, driver, rx, events: Vec::new(), stores: stores.clone(), id: id.to_owned() }
    }

    fn apply(&mut self, out: Output) {
        for effect in out.effects {
            self.driver.execute(effect);
        }
        self.events.extend(out.events);
    }

    fn start(&mut self) {
        let out = self.gw.start(self.driver.now());
        self.apply(out);
    }

    fn sign_in(&mut self) {
        let seed = remote::login_seed().expect("seed");
        let (ok, out) = self.gw.sign_in(self.driver.now(), &seed, None);
        assert!(ok);
        self.apply(out);
    }

    async fn until(&mut self, what: &str, done: impl Fn(&Rig) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !done(self) {
            let input = tokio::time::timeout_at(deadline, self.rx.recv())
                .await
                .unwrap_or_else(|_| {
                    panic!("timed out waiting for {what}; status {:?}, events {:?}", self.gw.status(), self.events)
                })
                .expect("inputs");
            let out = self.gw.handle(self.driver.now(), input);
            self.apply(out);
        }
    }

    async fn ready(&mut self) {
        self.until("Ready", |r| *r.gw.status() == Status::Ready).await;
    }

    async fn rest(&mut self, path: &str) -> Result<Value, RestError> {
        let (id, out) = self.gw.request(self.driver.now(), RestRequest::get(path));
        self.apply(out);
        let find = |r: &Rig| {
            r.events.iter().find_map(|e| match e {
                GatewayEvent::Rest { id: i, result } if *i == id => Some(result.clone()),
                _ => None,
            })
        };
        self.until("the REST answer", |r| find(r).is_some()).await;
        find(self).expect("answer").map(|v| v.0)
    }

    fn sign_in_failed(&self) -> Option<String> {
        self.events.iter().find_map(|e| match e {
            GatewayEvent::SignIn(SignInEvent::Failed { reason }) => Some(reason.clone()),
            _ => None,
        })
    }

    fn stored_access(&self) -> Option<String> {
        let snapshot = self.stores.dial_snapshot(&self.id).expect("snapshot");
        snapshot.tokens.0.and_then(|t| t["accessToken"].as_str().map(str::to_owned))
    }
}

fn save(stores: &Stores, label: &str, url: &str, auth: Value) -> String {
    let mut payload = json!({"kind": "remote", "label": label, "url": url, "headers": {HEADER.0: HEADER.1}});
    payload.as_object_mut().expect("object").extend(auth.as_object().expect("object").clone());
    let saved = stores.save_connection(payload.as_object().expect("object")).expect("saved");
    saved.entry["id"].as_str().expect("id").to_owned()
}

fn oauth_entry(stores: &Stores, mock: &Mock) -> String {
    save(stores, "Mock", &mock.base, json!({"authMode": "oauth"}))
}

/// Sign `id` in as another app would have: the set is in the store before the client starts.
fn seed_sign_in(stores: &Stores, id: &str, mock: &Mock, expires_at: u64) -> (String, String) {
    let set = mock.state().issue();
    let (access, refresh) =
        (set["access_token"].as_str().unwrap().to_owned(), set["refresh_token"].as_str().unwrap().to_owned());
    let stored = json!({"accessToken": access, "refreshToken": refresh, "expiresAt": expires_at,
        "provider": "mock", "userId": "u1"});
    stores.sign_in(id, &stored, &mock.base).expect("seeded");
    (access, refresh)
}

fn every_request_carried_the_extra_header(mock: &Mock) {
    let s = mock.state();
    assert!(!s.seen.is_empty());
    for (method, target, headers) in &s.seen {
        assert_eq!(
            headers.get(&HEADER.0.to_ascii_lowercase()).map(String::as_str),
            Some(HEADER.1),
            "{method} {target}"
        );
    }
}

// ---------------------------------------------------------------- tests

#[tokio::test]
async fn signs_in_in_the_browser_stores_the_sign_in_and_connects_with_a_minted_ticket() {
    let dir = TempDir::new("rune-oauth-success");
    let stores = Stores::at(dir.path());
    let mock = Mock::start().await;
    let id = oauth_entry(&stores, &mock);
    let mut rig = Rig::new(&stores, &id, browser(None, None));
    rig.start();
    assert!(matches!(rig.gw.status(), Status::SignInRequired { .. }));
    assert_eq!(mock.state().seen.len(), 0, "nothing is sent without a sign-in");

    rig.sign_in();
    rig.ready().await;
    assert!(rig.events.iter().any(|e| *e == GatewayEvent::SignIn(SignInEvent::Done)));
    assert_eq!(rig.stored_access().as_deref(), Some("at-2"), "the sign-in landed in the shared store");

    let upgrades = mock.state().upgrades.clone();
    let (target, origin, protocol) = upgrades.last().expect("an upgrade").clone();
    assert!(target.starts_with(&format!("{PREFIX}/api/ws?ticket=tk-")), "{target}");
    assert_eq!((origin, protocol), (None, None), "no Origin, no subprotocol");
    assert_eq!(rig.rest("/api/sessions").await, Ok(json!({"sessions": []})));
    every_request_carried_the_extra_header(&mock);
    // The token exchange is the only place the verifier goes, and only to this gateway.
    assert_eq!(mock.state().hits("/auth/native/token"), 1);
}

#[tokio::test]
async fn a_redirect_with_another_state_is_refused_and_nothing_is_redeemed_or_stored() {
    let dir = TempDir::new("rune-oauth-state");
    let stores = Stores::at(dir.path());
    let mock = Mock::start().await;
    let id = oauth_entry(&stores, &mock);
    let mut rig = Rig::new(&stores, &id, browser(Some("forged"), None));
    rig.sign_in();
    rig.until("the sign-in to fail", |r| r.sign_in_failed().is_some()).await;
    assert!(rig.sign_in_failed().is_some_and(|r| r.contains("state mismatch")), "{:?}", rig.sign_in_failed());
    assert_eq!(mock.state().hits("/auth/native/token"), 0);
    assert_eq!(rig.stored_access(), None);
    assert!(!rig.gw.signing_in());
}

#[tokio::test]
async fn an_expired_sign_in_is_refreshed_before_the_mint_and_the_rotation_lands_in_the_store() {
    let dir = TempDir::new("rune-oauth-refresh");
    let stores = Stores::at(dir.path());
    let mock = Mock::start().await;
    let id = oauth_entry(&stores, &mock);
    let (old_access, _) = seed_sign_in(&stores, &id, &mock, unix_now() - 5);
    let mut rig = Rig::new(&stores, &id, browser(None, None));
    rig.start();
    rig.ready().await;
    assert_eq!(mock.state().hits("/auth/native/refresh"), 1);
    // The store write runs on the driver's worker; it lands right after.
    rig.until("the rotation to land", |r| r.stored_access().as_deref() != Some(old_access.as_str())).await;
    let stored = rig.stored_access().expect("signed in");
    assert!(mock.state().live_access.contains(&stored), "the store holds the rotated set");
}

#[tokio::test]
async fn a_revoked_bearer_is_rotated_on_the_mint_401_and_a_dead_refresh_token_signs_out() {
    let dir = TempDir::new("rune-oauth-401");
    let stores = Stores::at(dir.path());
    let mock = Mock::start().await;
    let id = oauth_entry(&stores, &mock);
    let (access, _) = seed_sign_in(&stores, &id, &mock, unix_now() + 900);
    // Revoked server side while the app still thinks it is good.
    mock.state().live_access.remove(&access);
    let mut rig = Rig::new(&stores, &id, browser(None, None));
    rig.start();
    rig.ready().await;
    assert_eq!(mock.state().hits("/api/auth/ws-ticket"), 2, "401, rotate, mint again");
    assert_eq!(mock.state().hits("/auth/native/refresh"), 1);
    rig.until("the rotation to land", |r| r.stored_access().as_deref() != Some(access.as_str())).await;

    // Now the refresh token dies too: the next 401 ends the sign-in, here and in the store.
    let current = rig.stored_access().expect("signed in");
    mock.state().live_access.remove(&current);
    mock.state().refresh_status = Some(401);
    assert!(matches!(rig.rest("/api/sessions").await, Err(RestError::SignInRequired(_))));
    rig.until("the dead sign-in to leave the store", |r| r.stored_access().is_none()).await;
    assert!(!rig.gw.signed_in());
}

#[tokio::test]
async fn a_sign_in_that_lands_after_the_entry_was_re_pointed_is_refused() {
    let dir = TempDir::new("rune-oauth-repoint");
    let stores = Stores::at(dir.path());
    let mock = Mock::start().await;
    let elsewhere = Mock::start().await;
    let id = oauth_entry(&stores, &mock);
    let (repoint_stores, repoint_id, new_url) = (stores.clone(), id.clone(), elsewhere.base.clone());
    let repoint: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let payload = json!({"id": repoint_id, "kind": "remote", "label": "Mock", "url": new_url});
        repoint_stores.save_connection(payload.as_object().expect("object")).expect("re-pointed");
    });
    let mut rig = Rig::new(&stores, &id, browser(None, Some(repoint)));
    rig.start();
    rig.sign_in();
    rig.until("the sign-in to end", |r| r.sign_in_failed().is_some()).await;
    assert!(rig.sign_in_failed().is_some_and(|m| m.contains("changed address")), "{:?}", rig.sign_in_failed());
    assert!(!rig.events.contains(&GatewayEvent::SignIn(SignInEvent::Done)));
    assert!(matches!(rig.gw.status(), Status::SignInRequired { .. }), "the refused sign-in is never used");
    assert_eq!(rig.stored_access(), None, "nothing landed for the new address");
    assert_eq!(elsewhere.state().seen.len(), 0, "the new address never saw a token");
}

#[tokio::test]
async fn token_mode_dials_with_the_session_token_and_rest_sends_it_as_a_header() {
    let dir = TempDir::new("rune-remote-token");
    let stores = Stores::at(dir.path());
    let mock = Mock::start().await;
    let id = save(&stores, "Tok", &mock.base, json!({"authMode": "token", "token": SESSION_TOKEN}));
    let mut rig = Rig::new(&stores, &id, browser(None, None));
    rig.start();
    rig.ready().await;
    let (target, origin, protocol) = mock.state().upgrades.last().cloned().expect("upgrade");
    assert_eq!(target, format!("{PREFIX}/api/ws?token={SESSION_TOKEN}"));
    assert_eq!((origin, protocol), (None, None));
    assert_eq!(rig.rest("/api/sessions").await, Ok(json!({"sessions": []})));
    assert_eq!(mock.state().hits("/api/auth/ws-ticket"), 0);
    every_request_carried_the_extra_header(&mock);
}

#[tokio::test]
async fn a_sign_in_another_app_renewed_meanwhile_is_adopted_not_replayed() {
    let dir = TempDir::new("rune-oauth-other-writer");
    let stores = Stores::at(dir.path());
    let mock = Mock::start().await;
    let id = oauth_entry(&stores, &mock);
    let (old_access, old_refresh) = seed_sign_in(&stores, &id, &mock, unix_now() - 5);
    let mut rig = Rig::new(&stores, &id, browser(None, None));
    // Electron renews it after this client read the store: old-rt is spent.
    let theirs = mock.state().issue();
    mock.state().live_refresh.remove(&old_refresh);
    mock.state().live_access.remove(&old_access);
    let stored = json!({"accessToken": theirs["access_token"], "refreshToken": theirs["refresh_token"],
        "expiresAt": unix_now() + 900, "provider": "mock", "userId": "u1"});
    stores.sign_in(&id, &stored, &mock.base).expect("the other app's renewal");
    rig.start();
    rig.ready().await;
    assert!(mock.state().replayed_refresh.is_empty(), "replayed: {:?}", mock.state().replayed_refresh);
    assert_eq!(mock.state().hits("/auth/native/refresh"), 0);
    assert_eq!(rig.stored_access().as_deref(), theirs["access_token"].as_str());
}
