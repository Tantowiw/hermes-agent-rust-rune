//! The shared stores on disk: what another writer (Electron, the Python server) must find after
//! this client writes, and what this client must survive.

use hermes_native::store::{REGISTRY_NAME, Stores};
use hermes_store::StoreError;
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicU32, Ordering};

mod common;

/// A fresh directory, removed when the returned guard drops.
fn temp_root() -> common::TempDir {
    static N: AtomicU32 = AtomicU32::new(0);
    common::TempDir::new(&format!("hermes-store-test-{}", N.fetch_add(1, Ordering::SeqCst)))
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("object")
}

fn on_disk(stores: &Stores, name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(stores.root().join(name)).expect("file")).expect("json")
}

#[test]
fn a_profile_home_names_the_root_and_the_first_save_lands_owner_only() {
    let tmp = temp_root();
    let root = tmp.path().to_path_buf();
    std::fs::create_dir_all(root.join("profiles").join("coder")).expect("profile");
    let stores = Stores::for_hermes_home(&root.join("profiles").join("coder"));
    assert_eq!(stores.root(), std::fs::canonicalize(&root).expect("root"));
    assert_eq!(
        stores.read_registry().expect("read")["connections"],
        json!([{"id": "local", "kind": "local", "label": "This device"}])
    );

    let saved = stores
        .save_connection(&obj(
            json!({"kind": "remote", "label": "Homelab", "url": "10.0.0.5:9119/", "token": " tok-1234567890 "}),
        ))
        .expect("saved");
    let (public, reg) = (saved.entry, saved.registry);
    assert_eq!(public["tokenPreview"], "...567890");
    assert!(public.get("token").is_none());
    let doc = on_disk(&stores, REGISTRY_NAME);
    assert_eq!((doc["revision"].as_i64(), reg["revision"].as_i64()), (Some(1), Some(1)));
    assert_eq!(doc["connections"][1]["token"], json!({"encoding": "plain", "value": "tok-1234567890"}));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(stores.registry_path()).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let leftovers: Vec<_> = std::fs::read_dir(stores.root())
        .expect("dir")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp") || n.ends_with(".lock"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn a_write_keeps_what_another_writer_owns() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    let electron = json!({"version": 2, "revision": 9, "importedFrom": ["/Users/x/Library/Application Support/Hermes"],
        "importNotices": [{"kind": "undecrypted", "id": "c"}], "primary": "local", "launchMode": "primary", "lastUsed": "local",
        "connections": [{"id": "local", "kind": "local", "label": "This device"},
            {"id": "c", "kind": "remote", "label": "C", "url": "http://c:1", "authMode": "token",
             "token": {"encoding": "safeStorage", "value": "djEwAAAA"}}]});
    std::fs::write(stores.registry_path(), serde_json::to_vec_pretty(&electron).expect("json")).expect("seed");

    stores.set_primary("c").expect("primary");
    let doc = on_disk(&stores, REGISTRY_NAME);
    assert_eq!(doc["revision"], 10);
    assert_eq!(doc["primary"], "c");
    assert_eq!(doc["importedFrom"], electron["importedFrom"]);
    assert_eq!(doc["importNotices"], electron["importNotices"]);
    assert_eq!(
        doc["connections"][1]["token"], electron["connections"][1]["token"],
        "the safeStorage envelope is untouched"
    );
    assert_eq!(stores.dial_snapshot("c").expect("dial").token.0, None, "only Electron's keychain opens it");

    // Changing nothing writes nothing.
    stores.set_primary("c").expect("again");
    assert_eq!(on_disk(&stores, REGISTRY_NAME)["revision"], 10);
}

#[test]
fn a_corrupt_store_is_kept_aside_before_it_is_replaced() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    std::fs::write(stores.registry_path(), b"{\"connections\": [trunc").expect("seed");
    assert_eq!(stores.read_registry().expect("reads as empty")["revision"], 0);
    stores.set_launch_mode("last-used").expect("write");
    let aside: Vec<_> = std::fs::read_dir(stores.root())
        .expect("dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("gateway-connections.json.corrupt-"))
        .collect();
    assert_eq!(aside.len(), 1);
    assert_eq!(std::fs::read(aside[0].path()).expect("aside"), b"{\"connections\": [trunc");
    assert_eq!(on_disk(&stores, REGISTRY_NAME)["launchMode"], "last-used");
}

#[test]
fn a_held_lock_refuses_the_write_instead_of_racing_it() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    let lock = stores.root().join("ui-preferences.json.lock");
    std::fs::create_dir(&lock).expect("lock");
    std::fs::write(lock.join("owner"), "someone-else").expect("owner");
    let started = std::time::Instant::now();
    let err = stores.write_prefs(&[("hermes.desktop.theme".into(), Some("dark".into()))], false).expect_err("busy");
    assert!(matches!(err, StoreError::Busy(_)), "{err:?}");
    assert!(started.elapsed() >= std::time::Duration::from_secs(3));
    assert!(lock.join("owner").exists(), "another writer's lock is never removed");
    assert!(!stores.prefs_path().exists());
}

#[cfg(unix)]
#[test]
fn a_lock_left_by_a_dead_writer_is_broken() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    let lock = stores.root().join("ui-preferences.json.lock");
    std::fs::create_dir(&lock).expect("lock");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    std::fs::File::open(&lock).expect("dir").set_modified(old).expect("age it");
    let snap = stores.write_prefs(&[("hermes.desktop.theme".into(), Some("dark".into()))], false).expect("written");
    assert_eq!(snap.values["hermes.desktop.theme"], "dark");
    assert!(!lock.exists());
}

#[test]
fn concurrent_writers_keep_each_others_saves() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let stores = stores.clone();
            std::thread::spawn(move || {
                stores
                    .save_connection(&obj(json!({"kind": "remote", "label": format!("Box {i}"),
                        "url": format!("http://10.0.0.{i}:1"), "token": "t"})))
                    .expect("saved");
            })
        })
        .collect();
    for t in threads {
        t.join().expect("thread");
    }
    let reg = stores.read_registry().expect("read");
    assert_eq!(reg["connections"].as_array().map(Vec::len), Some(9));
    assert_eq!(reg["revision"], 8);
}

#[test]
fn a_re_pointed_connection_loses_its_sign_in() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    stores
        .save_connection(&obj(
            json!({"kind": "remote", "label": "GW", "url": "https://gw.example", "authMode": "oauth"}),
        ))
        .expect("save");
    stores.sign_in("gw", &json!({"accessToken": "a", "refreshToken": "r"}), "https://gw.example/").expect("sign in");
    let dial = stores.dial_snapshot("gw").expect("dial");
    assert_eq!(dial.url.as_deref(), Some("https://gw.example"));
    assert_eq!(dial.tokens.0.as_ref().map(|t| t["accessToken"].clone()), Some(json!("a")));

    stores
        .save_connection(&obj(json!({"id": "gw", "kind": "remote", "label": "GW", "url": "https://other.example"})))
        .expect("re-point");
    assert_eq!(stores.dial_snapshot("gw").expect("dial").tokens.0, None);
    assert!(on_disk(&stores, "gateway-connection-tokens.json")["tokens"].get("gw").is_none(), "the set is dropped");
    let err = stores.sign_in("gw", &json!({"accessToken": "late"}), "https://gw.example").expect_err("refused");
    assert!(matches!(err, StoreError::Invalid(m) if m.contains("changed address")));
}

#[test]
fn preferences_merge_per_key_and_seeds_never_overwrite() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    let first = stores.write_prefs(&[("hermes.desktop.theme".into(), Some("dark".into()))], false).expect("write");
    assert_eq!(first.generation.len(), 16);
    let seeded = stores
        .write_prefs(
            &[
                ("hermes.desktop.theme".into(), Some("light".into())),
                ("hermes-onboarding-done".into(), Some("1".into())),
            ],
            true,
        )
        .expect("seed");
    assert_eq!(seeded.values["hermes.desktop.theme"], "dark");
    assert_eq!(seeded.generation, first.generation);
    let deleted = stores.write_prefs(&[("hermes.desktop.theme".into(), None)], false).expect("delete");
    assert!(!deleted.values.contains_key("hermes.desktop.theme"));
    assert_eq!(deleted.revision, 3);
    assert!(matches!(stores.write_prefs(&[("evil".into(), Some("x".into()))], false), Err(StoreError::Invalid(_))));
}

#[test]
fn a_label_electron_cut_inside_an_emoji_does_not_make_the_store_corrupt() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    // Electron's uniqueLabel cuts by UTF-16 unit and can leave half a surrogate pair.
    let electron = br#"{"version": 2, "revision": 12, "importedFrom": ["/x"], "primary": "local", "launchMode": "primary",
      "lastUsed": "local", "connections": [{"id": "local", "kind": "local", "label": "This device"},
      {"id": "a", "kind": "remote", "label": "Living room \ud83c", "url": "http://a:1", "authMode": "token", "token": "t"},
      {"id": "b", "kind": "remote", "label": "B", "url": "http://b:1", "authMode": "token", "token": "t"}]}"#;
    std::fs::write(stores.registry_path(), electron).expect("seed");
    assert_eq!(stores.read_registry().expect("read")["connections"].as_array().map(Vec::len), Some(3));
    stores.set_launch_mode("last-used").expect("write");
    let doc = on_disk(&stores, REGISTRY_NAME);
    assert_eq!(doc["revision"], 13, "updated in place, not started over");
    assert_eq!(doc["connections"].as_array().map(Vec::len), Some(3));
    assert_eq!(doc["importedFrom"], json!(["/x"]));
    assert_eq!(doc["connections"][1]["label"], "Living room \u{fffd}");
    let aside = std::fs::read_dir(stores.root()).expect("dir").filter_map(Result::ok);
    assert!(!aside.into_iter().any(|e| e.file_name().to_string_lossy().contains(".corrupt-")));
}

#[test]
fn a_non_ascii_ssh_host_reads_and_saves() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    std::fs::write(
        stores.registry_path(),
        serde_json::to_vec(&json!({"connections": [{"id": "z", "kind": "ssh", "label": "Z", "host": "zoë.local"}]}))
            .expect("json"),
    )
    .expect("seed");
    assert_eq!(registry_host(&stores, "z"), "zoë.local");
    stores.save_connection(&obj(json!({"kind": "ssh", "label": "N", "host": "naïve@box"}))).expect("save");
    assert_eq!(registry_host(&stores, "n"), "box");
}

fn registry_host(stores: &Stores, id: &str) -> String {
    let reg = stores.read_registry().expect("read");
    hermes_store::registry::find(&reg, id).expect("entry")["host"].as_str().expect("host").to_owned()
}

#[test]
fn an_unreadable_store_refuses_the_write() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    std::fs::create_dir(stores.registry_path()).expect("a directory where the file should be");
    assert!(matches!(stores.read_registry(), Err(StoreError::Busy(_))));
    assert!(matches!(stores.set_launch_mode("last-used"), Err(StoreError::Busy(_))));
    assert!(stores.registry_path().is_dir(), "nothing replaced it");
}

#[test]
fn a_store_a_newer_hermes_wrote_is_read_but_not_rewritten() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    let newer = json!({"version": 3, "revision": 2, "primary": "local", "connections": [{"id": "local", "kind": "local",
        "label": "Here", "newField": true}], "newTopLevel": 1});
    std::fs::write(stores.registry_path(), serde_json::to_vec(&newer).expect("json")).expect("seed");
    assert_eq!(stores.read_registry().expect("read")["connections"][0]["label"], "Here");
    assert!(matches!(stores.set_launch_mode("last-used"), Err(StoreError::Invalid(m)) if m.contains("newer Hermes")));
    assert_eq!(on_disk(&stores, REGISTRY_NAME), newer);
}

#[test]
fn a_profile_path_with_dot_dot_names_the_same_root_as_python() {
    let tmp = temp_root();
    let root = tmp.path().to_path_buf();
    std::fs::create_dir_all(root.join("profiles").join("x")).expect("x");
    std::fs::create_dir_all(root.join("profiles").join("y")).expect("y");
    let via_dots = Stores::for_hermes_home(&root.join("profiles").join("x").join("..").join("y"));
    assert_eq!(via_dots.root(), std::fs::canonicalize(&root).expect("root"));
}

#[test]
fn sign_out_forgets_the_set_and_a_busy_cleanup_is_caught_up_later() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    for (label, url) in [("A", "https://a.example"), ("B", "https://b.example")] {
        stores
            .save_connection(&obj(json!({"kind": "remote", "label": label, "url": url, "authMode": "oauth"})))
            .expect("save");
        stores.sign_in(&label.to_lowercase(), &json!({"accessToken": label}), url).expect("sign in");
    }
    stores.sign_out("a").expect("sign out");
    assert_eq!(stores.dial_snapshot("a").expect("dial").tokens.0, None);

    // The tokens store is busy while B is removed: the removal still lands.
    let lock = stores.root().join("gateway-connection-tokens.json.lock");
    std::fs::create_dir(&lock).expect("lock");
    std::fs::write(lock.join("owner"), "someone-else").expect("owner");
    stores.remove_connection("b").expect("removed although the token cleanup could not run");
    assert!(on_disk(&stores, "gateway-connection-tokens.json")["tokens"].get("b").is_some());
    std::fs::remove_dir_all(&lock).expect("unlock");
    // The next registry write catches the cleanup up.
    stores.set_launch_mode("last-used").expect("write");
    assert!(on_disk(&stores, "gateway-connection-tokens.json")["tokens"].get("b").is_none());
}

#[test]
fn secrets_never_reach_debug_output() {
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    stores
        .save_connection(&obj(json!({"kind": "remote", "label": "S", "url": "http://s:1", "token": "t0p-secret-token",
            "headers": {"CF-Access-Client-Secret": "hdr-secret"}})))
        .expect("save");
    let text = format!("{:?}", stores.dial_snapshot("s").expect("dial"));
    assert!(!text.contains("t0p-secret") && !text.contains("hdr-secret"), "{text}");
}

#[test]
fn a_rotation_or_a_drop_lands_only_while_the_store_still_holds_the_set_it_replaces() {
    use hermes_native::store::Conditional as SignInWrite;
    let tmp = temp_root();
    let stores = Stores::at(tmp.path());
    let url = "https://gw.example";
    stores
        .save_connection(&obj(json!({"kind": "remote", "label": "GW", "url": url, "authMode": "oauth"})))
        .expect("save");
    stores.sign_in("gw", &json!({"accessToken": "at-1", "refreshToken": "rt-1"}), url).expect("sign in");

    // Our refresh of at-1 lands.
    let rotated = json!({"accessToken": "at-2", "refreshToken": "rt-2"});
    assert_eq!(stores.rotate_sign_in("gw", &rotated, url, "at-1").expect("rotate"), SignInWrite::Landed);
    // A late rotation of at-1 (another writer already replaced it) does not land: the store's wins.
    let late = json!({"accessToken": "at-x", "refreshToken": "rt-x"});
    match stores.rotate_sign_in("gw", &late, url, "at-1").expect("rotate") {
        SignInWrite::Superseded(current) => {
            assert!(!format!("{current:?}").contains("at-2"), "the set prints redacted");
            assert_eq!(current.0.expect("a sign-in")["accessToken"], "at-2");
        }
        SignInWrite::Landed => panic!("a stale rotation landed"),
    }
    // A dead refresh token of at-1 does not drop at-2.
    assert!(matches!(stores.drop_sign_in("gw", "at-1").expect("drop"), SignInWrite::Superseded(_)));
    assert_eq!(stores.dial_snapshot("gw").expect("dial").tokens.0.expect("kept")["accessToken"], "at-2");
    // Its own does.
    assert_eq!(stores.drop_sign_in("gw", "at-2").expect("drop"), SignInWrite::Landed);
    assert_eq!(stores.dial_snapshot("gw").expect("dial").tokens.0, None);
    // A rotation for a sign-in that is gone does not bring it back.
    assert_eq!(
        stores.rotate_sign_in("gw", &rotated, url, "at-2").expect("rotate"),
        SignInWrite::Superseded(hermes_platform::Sensitive(None))
    );
}

#[test]
fn a_sign_in_store_a_newer_hermes_wrote_is_reported_read_only() {
    let dir = common::TempDir::new("hermes-store-read-only");
    let stores = Stores::at(dir.path());
    assert_eq!(stores.tokens_read_only(), None, "no store yet: writable");
    std::fs::write(stores.tokens_path(), r#"{"version": 1, "tokens": {}}"#).expect("tokens");
    assert_eq!(stores.tokens_read_only(), None);
    std::fs::write(stores.tokens_path(), r#"{"version": 99, "tokens": {}}"#).expect("tokens");
    let why = stores.tokens_read_only().expect("read only");
    assert!(why.contains("newer Hermes"), "{why}");
}
