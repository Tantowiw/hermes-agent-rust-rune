//! Executes core effects with tokio and reports inputs.
//!
//! Logging: tungstenite logs the raw upgrade request at `trace` level (target
//! `tungstenite::handshake::client`), and that request carries the ticket subprotocol. Any log
//! subscriber an app installs must keep that target below `trace` (the contract: "a client must
//! not log them", `gateway-ssh-clients.md`).

use crate::attach::{ATTACH_TIMEOUT, HermesCommand, attach_within};
use crate::tickets::TicketServer;
use futures_util::{SinkExt, StreamExt};
use hermes_platform::{
    ConnId, DiscoverFailure, Effect, Input, Millis, OpId, Sensitive, TicketPurpose, TicketScope, TimerId,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, mpsc};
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

enum Outgoing {
    Text(String),
    Close(u16, String),
}

/// Runs inside a tokio runtime. Effects go in through [`Driver::execute`]; inputs come out on the
/// channel given to [`Driver::new`].
pub struct Driver {
    started: Instant,
    inputs: mpsc::UnboundedSender<Input>,
    sockets: HashMap<ConnId, mpsc::UnboundedSender<Outgoing>>,
    timers: HashMap<TimerId, AbortHandle>,
    /// The ticket channel of the instance last discovered (or given with [`Driver::with_tickets`]).
    tickets: Arc<Mutex<Option<TicketServer>>>,
    /// How to run `hermes` for [`Effect::Discover`].
    discovery: Option<HermesCommand>,
    /// The newest [`Effect::Discover`]; only its ticket channel may be installed, so a slow,
    /// older discovery cannot replace the channel of a newer one.
    newest_discover: Arc<AtomicU64>,
}

impl Driver {
    pub fn new(inputs: mpsc::UnboundedSender<Input>) -> Driver {
        Driver {
            started: Instant::now(),
            inputs,
            sockets: HashMap::new(),
            timers: HashMap::new(),
            tickets: Arc::new(Mutex::new(None)),
            discovery: None,
            newest_discover: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Mint tickets for [`Effect::MintTicket`] over this channel.
    pub fn with_tickets(mut self, tickets: TicketServer) -> Driver {
        self.tickets = Arc::new(Mutex::new(Some(tickets)));
        self
    }

    /// Answer [`Effect::Discover`] by running this `hermes` (`attach`, then `tickets --serve`).
    pub fn with_discovery(mut self, hermes: HermesCommand) -> Driver {
        self.discovery = Some(hermes);
        self
    }

    /// Milliseconds since the driver started (see the crate docs on suspend).
    pub fn now(&self) -> Millis {
        Millis(u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX))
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
                let delay = Duration::from_millis(at.since(self.now()));
                let inputs = self.inputs.clone();
                let task = tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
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
            Effect::MintTicket { op, ticket } => {
                let inputs = self.inputs.clone();
                let profile = match &ticket.scope {
                    TicketScope::Host => None,
                    TicketScope::Profile(p) => Some(p.clone()),
                };
                if ticket.purpose == TicketPurpose::Interactive && profile.is_some() {
                    let reason = "invalid_request: an interactive ticket is host scope".to_owned();
                    let _ = inputs.send(Input::TicketFailed { op, reason });
                    return;
                }
                let server = self.tickets.clone();
                // `mint` bounds its own wait, so the lock is never held forever.
                tokio::spawn(async move {
                    let mut slot = server.lock().await;
                    let minted = match slot.as_mut() {
                        Some(server) => {
                            server.mint(ticket.purpose, profile.as_deref()).await.map_err(|e| e.to_string())
                        }
                        None => Err("no ticket channel: discover the gateway first".to_owned()),
                    };
                    let _ = inputs.send(match minted {
                        Ok(t) => Input::TicketMinted { op, ticket: t },
                        Err(reason) => Input::TicketFailed { op, reason },
                    });
                });
            }
        }
    }

    fn discover(&mut self, op: OpId, start: bool) {
        let inputs = self.inputs.clone();
        let Some(hermes) = self.discovery.clone() else {
            let reason = "no discovery configured (Driver::with_discovery)".to_owned();
            let _ = inputs.send(Input::DiscoverFailed { op, reason, failure: DiscoverFailure::Permanent });
            return;
        };
        self.newest_discover.fetch_max(op.0, Ordering::SeqCst);
        let slot = self.tickets.clone();
        let newest = self.newest_discover.clone();
        tokio::spawn(async move {
            let _ = inputs.send(discover(&hermes, start, &slot, &newest, op).await);
        });
    }

    fn open(&mut self, conn: ConnId, url: String, subprotocols: Vec<String>, secret: Vec<Sensitive<String>>) {
        let (tx, rx) = mpsc::unbounded_channel::<Outgoing>();
        self.sockets.insert(conn, tx);
        tokio::spawn(run_socket(conn, url, subprotocols, secret, rx, self.inputs.clone()));
    }
}

/// `attach`, then the ticket channel of the same instance: the current one when it still serves
/// that instance, else a fresh `tickets --serve` (replacing the previous one).
async fn discover(
    hermes: &HermesCommand,
    start: bool,
    slot: &Mutex<Option<TicketServer>>,
    newest: &AtomicU64,
    op: OpId,
) -> Input {
    let failed = |reason: String, failure| Input::DiscoverFailed { op, reason, failure };
    let attached = match attach_within(hermes, start, ATTACH_TIMEOUT).await {
        Ok(a) => a,
        Err(e) => return failed(e.to_string(), discover_failure(e.is_permanent())),
    };
    let (Some(url), Some(endpoint)) = (attached.ws_url(), attached.endpoint.clone()) else {
        return failed("attach returned no endpoint".into(), DiscoverFailure::Retryable);
    };
    let reusable = |current: &Option<TicketServer>| {
        current.as_ref().is_some_and(|s| !s.is_poisoned() && s.endpoint.instance_id == endpoint.instance_id)
    };
    if reusable(&*slot.lock().await) {
        return Input::Discovered { op, url, instance_id: endpoint.instance_id };
    }
    let server = match TicketServer::start(hermes).await {
        Ok(server) => server,
        Err(e) => return failed(format!("tickets --serve: {e}"), discover_failure(e.code == "unsupported")),
    };
    if server.endpoint.instance_id != endpoint.instance_id {
        server.shutdown().await;
        return failed("the gateway was replaced while attaching".into(), DiscoverFailure::Retryable);
    }
    let mut current = slot.lock().await;
    // A newer discovery owns the slot now; the core ignores this op's answer anyway.
    if newest.load(Ordering::SeqCst) != op.0 || reusable(&current) {
        drop(current);
        server.shutdown().await;
    } else if let Some(previous) = current.replace(server) {
        tokio::spawn(previous.shutdown());
    }
    Input::Discovered { op, url, instance_id: endpoint.instance_id }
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
