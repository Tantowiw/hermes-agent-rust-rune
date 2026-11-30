//! Isolation for a gateway spike on an SSH host (a VPS that runs the user's real Hermes):
//! everything lives under `~/hermes-rune-test-<pid>` there (a temporary `HERMES_HOME` and `HOME`,
//! a private gateway lock dir, the spike's own `uv` cache, the stdlib mock LLM on the host's
//! loopback), the CLI runs with a cleared environment, and cleanup stops and removes all of it.
//!
//! Linux hosts only: cleanup finds this run's processes through `/proc` (by `HERMES_HOME` or
//! `HOME` under the run's directory, or a working directory there; never by command line, which
//! would match the cleanup script itself) and its units through `systemctl --user`.
//!
//! Before and after, it records what must not change: every `systemd --user` Hermes unit with its
//! state and main pid (a production gateway restarted by mistake shows), the Hermes unit files,
//! the checksums of `~/.hermes/config.yaml` and `~/.hermes/.env`, and the list of
//! `~/.hermes/profiles`. Live services keep writing their own state under `~/.hermes`; the check
//! is that this run added, stopped or restarted nothing of theirs.

use hermes_native::HermesCommand;
use hermes_native::ssh::{SshLink, sh_quote};
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

/// What must look the same after the run.
const FINGERPRINT: &str = "for u in $(systemctl --user list-units --all --no-legend --plain 'hermes*' 2>/dev/null | awk '{print $1}' | sort); do \
      printf '%s ' \"$u\"; systemctl --user show -p ActiveState -p MainPID --value \"$u\" 2>/dev/null | tr '\\n' ' '; echo; done; \
    echo --; systemctl --user list-unit-files --no-legend 'hermes*' 2>/dev/null | awk '{print $1}' | sort; \
    echo --; sha256sum \"$HOME/.hermes/config.yaml\" \"$HOME/.hermes/.env\" 2>/dev/null; \
    echo --; ls -1 \"$HOME/.hermes/profiles\" 2>/dev/null";

/// How long the cleanup sweep may take (two `/proc` scans, waits, removing a `uv` cache).
const SWEEP_TIMEOUT: Duration = Duration::from_secs(180);

pub struct RemoteIsolation {
    pub link: Arc<SshLink>,
    /// Absolute, on the host.
    pub root: String,
    /// The host-side command: the host's `hermes`, the run's home, a cleared environment.
    pub hermes: HermesCommand,
    before: String,
}

async fn script_within(link: &SshLink, text: &str, timeout: Duration) -> Result<String, String> {
    let out = link.script_within(text, timeout).await.map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "remote script failed ({:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("")
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn script(link: &SshLink, text: &str) -> Result<String, String> {
    script_within(link, text, Duration::from_secs(20)).await
}

/// Write `bytes` to `path` on the host (through stdin: nothing in argv).
async fn upload(link: &SshLink, path: &str, bytes: &[u8]) -> Result<(), String> {
    let mut cmd = link.exec(&format!("umask 077; cat > {}", sh_quote(path)));
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    stdin.write_all(bytes).await.map_err(|e| e.to_string())?;
    drop(stdin);
    let status = child.wait().await.map_err(|e| e.to_string())?;
    if status.success() { Ok(()) } else { Err(format!("upload of {path} failed: {status}")) }
}

impl RemoteIsolation {
    /// Open the channel, check the host is one cleanup can handle, find its `hermes` (`explicit`
    /// or as the app finds it), record the host's state, and create the run's directories.
    pub async fn new(link: SshLink, explicit: Option<&str>) -> Result<RemoteIsolation, String> {
        let link = Arc::new(link);
        link.ensure().await.map_err(|e| e.to_string())?;
        let os = script(&link, "uname -s; [ -r /proc/self/environ ] && echo proc-ok; true").await?;
        if !os.lines().next().is_some_and(|l| l.trim() == "Linux") || !os.contains("proc-ok") {
            return Err(format!("the spike's cleanup needs a Linux host with /proc; this one says {os:?}"));
        }
        let program = link.locate_hermes(explicit).await.map_err(|e| e.to_string())?;
        let home = script(&link, "printf '%s' \"$HOME\"").await?;
        let path = script(&link, "printf '%s' \"$PATH\"").await?;
        let root = format!("{}/hermes-rune-test-{}", home.trim(), std::process::id());
        let before = script(&link, FINGERPRINT).await?;
        script(&link, &format!("mkdir -p {r}/hermes-home {r}/user-home {r}/locks {r}/uv-cache", r = sh_quote(&root)))
            .await?;
        let mut hermes = HermesCommand::new(program);
        hermes.home = Some(format!("{root}/hermes-home").into());
        hermes.clear_env = true;
        hermes.env = vec![
            (OsString::from("HOME"), format!("{root}/user-home").into()),
            (OsString::from("HERMES_GATEWAY_LOCK_DIR"), format!("{root}/locks").into()),
            (OsString::from("PYTHONDONTWRITEBYTECODE"), "1".into()),
            (OsString::from("UV_CACHE_DIR"), format!("{root}/uv-cache").into()),
            (OsString::from("PATH"), path.trim().into()),
            (OsString::from("LANG"), "C.UTF-8".into()),
        ];
        hermes.ssh = Some(link.clone());
        Ok(RemoteIsolation { link, root, hermes, before })
    }

    /// Upload and start the mock LLM on the host's loopback (for at most 30 minutes, should
    /// cleanup never run), and point the run's home at it.
    pub async fn start_mock(&self, words: u32, delay: f64) -> Result<(), String> {
        let mock = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/mock_llm.py"))
            .map_err(|e| e.to_string())?;
        let q = sh_quote(&self.root);
        upload(&self.link, &format!("{}/mock_llm.py", self.root), &mock).await?;
        // Only the server is backgrounded, its output away from the SSH channel: the command
        // returns at once whatever `sh` is.
        script(
            &self.link,
            &format!(
                "cd {q} || exit 1; nohup timeout 1800 python3 -I mock_llm.py 0 {words} {delay} >mock.out 2>&1 </dev/null & \
                 echo $! > mock.pid"
            ),
        )
        .await?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let port = loop {
            let out = script(&self.link, &format!("head -n 1 {q}/mock.out 2>/dev/null; true")).await?;
            if let Some(port) = out.trim().strip_prefix("PORT ") {
                break port.to_owned();
            }
            if Instant::now() > deadline {
                return Err(format!("the mock LLM did not start on the host: {out:?}"));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        };
        let llm = format!("http://127.0.0.1:{port}");
        let config = format!(
            "_config_version: 12\n\
             model:\n  default: mock-model\n  provider: custom\n  base_url: {llm}/v1\n  context_length: 64000\n\
             custom_providers:\n- name: Mock\n  base_url: {llm}/v1\n  key_env: OPENAI_API_KEY\n\
             auxiliary:\n  title_generation:\n    enabled: false\n\
             approvals:\n  mode: 'off'\nonboarding:\n  run: false\nstt:\n  enabled: false\n"
        );
        upload(&self.link, &format!("{}/hermes-home/config.yaml", self.root), config.as_bytes()).await?;
        let env = format!("MOCK_API_KEY=f1-mock-key\nOPENAI_BASE_URL={llm}/v1\nOPENAI_API_KEY=f1-mock-key\n");
        upload(&self.link, &format!("{}/hermes-home/.env", self.root), env.as_bytes()).await
    }

    /// Stop and remove everything this run created on the host, then report what differs from
    /// before (empty: nothing). Closes the SSH channel.
    pub async fn cleanup(&self) -> Result<Vec<String>, String> {
        let result = self.sweep().await;
        self.link.close().await;
        result
    }

    async fn sweep(&self) -> Result<Vec<String>, String> {
        self.link.ensure().await.map_err(|e| e.to_string())?;
        // 1. Ask the gateway to stop, the way the app's own CLI would.
        let stop =
            self.hermes.command(["gateway", "stop", "--yes"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        let _ = tokio::time::timeout(Duration::from_secs(60), stop).await;
        // 2. Whatever still runs from this root, found by its environment or working directory,
        //    then units whose definition names the root, then the files.
        let name = self.root.rsplit('/').next().unwrap_or_default();
        // The sweep kills by this name: it must be this run's own directory, never `$HOME` itself.
        if !name.starts_with("hermes-rune-test-") || name.len() <= "hermes-rune-test-".len() {
            return Err(format!("refusing to sweep an unexpected root {:?}", self.root));
        }
        let header = format!(
            "R=\"$HOME/\"{name}; \
             mine() {{ for p in /proc/[0-9]*; do pid=${{p#/proc/}}; [ \"$pid\" = \"$$\" ] && continue; \
               if grep -qsz -e \"^HERMES_HOME=$R/\" -e \"^HERMES_HOME=$R\\$\" -e \"^HOME=$R/\" \"$p/environ\"; then echo \"$pid\"; continue; fi; \
               case \"$(readlink \"$p/cwd\" 2>/dev/null)\" in \"$R\"|\"$R\"/*) echo \"$pid\" ;; esac; done; }}; ",
            name = sh_quote(name)
        );
        let sweep = format!(
            "{header}pids=$(mine); [ -n \"$pids\" ] && kill $pids 2>/dev/null; sleep 2; \
             pids=$(mine); [ -n \"$pids\" ] && kill -9 $pids 2>/dev/null; \
             for u in $(systemctl --user list-units --all --no-legend --plain 'hermes*' 2>/dev/null | awk '{{print $1}}'); do \
               if systemctl --user cat \"$u\" 2>/dev/null | grep -qF \"$R/\"; then systemctl --user stop \"$u\"; systemctl --user disable \"$u\" 2>/dev/null; fi; \
             done; rm -rf \"$R\"; true"
        );
        script_within(&self.link, &sweep, SWEEP_TIMEOUT).await?;
        let after = script(&self.link, FINGERPRINT).await?;
        let leftovers = script(
            &self.link,
            &format!("{header}mine | tr '\\n' ' '; [ -e \"$R\" ] && echo 'root still present'; true"),
        )
        .await?;
        let mut problems = Vec::new();
        if after != self.before {
            problems.push(format!("host state changed:\nbefore:\n{}\nafter:\n{after}", self.before));
        }
        if !leftovers.trim().is_empty() {
            problems.push(format!("left behind (pids, or the root): {}", leftovers.trim()));
        }
        Ok(problems)
    }
}
