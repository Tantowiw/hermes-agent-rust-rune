//! Fase 1 REST check: `Gateway::request` + the native driver against a real, isolated gateway.
//!
//! Every ticket purpose a desktop uses, through the production path (core picks the grant, mints
//! one ticket per attempt, the driver sends it once):
//!
//! - `native-http` for the launch profile (`GET /api/profiles`, `GET /api/status`) and for a named
//!   one (`GET /api/config?profile=<name>`);
//! - `native-profile-create` (`POST /api/profiles`);
//! - `native-profile-registry` (`PATCH` and `DELETE /api/profiles/<name>`).
//!
//! Then what the core relies on from the server, with raw effects: a ticket opens one request
//! only (the second use is `401`), and a ticket for another profile is `403
//! profile_scope_mismatch`.
//!
//! ```text
//! cargo run -p spike-gate --bin f1-rest -- --hermes ~/.local/bin/hermes
//! cargo run -p spike-gate --bin f1-rest        # finds hermes like the app (resolve_hermes)
//! ```

use hermes_gateway::{Gateway, GatewayConfig, GatewayEvent, Output, RestError, RestRequest, Status};
use hermes_native::Driver;
use hermes_platform::{
    Effect, HttpMethod, HttpRequest, HttpResponse, Input, OpId, Sensitive, TicketPurpose, TicketRequest, TicketScope,
};
use hermes_proto::{ChannelConfig, ClientIdentity};
use serde_json::{Value, json};
use spike_gate::isolation::{Isolation, arg};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

type R<T> = Result<T, String>;

/// Raw effects use ops far above the gateway's own, so their answers never reach it.
const RAW_OPS: u64 = 1 << 40;

struct Run {
    gw: Gateway,
    driver: Driver,
    rx: mpsc::UnboundedReceiver<Input>,
    events: Vec<GatewayEvent>,
    raw: u64,
}

impl Run {
    fn apply(&mut self, out: Output) {
        for effect in out.effects {
            self.driver.execute(effect);
        }
        for event in out.events {
            if let GatewayEvent::ServerRequest { id, method, .. } = &event {
                let msg = format!("f1-rest does not answer {method}");
                let (_, out) = self.gw.respond(id, Err(hermes_proto::RpcError::method_not_found(&msg)));
                for e in out.effects {
                    self.driver.execute(e);
                }
            }
            self.events.push(event);
        }
    }

    /// One input: to the gateway, or back to the caller when it answers a raw op.
    async fn next(&mut self, deadline: Instant, raw: Option<OpId>) -> R<Option<Input>> {
        let left = deadline.saturating_duration_since(Instant::now());
        let input = tokio::time::timeout(left, self.rx.recv())
            .await
            .map_err(|_| format!("timed out (status {:?})", self.gw.status()))?
            .ok_or("driver channel closed")?;
        let op = match &input {
            Input::TicketMinted { op, .. }
            | Input::TicketFailed { op, .. }
            | Input::HttpDone { op, .. }
            | Input::HttpFailed { op, .. } => Some(*op),
            _ => None,
        };
        if op.is_some() && op == raw {
            return Ok(Some(input));
        }
        let out = self.gw.handle(self.driver.now(), input);
        self.apply(out);
        if let Status::Failed { reason } = self.gw.status() {
            return Err(format!("gateway failed: {reason}"));
        }
        Ok(None)
    }

    async fn ready(&mut self, secs: u64) -> R<()> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while *self.gw.status() != Status::Ready {
            self.next(deadline, None).await?;
        }
        Ok(())
    }

    async fn rest(&mut self, request: RestRequest, secs: u64) -> Result<Value, RestError> {
        let (id, out) = self.gw.request(self.driver.now(), request);
        let from = self.events.len();
        self.apply(out);
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let done = self.events[from..].iter().find_map(|e| match e {
                GatewayEvent::Rest { id: i, result } if *i == id => Some(result.clone()),
                _ => None,
            });
            if let Some(result) = done {
                return result.map(|v| v.0);
            }
            if let Err(e) = self.next(deadline, None).await {
                return Err(RestError::Transport { failure: hermes_platform::HttpFailure::TimedOut, message: e });
            }
        }
    }

    /// Execute one raw effect and wait for its answer.
    async fn raw(&mut self, make: impl FnOnce(OpId) -> Effect) -> R<Input> {
        self.raw += 1;
        let op = OpId(RAW_OPS + self.raw);
        self.driver.execute(make(op));
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(input) = self.next(deadline, Some(op)).await? {
                return Ok(input);
            }
        }
    }

    async fn ticket(&mut self, scope: TicketScope) -> R<Sensitive<String>> {
        let ticket = TicketRequest { purpose: TicketPurpose::NativeHttp, scope };
        match self.raw(|op| Effect::MintTicket { op, ticket }).await? {
            Input::TicketMinted { ticket, .. } => Ok(ticket),
            other => Err(format!("mint: {other:?}")),
        }
    }

    async fn send_raw(&mut self, url: String, ticket: &Sensitive<String>) -> R<HttpResponse> {
        let request = HttpRequest {
            method: HttpMethod::Get,
            url,
            headers: vec![("Content-Type".into(), "application/json".into())],
            secret_headers: vec![("X-Hermes-Gateway-Ticket".into(), ticket.clone())],
            body: None,
            timeout_ms: 30_000,
        };
        match self.raw(|op| Effect::Http { op, request }).await? {
            Input::HttpDone { response, .. } => Ok(response),
            other => Err(format!("http: {other:?}")),
        }
    }
}

fn ok(name: &str, detail: impl std::fmt::Display) {
    println!("  PASS {name:<40} {detail}");
}

fn names(listing: &Value) -> Vec<String> {
    listing["profiles"]
        .as_array()
        .map(|ps| ps.iter().filter_map(|p| p["name"].as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

fn rest_err(what: &str) -> impl Fn(RestError) -> String + '_ {
    move |e| format!("{what}: {e}")
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut iso = Isolation::new("hermes-f1-rest", arg("--hermes").map(PathBuf::from));
    println!("F1 REST (isolated under {})", iso.root.display());
    let outcome = tokio::select! {
        r = run(&mut iso) => r,
        _ = tokio::signal::ctrl_c() => Err("interrupted".into()),
    };
    iso.cleanup();
    match outcome {
        Ok(()) => {
            println!("  gate                                     PASS");
            std::process::exit(0);
        }
        Err(e) => {
            println!("  FAIL {e}");
            println!("  gate                                     FAIL");
            std::process::exit(1);
        }
    }
}

async fn run(iso: &mut Isolation) -> R<()> {
    let (found, facts) = iso.resolve().await?;
    ok("hermes", found);
    iso.start_mock(20, 0.0).await?;
    let (tx, rx) = mpsc::unbounded_channel();
    let identity =
        ClientIdentity { kind: "desktop".into(), name: "hermes-desktop-rune".into(), version: "0.0.0-f1".into() };
    let mut r = Run {
        gw: Gateway::new(GatewayConfig::new(ChannelConfig::new(Some(identity)))),
        driver: match facts {
            Some(facts) => Driver::new(tx).with_local(iso.hermes.clone(), facts),
            None => Driver::new(tx).with_discovery(iso.hermes.clone()),
        },
        rx,
        events: Vec::new(),
        raw: 0,
    };

    let t = Instant::now();
    let out = r.gw.start(r.driver.now());
    r.apply(out);
    r.ready(300).await?;
    ok("start -> Ready", format!("{:.1} s", t.elapsed().as_secs_f64()));

    // 1. native-http, launch profile.
    let t = Instant::now();
    let listing = r.rest(RestRequest::get("/api/profiles"), 30).await.map_err(rest_err("GET /api/profiles"))?;
    if !names(&listing).iter().any(|n| n == "default") {
        return Err(format!("no default profile in {listing}"));
    }
    ok("GET /api/profiles (native-http)", format!("{:?} in {} ms", names(&listing), t.elapsed().as_millis()));
    let status = r.rest(RestRequest::get("/api/status"), 30).await.map_err(rest_err("GET /api/status"))?;
    ok("GET /api/status", format!("version {}", status["version"]));

    // 2. native-profile-create.
    let created = r
        .rest(RestRequest::new(HttpMethod::Post, "/api/profiles").with_body(json!({"name": "rune-rest"})), 120)
        .await
        .map_err(rest_err("POST /api/profiles"))?;
    let listing = r.rest(RestRequest::get("/api/profiles"), 30).await.map_err(rest_err("GET /api/profiles"))?;
    if !names(&listing).iter().any(|n| n == "rune-rest") {
        return Err(format!("created profile missing from {listing}"));
    }
    ok("POST /api/profiles (native-profile-create)", format!("{}", created["name"]));

    // 3. native-http for a named profile. The gateway rescans what it serves after a create; for a
    // moment the ticket or the request may be refused (gateway-ssh-clients.md: retry).
    let t = Instant::now();
    let mut refusals = 0;
    let config = loop {
        match r.rest(RestRequest::get("/api/config?profile=rune-rest"), 30).await {
            Ok(v) => break v,
            Err(e @ (RestError::Ticket(_) | RestError::Status { status: 401, .. })) if t.elapsed().as_secs() < 60 => {
                refusals += 1;
                if refusals == 1 {
                    println!("       (while the gateway rescans: {e})");
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(e) => return Err(format!("GET /api/config?profile=rune-rest: {e}")),
        }
    };
    if !config.is_object() {
        return Err(format!("config is not an object: {config}"));
    }
    ok(
        "GET /api/config?profile= (named profile)",
        format!("{} ms, {refusals} refusals first", t.elapsed().as_millis()),
    );

    // 4. What the core relies on: one request per ticket, one profile per ticket.
    let origin = discovered_origin(&r)?;
    let ticket = r.ticket(TicketScope::Launch).await?;
    let first = r.send_raw(format!("{origin}/api/status"), &ticket).await?;
    let second = r.send_raw(format!("{origin}/api/status"), &ticket).await?;
    if (first.status, second.status) != (200, 401) {
        return Err(format!("ticket reuse: first {} then {} (want 200, 401)", first.status, second.status));
    }
    ok("a ticket opens exactly one request", "200, then 401 on reuse");
    let ticket = r.ticket(TicketScope::Launch).await?;
    let foreign = r.send_raw(format!("{origin}/api/config?profile=rune-rest"), &ticket).await?;
    let body = String::from_utf8_lossy(&foreign.body).into_owned();
    if foreign.status != 403 || !body.contains("profile_scope_mismatch") {
        return Err(format!("launch ticket on another profile: {} {body}", foreign.status));
    }
    ok("a ticket opens one profile only", "403 profile_scope_mismatch");

    // 5. native-profile-registry: rename, then delete.
    let renamed = r
        .rest(
            RestRequest::new(HttpMethod::Patch, "/api/profiles/rune-rest").with_body(json!({"new_name": "rune-rest2"})),
            120,
        )
        .await
        .map_err(rest_err("PATCH /api/profiles/rune-rest"))?;
    ok("PATCH /api/profiles/<name> (registry)", format!("{}", renamed["name"]));
    let deleted = r
        .rest(RestRequest::new(HttpMethod::Delete, "/api/profiles/rune-rest2"), 120)
        .await
        .map_err(rest_err("DELETE /api/profiles/rune-rest2"))?;
    let listing = r.rest(RestRequest::get("/api/profiles"), 30).await.map_err(rest_err("GET /api/profiles"))?;
    if names(&listing).iter().any(|n| n.starts_with("rune-rest")) {
        return Err(format!("deleted profile still listed: {listing}"));
    }
    ok("DELETE /api/profiles/<name> (registry)", format!("{deleted}"));

    // 6. Errors map: a route this gateway lacks.
    match r.rest(RestRequest::get("/api/does-not-exist"), 30).await {
        Err(RestError::Status { status: 404, .. } | RestError::Html { .. }) => ok("missing route", "404 / HTML"),
        other => return Err(format!("missing route: {other:?}")),
    }

    let out = r.gw.stop(r.driver.now());
    r.apply(out);
    Ok(())
}

/// The API origin the gateway discovered.
fn discovered_origin(r: &Run) -> R<String> {
    r.gw.api_origin().map(str::to_owned).ok_or_else(|| "no discovered origin".into())
}
