//! The update marker `<root hermes home>/.hermes-update-in-progress`, parsed and judged.
//!
//! An update (`hermes update`, the Tauri updater, Desktop's hand-off scripts) holds this marker
//! for its whole run (`hermes_cli/update_lock.py`, contract C1 format v2). While someone else's
//! update is live, a client must not start or restart a local gateway, nor run the CLI from the
//! checkout being replaced: it waits and says so (`electron/main.ts` `waitForUpdateToFinish`).
//!
//! Format (`update-marker-judge.ts`; every reader runs the shared corpus
//! `tests/fixtures/update_marker_corpus.json`):
//!
//! ```text
//! line 1   owner pid, ASCII digits, fits u32 (else malformed). pid 0 is never a process.
//! line 2   started_at unix seconds, ASCII digits, fits u64 (else malformed)
//! line 3   ct:<digits[.digits]> owner creation time; anything else makes it v1
//! lines 4+ 'delegate:<pid> ct:<ct>' (exactly one space; first well-formed wins)
//!          'run:<[A-Za-z0-9._-]{1,128}>' (first wins); other lines ignored
//! ```
//!
//! Per line: one leading BOM (line 1), one trailing CR, then surrounding spaces/tabs are dropped.
//!
//! This client never writes or deletes the marker (A7 rule 3); it only reads it. The process
//! facts (alive, creation time) come from the driver through [`ProcessFacts`].

/// A claim naming our own pid is ours only within this creation-time slack (3-decimal rounding).
pub const OWN_CT_EPSILON_S: f64 = 0.005;
/// |recorded − actual| creation-time slack for any other pid, in seconds.
pub const CREATE_TIME_TOLERANCE_S: f64 = 2.0;
/// Ceiling for an identity whose creation time is unknown (v1 marker, or unreadable).
pub const V1_MAX_AGE_S: i128 = 1200;
/// A 0-byte marker younger than this is a claim being written, not a dead one (A3).
pub const EMPTY_MARKER_GRACE_MS: u64 = 5_000;
/// The marker's file name, beside the root Hermes home's other files.
pub const MARKER_NAME: &str = ".hermes-update-in-progress";
/// How often a waiting client looks again (`UPDATE_WAIT_POLL_MS`).
pub const UPDATE_WAIT_POLL_MS: u64 = 1_000;

/// A parsed marker.
#[derive(Clone, Debug, PartialEq)]
pub struct UpdateMarker {
    pub pid: u32,
    /// Unix seconds (line 2); any u64.
    pub started_at: u64,
    /// The owner's recorded creation time; `None` for a v1 marker.
    pub ct: Option<f64>,
    pub delegate: Option<(u32, f64)>,
    /// The hand-off run id this claim carries.
    pub run: Option<String>,
}

fn clean_line(line: &str) -> &str {
    let line = line.strip_suffix('\r').unwrap_or(line);
    line.trim_matches([' ', '\t'])
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// A digit string as u32 when its value fits (leading zeros allowed, any count).
fn u32_of(text: &str) -> Option<u32> {
    if !digits(text) {
        return None;
    }
    let significant = text.trim_start_matches('0');
    if significant.is_empty() { Some(0) } else { significant.parse().ok() }
}

fn u64_of(text: &str) -> Option<u64> {
    if !digits(text) {
        return None;
    }
    let significant = text.trim_start_matches('0');
    if significant.is_empty() { Some(0) } else { significant.parse().ok() }
}

/// `<digits>[.<digits>]` as a number (any digit count; a huge value reads as infinity and never
/// matches a real creation time).
fn ct_of(text: &str) -> Option<f64> {
    let (int, frac) = text.split_once('.').map_or((text, None), |(i, f)| (i, Some(f)));
    if !digits(int) || frac.is_some_and(|f| !digits(f)) {
        return None;
    }
    text.parse().ok()
}

fn run_id(text: &str) -> bool {
    (1..=128).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// The positional parse every reader shares. `None`: malformed.
pub fn parse(raw: &str) -> Option<UpdateMarker> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let lines: Vec<&str> = raw.split('\n').map(clean_line).collect();
    if lines.len() < 2 {
        return None;
    }
    let pid = u32_of(lines[0])?;
    let started_at = u64_of(lines[1])?;
    let ct = lines.get(2).and_then(|l| l.strip_prefix("ct:")).and_then(ct_of);
    let mut delegate = None;
    let mut run = None;
    for line in lines.iter().skip(3) {
        if delegate.is_none()
            && let Some(rest) = line.strip_prefix("delegate:")
            && let Some((pid, ct)) = rest.split_once(" ct:")
            && let (Some(pid), Some(ct)) = (u32_of(pid), ct_of(ct))
        {
            delegate = Some((pid, ct));
            continue;
        }
        if run.is_none()
            && let Some(id) = line.strip_prefix("run:")
            && run_id(id)
        {
            run = Some(id.to_owned());
        }
    }
    Some(UpdateMarker { pid, started_at, ct, delegate, run })
}

/// What the host knows about processes.
pub trait ProcessFacts {
    /// This process's pid.
    fn our_pid(&self) -> u32;
    /// This process's creation time (unix seconds), when readable to 5 ms. A client that never
    /// claims the marker answers `None`: a claim naming its pid is then a previous incarnation.
    fn our_ct(&self) -> Option<f64>;
    /// Alive and not a zombie. Never asked for our own pid.
    fn is_alive(&self, pid: u32) -> bool;
    /// Creation time of a live pid (unix seconds); `None` when unreadable.
    fn create_time(&self, pid: u32) -> Option<f64>;
    /// Unix seconds now.
    fn now_s(&self) -> i64;
}

/// State of one (pid, recorded creation time) identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityState {
    /// Our own pid at our exact incarnation.
    Ours,
    /// Another live pid whose creation time matches.
    Match,
    /// Another live pid with no creation time to compare, inside the v1 ceiling.
    Unknown,
    /// Gone, a zombie, pid 0, a reused pid, past the ceiling, or a previous incarnation of us.
    Dead,
}

impl IdentityState {
    pub fn is_live(self) -> bool {
        self != IdentityState::Dead
    }

    fn is_foreign_live(self) -> bool {
        matches!(self, IdentityState::Match | IdentityState::Unknown)
    }
}

fn identity(pid: u32, recorded: Option<f64>, started_at: u64, facts: &dyn ProcessFacts) -> IdentityState {
    if pid == 0 {
        return IdentityState::Dead;
    }
    if pid == facts.our_pid() {
        return match (recorded, facts.our_ct()) {
            (Some(r), Some(ours)) if (r - ours).abs() <= OWN_CT_EPSILON_S => IdentityState::Ours,
            _ => IdentityState::Dead,
        };
    }
    if !facts.is_alive(pid) {
        return IdentityState::Dead;
    }
    match recorded.and_then(|r| facts.create_time(pid).map(|actual| (r, actual))) {
        Some((r, actual)) => {
            if (r - actual).abs() <= CREATE_TIME_TOLERANCE_S {
                IdentityState::Match
            } else {
                IdentityState::Dead
            }
        }
        None if i128::from(facts.now_s()) - i128::from(started_at) <= V1_MAX_AGE_S => IdentityState::Unknown,
        None => IdentityState::Dead,
    }
}

/// The corpus verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Malformed,
    Dead,
    /// A live identity is this process's incarnation.
    Ours,
    Live,
}

/// The judgement of a marker's text.
#[derive(Clone, Debug, PartialEq)]
pub struct Judgement {
    pub verdict: Verdict,
    /// The owner if live, else the delegate if live.
    pub owner: Option<u32>,
    pub marker: Option<UpdateMarker>,
    pub owner_state: IdentityState,
    pub delegate_state: Option<IdentityState>,
}

impl Judgement {
    /// Some live identity is not this process: an update someone else is running.
    pub fn is_foreign_live(&self) -> bool {
        self.owner_state.is_foreign_live() || self.delegate_state.is_some_and(IdentityState::is_foreign_live)
    }
}

/// Judge marker text (corpus `contract.liveness`).
pub fn judge(text: &str, facts: &dyn ProcessFacts) -> Judgement {
    let Some(marker) = parse(text) else {
        return Judgement {
            verdict: Verdict::Malformed,
            owner: None,
            marker: None,
            owner_state: IdentityState::Dead,
            delegate_state: None,
        };
    };
    let owner_state = identity(marker.pid, marker.ct, marker.started_at, facts);
    let delegate_state = marker.delegate.map(|(pid, ct)| identity(pid, Some(ct), marker.started_at, facts));
    let owner = if owner_state.is_live() {
        Some(marker.pid)
    } else if delegate_state.is_some_and(IdentityState::is_live) {
        marker.delegate.map(|(pid, _)| pid)
    } else {
        None
    };
    let ours = owner_state == IdentityState::Ours || delegate_state == Some(IdentityState::Ours);
    let verdict = match (ours, owner) {
        (true, _) => Verdict::Ours,
        (false, Some(_)) => Verdict::Live,
        (false, None) => Verdict::Dead,
    };
    Judgement { verdict, owner, marker: Some(marker), owner_state, delegate_state }
}

/// What the file on disk says, for the start gate.
#[derive(Clone, Debug, PartialEq)]
pub enum MarkerFile {
    Absent,
    /// The marker exists but could not be read: unjudgeable, so it fences
    /// (`gateway_runtime._update_fenced`).
    Unreadable,
    /// The bytes, and for an empty file its age in milliseconds (`None` if unknown).
    Contents {
        bytes: Vec<u8>,
        empty_age_ms: Option<u64>,
    },
}

/// Why starting a local gateway must wait.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateHold {
    /// Someone else's update is live: `pid` (the owner, or its live delegate).
    Running { pid: u32 },
    /// A claim is being published (an empty marker younger than the grace).
    Claiming,
    /// The marker exists but cannot be read.
    Unreadable,
}

impl UpdateHold {
    /// The wait text a UI shows (the boot screen's wording in `electron/main.ts`).
    pub fn message(&self) -> String {
        match self {
            UpdateHold::Running { pid } => {
                format!("An update is running (process {pid}); Hermes will start automatically when it finishes.")
            }
            UpdateHold::Claiming => {
                "An update is starting; Hermes will start automatically when it finishes.".to_owned()
            }
            UpdateHold::Unreadable => {
                "An update marker exists but cannot be read; Hermes waits until it is gone.".to_owned()
            }
        }
    }
}

/// The start gate (`inspectUpdateMarker` + `readLiveUpdateMarker`): `Some` while someone else's
/// update owns the install. A dead or malformed marker does not hold: a killed update never
/// blocks a launch, and the next update or launch-time reclaim removes it.
///
/// Not covered here: the checkout's kernel lock a killed update's surviving child may still
/// hold (Electron asks the checkout script's `reclaim` helper; the CLI checks
/// `checkout_lock_held`). The CLI's own fence answers `draining`/`update_paused` in that case,
/// which the driver reports as the same hold.
pub fn gate(file: &MarkerFile, facts: &dyn ProcessFacts) -> Option<UpdateHold> {
    match file {
        MarkerFile::Absent => None,
        MarkerFile::Unreadable => Some(UpdateHold::Unreadable),
        MarkerFile::Contents { bytes, empty_age_ms } if bytes.is_empty() => {
            empty_age_ms.is_some_and(|age| age < EMPTY_MARKER_GRACE_MS).then_some(UpdateHold::Claiming)
        }
        MarkerFile::Contents { bytes, .. } => {
            let judgement = judge(&String::from_utf8_lossy(bytes), facts);
            if !judgement.is_foreign_live() {
                return None;
            }
            let marker = judgement.marker.as_ref()?;
            let pid = if judgement.owner_state.is_foreign_live() {
                marker.pid
            } else {
                marker.delegate.map_or(marker.pid, |(pid, _)| pid)
            };
            Some(UpdateHold::Running { pid })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::collections::BTreeMap;

    struct Table {
        our_pid: u32,
        our_ct: f64,
        live: BTreeMap<u32, Option<f64>>,
        now: i64,
    }

    impl ProcessFacts for Table {
        fn our_pid(&self) -> u32 {
            self.our_pid
        }
        fn our_ct(&self) -> Option<f64> {
            Some(self.our_ct)
        }
        fn is_alive(&self, pid: u32) -> bool {
            self.live.contains_key(&pid)
        }
        fn create_time(&self, pid: u32) -> Option<f64> {
            self.live.get(&pid).copied().flatten()
        }
        fn now_s(&self) -> i64 {
            self.now
        }
    }

    const CORPUS: &str = include_str!("../../../../../tests/fixtures/update_marker_corpus.json");

    fn corpus() -> Value {
        serde_json::from_str(CORPUS).expect("tests/fixtures/update_marker_corpus.json parses")
    }

    #[test]
    fn every_judge_case_of_the_shared_corpus_passes() {
        let c = corpus();
        let now = c["now"].as_i64().expect("now");
        let cases = c["judge"].as_array().expect("judge");
        assert!(cases.len() >= 50, "corpus shrank to {}", cases.len());
        let mut failed = Vec::new();
        for case in cases {
            let name = case["name"].as_str().unwrap_or("?");
            let our_pid = case.get("our_pid").unwrap_or(&c["our_pid"]).as_u64().expect("our_pid") as u32;
            let our_ct = case.get("our_ct").unwrap_or(&c["our_ct"]).as_f64().expect("our_ct");
            let mut live: BTreeMap<u32, Option<f64>> = case["live"]
                .as_object()
                .expect("live")
                .iter()
                // A pid past u32 cannot be a process (the marker reads it as malformed anyway).
                .filter_map(|(pid, ct)| Some((pid.parse().ok()?, ct.as_f64())))
                .collect();
            live.insert(our_pid, Some(our_ct));
            let facts = Table { our_pid, our_ct, live, now };
            let got = judge(case["text"].as_str().expect("text"), &facts);
            let verdict = match got.verdict {
                Verdict::Malformed => "malformed",
                Verdict::Dead => "dead",
                Verdict::Ours => "ours",
                Verdict::Live => "live",
            };
            let expect = &case["expect"];
            let owner = expect["owner"].as_u64().map(|p| p as u32);
            let run = expect["run"].as_str();
            let got_run = got.marker.as_ref().and_then(|m| m.run.as_deref());
            if verdict != expect["verdict"]
                || got.owner != owner
                || (got.verdict != Verdict::Malformed && got_run != run)
            {
                failed.push(format!("{name}: got {verdict} {:?} {got_run:?}, want {expect}", got.owner));
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    fn facts(live: &[(u32, Option<f64>)]) -> Table {
        Table { our_pid: 4242, our_ct: 100.0, live: live.iter().copied().collect(), now: 1_000_000 }
    }

    #[test]
    fn the_gate_holds_only_for_someone_elses_live_update() {
        let f = facts(&[(6080, Some(999_990.5))]);
        let live = MarkerFile::Contents { bytes: b"6080\n999990\nct:999990.500\n".to_vec(), empty_age_ms: None };
        assert_eq!(gate(&live, &f), Some(UpdateHold::Running { pid: 6080 }));
        let dead = MarkerFile::Contents { bytes: b"7777\n999990\nct:999990.500\n".to_vec(), empty_age_ms: None };
        assert_eq!(gate(&dead, &f), None, "a killed update never blocks a launch");
        let malformed = MarkerFile::Contents { bytes: b"not a marker".to_vec(), empty_age_ms: None };
        assert_eq!(gate(&malformed, &f), None);
        assert_eq!(gate(&MarkerFile::Absent, &f), None);
        assert_eq!(gate(&MarkerFile::Unreadable, &f), Some(UpdateHold::Unreadable));
    }

    #[test]
    fn a_dead_owner_with_a_live_delegate_names_the_delegate() {
        let f = facts(&[(13368, Some(999_995.0))]);
        let text = b"6080\n999990\nct:999990.500\ndelegate:13368 ct:999995.000\n".to_vec();
        let hold = gate(&MarkerFile::Contents { bytes: text, empty_age_ms: None }, &f);
        assert_eq!(hold, Some(UpdateHold::Running { pid: 13368 }));
    }

    #[test]
    fn an_empty_marker_holds_only_while_young() {
        let f = facts(&[]);
        let young = MarkerFile::Contents { bytes: vec![], empty_age_ms: Some(1_200) };
        assert_eq!(gate(&young, &f), Some(UpdateHold::Claiming));
        let old = MarkerFile::Contents { bytes: vec![], empty_age_ms: Some(EMPTY_MARKER_GRACE_MS) };
        assert_eq!(gate(&old, &f), None);
        let unknown = MarkerFile::Contents { bytes: vec![], empty_age_ms: None };
        assert_eq!(gate(&unknown, &f), None, "gone since the read");
    }

    #[test]
    fn a_marker_naming_this_process_is_not_a_hold() {
        // This client never claims the marker: our pid in it is a previous incarnation (or a
        // bridge of ours), never someone else's update.
        let f = facts(&[]);
        let text = b"4242\n999990\nct:100.000\n".to_vec();
        assert_eq!(gate(&MarkerFile::Contents { bytes: text, empty_age_ms: None }, &f), None);
    }
}
