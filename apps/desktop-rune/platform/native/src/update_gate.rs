//! The update gate on this machine: read `<root>/.hermes-update-in-progress` and judge it with
//! this host's process facts (`hermes_gateway::update_marker` holds the rules).
//!
//! Read-only, like Electron's gate (A7 rule 3): a dead marker is left for the next update or the
//! CLI's launch-time reclaim.

use hermes_gateway::update_marker::{self, MarkerFile, ProcessFacts, UpdateHold};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

/// The marker of the Hermes install whose root home is `root`.
pub fn marker_path(root: &Path) -> PathBuf {
    root.join(update_marker::MARKER_NAME)
}

/// Read the marker file: absent, unreadable, or its bytes (with the age of an empty one).
pub fn read_marker(root: &Path) -> MarkerFile {
    let path = marker_path(root);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let empty_age_ms = bytes.is_empty().then(|| age_ms(&path)).flatten();
            MarkerFile::Contents { bytes, empty_age_ms }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => MarkerFile::Absent,
        // A marker that vanished between the directory lookup and the read is gone, not unreadable.
        Err(_) if !path.exists() => MarkerFile::Absent,
        Err(_) => MarkerFile::Unreadable,
    }
}

fn age_ms(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let age = SystemTime::now().duration_since(modified).unwrap_or_default();
    u64::try_from(age.as_millis()).ok()
}

/// `Some` while someone else's update owns the install at `root`.
pub fn update_hold(root: &Path, facts: &HostFacts) -> Option<UpdateHold> {
    update_marker::gate(&read_marker(root), facts)
}

/// This host's processes.
///
/// - Alive: `kill(pid, 0)` on Unix, where `EPERM` (another user's process) is alive, as in
///   `isPidAlive`; then not a zombie. Elsewhere, present in the process table.
/// - Creation time: `sysinfo` (to the second; the contract allows 2 s of slack). Where it cannot
///   read another user's process, `ps -o lstart=` in UTC on Unix and CIM `Win32_Process.CreationDate`
///   on Windows answer, as in `update-marker.ts`. Answers are remembered per pid for one wait
///   (`cachedCreateTimeProbe`): a Windows probe is a PowerShell spawn and the gate polls every
///   second. Call [`HostFacts::end_wait`] when a wait ends, so a pid reused later is probed afresh.
///
/// This client never claims the marker, so it reports no creation time of its own: a claim naming
/// its pid is a previous incarnation.
#[derive(Default)]
pub struct HostFacts {
    created: Mutex<HashMap<u32, Option<f64>>>,
}

impl HostFacts {
    pub fn end_wait(&self) {
        self.created.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }

    fn table(pid: u32) -> Option<(ProcessStatus, u64)> {
        let mut system = System::new().ok()?;
        let pid = Pid::from_u32(pid);
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing());
        system.process(pid).map(|p| (p.status(), p.start_time()))
    }

    fn probe_create_time(pid: u32) -> Option<f64> {
        match Self::table(pid) {
            Some((_, start)) if start > 0 => Some(start as f64),
            _ => other_user_create_time(pid),
        }
    }
}

impl ProcessFacts for HostFacts {
    fn our_pid(&self) -> u32 {
        std::process::id()
    }

    fn our_ct(&self) -> Option<f64> {
        None
    }

    fn is_alive(&self, pid: u32) -> bool {
        let in_table = Self::table(pid);
        if in_table.as_ref().is_some_and(|(status, _)| matches!(status, ProcessStatus::Zombie | ProcessStatus::Dead)) {
            return false;
        }
        // A process this user cannot see (Linux `hidepid`) still answers `kill(pid, 0)` with EPERM.
        in_table.is_some() || signal_zero_alive(pid)
    }

    fn create_time(&self, pid: u32) -> Option<f64> {
        let mut cache = self.created.lock().unwrap_or_else(|p| p.into_inner());
        *cache.entry(pid).or_insert_with(|| Self::probe_create_time(pid))
    }

    fn now_s(&self) -> i64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn signal_zero_alive(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw) else { return false };
    match rustix::process::test_kill_process(pid) {
        Ok(()) => true,
        Err(e) => e == rustix::io::Errno::PERM,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn signal_zero_alive(_pid: u32) -> bool {
    false
}

/// `ps -o lstart= -p <pid>` with `TZ=UTC0` (local time would be ambiguous at every DST
/// fall-back): `Mon Nov 30 05:12:23 2026`.
#[cfg(unix)]
fn other_user_create_time(pid: u32) -> Option<f64> {
    let out = std::process::Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("TZ", "UTC0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    parse_lstart_utc(&String::from_utf8_lossy(&out.stdout))
}

/// CIM reads `CreationDate` with limited query rights, so it answers for SYSTEM, elevated and
/// other-user processes. Bounded at 15 s, like Electron's.
#[cfg(windows)]
fn other_user_create_time(pid: u32) -> Option<f64> {
    use std::os::windows::process::CommandExt;
    use std::time::{Duration, Instant};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DOTNET_UNIX_EPOCH_TICKS: f64 = 621_355_968_000_000_000.0;
    let script = format!(
        "(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}' -ErrorAction Stop).CreationDate.ToUniversalTime().Ticks"
    );
    let mut child = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().ok()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().ok()?;
    let ticks: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    (ticks > 0.0).then(|| (ticks - DOTNET_UNIX_EPOCH_TICKS) / 1e7)
}

#[cfg(not(any(unix, windows)))]
fn other_user_create_time(_pid: u32) -> Option<f64> {
    None
}

/// `Mon Nov 30 05:12:23 2026` (UTC) as unix seconds.
pub fn parse_lstart_utc(text: &str) -> Option<f64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let parts: Vec<&str> = text.split_whitespace().collect();
    let [_weekday, month, day, time, year] = parts.as_slice() else { return None };
    let month = i64::try_from(MONTHS.iter().position(|m| m == month)? + 1).ok()?;
    let day: i64 = day.parse().ok()?;
    let year: i64 = year.parse().ok()?;
    let mut hms = time.split(':').map(|p| p.parse::<i64>().ok());
    let (h, m, s) = (hms.next()??, hms.next()??, hms.next()??);
    if hms.next().is_some() || !(1..=31).contains(&day) || h > 23 || m > 59 || s > 60 {
        return None;
    }
    // Days from 1970-01-01 to the civil date (Howard Hinnant's `days_from_civil`).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + h * 3_600 + m * 60 + s) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lstart_reads_as_utc_seconds() {
        assert_eq!(parse_lstart_utc("Mon Nov 30 05:12:23 2026\n"), Some(1_796_015_543.0));
        assert_eq!(parse_lstart_utc("Thu Jan  1 00:00:00 1970"), Some(0.0));
        assert_eq!(parse_lstart_utc("Tue Feb 29 12:00:00 2028"), Some(1_835_438_400.0));
        assert_eq!(parse_lstart_utc(""), None);
        assert_eq!(parse_lstart_utc("Mon Foo 30 05:12:23 2026"), None);
    }

    #[test]
    fn this_process_is_alive_with_a_creation_time_near_now() {
        let facts = HostFacts::default();
        let me = std::process::id();
        assert!(facts.is_alive(me));
        let ct = facts.create_time(me).expect("own creation time");
        assert!((facts.now_s() as f64 - ct).abs() < 3_600.0, "{ct}");
        assert!(!facts.is_alive(0x7fff_fff0), "no such pid");
    }
}
