//! Isolation for the gateway spikes: a temporary `HERMES_HOME` and `HOME`, a cleared environment,
//! a private gateway lock dir, the spikes' own `uv` cache, a stdlib mock LLM, and cleanup on every
//! path (stop, pid kill, launchd sweep, directory removal). Nothing of the user's is written.

use hermes_native::{HermesCommand, LocalFacts, resolve_hermes, user_bin_launchers};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};

/// `--name value` from the command line.
pub fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// Everything the spike created, removed on drop (panic included) and on Ctrl-C.
pub struct Isolation {
    pub root: PathBuf,
    pub hermes: HermesCommand,
    mock: Option<std::process::Child>,
    /// No program was given: [`Isolation::resolve`] finds it.
    resolve: bool,
}

impl Isolation {
    /// An isolated `hermes` under `$TMPDIR/<prefix>-<pid>`; `program` is the `hermes` CLI, or
    /// `None` to find it the way the app does ([`Isolation::resolve`]).
    pub fn new(prefix: &str, program: Option<PathBuf>) -> Isolation {
        let root = std::env::temp_dir().join(format!("{prefix}-{}", std::process::id()));
        let env = isolated_env(&root);
        let resolve = program.is_none();
        let mut hermes = HermesCommand::new(program.unwrap_or_default());
        hermes.home = Some(root.join("hermes-home"));
        hermes.env = env;
        hermes.clear_env = true;
        Isolation { hermes, root, mock: None, resolve }
    }

    /// Resolve the `hermes` to run when none was given (`resolve_hermes`, as the app does): the
    /// install is looked up from this user's machine, every probe runs isolated. Returns how it
    /// was found, and the facts for `Driver::with_local` (`None` when `--hermes` named it).
    ///
    /// A brand-new `HERMES_HOME` has no dependency environment yet, and a launcher's `--version`
    /// refuses until a first command installs it (a real user's home has long had one). So when
    /// nothing resolves, each published user-bin launcher runs `gateway attach --json` (no
    /// `--start`) once in the isolated home, as a first use would, and resolution is retried.
    pub async fn resolve(&mut self) -> Result<(String, Option<LocalFacts>), String> {
        if !self.resolve {
            return Ok((format!("{} (--hermes)", self.hermes.program.display()), None));
        }
        let facts = LocalFacts::from_process(self.home());
        let resolved = match resolve_hermes(&self.hermes, &facts).await {
            Ok(resolved) => resolved,
            Err(_) => {
                for launcher in user_bin_launchers(&facts, &[]) {
                    let mut first_use = self.hermes.clone();
                    first_use.program = launcher;
                    let _ = first_use
                        .command(["gateway", "attach", "--json"])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .await;
                }
                resolve_hermes(&self.hermes, &facts).await.map_err(|e| e.to_string())?
            }
        };
        let label = resolved.label();
        self.hermes = resolved.command;
        Ok((label, Some(facts)))
    }

    /// Start the mock LLM (`words` words, `delay` seconds apart) and write the isolated home's
    /// config pointing at it.
    pub async fn start_mock(&mut self, words: u32, delay: f64) -> Result<(), String> {
        self.mock_llm(&[words.to_string(), delay.to_string()], "off").await
    }

    /// Start the mock LLM in its scripted mode (`tools/mock_llm.py`: a marker in the prompt picks
    /// reasoning or a tool call), with approvals `manual` so a dangerous command asks the client.
    pub async fn start_scripted_mock(&mut self, delay: f64) -> Result<(), String> {
        self.mock_llm(&["1".into(), delay.to_string(), "script".into()], "manual").await
    }

    async fn mock_llm(&mut self, args: &[String], approvals: &str) -> Result<(), String> {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        std::fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let mut mock = std::process::Command::new("python3")
            .arg("-I")
            .arg(manifest.join("tools/mock_llm.py"))
            .arg("0")
            .args(args)
            .current_dir(&self.root)
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start mock LLM: {e}"))?;
        let stdout = mock.stdout.take().ok_or("mock LLM has no stdout")?;
        self.mock = Some(mock);
        let stdout = tokio::process::ChildStdout::from_std(stdout).map_err(|e| e.to_string())?;
        let first = BufReader::new(stdout).lines().next_line().await.map_err(|e| e.to_string())?.unwrap_or_default();
        let port = first.strip_prefix("PORT ").ok_or(format!("mock LLM said {first:?}"))?.to_owned();
        write_isolated_home(&self.home(), &format!("http://127.0.0.1:{port}"), approvals)
    }

    pub fn home(&self) -> PathBuf {
        self.root.join("hermes-home")
    }

    /// Stop and remove everything this isolation created (also runs on drop).
    pub fn cleanup(&mut self) {
        // 1. Ask the gateway to stop (--yes: it refuses while a session is live otherwise).
        let stopped = !self.hermes.program.as_os_str().is_empty()
            && std::process::Command::new(&self.hermes.program)
                .args(&self.hermes.prefix)
                .args(["gateway", "stop", "--yes"])
                .env_clear()
                .envs(self.hermes.env.iter().map(|(k, v)| (k, v)))
                .env("HERMES_HOME", self.home())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
        // 2. If it is still up, kill the pid recorded in the temporary home.
        if !stopped && let Ok(text) = std::fs::read_to_string(self.home().join("gateway.pid")) {
            let pid: String = text.chars().filter(char::is_ascii_digit).collect();
            if !pid.is_empty() {
                let _ = std::process::Command::new("kill").arg(&pid).status();
            }
        }
        // 3. macOS: remove the launchd job whose plist the CLI wrote into this home's logs.
        if let Ok(entries) = std::fs::read_dir(self.home().join("logs")) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(label) = name.strip_prefix('.').and_then(|n| n.strip_suffix(".plist"))
                    && label.starts_with("com.nousresearch.hermes.runtime.")
                {
                    let _ =
                        std::process::Command::new("launchctl").args(["remove", label]).stderr(Stdio::null()).status();
                }
            }
        }
        // 4. macOS: any job left whose HERMES_HOME lies under this run's root (one may register
        //    after an interrupted attach, so sweep twice).
        sweep_launchd(&self.root);
        std::thread::sleep(std::time::Duration::from_secs(2));
        sweep_launchd(&self.root);
        if let Some(mut mock) = self.mock.take() {
            let _ = mock.kill();
            let _ = mock.wait();
        }
        // The gateway's private fallback socket directory (its home is too long for `sun_path`):
        // it keeps the empty directory for its next start, which this home will never have.
        // Hashed as the gateway spells its home (`Path.resolve`, not realpath's stored case).
        #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
        let reserved = hermes_native::control::reserved_home(&self.home());
        #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
        let reserved = std::fs::canonicalize(self.home());
        if let Ok(home) = reserved {
            let digest = Sha256::digest(home.to_string_lossy().as_bytes());
            let name: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
            for temp in [std::env::temp_dir(), PathBuf::from("/tmp")] {
                let _ = std::fs::remove_dir(temp.join(format!("hermes-gw-{name}")));
            }
        }
        // Hermes' background helpers may still write for a moment after `stop`.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.root).is_ok() || !self.root.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
}

/// Remove launchd jobs of the GUI domain whose definition mentions `root` (macOS; a no-op elsewhere).
fn sweep_launchd(root: &Path) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let Ok(uid) = std::process::Command::new("id").arg("-u").output() else { return };
    let uid = String::from_utf8_lossy(&uid.stdout).trim().to_owned();
    let Ok(domain) = std::process::Command::new("launchctl").args(["print", &format!("gui/{uid}")]).output() else {
        return;
    };
    let text = String::from_utf8_lossy(&domain.stdout);
    let labels: BTreeSet<&str> =
        text.split(|c: char| c.is_whitespace()).filter(|w| w.starts_with("com.nousresearch.hermes.runtime.")).collect();
    let root = root.to_string_lossy();
    for label in labels {
        let Ok(job) = std::process::Command::new("launchctl").args(["print", &format!("gui/{uid}/{label}")]).output()
        else {
            continue;
        };
        // TMPDIR resolves through /private on macOS; match either spelling.
        let job = String::from_utf8_lossy(&job.stdout);
        if job.contains(root.as_ref()) || job.contains(&format!("/private{root}")) {
            let _ = std::process::Command::new("launchctl").args(["remove", label]).stderr(Stdio::null()).status();
        }
    }
}

impl Drop for Isolation {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn write_isolated_home(home: &Path, llm: &str, approvals: &str) -> Result<(), String> {
    std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let config = format!(
        "_config_version: 12\n\
         model:\n  default: mock-model\n  provider: custom\n  base_url: {llm}/v1\n  context_length: 64000\n\
         custom_providers:\n- name: Mock\n  base_url: {llm}/v1\n  key_env: OPENAI_API_KEY\n\
         auxiliary:\n  title_generation:\n    enabled: false\n\
         approvals:\n  mode: '{approvals}'\nonboarding:\n  run: false\nstt:\n  enabled: false\n"
    );
    std::fs::write(home.join("config.yaml"), config).map_err(|e| e.to_string())?;
    let env = format!("MOCK_API_KEY=s2-mock-key\nOPENAI_BASE_URL={llm}/v1\nOPENAI_API_KEY=s2-mock-key\n");
    std::fs::write(home.join(".env"), env).map_err(|e| e.to_string())
}

fn isolated_env(root: &Path) -> Vec<(OsString, OsString)> {
    // A temporary HOME too, and nothing else from the caller but PATH, TMPDIR and the locale: the
    // launchd job records no secrets and nothing lands in the real home. Lazy installs stay on: a
    // fresh HERMES_HOME installs its Python dependencies on first use (that is most of the cold
    // start), and `HERMES_DISABLE_LAZY_INSTALLS=1` makes it fail instead.
    let user_home = root.join("user-home");
    let _ = std::fs::create_dir_all(&user_home);
    let mut env: Vec<(OsString, OsString)> = vec![
        ("HOME".into(), user_home.clone().into_os_string()),
        ("USERPROFILE".into(), user_home.into_os_string()),
        ("HERMES_GATEWAY_LOCK_DIR".into(), root.join("locks").into_os_string()),
        // No bytecode next to the user's installed sources.
        ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
        // A package cache of the spike's own, kept across runs under target/ (never the user's).
        (
            "UV_CACHE_DIR".into(),
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/s2-uv-cache").into_os_string(),
        ),
    ];
    for key in ["PATH", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE"] {
        if let Some(v) = std::env::var_os(key) {
            env.push((key.into(), v));
        }
    }
    env
}
