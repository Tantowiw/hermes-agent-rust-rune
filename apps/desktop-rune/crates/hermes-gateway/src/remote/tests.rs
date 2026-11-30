//! Remote gateways by URL: the token dial, the OAuth ticket mint, the sign-in's upkeep, the
//! system-browser sign-in, and REST with each credential.

use super::*;
use crate::oauth::{LoginSeed, SignInEvent, TokenSet, WallClock};
use crate::{CallFailure, Gateway, GatewayConfig, GatewayEvent, Output, RestError, RestRequest, Status};
use hermes_platform::{
    ConnId, Effect, HttpFailure, HttpRequest, HttpResponse, Input, Millis, OpId, Sensitive, SignInStored, SignInWrite,
};
use hermes_proto::ChannelConfig;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const BASE: &str = "https://gw.example/hermes";
/// Unix seconds at `Millis(0)`.
const T0: u64 = 1_000_000;

fn headers() -> Vec<(String, Sensitive<String>)> {
    vec![("CF-Access-Client-Secret".into(), Sensitive("cf-secret".into()))]
}

fn tokens(access: &str, refresh: &str, expires_at: u64) -> TokenSet {
    TokenSet::from_stored(&json!({"accessToken": access, "refreshToken": refresh, "expiresAt": expires_at,
        "provider": "nous", "userId": "u1"}))
    .expect("set")
}

fn fresh(access: &str) -> TokenSet {
    tokens(access, "rt-1", T0 + 3_600)
}

/// What a `WsOpen` carried: the connection, its subprotocols, query credential and headers.
type Opened = (ConnId, Vec<String>, Vec<(String, Sensitive<String>)>, Vec<(String, Sensitive<String>)>);

/// The machine's shared token store as the driver serves it (`Stores` semantics: a completed
/// sign-in lands unless refused; a rotation or a drop only while the store holds what it replaces).
#[derive(Default)]
struct FakeStore {
    set: Option<Value>,
    /// Every read and write fails (a busy store).
    busy: bool,
    /// A completed sign-in is refused with this (the connection was re-pointed).
    refuse_sign_in: Option<String>,
    /// A newer Hermes wrote the store: reads work, every write fails with this.
    read_only: Option<String>,
    /// The next this many writes fail (a lock another app holds too long).
    failing_writes: usize,
    reads: usize,
    writes: Vec<SignInWrite>,
}

impl FakeStore {
    fn access(&self) -> Option<&str> {
        self.set.as_ref().and_then(|s| s["accessToken"].as_str())
    }

    fn superseded(&self) -> SignInStored {
        SignInStored::Superseded(Sensitive(self.set.as_ref().map(Value::to_string)))
    }

    fn serve(&mut self, effect: &Effect) -> Option<Input> {
        match effect {
            Effect::ReadSignIn { op, connection } => {
                assert_eq!(connection, "gw");
                self.reads += 1;
                let result =
                    if self.busy { Err("busy".into()) } else { Ok(Sensitive(self.set.as_ref().map(Value::to_string))) };
                Some(Input::SignInRead { op: *op, result, read_only: self.read_only.clone() })
            }
            Effect::WriteSignIn { op, connection, write } => {
                assert_eq!(connection, "gw");
                self.writes.push(write.clone());
                let parse = |t: &Sensitive<String>| serde_json::from_str::<Value>(&t.0).expect("set");
                let result = if self.busy {
                    Err("store busy".into())
                } else if let Some(why) = &self.read_only {
                    Err(why.clone())
                } else if self.failing_writes > 0 {
                    self.failing_writes -= 1;
                    Err("the store lock is busy".into())
                } else {
                    match write {
                        SignInWrite::SignedIn { tokens, issued_by } => {
                            assert_eq!(issued_by, BASE);
                            match &self.refuse_sign_in {
                                Some(why) => Err(why.clone()),
                                None => {
                                    self.set = Some(parse(tokens));
                                    Ok(SignInStored::Landed)
                                }
                            }
                        }
                        SignInWrite::Rotated { tokens, replaces, issued_by } => {
                            assert_eq!(issued_by, BASE);
                            if self.access() == Some(replaces.0.as_str()) {
                                self.set = Some(parse(tokens));
                                Ok(SignInStored::Landed)
                            } else {
                                Ok(self.superseded())
                            }
                        }
                        SignInWrite::Dropped { rejected } => {
                            if self.access() == Some(rejected.0.as_str()) {
                                self.set = None;
                                Ok(SignInStored::Landed)
                            } else {
                                Ok(self.superseded())
                            }
                        }
                        SignInWrite::SignedOut => {
                            self.set = None;
                            Ok(SignInStored::Landed)
                        }
                    }
                };
                Some(Input::SignInWritten { op: *op, result })
            }
            _ => None,
        }
    }
}

struct H {
    gw: Gateway,
    now: u64,
    effects: Vec<Effect>,
    events: Vec<GatewayEvent>,
    store: FakeStore,
}

impl H {
    fn new(auth: RemoteAuth) -> H {
        let target = RemoteTarget::new(BASE, headers(), auth).expect("target");
        let wall = WallClock { at: Millis(0), unix_ms: T0 * 1000 };
        H {
            gw: Gateway::remote(GatewayConfig::new(ChannelConfig::new(None)), target, wall),
            now: 0,
            effects: vec![],
            events: vec![],
            store: FakeStore::default(),
        }
    }

    fn oauth(set: Option<TokenSet>) -> H {
        let stored = set.as_ref().map(|t| t.to_stored().0);
        let mut h = H::new(RemoteAuth::OAuth { connection: "gw".into(), tokens: set });
        h.store.set = stored;
        h
    }

    fn stored_access(&self) -> Option<String> {
        self.store.access().map(str::to_owned)
    }

    fn take(&mut self, out: Output) {
        for effect in &out.effects {
            // Whatever the test, nothing is ever sent anywhere but the saved gateway.
            if let Effect::Http { request, .. } = effect {
                assert!(request.url.starts_with(&format!("{BASE}/")), "request off the gateway: {}", request.url);
            }
            if let Effect::WsOpen { url, .. } = effect {
                assert_eq!(url, "wss://gw.example/hermes/api/ws");
            }
        }
        // The store answers at once (the driver's worker would, in order).
        let answers: Vec<Input> = out.effects.iter().filter_map(|e| self.store.serve(e)).collect();
        self.effects.extend(out.effects);
        self.events.extend(out.events);
        for input in answers {
            self.feed(input);
        }
    }

    fn feed(&mut self, input: Input) {
        let out = self.gw.handle(Millis(self.now), input);
        self.take(out);
    }

    fn start(&mut self) {
        let out = self.gw.start(Millis(self.now));
        self.take(out);
    }

    fn request(&mut self, request: RestRequest) -> crate::RestId {
        let (id, out) = self.gw.request(Millis(self.now), request);
        self.take(out);
        id
    }

    fn sign_in(&mut self) {
        let (ok, out) = self.gw.sign_in(Millis(self.now), &LoginSeed::new([7; 32], [9; 24]), None);
        assert!(ok);
        self.take(out);
    }

    /// HTTP requests sent so far whose URL ends with `path`.
    fn http(&self, path: &str) -> Vec<(OpId, HttpRequest)> {
        self.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Http { op, request } if request.url.ends_with(path) => Some((*op, request.clone())),
                _ => None,
            })
            .collect()
    }

    fn last_http(&self, path: &str) -> (OpId, HttpRequest) {
        self.http(path).pop().unwrap_or_else(|| panic!("no request to {path}: {:?}", self.effects))
    }

    fn reply(&mut self, op: OpId, status: u16, body: Value) {
        let response = HttpResponse {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: body.to_string().into_bytes(),
        };
        self.feed(Input::HttpDone { op, response });
    }

    fn opened(&self) -> Option<Opened> {
        self.effects.iter().rev().find_map(|e| match e {
            Effect::WsOpen { conn, subprotocols, secret_query, secret_headers, secret_subprotocols, .. } => {
                assert!(secret_subprotocols.is_empty(), "a remote dial offers no ticket subprotocol");
                Some((*conn, subprotocols.clone(), secret_query.clone(), secret_headers.clone()))
            }
            _ => None,
        })
    }

    fn ready(&mut self) {
        self.announce(json!({"session_authority": true, "replay_epoch": "e1"}));
        assert_eq!(*self.gw.status(), Status::Ready);
    }

    /// Open the socket and send `gateway.ready` with `payload`.
    fn announce(&mut self, payload: Value) {
        let (conn, ..) = self.opened().expect("a socket");
        // The server selects no subprotocol for a query credential.
        self.feed(Input::WsOpened { conn, protocol: None });
        let ready =
            json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "gateway.ready", "payload": payload}});
        self.feed(Input::WsText { conn, text: ready.to_string().into() });
    }

    fn sign_in_events(&self) -> Vec<SignInEvent> {
        self.events
            .iter()
            .filter_map(|e| match e {
                GatewayEvent::SignIn(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    fn rest_result(&self, id: crate::RestId) -> Option<crate::RestResult> {
        self.events.iter().find_map(|e| match e {
            GatewayEvent::Rest { id: i, result } if *i == id => Some(result.clone()),
            _ => None,
        })
    }

    fn timer_at(&self, at: u64) -> hermes_platform::TimerId {
        self.effects
            .iter()
            .rev()
            .find_map(|e| match e {
                Effect::TimerSet { timer, at: Millis(a) } if *a == at => Some(*timer),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no timer at {at}"))
    }
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request
        .secret_headers
        .iter()
        .map(|(n, v)| (n, v.0.as_str()))
        .chain(request.headers.iter().map(|(n, v)| (n, v.as_str())))
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}

fn body(request: &HttpRequest) -> Value {
    serde_json::from_slice(request.body.as_deref().unwrap_or(b"null")).expect("json body")
}

fn s256(verifier: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

// ---------------------------------------------------------------- targets

#[test]
fn the_ws_url_keeps_host_port_and_prefix_and_follows_the_scheme() {
    assert_eq!(ws_url("http://10.0.0.5:9119"), "ws://10.0.0.5:9119/api/ws");
    assert_eq!(ws_url("https://gw.example/hermes"), "wss://gw.example/hermes/api/ws");
}

#[test]
fn a_target_needs_a_normalized_http_url_without_credentials() {
    let token = || RemoteAuth::Token(Sensitive("t".into()));
    assert!(RemoteTarget::new("https://gw.example/p", Vec::new(), token()).is_ok());
    assert!(RemoteTarget::new("https://u:p@gw.example", Vec::new(), token()).is_err());
    assert!(RemoteTarget::new("ftp://gw.example", Vec::new(), token()).is_err());
    assert!(RemoteTarget::new("https://gw.example/", Vec::new(), token()).is_err());
    assert!(RemoteTarget::new("https://gw.example?x=1", Vec::new(), token()).is_err());
    assert!(RemoteTarget::new("https://gw.example", Vec::new(), RemoteAuth::Token(Sensitive(" ".into()))).is_err());
    assert!(
        RemoteTarget::new("https://gw.example", Vec::new(), RemoteAuth::OAuth { connection: "c".into(), tokens: None })
            .is_ok()
    );
}

// ---------------------------------------------------------------- token mode

#[test]
fn token_mode_dials_with_the_token_in_the_query_and_the_extra_headers_and_no_subprotocol() {
    let mut h = H::new(RemoteAuth::Token(Sensitive("sess-tok".into())));
    h.start();
    let (_, subprotocols, query, headers) = h.opened().expect("dialed without discovery");
    assert!(subprotocols.is_empty());
    assert_eq!(query, [("token".to_owned(), Sensitive("sess-tok".to_owned()))]);
    assert_eq!(headers, self::headers());
    assert!(!h.effects.iter().any(|e| matches!(e, Effect::Discover { .. } | Effect::MintTicket { .. })));
    h.ready();
    // No credential ever reaches a log line.
    let logged = format!("{:?}", h.effects);
    assert!(!logged.contains("sess-tok") && !logged.contains("cf-secret"), "{logged}");
}

#[test]
fn a_saved_token_the_gateway_keeps_refusing_stops_once_no_restart_explains_it() {
    // The gateway refuses a token dial with 1013 while it restarts and with 4403 for a bad
    // token: both reach the client as an HTTP 403. A few quick refusals are a restart.
    let mut h = H::new(RemoteAuth::Token(Sensitive("sess-tok".into())));
    h.start();
    let mut failed_at = None;
    for round in 1..=60 {
        let (conn, ..) = h.opened().expect("a dial");
        h.feed(Input::WsRefused { conn, status: 403 });
        if let Status::Failed { reason } = h.gw.status() {
            assert!(reason.contains("saved token") && reason.contains("HTTP 403"), "{reason}");
            assert!(!reason.contains("sess-tok"));
            failed_at = Some((round, h.now));
            break;
        }
        let (timer, at) = h
            .effects
            .iter()
            .rev()
            .find_map(|e| match e {
                Effect::TimerSet { timer, at } if timer.scope() == 0 => Some((*timer, *at)),
                _ => None,
            })
            .expect("backoff");
        h.now = at.0;
        h.feed(Input::TimerFired { timer });
    }
    let (round, at) = failed_at.expect("it stops eventually");
    assert!(round >= 20 && at >= 10 * 60_000, "not before 20 refusals over 10 minutes: round {round} at {at} ms");
}

#[test]
fn a_remote_gateway_without_the_session_authority_is_refused_not_retried_into() {
    // A standalone `hermes dashboard` (legacy dispatcher): `prompt.submit` ignores `input_id`, so
    // an explicit retry would run the prompt twice. The client refuses the gateway instead.
    for payload in [json!({}), json!({"session_authority": false})] {
        let mut h = H::new(RemoteAuth::Token(Sensitive("sess-tok".into())));
        h.start();
        h.announce(payload);
        assert!(
            matches!(h.gw.status(), Status::Failed { reason } if reason.contains("session authority")),
            "{:?}",
            h.gw.status()
        );
        assert!(h.effects.iter().any(|e| matches!(e, Effect::WsClose { .. })), "the socket is closed");
        let effects = h.effects.len();
        let (_, out) = h.gw.call(Millis(0), "session.list", json!({}), hermes_proto::Timeout::Default);
        assert!(out.effects.iter().all(|e| !matches!(e, Effect::WsSendText { .. })), "nothing is sent");
        assert_eq!(h.effects.len(), effects);
    }
}

#[test]
fn token_mode_rest_sends_the_session_token_header_with_the_extra_headers() {
    let mut h = H::new(RemoteAuth::Token(Sensitive("sess-tok".into())));
    let id = h.request(RestRequest::get("/api/sessions"));
    let (op, request) = h.last_http("/api/sessions");
    assert_eq!(request.url, "https://gw.example/hermes/api/sessions");
    assert_eq!(header(&request, "X-Hermes-Session-Token"), Some("sess-tok"));
    assert_eq!(header(&request, "CF-Access-Client-Secret"), Some("cf-secret"));
    assert_eq!(header(&request, "Authorization"), None);
    assert!(!h.effects.iter().any(|e| matches!(e, Effect::MintTicket { .. })));
    h.reply(op, 200, json!({"sessions": []}));
    assert_eq!(h.rest_result(id).map(|r| r.map(|v| v.0)), Some(Ok(json!({"sessions": []}))));
}

// ---------------------------------------------------------------- OAuth dial

#[test]
fn oauth_mints_a_ticket_with_the_bearer_before_every_dial() {
    let mut h = H::oauth(Some(fresh("at-1")));
    h.start();
    let (op, request) = h.last_http("/api/auth/ws-ticket");
    assert_eq!(request.method, hermes_platform::HttpMethod::Post);
    assert_eq!(header(&request, "Authorization"), Some("Bearer at-1"));
    assert_eq!(header(&request, "CF-Access-Client-Secret"), Some("cf-secret"));
    assert_eq!(*h.gw.status(), Status::Minting);
    h.reply(op, 200, json!({"ticket": "one-use-1", "ttl_seconds": 30}));
    let (conn, _, query, _) = h.opened().expect("dial");
    assert_eq!(query, [("ticket".to_owned(), Sensitive("one-use-1".to_owned()))]);
    h.ready();

    // A reconnect mints a new ticket (single use, 30 s).
    h.feed(Input::WsClosed { conn, code: None, reason: "blip".into() });
    let Status::Reconnecting { retry_at, .. } = h.gw.status().clone() else { panic!("{:?}", h.gw.status()) };
    h.now = retry_at.0;
    let timer = h.timer_at(retry_at.0);
    h.feed(Input::TimerFired { timer });
    assert_eq!(h.http("/api/auth/ws-ticket").len(), 2);
}

#[test]
fn without_a_sign_in_nothing_is_sent_and_the_connection_waits_for_one() {
    let mut h = H::oauth(None);
    h.start();
    assert!(matches!(h.gw.status(), Status::SignInRequired { .. }));
    assert!(h.effects.is_empty(), "{:?}", h.effects);
    let id = h.request(RestRequest::get("/api/sessions"));
    assert!(matches!(h.rest_result(id), Some(Err(RestError::SignInRequired(_)))));
}

#[test]
fn an_expiring_token_is_refreshed_once_for_every_caller_and_the_rotation_is_reported() {
    let mut h = H::oauth(Some(tokens("old-at", "old-rt", T0 + 30)));
    h.start();
    let rest = h.request(RestRequest::get("/api/sessions"));
    let refreshes = h.http("/auth/native/refresh");
    assert_eq!(refreshes.len(), 1, "the connection and the REST call share one flight");
    let (op, request) = refreshes[0].clone();
    assert_eq!(body(&request), json!({"refresh_token": "old-rt", "provider": "nous"}));
    assert_eq!(header(&request, "Authorization"), None, "the refresh carries no bearer");
    assert!(h.http("/api/auth/ws-ticket").is_empty());

    h.reply(
        op,
        200,
        json!({"access_token": "new-at", "refresh_token": "new-rt", "expires_at": T0 + 900,
        "provider": "nous", "user_id": "u1"}),
    );
    assert_eq!(h.store.reads, 1, "the store is read before renewing");
    assert!(matches!(&h.store.writes[..], [SignInWrite::Rotated { replaces, .. }] if replaces.0 == "old-at"));
    assert_eq!(
        h.store.set,
        Some(json!({"accessToken": "new-at", "refreshToken": "new-rt", "expiresAt": T0 + 900,
            "provider": "nous", "userId": "u1"}))
    );
    assert_eq!(header(&h.last_http("/api/auth/ws-ticket").1, "Authorization"), Some("Bearer new-at"));
    assert_eq!(header(&h.last_http("/api/sessions").1, "Authorization"), Some("Bearer new-at"));
    assert!(h.rest_result(rest).is_none());
}

#[test]
fn a_store_a_newer_hermes_wrote_is_never_renewed_into() {
    // Renewing would spend the refresh token on a rotation that cannot be saved: the store would
    // keep the dead one for every other app.
    const NEWER: &str = "The sign-in store was written by a newer Hermes (version 9)";
    // Inside the renewal window but not expired: the access token still serves.
    let mut h = H::oauth(Some(tokens("old-at", "old-rt", T0 + 30)));
    h.store.read_only = Some(NEWER.into());
    h.start();
    assert!(h.http("/auth/native/refresh").is_empty(), "no refresh");
    assert_eq!(header(&h.last_http("/api/auth/ws-ticket").1, "Authorization"), Some("Bearer old-at"));
    assert!(h.store.writes.is_empty());

    // Expired: nothing to serve, and still no refresh; the sign-in is kept, not dropped.
    let mut h = H::oauth(Some(tokens("old-at", "old-rt", T0 - 10)));
    h.store.read_only = Some(NEWER.into());
    h.start();
    assert!(h.http("/auth/native/refresh").is_empty(), "no refresh");
    assert!(h.store.writes.is_empty(), "the sign-in is not dropped");
    assert!(h.http("/api/auth/ws-ticket").is_empty(), "an expired token is not sent");
    assert!(
        !matches!(h.gw.status(), Status::SignInRequired { .. } | Status::Ready),
        "kept signed in, waiting to retry: {:?}",
        h.gw.status()
    );
}

#[test]
fn a_rotation_the_store_could_not_take_is_written_again() {
    let mut h = H::oauth(Some(tokens("old-at", "old-rt", T0 + 30)));
    h.store.failing_writes = 2;
    h.start();
    let (op, _) = h.last_http("/auth/native/refresh");
    h.reply(
        op,
        200,
        json!({"access_token": "new-at", "refresh_token": "new-rt", "expires_at": T0 + 900,
        "provider": "nous", "user_id": "u1"}),
    );
    assert_eq!(h.store.writes.len(), 3, "two busy refusals, then it lands");
    assert!(
        h.store.writes.iter().all(|w| matches!(w, SignInWrite::Rotated { replaces, .. } if replaces.0 == "old-at")),
        "every attempt replaces what the store holds"
    );
    assert_eq!(h.stored_access().as_deref(), Some("new-at"));

    // A store that keeps refusing is asked a bounded number of times.
    let mut h = H::oauth(Some(tokens("old-at", "old-rt", T0 + 30)));
    h.store.failing_writes = 99;
    h.start();
    let (op, _) = h.last_http("/auth/native/refresh");
    h.reply(
        op,
        200,
        json!({"access_token": "new-at", "refresh_token": "new-rt", "expires_at": T0 + 900,
        "provider": "nous", "user_id": "u1"}),
    );
    assert_eq!(h.store.writes.len(), 3);
}

#[test]
fn a_mint_401_rotates_the_bearer_once_and_mints_again() {
    let mut h = H::oauth(Some(fresh("revoked-at")));
    h.start();
    let (op, _) = h.last_http("/api/auth/ws-ticket");
    h.reply(op, 401, json!({"error": "unauthenticated", "reason": "invalid_token"}));
    let (op, request) = h.last_http("/auth/native/refresh");
    assert_eq!(body(&request)["refresh_token"], "rt-1");
    h.reply(op, 200, json!({"access_token": "at-2", "refresh_token": "rt-2", "expires_at": T0 + 900}));
    let (op, request) = h.last_http("/api/auth/ws-ticket");
    assert_eq!(header(&request, "Authorization"), Some("Bearer at-2"));
    h.reply(op, 200, json!({"ticket": "t"}));
    h.ready();
}

#[test]
fn a_second_mint_401_or_a_403_asks_for_a_sign_in_without_retrying() {
    let mut h = H::oauth(Some(fresh("at-1")));
    h.start();
    let (op, _) = h.last_http("/api/auth/ws-ticket");
    h.reply(op, 401, json!({}));
    let (op, _) = h.last_http("/auth/native/refresh");
    h.reply(op, 200, json!({"access_token": "at-2", "refresh_token": "rt-2", "expires_at": T0 + 900}));
    let (op, _) = h.last_http("/api/auth/ws-ticket");
    h.reply(op, 401, json!({}));
    assert!(matches!(h.gw.status(), Status::SignInRequired { reason } if reason.contains("even after renewing")));
    assert_eq!(h.http("/auth/native/refresh").len(), 1);
    assert!(h.gw.signed_in(), "a refused bearer is not a dead refresh token: the sign-in is kept");

    let mut h = H::oauth(Some(fresh("at-1")));
    h.start();
    let (op, _) = h.last_http("/api/auth/ws-ticket");
    h.reply(op, 403, json!({"detail": "forbidden"}));
    assert!(matches!(h.gw.status(), Status::SignInRequired { .. }));
    assert!(h.http("/auth/native/refresh").is_empty(), "a 403 is a policy refusal: no rotation");
}

#[test]
fn a_dead_refresh_token_drops_the_sign_in_and_fails_every_waiter() {
    let mut h = H::oauth(Some(tokens("old-at", "dead-rt", 0)));
    h.start();
    let rest = h.request(RestRequest::get("/api/sessions"));
    let (op, _) = h.last_http("/auth/native/refresh");
    h.reply(op, 401, json!({"error": "session_expired", "detail": "Refresh token expired or invalid"}));
    assert!(matches!(&h.store.writes[..], [SignInWrite::Dropped { rejected }] if rejected.0 == "old-at"));
    assert_eq!(h.stored_access(), None);
    assert!(matches!(h.gw.status(), Status::SignInRequired { .. }));
    assert!(matches!(h.rest_result(rest), Some(Err(RestError::SignInRequired(_)))));
    assert!(!h.gw.signed_in());
    assert!(h.http("/api/auth/ws-ticket").is_empty());
}

#[test]
fn a_set_without_a_refresh_token_is_dropped_once_it_needs_renewing() {
    let mut h = H::oauth(Some(tokens("at", "", T0 + 10)));
    h.start();
    assert!(h.http("/auth/native/refresh").is_empty());
    assert!(matches!(h.store.writes[..], [SignInWrite::Dropped { .. }]));
    assert_eq!(h.stored_access(), None);
    assert!(matches!(h.gw.status(), Status::SignInRequired { .. }));
}

#[test]
fn a_refresh_outage_or_a_malformed_answer_keeps_the_sign_in_and_retries_then_backs_off() {
    let mut h = H::oauth(Some(tokens("at", "rt", 0)));
    h.start();
    let (op, _) = h.last_http("/auth/native/refresh");
    h.reply(op, 503, json!({"detail": "Auth provider 'nous' unreachable"}));
    h.now = 250;
    h.feed(Input::TimerFired { timer: h.timer_at(250) });
    let (op, _) = h.last_http("/auth/native/refresh");
    h.reply(op, 200, json!({"token_type": "Bearer"}));
    h.now = 1_000;
    h.feed(Input::TimerFired { timer: h.timer_at(1_000) });
    let (op, _) = h.last_http("/auth/native/refresh");
    h.feed(Input::HttpFailed { op, failure: HttpFailure::Unreachable, message: "refused".into() });
    assert_eq!(h.http("/auth/native/refresh").len(), 3, "three attempts (withTransientRetries)");
    assert!(matches!(h.gw.status(), Status::Reconnecting { attempt: 1, .. }), "{:?}", h.gw.status());
    assert!(h.store.writes.is_empty(), "nothing to store: the sign-in is kept");
    assert_eq!(h.stored_access().as_deref(), Some("at"));
    assert!(h.gw.signed_in());
}

#[test]
fn a_ticket_answer_without_a_ticket_is_a_transient_failure() {
    let mut h = H::oauth(Some(fresh("at")));
    h.start();
    let (op, _) = h.last_http("/api/auth/ws-ticket");
    h.reply(op, 200, json!({}));
    assert!(matches!(h.gw.status(), Status::Minting));
    h.now = 250;
    h.feed(Input::TimerFired { timer: h.timer_at(250) });
    assert_eq!(h.http("/api/auth/ws-ticket").len(), 2);
}

// ---------------------------------------------------------------- OAuth REST

#[test]
fn a_gate_401_on_a_get_rotates_the_bearer_and_sends_it_again() {
    let mut h = H::oauth(Some(fresh("at-1")));
    let id = h.request(RestRequest::get("/api/sessions"));
    let (op, request) = h.last_http("/api/sessions");
    assert_eq!(header(&request, "Authorization"), Some("Bearer at-1"));
    assert_eq!(header(&request, "X-Hermes-Session-Token"), None);
    h.reply(op, 401, json!({"error": "unauthenticated", "reason": "invalid_token"}));
    let (op, _) = h.last_http("/auth/native/refresh");
    h.reply(op, 200, json!({"access_token": "at-2", "refresh_token": "rt-2", "expires_at": T0 + 900}));
    let (op, request) = h.last_http("/api/sessions");
    assert_eq!(header(&request, "Authorization"), Some("Bearer at-2"));
    h.reply(op, 200, json!([]));
    assert_eq!(h.rest_result(id).map(|r| r.map(|v| v.0)), Some(Ok(json!([]))));
}

#[test]
fn a_401_on_a_mutation_is_never_sent_twice_but_still_rotates_for_the_next_call() {
    let mut h = H::oauth(Some(fresh("at-1")));
    let id = h.request(RestRequest::new(hermes_platform::HttpMethod::Post, "/api/sessions").with_body(json!({})));
    let (op, _) = h.last_http("/api/sessions");
    h.reply(op, 401, json!({"error": "unauthenticated", "reason": "invalid_token"}));
    assert!(matches!(h.rest_result(id), Some(Err(RestError::Status { status: 401, .. }))));
    let (op, _) = h.last_http("/auth/native/refresh");
    h.reply(op, 200, json!({"access_token": "at-2", "refresh_token": "rt-2", "expires_at": T0 + 900}));
    assert_eq!(h.http("/api/sessions").len(), 1, "a POST is not replayed");
    h.request(RestRequest::get("/api/sessions"));
    assert_eq!(header(&h.last_http("/api/sessions").1, "Authorization"), Some("Bearer at-2"));
}

#[test]
fn a_route_401_that_is_not_the_gate_is_not_replayed() {
    let mut h = H::oauth(Some(fresh("at-1")));
    let id = h.request(RestRequest::get("/api/providers/test"));
    let (op, _) = h.last_http("/api/providers/test");
    h.reply(op, 401, json!({"detail": "upstream key rejected"}));
    assert!(matches!(h.rest_result(id), Some(Err(RestError::Status { status: 401, .. }))));
}

// ---------------------------------------------------------------- sign-in

/// Drive a sign-in up to the browser; returns (loopback op, the authorize URL).
fn to_browser(h: &mut H) -> (OpId, url::Url) {
    h.sign_in();
    let (op, request) = h.last_http("/api/status");
    assert_eq!(header(&request, "Authorization"), None, "the probe is public");
    assert_eq!(header(&request, "CF-Access-Client-Secret"), Some("cf-secret"));
    h.reply(op, 200, json!({"auth_required": true, "auth_flows": ["native_pkce"]}));
    let loopback = h
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::LoopbackListen { op } => Some(*op),
            _ => None,
        })
        .expect("a listener");
    h.feed(Input::LoopbackListening { op: loopback, port: 53682 });
    let url = h
        .effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::OpenBrowser { url, .. } => Some(url.0.clone()),
            _ => None,
        })
        .expect("a browser");
    (loopback, url::Url::parse(&url).expect("url"))
}

fn param(url: &url::Url, name: &str) -> String {
    url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned()).unwrap_or_default()
}

#[test]
fn a_sign_in_redeems_the_code_with_the_verifier_of_its_challenge_and_then_connects() {
    let mut h = H::oauth(None);
    h.start();
    assert!(matches!(h.gw.status(), Status::SignInRequired { .. }));
    let (loopback, url) = to_browser(&mut h);
    assert_eq!(url.as_str().split('?').next(), Some("https://gw.example/hermes/auth/native/authorize"));
    assert_eq!(param(&url, "code_challenge_method"), "S256");
    assert_eq!(param(&url, "redirect_uri"), "http://127.0.0.1:53682/callback");
    assert_eq!(h.sign_in_events(), [SignInEvent::BrowserOpened]);
    let state = param(&url, "state");

    // Browser noise is ignored; the redirect settles it.
    h.feed(Input::LoopbackRequest { op: loopback, target: Sensitive("/favicon.ico".into()) });
    assert!(h.http("/auth/native/token").is_empty());
    h.feed(Input::LoopbackRequest { op: loopback, target: Sensitive(format!("/callback?code=c0de&state={state}")) });
    assert!(h.effects.contains(&Effect::LoopbackClose { op: loopback }));
    let (op, request) = h.last_http("/auth/native/token");
    let sent = body(&request);
    assert_eq!(sent["code"], "c0de");
    assert_eq!(s256(sent["code_verifier"].as_str().expect("verifier")), param(&url, "code_challenge"));

    h.reply(
        op,
        200,
        json!({"access_token": "at-1", "refresh_token": "rt-1", "token_type": "Bearer",
        "expires_at": T0 + 900, "provider": "nous", "user_id": "u1"}),
    );
    assert_eq!(h.sign_in_events(), [SignInEvent::BrowserOpened, SignInEvent::Done]);
    assert!(matches!(&h.store.writes[..], [SignInWrite::SignedIn { issued_by, .. }] if issued_by == BASE));
    assert_eq!(h.store.set.as_ref().map(|s| s["refreshToken"].clone()), Some(json!("rt-1")));
    // The connection that waited for a sign-in goes on by itself.
    assert_eq!(header(&h.last_http("/api/auth/ws-ticket").1, "Authorization"), Some("Bearer at-1"));
    let logged = format!("{:?}{:?}", h.effects, h.events);
    assert!(!logged.contains("at-1") && !logged.contains("rt-1") && !logged.contains(&state), "{logged}");
}

#[test]
fn a_callback_with_another_state_is_refused_before_any_code_is_redeemed() {
    let mut h = H::oauth(None);
    let (loopback, _) = to_browser(&mut h);
    h.feed(Input::LoopbackRequest { op: loopback, target: Sensitive("/callback?code=evil&state=forged".into()) });
    assert!(h.effects.contains(&Effect::LoopbackClose { op: loopback }));
    assert!(h.http("/auth/native/token").is_empty());
    assert!(
        matches!(&h.sign_in_events()[..], [_, SignInEvent::Failed { reason }] if reason.contains("state mismatch"))
    );
    assert!(h.store.writes.is_empty());
    assert!(!h.gw.signing_in());
}

#[test]
fn a_gateway_without_native_pkce_or_a_timeout_or_no_browser_ends_the_sign_in() {
    let mut h = H::oauth(None);
    h.sign_in();
    let (op, _) = h.last_http("/api/status");
    h.reply(op, 200, json!({"auth_required": true, "auth_flows": []}));
    assert!(matches!(&h.sign_in_events()[..], [SignInEvent::Failed { reason }] if reason.contains("native_pkce")));
    assert!(!h.effects.iter().any(|e| matches!(e, Effect::LoopbackListen { .. })));

    let mut h = H::oauth(None);
    let (loopback, _) = to_browser(&mut h);
    h.now = crate::oauth::flow::LOGIN_TIMEOUT_MS;
    h.feed(Input::TimerFired { timer: h.timer_at(crate::oauth::flow::LOGIN_TIMEOUT_MS) });
    assert!(h.effects.contains(&Effect::LoopbackClose { op: loopback }));
    assert!(matches!(h.sign_in_events().last(), Some(SignInEvent::Failed { reason }) if reason.contains("timed out")));

    let mut h = H::oauth(None);
    let (loopback, _) = to_browser(&mut h);
    let browser = h
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::OpenBrowser { op, .. } => Some(*op),
            _ => None,
        })
        .expect("browser");
    h.feed(Input::BrowserFailed { op: browser, message: "no opener".into() });
    assert!(h.effects.contains(&Effect::LoopbackClose { op: loopback }));
    assert!(matches!(h.sign_in_events().last(), Some(SignInEvent::Failed { .. })));
}

#[test]
fn a_newer_sign_in_abandons_the_older_one_and_its_callback() {
    let mut h = H::oauth(None);
    let (first, _) = to_browser(&mut h);
    let (_, url) = to_browser(&mut h);
    assert!(h.effects.contains(&Effect::LoopbackClose { op: first }));
    let state = param(&url, "state");
    // The first listener's late redirect belongs to nobody.
    h.feed(Input::LoopbackRequest { op: first, target: Sensitive(format!("/callback?code=old&state={state}")) });
    assert!(h.http("/auth/native/token").is_empty());
    assert!(h.gw.signing_in());
}

#[test]
fn a_sign_in_landing_during_a_refresh_wins_and_the_refresh_answer_is_ignored() {
    let mut h = H::oauth(Some(tokens("old-at", "old-rt", 0)));
    h.start();
    let (refresh, _) = h.last_http("/auth/native/refresh");
    let (loopback, url) = to_browser(&mut h);
    let state = param(&url, "state");
    h.feed(Input::LoopbackRequest { op: loopback, target: Sensitive(format!("/callback?code=c&state={state}")) });
    let (op, _) = h.last_http("/auth/native/token");
    h.reply(op, 200, json!({"access_token": "login-at", "refresh_token": "login-rt", "expires_at": T0 + 900}));
    assert_eq!(header(&h.last_http("/api/auth/ws-ticket").1, "Authorization"), Some("Bearer login-at"));
    h.reply(refresh, 200, json!({"access_token": "stale-at", "refresh_token": "stale-rt", "expires_at": T0 + 900}));
    assert!(matches!(&h.store.writes[..], [SignInWrite::SignedIn { .. }]), "{:?}", h.store.writes);
    h.request(RestRequest::get("/api/sessions"));
    assert_eq!(header(&h.last_http("/api/sessions").1, "Authorization"), Some("Bearer login-at"));
}

#[test]
fn signing_out_forgets_the_sign_in_and_disconnects() {
    let mut h = H::oauth(Some(fresh("at")));
    h.start();
    let (op, _) = h.last_http("/api/auth/ws-ticket");
    h.reply(op, 200, json!({"ticket": "t"}));
    h.ready();
    let (call, out) = h.gw.call(Millis(0), "session.list", json!({}), hermes_proto::Timeout::Default);
    h.take(out);
    let out = h.gw.sign_out(Millis(0));
    h.take(out);
    assert_eq!(h.store.writes, [SignInWrite::SignedOut]);
    assert_eq!(h.stored_access(), None);
    let statuses: Vec<_> =
        h.events.iter().filter(|e| matches!(e, GatewayEvent::Status(Status::SignInRequired { .. }))).collect();
    assert_eq!(statuses.len(), 1, "one status for one sign-out: {statuses:?}");
    assert!(h.effects.iter().any(|e| matches!(e, Effect::WsClose { .. })));
    assert!(matches!(h.gw.status(), Status::SignInRequired { .. }));
    assert!(h.events.iter().any(|e| matches!(e, GatewayEvent::Failed { id, failure: CallFailure::Disconnected, .. }
        if *id == call)));
}

#[test]
fn tokens_adopted_from_the_store_resume_a_connection_waiting_for_a_sign_in() {
    let mut h = H::oauth(None);
    h.start();
    let out = h.gw.set_tokens(Millis(0), Some(fresh("from-store")));
    h.take(out);
    assert_eq!(header(&h.last_http("/api/auth/ws-ticket").1, "Authorization"), Some("Bearer from-store"));
    assert!(h.store.writes.is_empty(), "adopting what the store holds writes nothing back");
}

#[test]
fn a_token_gateway_has_no_sign_in() {
    let mut h = H::new(RemoteAuth::Token(Sensitive("t".into())));
    let (ok, out) = h.gw.sign_in(Millis(0), &LoginSeed::new([0; 32], [0; 24]), None);
    assert!(!ok && out.effects.is_empty());
    let out = h.gw.sign_out(Millis(0));
    h.take(out);
    assert!(h.store.writes.is_empty() && h.effects.is_empty());
}

// ---------------------------------------------------------------- the shared store (review M1, m3, m7)

/// The answer `/auth/native/refresh` gives with a new set.
fn rotated(access: &str, refresh: &str) -> Value {
    json!({"access_token": access, "refresh_token": refresh, "expires_at": T0 + 900, "provider": "nous", "user_id": "u1"})
}

#[test]
fn a_set_another_app_rotated_is_adopted_instead_of_replaying_a_dead_refresh_token() {
    let mut h = H::oauth(Some(tokens("old-at", "old-rt", T0 + 10)));
    // Electron (or the Webapp) renewed the sign-in meanwhile: old-rt is spent.
    h.store.set = Some(tokens("their-at", "their-rt", T0 + 900).to_stored().0);
    h.start();
    assert!(h.http("/auth/native/refresh").is_empty(), "a rotated-out refresh token is never sent");
    assert_eq!(header(&h.last_http("/api/auth/ws-ticket").1, "Authorization"), Some("Bearer their-at"));
    assert!(h.store.writes.is_empty());

    // Theirs needs renewing too: it is theirs that is renewed, and the rotation replaces theirs.
    let mut h = H::oauth(Some(tokens("old-at", "old-rt", T0 + 10)));
    h.store.set = Some(tokens("their-at", "their-rt", T0 + 5).to_stored().0);
    h.start();
    let (op, request) = h.last_http("/auth/native/refresh");
    assert_eq!(body(&request)["refresh_token"], "their-rt");
    h.reply(op, 200, rotated("new-at", "new-rt"));
    assert_eq!(h.stored_access().as_deref(), Some("new-at"));

    // Signed out elsewhere: nothing is renewed, and the connection waits for a sign-in.
    let mut h = H::oauth(Some(tokens("old-at", "old-rt", T0 + 10)));
    h.store.set = None;
    h.start();
    assert!(h.http("/auth/native/refresh").is_empty());
    assert!(matches!(h.gw.status(), Status::SignInRequired { .. }));
}

#[test]
fn a_rotation_the_store_could_not_take_is_replaced_by_the_next_one() {
    let mut h = H::oauth(Some(tokens("at-1", "rt-1", T0 + 10)));
    h.start();
    let (op, _) = h.last_http("/auth/native/refresh");
    h.store.busy = true;
    h.reply(op, 200, json!({"access_token": "at-2", "refresh_token": "rt-2", "expires_at": T0 + 20}));
    assert_eq!(h.stored_access().as_deref(), Some("at-1"), "the write failed: the store still holds at-1");
    h.store.busy = false;
    // at-2 is ours, though the store never got it: renewing it must not adopt the stale at-1.
    h.request(RestRequest::get("/api/sessions"));
    let (op, request) = h.last_http("/auth/native/refresh");
    assert_eq!(body(&request)["refresh_token"], "rt-2");
    h.reply(op, 200, rotated("at-3", "rt-3"));
    assert!(matches!(h.store.writes.last(), Some(SignInWrite::Rotated { replaces, .. }) if replaces.0 == "at-1"));
    assert_eq!(h.stored_access().as_deref(), Some("at-3"));
}

#[test]
fn a_rotation_another_app_beat_is_dropped_for_the_store_set() {
    let mut h = H::oauth(Some(tokens("at-1", "rt-1", T0 + 10)));
    h.start();
    let (op, _) = h.last_http("/auth/native/refresh");
    // Another writer lands its renewal while ours is in flight.
    h.store.set = Some(tokens("their-at", "their-rt", T0 + 900).to_stored().0);
    h.reply(op, 200, rotated("at-2", "rt-2"));
    assert_eq!(h.stored_access().as_deref(), Some("their-at"), "theirs stays");
    h.request(RestRequest::get("/api/sessions"));
    assert_eq!(header(&h.last_http("/api/sessions").1, "Authorization"), Some("Bearer their-at"));
}

#[test]
fn a_sign_in_the_store_refuses_does_not_count() {
    let mut h = H::oauth(None);
    h.start();
    h.store.refuse_sign_in = Some("\"Mock\" changed address while signing in; sign in again.".into());
    let (loopback, url) = to_browser(&mut h);
    let state = param(&url, "state");
    h.feed(Input::LoopbackRequest { op: loopback, target: Sensitive(format!("/callback?code=c&state={state}")) });
    let (op, _) = h.last_http("/auth/native/token");
    h.reply(op, 200, rotated("at-1", "rt-1"));
    assert!(
        matches!(h.sign_in_events().last(), Some(SignInEvent::Failed { reason }) if reason.contains("changed address"))
    );
    assert!(!h.sign_in_events().contains(&SignInEvent::Done));
    assert!(!h.gw.signed_in());
    assert!(h.http("/api/auth/ws-ticket").is_empty(), "the refused sign-in is never used");
}

#[test]
fn adopting_the_set_already_held_leaves_a_renewal_alone() {
    let set = tokens("old-at", "old-rt", T0 + 10);
    let mut h = H::oauth(Some(set.clone()));
    h.start();
    let (op, _) = h.last_http("/auth/native/refresh");
    let out = h.gw.set_tokens(Millis(0), Some(set));
    h.take(out);
    assert!(h.http("/api/auth/ws-ticket").is_empty(), "the waiters still wait for the renewal");
    h.reply(op, 200, rotated("new-at", "new-rt"));
    assert_eq!(header(&h.last_http("/api/auth/ws-ticket").1, "Authorization"), Some("Bearer new-at"));

    // Adopting "gone" signs out the waiters.
    let mut h = H::oauth(Some(tokens("old-at", "old-rt", T0 + 10)));
    let id = h.request(RestRequest::get("/api/sessions"));
    let out = h.gw.set_tokens(Millis(0), None);
    h.take(out);
    assert!(matches!(h.rest_result(id), Some(Err(RestError::SignInRequired(_)))));
}

#[test]
fn stopping_ends_a_sign_in_and_signing_out_a_stopped_client_keeps_it_stopped() {
    let mut h = H::oauth(None);
    let (loopback, _) = to_browser(&mut h);
    let out = h.gw.stop(Millis(0));
    h.take(out);
    assert!(h.effects.contains(&Effect::LoopbackClose { op: loopback }));
    assert!(!h.gw.signing_in());

    let mut h = H::oauth(Some(fresh("at")));
    let out = h.gw.sign_out(Millis(0));
    h.take(out);
    assert_eq!(*h.gw.status(), Status::Idle);
    assert_eq!(h.store.writes, [SignInWrite::SignedOut]);
}

#[test]
fn signing_out_during_a_renewal_ignores_its_answer() {
    let mut h = H::oauth(Some(tokens("at-1", "rt-1", T0 + 10)));
    h.start();
    let (op, _) = h.last_http("/auth/native/refresh");
    let out = h.gw.sign_out(Millis(0));
    h.take(out);
    h.reply(op, 200, rotated("at-2", "rt-2"));
    assert_eq!(h.stored_access(), None);
    assert!(!h.gw.signed_in());
    assert!(h.http("/api/auth/ws-ticket").is_empty());
}

// ---------------------------------------------------------------- REST details (review m1, m2, m4, m6)

#[test]
fn a_retry_after_a_rotation_is_sent_with_the_new_bearer() {
    let mut h = H::oauth(Some(fresh("at-1")));
    let id = h.request(RestRequest::get("/api/sessions"));
    let (op, _) = h.last_http("/api/sessions");
    h.reply(op, 401, json!({"error": "unauthenticated", "reason": "invalid_token"}));
    let (op, _) = h.last_http("/auth/native/refresh");
    h.reply(op, 200, rotated("at-2", "rt-2"));
    let (op, _) = h.last_http("/api/sessions");
    h.feed(Input::HttpFailed { op, failure: HttpFailure::Dropped, message: "reset".into() });
    let timer = h.timer_at(200);
    h.now = 200;
    h.feed(Input::TimerFired { timer });
    let sends = h.http("/api/sessions");
    assert_eq!(sends.len(), 3);
    assert_eq!(header(&sends[2].1, "Authorization"), Some("Bearer at-2"));
    h.reply(sends[2].0, 200, json!([]));
    assert_eq!(h.rest_result(id).map(|r| r.map(|v| v.0)), Some(Ok(json!([]))));
}

#[test]
fn a_route_401_does_not_rotate_the_sign_in() {
    let mut h = H::oauth(Some(fresh("at-1")));
    let id = h.request(RestRequest::new(hermes_platform::HttpMethod::Post, "/api/gateway-connections/x/reach"));
    let (op, _) = h.last_http("/reach");
    h.reply(op, 401, json!({"detail": "Sign in to this gateway first."}));
    assert!(matches!(h.rest_result(id), Some(Err(RestError::Status { status: 401, .. }))));
    assert!(h.http("/auth/native/refresh").is_empty());
    assert_eq!(h.store.reads, 0);
}

#[test]
fn auth_answers_never_reach_messages_and_paths_never_leave_the_prefix() {
    // A refresh answer echoing what was sent (FastAPI's 422 repeats the input).
    let mut h = H::oauth(Some(tokens("at-1", "rt-secret", T0 + 10)));
    h.start();
    let (op, _) = h.last_http("/auth/native/refresh");
    h.reply(op, 422, json!({"detail": [{"input": {"refresh_token": "rt-secret"}}]}));
    let shown = format!("{:?} {:?}", h.gw.status(), h.events);
    assert!(!shown.contains("rt-secret"), "{shown}");

    let mut h = H::oauth(Some(fresh("at-1")));
    let id = h.request(RestRequest::get("/../other-app/api/x"));
    assert!(matches!(h.rest_result(id), Some(Err(RestError::InvalidRequest(_)))));
    assert!(h.effects.is_empty());
}

#[test]
fn a_url_in_another_spelling_than_its_canonical_one_is_refused() {
    let token = || RemoteAuth::Token(Sensitive("t".into()));
    assert!(RemoteTarget::new("HTTPS://gw.example", Vec::new(), token()).is_err(), "would dial ws:// in clear");
    assert!(RemoteTarget::new("https://GW.example", Vec::new(), token()).is_err());
}
