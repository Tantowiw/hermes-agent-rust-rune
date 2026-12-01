//! The machine's shared stores on disk, under the lock contract every writer follows
//! (`hermes_cli/ui_preferences.py`, `electron/gateway-connections-store.ts`):
//!
//! - the `<store>.lock` directory is the lock (`mkdir` is atomic everywhere); its `owner` file
//!   names the holder; a writer waits up to 3 s, and breaks a lock older than 10 s (its holder
//!   died: writes hold it for milliseconds);
//! - ownership is checked again right before the replace: a writer whose lock was broken and
//!   taken over must not land, or it would drop the other writer's save;
//! - a file is replaced whole: temp file (0600 from creation) + fsync + rename;
//! - an unparseable file is copied aside as `<file>.corrupt-<ms>` before the replace;
//! - only a missing file reads as "no store"; any other read failure refuses the write.
//!
//! The document rules are `hermes-store`'s. Calls block for at most the lock wait: run them off
//! the UI thread.

use hermes_platform::Sensitive;
use hermes_store::doc::{Read, next_registry_doc, to_bytes};
use hermes_store::prefs::{self, Snapshot};
use hermes_store::registry::REGISTRY_VERSION;
use hermes_store::tokens::{TOKENS_VERSION, TokenDoc};
use hermes_store::{StoreError, connection, registry, tokens};
use serde_json::{Map, Value};
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const REGISTRY_NAME: &str = "gateway-connections.json";
pub const TOKENS_NAME: &str = "gateway-connection-tokens.json";
pub const PREFS_NAME: &str = "ui-preferences.json";

const LOCK_WAIT: Duration = Duration::from_secs(3);
const LOCK_STALE: Duration = Duration::from_secs(10);
const LOCK_POLL: Duration = Duration::from_millis(20);

const REGISTRY: &str = "gateway connections";
const TOKENS: &str = "gateway connection tokens";
const PREFS: &str = "preferences";

/// Everything dialing one saved connection needs, from one registry read. The secrets print as
/// `<redacted>`.
#[derive(Clone, Debug, PartialEq)]
pub struct DialSnapshot {
    /// The entry without its secrets (`tokenSet`, `headerNames`, ... instead).
    pub entry: Value,
    /// The normalized address (`None` for local and SSH entries). Dial this and nothing else.
    pub url: Option<String>,
    pub token: Sensitive<Option<String>>,
    pub headers: Sensitive<Map<String, Value>>,
    /// The OAuth set, only for an oauth-mode entry and only when `url` issued it.
    pub tokens: Sensitive<Option<Value>>,
}

/// One saved connection, as [`Stores::save_connection`] stored it. No `Debug`: the registry holds
/// the secrets.
#[derive(Clone, PartialEq)]
pub struct SavedConnection {
    /// The entry without its secrets.
    pub entry: Value,
    /// The registry after the write (secrets included).
    pub registry: Value,
    /// It was an edit that changes how the entry is dialed ([`connection::dial_fields_changed`]).
    pub dial_changed: bool,
}

/// The three stores beside one root Hermes home.
#[derive(Clone, Debug)]
pub struct Stores {
    root: PathBuf,
}

/// `path` made absolute with `.` and `..` folded away by name, as `os.path.abspath` and Node's
/// `path.resolve` do (symlinks are resolved later, on the root).
fn absolute_lexical(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

impl Stores {
    /// Stores in `root` itself.
    pub fn at(root: impl Into<PathBuf>) -> Stores {
        Stores { root: root.into() }
    }

    /// Stores for a Hermes home, by the rule every writer applies: a profile home
    /// (`<root>/profiles/<name>`, judged on the path as given) names its root, any other home is
    /// its own root, and the root is then resolved through symlinks. Every profile of a machine
    /// shares one set of stores.
    pub fn for_hermes_home(home: &Path) -> Stores {
        let home = absolute_lexical(home);
        let in_profiles = home.parent().and_then(Path::file_name).is_some_and(|n| n.eq_ignore_ascii_case("profiles"));
        let root = match home.parent().and_then(Path::parent) {
            Some(root) if in_profiles => root.to_path_buf(),
            _ => home,
        };
        Stores { root: fs::canonicalize(&root).unwrap_or(root) }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn registry_path(&self) -> PathBuf {
        self.root.join(REGISTRY_NAME)
    }

    pub fn tokens_path(&self) -> PathBuf {
        self.root.join(TOKENS_NAME)
    }

    pub fn prefs_path(&self) -> PathBuf {
        self.root.join(PREFS_NAME)
    }

    // ── saved connections ───────────────────────────────────────────────────

    /// The normalized registry (secrets included) plus its `revision`.
    pub fn read_registry(&self) -> Result<Value, StoreError> {
        let read = read_file(&self.registry_path(), REGISTRY)?;
        Ok(with_revision(registry::normalize(read.value().as_ref()), read.revision()))
    }

    /// Create or edit one connection (Electron `saveRegistryConnection`), judged against the
    /// registry under the lock.
    pub fn save_connection(&self, payload: &Map<String, Value>) -> Result<SavedConnection, StoreError> {
        let mut saved_id = Value::Null;
        let mut dial_changed = false;
        let reg = self.mutate(|current| {
            let (updated, entry) = connection::save(current, payload)?;
            saved_id = entry["id"].clone();
            dial_changed = registry::connections(current)
                .iter()
                .find(|c| c["id"] == saved_id)
                .is_some_and(|before| connection::dial_fields_changed(before, &entry));
            Ok(updated)
        })?;
        let stored = registry::connections(&reg).iter().find(|c| c["id"] == saved_id).cloned().unwrap_or_default();
        Ok(SavedConnection { entry: connection::public_connection(&stored), registry: reg, dial_changed })
    }

    /// The oauth-mode entries of `registry` holding a sign-in issued by the address they name now.
    pub fn signed_in(&self, registry: &Value) -> Result<Vec<String>, StoreError> {
        let doc = TokenDoc::from_read(&read_file(&self.tokens_path(), TOKENS)?);
        Ok(registry::connections(registry)
            .iter()
            .filter(|entry| entry["authMode"] == "oauth" && doc.tokens_of(entry).is_some())
            .filter_map(|entry| entry["id"].as_str().map(str::to_owned))
            .collect())
    }

    pub fn remove_connection(&self, id: &str) -> Result<Value, StoreError> {
        if registry::find(&self.read_registry()?, id).is_none() {
            return Err(StoreError::NoSuchConnection(id.to_owned()));
        }
        self.mutate(|reg| registry::remove(reg, id))
    }

    pub fn set_primary(&self, id: &str) -> Result<Value, StoreError> {
        self.mutate(|reg| registry::set_primary(reg, id))
    }

    pub fn set_last_used(&self, id: &str) -> Result<Value, StoreError> {
        self.mutate(|reg| registry::set_last_used(reg, id))
    }

    pub fn set_launch_mode(&self, mode: &str) -> Result<Value, StoreError> {
        self.mutate(|reg| registry::set_launch_mode(reg, mode))
    }

    /// Apply `change` to the fresh registry under the lock and land it; an unchanged registry
    /// writes nothing. A store a newer Hermes wrote is never rewritten.
    fn mutate(&self, change: impl FnOnce(&Value) -> Result<Value, StoreError>) -> Result<Value, StoreError> {
        let path = self.registry_path();
        let (updated, revision, gone) = with_lock(&path, REGISTRY, |still_ours| {
            let read = read_file(&path, REGISTRY)?;
            read.check_version(REGISTRY_VERSION, REGISTRY)?;
            let current = registry::normalize(read.value().as_ref());
            let updated = registry::normalize(Some(&change(&current)?));
            match next_registry_doc(&read, &current, &updated) {
                Some((revision, doc)) => {
                    replace(&path, &doc, read.is_corrupt(), still_ours, REGISTRY)?;
                    let gone = registry::signed_in_ids_gone(&current, &updated);
                    Ok((updated, revision, gone))
                }
                None => Ok((updated, read.revision(), Vec::new())),
            }
        })?;
        // The registry landed: its result stands. Dropping the sign-ins it orphaned happens after
        // the registry lock (one writer never holds both). If the tokens store is busy now, the
        // next write's `orphans` pass catches up, and `tokens_of`'s URL binding keeps every set off
        // a host that did not issue it meanwhile.
        let _ = self.drop_orphaned_tokens(&gone, &updated);
        Ok(with_revision(updated, revision))
    }

    /// Everything dialing `id` needs, from one registry read: credentials read by id in a second
    /// lookup could belong to an address the entry was re-pointed to meanwhile.
    pub fn dial_snapshot(&self, id: &str) -> Result<DialSnapshot, StoreError> {
        let reg = self.read_registry()?;
        let entry = registry::find(&reg, id).cloned().ok_or_else(|| StoreError::NoSuchConnection(id.to_owned()))?;
        let (token, headers) = connection::secrets(&entry);
        let tokens = if entry["authMode"] == "oauth" {
            TokenDoc::from_read(&read_file(&self.tokens_path(), TOKENS)?).tokens_of(&entry)
        } else {
            None
        };
        Ok(DialSnapshot {
            url: tokens::entry_url(&entry),
            token: Sensitive(token),
            headers: Sensitive(headers),
            tokens: Sensitive(tokens),
            entry: connection::public_connection(&entry),
        })
    }

    // ── OAuth sign-ins ──────────────────────────────────────────────────────

    /// Store `id`'s sign-in. `issued_by` is the URL the set came from (a completed sign-in or a
    /// refresh); it is refused if the entry names another address now.
    pub fn sign_in(&self, id: &str, set: &Value, issued_by: &str) -> Result<(), StoreError> {
        self.with_tokens(|reg, doc| {
            let entry = registry::find(reg, id).ok_or_else(|| StoreError::NoSuchConnection(id.to_owned()))?;
            let url = tokens::check_sign_in(entry, set, issued_by)?;
            doc.sign_in(id, &url, set);
            Ok(true)
        })
    }

    /// Store the set a refresh rotated from the sign-in whose access token was `replaces`, only
    /// while that is still the stored one: another writer (Electron, the Webapp) may have rotated
    /// or replaced it meanwhile, and then its set wins and is returned instead.
    pub fn rotate_sign_in(
        &self,
        id: &str,
        set: &Value,
        issued_by: &str,
        replaces: &str,
    ) -> Result<Conditional, StoreError> {
        let mut found = Conditional::Landed;
        self.with_tokens(|reg, doc| {
            let entry = registry::find(reg, id).ok_or_else(|| StoreError::NoSuchConnection(id.to_owned()))?;
            let current = doc.tokens_of(entry);
            if access_of(current.as_ref()) != Some(replaces) {
                found = Conditional::Superseded(Sensitive(current));
                return Ok(false);
            }
            let url = tokens::check_sign_in(entry, set, issued_by)?;
            doc.sign_in(id, &url, set);
            Ok(true)
        })?;
        Ok(found)
    }

    /// Forget the sign-in whose access token was `rejected` (the gateway refused its refresh
    /// token), only while it is still the stored one; otherwise return what is stored.
    pub fn drop_sign_in(&self, id: &str, rejected: &str) -> Result<Conditional, StoreError> {
        let mut found = Conditional::Landed;
        self.with_tokens(|reg, doc| {
            let entry = registry::find(reg, id).ok_or_else(|| StoreError::NoSuchConnection(id.to_owned()))?;
            let current = doc.tokens_of(entry);
            if access_of(current.as_ref()) != Some(rejected) {
                found = Conditional::Superseded(Sensitive(current));
                return Ok(false);
            }
            doc.sign_out(id, tokens::entry_url(entry).as_deref());
            Ok(true)
        })?;
        Ok(found)
    }

    /// Forget `id`'s sign-in.
    pub fn sign_out(&self, id: &str) -> Result<(), StoreError> {
        self.with_tokens(|reg, doc| {
            let entry = registry::find(reg, id).ok_or_else(|| StoreError::NoSuchConnection(id.to_owned()))?;
            doc.sign_out(id, tokens::entry_url(entry).as_deref());
            Ok(true)
        })
    }

    /// Forget the sign-ins of `gone` and of every entry removed or re-pointed since its set was
    /// stored.
    fn drop_orphaned_tokens(&self, gone: &[String], registry: &Value) -> Result<(), StoreError> {
        if !self.tokens_path().exists() {
            return Ok(());
        }
        self.with_tokens(|_, doc| {
            let mut ids = gone.to_vec();
            ids.extend(doc.orphans(registry));
            Ok(doc.drop_ids(&ids))
        })
    }

    /// Why the sign-in store cannot take a write (a newer Hermes wrote it), if it cannot. A read of
    /// its own, not under the lock: a store upgraded between this and a write is still caught by
    /// the write, which refuses a newer document.
    pub fn tokens_read_only(&self) -> Option<String> {
        match read_file(&self.tokens_path(), TOKENS) {
            Ok(read) => read.check_version(TOKENS_VERSION, TOKENS).err().map(|e| e.to_string()),
            Err(e) => Some(e.to_string()),
        }
    }

    /// Run `f` on the token document under the tokens lock, with the registry as it is now; land
    /// the document when `f` returns `true`.
    fn with_tokens(&self, f: impl FnOnce(&Value, &mut TokenDoc) -> Result<bool, StoreError>) -> Result<(), StoreError> {
        let path = self.tokens_path();
        with_lock(&path, TOKENS, |still_ours| {
            let reg = self.read_registry()?;
            let read = read_file(&path, TOKENS)?;
            read.check_version(TOKENS_VERSION, TOKENS)?;
            let mut doc = TokenDoc::from_read(&read);
            if !f(&reg, &mut doc)? {
                return Ok(());
            }
            replace(&path, &doc.into_value(), read.is_corrupt(), still_ours, TOKENS)
        })
    }

    // ── UI preferences ──────────────────────────────────────────────────────

    pub fn read_prefs(&self) -> Result<Snapshot, StoreError> {
        Ok(prefs::snapshot(&read_file(&self.prefs_path(), PREFS)?))
    }

    /// Merge `changes` per key (`None` deletes). `seed`: a first contact with this store
    /// generation, which only adds keys the store lacks.
    pub fn write_prefs(&self, changes: &[(String, Option<String>)], seed: bool) -> Result<Snapshot, StoreError> {
        prefs::validate(changes)?;
        let path = self.prefs_path();
        with_lock(&path, PREFS, |still_ours| {
            let read = read_file(&path, PREFS)?;
            read.check_version(prefs::PREFS_VERSION, PREFS)?;
            match prefs::plan_write(&read, changes, seed, &format!("{:016x}", random64()))? {
                None => Ok(prefs::snapshot(&read)),
                Some((doc, snapshot)) => {
                    replace(&path, &doc, read.is_corrupt(), still_ours, PREFS)?;
                    Ok(snapshot)
                }
            }
        })
    }
}

/// What a conditional sign-in write found.
#[derive(Clone, Debug, PartialEq)]
pub enum Conditional {
    /// The write landed.
    Landed,
    /// The store holds another sign-in for the entry (or none): nothing was written. Its set
    /// prints as `<redacted>`.
    Superseded(Sensitive<Option<Value>>),
}

fn access_of(set: Option<&Value>) -> Option<&str> {
    set.and_then(|s| s.get("accessToken")).and_then(Value::as_str)
}

fn with_revision(mut registry: Value, revision: i64) -> Value {
    registry["revision"] = Value::from(revision);
    registry
}

fn busy(what: &str, detail: impl std::fmt::Display) -> StoreError {
    StoreError::Busy(format!("{what} store {detail}"))
}

fn read_file(path: &Path, what: &str) -> Result<Read, StoreError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Read::parse(&bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Read::Missing),
        Err(e) => Err(busy(what, format_args!("is unreadable: {e}"))),
    }
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis())
}

/// 64 unpredictable-enough bits for lock tokens and store generations (uniqueness, not secrecy).
fn random64() -> u64 {
    let mut h = RandomState::new().build_hasher();
    h.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.write_u32(std::process::id());
    h.finish()
}

fn owner_file(lock: &Path) -> PathBuf {
    lock.join("owner")
}

fn owns(lock: &Path, token: &str) -> bool {
    fs::read_to_string(owner_file(lock)).is_ok_and(|t| t == token)
}

fn break_if_stale(lock: &Path) {
    let age = fs::metadata(lock).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if age.is_some_and(|age| age > LOCK_STALE) {
        let _ = fs::remove_dir_all(lock);
    }
}

/// A held `<store>.lock`, released on drop (a panic under the lock must not wedge every other
/// writer until the stale break), and only while it is still ours: one broken as stale and
/// re-taken belongs to another writer.
struct LockGuard {
    lock: PathBuf,
    token: String,
}

impl LockGuard {
    fn still_ours(&self) -> bool {
        owns(&self.lock, &self.token)
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if self.still_ours() {
            let _ = fs::remove_file(owner_file(&self.lock));
            let _ = fs::remove_dir(&self.lock);
        }
    }
}

fn acquire(path: &Path, what: &str) -> Result<LockGuard, StoreError> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| busy(what, format_args!("directory cannot be created: {e}")))?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    let lock = path.with_file_name(name);
    let deadline = std::time::Instant::now() + LOCK_WAIT;
    loop {
        match fs::create_dir(&lock) {
            Ok(()) => break,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                break_if_stale(&lock);
                if std::time::Instant::now() > deadline {
                    return Err(busy(what, "is busy"));
                }
                std::thread::sleep(LOCK_POLL);
            }
            Err(e) => return Err(busy(what, format_args!("cannot be locked: {e}"))),
        }
    }
    let guard = LockGuard { lock, token: format!("{}-{:016x}", std::process::id(), random64()) };
    if let Err(e) = fs::write(owner_file(&guard.lock), &guard.token) {
        // Not ours yet (no owner file): remove the directory we made.
        let _ = fs::remove_dir_all(&guard.lock);
        return Err(busy(what, format_args!("cannot be locked: {e}")));
    }
    Ok(guard)
}

/// Run `f` holding `<path>.lock`; `f` gets a check that the lock is still ours.
fn with_lock<T>(
    path: &Path,
    what: &str,
    f: impl FnOnce(&dyn Fn() -> bool) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    let guard = acquire(path, what)?;
    f(&|| guard.still_ours())
}

/// Land `doc` at `path`: corrupt file kept aside, temp file 0600, fsync, rename.
fn replace(
    path: &Path,
    doc: &Value,
    corrupt: bool,
    still_ours: &dyn Fn() -> bool,
    what: &str,
) -> Result<(), StoreError> {
    if !still_ours() {
        return Err(busy(what, "lock was taken over"));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if corrupt {
        let aside = path.with_file_name(format!("{name}.corrupt-{}", now_ms()));
        fs::copy(path, aside).map_err(|e| busy(what, format_args!("cannot keep the corrupt file aside: {e}")))?;
    }
    let temp = path.with_file_name(format!(".{name}.{}.{}.tmp", std::process::id(), now_ms()));
    let written = write_private(&temp, &to_bytes(doc)).and_then(|()| rename_over(&temp, path));
    if let Err(e) = written {
        let _ = fs::remove_file(&temp);
        return Err(busy(what, format_args!("cannot be written: {e}")));
    }
    Ok(())
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// `rename`, which replaces `to` on every OS. On Windows a reader that opened `to` without
/// delete sharing (Python's `open`) makes it fail for a moment: retry briefly, as Python's writer
/// does, before giving up.
fn rename_over(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = if cfg!(windows) { 10 } else { 1 };
    loop {
        match fs::rename(from, to) {
            Err(e) if e.kind() == ErrorKind::PermissionDenied && tries > 1 => {
                tries -= 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            other => return other,
        }
    }
}
