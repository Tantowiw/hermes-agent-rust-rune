//! Every pair and triple of visibility/section actions on one bot, under every write schedule,
//! against a sequential reference model: what a user who saw each action land before the next
//! would end with. A schedule that loses a write may differ from the reference only when the
//! user was told.

use super::sim::*;
use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
enum Act {
    Hide(bool),
    Move(Option<&'static str>),
    Rename(&'static str),
    Delete(&'static str),
    Undo(&'static str),
}

const ACTS: [Act; 11] = [
    Act::Hide(true),
    Act::Hide(false),
    Act::Move(Some("s")),
    Act::Move(Some("t")),
    Act::Move(None),
    Act::Rename("s"),
    Act::Rename("t"),
    Act::Delete("s"),
    Act::Delete("t"),
    Act::Undo("s"),
    Act::Undo("t"),
];

const SECTIONS: [&str; 2] = ["s", "t"];

/// A grave: which bots were members, and whether it was undone.
type Grave = ([bool; 2], bool);

/// The reference: `default` (index 0) is the bot acted on, `scout` (index 1) sits in `s`.
#[derive(Clone, Debug)]
struct Reference {
    hidden: bool,
    section: [Option<&'static str>; 2],
    names: BTreeMap<&'static str, String>,
    exists: BTreeMap<&'static str, bool>,
    graves: BTreeMap<&'static str, Grave>,
    refused: bool,
    /// `default` started filed, with a `pinned` field no action touches.
    pinned: bool,
}

impl Reference {
    fn new(first: Option<&'static str>) -> Reference {
        Reference {
            hidden: false,
            section: [first, Some("s")],
            names: [("s", "Clients".to_owned()), ("t", "Team".to_owned())].into(),
            exists: [("s", true), ("t", true)].into(),
            graves: BTreeMap::new(),
            refused: false,
            pinned: first.is_some(),
        }
    }

    fn apply(&mut self, act: Act, index: usize) {
        match act {
            Act::Hide(hidden) => self.hidden = hidden,
            Act::Move(Some(x)) if !self.exists[x] => self.refused = true,
            Act::Move(target) => self.section[0] = target,
            Act::Rename(x) if self.exists[x] => {
                self.names.insert(x, renamed(x, index));
            }
            Act::Rename(_) => {}
            Act::Delete(x) if self.exists[x] => {
                self.exists.insert(x, false);
                let members = [self.section[0] == Some(x), self.section[1] == Some(x)];
                for (i, member) in members.iter().enumerate() {
                    if *member {
                        self.section[i] = None;
                    }
                }
                self.graves.insert(x, (members, false));
            }
            Act::Delete(_) => {}
            Act::Undo(x) => self.undo(x),
        }
    }

    /// Undo puts the section back and refiles a former member that sits in no section by now;
    /// a member moved into another section since stays there.
    fn undo(&mut self, x: &'static str) {
        let Some(grave) = self.graves.get_mut(x) else { return };
        if grave.1 || self.exists[x] {
            return;
        }
        grave.1 = true;
        self.exists.insert(x, true);
        for i in 0..2 {
            if grave.0[i] && self.section[i].is_none() {
                self.section[i] = Some(x);
            }
        }
    }
}

fn renamed(x: &str, index: usize) -> String {
    format!("{x}-renamed-{index}")
}

fn event(act: Act, index: usize) -> RosterEvent {
    let (connection, profile) = ("local".to_owned(), "default".to_owned());
    match act {
        Act::Hide(hidden) => RosterEvent::Hide { connection, profile, hidden },
        Act::Move(x) => RosterEvent::MoveToSection { connection, profile, section: x.map(str::to_owned) },
        Act::Rename(x) => RosterEvent::RenameSection { id: x.into(), name: renamed(x, index) },
        Act::Delete(x) => RosterEvent::DeleteSection { id: x.into() },
        Act::Undo(x) => RosterEvent::UndoSectionDelete { id: x.into() },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Schedule {
    /// Each action settles before the next.
    Sequential,
    /// Every action is issued before the first read is answered.
    AllBeforeRead,
    /// The first action's configure is in flight, then the rest.
    DuringConfigure,
    /// As `DuringConfigure`, another writer bumping the revision before each of the first `n`
    /// configures (a real CAS conflict each time).
    Conflicts(u32),
    /// As `AllBeforeRead`, with `n` conflicts.
    ConflictsAfterBatch(u32),
    /// One action at a time, each configure conflicting once.
    SteppedConflict,
    /// Every action first; then the first write read fails.
    FailRead,
    /// Every action first; then the first configure is refused without a conflict.
    FailConfigure,
    /// Every action first; then the first call is never answered (the call cap settles it).
    Timeout,
}

impl Schedule {
    fn loses_writes(self) -> bool {
        matches!(
            self,
            Schedule::FailRead
                | Schedule::FailConfigure
                | Schedule::Timeout
                | Schedule::Conflicts(3)
                | Schedule::ConflictsAfterBatch(3)
        )
    }
}

/// Before the next configure reaches the backend, another writer changes the profile.
fn conflict(sim: &mut Sim, left: &mut u32) {
    let Some(call) = sim.calls.first().filter(|c| c.method == "profiles.configure").cloned() else { return };
    if *left == 0 {
        return;
    }
    *left -= 1;
    let server = sim.servers.get_mut("local").expect("the backend");
    let profile = server.profiles.get_mut(call.params["name"].as_str().expect("a name")).expect("a profile");
    profile.meta.insert("title".into(), json!("Theirs"));
    profile.revision += 1;
}

fn drain(sim: &mut Sim, conflicts: &mut u32) {
    for _ in 0..500 {
        conflict(sim, conflicts);
        if !sim.answer_one() {
            return;
        }
    }
    panic!("calls without end: {:?}", sim.calls);
}

fn answer_reads(sim: &mut Sim) {
    while sim.calls.iter().any(|c| c.method == "profiles.list") {
        let read = sim.take_call(|c| c.method == "profiles.list");
        sim.answer(read);
    }
}

fn break_first_call(sim: &mut Sim, schedule: Schedule) {
    match schedule {
        Schedule::FailRead => {
            if sim.calls.iter().any(|c| c.method == "profiles.list") {
                let read = sim.take_call(|c| c.method == "profiles.list");
                sim.deliver(&read, Err(Failure::new("boom")));
            }
        }
        Schedule::FailConfigure => {
            answer_reads(sim);
            if sim.calls.iter().any(|c| c.method == "profiles.configure") {
                let write = sim.take_call(|c| c.method == "profiles.configure");
                sim.deliver(&write, Ok(json!({"ok": false, "applied": {"ui_meta": false}})));
            }
        }
        Schedule::Timeout if !sim.calls.is_empty() => {
            sim.calls.remove(0);
        }
        _ => {}
    }
}

fn run(first: Option<&'static str>, acts: &[Act], schedule: Schedule) -> Sim {
    let mut sim = sectioned_sim(first);
    let mut conflicts = match schedule {
        Schedule::Conflicts(n) | Schedule::ConflictsAfterBatch(n) => n,
        _ => 0,
    };
    for (i, act) in acts.iter().enumerate() {
        sim.rost(event(*act, i));
        match schedule {
            Schedule::Sequential => drain(&mut sim, &mut 0),
            Schedule::SteppedConflict => drain(&mut sim, &mut 1),
            Schedule::DuringConfigure | Schedule::Conflicts(_) if i == 0 => answer_reads(&mut sim),
            _ => {}
        }
    }
    break_first_call(&mut sim, schedule);
    drain(&mut sim, &mut conflicts);
    // The undo windows close and a few polls confirm the backend's truth.
    sim.settle(UNDO_MS + 12_000);
    sim
}

/// Every difference between what the run ended with and the reference.
fn differences(sim: &Sim, reference: &Reference, schedule: Schedule) -> Vec<String> {
    let mut wrong = Vec::new();
    let backend = &sim.servers["local"];
    let got = [backend.meta("default"), backend.meta("scout")];
    if got[0].0 != reference.hidden {
        wrong.push(format!("hidden {} want {}", got[0].0, reference.hidden));
    }
    for (i, who) in ["default", "scout"].iter().enumerate() {
        match reference.section[i] {
            want if got[i].1.as_deref() != want => wrong.push(format!("{who} in {:?} want {want:?}", got[i].1)),
            Some(x) if got[i].2.as_deref() != Some(reference.names[x].as_str()) => {
                wrong.push(format!("{who} sectionName {:?} want {:?}", got[i].2, reference.names[x]));
            }
            _ => {}
        }
    }
    let want: BTreeMap<String, String> = SECTIONS
        .iter()
        .filter(|x| reference.exists[*x])
        .map(|x| ((*x).to_owned(), reference.names[x].clone()))
        .collect();
    let local: BTreeMap<String, String> =
        sim.state.roster.sections.iter().map(|s| (s.id.clone(), s.name.clone())).collect();
    if local != want {
        wrong.push(format!("local sections {local:?} want {want:?}"));
    }
    if sim.effective() != want {
        wrong.push(format!("effective sections {:?} want {want:?}", sim.effective()));
    }
    if !sim.state.roster.pending_deletes.is_empty() || !sim.state.roster.writes.is_empty() {
        wrong.push("a grave or a write never settled".into());
    }
    if reference.refused != sim.errors.iter().any(|e| e.ends_with("roster.section_unavailable")) {
        wrong.push(format!("refusal shown {:?} want {}", sim.errors, reference.refused));
    }
    let kept = |name: &str, field: &str| backend.profiles[name].meta.contains_key(field);
    if !(!reference.pinned || kept("default", "pinned")) || !kept("scout", "created") {
        wrong.push("another field of the namespace was lost".into());
    }
    if !schedule.loses_writes() {
        wrong.extend(members_carry_the_names(sim));
    }
    wrong
}

/// The last name the backend accepted for every member of a section is the section's name.
fn members_carry_the_names(sim: &Sim) -> Vec<String> {
    let mut wrong = Vec::new();
    for section in &sim.state.roster.sections {
        for (name, profile) in &sim.servers["local"].profiles {
            let meta = &profile.meta;
            if meta.get("sectionId").and_then(Value::as_str) == Some(section.id.as_str())
                && meta.get("sectionName").and_then(Value::as_str) != Some(section.name.as_str())
            {
                wrong.push(format!("{name} carries {:?} for {}", meta.get("sectionName"), section.id));
            }
        }
    }
    wrong
}

/// Memory and the saved preference agree on every schedule, lost writes or not: the whole
/// saved payload (order, names, tombstones, pins) is what memory would save now.
fn memory_is_saved(sim: &Sim) -> Vec<String> {
    let last = sim.prefs.iter().rev().find(|(k, _)| k == SECTIONS_PREF).and_then(|(_, v)| v.clone());
    let now = sections_payload(&sim.state.roster);
    match last {
        Some(saved) if saved != now => vec![format!("memory would save {now}, the preference holds {saved}")],
        None if !sim.state.roster.sections.is_empty() => vec!["nothing was saved".into()],
        _ => Vec::new(),
    }
}

fn judge(first: Option<&'static str>, acts: &[Act], schedule: Schedule) -> Result<(), String> {
    let mut reference = Reference::new(first);
    for (i, act) in acts.iter().enumerate() {
        reference.apply(*act, i);
    }
    let sim = run(first, acts, schedule);
    let saved = memory_is_saved(&sim);
    let wrong = differences(&sim, &reference, schedule);
    let told = sim.errors.iter().any(|e| !e.ends_with("roster.section_unavailable"));
    if saved.is_empty() && (wrong.is_empty() || (schedule.loses_writes() && told)) {
        return Ok(());
    }
    Err(format!("first={first:?} {schedule:?} {acts:?}: {}", [saved, wrong].concat().join("; ")))
}

fn each_sequence(len: usize, each: &mut dyn FnMut(&[Act])) {
    let mut idx = vec![0usize; len];
    loop {
        let acts: Vec<Act> = idx.iter().map(|i| ACTS[*i]).collect();
        each(&acts);
        let Some(pos) = (0..len).rev().find(|p| idx[*p] + 1 < ACTS.len()) else { return };
        idx[pos] += 1;
        for later in &mut idx[pos + 1..] {
            *later = 0;
        }
    }
}

fn matrix(schedules: &[Schedule]) -> (usize, Vec<String>) {
    let mut failures = Vec::new();
    let mut cases = 0;
    for len in [2, 3] {
        for first in [None, Some("s"), Some("t")] {
            for schedule in schedules {
                each_sequence(len, &mut |acts| {
                    cases += 1;
                    if let Err(e) = judge(first, acts, *schedule) {
                        failures.push(e);
                    }
                });
            }
        }
    }
    (cases, failures)
}

fn verdict(cases: usize, failures: &[String]) {
    let shown: Vec<&String> = failures.iter().take(12).collect();
    assert!(failures.is_empty(), "{} of {cases} cases differ from the reference:\n{shown:#?}", failures.len());
}

#[test]
fn every_pair_and_triple_of_section_actions_matches_the_reference_on_every_schedule() {
    let (cases, failures) = matrix(&[
        Schedule::Sequential,
        Schedule::AllBeforeRead,
        Schedule::DuringConfigure,
        Schedule::Conflicts(1),
        Schedule::Conflicts(2),
        Schedule::ConflictsAfterBatch(1),
        Schedule::ConflictsAfterBatch(2),
        Schedule::SteppedConflict,
    ]);
    assert_eq!(cases, 34_848);
    verdict(cases, &failures);
}

#[test]
fn a_schedule_that_loses_a_write_differs_from_the_reference_only_when_the_user_was_told() {
    let (cases, failures) = matrix(&[
        Schedule::FailRead,
        Schedule::FailConfigure,
        Schedule::Timeout,
        Schedule::Conflicts(3),
        Schedule::ConflictsAfterBatch(3),
    ]);
    assert_eq!(cases, 21_780);
    verdict(cases, &failures);
}
