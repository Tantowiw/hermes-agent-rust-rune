//! `cargo xtask parity-ledger [--check]`: `PARITY.md`, the ledger of what the Electron app, the
//! bundled plugins and the gateway offer and where each piece stands in this client (plan §4.1).
//!
//! The scan finds the areas; `contract/parity-map.txt` holds the decision about each. A new area
//! upstream has no line in the map, so the ledger lists it under "Not reviewed" and the command
//! fails until someone decides: that is how an area is never missed when upstream moves. The same
//! goes for a map line whose area is gone, and for any area that grew (its file or route count is
//! shown, so growth makes the committed ledger stale and gets looked at).
//!
//! Scans (the repository root is two levels above this workspace):
//!
//! - `app`: `apps/desktop/src/app`, one unit per directory or source file; `settings`,
//!   `capabilities`, `chat`, `shell` and `right-sidebar` (where Fase 2b builds pages or finishes
//!   2a's) are split one level deeper, by sub-directory or by the first word of a file's name,
//!   because one line for 30k lines of Settings decides nothing;
//! - `plugin`: the plugins bundled with the app (`apps/desktop/src/plugins`, plan D2), the big
//!   `hermes-bots` split like the pages above;
//! - `server-plugin`: the directories of the Python `plugins/`;
//! - `method`: the families (the name before the first `.`) of the gateway's OpenRPC catalog,
//!   legacy methods and canonical ones together, with how many methods each has and how many of
//!   them `contract/allowlist.txt` types;
//! - `event`: the families of the catalog's notifications, the same way;
//! - `request`: the server requests of that catalog;
//! - `rest`: the routers of `hermes_cli/web_routers` (a file, or a package), with their routes.
//!
//! Nothing in the output depends on a clock or a commit, and nothing untracked that git ignores
//! (`__pycache__`) changes it, so a re-run on an unchanged tree is byte-identical and `--check`
//! can compare it.

use crate::portable::workspace_root;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;

const MAP: &str = "contract/parity-map.txt";
const OUTPUT: &str = "PARITY.md";
const OPENRPC: &str = "../shared/src/gateway-contract.openrpc.json";
const ALLOWLIST: &str = "contract/allowlist.txt";
/// The directories of `apps/desktop/src/app` split one level deeper.
const SPLIT_APP: &[&str] = &["settings", "capabilities", "chat", "shell", "right-sidebar"];
/// The bundled plugins split one level deeper.
const SPLIT_PLUGINS: &[&str] = &["hermes-bots"];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    App,
    Plugin,
    ServerPlugin,
    Method,
    Event,
    Request,
    Rest,
}

impl Kind {
    const ALL: [Kind; 7] =
        [Kind::App, Kind::Plugin, Kind::ServerPlugin, Kind::Method, Kind::Event, Kind::Request, Kind::Rest];

    fn parse(word: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.word() == word)
    }

    fn word(self) -> &'static str {
        match self {
            Kind::App => "app",
            Kind::Plugin => "plugin",
            Kind::ServerPlugin => "server-plugin",
            Kind::Method => "method",
            Kind::Event => "event",
            Kind::Request => "request",
            Kind::Rest => "rest",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Kind::App => "Electron app (`apps/desktop/src/app`)",
            Kind::Plugin => "Plugins bundled with the app (`apps/desktop/src/plugins`)",
            Kind::ServerPlugin => "Server plugins (`plugins/`)",
            Kind::Method => "Gateway method families (OpenRPC)",
            Kind::Event => "Gateway event families (OpenRPC notifications)",
            Kind::Request => "Server requests",
            Kind::Rest => "REST routers (`hermes_cli/web_routers`)",
        }
    }
}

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
    if let Some(unknown) = args.iter().find(|a| *a != "--check") {
        eprintln!("parity-ledger: unknown argument {unknown:?} (usage: cargo xtask parity-ledger [--check])");
        return ExitCode::from(2);
    }
    let check = !args.is_empty();
    let root = workspace_root();
    let ledger = match build(&root) {
        Ok(ledger) => ledger,
        Err(e) => {
            eprintln!("parity-ledger: {e}");
            return ExitCode::FAILURE;
        }
    };
    if check {
        let failures = verdict(&root, &ledger);
        if failures.is_empty() {
            println!("parity-ledger: ok ({OUTPUT} matches the scan and {MAP})");
            return ExitCode::SUCCESS;
        }
        println!("parity-ledger: FAILED:");
        for line in failures {
            println!("  {line}");
        }
        return ExitCode::FAILURE;
    }
    if let Err(e) = std::fs::write(root.join(OUTPUT), &ledger.text) {
        eprintln!("cannot write {OUTPUT}: {e}");
        return ExitCode::FAILURE;
    }
    println!("wrote {OUTPUT}");
    if ledger.problems.is_empty() {
        return ExitCode::SUCCESS;
    }
    println!("parity-ledger: FAILED: {MAP} needs a decision:");
    for p in &ledger.problems {
        println!("  {p}");
    }
    ExitCode::FAILURE
}

/// Why `--check` fails (nothing when it passes): a decision the map lacks, or a committed
/// `PARITY.md` that is not what the scan and the map produce.
fn verdict(root: &Path, ledger: &Ledger) -> Vec<String> {
    let mut failures: Vec<String> = ledger.problems.clone();
    // A Windows checkout with core.autocrlf may hold CRLF; compare line content only.
    let committed = std::fs::read_to_string(root.join(OUTPUT)).unwrap_or_default().replace("\r\n", "\n");
    if committed != ledger.text {
        let line = committed.lines().zip(ledger.text.lines()).position(|(a, b)| a != b);
        let line = line.unwrap_or_else(|| committed.lines().count().min(ledger.text.lines().count()));
        failures.push(format!("{OUTPUT} is stale; run `cargo xtask parity-ledger` and commit the result"));
        failures.push(format!("first difference at line {}:", line + 1));
        failures.push(format!("committed: {}", committed.lines().nth(line).unwrap_or("<end of file>")));
        failures.push(format!("generated: {}", ledger.text.lines().nth(line).unwrap_or("<end of file>")));
    }
    failures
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
    for (unit, files) in scan_tree(&repo.join("apps/desktop/src/app"), SPLIT_APP)? {
        found.insert((Kind::App, unit), format!("{files} file(s)"));
    }
    for (unit, files) in scan_tree(&repo.join("apps/desktop/src/plugins"), SPLIT_PLUGINS)? {
        found.insert((Kind::Plugin, unit), format!("{files} file(s)"));
    }
    for plugin in list_dirs(&repo.join("plugins"))? {
        found.insert((Kind::ServerPlugin, plugin), String::new());
    }
    for (family, methods) in &catalog.methods {
        let typed_here = typed.methods.iter().filter(|m| family_of(m) == family).count();
        found.insert((Kind::Method, family.clone()), format!("{methods} method(s), {typed_here} typed"));
    }
    for (family, events) in &catalog.events {
        let typed_here = typed.events.iter().filter(|e| family_of(e) == family).count();
        found.insert((Kind::Event, family.clone()), format!("{events} event(s), {typed_here} typed"));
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

/// The family of a method or event name: what comes before the first `.`.
fn family_of(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

fn read_map(path: &Path) -> Result<BTreeMap<(Kind, String), Entry>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {MAP}: {e}"))?;
    let text = text.trim_start_matches('\u{feff}');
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

// ── the scans ───────────────────────────────────────────────────────────────────────────────

fn read_dir(dir: &Path) -> Result<Vec<std::fs::DirEntry>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    Ok(entries)
}

/// A file git would never track in a source tree: what an interpreter leaves behind.
fn is_leftover(name: &str) -> bool {
    name == "__pycache__" || name.starts_with('.') || name.ends_with(".pyc")
}

/// How many files of `dir` are source (recursively; leftovers and tests are not).
fn count_files(dir: &Path, source: fn(&str) -> bool) -> Result<usize, String> {
    let mut n = 0;
    for entry in read_dir(dir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_leftover(&name) || name == "__tests__" {
            continue;
        }
        if entry.path().is_dir() {
            n += count_files(&entry.path(), source)?;
        } else if source(&name) {
            n += 1;
        }
    }
    Ok(n)
}

/// A file of any kind the tree holds (for a directory that is an area only if it holds one).
fn has_files(dir: &Path) -> Result<bool, String> {
    count_files(dir, |_| true).map(|n| n > 0)
}

fn list_dirs(dir: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in read_dir(dir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() && !name.starts_with('_') && !is_leftover(&name) && has_files(&entry.path())? {
            names.push(name);
        }
    }
    Ok(names)
}

/// A TypeScript or JavaScript source file's name without its extension; `None` for tests, test
/// helpers and anything that is not source.
fn source_stem(name: &str) -> Option<&str> {
    if name.contains(".test.") || name.contains(".spec.") || name.starts_with("test-utils") {
        return None;
    }
    ["tsx", "ts", "jsx", "js", "mjs"].iter().find_map(|ext| name.strip_suffix(&format!(".{ext}")))
}

fn is_source(name: &str) -> bool {
    source_stem(name).is_some()
}

/// The first word of a file's stem (`config-field` → `config`, `model-settings.extra` → `model`).
fn first_word(stem: &str) -> &str {
    stem.split(['-', '.']).next().unwrap_or(stem)
}

/// The areas under `dir` and how many source files each holds: one per directory or source file,
/// the directories named in `split` one level deeper (a sub-directory, or the first word of a
/// file's name). A directory with no source file is no area.
fn scan_tree(dir: &Path, split: &[&str]) -> Result<BTreeMap<String, usize>, String> {
    let mut units: BTreeMap<String, usize> = BTreeMap::new();
    for entry in read_dir(dir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if is_leftover(&name) || name == "__tests__" {
            continue;
        }
        if path.is_dir() {
            if split.contains(&name.as_str()) {
                for inner in read_dir(&path)? {
                    let inner_name = inner.file_name().to_string_lossy().into_owned();
                    if is_leftover(&inner_name) || inner_name == "__tests__" {
                        continue;
                    }
                    if inner.path().is_dir() {
                        let n = count_files(&inner.path(), is_source)?;
                        if n > 0 {
                            *units.entry(format!("{name}/{inner_name}")).or_default() += n;
                        }
                    } else if let Some(stem) = source_stem(&inner_name) {
                        *units.entry(format!("{name}/{}", first_word(stem))).or_default() += 1;
                    }
                }
            } else {
                let n = count_files(&path, is_source)?;
                if n > 0 {
                    units.insert(name, n);
                }
            }
        } else if let Some(stem) = source_stem(&name) {
            units.insert(stem.to_owned(), 1);
        }
    }
    Ok(units)
}

struct Catalog {
    /// Family → how many methods (legacy and canonical together: a name in both counts once).
    methods: BTreeMap<String, usize>,
    /// Family → how many events.
    events: BTreeMap<String, usize>,
    requests: BTreeSet<String>,
}

fn read_catalog(path: &Path) -> Result<Catalog, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read the OpenRPC catalog: {e}"))?;
    let doc: Value = serde_json::from_str(&text).map_err(|e| format!("the OpenRPC catalog is not JSON: {e}"))?;
    let names = |key: &str| -> BTreeSet<String> {
        doc[key]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m["name"].as_str().map(str::to_owned)).collect())
            .unwrap_or_default()
    };
    let families = |names: BTreeSet<String>| {
        let mut families: BTreeMap<String, usize> = BTreeMap::new();
        for name in &names {
            *families.entry(family_of(name).to_owned()).or_insert(0) += 1;
        }
        families
    };
    // The session authority's methods are a second catalog beside `methods`: both are the gateway's.
    let methods: BTreeSet<String> = names("methods").union(&names("x-canonical-methods")).cloned().collect();
    Ok(Catalog {
        methods: families(methods),
        events: families(names("x-notifications")),
        requests: names("x-server-requests"),
    })
}

struct Typed {
    methods: BTreeSet<String>,
    events: BTreeSet<String>,
    requests: BTreeSet<String>,
}

fn read_typed(path: &Path) -> Result<Typed, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {ALLOWLIST}: {e}"))?;
    let mut typed = Typed { methods: BTreeSet::new(), events: BTreeSet::new(), requests: BTreeSet::new() };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let Some((kind, name)) = line.split_once(' ') else { continue };
        let set = match kind {
            // A name typed in both namespaces is one method.
            "canonical" | "legacy" => &mut typed.methods,
            "event" => &mut typed.events,
            "server-request" => &mut typed.requests,
            _ => continue,
        };
        set.insert(name.trim().to_owned());
    }
    Ok(typed)
}

/// Whether a line declares a route: `@<router>.get(`, `.post(`, `.put(`, `.patch(`, `.delete(`,
/// `.head(`, `.options(`, `.api_route(` or `.websocket(`, on whatever the router variable is called
/// (`@router`, `@sessions_router`, `@app`).
fn is_route(line: &str) -> bool {
    const VERBS: [&str; 8] = ["get", "post", "put", "patch", "delete", "head", "options", "api_route"];
    let Some(rest) = line.trim_start().strip_prefix('@') else { return false };
    let Some((variable, call)) = rest.split_once('.') else { return false };
    let variable_ok = !variable.is_empty() && variable.chars().all(|c| c.is_alphanumeric() || c == '_');
    variable_ok && (call.starts_with("websocket(") || VERBS.iter().any(|v| call.starts_with(&format!("{v}("))))
}

fn routes_in(path: &Path) -> Result<usize, String> {
    let mut n = 0;
    for entry in read_dir(path)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_leftover(&name) {
            continue;
        }
        let p = entry.path();
        if p.is_dir() {
            n += routes_in(&p)?;
        } else if name.ends_with(".py") {
            let text = std::fs::read_to_string(&p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
            n += text.lines().filter(|l| is_route(l)).count();
        }
    }
    Ok(n)
}

/// Each router (a `.py` file, or a package directory) and how many routes it declares.
fn scan_routers(dir: &Path) -> Result<BTreeMap<String, usize>, String> {
    let mut routers = BTreeMap::new();
    for entry in read_dir(dir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if name.starts_with('_') || is_leftover(&name) {
            continue;
        }
        if path.is_dir() {
            if has_files(&path)? {
                routers.insert(name, routes_in(&path)?);
            }
        } else if let Some(stem) = name.strip_suffix(".py") {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            routers.insert(stem.to_owned(), text.lines().filter(|l| is_route(l)).count());
        }
    }
    Ok(routers)
}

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

    fn touch(dir: &Path, files: &[&str]) {
        for file in files {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            std::fs::write(path, "").expect("file");
        }
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("parity-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn app_units_skip_tests_and_split_only_the_big_pages_and_count_their_files() {
        let dir = temp("app");
        touch(
            &dir,
            &[
                "routes.ts",
                "routes.test.ts",
                "open-session.tsx",
                "open-session.test.ts",
                "styles.css",
                "legacy.spec.ts",
                "__tests__/a.ts",
                "chat/index.tsx",
                "chat/session-tile.tsx",
                "chat/session-tile.test.tsx",
                "chat/session-drag.ts",
                "chat/right-rail/list.tsx",
                "chat/right-rail/more.jsx",
                "chat/empty/readme.md",
                "hooks/use-thing.ts",
                "hooks/__pycache__/x.pyc",
                "settings/config-field.tsx",
                "settings/config-settings.tsx",
                "settings/config-settings.test.tsx",
                "settings/test-utils.ts",
                "settings/model-settings.tsx",
                "settings/delegation/row.tsx",
                "capabilities/index.tsx",
                "capabilities/mcp/list.tsx",
                "capabilities/scope-selector.tsx",
            ],
        );
        let units = scan_tree(&dir, SPLIT_APP).expect("scans");
        let _ = std::fs::remove_dir_all(&dir);
        let units: Vec<(&str, usize)> = units.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        assert_eq!(
            units,
            [
                ("capabilities/index", 1),
                ("capabilities/mcp", 1),
                ("capabilities/scope", 1),
                ("chat/index", 1),
                ("chat/right-rail", 2),
                ("chat/session", 2),
                ("hooks", 1),
                ("open-session", 1),
                ("routes", 1),
                ("settings/config", 2),
                ("settings/delegation", 1),
                ("settings/model", 1),
            ],
            "no test, helper, stylesheet, leftover or empty directory is an area; the counts are the source files"
        );
    }

    #[test]
    fn a_route_is_found_on_whatever_the_router_is_called() {
        for line in [
            "@router.get(\"/api/a\")",
            "    @sessions_router.post(\"/x\", status_code=201)",
            "@config_router.put(",
            "@router.api_route(\"/api/z\", methods=[\"GET\"])",
            "@router.websocket(\"/ws\")",
            "@router.head(\"/h\")",
            "@app.delete(\"/d\")",
        ] {
            assert!(is_route(line), "{line}");
        }
        for line in ["router.get(\"/api/a\")", "# @router.get(", "@router.dependencies(", "@staticmethod", "@property"]
        {
            assert!(!is_route(line) || line.starts_with("# "), "{line}");
        }
        assert!(!is_route("# @router.get(\"/x\")"));
    }

    /// A repository tree with one area of every kind, mapped, and the ledger committed.
    fn repository(name: &str) -> std::path::PathBuf {
        let repo = temp(name);
        touch(
            &repo,
            &[
                "apps/desktop/src/app/routes.ts",
                "apps/desktop/src/plugins/radio/index.ts",
                "plugins/browser/tool.py",
                "plugins/browser/__pycache__/tool.pyc",
                "hermes_cli/web_routers/status.py",
                "hermes_cli/web_routers/packaged/__init__.py",
                "apps/desktop-rune/contract/allowlist.txt",
            ],
        );
        std::fs::create_dir_all(repo.join("apps/shared/src")).expect("dirs");
        std::fs::write(
            repo.join("apps/shared/src/gateway-contract.openrpc.json"),
            r#"{"methods":[{"name":"session.list"}],"x-canonical-methods":[{"name":"runtime.describe"},{"name":"session.list"}],
               "x-notifications":[{"name":"gateway.ready"}],"x-server-requests":[{"name":"sudo"}]}"#,
        )
        .expect("catalog");
        std::fs::write(repo.join("hermes_cli/web_routers/status.py"), "@router.get(\"/api/status\")\n").expect("py");
        std::fs::write(repo.join("hermes_cli/web_routers/packaged/__init__.py"), "@sub_router.post(\"/p\")\n")
            .expect("py");
        std::fs::write(
            repo.join("apps/desktop-rune/contract/allowlist.txt"),
            "canonical runtime.describe\nlegacy session.list\nevent gateway.ready\n",
        )
        .expect("allowlist");
        write_map(&repo, &MAP_ALL);
        repo
    }

    const MAP_ALL: [&str; 8] = [
        "app routes | done 2a | x",
        "plugin radio | phase 3 | x",
        "server-plugin browser | server | x",
        "method runtime | done 1 | x",
        "method session | done 1 | x",
        "event gateway | done 1 | x",
        "request sudo | done 2a | x",
        "rest packaged | phase 2b P6 | x",
    ];

    fn write_map(repo: &Path, lines: &[&str]) {
        let mut all: Vec<&str> = lines.to_vec();
        if !lines.iter().any(|l| l.starts_with("rest status")) {
            all.push("rest status | phase 2b P4 | x");
        }
        std::fs::write(repo.join("apps/desktop-rune").join(MAP), all.join("\n")).expect("map");
    }

    fn root_of(repo: &Path) -> std::path::PathBuf {
        repo.join("apps/desktop-rune")
    }

    fn commit(repo: &Path) -> Ledger {
        let ledger = build(&root_of(repo)).expect("builds");
        std::fs::write(root_of(repo).join(OUTPUT), &ledger.text).expect("ledger");
        ledger
    }

    #[test]
    fn the_check_fails_for_what_nobody_decided_what_went_stale_and_what_grew() {
        let repo = repository("check");
        let root = root_of(&repo);
        // Everything mapped and committed: it passes, and a second run is byte-identical.
        let first = commit(&repo);
        assert!(first.problems.is_empty(), "{:?}", first.problems);
        assert!(verdict(&root, &first).is_empty(), "{:?}", verdict(&root, &first));
        assert_eq!(build(&root).expect("builds").text, first.text, "deterministic");
        // Both catalogs are one: `session.list` in each counts once, the canonical-only `runtime`
        // family and the events are on the ledger; a route on any router variable is counted.
        assert!(first.text.contains("| `runtime` | Selesai (Fase 1) | 1 method(s), 1 typed |"), "{}", first.text);
        assert!(first.text.contains("| `session` | Selesai (Fase 1) | 1 method(s), 1 typed |"), "{}", first.text);
        assert!(first.text.contains("| `gateway` | Selesai (Fase 1) | 1 event(s), 1 typed |"));
        assert!(first.text.contains("| `packaged` | Fase 2b · Prompt 6 | 1 route(s) |"));
        assert!(first.text.contains("| `browser` | Hanya server |"), "the pycache leftover is not an area");

        // A new area upstream with no decision: the check fails and names it.
        for (file, area) in [
            ("apps/desktop/src/app/new-page.tsx", "app new-page"),
            ("apps/desktop/src/plugins/zzz/index.ts", "plugin zzz"),
            ("plugins/ghost/tool.py", "server-plugin ghost"),
            ("hermes_cli/web_routers/extra.py", "rest extra"),
        ] {
            touch(&repo, &[file]);
            let ledger = build(&root).expect("builds");
            assert!(ledger.problems.iter().any(|p| p.contains(area)), "{area}: {:?}", ledger.problems);
            assert!(verdict(&root, &ledger).iter().any(|p| p.contains(area)), "{area}");
            std::fs::remove_file(repo.join(file)).expect("removed");
            let _ = std::fs::remove_dir(repo.join(file).parent().expect("dir"));
        }
        // New in the catalogs: a canonical-only family, a notification, a server request.
        let catalog = repo.join("apps/shared/src/gateway-contract.openrpc.json");
        let original = std::fs::read_to_string(&catalog).expect("catalog");
        for (extra, area) in [
            (r#""x-canonical-methods":[{"name":"zzz.new"},"#, "method zzz"),
            (r#""x-notifications":[{"name":"zzz.happened"},"#, "event zzz"),
            (r#""x-server-requests":[{"name":"zzz_ask"},"#, "request zzz_ask"),
        ] {
            let key = extra.split(':').next().expect("key");
            std::fs::write(&catalog, original.replacen(&format!("{key}:["), extra, 1)).expect("catalog");
            let ledger = build(&root).expect("builds");
            assert!(ledger.problems.iter().any(|p| p.contains(area)), "{area}: {:?}", ledger.problems);
        }
        std::fs::write(&catalog, &original).expect("catalog");

        // A map line whose area is gone.
        let mut lines = MAP_ALL.to_vec();
        lines.push("app vanished | out | x");
        write_map(&repo, &lines);
        let ledger = build(&root).expect("builds");
        assert!(ledger.problems.iter().any(|p| p.contains("stale line") && p.contains("app vanished")));
        write_map(&repo, &MAP_ALL);

        // An area that grew: the file count is on the ledger, so the committed one is stale.
        touch(&repo, &["apps/desktop/src/app/routes/more.ts"]);
        std::fs::remove_file(repo.join("apps/desktop/src/app/routes.ts")).expect("removed");
        let grown = build(&root).expect("builds");
        touch(&repo, &["apps/desktop/src/app/routes/another.ts"]);
        let grown_again = build(&root).expect("builds");
        assert_ne!(grown.text, grown_again.text, "a new file in an area changes the ledger");
        assert!(verdict(&root, &grown_again).iter().any(|p| p.contains("stale")), "a hand-kept ledger is stale");

        let _ = std::fs::remove_dir_all(&repo);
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
