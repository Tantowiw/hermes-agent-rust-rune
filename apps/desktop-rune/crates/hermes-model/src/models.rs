//! The Models page: which providers the profile is signed in to, their API keys and sign-ins, and
//! the model new sessions start with.
//!
//! - **The catalog** is `model.options` with the unconfigured providers included (the same
//!   builder the chat's menu reads, so the two agree), asked for the profile the window looks at
//!   ([`State::profile`]). A provider is *connected* when the gateway says it is authenticated.
//! - **An API key** is `model.save_key` (the gateway refuses a provider that is not key-based, and
//!   a managed install); the answer is that provider's refreshed row. The key is typed into a
//!   secure field of the view and travels once in the event that saves it ([`Sensitive`]); it is
//!   not kept here, not printed, and not put in a URL or a message. The view keeps what the user
//!   typed until the gateway says it is saved, so a refusal does not lose it.
//! - **Disconnecting** is `model.disconnect` (env keys and OAuth state both), after a question: it
//!   removes credentials. The destructive answer waits for the dialog to settle (the view).
//! - **Signing in** to an account provider is the device-code flow of `hermes_cli/web_routers/
//!   oauth.py`: `POST .../start` answers a code and a page, the page opens in the system browser,
//!   and the sign-in is long-polled until it leaves `pending` (`apps/desktop/src/api/config.ts`
//!   `pollOAuthSession`: 25 s holds, a 45 s deadline). A second after a `pending` answer the poll
//!   is asked again, so a gateway that does not hold the request is not hammered
//!   (Electron's `restOfLongPollGap` waits out the rest of a two-second gap from the ask's start;
//!   the model has no clock, so the gap here is one second after the answer), and the sign-in
//!   expires when the code does. Everything of one sign-in
//!   is bound to its serial: an answer for a sign-in the user cancelled or replaced changes
//!   nothing, and a session the server opened for it is cancelled there.
//! - **The main model** is `POST /api/model/set` (scope `main`): it writes the profile's config for
//!   new sessions. A guarded model (cost, data policy) answers `confirm_required` and writes
//!   nothing; the user's yes sends the same pick again with `confirm_expensive_model`.
//!
//! Everything is read for the profile the window looks at; switching profiles drops it (the
//! catalog's generation keeps moving, so an answer for the profile left is ignored).

use crate::rest::{self, RestSlot};
use crate::{Command, Failure, State, Tag};
use hermes_gateway::RestRequest;
use hermes_platform::{HttpMethod, Sensitive};
use hermes_text::{Msg, Text, msg};
use hermes_wire::types::{ModelOptionProvider, ModelOptionsResult};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Prefix of the REST slots of the main-model writes.
pub(crate) const MAIN_SLOT: &str = "model-main:";
/// The slot of the sign-in providers list.
const OAUTH_LIST: &str = "oauth-list";
const OAUTH_START: &str = "oauth-start:";
const OAUTH_POLL: &str = "oauth-poll:";
const OAUTH_CANCEL: &str = "oauth-cancel:";
/// How long the gateway holds a poll, at most (`OAUTH_LONG_POLL_SECONDS`), and the deadline that
/// leaves room for the hold (`OAUTH_LONG_POLL_TIMEOUT_MS`).
const POLL_HOLD_S: u64 = 25;
const POLL_TIMEOUT_MS: u64 = 45_000;
/// The pause before the next poll after a `pending` one.
const POLL_GAP_MS: u64 = 1_000;
/// A sign-in that tells no lifetime lives this long (`expires_in` falls back to 15 minutes).
const DEFAULT_EXPIRY_S: u64 = 900;

/// A hand-over to the page: how a provider authenticates, as far as this page can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Auth {
    /// A key pasted into `key_env` (`model.save_key`).
    ApiKey,
    /// An account signed in in the browser (the device-code flow).
    Account,
    /// Something only a terminal does (`hermes model`, a CLI of the provider's).
    Elsewhere,
}

/// One provider as the page lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderRow {
    pub slug: String,
    pub name: String,
    pub connected: bool,
    pub auth: Auth,
    /// The environment variable a key is saved under.
    pub key_env: Option<String>,
    pub models: usize,
    /// The provider of the profile's main model.
    pub current: bool,
    /// What the gateway says about signing in (an account provider), or how to configure it.
    pub hint: Option<String>,
    /// The command that signs in outside the app (an external account), when it has one.
    pub cli_command: Option<String>,
    /// The gateway can remove its credentials (`model.disconnect`); an external CLI's it cannot.
    pub can_disconnect: bool,
}

/// An account provider of `/api/providers/oauth`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountProvider {
    pub id: String,
    pub name: String,
    /// `device_code` signs in here; `external` needs `cli_command` in a terminal.
    pub flow: String,
    pub cli_command: Option<String>,
    pub logged_in: bool,
    /// The gateway can remove it itself (an external CLI's credential it cannot).
    pub disconnectable: bool,
}

/// What came of the last key save or disconnect of a provider.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Saved,
    Disconnected,
    SignedIn,
    Failed(Text),
}

/// What an operation on a provider's credentials is.
#[derive(Clone, Debug, PartialEq, Eq)]
enum KeyOp {
    Save { slug: String },
    Disconnect { slug: String },
}

/// The question before credentials are removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisconnectAsk {
    pub slug: String,
    pub name: String,
}

/// Where a sign-in stands.
#[derive(Clone, PartialEq)]
pub enum LoginStage {
    /// The start was asked.
    Starting,
    /// The page is open (or was asked to open): the user enters the code there.
    Waiting {
        /// The code the provider's page asks for. Not a credential, but it is not logged either.
        user_code: Sensitive<String>,
        url: String,
        /// The system browser could not be opened (the user opens `url` by hand).
        open_error: Option<Text>,
    },
    Failed(Text),
}

/// A provider sign-in in progress.
#[derive(Clone, PartialEq)]
pub struct Login {
    pub serial: u64,
    pub provider: String,
    pub name: String,
    pub stage: LoginStage,
    /// The server's session of this sign-in (cancelled there when the user cancels).
    session_id: Option<String>,
    /// The profile it was started for: the server binds the session to it, so every poll and the
    /// cancel name it, whatever the window looks at by then.
    profile: Option<String>,
}

// The page and the session of a sign-in are the user's: only its shape is printed.
impl std::fmt::Debug for LoginStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            LoginStage::Starting => "Starting",
            LoginStage::Waiting { .. } => "Waiting",
            LoginStage::Failed(_) => "Failed",
        })
    }
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login")
            .field("serial", &self.serial)
            .field("provider", &self.provider)
            .field("stage", &self.stage)
            .finish_non_exhaustive()
    }
}

/// What a timer of the page is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Timer {
    /// The next poll of sign-in `serial`.
    Poll(u64),
    /// Sign-in `serial` lives no longer.
    Expiry(u64),
}

/// A guarded main model the gateway asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MainConfirm {
    pub provider: String,
    pub model: String,
    pub message: String,
}

/// The main model's write.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MainModel {
    /// A write of `(provider, model)` is in flight.
    pub working: Option<(String, String)>,
    pub confirm: Option<MainConfirm>,
    pub error: Option<Text>,
    /// The last write applied (shown once).
    pub applied: Option<(String, String)>,
    serial: u64,
}

/// The catalog the page reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    pub options: Option<ModelOptionsResult>,
    pub loading: bool,
    pub error: Option<Text>,
    pub(crate) generation: u64,
}

impl Catalog {
    /// An answer to the read of `generation` (an older one changes nothing).
    pub(crate) fn apply(&mut self, generation: u64, result: Result<Value, Failure>) {
        if generation != self.generation {
            return;
        }
        self.loading = false;
        match result
            .and_then(|v| serde_json::from_value::<ModelOptionsResult>(v).map_err(|e| Failure::new(e.to_string())))
        {
            Ok(options) => {
                self.options = Some(options);
                self.error = None;
            }
            Err(e) => self.error = Some(e.text()),
        }
    }

    /// Back to nothing read (another profile): the generation keeps moving, so an answer still on
    /// its way for the profile left finds a newer one.
    fn reset(&mut self) {
        *self = Catalog { generation: self.generation + 1, ..Catalog::default() };
    }
}

/// The page's state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelsCenter {
    pub catalog: Catalog,
    /// What came of the last operation on each provider, by slug.
    pub outcomes: BTreeMap<String, Outcome>,
    /// How many keys were saved, by slug: the view clears the field when this moves.
    pub saved: BTreeMap<String, u64>,
    pub disconnect: Option<DisconnectAsk>,
    pub login: Option<Login>,
    pub main: MainModel,
    ops: BTreeMap<u64, KeyOp>,
    timers: BTreeMap<u64, Timer>,
    /// The profile each start of a sign-in was asked for, until the server answers it (a start
    /// cancelled before its answer is closed there under that profile).
    starts: BTreeMap<u64, Option<String>>,
    next: u64,
}

impl ModelsCenter {
    fn serial(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// An operation on `slug`'s credentials is in flight.
    pub fn working(&self, slug: &str) -> bool {
        self.ops.values().any(|op| match op {
            KeyOp::Save { slug: s } | KeyOp::Disconnect { slug: s } => s == slug,
        })
    }

    /// The sign-in (not yet failed or finished) of `provider` is in progress.
    pub fn signing_in(&self, provider: &str) -> bool {
        self.login.as_ref().is_some_and(|l| l.provider == provider && !matches!(l.stage, LoginStage::Failed(_)))
    }
}

/// The profile query of a REST path (`?profile=<name>` / `&profile=<name>`), empty for the
/// gateway's own.
fn scoped(state: &State, path: &str) -> String {
    match &state.profile {
        Some(profile) => format!("{path}{}profile={profile}", if path.contains('?') { '&' } else { '?' }),
        None => path.to_owned(),
    }
}

/// `path` for `profile`, whatever the window looks at now.
fn scoped_for(profile: Option<&str>, path: &str) -> String {
    match profile {
        Some(profile) => format!("{path}{}profile={profile}", if path.contains('?') { '&' } else { '?' }),
        None => path.to_owned(),
    }
}

/// Everything on this page belongs to the profile left: drop it. Pending operations and timers go
/// too, so a late answer finds nothing. A sign-in under way is cancelled on the server first (it is
/// bound to the profile it was started for, which is named for that).
pub(crate) fn reset_page(state: &mut State, out: &mut Vec<Command>) {
    if let Some(login) = state.models_page.login.take() {
        cancel_session(state, login.session_id.as_deref(), login.serial, login.profile.as_deref(), out);
    }
    let center = &mut state.models_page;
    center.catalog.reset();
    center.outcomes.clear();
    center.saved.clear();
    center.disconnect = None;
    center.main = MainModel::default();
    center.ops.clear();
    center.timers.clear();
    center.starts.clear();
}

/// Forget the REST slots of this page.
pub(crate) fn forget_slots(state: &mut State) {
    for prefix in [MAIN_SLOT, OAUTH_LIST, OAUTH_START, OAUTH_POLL, OAUTH_CANCEL] {
        rest::forget_prefix(state, prefix);
    }
}

/// The page was opened (or the gateway became ready while it is open): read what it shows.
pub(crate) fn load(state: &mut State, out: &mut Vec<Command>) {
    load_catalog(state, out);
    rest::ask(state, RestSlot::new(OAUTH_LIST), RestRequest::get(&scoped(state, "/api/providers/oauth")), out);
}

fn load_catalog(state: &mut State, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let catalog = &mut state.models_page.catalog;
    catalog.generation += 1;
    catalog.loading = true;
    let tag = Tag::ProviderCatalog { epoch, generation: catalog.generation };
    out.push(Command::Call { tag, method: "model.options", params: json!({"include_unconfigured": true}) });
}

pub(crate) fn catalog_answered(state: &mut State, generation: u64, result: Result<Value, Failure>) {
    state.models_page.catalog.apply(generation, result);
}

/// The account providers the gateway lists (empty until it answered, or when it does not serve
/// the route: the page then offers keys only).
pub fn accounts(state: &State) -> Vec<AccountProvider> {
    let Some(list) = state.rest.slot(&RestSlot::new(OAUTH_LIST)).and_then(|s| s.value.as_ref()) else {
        return Vec::new();
    };
    list.0
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let text = |key: &str| p.get(key).and_then(Value::as_str).map(str::to_owned);
            Some(AccountProvider {
                id: text("id")?,
                name: text("name").unwrap_or_default(),
                flow: text("flow").unwrap_or_default(),
                cli_command: text("cli_command").filter(|c| !c.is_empty()),
                logged_in: p.pointer("/status/logged_in").and_then(Value::as_bool).unwrap_or(false),
                disconnectable: p.get("disconnectable").and_then(Value::as_bool).unwrap_or(true),
            })
        })
        .collect()
}

/// Why the list of account providers is missing: the route is not served, or the read failed.
pub fn accounts_failure(state: &State) -> Option<&rest::RestFailure> {
    state.rest.slot(&RestSlot::new(OAUTH_LIST)).and_then(|s| s.failure.as_ref())
}

/// The providers as the page lists them: connected ones first, then by the catalog's own order.
pub fn rows(state: &State) -> Vec<ProviderRow> {
    let Some(options) = &state.models_page.catalog.options else { return Vec::new() };
    let accounts = accounts(state);
    let mut rows: Vec<ProviderRow> = options
        .providers
        .iter()
        .map(|p| {
            let account = accounts.iter().find(|a| a.id == p.slug);
            let connected = p.authenticated != Some(false) || account.is_some_and(|a| a.logged_in);
            // The gateway words a provider's way in only on the rows that are not signed in
            // (`_apply_picker_hints`): a row that is has none. A signed-in provider that no account
            // list claims takes a key (the gateway refuses, in words, one that does not).
            let auth = match (p.auth_type.as_deref(), account) {
                (Some("api_key"), _) => Auth::ApiKey,
                (_, Some(a)) if a.flow == "device_code" => Auth::Account,
                (_, Some(_)) => Auth::Elsewhere,
                (None, None) if p.key_env.is_some() || (connected && p.is_user_defined != Some(true)) => Auth::ApiKey,
                _ => Auth::Elsewhere,
            };
            ProviderRow {
                slug: p.slug.clone(),
                name: p.name.clone(),
                connected,
                auth,
                key_env: p.key_env.clone().filter(|k| !k.is_empty()),
                models: p.models.as_ref().map_or(0, Vec::len),
                current: p.is_current == Some(true),
                hint: p.warning.clone().filter(|w| !w.is_empty()),
                cli_command: account.and_then(|a| a.cli_command.clone()),
                can_disconnect: account.is_none_or(|a| a.disconnectable),
            }
        })
        .collect();
    // Stable: the catalog's order within each group.
    rows.sort_by_key(|r| !r.connected);
    rows
}

/// The model and provider the profile's new sessions start with, as the catalog says.
pub fn main_model(state: &State) -> Option<(String, String)> {
    let options = state.models_page.catalog.options.as_ref()?;
    let model = options.model.clone().filter(|m| !m.is_empty())?;
    Some((model, options.provider.clone().unwrap_or_default()))
}

// ---- credentials -----------------------------------------------------------------------------

/// Save `key` as `slug`'s API key.
pub(crate) fn save_key(state: &mut State, slug: String, key: &Sensitive<String>, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let center = &mut state.models_page;
    if center.working(&slug) {
        return;
    }
    let key = key.0.trim();
    if key.is_empty() {
        center.outcomes.insert(slug, Outcome::Failed(msg!("models.err.key_empty").into()));
        return;
    }
    center.outcomes.remove(&slug);
    let serial = center.serial();
    center.ops.insert(serial, KeyOp::Save { slug: slug.clone() });
    let tag = Tag::ProviderKey { epoch, serial };
    out.push(Command::Call { tag, method: "model.save_key", params: json!({"slug": slug, "api_key": key}) });
}

/// Ask whether to disconnect `slug`.
pub(crate) fn ask_disconnect(state: &mut State, slug: String) {
    let name = state
        .models_page
        .catalog
        .options
        .as_ref()
        .and_then(|o| o.providers.iter().find(|p| p.slug == slug))
        .map_or_else(|| slug.clone(), |p| p.name.clone());
    if !state.models_page.working(&slug) {
        state.models_page.disconnect = Some(DisconnectAsk { slug, name });
    }
}

pub(crate) fn cancel_disconnect(state: &mut State) {
    state.models_page.disconnect = None;
}

/// The user confirmed: remove every credential of `slug`.
pub(crate) fn disconnect(state: &mut State, slug: String, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let center = &mut state.models_page;
    // Only the question that is on screen is answered.
    if center.disconnect.as_ref().is_none_or(|ask| ask.slug != slug) || center.working(&slug) {
        return;
    }
    center.disconnect = None;
    center.outcomes.remove(&slug);
    let serial = center.serial();
    center.ops.insert(serial, KeyOp::Disconnect { slug: slug.clone() });
    let tag = Tag::ProviderKey { epoch, serial };
    out.push(Command::Call { tag, method: "model.disconnect", params: json!({"slug": slug}) });
}

pub(crate) fn dismiss_outcome(state: &mut State, slug: &str) {
    state.models_page.outcomes.remove(slug);
}

/// The answer to a key save or a disconnect.
pub(crate) fn key_answered(state: &mut State, serial: u64, result: Result<Value, Failure>, out: &mut Vec<Command>) {
    let center = &mut state.models_page;
    let Some(op) = center.ops.remove(&serial) else { return };
    match (op, result) {
        (KeyOp::Save { slug }, Ok(answer)) => {
            // The provider's refreshed row replaces the one the catalog had.
            if let (Some(row), Some(options)) = (answer.get("provider"), &mut center.catalog.options)
                && let Ok(mut fresh) = serde_json::from_value::<ModelOptionProvider>(row.clone())
                && let Some(old) = options.providers.iter_mut().find(|p| p.slug == slug)
            {
                // The refreshed row is a signed-in one, which carries no word on how it signs in:
                // the row it replaces had it, and the way in has not changed.
                fresh.auth_type = fresh.auth_type.or_else(|| old.auth_type.clone());
                fresh.key_env = fresh.key_env.or_else(|| old.key_env.clone());
                fresh.authenticated = Some(true);
                *old = fresh;
            }
            *center.saved.entry(slug.clone()).or_default() += 1;
            center.outcomes.insert(slug, Outcome::Saved);
        }
        (KeyOp::Disconnect { slug }, Ok(_)) => {
            if let Some(options) = &mut center.catalog.options
                && let Some(p) = options.providers.iter_mut().find(|p| p.slug == slug)
            {
                p.authenticated = Some(false);
            }
            center.outcomes.insert(slug, Outcome::Disconnected);
            // What is signed in changed: the account list and the catalog's rows are read again.
            load(state, out);
        }
        (KeyOp::Save { slug } | KeyOp::Disconnect { slug }, Err(e)) => {
            center.outcomes.insert(slug, Outcome::Failed(e.text()));
        }
    }
}

// ---- the main model --------------------------------------------------------------------------

/// Set the profile's main model; `confirmed`: the user said yes to the guarded model asked about.
pub(crate) fn set_main(state: &mut State, provider: String, model: String, confirmed: bool, out: &mut Vec<Command>) {
    if state.models_page.main.working.is_some() {
        return;
    }
    let main = &mut state.models_page.main;
    main.serial += 1;
    let serial = main.serial;
    main.working = Some((provider.clone(), model.clone()));
    main.confirm = None;
    main.error = None;
    main.applied = None;
    let mut body = json!({"scope": "main", "provider": provider, "model": model});
    if confirmed {
        body["confirm_expensive_model"] = json!(true);
    }
    let request = RestRequest::new(HttpMethod::Post, &scoped(state, "/api/model/set")).with_body(body);
    rest::ask(state, RestSlot::new(format!("{MAIN_SLOT}{serial}")), request, out);
}

pub(crate) fn confirm_main(state: &mut State, out: &mut Vec<Command>) {
    let Some(ask) = state.models_page.main.confirm.take() else { return };
    set_main(state, ask.provider, ask.model, true, out);
}

pub(crate) fn decline_main(state: &mut State) {
    state.models_page.main.confirm = None;
}

// ---- signing in ------------------------------------------------------------------------------

/// Start signing in to the account provider `id`.
pub(crate) fn start_login(state: &mut State, id: String, out: &mut Vec<Command>) {
    let center = &mut state.models_page;
    // One at a time: a sign-in that failed is replaced, one in progress is not.
    if center.login.as_ref().is_some_and(|l| !matches!(l.stage, LoginStage::Failed(_))) {
        return;
    }
    // A sign-in that failed locally (a poll that did not come back) may still be open there.
    if let Some(old) = state.models_page.login.take() {
        cancel_session(state, old.session_id.as_deref(), old.serial, old.profile.as_deref(), out);
    }
    let name = state
        .models_page
        .catalog
        .options
        .as_ref()
        .and_then(|o| o.providers.iter().find(|p| p.slug == id))
        .map_or_else(|| id.clone(), |p| p.name.clone());
    let serial = state.models_page.serial();
    let profile = state.profile.clone();
    state.models_page.starts.insert(serial, profile.clone());
    state.models_page.login =
        Some(Login { serial, provider: id.clone(), name, stage: LoginStage::Starting, session_id: None, profile });
    state.models_page.outcomes.remove(&id);
    let request = RestRequest::new(HttpMethod::Post, &scoped(state, &format!("/api/providers/oauth/{id}/start")))
        .with_body(json!({}));
    rest::ask(state, RestSlot::new(format!("{OAUTH_START}{serial}")), request, out);
}

/// Stop the sign-in: what the server opened for it is cancelled there.
pub(crate) fn cancel_login(state: &mut State, out: &mut Vec<Command>) {
    let Some(login) = state.models_page.login.take() else { return };
    // Its timers and its poll are over: their answers find no sign-in of that serial.
    state.models_page.timers.retain(|_, t| !matches!(t, Timer::Poll(s) | Timer::Expiry(s) if *s == login.serial));
    cancel_session(state, login.session_id.as_deref(), login.serial, login.profile.as_deref(), out);
}

fn cancel_session(
    state: &mut State,
    session_id: Option<&str>,
    serial: u64,
    profile: Option<&str>,
    out: &mut Vec<Command>,
) {
    let Some(session_id) = session_id else { return };
    let path = scoped_for(profile, &format!("/api/providers/oauth/sessions/{session_id}"));
    let request = RestRequest::new(HttpMethod::Delete, &path);
    rest::ask(state, RestSlot::new(format!("{OAUTH_CANCEL}{serial}")), request, out);
}

/// Where the page opens the provider's sign-in page: only the web.
fn web_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn timer(state: &mut State, timer: Timer, millis: u64, out: &mut Vec<Command>) {
    let epoch = state.epoch();
    let center = &mut state.models_page;
    let id = center.serial();
    center.timers.insert(id, timer);
    out.push(Command::After { epoch, id, millis });
}

fn poll(state: &mut State, serial: u64, out: &mut Vec<Command>) {
    let Some(login) = state.models_page.login.as_ref().filter(|l| l.serial == serial) else { return };
    let (Some(session_id), provider) = (login.session_id.clone(), login.provider.clone()) else { return };
    let path = scoped_for(
        login.profile.as_deref(),
        &format!("/api/providers/oauth/{provider}/poll/{session_id}?wait={POLL_HOLD_S}"),
    );
    let mut request = RestRequest::get(&path);
    request.timeout_ms = Some(POLL_TIMEOUT_MS);
    rest::ask(state, RestSlot::new(format!("{OAUTH_POLL}{serial}")), request, out);
}

/// A timer of the page ran out.
pub(crate) fn elapsed(state: &mut State, id: u64, out: &mut Vec<Command>) {
    match state.models_page.timers.remove(&id) {
        Some(Timer::Poll(serial)) => poll(state, serial, out),
        Some(Timer::Expiry(serial)) => {
            let Some(login) = state.models_page.login.as_mut().filter(|l| l.serial == serial) else { return };
            if matches!(login.stage, LoginStage::Failed(_)) {
                return;
            }
            login.stage = LoginStage::Failed(msg!("models.login.expired").into());
            let (session_id, profile) = (login.session_id.take(), login.profile.clone());
            state.models_page.timers.retain(|_, t| !matches!(t, Timer::Poll(s) if *s == serial));
            cancel_session(state, session_id.as_deref(), serial, profile.as_deref(), out);
        }
        None => {}
    }
}

/// Whether the system browser opened the sign-in page.
pub(crate) fn url_opened(state: &mut State, serial: u64, result: Result<(), Text>) {
    let Some(login) = state.models_page.login.as_mut().filter(|l| l.serial == serial) else { return };
    if let LoginStage::Waiting { open_error, .. } = &mut login.stage {
        *open_error = result.err();
    }
}

/// The user asks for the sign-in page again (it did not open, or was closed).
pub(crate) fn open_login_url(state: &State, out: &mut Vec<Command>) {
    if let Some(Login { serial, stage: LoginStage::Waiting { url, .. }, .. }) = &state.models_page.login {
        out.push(Command::OpenUrl { epoch: state.epoch(), serial: *serial, url: url.clone() });
    }
}

// ---- REST answers ----------------------------------------------------------------------------

/// A REST answer of this page was applied to its slot: act on it.
pub(crate) fn settled(state: &mut State, slot: &RestSlot, out: &mut Vec<Command>) {
    let name = slot.name().to_owned();
    if let Some(serial) = name.strip_prefix(MAIN_SLOT).and_then(|n| n.parse::<u64>().ok()) {
        main_settled(state, slot, serial, out);
    } else if let Some(serial) = name.strip_prefix(OAUTH_START).and_then(|n| n.parse::<u64>().ok()) {
        start_settled(state, slot, serial, out);
    } else if let Some(serial) = name.strip_prefix(OAUTH_POLL).and_then(|n| n.parse::<u64>().ok()) {
        poll_settled(state, slot, serial, out);
    } else if name.starts_with(OAUTH_CANCEL) {
        // Fire and forget: the answer says nothing the user is waiting for.
        rest::forget(state, slot);
    }
}

fn answer(state: &State, slot: &RestSlot) -> Result<Value, rest::RestFailure> {
    let entry = state.rest.slot(slot);
    match entry.and_then(|s| s.failure.clone()) {
        Some(failure) => Err(failure),
        None => Ok(entry.and_then(|s| s.value.as_ref()).map_or(Value::Null, |v| v.0.clone())),
    }
}

fn failure_text(failure: &rest::RestFailure) -> Text {
    if failure.is_unserved() {
        msg!("models.err.unserved").into()
    } else if failure.message.is_empty() {
        msg!("models.err.refused").into()
    } else {
        Text::raw(failure.message.clone())
    }
}

fn main_settled(state: &mut State, slot: &RestSlot, serial: u64, out: &mut Vec<Command>) {
    let result = answer(state, slot);
    rest::forget(state, slot);
    let main = &mut state.models_page.main;
    if main.serial != serial {
        return;
    }
    let Some((provider, model)) = main.working.take() else { return };
    match result {
        Err(failure) => main.error = Some(failure_text(&failure)),
        Ok(answer) if answer.get("confirm_required").and_then(Value::as_bool) == Some(true) => {
            let message = answer.get("confirm_message").and_then(Value::as_str).unwrap_or_default().to_owned();
            main.confirm = Some(MainConfirm { provider, model, message });
        }
        // Only a write the gateway says it made is one (a body that says nothing is not).
        Ok(answer) if answer.get("ok").and_then(Value::as_bool) != Some(true) => {
            main.error = Some(msg!("models.err.refused").into());
        }
        Ok(_) => {
            main.applied = Some((provider, model));
            load_catalog(state, out);
        }
    }
}

fn start_settled(state: &mut State, slot: &RestSlot, serial: u64, out: &mut Vec<Command>) {
    let result = answer(state, slot);
    rest::forget(state, slot);
    let epoch = state.epoch();
    let session_of = |answer: &Value| answer.get("session_id").and_then(Value::as_str).map(str::to_owned);
    // The sign-in was cancelled or replaced meanwhile: whatever the server opened for it is closed.
    let asked = state.models_page.starts.remove(&serial).flatten();
    let Some(profile) = state.models_page.login.as_ref().filter(|l| l.serial == serial).map(|l| l.profile.clone())
    else {
        // Its profile is the one the window looked at when it was asked (the start's path names it).
        if let Ok(answer) = &result {
            cancel_session(state, session_of(answer).as_deref(), serial, asked.as_deref(), out);
        }
        return;
    };
    let fail = |state: &mut State, why: Text| {
        if let Some(login) = &mut state.models_page.login {
            login.stage = LoginStage::Failed(why);
        }
    };
    let answer = match result {
        Ok(answer) => answer,
        Err(failure) => return fail(state, failure_text(&failure)),
    };
    let url = answer.get("verification_url").and_then(Value::as_str).unwrap_or_default().to_owned();
    let (Some(session_id), Some(code)) = (session_of(&answer), answer.get("user_code").and_then(Value::as_str)) else {
        return fail(state, msg!("models.login.bad_answer").into());
    };
    // The provider's page is opened in the system browser, so it must be a web page.
    if !web_url(&url) {
        cancel_session(state, Some(&session_id), serial, profile.as_deref(), out);
        return fail(state, msg!("models.login.bad_answer").into());
    }
    let expires_s = answer.get("expires_in").and_then(Value::as_u64).filter(|s| *s > 0).unwrap_or(DEFAULT_EXPIRY_S);
    if let Some(login) = &mut state.models_page.login {
        login.session_id = Some(session_id);
        login.stage = LoginStage::Waiting { user_code: Sensitive(code.to_owned()), url: url.clone(), open_error: None };
    }
    out.push(Command::OpenUrl { epoch, serial, url });
    timer(state, Timer::Expiry(serial), expires_s.saturating_mul(1_000), out);
    poll(state, serial, out);
}

fn poll_settled(state: &mut State, slot: &RestSlot, serial: u64, out: &mut Vec<Command>) {
    let result = answer(state, slot);
    // A poll of a sign-in that is no longer the one on screen (cancelled, replaced, expired) says
    // nothing.
    let Some(login) = state.models_page.login.as_ref().filter(|l| l.serial == serial) else {
        rest::forget(state, slot);
        return;
    };
    if !matches!(login.stage, LoginStage::Waiting { .. }) {
        rest::forget(state, slot);
        return;
    }
    let provider = login.provider.clone();
    rest::forget(state, slot);
    let fail = |state: &mut State, why: Text| {
        if let Some(login) = &mut state.models_page.login {
            login.stage = LoginStage::Failed(why);
        }
        state.models_page.timers.retain(|_, t| !matches!(t, Timer::Expiry(s) | Timer::Poll(s) if *s == serial));
    };
    match result {
        Err(failure) => fail(state, failure_text(&failure)),
        Ok(answer) => match answer.get("status").and_then(Value::as_str).unwrap_or("pending") {
            "pending" => timer(state, Timer::Poll(serial), POLL_GAP_MS, out),
            "approved" => {
                state.models_page.login = None;
                state.models_page.timers.clear();
                state.models_page.outcomes.insert(provider, Outcome::SignedIn);
                load(state, out);
            }
            other => {
                let said = answer.get("error_message").and_then(Value::as_str).filter(|m| !m.is_empty());
                let why: Text = match (said, other) {
                    (Some(said), _) => Text::raw(said),
                    (None, "expired") => msg!("models.login.expired").into(),
                    (None, "cancelled") => msg!("models.login.cancelled").into(),
                    (None, "denied") => msg!("models.login.denied").into(),
                    (None, _) => msg!("models.login.failed").into(),
                };
                fail(state, why);
            }
        },
    }
}

/// A row of the model picker (the chat's overlay, the Models page's main model, a profile's pin).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerRow {
    /// The provider at this index of the catalog.
    Provider(usize),
    /// `(provider index, model index)`.
    Model(usize, usize),
}

/// Whether the user can pick a provider's models (signed in, or no sign-in needed).
pub fn usable(provider: &ModelOptionProvider) -> bool {
    provider.authenticated != Some(false)
}

/// The picker's rows for what the user typed in its filter: each provider that has a model the
/// filter keeps, then those models. A model is kept when every word of the filter is in its id, its
/// provider's name or its provider's slug (case aside); an empty filter keeps everything, a
/// provider with no models included.
pub fn picker_rows(options: &ModelOptionsResult, filter: &str) -> Vec<PickerRow> {
    let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    let mut rows = Vec::new();
    // What can be picked leads (a catalog that lists every provider has dozens of unconfigured ones
    // ahead of the user's own); each group keeps the catalog's order.
    let mut order: Vec<usize> = (0..options.providers.len()).collect();
    order.sort_by_key(|p| !usable(&options.providers[*p]));
    for p in order {
        let provider = &options.providers[p];
        let models = provider.models.as_deref().unwrap_or_default();
        let owner = format!("{} {}", provider.name, provider.slug).to_lowercase();
        let kept: Vec<usize> = (0..models.len())
            .filter(|m| {
                let id = models[*m].to_lowercase();
                words.iter().all(|w| id.contains(w) || owner.contains(w))
            })
            .collect();
        if words.is_empty() || !kept.is_empty() {
            rows.push(PickerRow::Provider(p));
            rows.extend(kept.into_iter().map(|m| PickerRow::Model(p, m)));
        }
    }
    rows
}

/// The reasoning levels in order, the off state first (`none`: thinking off, which only some models
/// allow), as `REASONING_EFFORT_VALUES` has them.
pub const REASONING_LEVELS: [&str; 8] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

/// What a model lets the user set: the presets of the picker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Presets {
    /// It reasons: its effort can be set.
    pub reasoning: bool,
    /// Thinking can be turned off (a reasoning-mandatory route refuses that).
    pub can_disable_reasoning: bool,
    pub fast: bool,
    pub ultrafast: bool,
}

impl Presets {
    /// Nothing to set on this model.
    pub fn none(&self) -> bool {
        !self.reasoning && !self.fast && !self.ultrafast
    }
}

/// The presets the catalog says `model` of `provider` has (none when it says nothing: nothing is
/// offered that the gateway did not declare).
pub fn presets_of(options: &ModelOptionsResult, provider: &str, model: &str) -> Presets {
    options
        .providers
        .iter()
        .find(|p| p.slug == provider)
        .and_then(|p| p.capabilities.as_ref()?.get(model))
        .map(|c| Presets {
            reasoning: c.reasoning,
            can_disable_reasoning: c.can_disable_reasoning.unwrap_or(false),
            fast: c.fast,
            ultrafast: c.ultrafast.unwrap_or(false),
        })
        .unwrap_or_default()
}

/// The reasoning effort a session's info shows: `""` is "the profile's default".
pub fn effort_of(info: &serde_json::Map<String, Value>) -> String {
    info.get("reasoning_effort").and_then(Value::as_str).unwrap_or_default().trim().to_lowercase()
}

/// The speed a session's info shows: `normal`, `fast` or `ultrafast`.
pub fn tier_of(info: &serde_json::Map<String, Value>) -> &'static str {
    // `fast` is the gateway's own word for "a speed tier that applies to this model is on"; the
    // other tiers a profile may name (`cold`, `auto`) are not this picker's.
    match (info.get("fast").and_then(Value::as_bool), info.get("service_tier").and_then(Value::as_str)) {
        (Some(true), Some("ultrafast")) => "ultrafast",
        (Some(true), _) => "fast",
        _ => "normal",
    }
}

/// A reasoning level as a sentence of ours says it ("High", not the wire's `high`).
pub fn effort_text(level: &str) -> Text {
    match level {
        "none" => msg!("model.effort.none").into(),
        "minimal" => msg!("model.effort.minimal").into(),
        "low" => msg!("model.effort.low").into(),
        "medium" => msg!("model.effort.medium").into(),
        "high" => msg!("model.effort.high").into(),
        "xhigh" => msg!("model.effort.xhigh").into(),
        "max" => msg!("model.effort.max").into(),
        "ultra" => msg!("model.effort.ultra").into(),
        other => Text::raw(other),
    }
}

/// A speed tier as a sentence of ours says it.
pub fn tier_text(tier: &str) -> Text {
    match tier {
        "normal" => msg!("model.preset.normal").into(),
        "fast" | "priority" => msg!("model.preset.fast").into(),
        "ultrafast" => msg!("model.preset.ultrafast").into(),
        other => Text::raw(other),
    }
}

/// A message of this page for the view, by what a provider's last operation came to.
pub fn outcome_message(outcome: &Outcome, name: &str) -> Msg {
    match outcome {
        Outcome::Saved => msg!("models.outcome.saved", provider = name),
        Outcome::Disconnected => msg!("models.outcome.disconnected", provider = name),
        Outcome::SignedIn => msg!("models.outcome.signed_in", provider = name),
        Outcome::Failed(_) => msg!("models.outcome.failed", provider = name),
    }
}

#[cfg(test)]
mod tests;
