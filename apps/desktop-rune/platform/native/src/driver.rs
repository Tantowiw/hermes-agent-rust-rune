//! Executes core effects with tokio and reports inputs.
//!
//! Logging: tungstenite logs the raw upgrade request at `trace` level (target
//! `tungstenite::handshake::client`), and that request carries the ticket subprotocol. Any log
//! subscriber an app installs must keep that target below `trace` (the contract: "a client must
//! not log them", `gateway-ssh-clients.md`).

use crate::attach::{ATTACH_TIMEOUT, Attach, AttachError, HermesCommand, attach_within};
use crate::clock::Clock;
use crate::resolve::{LocalFacts, resolve_hermes};
use crate::tickets::TicketServer;
use crate::update_gate::{HostFacts, read_marker, update_hold};
use futures_util::{SinkExt, StreamExt};
use hermes_gateway::update_marker::MarkerFile;
use hermes_platform::{
    ConnId, DiscoverFailure, Effect, Input, Millis, OpId, Sensitive, TicketFailure, TicketPurpose, TicketScope, TimerId,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as SyncMutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

/// How long a WebSocket may take to open (the Node client's ready timer is 15 s).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long to wait for the peer's Close after sending ours.
const CLOSE_GRACE: Duration = Duration::from_secs(1);
/// Timers sleep in slices of at most this, checking the suspend-aware clock between them:
/// tokio's own clock stops while the machine sleeps, so a timer due during a nap fires within
/// this much of waking instead of the nap's length later.
const TIMER_SLICE: Duration = Duration::from_secs(1);
/// `hermes gateway restart` drains in-flight turns before the owner exits; the client is bounded
/// so a wedged drain cannot hang discovery (`GATEWAY_RESTART_CLIENT_TIMEOUT_MS`).
const RESTART_TIMEOUT: Duration = Duration::from_secs(120);
/// How often to re-attach while a stale owner's restart runs (`STALE_RESTART_POLL_MS`).
const STALE_RESTART_POLL: Duration = Duration::from_secs(1);

/// How long a CLI `update_paused` answer is believed before the CLI is asked again (Electron
/// re-asks its checkout helper every `HELD_REPROBE_MS`); the marker file is still read on every
/// look.
const FENCE_REPROBE_MS: u64 = 5_000;

/// Where the `hermes` for [`Effect::Discover`] comes from.
#[derive(Clone)]
enum Source {
    /// Exactly this command.
    Fixed(HermesCommand),
    /// [`resolve_hermes`] with the template's home and environment.
    Resolve { template: HermesCommand, facts: LocalFacts },
}

/// Everything discoveries share.
struct Local {
    source: Source,
    /// The root Hermes home whose update marker gates discovery.
    update_root: Option<PathBuf>,
    /// The last good resolution: reused until running it fails (Electron memoizes the launcher
    /// probe too: it can take seconds and runs the passive update check).
    resolved: SyncMutex<Option<HermesCommand>>,
    /// Process facts for the gate, remembered for one wait.
    host: HostFacts,
    /// Until when the CLI's `update_paused` answer stands.
    fenced_until: SyncMutex<Option<Millis>>,
    /// Stale-owner restarts by (owner profile, gateway code, client code): `false` while the
    /// restart client runs, `true` once it exited.
    restarts: SyncMutex<HashMap<String, watch::Receiver<bool>>>,
    clock: Clock,
}

impl Local {
    fn new(source: Source, clock: Clock) -> Local {
        let home = match &source {
            Source::Fixed(cmd) => cmd.home.clone(),
            Source::Resolve { template, .. } => template.home.clone(),
        };
        Local {
            update_root: home.map(|h| crate::store::Stores::for_hermes_home(&h).root().to_path_buf()),
            source,
            resolved: SyncMutex::default(),
            host: HostFacts::default(),
            fenced_until: SyncMutex::default(),
            restarts: SyncMutex::default(),
            clock,
        }
    }
}

/// A mutex nothing panics under; recover the data if something ever did.
fn lock<T>(m: &SyncMutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Outgoing {
    Text(String),
    Close(u16, String),
}

/// Runs inside a tokio runtime. Effects go in through [`Driver::execute`]; inputs come out on the
/// channel given to [`Driver::new`].
pub struct Driver {
    clock: Clock,
    inputs: mpsc::UnboundedSender<Input>,
    sockets: HashMap<ConnId, mpsc::UnboundedSender<Outgoing>>,
    timers: HashMap<TimerId, AbortHandle>,
    /// The ticket channel of the instance last discovered (or given with [`Driver::with_tickets`]).
    tickets: Arc<Mutex<Option<TicketServer>>>,
    /// How [`Effect::Discover`] runs `hermes`.
    local: Option<Arc<Local>>,
    /// The newest [`Effect::Discover`]; only its ticket channel may be installed, so a slow,
    /// older discovery cannot replace the channel of a newer one.
    newest_discover: Arc<AtomicU64>,
    /// The HTTP client, built on the first [`Effect::Http`] (loading the system trust store).
    http: Option<Result<reqwest::Client, String>>,
}

impl Driver {
    pub fn new(inputs: mpsc::UnboundedSender<Input>) -> Driver {
        Driver {
            clock: Clock::new(),
            inputs,
            sockets: HashMap::new(),
            timers: HashMap::new(),
            tickets: Arc::new(Mutex::new(None)),
            local: None,
            newest_discover: Arc::new(AtomicU64::new(0)),
            http: None,
        }
    }

    /// Mint tickets for [`Effect::MintTicket`] over this channel.
    pub fn with_tickets(mut self, tickets: TicketServer) -> Driver {
        self.tickets = Arc::new(Mutex::new(Some(tickets)));
        self
    }

    /// Answer [`Effect::Discover`] by running exactly this `hermes` (`attach`, then
    /// `tickets --serve`). Without a home it gets the machine's ([`crate::resolve_hermes_home`]):
    /// the gate and the CLI must agree on it, and Electron always passes `HERMES_HOME`.
    pub fn with_discovery(mut self, mut hermes: HermesCommand) -> Driver {
        if hermes.home.is_none() {
            hermes.home = crate::home::resolve_hermes_home();
        }
        self.local = Some(Arc::new(Local::new(Source::Fixed(hermes), self.clock)));
        self
    }

    /// Answer [`Effect::Discover`] with the `hermes` [`resolve_hermes`] finds (an install made
    /// while the app waits is picked up), run with `template`'s environment and home (the
    /// resolved home, `facts.hermes_home`, when it has none). Its program is ignored.
    pub fn with_local(mut self, mut template: HermesCommand, facts: LocalFacts) -> Driver {
        if template.home.is_none() {
            template.home = Some(facts.hermes_home.clone());
        }
        self.local = Some(Arc::new(Local::new(Source::Resolve { template, facts }, self.clock)));
        self
    }

    /// Milliseconds since the driver started, counting time the machine slept ([`Clock`]).
    pub fn now(&self) -> Millis {
        self.clock.now()
    }

    pub fn execute(&mut self, effect: Effect) {
        // Forget sockets whose task has ended (closed by the peer, failed, finished).
        self.sockets.retain(|_, tx| !tx.is_closed());
        self.timers.retain(|_, task| !task.is_finished());
        match effect {
            Effect::WsOpen { conn, url, subprotocols, secret_subprotocols } => {
                self.open(conn, url, subprotocols, secret_subprotocols);
            }
            Effect::WsSendText { conn, text } => {
                if let Some(tx) = self.sockets.get(&conn) {
                    let _ = tx.send(Outgoing::Text(text));
                }
            }
            Effect::WsClose { conn, code, reason } => {
                if let Some(tx) = self.sockets.remove(&conn) {
                    let _ = tx.send(Outgoing::Close(code, reason));
                }
            }
            Effect::TimerSet { timer, at } => {
                if let Some(old) = self.timers.remove(&timer) {
                    old.abort();
                }
                let inputs = self.inputs.clone();
                let clock = self.clock;
                let task = tokio::spawn(async move {
                    loop {
                        let left = at.since(clock.now());
                        if left == 0 {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(left).min(TIMER_SLICE)).await;
                    }
                    let _ = inputs.send(Input::TimerFired { timer });
                });
                self.timers.insert(timer, task.abort_handle());
            }
            Effect::TimerCancel { timer } => {
                if let Some(old) = self.timers.remove(&timer) {
                    old.abort();
                }
            }
            Effect::Discover { op, start } => self.discover(op, start),
            Effect::Http { op, request } => {
                // A client that failed to build (no trust store yet) is built again next time.
                if !matches!(self.http, Some(Ok(_))) {
                    self.http = Some(crate::http::client());
                }
                let client = self.http.clone().unwrap_or_else(|| Err("no HTTP client".into()));
                let inputs = self.inputs.clone();
                tokio::spawn(async move {
                    let _ = inputs.send(crate::http::send(client, op, request).await);
                });
            }
            Effect::MintTicket { op, ticket } => {
                let inputs = self.inputs.clone();
                let profile = match &ticket.scope {
                    TicketScope::Host | TicketScope::Launch => None,
                    TicketScope::Profile(p) => Some(p.clone()),
                };
                if ticket.purpose == TicketPurpose::Interactive && profile.is_some() {
                    let reason = "invalid_request: an interactive ticket is host scope".to_owned();
                    let _ = inputs.send(Input::TicketFailed { op, reason, failure: TicketFailure::Refused });
                    return;
                }
                let server = self.tickets.clone();
                // `mint` bounds its own wait, so the lock is never held forever.
                tokio::spawn(async move {
                    let mut slot = server.lock().await;
                    let minted = match slot.as_mut() {
                        Some(server) => server
                            .mint(ticket.purpose, profile.as_deref())
                            .await
                            .map_err(|e| (e.to_string(), e.failure())),
                        None => Err((
                            "no ticket channel: discover the gateway first".to_owned(),
                            TicketFailure::Unavailable,
                        )),
                    };
                    let _ = inputs.send(match minted {
                        Ok(t) => Input::TicketMinted { op, ticket: t },
                        Err((reason, failure)) => Input::TicketFailed { op, reason, failure },
                    });
                });
            }
        }
    }

    fn discover(&mut self, op: OpId, start: bool) {
        let inputs = self.inputs.clone();
        let Some(local) = self.local.clone() else {
            let reason = "no discovery configured (Driver::with_discovery)".to_owned();
            let _ = inputs.send(Input::DiscoverFailed { op, reason, failure: DiscoverFailure::Permanent });
            return;
        };
        self.newest_discover.fetch_max(op.0, Ordering::SeqCst);
        let slot = self.tickets.clone();
        let newest = self.newest_discover.clone();
        tokio::spawn(async move {
            let ctx = Discover { op, start, slot: &slot, newest: &newest, local: &local };
            let _ = inputs.send(ctx.run().await);
        });
    }

    fn open(&mut self, conn: ConnId, url: String, subprotocols: Vec<String>, secret: Vec<Sensitive<String>>) {
        let (tx, rx) = mpsc::unbounded_channel::<Outgoing>();
        self.sockets.insert(conn, tx);
        tokio::spawn(run_socket(conn, url, subprotocols, secret, rx, self.inputs.clone()));
    }
}

struct Discover<'a> {
    op: OpId,
    start: bool,
    slot: &'a Mutex<Option<TicketServer>>,
    newest: &'a AtomicU64,
    local: &'a Arc<Local>,
}

/// The wait text while the CLI's own fence holds (the boot screen's wording in `electron/main.ts`).
const UPDATE_FINISHING: &str = "An update is finishing; Hermes will start automatically when it completes.";

impl Discover<'_> {
    fn failed(&self, reason: String, failure: DiscoverFailure) -> Input {
        Input::DiscoverFailed { op: self.op, reason, failure }
    }

    /// `Some` (the text to show) while an update owns the install. A look that finds none ends
    /// the wait, and with it the remembered process facts.
    async fn update_hold(&self) -> Option<String> {
        let local = self.local.clone();
        tokio::task::spawn_blocking(move || {
            let root = local.update_root.as_deref()?;
            let hold = update_hold(root, &local.host).map(|h| h.message());
            if hold.is_none() {
                local.host.end_wait();
            }
            hold
        })
        .await
        .ok()
        .flatten()
    }

    /// Whether the marker file exists at all (dead or alive).
    async fn marker_exists(&self) -> bool {
        let Some(root) = self.local.update_root.clone() else { return false };
        tokio::task::spawn_blocking(move || read_marker(&root) != MarkerFile::Absent).await.unwrap_or(false)
    }

    fn attach_failed(&self, e: &AttachError) -> Input {
        if e.is_update_paused() {
            *lock(&self.local.fenced_until) = Some(self.local.clock.now().plus(FENCE_REPROBE_MS));
            return self.failed(UPDATE_FINISHING.to_owned(), DiscoverFailure::UpdateInProgress);
        }
        self.failed(e.to_string(), discover_failure(e.is_permanent()))
    }

    /// The command to run, and whether it came from the memo.
    async fn hermes(&self) -> Result<(HermesCommand, bool), Input> {
        let (template, facts) = match &self.local.source {
            Source::Fixed(cmd) => return Ok((cmd.clone(), false)),
            Source::Resolve { template, facts } => (template, facts),
        };
        if let Some(cmd) = lock(&self.local.resolved).clone() {
            return Ok((cmd, true));
        }
        match resolve_hermes(template, facts).await {
            Ok(resolved) => {
                *lock(&self.local.resolved) = Some(resolved.command.clone());
                Ok((resolved.command, false))
            }
            // A killed update's surviving child may still be rewriting the checkout while its
            // marker is dead: a failed probe then says nothing about the install. Look again.
            Err(e) if self.marker_exists().await => {
                Err(self.failed(format!("{e} (an update marker is present)"), DiscoverFailure::Retryable))
            }
            Err(e) => Err(self.failed(e.to_string(), DiscoverFailure::Permanent)),
        }
    }

    /// The update gate, `hermes` resolution, `attach` (restarting a stale owner once), then the
    /// ticket channel of the same instance: the current one when it still serves that instance,
    /// else a fresh `tickets --serve` (replacing the previous one).
    async fn run(&self) -> Input {
        // While an update owns the install, not even the CLI runs: the checkout under it is
        // being replaced (`waitForUpdateToFinish` parks before resolving anything).
        if let Some(reason) = self.update_hold().await {
            return self.failed(reason, DiscoverFailure::UpdateInProgress);
        }
        if lock(&self.local.fenced_until).is_some_and(|until| self.local.clock.now() < until) {
            return self.failed(UPDATE_FINISHING.to_owned(), DiscoverFailure::UpdateInProgress);
        }
        let (hermes, memoized) = match self.hermes().await {
            Ok(found) => found,
            Err(input) => return input,
        };
        let attached = match attach_within(&hermes, self.start, ATTACH_TIMEOUT).await {
            Ok(a) => a,
            // The remembered `hermes` no longer runs (uninstalled, moved): resolve afresh next time.
            Err(e @ (AttachError::CannotRun(_) | AttachError::NoJson { .. })) if memoized => {
                *lock(&self.local.resolved) = None;
                return self.failed(e.to_string(), DiscoverFailure::Retryable);
            }
            Err(e) => return self.attach_failed(&e),
        };
        *lock(&self.local.fenced_until) = None;
        let attached = match self.settle_stale(&hermes, attached).await {
            Ok(a) => a,
            Err(input) => return input,
        };
        self.open_tickets(&hermes, attached).await
    }

    /// A ready owner running other code than this CLI (it outlived `hermes update`) is restarted
    /// once before attaching: attaching would pin it, and it answers model calls 503 "Restart
    /// required" (`ensureLocalGateway` + `createStaleGatewayRestarter`). One restart per (owner
    /// profile, gateway code, client code) per driver: concurrent discoveries share it, and an
    /// owner a restart cannot move (a service pinned to another checkout) is then attached as is.
    async fn settle_stale(&self, hermes: &HermesCommand, attached: Attach) -> Result<Attach, Input> {
        let (Some((gateway, client)), Some(endpoint)) = (attached.stale_code(), attached.endpoint.clone()) else {
            return Ok(attached);
        };
        if attached.state != "ready" {
            return Ok(attached);
        }
        let profile = endpoint.owner_profile();
        let key = format!("{profile}\n{gateway}\n{client}").to_lowercase();
        let pending = lock(&self.local.restarts).get(&key).cloned();
        let done = match pending {
            Some(done) if !*done.borrow() => done,
            // Restarted once already and still stale: attach as is.
            Some(_) => return Ok(attached),
            None => {
                if let Some(reason) = self.update_hold().await {
                    return Err(self.failed(reason, DiscoverFailure::UpdateInProgress));
                }
                let mut restarts = lock(&self.local.restarts);
                match restarts.get(&key) {
                    // Another discovery got there between the two looks: join it.
                    Some(existing) => existing.clone(),
                    None => {
                        let (tx, rx) = watch::channel(false);
                        restarts.insert(key, rx.clone());
                        let hermes = hermes.clone();
                        tokio::spawn(async move {
                            restart_owner(&hermes, &profile).await;
                            let _ = tx.send(true);
                        });
                        rx
                    }
                }
            }
        };
        self.reattach_during_restart(hermes, done, &endpoint.instance_id).await
    }

    /// Re-attach while the restart runs, without waiting for it to finish: the first answer that
    /// is no longer the stale owner wins (its restart wait, which still owns turns parked on an
    /// approval only this client can answer; or a replacement). Once the restart client exited,
    /// whatever answers next is final (`reensureDuringRestart`).
    async fn reattach_during_restart(
        &self,
        hermes: &HermesCommand,
        mut done: watch::Receiver<bool>,
        stale_instance: &str,
    ) -> Result<Attach, Input> {
        // Also set when the restart task went away without saying so.
        let mut finished = false;
        loop {
            let last = finished || *done.borrow();
            match attach_within(hermes, self.start, ATTACH_TIMEOUT).await {
                Ok(a) => {
                    let replaced =
                        a.state == "ready" && a.endpoint.as_ref().is_some_and(|e| e.instance_id != stale_instance);
                    if last || replaced || a.is_restart_wait() {
                        return Ok(a);
                    }
                }
                // Not ready yet (the old owner is draining, the new one starting): keep looking
                // until the restart is over. A CLI that cannot answer at all, or an update that
                // fenced the install meanwhile, ends it now.
                Err(e @ (AttachError::NotReady { .. } | AttachError::TimedOut { .. }))
                    if !last && !e.is_update_paused() => {}
                Err(e) => return Err(self.attach_failed(&e)),
            }
            if let Ok(Err(_)) = tokio::time::timeout(STALE_RESTART_POLL, done.changed()).await {
                finished = true;
            }
        }
    }

    async fn open_tickets(&self, hermes: &HermesCommand, attached: Attach) -> Input {
        let op = self.op;
        let (Some(url), Some(endpoint)) = (attached.ws_url(), attached.endpoint.clone()) else {
            return self.failed("attach returned no endpoint".into(), DiscoverFailure::Retryable);
        };
        let reusable = |current: &Option<TicketServer>| {
            current.as_ref().is_some_and(|s| !s.is_poisoned() && s.endpoint.instance_id == endpoint.instance_id)
        };
        if reusable(&*self.slot.lock().await) {
            return Input::Discovered { op, url, api_origin: endpoint.api_origin, instance_id: endpoint.instance_id };
        }
        let server = match TicketServer::start(hermes).await {
            Ok(server) => server,
            Err(e) => {
                return self.failed(format!("tickets --serve: {e}"), discover_failure(e.code == "unsupported"));
            }
        };
        if server.endpoint.instance_id != endpoint.instance_id {
            server.shutdown().await;
            return self.failed("the gateway was replaced while attaching".into(), DiscoverFailure::Retryable);
        }
        let mut current = self.slot.lock().await;
        if reusable(&current) {
            drop(current);
            server.shutdown().await;
        } else if self.newest.load(Ordering::SeqCst) != op.0 && current.as_ref().is_some_and(|s| !s.is_poisoned()) {
            // A newer discovery installed a working channel (of another instance, or `reusable`
            // would have said so): this older answer must not replace it. Nor may it say
            // `Discovered`: its caller would mint from a channel for another gateway.
            drop(current);
            server.shutdown().await;
            return self.failed("superseded by a newer discovery".into(), DiscoverFailure::Retryable);
        } else if let Some(previous) = current.replace(server) {
            // No working channel at all (none yet, or poisoned): this one is better than nothing,
            // older or not. Every concurrent discovery that says `Discovered` leaves one behind.
            tokio::spawn(previous.shutdown());
        }
        Input::Discovered { op, url, api_origin: endpoint.api_origin, instance_id: endpoint.instance_id }
    }
}

/// `hermes --profile P gateway restart --detach` (without a service, the CLI would otherwise run
/// the replacement as this bounded client, a child its timeout kills). A runtime older than
/// `--detach` rejects the flag (exit 2): it gets the plain restart, which still works wherever a
/// service owns the gateway (`runGatewayOwnerRestart`). The outcome is not judged here: the
/// re-attach reports what answers.
async fn restart_owner(hermes: &HermesCommand, profile: &str) {
    let run = |detach: bool| {
        let mut args = vec!["--profile", profile, "gateway", "restart"];
        if detach {
            args.push("--detach");
        }
        let mut cmd = hermes.command(args);
        async move { tokio::time::timeout(RESTART_TIMEOUT, cmd.output()).await.ok().and_then(Result::ok) }
    };
    if let Some(out) = run(true).await
        && out.status.code() == Some(2)
        && rejects_detach(&String::from_utf8_lossy(&out.stderr))
    {
        let _ = run(false).await;
    }
}

/// argparse's refusal of `--detach` (`unrecognized arguments: ... --detach`).
fn rejects_detach(stderr: &str) -> bool {
    stderr.lines().any(|l| l.split_once("unrecognized arguments:").is_some_and(|(_, rest)| rest.contains("--detach")))
}

const fn discover_failure(permanent: bool) -> DiscoverFailure {
    if permanent { DiscoverFailure::Permanent } else { DiscoverFailure::Retryable }
}

async fn run_socket(
    conn: ConnId,
    url: String,
    subprotocols: Vec<String>,
    secret: Vec<Sensitive<String>>,
    mut rx: mpsc::UnboundedReceiver<Outgoing>,
    inputs: mpsc::UnboundedSender<Input>,
) {
    let fail = |message: String| {
        let _ = inputs.send(Input::WsFailed { conn, message });
    };
    let mut request = match url.as_str().into_client_request() {
        Ok(r) => r,
        Err(e) => return fail(format!("bad url: {e}")),
    };
    let protocols: Vec<String> = subprotocols.into_iter().chain(secret.into_iter().map(|s| s.0)).collect();
    if !protocols.is_empty() {
        match HeaderValue::from_str(&protocols.join(", ")) {
            Ok(v) => {
                request.headers_mut().insert("Sec-WebSocket-Protocol", v);
            }
            Err(_) => return fail("invalid subprotocol".into()),
        }
    }
    // No Origin header: the gateway refuses browser-shaped dials on this socket. Nagle off: the
    // stream is many small frames.
    let connect = tokio_tungstenite::connect_async_with_config(request, None, true);
    let opened = tokio::select! {
        r = tokio::time::timeout(CONNECT_TIMEOUT, connect) => r,
        // A WsClose (or the driver dropping this socket) while still connecting cancels it.
        _ = rx.recv() => return,
    };
    let (stream, response) = match opened {
        Err(_) => return fail(format!("no WebSocket after {} s", CONNECT_TIMEOUT.as_secs())),
        // A gateway refusing the upgrade (bad ticket, Origin, not ready) answers with an HTTP
        // status before accepting.
        Ok(Err(WsError::Http(resp))) => return fail(format!("upgrade refused: HTTP {}", resp.status())),
        Ok(Err(e)) => return fail(e.to_string()),
        Ok(Ok(ok)) => ok,
    };
    let protocol = response.headers().get("Sec-WebSocket-Protocol").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let _ = inputs.send(Input::WsOpened { conn, protocol });
    let (mut sink, mut source) = stream.split();
    loop {
        tokio::select! {
            out = rx.recv() => {
                let (code, reason) = match out {
                    Some(Outgoing::Text(text)) => {
                        if let Err(e) = sink.send(Message::text(text)).await {
                            return fail(e.to_string());
                        }
                        continue;
                    }
                    Some(Outgoing::Close(code, reason)) => (code, reason),
                    // The driver dropped this socket: close normally.
                    None => (1000, String::new()),
                };
                let frame = CloseFrame { code: CloseCode::from(code), reason: reason.into() };
                let _ = sink.send(Message::Close(Some(frame))).await;
                // Let the peer's Close arrive so the TCP stream ends cleanly; nobody listens for
                // further input on this connection.
                let _ = tokio::time::timeout(CLOSE_GRACE, async {
                    while let Some(Ok(msg)) = source.next().await {
                        if msg.is_close() {
                            break;
                        }
                    }
                })
                .await;
                return;
            }
            msg = source.next() => match msg {
                Some(Ok(Message::Text(t))) => { let _ = inputs.send(Input::WsText { conn, text: t.to_string() }); }
                Some(Ok(Message::Binary(b))) => { let _ = inputs.send(Input::WsBinary { conn, bytes: b.to_vec() }); }
                Some(Ok(Message::Close(frame))) => {
                    // Answer the Close (tungstenite queued the reply) and flush it.
                    let _ = sink.close().await;
                    let (code, reason) = frame.map_or((None, String::new()), |f| (Some(u16::from(f.code)), f.reason.to_string()));
                    let _ = inputs.send(Input::WsClosed { conn, code, reason });
                    return;
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => return fail(e.to_string()),
                None => {
                    let _ = inputs.send(Input::WsClosed { conn, code: None, reason: "stream ended".into() });
                    return;
                }
            },
        }
    }
}
