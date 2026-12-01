//! `cargo xtask parity-ledger [--check]`: `PARITY.md`, the ledger of what the Electron app, the
//! bundled plugins and the gateway offer and where each piece stands in this client (plan §4.1).
//!
//! The scan finds the areas; `contract/parity-map.txt` holds the decision about each. A new area
//! upstream has no line in the map, so the ledger lists it under "Not reviewed" and the command
//! fails until someone decides: that is how an area is never missed when upstream moves. The same
//! goes for a map line whose area is gone.
//!
//! Scans (the repository root is two levels above this workspace):
//!
//! - `app`: `apps/desktop/src/app`, one unit per directory or source file; `settings` and
//!   `capabilities`, `chat`, `shell` and `right-sidebar` (where Fase 2b builds pages or finishes
//!   2a's) are split one level deeper, by sub-directory or by the first word of a file's name,
//!   because one line for 30k lines of Settings decides nothing;
//! - `plugin`: the directories of `plugins/`;
//! - `method`: the families (the name before the first `.`) of the gateway's OpenRPC catalog, with
//!   how many methods each has and how many of them `contract/allowlist.txt` types;
//! - `request`: the server requests of that catalog;
//! - `rest`: the routers of `hermes_cli/web_routers`, with their route counts.
//!
//! Nothing in the output depends on a clock, a commit or a line count, so a re-run on an unchanged
//! tree is byte-identical and `--check` can compare it.

use crate::portable::workspace_root;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const MAP: &str = "contract/parity-map.txt";
const OUTPUT: &str = "PARITY.md";
const OPENRPC: &str = "../shared/src/gateway-contract.openrpc.json";
const ALLOWLIST: &str = "contract/allowlist.txt";
/// The directories of `apps/desktop/src/app` split one level deeper.
const SPLIT: &[&str] = &["settings", "capabilities", "chat", "shell", "right-sidebar"];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    App,
    Plugin,
    Method,
    Request,
    Rest,
}

impl Kind {
    const ALL: [Kind; 5] = [Kind::App, Kind::Plugin, Kind::Method, Kind::Request, Kind::Rest];

    fn parse(word: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.word() == word)
    }

    fn word(self) -> &'static str {
        match self {
            Kind::App => "app",
            Kind::Plugin => "plugin",
            Kind::Method => "method",
            Kind::Request => "request",
            Kind::Rest => "rest",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Kind::App => "Electron app (`apps/desktop/src/app`)",
            Kind::Plugin => "Bundled plugins (`plugins/`)",
            Kind::Method => "Gateway method families (OpenRPC)",
            Kind::Request => "Server requests",
            Kind::Rest => "REST routers (`hermes_cli/web_routers`)",
        }
    }
}

/// Where an area stands.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Status {
    /// Built in this phase (for Fase 2b, by this prompt of `FASE2B-PROMPTS.md`).
    Done {
        phase: String,
        prompt: Option<u8>,
    },
    /// Planned for this phase; for Fase 2b, the prompt of `FASE2B-PROMPTS.md`.
    Phase {
        phase: String,
        prompt: Option<u8>,
    },
    /// Out of scope: the Webapp (or nothing) stays the way.
    Out,
    Unscheduled,
    /// Exists on the server only.
    Server,
}

impl Status {
    fn parse(text: &str) -> Result<Status, String> {
        let words: Vec<&str> = text.split_whitespace().collect();
        let prompt = |word: &str| -> Result<u8, String> {
            let n = word.strip_prefix('P').and_then(|n| n.parse::<u8>().ok());
            n.filter(|n| (1..=13).contains(n)).ok_or_else(|| format!("bad prompt {word:?}"))
        };
        Ok(match words[..] {
            ["done", phase] => Status::Done { phase: phase.to_owned(), prompt: None },
            ["done", phase, p] => Status::Done { phase: phase.to_owned(), prompt: Some(prompt(p)?) },
            ["phase", phase] => Status::Phase { phase: phase.to_owned(), prompt: None },
            ["phase", phase, p] => Status::Phase { phase: phase.to_owned(), prompt: Some(prompt(p)?) },
            ["out"] => Status::Out,
            ["unscheduled"] => Status::Unscheduled,
            ["server"] => Status::Server,
            _ => return Err(format!("unknown status {text:?}")),
        })
    }

    fn label(&self) -> String {
        match self {
            Status::Done { phase, prompt: Some(n) } => format!("Selesai (Fase {phase} · Prompt {n})"),
            Status::Done { phase, prompt: None } => format!("Selesai (Fase {phase})"),
            Status::Phase { phase, prompt: Some(n) } => format!("Fase {phase} · Prompt {n}"),
            Status::Phase { phase, prompt: None } => format!("Fase {phase}"),
            Status::Out => "Di luar cakupan".to_owned(),
            Status::Unscheduled => "Belum dijadwalkan".to_owned(),
            Status::Server => "Hanya server".to_owned(),
        }
    }

    /// The column of the summary table.
    fn class(&self) -> &'static str {
        match self {
            Status::Done { .. } => "Selesai",
            Status::Phase { .. } => "Dijadwalkan",
            Status::Out => "Di luar cakupan",
            Status::Unscheduled => "Belum dijadwalkan",
            Status::Server => "Hanya server",
        }
    }
}

const CLASSES: [&str; 5] = ["Selesai", "Dijadwalkan", "Di luar cakupan", "Belum dijadwalkan", "Hanya server"];

/// What the scan found about one area, shown beside its status.
type Facts = String;

struct Entry {
    status: Status,
    note: String,
}

pub(crate) fn parity_ledger(args: &[String]) -> ExitCode {
    let check = args.iter().any(|a| a == "--check");
    let root = workspace_root();
    match build(&root) {
        Ok(ledger) => {
            let problems = ledger.problems.clone();
            if check {
                finish_check(&root, &ledger.text, &problems)
            } else {
                finish_write(&root, &ledger.text, &problems)
            }
        }
        Err(e) => {
            eprintln!("parity-ledger: {e}");
            ExitCode::FAILURE
        }
    }
}

fn finish_write(root: &Path, text: &str, problems: &[String]) -> ExitCode {
    if let Err(e) = std::fs::write(root.join(OUTPUT), text) {
        eprintln!("cannot write {OUTPUT}: {e}");
        return ExitCode::FAILURE;
    }
    println!("wrote {OUTPUT}");
    report(problems)
}

fn finish_check(root: &Path, fresh: &str, problems: &[String]) -> ExitCode {
    // A Windows checkout with core.autocrlf may hold CRLF; compare line content only.
    let committed = std::fs::read_to_string(root.join(OUTPUT)).unwrap_or_default().replace("\r\n", "\n");
    let mut failed = report(problems) != ExitCode::SUCCESS;
    if committed == fresh {
        if !failed {
            println!("parity-ledger: ok ({OUTPUT} matches the scan and {MAP})");
        }
    } else {
        failed = true;
        let line = committed.lines().zip(fresh.lines()).position(|(a, b)| a != b);
        let line = line.unwrap_or_else(|| committed.lines().count().min(fresh.lines().count()));
        println!("parity-ledger: FAILED: {OUTPUT} is stale; run `cargo xtask parity-ledger` and commit the result");
        println!("  first difference at line {}:", line + 1);
        println!("  committed: {}", committed.lines().nth(line).unwrap_or("<end of file>"));
        println!("  generated: {}", fresh.lines().nth(line).unwrap_or("<end of file>"));
    }
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

fn report(problems: &[String]) -> ExitCode {
    if problems.is_empty() {
        return ExitCode::SUCCESS;
    }
    println!("parity-ledger: FAILED: {MAP} needs a decision:");
    for p in problems {
        println!("  {p}");
    }
    ExitCode::FAILURE
}

struct Ledger {
    text: String,
    problems: Vec<String>,
}

fn build(root: &Path) -> Result<Ledger, String> {
    let repo = root.parent().and_then(Path::parent).ok_or("the repository root is not above the workspace")?;
    let map = read_map(&root.join(MAP))?;
    let catalog = read_catalog(&root.join(OPENRPC))?;
    let typed = read_typed(&root.join(ALLOWLIST))?;

    let mut found: BTreeMap<(Kind, String), Facts> = BTreeMap::new();
    for unit in scan_app(&repo.join("apps/desktop/src/app"))? {
        found.insert((Kind::App, unit), String::new());
    }
    for plugin in list_dirs(&repo.join("plugins"))? {
        found.insert((Kind::Plugin, plugin), String::new());
    }
    for (family, methods) in &catalog.families {
        let typed_here = typed.methods.iter().filter(|m| m.split('.').next() == Some(family.as_str())).count();
        let facts = format!("{methods} method(s), {typed_here} typed");
        found.insert((Kind::Method, family.clone()), facts);
    }
    for request in &catalog.requests {
        let facts = if typed.requests.contains(request) { "typed" } else { "untyped" };
        found.insert((Kind::Request, request.clone()), facts.to_owned());
    }
    for (router, routes) in scan_routers(&repo.join("hermes_cli/web_routers"))? {
        found.insert((Kind::Rest, router), format!("{routes} route(s)"));
    }

    let mut problems = Vec::new();
    let mut rows: BTreeMap<Kind, Vec<(String, Facts, &Entry)>> = BTreeMap::new();
    let mut unreviewed: Vec<(Kind, String)> = Vec::new();
    for ((kind, key), facts) in &found {
        match map.get(&(*kind, key.clone())) {
            Some(entry) => rows.entry(*kind).or_default().push((key.clone(), facts.clone(), entry)),
            None => {
                problems.push(format!("not reviewed: {} {key}", kind.word()));
                unreviewed.push((*kind, key.clone()));
            }
        }
    }
    for (kind, key) in map.keys() {
        if !found.contains_key(&(*kind, key.clone())) {
            problems.push(format!("stale line (the area is gone): {} {key}", kind.word()));
        }
    }
    Ok(Ledger { text: render(&rows, &unreviewed), problems })
}

// ── the map ─────────────────────────────────────────────────────────────────────────────────

fn read_map(path: &Path) -> Result<BTreeMap<(Kind, String), Entry>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {MAP}: {e}"))?;
    let mut map = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = |why: String| format!("{MAP}:{}: {why}", n + 1);
        let mut parts = line.splitn(3, '|').map(str::trim);
        let (head, status, note) = (parts.next().unwrap_or(""), parts.next(), parts.next().unwrap_or(""));
        let (kind, key) =
            head.split_once(' ').ok_or_else(|| at("expected `<kind> <key> | <status> | <note>`".into()))?;
        let kind = Kind::parse(kind).ok_or_else(|| at(format!("unknown kind {kind:?}")))?;
        let status = status.ok_or_else(|| at("no status".into()))?;
        let status = Status::parse(status).map_err(at)?;
        let entry = Entry { status, note: note.trim().to_owned() };
        if map.insert((kind, key.trim().to_owned()), entry).is_some() {
            return Err(at(format!("{} {key} twice", kind.word())));
        }
    }
    Ok(map)
}

// ── the scans ───────────────────────────────────────────────────────────────────────────────

fn list_dirs(dir: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in read_dir(dir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() && !name.starts_with(['_', '.']) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn read_dir(dir: &Path) -> Result<Vec<std::fs::DirEntry>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    Ok(entries.filter_map(Result::ok).collect())
}

/// A source file's name without its extension; `None` for tests and anything that is not source.
fn source_stem(name: &str) -> Option<&str> {
    if name.contains(".test.") {
        return None;
    }
    name.strip_suffix(".tsx").or_else(|| name.strip_suffix(".ts"))
}

/// The first word of a file's stem (`config-field` → `config`, `model-settings.extra` → `model`).
fn first_word(stem: &str) -> &str {
    stem.split(['-', '.']).next().unwrap_or(stem)
}

fn scan_app(dir: &Path) -> Result<BTreeSet<String>, String> {
    let mut units = BTreeSet::new();
    for entry in read_dir(dir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if path.is_dir() {
            if SPLIT.contains(&name.as_str()) {
                for inner in read_dir(&path)? {
                    let inner_name = inner.file_name().to_string_lossy().into_owned();
                    if inner.path().is_dir() {
                        units.insert(format!("{name}/{inner_name}"));
                    } else if let Some(stem) = source_stem(&inner_name) {
                        units.insert(format!("{name}/{}", first_word(stem)));
                    }
                }
            } else {
                units.insert(name);
            }
        } else if let Some(stem) = source_stem(&name) {
            units.insert(stem.to_owned());
        }
    }
    Ok(units)
}

struct Catalog {
    /// Family → how many methods.
    families: BTreeMap<String, usize>,
    requests: BTreeSet<String>,
}

fn read_catalog(path: &Path) -> Result<Catalog, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read the OpenRPC catalog: {e}"))?;
    let doc: Value = serde_json::from_str(&text).map_err(|e| format!("the OpenRPC catalog is not JSON: {e}"))?;
    let names = |key: &str| -> Vec<String> {
        doc[key]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m["name"].as_str().map(str::to_owned)).collect())
            .unwrap_or_default()
    };
    let mut families = BTreeMap::new();
    for method in names("methods") {
        let family = method.split('.').next().unwrap_or(&method).to_owned();
        *families.entry(family).or_insert(0) += 1;
    }
    Ok(Catalog { families, requests: names("x-server-requests").into_iter().collect() })
}

struct Typed {
    methods: BTreeSet<String>,
    requests: BTreeSet<String>,
}

fn read_typed(path: &Path) -> Result<Typed, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {ALLOWLIST}: {e}"))?;
    let mut typed = Typed { methods: BTreeSet::new(), requests: BTreeSet::new() };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        match line.split_once(' ') {
            Some(("canonical" | "legacy", name)) => {
                typed.methods.insert(name.trim().to_owned());
            }
            Some(("server-request", name)) => {
                typed.requests.insert(name.trim().to_owned());
            }
            _ => {}
        }
    }
    Ok(typed)
}

/// Each router file and how many routes it declares (`@router.get(` and the like).
fn scan_routers(dir: &Path) -> Result<BTreeMap<String, usize>, String> {
    const VERBS: [&str; 5] = ["get", "post", "put", "patch", "delete"];
    let mut routers = BTreeMap::new();
    for entry in read_dir(dir)? {
        let path: PathBuf = entry.path();
        let Some(stem) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".py")) else {
            continue;
        };
        if stem.starts_with('_') {
            continue;
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let routes = text
            .lines()
            .filter(|l| {
                l.trim_start()
                    .strip_prefix("@router.")
                    .is_some_and(|rest| VERBS.iter().any(|v| rest.starts_with(&format!("{v}("))))
            })
            .count();
        routers.insert(stem.to_owned(), routes);
    }
    Ok(routers)
}

// ── the document ────────────────────────────────────────────────────────────────────────────

fn render(rows: &BTreeMap<Kind, Vec<(String, Facts, &Entry)>>, unreviewed: &[(Kind, String)]) -> String {
    let mut out = String::new();
    out.push_str(
        "# Buku paritas Hermes Rune\n\n\
         <!-- @generated by `cargo xtask parity-ledger` from the repository and contract/parity-map.txt; \
         do not edit. A decision is changed in the map. -->\n\n\
         Apa yang ditawarkan app Electron (`apps/desktop`), plugin bawaan, dan gateway, dan di mana tiap area \
         berdiri di klien Rune (rencana §4.1). Pemindaian menemukan area; keputusan tiap area ada di \
         `contract/parity-map.txt`. Area baru di upstream tidak punya baris di sana, jadi `cargo xtask \
         parity-ledger --check` (CI: workflow `desktop-rune-ledger`) gagal sampai ada yang memutuskan.\n\n\
         Pemetaan awal dibuat 2026-12-01 oleh agen: pemilik fork meninjaunya.\n\n",
    );

    out.push_str("## Ringkasan\n\n| Jenis |");
    for class in CLASSES {
        out.push_str(&format!(" {class} |"));
    }
    out.push_str(" Total |\n|---|");
    out.push_str(&"---:|".repeat(CLASSES.len() + 1));
    out.push('\n');
    for kind in Kind::ALL {
        let list = rows.get(&kind).map(Vec::as_slice).unwrap_or_default();
        out.push_str(&format!("| {} |", kind.title()));
        for class in CLASSES {
            out.push_str(&format!(" {} |", list.iter().filter(|(_, _, e)| e.status.class() == class).count()));
        }
        out.push_str(&format!(" {} |\n", list.len()));
    }
    out.push('\n');

    render_prompts(&mut out, rows);

    if !unreviewed.is_empty() {
        out.push_str("## Belum ditinjau\n\nArea yang ditemukan pemindaian tetapi belum punya baris di peta:\n\n");
        for (kind, key) in unreviewed {
            out.push_str(&format!("- {} `{key}`\n", kind.word()));
        }
        out.push('\n');
    }

    for kind in Kind::ALL {
        let Some(list) = rows.get(&kind) else { continue };
        out.push_str(&format!("## {}\n\n| Area | Status | Pemindaian | Catatan |\n|---|---|---|---|\n", kind.title()));
        for (key, facts, entry) in list {
            let note = entry.note.replace('|', "\\|");
            out.push_str(&format!("| `{key}` | {} | {facts} | {note} |\n", entry.status.label()));
        }
        out.push('\n');
    }
    out
}

/// Which areas each prompt of Fase 2b answers for, and what stays on the Webapp.
fn render_prompts(out: &mut String, rows: &BTreeMap<Kind, Vec<(String, Facts, &Entry)>>) {
    let mut by_prompt: BTreeMap<u8, Vec<String>> = BTreeMap::new();
    let mut webapp: Vec<String> = Vec::new();
    for (kind, list) in rows {
        for (key, _, entry) in list {
            match &entry.status {
                Status::Phase { phase, prompt: Some(n) } if phase == "2b" => {
                    by_prompt.entry(*n).or_default().push(format!("{} `{key}`", kind.word()));
                }
                Status::Done { phase, prompt: Some(n) } if phase == "2b" => {
                    by_prompt.entry(*n).or_default().push(format!("{} `{key}` (selesai)", kind.word()));
                }
                Status::Out if matches!(kind, Kind::App | Kind::Rest) => {
                    webapp.push(format!("{} `{key}`", kind.word()))
                }
                _ => {}
            }
        }
    }
    out.push_str("## Fase 2b per prompt\n\n| Prompt | Area |\n|---|---|\n");
    for n in 1..=13u8 {
        let areas = by_prompt.get(&n).map_or_else(|| "(tanpa area di buku ini)".to_owned(), |a| a.join(", "));
        out.push_str(&format!("| {n} | {areas} |\n"));
    }
    out.push_str(
        "\nArea Electron dan REST yang sengaja di luar cakupan klien Rune. Yang punya halaman di Webapp tetap dijangkau \
         lewat tombol \"Buka Settings\", dan hanya untuk area ini: ",
    );
    out.push_str(&webapp.join(", "));
    out.push_str("\n\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_parse_and_say_what_they_are() {
        assert_eq!(Status::parse("done 2a"), Ok(Status::Done { phase: "2a".into(), prompt: None }));
        assert_eq!(Status::parse("done 2b P1"), Ok(Status::Done { phase: "2b".into(), prompt: Some(1) }));
        assert_eq!(Status::parse("phase 3"), Ok(Status::Phase { phase: "3".into(), prompt: None }));
        assert_eq!(Status::parse("phase 2b P6"), Ok(Status::Phase { phase: "2b".into(), prompt: Some(6) }));
        assert_eq!(Status::parse("out"), Ok(Status::Out));
        assert_eq!(Status::parse("unscheduled"), Ok(Status::Unscheduled));
        assert_eq!(Status::parse("server"), Ok(Status::Server));
        for bad in
            ["", "soon", "phase", "phase 2b P0", "phase 2b P14", "phase 2b Q3", "out of scope", "done", "done 2b P99"]
        {
            assert!(Status::parse(bad).is_err(), "{bad:?} must not parse");
        }
        assert_eq!(Status::parse("phase 2b P6").expect("parses").label(), "Fase 2b · Prompt 6");
    }

    #[test]
    fn app_units_skip_tests_and_split_only_the_big_pages() {
        let dir = std::env::temp_dir().join(format!("parity-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for file in [
            "routes.ts",
            "routes.test.ts",
            "open-session.tsx",
            "open-session.test.ts",
            "chat/index.tsx",
            "chat/session-tile.tsx",
            "chat/right-rail/list.tsx",
            "hooks/use-thing.ts",
            "settings/config-field.tsx",
            "settings/config-settings.tsx",
            "settings/config-settings.test.tsx",
            "settings/model-settings.tsx",
            "settings/delegation/row.tsx",
            "capabilities/index.tsx",
            "capabilities/mcp/list.tsx",
            "capabilities/scope-selector.tsx",
        ] {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            std::fs::write(path, "").expect("file");
        }
        std::fs::write(dir.join("styles.css"), "").expect("css");
        let units: Vec<String> = scan_app(&dir).expect("scans").into_iter().collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            units,
            [
                "capabilities/index",
                "capabilities/mcp",
                "capabilities/scope",
                "chat/index",
                "chat/right-rail",
                "chat/session",
                "hooks",
                "open-session",
                "routes",
                "settings/config",
                "settings/delegation",
                "settings/model"
            ]
        );
    }

    #[test]
    fn the_map_refuses_what_it_cannot_decide_on() {
        let dir = std::env::temp_dir().join(format!("parity-map-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let read = |text: &str| {
            let path = dir.join("map.txt");
            std::fs::write(&path, text).expect("map");
            read_map(&path)
        };
        let ok = read("# c\n\napp routes | phase 2b P3 | Routes.\nrest status | done 2b | \n").expect("reads");
        assert_eq!(ok.len(), 2);
        assert_eq!(ok[&(Kind::App, "routes".into())].note, "Routes.");
        for bad in [
            "app routes | soon | x",
            "app routes",
            "appx routes | out | x",
            "routes | out | x",
            "app routes | out | x\napp routes | out | y",
        ] {
            assert!(read(bad).is_err(), "{bad:?} must be refused");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
