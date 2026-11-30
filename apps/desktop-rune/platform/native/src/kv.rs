//! The app's durable key-value store ([`Effect::KvPut`](hermes_platform::Effect::KvPut),
//! `KvDelete`, `KvList`) on disk: `<root>/<store>/<hex of key>.entry`, one file per key, so
//! writing one entry never rewrites another's.
//!
//! - A put lands whole or not at all: a temporary file created `0600` (owner only: entries hold
//!   message text), written, `fsync`ed, renamed over the entry, then the directory `fsync`ed, and
//!   only then reported done. So an entry reported durable survives the process being killed
//!   right after (a power loss is beyond what any of this promises, as in Electron).
//! - Directories are created `0700`.
//! - Listing skips temporary files, and removes those a crash left behind long ago (a younger one
//!   may be another process's write in progress). An entry that vanishes while being listed is
//!   skipped.
//!
//! Operations run on a blocking worker one at a time, in the order they were asked for.

use hermes_platform::{Effect, Input, KvEntries, Sensitive};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const SUFFIX: &str = ".entry";
/// The longest key (the `KvPut` contract's limit): its hex form stays well within a file name
/// and Windows' path limits.
const KEY_MAX: usize = 64;
/// A temporary file older than this was left by a writer that died (a live put takes
/// milliseconds); younger ones may belong to another process writing right now.
const STALE_TEMP: std::time::Duration = std::time::Duration::from_secs(3600);

/// Where an app named `app` keeps its own data: `~/Library/Application Support/<app>` on macOS,
/// `$XDG_DATA_HOME/<app>` (or `~/.local/share/<app>`) elsewhere on Unix, `%APPDATA%\<app>` on
/// Windows.
pub fn app_data_dir(app: &str) -> Option<PathBuf> {
    let home = std::env::home_dir();
    let base = if cfg!(target_os = "macos") {
        home.map(|h| h.join("Library/Application Support"))
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home.map(|h| h.join(".local/share")))
    };
    base.map(|b| b.join(app))
}

fn valid_store(store: &str) -> bool {
    !store.is_empty()
        && store.len() <= 64
        && store.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !store.starts_with('.')
}

fn hex(key: &str) -> String {
    key.bytes().map(|b| format!("{b:02x}")).collect()
}

fn unhex(name: &str) -> Option<String> {
    if !name.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Option<Vec<u8>> =
        (0..name.len()).step_by(2).map(|i| u8::from_str_radix(name.get(i..i + 2)?, 16).ok()).collect();
    String::from_utf8(bytes?).ok()
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Make a rename or removal in `dir` durable (a no-op where directories cannot be opened).
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn store_dir(root: &Path, store: &str) -> Result<PathBuf, String> {
    if !valid_store(store) {
        return Err(format!("invalid store name {store:?}"));
    }
    Ok(root.join(store))
}

fn entry_path(root: &Path, store: &str, key: &str) -> Result<PathBuf, String> {
    if key.is_empty() || key.len() > KEY_MAX {
        return Err(format!("a key must be 1 to {KEY_MAX} bytes"));
    }
    Ok(store_dir(root, store)?.join(format!("{}{SUFFIX}", hex(key))))
}

fn put(root: &Path, store: &str, key: &str, value: &[u8]) -> Result<(), String> {
    let path = entry_path(root, store, key)?;
    let dir = path.parent().ok_or("no directory")?.to_path_buf();
    private_dir(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let temp = dir.join(format!(".{}.{nanos}.tmp", std::process::id()));
    let written = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temp)?;
        file.write_all(value)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &path)
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&temp);
        return Err(format!("cannot write the entry: {e}"));
    }
    sync_dir(&dir);
    Ok(())
}

fn delete(root: &Path, store: &str, key: &str) -> Result<(), String> {
    let path = entry_path(root, store, key)?;
    match fs::remove_file(&path) {
        Ok(()) => {
            if let Some(dir) = path.parent() {
                sync_dir(dir);
            }
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot remove the entry: {e}")),
    }
}

fn list(root: &Path, store: &str) -> Result<KvEntries, String> {
    let dir = store_dir(root, store)?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", dir.display())),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') && name.ends_with(".tmp") {
            // Never an entry; one a crash left long ago is removed.
            let stale = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            if stale.is_some_and(|age| age > STALE_TEMP) {
                let _ = fs::remove_file(entry.path());
            }
            continue;
        }
        let Some(key) = name.strip_suffix(SUFFIX).and_then(unhex) else { continue };
        match fs::read(entry.path()) {
            Ok(bytes) => out.push((key, Sensitive(bytes))),
            // Removed between the listing and the read: it is no longer an entry.
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot read an entry: {e}")),
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Run one KV effect against `root` (blocking). Any other effect gives `None`.
pub(crate) fn run(root: &Path, effect: Effect) -> Option<Input> {
    Some(match effect {
        Effect::KvPut { op, store, key, value } => Input::KvDone { op, result: put(root, &store, &key, &value.0) },
        Effect::KvDelete { op, store, key } => Input::KvDone { op, result: delete(root, &store, &key) },
        Effect::KvList { op, store } => Input::KvListed { op, result: list(root, &store) },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hermes-kv-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn entries_round_trip_privately_and_one_key_never_touches_another() {
        let root = temp("roundtrip");
        put(&root, "journal", "a/b?c", b"one").expect("put");
        put(&root, "journal", "k2", b"two").expect("put");
        put(&root, "journal", "k2", b"three").expect("replace");
        let listed: Vec<(String, Vec<u8>)> =
            list(&root, "journal").expect("list").into_iter().map(|(k, v)| (k, v.0)).collect();
        assert_eq!(listed, [("a/b?c".to_owned(), b"one".to_vec()), ("k2".to_owned(), b"three".to_vec())]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = entry_path(&root, "journal", "k2").expect("path");
            assert_eq!(fs::metadata(&file).expect("meta").permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(root.join("journal")).expect("meta").permissions().mode() & 0o777, 0o700);
        }
        delete(&root, "journal", "k2").expect("delete");
        delete(&root, "journal", "k2").expect("an absent key is fine");
        assert_eq!(list(&root, "journal").expect("list").len(), 1);
        assert!(list(&root, "never-written").expect("list").is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_torn_put_is_never_listed_and_bad_names_are_refused() {
        let root = temp("torn");
        put(&root, "journal", "k", b"v").expect("put");
        fs::write(root.join("journal").join(".1.2.tmp"), b"half").expect("torn temp");
        assert_eq!(list(&root, "journal").expect("list").len(), 1, "a temporary file is never an entry");
        assert!(root.join("journal").join(".1.2.tmp").exists(), "a young one may be a live write: kept");
        assert!(put(&root, "../escape", "k", b"v").is_err());
        assert!(put(&root, "journal", "", b"v").is_err());
        assert!(put(&root, "journal", &"x".repeat(KEY_MAX + 1), b"v").is_err());
        assert_eq!(unhex(&hex("ünïcode")).as_deref(), Some("ünïcode"));
        let _ = fs::remove_dir_all(&root);
    }
}
