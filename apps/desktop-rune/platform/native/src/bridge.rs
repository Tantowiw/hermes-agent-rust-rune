//! The app's bridge between `hermes_model` and the gateway (plan §2.4, the pattern spike S1
//! measured): a thread of its own runs a tokio runtime holding one [`Driver`] and one [`Gateway`]
//! for the active connection. What the gateway reports is turned into model [`Event`]s and
//! collected in a [`Queue`] that wakes the UI once per batch; the UI's `poll` drains it into
//! `hermes_model::step` and sends the [`Command`]s that returns back here over a channel.
//!
//! - One driver per gateway (`Driver`'s contract): a [`Command::Connect`] drops the previous pair
//!   (after `Gateway::stop`) and builds a new one for that saved connection: the local gateway
//!   (found and started like Electron does), an SSH host (`Driver::with_ssh`), or a remote URL
//!   with a token or an OAuth sign-in (`Gateway::remote`, its sign-in in the shared token store).
//! - Every event of a connection carries the epoch its `Connect` named, so the model ignores a
//!   gateway it already left.
//! - A call's answer comes back as [`Event::Answered`] with the [`Tag`] it was asked with.
//! - A REST call ([`Command::Rest`]) goes through the gateway's own client, which authenticates it
//!   as the connection requires (a one-use ticket per attempt locally or over SSH, the token or
//!   the OAuth bearer on a remote gateway), retries and rotates; its answer comes back as
//!   [`Event::RestAnswered`] with the [`RestTag`] it was asked with. A request asked under another
//!   epoch than the connection's is refused unsent: a write meant for the gateway the user left
//!   must not reach the one they are on.
//! - The registry is read at start and again whenever its file or the sign-in store changes
//!   ([`Event::ConnectionsLoaded`]: the connections, and the one the user's launch mode opens;
//!   [`Event::ConnectionRegistryLoaded`]: what Settings shows). A connection the user picked is
//!   saved as `lastUsed` once it connects, as Electron does.
//! - A store write from Settings answers with the registry it wrote first, then the answer, so
//!   the list never lags behind "saved"; an edit that changes how a connection is dialed also
//!   says so ([`Event::ConnectionDialChanged`]), for the model to dial it again if it is in use.
//! - "Try again" ([`Command::Reconnect`]) rebuilds a connection that could not be built, gave up
//!   or needs a sign-in, from what the store holds now; a command with no connection is answered
//!   (a call fails, an input is not sent), so the model never waits on it.

use crate::attach::HermesCommand;
use crate::driver::Driver;
use crate::remote;
use crate::resolve::LocalFacts;
use crate::ssh::{SshEntry, SshLink};
use crate::store::Stores;

mod prefs;
use hermes_gateway::{
    CallFailure, CallId, Gateway, GatewayConfig, GatewayEvent, Output, RestId, RestRequest, Status, SubmissionEvent,
};
use hermes_model::{Command, Connection, Event, Failure, RestFailure, RestFailureKind, RestTag, Tag, Text};
use hermes_platform::Input;
use hermes_proto::{RpcError, Timeout};
use hermes_store::StoreError;
use hermes_store::{connection as store_connection, registry};
use hermes_text::msg;
use prefs::PrefWriter;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use tokio::sync::mpsc;

/// What the bridge needs to dial.
#[derive(Clone)]
pub struct BridgeConfig {
    /// The version the client announces.
    pub version: String,
    /// The machine's shared stores (saved connections, sign-ins).
    pub stores: Stores,
    /// How to run the local `hermes` (its program is found by `resolve_hermes`; its home and
    /// environment are used as given).
    pub local: HermesCommand,
    pub facts: LocalFacts,
    /// The app's durable store (the input journal); `None` journals nothing.
    pub kv_root: Option<PathBuf>,
    /// Where SSH control sockets live (short: `sun_path` is 104 bytes on macOS).
    pub ssh_control_dir: PathBuf,
    /// How a web page is opened (a provider's sign-in page): the system browser when `None`. A
    /// test supplies its own, so nothing opens on the machine running it.
    pub browser: Option<crate::BrowserOpener>,
}

/// Events for the UI, waking it once per batch: a push onto an empty queue wakes it; pushes onto
/// a queue the UI has not drained yet do not.
pub struct Queue<T> {
    items: Mutex<Vec<T>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl<T> Queue<T> {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Queue<T> {
        Queue { items: Mutex::new(Vec::new()), wake: Box::new(wake) }
    }

    /// Add a batch, in order; whether it woke the UI.
    pub fn push_all(&self, batch: impl IntoIterator<Item = T>) -> bool {
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        let was_empty = items.is_empty();
        items.extend(batch);
        let wake = was_empty && !items.is_empty();
        drop(items);
        if wake {
            (self.wake)();
        }
        wake
    }

    /// Everything pushed so far, in order.
    pub fn drain(&self) -> Vec<T> {
        std::mem::take(&mut *self.items.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// An id no other request has had (a v4 UUID from the OS's randomness). An edit's request id names
/// it to the gateway, which takes a repeated id for a retry of the earlier request.
pub fn new_id() -> String {
    let mut b = [0u8; 16];
    // Randomness that fails is not a reason to reuse an id: a clock-derived one still differs.
    if getrandom::fill(&mut b).is_err() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        b = nanos.to_le_bytes();
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// The running bridge. Dropping it stops the gateway and joins the thread.
pub struct Bridge {
    commands: Option<mpsc::UnboundedSender<Command>>,
    events: Arc<Queue<Event>>,
    thread: Option<JoinHandle<()>>,
}

impl Bridge {
    /// Start the thread; `wake` is called (from that thread) when events wait in an empty queue.
    pub fn start(config: BridgeConfig, wake: impl Fn() + Send + Sync + 'static) -> std::io::Result<Bridge> {
        let events = Arc::new(Queue::new(wake));
        let (tx, rx) = mpsc::unbounded_channel();
        let queue = events.clone();
        let thread = std::thread::Builder::new().name("hermes-bridge".into()).spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
            match runtime {
                Ok(rt) => {
                    let (settled, settled_rx) = mpsc::unbounded_channel();
                    rt.block_on(Worker::new(config, queue, settled).run(rx, settled_rx))
                }
                Err(e) => {
                    let reason = format!("the network runtime did not start: {e}");
                    queue.push_all([Event::Gateway {
                        epoch: 0,
                        event: GatewayEvent::Status(Status::Failed { reason }),
                    }]);
                }
            }
        })?;
        Ok(Bridge { commands: Some(tx), events, thread: Some(thread) })
    }

    /// Carry out the model's commands, in order.
    pub fn send(&self, commands: impl IntoIterator<Item = Command>) {
        if let Some(tx) = &self.commands {
            for command in commands {
                let _ = tx.send(command);
            }
        }
    }

    /// The events reported since the last drain, in order.
    pub fn drain(&self) -> Vec<Event> {
        self.events.drain()
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        // Closing the channel ends the worker's loop, which stops the gateway.
        self.commands = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// One connection: its gateway, the driver serving it, and the calls waiting for an answer.
struct Conn {
    epoch: u64,
    gateway: Gateway,
    driver: Driver,
    inputs: mpsc::UnboundedReceiver<Input>,
    tags: HashMap<CallId, Tag>,
    rest: HashMap<RestId, RestTag>,
}

impl Conn {
    /// Run the gateway's effects and turn its events into model events.
    fn apply(&mut self, out: Output) -> Vec<Event> {
        for effect in out.effects {
            self.driver.execute(effect);
        }
        out.events.into_iter().filter_map(|event| self.event(event)).collect()
    }

    fn event(&mut self, event: GatewayEvent) -> Option<Event> {
        Some(match event {
            GatewayEvent::Response { id, result, .. } => {
                let tag = self.tags.remove(&id)?;
                Event::Answered { tag, result: result.map_err(failure_of) }
            }
            GatewayEvent::Failed { id, failure, .. } => {
                let tag = self.tags.remove(&id)?;
                Event::Answered { tag, result: Err(call_failure(failure)) }
            }
            GatewayEvent::Rest { id, result } => {
                let tag = self.rest.remove(&id)?;
                Event::RestAnswered { tag, result: result.map_err(|e| RestFailure::from(&e)) }
            }
            event => Event::Gateway { epoch: self.epoch, event },
        })
    }
}

/// Open the Webapp for `connection_id` by the kind of connection it is (see `webapp`).
async fn settings_for(config: &BridgeConfig, connection_id: Option<String>) -> Result<(), String> {
    use crate::webapp;
    let Some(id) = connection_id.filter(|id| id != registry::LOCAL_CONNECTION_ID) else {
        return webapp::open_local(&config.local, &config.facts).await;
    };
    let stores = config.stores.clone();
    let entry = tokio::task::spawn_blocking(move || stores.read_registry())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
        .and_then(|reg| {
            registry::find(&reg, &id).cloned().ok_or_else(|| "that connection is not saved any more".to_owned())
        })?;
    match entry["kind"].as_str() {
        Some("local") => webapp::open_local(&config.local, &config.facts).await,
        Some("ssh") => Err(webapp::SSH_UNAVAILABLE.to_owned()),
        _ => webapp::open_remote(entry["url"].as_str().unwrap_or_default(), &crate::browser::system_browser()).await,
    }
}

/// A file the user attached, read whole unless it is over `max_bytes` (its size is checked first,
/// and the read itself is capped, so a file that grows meanwhile cannot fill memory).
fn read_capped(path: &str, max_bytes: usize) -> Result<hermes_model::composer::FileData, Text> {
    use std::io::Read as _;
    let name =
        std::path::Path::new(path).file_name().map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned());
    let too_big = || Text::from(msg!("file.too_big", name = &name, mb = max_bytes / (1024 * 1024)));
    let unreadable = |e: std::io::Error| Text::from(msg!("file.unreadable", name = &name, error = e));
    // Looked at before it is opened: Windows refuses to open a directory at all, Unix opens it.
    let meta = std::fs::metadata(path).map_err(unreadable)?;
    if !meta.is_file() {
        return Err(msg!("file.not_a_file", name = &name).into());
    }
    if usize::try_from(meta.len()).map_or(true, |len| len > max_bytes) {
        return Err(too_big());
    }
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1).read_to_end(&mut bytes).map_err(unreadable)?;
    if bytes.len() > max_bytes {
        return Err(too_big());
    }
    Ok(hermes_model::composer::FileData { name, bytes })
}

fn failure_of(e: RpcError) -> Failure {
    Failure { code: Some(e.code), message: e.message, data: e.data, local: None }
}

/// What the app itself found about a call: said in the user's language, with its English beside
/// it for the text that quotes it.
fn call_failure(failure: CallFailure) -> Failure {
    match failure {
        CallFailure::NotReady => Failure::said(msg!("call.not_connected"), "not connected"),
        CallFailure::Disconnected => Failure::said(msg!("call.dropped"), "the connection dropped before the answer"),
        CallFailure::TimedOut { after_ms } => Failure::said(
            msg!("call.timed_out", seconds = after_ms / 1000),
            format!("no answer after {} s", after_ms / 1000),
        ),
    }
}

/// The connection the model asked for last: what "try again" rebuilds.
#[derive(Clone)]
struct Wanted {
    epoch: u64,
    connection_id: Option<String>,
    /// Save it as `lastUsed` once it connects.
    remember: bool,
}

/// How often the saved connections are looked at for changes (Electron hears its own writes;
/// this app also sees Electron's and the Webapp's).
const REGISTRY_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// The modification times of the registry and of the sign-in store: what the saved connections
/// as the model knows them were read from.
type Stamp = (Option<std::time::SystemTime>, Option<std::time::SystemTime>);

fn stamp_of(stores: &Stores) -> Stamp {
    let modified = |path: PathBuf| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    (modified(stores.registry_path()), modified(stores.tokens_path()))
}

/// The saved connections as the model hears of them: the picker's list with the connection the
/// launch mode opens, and the registry Settings shows. A sign-in store that cannot be read shows
/// no entry signed in.
fn registry_events(stores: &Stores, reg: &Value) -> [Event; 2] {
    let (connections, launch) = connections_of(reg);
    let signed_in = stores.signed_in(reg).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "the sign-ins could not be read");
        Vec::new()
    });
    [
        Event::ConnectionsLoaded { connections, last_used: launch },
        Event::ConnectionRegistryLoaded { registry: sanitized_registry(reg, &signed_in) },
    ]
}

/// What a store task found, for the worker to hand on in order: `stamp` is what the events were
/// read from (`None`: they carry no registry).
struct Settled {
    events: Vec<Event>,
    stamp: Option<Stamp>,
}

impl Settled {
    /// `answer` after the registry as it is now.
    fn with_registry(stores: &Stores, reg: &Value, extra: impl IntoIterator<Item = Event>, answer: Event) -> Settled {
        let stamp = stamp_of(stores);
        let mut events: Vec<Event> = registry_events(stores, reg).into();
        events.extend(extra);
        events.push(answer);
        Settled { events, stamp: Some(stamp) }
    }
}

struct Worker {
    config: BridgeConfig,
    queue: Arc<Queue<Event>>,
    /// The single preference writer: writes reach the store in the order the model submitted them.
    pref_writer: PrefWriter,
    conn: Option<Conn>,
    wanted: Option<Wanted>,
    /// What the saved connections the model has were read from (`None`: none yet, or the last
    /// read failed: read again).
    registry_stamp: Option<Stamp>,
    /// The model has been given a list (the empty one, when the first read failed).
    listed: bool,
    /// The first read of the preferences failed: the model was told so and is read to again each
    /// tick until one succeeds.
    prefs_unread: bool,
    /// Store tasks report here, so the registry they wrote reaches the model before their answer
    /// and the poll knows it has been read.
    settled: mpsc::UnboundedSender<Settled>,
    /// The sign-ins in progress, by connection id: sending stops one.
    sign_ins: HashMap<String, tokio::sync::oneshot::Sender<()>>,
}

impl Worker {
    fn new(config: BridgeConfig, queue: Arc<Queue<Event>>, settled: mpsc::UnboundedSender<Settled>) -> Worker {
        Worker {
            pref_writer: PrefWriter::start(config.stores.clone(), queue.clone()),
            config,
            queue,
            conn: None,
            wanted: None,
            registry_stamp: None,
            listed: false,
            prefs_unread: false,
            settled,
            sign_ins: HashMap::new(),
        }
    }

    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<Command>,
        mut settled: mpsc::UnboundedReceiver<Settled>,
    ) {
        let mut registry_poll = tokio::time::interval(REGISTRY_POLL);
        registry_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => self.command(command).await,
                    None => break,
                },
                input = next_input(&mut self.conn) => self.input(input),
                Some(done) = settled.recv() => {
                    if done.stamp.is_some() {
                        self.registry_stamp = done.stamp;
                    }
                    self.queue.push_all(done.events);
                }
                _ = registry_poll.tick() => {
                    self.refresh_connections().await;
                    self.reread_prefs().await;
                }
            }
        }
        let events = self.disconnect(None);
        self.queue.push_all(events);
    }

    /// Read the saved connections when the registry or the sign-ins changed since the last good
    /// read (the first tick reads them at start).
    async fn refresh_connections(&mut self) {
        let stores = self.config.stores.clone();
        let stamp = tokio::task::spawn_blocking(move || stamp_of(&stores)).await.unwrap_or_default();
        if self.registry_stamp == Some(stamp) {
            return;
        }
        let stores = self.config.stores.clone();
        let read =
            tokio::task::spawn_blocking(move || stores.read_registry().map(|reg| registry_events(&stores, &reg))).await;
        let events = match read {
            Ok(Ok(events)) => Some(events),
            // An unreadable registry still leaves the local gateway; it is read again next tick.
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "the saved connections could not be read");
                None
            }
            Err(_) => None,
        };
        let read_ok = events.is_some();
        // A failed first read still lets the app start (on this device); a failed later one keeps
        // the list the model has.
        if !self.listed {
            // The first batch also says which languages to speak, so the first frame is in it.
            let stores = self.config.stores.clone();
            let saved = tokio::task::spawn_blocking(move || stores.read_prefs()).await.ok().and_then(Result::ok);
            // Unreadable is not empty: the model holds its section writes until a read succeeds.
            self.prefs_unread = saved.is_none();
            let prefs =
                saved.as_ref().map_or(Event::PrefsUnreadable, |p| Event::PrefsLoaded { values: p.values.clone() });
            let saved = saved.and_then(|prefs| prefs.values.get(hermes_text::LOCALE_PREFERENCE).cloned());
            let wanted = languages(saved.as_ref().and_then(Value::as_str), hermes_text::system_languages());
            let listed = events
                .map_or_else(|| vec![Event::ConnectionsLoaded { connections: Vec::new(), last_used: None }], Vec::from);
            self.queue.push_all(std::iter::once(wanted).chain(listed).chain([prefs]));
            self.listed = true;
        } else if let Some(events) = events {
            self.queue.push_all(events);
        }
        self.registry_stamp = read_ok.then_some(stamp);
    }

    /// Read the preferences again after a failed start-up read, until one succeeds.
    async fn reread_prefs(&mut self) {
        if !self.prefs_unread {
            return;
        }
        let stores = self.config.stores.clone();
        if let Some(prefs) = tokio::task::spawn_blocking(move || stores.read_prefs()).await.ok().and_then(Result::ok) {
            self.queue.push_all([Event::PrefsLoaded { values: prefs.values }]);
            self.prefs_unread = false;
        }
    }

    /// Run a store write off the loop; its registry and then its answer reach the model in order.
    fn store_op(
        &self,
        generation: u64,
        op: impl FnOnce(&Stores) -> Result<(Value, Option<Event>), StoreError> + Send + 'static,
    ) {
        let (settled, stores) = (self.settled.clone(), self.config.stores.clone());
        tokio::task::spawn_blocking(move || {
            let done = match op(&stores) {
                Ok((reg, extra)) => {
                    let answer = Event::ConnectionStoreAnswered { generation, result: Ok(()) };
                    Settled::with_registry(&stores, &reg, extra, answer)
                }
                Err(e) => Settled {
                    events: vec![Event::ConnectionStoreAnswered { generation, result: Err(store_failure(e)) }],
                    stamp: None,
                },
            };
            let _ = settled.send(done);
        });
    }

    /// An OAuth change finished: the sign-ins changed, so the registry Settings shows goes first.
    fn oauth_done(settled: &mpsc::UnboundedSender<Settled>, stores: &Stores, answer: Event) {
        let done = match stores.read_registry() {
            Ok(reg) => Settled::with_registry(stores, &reg, None, answer),
            Err(_) => Settled { events: vec![answer], stamp: None },
        };
        let _ = settled.send(done);
    }

    fn input(&mut self, input: Input) {
        let Some(conn) = &mut self.conn else { return };
        let was_ready = matches!(conn.gateway.status(), Status::Ready);
        let out = conn.gateway.handle(conn.driver.now(), input);
        let events = conn.apply(out);
        let ready = matches!(conn.gateway.status(), Status::Ready);
        self.queue.push_all(events);
        if ready && !was_ready {
            self.connected();
        }
    }

    /// The connection is up: a connection the user chose is the last used now (Electron saves
    /// only a source that worked).
    fn connected(&mut self) {
        let Some(wanted) = self.wanted.as_mut().filter(|w| w.remember) else { return };
        wanted.remember = false;
        let id = wanted.connection_id.clone().unwrap_or_else(|| registry::LOCAL_CONNECTION_ID.to_owned());
        let stores = self.config.stores.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = stores.set_last_used(&id) {
                tracing::warn!(error = %e, "the connection used could not be remembered");
            }
        });
    }

    /// A roster call is fenced to the connection-generation it was issued under; anything else is
    /// answered unsent rather than reaching the wrong gateway.
    fn call(
        wanted: Option<&Wanted>,
        queue: &Queue<Event>,
        conn: &mut Conn,
        tag: Tag,
        method: &'static str,
        params: Value,
    ) -> Option<Output> {
        if !Self::accepts_roster_call(wanted, conn, &tag) {
            queue.push_all([Event::Answered { tag, result: Err(call_failure(CallFailure::NotReady)) }]);
            return None;
        }
        let timeout = call_timeout(method, &params);
        let now = conn.driver.now();
        let (id, out) = conn.gateway.call(now, method, params, timeout);
        // Before `apply`: an answer can already be in `out` (not connected).
        conn.tags.insert(id, tag);
        Some(out)
    }

    fn rest(queue: &Queue<Event>, conn: &mut Conn, tag: RestTag, request: RestRequest) -> Option<Output> {
        if tag.epoch != conn.epoch {
            let failure = RestFailure::new(RestFailureKind::NotConnected, "the connection changed");
            queue.push_all([Event::RestAnswered { tag, result: Err(failure) }]);
            return None;
        }
        let now = conn.driver.now();
        let (id, out) = conn.gateway.request(now, request);
        // Before `apply`: an answer can already be in `out` (not connected, a path that cannot be sent).
        conn.rest.insert(id, tag);
        Some(out)
    }

    fn accepts_roster_call(wanted: Option<&Wanted>, conn: &Conn, tag: &Tag) -> bool {
        let Tag::Roster { epoch, connection, .. } = tag else { return true };
        let current =
            wanted.and_then(|w| w.connection_id.clone()).unwrap_or_else(|| registry::LOCAL_CONNECTION_ID.to_owned());
        *epoch == conn.epoch && *connection == current
    }

    async fn command(&mut self, command: Command) {
        let Some(command) = prefs::command(&self.pref_writer, command) else { return };
        if let Command::Connect { epoch, connection_id, remember } = command {
            self.wanted = Some(Wanted { epoch, connection_id, remember });
            self.connect().await;
            return;
        }
        if matches!(command, Command::Reconnect) && self.reconnect_rebuilds() {
            self.connect().await;
            return;
        }
        let command = match self.io_command(command) {
            Some(command) => command,
            None => return,
        };
        let command = match self.store_command(command) {
            Some(command) => command,
            None => return,
        };
        self.connected_command(command).await;
    }

    fn reconnect_rebuilds(&self) -> bool {
        match &self.conn {
            None => true,
            Some(conn) => matches!(conn.gateway.status(), Status::Failed { .. } | Status::SignInRequired { .. }),
        }
    }

    /// Commands answered without a gateway connection: timers, files, pages and update checks.
    fn io_command(&mut self, command: Command) -> Option<Command> {
        match command {
            Command::OpenSettings { connection_id } => {
                self.open_settings(connection_id);
                None
            }
            Command::CheckUpdate => {
                let (queue, version) = (self.queue.clone(), self.config.version.clone());
                tokio::spawn(async move {
                    let result = crate::update_check::check_github(&version).await;
                    queue.push_all([Event::UpdateChecked { result: result.map_err(Text::raw) }]);
                });
                None
            }
            Command::OpenDownload { url } => {
                let queue = self.queue.clone();
                tokio::spawn(async move {
                    // Whatever the model asks for, only a page of the feed's own repository opens.
                    let result = if crate::update_check::is_release_page(&url, crate::update_check::REPO) {
                        crate::browser::system_browser()(url).await
                    } else {
                        Err("that is not a page of the update feed".to_owned())
                    };
                    queue.push_all([Event::DownloadOpened { result: result.map_err(Text::raw) }]);
                });
                None
            }
            Command::OpenUrl { epoch, serial, url } => {
                // The sign-in page is opened by the browser the config names, and only a web page
                // is: whatever the model asks for, the opener refuses anything else.
                let queue = self.queue.clone();
                let open = self.config.browser.clone().unwrap_or_else(crate::browser::system_browser);
                tokio::spawn(async move {
                    // Whatever the model asks for, only a web page is opened (the system opener
                    // checks too, but the opener a config supplies need not).
                    let result = if crate::browser::is_web_url(&url) {
                        open(url).await
                    } else {
                        Err("only http(s) pages are opened".to_owned())
                    };
                    let result = result.map_err(Text::raw);
                    queue.push_all([Event::Page(hermes_model::PageEvent::UrlOpened { epoch, serial, result })]);
                });
                None
            }
            Command::After { epoch, id, millis } => {
                let queue = self.queue.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
                    queue.push_all([Event::Page(hermes_model::PageEvent::Elapsed { epoch, id })]);
                });
                None
            }
            Command::ReadFile { session_id, id, path, max_bytes } => {
                // Disk, not the gateway: it needs no connection, and never blocks the loop.
                let queue = self.queue.clone();
                tokio::task::spawn_blocking(move || {
                    let result = read_capped(&path, max_bytes);
                    queue.push_all([Event::FileRead { session_id, id, result }]);
                });
                None
            }
            command => Some(command),
        }
    }

    /// Commands answered by the shared stores or their own probes, never by the gateway.
    fn store_command(&mut self, command: Command) -> Option<Command> {
        match command {
            Command::SaveConnection { generation, payload } => {
                self.store_op(generation, move |stores| {
                    let saved = stores.save_connection(&payload)?;
                    let id = saved.entry["id"].as_str().map(str::to_owned);
                    let dial = id.filter(|_| saved.dial_changed).map(|id| Event::ConnectionDialChanged { id });
                    Ok((saved.registry, dial))
                });
                None
            }
            Command::RemoveConnection { generation, id } => {
                self.store_op(generation, move |stores| Ok((stores.remove_connection(&id)?, None)));
                None
            }
            Command::SetPrimaryConnection { generation, id } => {
                self.store_op(generation, move |stores| Ok((stores.set_primary(&id)?, None)));
                None
            }
            Command::SetLaunchMode { generation, mode } => {
                self.store_op(generation, move |stores| Ok((stores.set_launch_mode(&mode)?, None)));
                None
            }
            Command::TestConnection { generation, id } => {
                let (queue, config) = (self.queue.clone(), self.config.clone());
                tokio::spawn(async move {
                    let result = crate::connection_test::test(&config, &id).await;
                    queue.push_all([Event::ConnectionTested { generation, id, result }]);
                });
                None
            }
            Command::OAuthSignOut { id } => {
                let (settled, stores) = (self.settled.clone(), self.config.stores.clone());
                tokio::task::spawn_blocking(move || {
                    let result = stores.sign_out(&id).map_err(store_failure);
                    Worker::oauth_done(
                        &settled,
                        &stores,
                        Event::OAuthProgress { id, action: "sign-out".into(), result },
                    );
                });
                None
            }
            Command::OAuthSignIn { id } => {
                let (stop, stopped) = tokio::sync::oneshot::channel();
                self.sign_ins.insert(id.clone(), stop);
                let (settled, config) = (self.settled.clone(), self.config.clone());
                tokio::spawn(async move {
                    let result = crate::connection_test::oauth_sign_in(&config, &id, stopped).await;
                    let answer = Event::OAuthProgress { id, action: "sign-in".into(), result };
                    let stores = config.stores.clone();
                    let _ = tokio::task::spawn_blocking(move || Worker::oauth_done(&settled, &stores, answer)).await;
                });
                None
            }
            Command::OAuthCancel { id } => {
                // A sign-in that already ended has nobody listening: its answer is on its way.
                if let Some(stop) = self.sign_ins.remove(&id) {
                    let _ = stop.send(());
                }
                None
            }
            command => Some(command),
        }
    }

    async fn connected_command(&mut self, command: Command) {
        let Some(conn) = &mut self.conn else {
            return self.unconnected(command);
        };
        let now = conn.driver.now();
        let out = match command {
            Command::Connect { .. }
            | Command::ReadFile { .. }
            | Command::OpenSettings { .. }
            | Command::CheckUpdate
            | Command::OpenUrl { .. }
            | Command::After { .. }
            | Command::OpenDownload { .. } => return,
            Command::Call { tag, method, params } => {
                match Self::call(self.wanted.as_ref(), &self.queue, conn, tag, method, params) {
                    Some(out) => out,
                    None => return,
                }
            }
            Command::Rest { tag, request } => match Self::rest(&self.queue, conn, tag, request) {
                Some(out) => out,
                None => return,
            },
            Command::Watch { session_id, profile, cursor } => {
                conn.gateway.watch(&session_id, profile.as_deref(), cursor);
                return;
            }
            Command::Unwatch { session_id } => conn.gateway.unwatch(now, &session_id),
            Command::Submit { input_id, params } => conn.gateway.submit(now, &input_id, params),
            Command::RetryInput { input_id } => conn.gateway.retry_submission(now, &input_id).1,
            Command::DiscardInput { input_id } => conn.gateway.discard_submission(now, &input_id).1,
            Command::Respond { request_id, result } => {
                // A refusal is the client failing the request (Electron's `request.fail`), not the
                // "not shown here" abstention `Gateway::decline` sends.
                let result = result.map_err(|message| RpcError { code: RpcError::INTERNAL_ERROR, message, data: None });
                conn.gateway.respond(&request_id, result).1
            }
            Command::Reconnect => conn.gateway.start(now),
            // Store and probe commands are answered before the connection match above.
            _ => return,
        };
        let events = conn.apply(out);
        self.queue.push_all(events);
    }

    /// Open the Webapp's Settings for a saved connection (`None`: this computer's gateway). It
    /// runs on its own task: a first run builds the Webapp, which takes a while.
    fn open_settings(&self, connection_id: Option<String>) {
        let queue = self.queue.clone();
        let config = self.config.clone();
        tokio::spawn(async move {
            let result = settings_for(&config, connection_id).await;
            queue.push_all([Event::SettingsOpened { result: result.map_err(Text::raw) }]);
        });
    }

    /// A command with no connection to carry it: the model still hears back, so nothing waits.
    fn unconnected(&mut self, command: Command) {
        let epoch = self.wanted.as_ref().map_or(0, |w| w.epoch);
        let event = match command {
            Command::Call { tag, .. } => Event::Answered { tag, result: Err(call_failure(CallFailure::NotReady)) },
            Command::Rest { tag, .. } => {
                let failure = RestFailure::new(RestFailureKind::NotConnected, "not connected");
                Event::RestAnswered { tag, result: Err(failure) }
            }
            Command::Submit { input_id, .. } => {
                let reason = "not connected to a gateway".to_owned();
                let event = GatewayEvent::Submission(SubmissionEvent::NotSent { input_id, reason });
                Event::Gateway { epoch, event }
            }
            _ => return,
        };
        self.queue.push_all([event]);
    }

    /// Leave the current gateway and dial the wanted connection (`None`: the local one).
    async fn connect(&mut self) {
        let Some(Wanted { epoch, connection_id, .. }) = self.wanted.clone() else {
            let events = self.disconnect(None);
            self.queue.push_all(events);
            return;
        };
        let owed = self.disconnect(Some(epoch));
        self.queue.push_all(owed);
        let id = connection_id.clone().unwrap_or_else(|| registry::LOCAL_CONNECTION_ID.to_owned());
        let (tx, rx) = mpsc::unbounded_channel();
        let built = match connection_id {
            None => Ok(self.local(tx)),
            Some(id) => self.saved(&id, tx).await,
        };
        let (gateway, driver) = match built {
            Ok(pair) => pair,
            Err(reason) => {
                let event = GatewayEvent::Status(Status::Failed { reason });
                self.queue.push_all([Event::Gateway { epoch, event }]);
                return;
            }
        };
        let journal = journal_store(&id);
        let gateway = match &self.config.kv_root {
            Some(_) => gateway.with_journal(journal),
            None => gateway,
        };
        let mut conn = Conn { epoch, gateway, driver, inputs: rx, tags: HashMap::new(), rest: HashMap::new() };
        let now = conn.driver.now();
        let mut out = conn.gateway.start(now);
        if self.config.kv_root.is_some() {
            let loaded = conn.gateway.load_journal(now);
            out.effects.extend(loaded.effects);
            out.events.extend(loaded.events);
        }
        let events = conn.apply(out);
        self.conn = Some(conn);
        self.queue.push_all(events);
    }

    /// Leave the current gateway. `rebuilding`: the epoch the same connection is dialed again
    /// under (the model still holds it): what the old gateway still owed is answered, so no call
    /// or slot waits for good. Under another epoch the model has left it and hears nothing.
    fn disconnect(&mut self, rebuilding: Option<u64>) -> Vec<Event> {
        let Some(mut conn) = self.conn.take() else { return Vec::new() };
        let now = conn.driver.now();
        let out = conn.gateway.stop(now);
        for effect in out.effects {
            conn.driver.execute(effect);
        }
        let same_epoch = rebuilding == Some(conn.epoch);
        let mut events: Vec<Event> = if same_epoch {
            out.events.into_iter().filter_map(|event| conn.event(event)).collect()
        } else {
            Vec::new()
        };
        for (_, tag) in conn.tags.drain() {
            // A roster call is always answered, even when its old epoch makes the model ignore the
            // answer after a switch: no bridge-held request silently vanishes.
            if same_epoch || matches!(tag, Tag::Roster { .. }) {
                let failure = Failure::said(msg!("call.rebuilt"), "the connection was rebuilt before the answer");
                events.push(Event::Answered { tag, result: Err(failure) });
            }
        }
        if same_epoch {
            for (_, tag) in conn.rest.drain() {
                let failure = RestFailure::new(RestFailureKind::NotConnected, "the connection was rebuilt");
                events.push(Event::RestAnswered { tag, result: Err(failure) });
            }
        }
        events
    }

    fn config(&self) -> GatewayConfig {
        GatewayConfig::desktop(&self.config.version)
    }

    fn driver(&self, tx: mpsc::UnboundedSender<Input>) -> Driver {
        let driver = Driver::new(tx).with_stores(self.config.stores.clone());
        match &self.config.kv_root {
            Some(root) => driver.with_kv(root.clone()),
            None => driver,
        }
    }

    fn local(&self, tx: mpsc::UnboundedSender<Input>) -> (Gateway, Driver) {
        let driver = self.driver(tx).with_local(self.config.local.clone(), self.config.facts.clone());
        (Gateway::new(self.config()), driver)
    }

    async fn saved(&self, id: &str, tx: mpsc::UnboundedSender<Input>) -> Result<(Gateway, Driver), String> {
        let stores = self.config.stores.clone();
        let wanted = id.to_owned();
        let snapshot = tokio::task::spawn_blocking(move || stores.dial_snapshot(&wanted))
            .await
            .map_err(|_| "reading the saved connection failed".to_owned())?
            .map_err(|e| e.to_string())?;
        match snapshot.entry["kind"].as_str() {
            Some("local") => Ok(self.local(tx)),
            Some("ssh") => {
                let entry = SshEntry::from_entry(&snapshot.entry)?;
                let link = SshLink::new(entry.target.clone(), &self.config.ssh_control_dir);
                // The host's own `hermes`, home and environment.
                let driver = self.driver(tx).with_ssh(&entry, link, HermesCommand::new("hermes"));
                Ok((Gateway::new(self.config()), driver))
            }
            Some("remote" | "cloud") => {
                let target = remote::target(&snapshot)?;
                let driver = self.driver(tx);
                let wall = remote::wall_clock(driver.wall_clock());
                Ok((Gateway::remote(self.config(), target, wall), driver))
            }
            other => Err(format!("unknown connection kind {other:?}")),
        }
    }
}

/// The current connection's next input; never, without one.
async fn next_input(conn: &mut Option<Conn>) -> Input {
    match conn {
        Some(conn) => match conn.inputs.recv().await {
            Some(input) => input,
            None => std::future::pending().await,
        },
        None => std::future::pending().await,
    }
}

/// The journal's store name for a connection (letters, digits, `.`, `_`, `-`).
fn journal_store(connection_id: &str) -> String {
    let id: String = connection_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    format!("journal-{id}")
}

/// The languages to speak, the most wanted first: the choice saved in `ui-preferences.json` (the
/// Rune-only key), then the system's.
pub fn languages(saved: Option<&str>, system: Vec<String>) -> Event {
    let tags = saved.filter(|s| !s.trim().is_empty()).map(str::to_owned).into_iter().chain(system).collect();
    Event::LanguagesPreferred { tags }
}

/// The shared store refused: its own words (the ones every writer of it gives), in a sentence of
/// ours.
fn store_failure(e: StoreError) -> Failure {
    let english = e.to_string();
    Failure::said(msg!("conn.store_refused", error = english.as_str()), english)
}

/// The registry as the Settings screen may hold it: no token or header value, each entry whose
/// token is a sealed Electron envelope marked `tokenSealed`, and each oauth-mode entry marked
/// `signedIn` (whether `signed_in` names it; never the sign-in itself).
pub fn sanitized_registry(reg: &Value, signed_in: &[String]) -> Value {
    let mut public = store_connection::public_registry(reg);
    mark_sealed(reg, &mut public);
    if let Some(entries) = public.get_mut("connections").and_then(Value::as_array_mut) {
        for entry in entries.iter_mut().filter(|e| e["authMode"] == "oauth") {
            let id = entry["id"].as_str().unwrap_or_default();
            entry["signedIn"] = Value::Bool(signed_in.iter().any(|s| s == id));
        }
    }
    public
}

/// Add `tokenSealed` to the sanitized registry's entries (the secret itself is never copied).
fn mark_sealed(raw: &Value, public: &mut Value) {
    let sealed: std::collections::BTreeMap<String, bool> = registry::connections(raw)
        .iter()
        .filter_map(|entry| {
            let id = entry["id"].as_str()?.to_owned();
            let sealed = matches!(entry.get("token"), Some(Value::Object(t)) if t.get("encoding").and_then(Value::as_str) == Some("safeStorage"));
            Some((id, sealed))
        })
        .collect();
    if let Some(entries) = public.get_mut("connections").and_then(Value::as_array_mut) {
        for entry in entries {
            if let Some(id) = entry.get("id").and_then(Value::as_str)
                && sealed.get(id) == Some(&true)
            {
                entry["tokenSealed"] = Value::Bool(true);
            }
        }
    }
}

/// The saved connections as the picker shows them, and the one the launch mode opens
/// (`launchMode`: `last-used` opens `lastUsed`, otherwise `primary`).
pub fn connections_of(registry: &Value) -> (Vec<Connection>, Option<String>) {
    let connections = registry::connections(registry)
        .iter()
        .filter_map(|entry| {
            let id = entry["id"].as_str()?.to_owned();
            let kind = entry["kind"].as_str().unwrap_or("local").to_owned();
            let label = match entry["label"].as_str().filter(|l| !l.is_empty()).unwrap_or(&id) {
                registry::LOCAL_DEFAULT_LABEL if kind == "local" => msg!("connection.this_device").into(),
                label => Text::raw(label),
            };
            Some(Connection { unusable: unusable(entry), id, kind, label })
        })
        .collect();
    let key = if registry["launchMode"] == "last-used" { "lastUsed" } else { "primary" };
    let launch = registry[key].as_str().map(str::to_owned);
    (connections, launch)
}

/// Why a saved connection cannot be dialed by this app (its secret is sealed in Electron's
/// keychain, or missing).
fn unusable(entry: &Value) -> Option<Text> {
    let remote = matches!(entry["kind"].as_str(), Some("remote" | "cloud"));
    if !remote || entry["authMode"] == "oauth" {
        return None;
    }
    let (token, _) = hermes_store::connection::secrets(entry);
    token.is_none().then(|| msg!("connection.sealed_token").into())
}

#[cfg(test)]
mod tests;

/// How long a call may wait for its answer. A compression is one LLM round-trip per chunk of
/// history: it can outlive the default two minutes on a long session, and the owner's own summary
/// ceiling is ten minutes, so the client gives up a minute after that, the same point as Electron
/// (`SESSION_COMPRESS_TIMEOUT_MS`) and the CLI. The request stays retained either way, so a
/// timeout is a lost answer, never a second compression.
fn call_timeout(method: &str, params: &Value) -> Timeout {
    let compressing =
        method == "session.mutate" && params.get("operation").and_then(|o| o.as_str()) == Some("compress");
    if compressing { Timeout::After(COMPRESS_TIMEOUT_MS) } else { Timeout::Default }
}

const COMPRESS_TIMEOUT_MS: u64 = 11 * 60_000;
