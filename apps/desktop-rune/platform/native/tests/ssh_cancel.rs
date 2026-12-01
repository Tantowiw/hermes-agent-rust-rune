//! `SshLink::ensure` dropped part way (a connection test's deadline drops it wherever it is),
//! against a fake `ssh` whose master is slow to come up or slow to exit. Unix only (the fake is a
//! script).
#![cfg(unix)]

mod common;

use common::TempDir;
use hermes_native::ssh::{SshLink, SshTarget};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The fake `ssh`: its state is the parent of the control socket's directory. A master is the
/// file `master`, started after `slow-master` seconds (when that file exists); `-O exit` removes
/// it after `slow-exit` seconds.
const FAKE_SSH: &str = r#"#!/bin/sh
prev=""; op=""; master=""; ctl=""; last=""
for a; do
  case "$prev" in
    -O) op="$a" ;;
    -o) case "$a" in ControlPath=*) ctl="${a#ControlPath=}" ;; esac ;;
  esac
  [ "$a" = "-M" ] && master=1
  prev="$a"; last="$a"
done
d="$(dirname "$(dirname "$ctl")")"
if [ -n "$master" ]; then [ -e "$d/slow-master" ] && sleep "$(cat "$d/slow-master")"; touch "$d/master"; exit 0; fi
case "$op" in
  check) [ -e "$d/master" ] && exit 0; echo "Control socket connect: No such file or directory" >&2; exit 255 ;;
  exit) [ -e "$d/slow-exit" ] && sleep "$(cat "$d/slow-exit")"; [ -e "$d/master" ] || exit 255; rm -f "$d/master"; exit 0 ;;
esac
[ -e "$d/master" ] || { echo "mux_client_request_session: no master" >&2; exit 255; }
exec sh -c "$last"
"#;

fn fake_ssh(dir: &Path) -> PathBuf {
    let path = dir.join("ssh");
    std::fs::write(&path, FAKE_SSH).expect("write");
    let mut perms = std::fs::metadata(&path).expect("meta").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&path, perms).expect("chmod");
    path
}

fn link(dir: &Path, ssh: &Path) -> SshLink {
    let target = SshTarget::new("fake-host.invalid", Some("ubuntu"), 22, None).expect("target");
    SshLink::new(target, &dir.join("ctl")).with_program(ssh)
}

#[tokio::test]
async fn an_ensure_dropped_while_the_master_connects_leaves_no_master_running() {
    let dir = TempDir::new("hermes-native-ssh-cancel-connect");
    let ssh = fake_ssh(dir.path());
    std::fs::write(dir.path().join("slow-master"), "2").expect("flag");
    {
        let link = link(dir.path(), &ssh);
        let cut = tokio::time::timeout(Duration::from_millis(700), link.ensure()).await;
        assert!(cut.is_err(), "the deadline came first");
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!dir.path().join("master").exists(), "a master nobody holds was left running");
}

#[tokio::test]
async fn an_ensure_dropped_while_it_waits_for_a_teardown_leaves_it_for_the_next_one() {
    let dir = TempDir::new("hermes-native-ssh-cancel-teardown");
    let ssh = fake_ssh(dir.path());
    let a = link(dir.path(), &ssh);
    assert!(a.ensure().await.expect("A"), "A started the master");
    std::fs::write(dir.path().join("slow-exit"), "1.5").expect("flag");
    drop(a); // the last holder: `-O exit` asked, and it lands 1.5 s from now
    let b = link(dir.path(), &ssh);
    let cut = tokio::time::timeout(Duration::from_millis(300), b.ensure()).await;
    assert!(cut.is_err(), "B's ensure was still waiting for A's teardown");
    // B ensures again at once: it waits for that teardown and starts its own master.
    let fresh = b.ensure().await.expect("B again");
    assert!(fresh, "B adopted the master A's exit was about to end");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(dir.path().join("master").exists(), "B's master is alive");
}
