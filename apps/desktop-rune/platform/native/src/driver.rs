//! Executes core effects with tokio and reports inputs.
//!
//! Logging: tungstenite logs the raw upgrade request at `trace` level (target
//! `tungstenite::handshake::client`), and that request carries the ticket subprotocol (or a remote
//! gateway's `?token=` / `?ticket=` and its secret headers). [`crate::logging`] never writes a
//! `trace` event of a tungstenite target and bridges `log` records at most at `debug` (the
//! contract: "a client must not log them", `gateway-ssh-clients.md`); an app installing another
//! subscriber must do the same.
//!
//! WebSockets verify TLS against the system trust store, like HTTP ([`crate::http`]).

use crate::attach::{ATTACH_TIMEOUT, Attach, AttachError, HermesCommand, attach_within};
use crate::browser::{BrowserOpener, system_browser};
use crate::clock::Clock;
use crate::resolve::{LocalFacts, resolve_hermes};
use crate::ssh::{LocateError, SshEntry, SshLink, free_local_port};
use crate::tickets::{Probe, TicketServer};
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
use tokio_tungstenite::{WebSocketStream, tungstenite};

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
    /// On an SSH host (the template carries the link): the `hermes` there, explicit or found.
    Ssh { template: HermesCommand, remote_hermes_path: Option<String> },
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
    /// What `tickets --probe` said the SSH host supports (asked once per host).
    probe: SyncMutex<Option<Probe>>,
    /// The SSH forward of the gateway's port: (remote port, local port).
    forward: Mutex<Option<(u16, u16)>>,
}

impl Local {
    fn new(source: Source, clock: Clock) -> Local {
        // An SSH host's install is gated by its own CLI's update fence: the marker lies there.
        let home = match &source {
            Source::Fixed(cmd) if cmd.ssh.is_none() => cmd.home.clone(),
            Source::Resolve { template, .. } => template.home.clone(),
            Source::Fixed(_) | Source::Ssh { .. } => None,
        };
        Local {
            update_root: home.map(|h| crate::store::Stores::for_hermes_home(&h).root().to_path_buf()),
            source,
            resolved: SyncMutex::default(),
            host: HostFacts::default(),
            fenced_until: SyncMutex::default(),
            restarts: SyncMutex::default(),
            clock,
            probe: SyncMutex::default(),
            forward: Mutex::default(),
        }
    }

    fn link(&self) -> Option<&Arc<SshLink>> {
        match &self.source {
            Source::Ssh { template, .. } => template.ssh.as_ref(),
            _ => None,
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
///
/// One driver serves one `hermes_gateway::Gateway`: connection, timer and operation ids are that
/// gateway's own, so two gateways on one driver would answer each other's. `Gateway::stop` ends
/// the connection, not the driver's processes: the `tickets --serve` child (and over SSH the
/// ControlMaster and its forward) live until the driver is dropped.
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
    /// OAuth redirect listeners by sign-in.
    loopbacks: HashMap<OpId, AbortHandle>,
    browser: BrowserOpener,
    /// The shared stores behind [`Effect::ReadSignIn`] / [`Effect::WriteSignIn`].
    stores: Option<crate::store::Stores>,
    /// The worker running those effects one at a time, in order (started on first use).
    store_jobs: Option<mpsc::UnboundedSender<Effect>>,
    /// The root of the app's durable key-value store ([`Effect::KvPut`] ...).
    kv_root: Option<PathBuf>,
    /// Its worker, in order (started on first use).
    kv_jobs: Option<mpsc::UnboundedSender<Effect>>,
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
            loopbacks: HashMap::new(),
            browser: system_browser(),
            stores: None,
            store_jobs: None,
            kv_root: None,
            kv_jobs: None,
        }
    }

    /// Serve [`Effect::KvPut`] / `KvDelete` / `KvList` from files under `root` (the app's data
    /// directory, e.g. [`crate::kv::app_data_dir`]).
    pub fn with_kv(mut self, root: impl Into<PathBuf>) -> Driver {
        self.kv_root = Some(root.into());
        self
    }

    /// Hand a KV effect to its worker, which runs them one at a time in order (a delete must not
    /// overtake the put it retires).
    fn kv_effect(&mut self, effect: Effect) {
        let Some(root) = self.kv_root.clone() else {
            let reason = "no durable store configured (Driver::with_kv)".to_owned();
            let input = match effect {
                Effect::KvList { op, .. } => Input::KvListed { op, result: Err(reason) },
                Effect::KvPut { op, .. } | Effect::KvDelete { op, .. } => Input::KvDone { op, result: Err(reason) },
                _ => return,
            };
            let _ = self.inputs.send(input);
            return;
        };
        let jobs = self.kv_jobs.get_or_insert_with(|| {
            let (tx, mut rx) = mpsc::unbounded_channel::<Effect>();
            let inputs = self.inputs.clone();
            tokio::spawn(async move {
                while let Some(effect) = rx.recv().await {
                    let root = root.clone();
                    // Answered even if the store code panics: an operation left unanswered
                    // would hold its journal entry forever.
                    let failed = match &effect {
                        Effect::KvList { op, .. } => {
                            Input::KvListed { op: *op, result: Err("the store failed".into()) }
                        }
                        Effect::KvPut { op, .. } | Effect::KvDelete { op, .. } => {
                            Input::KvDone { op: *op, result: Err("the store failed".into()) }
                        }
                        _ => continue,
                    };
                    let done = tokio::task::spawn_blocking(move || crate::kv::run(&root, effect));
                    let _ = inputs.send(done.await.ok().flatten().unwrap_or(failed));
                }
            });
            tx
        });
        let _ = jobs.send(effect);
    }

    /// Serve [`Effect::ReadSignIn`] / [`Effect::WriteSignIn`] from these shared stores (the root
    /// Hermes home's: `Stores::for_hermes_home`).
    pub fn with_stores(mut self, stores: crate::store::Stores) -> Driver {
        self.stores = Some(stores);
        self
    }

    /// Hand a sign-in store effect to the worker, which runs them in order: a rotation must not
    /// land before the sign-in it rotates.
    fn store_effect(&mut self, effect: Effect) {
        let Some(stores) = self.stores.clone() else {
            let input = match effect {
                Effect::ReadSignIn { op, .. } => {
                    Input::SignInRead { op, result: Err(NO_STORES.into()), read_only: Some(NO_STORES.into()) }
                }
                Effect::WriteSignIn { op, .. } => Input::SignInWritten { op, result: Err(NO_STORES.into()) },
                _ => return,
            };
            let _ = self.inputs.send(input);
            return;
        };
        let jobs = self.store_jobs.get_or_insert_with(|| {
            let (tx, mut rx) = mpsc::unbounded_channel::<Effect>();
            let inputs = self.inputs.clone();
            tokio::spawn(async move {
                while let Some(effect) = rx.recv().await {
                    let stores = stores.clone();
                    let done = tokio::task::spawn_blocking(move || crate::remote::run_store_effect(&stores, effect));
                    if let Ok(Some(input)) = done.await {
                        let _ = inputs.send(input);
                    }
                }
            });
            tx
        });
        let _ = jobs.send(effect);
    }

    /// Open [`Effect::OpenBrowser`] URLs with `opener` instead of the system browser.
    pub fn with_browser(mut self, opener: BrowserOpener) -> Driver {
        self.browser = opener;
        self
    }

    /// The Unix time now, with the driver's clock reading it belongs to (for
    /// `hermes_gateway::WallClock`).
    pub fn wall_clock(&self) -> (Millis, u64) {
        let unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        (self.clock.now(), unix_ms)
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

    /// Answer [`Effect::Discover`] on an SSH host (`gateway-ssh-clients.md`): `hermes` there is
    /// `entry`'s explicit path or found, `tickets --probe` says what the host supports, `attach
    /// --start` (plain `attach` in a Windows service session) and `tickets --serve` run over
    /// `link`'s one channel, and the gateway's loopback port is forwarded to a free port here,
    /// which is what [`Input::Discovered`] names. `template` gives the host-side `HERMES_HOME`
    /// and environment (`None` home: the host's default); its program is ignored. A lost channel
    /// is reopened by the next discovery.
    pub fn with_ssh(mut self, entry: &SshEntry, link: SshLink, mut template: HermesCommand) -> Driver {
        template.ssh = Some(Arc::new(link));
        if let Some(profile) = &entry.remote_profile {
            template.prefix = vec!["--profile".into(), profile.into()];
        }
        let source = Source::Ssh { template, remote_hermes_path: entry.remote_hermes_path.clone() };
        self.local = Some(Arc::new(Local::new(source, self.clock)));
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
        self.loopbacks.retain(|_, task| !task.is_finished());
        match effect {
            Effect::WsOpen { conn, url, subprotocols, secret_subprotocols, secret_query, secret_headers } => {
                let dial = Dial { url, subprotocols, secret_subprotocols, secret_query, secret_headers };
                self.open(conn, dial);
            }
            Effect::LoopbackListen { op } => {
                let task = crate::loopback::listen(op, self.inputs.clone());
                if let Some(old) = self.loopbacks.insert(op, task) {
                    old.abort();
                }
            }
            Effect::LoopbackClose { op } => {
                if let Some(task) = self.loopbacks.remove(&op) {
                    task.abort();
                }
            }
            effect @ (Effect::ReadSignIn { .. } | Effect::WriteSignIn { .. }) => self.store_effect(effect),
            effect @ (Effect::KvPut { .. } | Effect::KvDelete { .. } | Effect::KvList { .. }) => self.kv_effect(effect),
            Effect::OpenBrowser { op, url } => {
                let opened = (self.browser)(url.0);
                let inputs = self.inputs.clone();
                tokio::spawn(async move {
                    if let Err(message) = opened.await {
                        let _ = inputs.send(Input::BrowserFailed { op, message });
                    }
                });
            }
            Effect::WsSendText { conn, text } => {
                if let Some(tx) = self.sockets.get(&conn) {
                    let _ = tx.send(Outgoing::Text(text.0));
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

    fn open(&mut self, conn: ConnId, dial: Dial) {
        let (tx, rx) = mpsc::unbounded_channel::<Outgoing>();
        self.sockets.insert(conn, tx);
        tokio::spawn(run_socket(conn, dial, rx, self.inputs.clone()));
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        // A sign-in listener must not outlive the app that would read its redirect.
        for task in self.loopbacks.values() {
            task.abort();
        }
        // The SSH master ends with its last holder (`SshLink`'s drop), not with this driver.
    }
}

/// What [`Effect::WsOpen`] asked for.
struct Dial {
    url: String,
    subprotocols: Vec<String>,
    secret_subprotocols: Vec<Sensitive<String>>,
    secret_query: Vec<(String, Sensitive<String>)>,
    secret_headers: Vec<(String, Sensitive<String>)>,
}

/// The upgrade's transport: plain TCP for `ws://`, TLS (system trust store) for `wss://`.
trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Io for T {}

type Socket = WebSocketStream<Box<dyn Io>>;

/// How long one address may take to accept, so a black-holed address (a dead IPv6 route) cannot
/// eat the whole [`CONNECT_TIMEOUT`] while another would answer.
const PER_ADDRESS_TIMEOUT: Duration = Duration::from_secs(4);

/// Connect to the first address that answers, alternating address families (RFC 8305's order,
/// tried one at a time).
async fn tcp_connect(host: &url::Host<String>, port: u16) -> std::io::Result<tokio::net::TcpStream> {
    let addrs: Vec<std::net::SocketAddr> = match host {
        url::Host::Domain(domain) => tokio::net::lookup_host((domain.as_str(), port)).await?.collect(),
        url::Host::Ipv4(ip) => vec![(*ip, port).into()],
        url::Host::Ipv6(ip) => vec![(*ip, port).into()],
    };
    let (v6, v4): (Vec<_>, Vec<_>) = addrs.into_iter().partition(std::net::SocketAddr::is_ipv6);
    let (mut v6, mut v4) = (v6.into_iter(), v4.into_iter());
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, "the host has no address");
    loop {
        let (a, b) = (v6.next(), v4.next());
        if a.is_none() && b.is_none() {
            return Err(last);
        }
        for addr in a.into_iter().chain(b) {
            match tokio::time::timeout(PER_ADDRESS_TIMEOUT, tokio::net::TcpStream::connect(addr)).await {
                Ok(Ok(tcp)) => return Ok(tcp),
                Ok(Err(e)) => last = e,
                Err(_) => last = std::io::Error::new(std::io::ErrorKind::TimedOut, format!("{addr} did not answer")),
            }
        }
    }
}

/// Why a socket did not open.
enum DialError {
    /// The gateway answered the upgrade with this HTTP status (it refuses before accepting: a bad
    /// credential, an Origin, a drain; the close code it chose does not reach the client).
    Refused(u16),
    Failed(String),
}

impl From<String> for DialError {
    fn from(message: String) -> DialError {
        DialError::Failed(message)
    }
}

impl From<&str> for DialError {
    fn from(message: &str) -> DialError {
        DialError::Failed(message.to_owned())
    }
}

/// Connect and upgrade. Errors never echo the URL (its query may carry a credential).
async fn connect(dial: Dial) -> Result<(Socket, tungstenite::handshake::client::Response), DialError> {
    let mut url = url::Url::parse(&dial.url).map_err(|e| format!("bad url: {e}"))?;
    if !dial.secret_query.is_empty() {
        let mut query = url.query_pairs_mut();
        for (name, value) in &dial.secret_query {
            query.append_pair(name, &value.0);
        }
    }
    let tls = match url.scheme() {
        "ws" => false,
        "wss" => true,
        other => return Err(format!("unsupported WebSocket scheme {other:?}").into()),
    };
    let port = url.port_or_known_default().ok_or("the URL has no port")?;
    let host = url.host().ok_or("the URL has no host")?.to_owned();
    let mut request = url.as_str().into_client_request().map_err(|_| "invalid WebSocket URL".to_owned())?;
    let protocols: Vec<&str> = dial
        .subprotocols
        .iter()
        .map(String::as_str)
        .chain(dial.secret_subprotocols.iter().map(|s| s.0.as_str()))
        .collect();
    if !protocols.is_empty() {
        let value = HeaderValue::from_str(&protocols.join(", ")).map_err(|_| "invalid subprotocol".to_owned())?;
        request.headers_mut().insert("Sec-WebSocket-Protocol", value);
    }
    for (name, value) in &dial.secret_headers {
        let name = tungstenite::http::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("invalid header name {name:?}"))?;
        let mut value = HeaderValue::from_str(&value.0).map_err(|_| format!("invalid value for header {name}"))?;
        value.set_sensitive(true);
        request.headers_mut().append(name, value);
    }
    let tcp = tcp_connect(&host, port).await.map_err(|e| e.to_string())?;
    // The stream is many small frames.
    let _ = tcp.set_nodelay(true);
    let stream: Box<dyn Io> = if tls {
        let config = crate::http::tls_config()?;
        let name = match &host {
            url::Host::Domain(domain) => rustls::pki_types::ServerName::try_from(domain.clone())
                .map_err(|_| format!("invalid TLS server name {domain:?}"))?,
            url::Host::Ipv4(ip) => rustls::pki_types::ServerName::IpAddress(std::net::IpAddr::V4(*ip).into()),
            url::Host::Ipv6(ip) => rustls::pki_types::ServerName::IpAddress(std::net::IpAddr::V6(*ip).into()),
        };
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        Box::new(connector.connect(name, tcp).await.map_err(|e| format!("TLS: {e}"))?)
    } else {
        Box::new(tcp)
    };
    tokio_tungstenite::client_async_with_config(request, stream, None).await.map_err(|e| match e {
        // A gateway refusing the upgrade (bad credential, Origin, not ready) answers with an HTTP
        // status before accepting.
        WsError::Http(resp) => DialError::Refused(resp.status().as_u16()),
        other => DialError::Failed(other.to_string()),
    })
}

struct Discover<'a> {
    op: OpId,
    start: bool,
    slot: &'a Mutex<Option<TicketServer>>,
    newest: &'a AtomicU64,
    local: &'a Arc<Local>,
}

const NO_STORES: &str = "no shared store configured (Driver::with_stores)";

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
        // Exit 255 over SSH is `ssh` failing (a changed host key, a refused key, a lost route).
        if let (AttachError::NoJson { exit: Some(255), stderr_tail }, Some(link)) = (e, self.local.link()) {
            let error = link.transport_error(stderr_tail);
            let failure = discover_failure(error.is_permanent());
            return self.failed(error.message, failure);
        }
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
            Source::Ssh { template, remote_hermes_path } => return self.ssh_hermes(template, remote_hermes_path).await,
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

    /// The SSH host's channel (reopened when it died: its forward went with it), then its
    /// `hermes`, remembered until running it fails.
    async fn ssh_hermes(
        &self,
        template: &HermesCommand,
        explicit: &Option<String>,
    ) -> Result<(HermesCommand, bool), Input> {
        let Some(link) = template.ssh.clone() else {
            return Err(self.failed("no SSH channel configured".into(), DiscoverFailure::Permanent));
        };
        match link.ensure().await {
            Ok(fresh) => {
                if fresh {
                    // Everything the old master carried went with it.
                    *self.local.forward.lock().await = None;
                    *lock(&self.local.probe) = None;
                    if let Some(old) = self.slot.lock().await.take() {
                        tokio::spawn(old.shutdown());
                    }
                }
            }
            Err(e) => return Err(self.failed(e.message.clone(), discover_failure(e.is_permanent()))),
        }
        if let Some(cmd) = lock(&self.local.resolved).clone() {
            return Ok((cmd, true));
        }
        match link.locate_hermes(explicit.as_deref()).await {
            Ok(program) => {
                let mut cmd = template.clone();
                cmd.program = program.into();
                *lock(&self.local.resolved) = Some(cmd.clone());
                Ok((cmd, false))
            }
            Err(LocateError::NotFound(m)) => Err(self.failed(m, DiscoverFailure::Permanent)),
            Err(LocateError::Ssh(e)) => {
                let failure = discover_failure(e.is_permanent());
                Err(self.failed(e.message, failure))
            }
        }
    }

    /// What the SSH host supports (client rule 1), asked once. A host whose Hermes predates
    /// `tickets` would need Electron's previous SSH path (`hermes serve --isolated`), which this
    /// client does not have: that is permanent until the host's Hermes is updated.
    async fn ssh_probe(&self, hermes: &HermesCommand) -> Result<Option<Probe>, Input> {
        if hermes.ssh.is_none() {
            return Ok(None);
        }
        if let Some(probe) = lock(&self.local.probe).clone() {
            return Ok(Some(probe));
        }
        match TicketServer::probe(hermes).await {
            Ok(probe) => {
                *lock(&self.local.probe) = Some(probe.clone());
                Ok(Some(probe))
            }
            Err(e) if e.code == "unsupported" => {
                // Run whatever the user installs next, not this path again.
                *lock(&self.local.resolved) = None;
                let host = hermes.ssh.as_ref().map(|l| l.target().destination()).unwrap_or_default();
                Err(self.failed(
                    format!(
                        "Hermes on {host} is too old for this app's SSH connection (no `hermes gateway tickets`): \
                         run `hermes update` there. ({})",
                        e.message
                    ),
                    DiscoverFailure::Permanent,
                ))
            }
            Err(e) => Err(self.failed(format!("tickets --probe: {e}"), DiscoverFailure::Retryable)),
        }
    }

    /// The URL and API origin to report: the gateway's own here, a forwarded local port for an
    /// SSH host (the forward is kept while the gateway's port stays the same).
    async fn publish(&self, url: String, api_origin: String) -> Result<(String, String), Input> {
        let Some(link) = self.local.link() else { return Ok((url, api_origin)) };
        let remote =
            api_origin.rsplit(':').next().and_then(|p| p.trim_end_matches('/').parse::<u16>().ok()).ok_or_else(
                || self.failed(format!("attach returned no port in {api_origin}"), DiscoverFailure::Retryable),
            )?;
        let mut forward = self.local.forward.lock().await;
        let local = match *forward {
            // A remembered forward is used only while it still answers: another holder of the
            // channel may have restarted the master under it.
            Some((r, l)) if r == remote && forward_answers(l).await => l,
            previous => {
                if let Some((r, l)) = previous {
                    link.cancel_forward(l, r).await;
                }
                *forward = None;
                let local = free_local_port()
                    .map_err(|e| self.failed(format!("no free local port: {e}"), DiscoverFailure::Retryable))?;
                link.forward(local, remote).await.map_err(|e| {
                    self.failed(format!("forwarding the gateway's port: {e}"), discover_failure(e.is_permanent()))
                })?;
                *forward = Some((remote, local));
                local
            }
        };
        Ok((format!("ws://127.0.0.1:{local}/api/ws"), format!("http://127.0.0.1:{local}")))
    }

    /// The update gate, `hermes` resolution, `attach` (restarting a stale owner once), then the
    /// ticket channel of the same instance: the current one when it still serves that instance,
    /// else a fresh `tickets --serve` (replacing the previous one).
    async fn run(&self) -> Input {
        match self.find().await {
            Input::Discovered { op, url, api_origin, instance_id } => match self.publish(url, api_origin).await {
                Ok((url, api_origin)) => Input::Discovered { op, url, api_origin, instance_id },
                Err(input) => input,
            },
            other => other,
        }
    }

    async fn find(&self) -> Input {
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
        let probe = match self.ssh_probe(&hermes).await {
            Ok(probe) => probe,
            Err(input) => return input,
        };
        // An administrator's session 0 on Windows only attaches (client rule 2).
        let start = self.start && !probe.as_ref().is_some_and(|p| p.windows_service_session);
        let attached = match attach_within(&hermes, start, ATTACH_TIMEOUT).await {
            Ok(a) => a,
            // `ssh` itself failed (exit 255: a changed host key, a dropped channel): that is the
            // transport, not the remembered `hermes`.
            Err(e @ AttachError::NoJson { exit: Some(255), .. }) if self.local.link().is_some() => {
                return self.attach_failed(&e);
            }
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
        self.open_tickets(&hermes, attached, probe.as_ref()).await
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

    async fn open_tickets(&self, hermes: &HermesCommand, attached: Attach, probe: Option<&Probe>) -> Input {
        let op = self.op;
        let (Some(url), Some(endpoint)) = (attached.ws_url(), attached.endpoint.clone()) else {
            return self.failed("attach returned no endpoint".into(), DiscoverFailure::Retryable);
        };
        let reusable = |current: &Option<TicketServer>| {
            current.as_ref().is_some_and(|s| !s.is_poisoned() && s.endpoint.instance_id == endpoint.instance_id)
        };
        {
            let mut current = self.slot.lock().await;
            if reusable(&current) {
                // A host without `interactive` dials with attach's single-use ticket: the channel
                // kept gets this discovery's.
                if let (Some(server), Some(probe)) = (current.as_mut(), probe) {
                    server.restrict(probe, attached.ticket.clone());
                }
                return Input::Discovered {
                    op,
                    url,
                    api_origin: endpoint.api_origin,
                    instance_id: endpoint.instance_id,
                };
            }
        }
        let server = match TicketServer::start(hermes).await {
            Ok(mut server) => {
                if let Some(probe) = probe {
                    server.restrict(probe, attached.ticket.clone());
                }
                server
            }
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
    // The CLI reads the first `--profile`: one the connection put in the prefix must give way to
    // the owner's.
    let mut hermes = hermes.clone();
    if hermes.prefix.first().is_some_and(|a| a == "--profile") {
        hermes.prefix.drain(..2.min(hermes.prefix.len()));
    }
    let hermes = &hermes;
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

/// Whether something listens on `127.0.0.1:<port>` here: a forward the master still carries.
async fn forward_answers(port: u16) -> bool {
    let connect = tokio::net::TcpStream::connect(("127.0.0.1", port));
    tokio::time::timeout(Duration::from_secs(2), connect).await.is_ok_and(|r| r.is_ok())
}

const fn discover_failure(permanent: bool) -> DiscoverFailure {
    if permanent { DiscoverFailure::Permanent } else { DiscoverFailure::Retryable }
}

async fn run_socket(
    conn: ConnId,
    dial: Dial,
    mut rx: mpsc::UnboundedReceiver<Outgoing>,
    inputs: mpsc::UnboundedSender<Input>,
) {
    let fail = |message: String| {
        let _ = inputs.send(Input::WsFailed { conn, message });
    };
    // No Origin header: the gateway refuses browser-shaped dials on the local socket, and a
    // remote one admits a missing Origin.
    let opened = tokio::select! {
        r = tokio::time::timeout(CONNECT_TIMEOUT, connect(dial)) => r,
        // A WsClose (or the driver dropping this socket) while still connecting cancels it.
        _ = rx.recv() => return,
    };
    let (stream, response) = match opened {
        Err(_) => return fail(format!("no WebSocket after {} s", CONNECT_TIMEOUT.as_secs())),
        Ok(Err(DialError::Refused(status))) => {
            let _ = inputs.send(Input::WsRefused { conn, status });
            return;
        }
        Ok(Err(DialError::Failed(e))) => return fail(e),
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
                Some(Ok(Message::Text(t))) => { let _ = inputs.send(Input::WsText { conn, text: t.to_string().into() }); }
                Some(Ok(Message::Binary(b))) => { let _ = inputs.send(Input::WsBinary { conn, bytes: b.to_vec().into() }); }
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
