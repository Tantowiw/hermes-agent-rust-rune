//! Which Hermes home this client runs against, as pure rules (no IO, no process environment).
//!
//! The reference is Electron's `resolveDesktopHermesHome` / `normalizeHermesHomeRoot` /
//! `platformDefaultHermesHome` (`apps/desktop/electron/data-paths.mjs`), with the Python twin
//! `hermes_constants.get_hermes_home` / `_platform_default_hermes_home`. In order:
//!
//! 1. `HERMES_HOME`, when set and not blank: its root (a home inside `<root>/profiles/` names
//!    `<root>`). `~` and `$VAR` / `${VAR}` (and `%VAR%` on Windows) are expanded first, as the
//!    Python CLI does; Electron skips that step and would resolve `~/x` against its working
//!    directory, a path the CLI it starts never uses.
//! 2. `HERMES_DESKTOP_USER_DATA_DIR`: `<dir>/hermes-home` (fresh-install rehearsals never touch
//!    the real home).
//! 3. Windows, `HERMES_HOME` unset (an empty value opts out): the user's `HKCU\Environment`
//!    value. Explorer hands GUI apps the environment captured at login, so a `setx` made later
//!    is only visible there.
//! 4. The platform default: `%LOCALAPPDATA%\hermes` on Windows, `~/.hermes` elsewhere, plus the
//!    literal `HERMES_DATA_DIR_SUFFIX`. On Windows without a suffix, a legacy `~\.hermes` is used
//!    while the default directory does not exist yet.
//!
//! Paths are strings in an explicit [`PathStyle`], so the Windows rules run (and are tested) on
//! any host. The driver supplies the facts: variables, the user's home, the working directory,
//! the registry value and whether a directory exists.

/// Which path syntax to apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathStyle {
    Posix,
    Windows,
}

impl PathStyle {
    /// The style of the platform this code was compiled for.
    pub const fn host() -> PathStyle {
        if cfg!(windows) { PathStyle::Windows } else { PathStyle::Posix }
    }

    const fn sep(self) -> char {
        match self {
            PathStyle::Posix => '/',
            PathStyle::Windows => '\\',
        }
    }

    fn is_sep(self, c: char) -> bool {
        c == '/' || (self == PathStyle::Windows && c == '\\')
    }

    /// `a` joined with `b` (`path.join` without the normalization of `..`).
    pub fn join(self, a: &str, b: &str) -> String {
        if a.is_empty() {
            return b.to_owned();
        }
        if a.ends_with(|c| self.is_sep(c)) { format!("{a}{b}") } else { format!("{a}{}{b}", self.sep()) }
    }

    /// The last component of a resolved path.
    pub fn basename(self, path: &str) -> &str {
        let trimmed = path.trim_end_matches(|c| self.is_sep(c));
        trimmed.rsplit(|c| self.is_sep(c)).next().unwrap_or(trimmed)
    }

    /// Everything before the last component of a resolved path (the root stays the root).
    pub fn dirname(self, path: &str) -> String {
        let (prefix, parts) = self.split_resolved(path);
        match parts.split_last() {
            Some((_, rest)) => self.assemble(&prefix, rest),
            None => prefix,
        }
    }

    /// `path` made absolute against `cwd` with `.`, `..`, repeated and trailing separators
    /// folded away, as Node's `path.resolve` does. `cwd` must itself be absolute.
    pub fn resolve(self, cwd: &str, path: &str) -> String {
        match self {
            PathStyle::Posix => {
                let joined = if path.starts_with('/') { path.to_owned() } else { format!("{cwd}/{path}") };
                let (prefix, parts) = self.split_resolved(&joined);
                self.assemble(&prefix, &parts)
            }
            PathStyle::Windows => {
                let path = path.replace('/', "\\");
                let cwd = cwd.replace('/', "\\");
                let joined = match windows_root(&path) {
                    WinRoot::Full(_) => path,
                    // `\x`: rooted on the working directory's drive.
                    WinRoot::Rooted => format!("{}{path}", windows_drive(&cwd).unwrap_or_default()),
                    // `C:x`: relative to that drive; this client only knows the working
                    // directory of its own drive.
                    WinRoot::DriveRelative(drive) => {
                        let rest = &path[2..];
                        if windows_drive(&cwd).is_some_and(|d| d.eq_ignore_ascii_case(&drive)) {
                            format!("{cwd}\\{rest}")
                        } else {
                            format!("{drive}\\{rest}")
                        }
                    }
                    WinRoot::Relative => format!("{cwd}\\{path}"),
                };
                let (prefix, parts) = self.split_resolved(&joined);
                self.assemble(&prefix, &parts)
            }
        }
    }

    /// The root prefix (`/`, `C:\`, `\\server\share\`) and the normal components of an absolute
    /// path, with `.` and `..` applied.
    fn split_resolved(self, path: &str) -> (String, Vec<String>) {
        let (prefix, rest) = match self {
            PathStyle::Posix => ("/".to_owned(), path.trim_start_matches('/')),
            PathStyle::Windows => match windows_root(path) {
                WinRoot::Full(len) => {
                    let mut p: String = path[..len].replace('/', "\\");
                    if !p.ends_with('\\') {
                        p.push('\\');
                    }
                    (p, &path[len..])
                }
                _ => ("\\".to_owned(), path.trim_start_matches(['\\', '/'])),
            },
        };
        let mut parts: Vec<String> = Vec::new();
        for part in rest.split(|c| self.is_sep(c)) {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other.to_owned()),
            }
        }
        (prefix, parts)
    }

    fn assemble(self, prefix: &str, parts: &[String]) -> String {
        let body = parts.join(&self.sep().to_string());
        if body.is_empty() {
            // Node keeps `C:\` and `\\server\share\` but folds a bare posix root to `/`.
            return prefix.to_owned();
        }
        format!("{prefix}{body}")
    }
}

enum WinRoot {
    /// Byte length of a drive (`C:\`) or UNC (`\\server\share`) root.
    Full(usize),
    /// `\x`: no drive.
    Rooted,
    /// `C:x`.
    DriveRelative(String),
    Relative,
}

fn windows_root(path: &str) -> WinRoot {
    let b = path.as_bytes();
    let sep = |c: u8| c == b'\\' || c == b'/';
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        let drive = path[..2].to_owned();
        return if b.len() >= 3 && sep(b[2]) { WinRoot::Full(3) } else { WinRoot::DriveRelative(drive) };
    }
    if b.len() >= 2 && sep(b[0]) && sep(b[1]) {
        // \\server\share: the root runs through the share name.
        let mut seps = 0;
        for (i, &c) in b.iter().enumerate().skip(2) {
            if sep(c) {
                seps += 1;
                if seps == 2 {
                    return WinRoot::Full(i + 1);
                }
            }
        }
        return WinRoot::Full(b.len());
    }
    if b.first().copied().is_some_and(sep) { WinRoot::Rooted } else { WinRoot::Relative }
}

fn windows_drive(path: &str) -> Option<String> {
    let b = path.as_bytes();
    (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic()).then(|| path[..2].to_owned())
}

/// The facts the rules read, supplied by the driver.
pub struct HomeFacts<'a> {
    pub style: PathStyle,
    /// The user's home directory (`os.homedir()`), absolute.
    pub user_home: &'a str,
    /// This process's working directory, absolute (resolves a relative `HERMES_HOME`).
    pub cwd: &'a str,
    /// The process environment. On Windows names are case-insensitive: the driver's lookup
    /// must be too.
    pub var: &'a dyn Fn(&str) -> Option<String>,
}

impl HomeFacts<'_> {
    fn var(&self, name: &str) -> Option<String> {
        (self.var)(name)
    }
}

/// A Hermes home given inside a `profiles/` directory names the profile's parent (the root).
/// `path` is resolved first (`normalizeHermesHomeRoot`).
pub fn normalize_hermes_home_root(style: PathStyle, cwd: &str, path: &str) -> String {
    let resolved = style.resolve(cwd, path);
    let parent = style.dirname(&resolved);
    if style.basename(&parent).eq_ignore_ascii_case("profiles") { style.dirname(&parent) } else { resolved }
}

/// `%LOCALAPPDATA%\hermes` (Windows) or `~/.hermes`, plus the literal `HERMES_DATA_DIR_SUFFIX`.
pub fn platform_default_hermes_home(facts: &HomeFacts) -> String {
    let suffix = facts.var("HERMES_DATA_DIR_SUFFIX").unwrap_or_default();
    match facts.style {
        PathStyle::Windows => {
            let local = facts.var("LOCALAPPDATA").map(|v| v.trim().to_owned()).unwrap_or_default();
            let base = if local.is_empty() {
                PathStyle::Windows.join(&PathStyle::Windows.join(facts.user_home, "AppData"), "Local")
            } else {
                local
            };
            format!("{}{suffix}", PathStyle::Windows.join(&base, "hermes"))
        }
        PathStyle::Posix => format!("{}{suffix}", PathStyle::Posix.join(facts.user_home, ".hermes")),
    }
}

/// `os.path.expandvars` for the style: `$NAME` and `${NAME}` (and `%NAME%` on Windows); an
/// unknown variable stays as written.
pub fn expand_vars(style: PathStyle, text: &str, var: &dyn Fn(&str) -> Option<String>) -> String {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_' || (style == PathStyle::Windows && c == '-');
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(|c| c == '$' || (style == PathStyle::Windows && c == '%')) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let (name, len) = if let Some(after) = tail.strip_prefix("${") {
            match after.find('}') {
                Some(end) => (Some(&after[..end]), end + 3),
                None => (None, 1),
            }
        } else if let Some(after) = tail.strip_prefix('$') {
            let end = after.find(|c| !is_name(c)).unwrap_or(after.len());
            ((end > 0).then(|| &after[..end]), end + 1)
        } else {
            let after = &tail[1..];
            match after.find('%') {
                Some(end) if end > 0 => (Some(&after[..end]), end + 2),
                _ => (None, 1),
            }
        };
        match name.and_then(var) {
            Some(value) => out.push_str(&value),
            None => out.push_str(&tail[..len]),
        }
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

/// `os.path.expanduser` for the current user: a leading `~` alone or followed by a separator.
/// `~name` (another user) stays as written.
pub fn expand_user(style: PathStyle, text: &str, user_home: &str) -> String {
    match text.strip_prefix('~') {
        Some("") => user_home.to_owned(),
        Some(rest) if rest.starts_with(|c| style.is_sep(c)) => format!("{user_home}{rest}"),
        _ => text.to_owned(),
    }
}

/// The Hermes home (its root) this client runs against; see the module docs for the order.
///
/// `read_windows_home` is asked only on Windows with `HERMES_HOME` unset; `directory_exists`
/// only for the legacy Windows location.
pub fn desktop_hermes_home(
    facts: &HomeFacts,
    read_windows_home: impl FnOnce() -> Option<String>,
    directory_exists: impl Fn(&str) -> bool,
) -> String {
    let style = facts.style;
    let given = facts.var("HERMES_HOME");
    let expand = |raw: &str| expand_user(style, &expand_vars(style, raw, facts.var), facts.user_home);
    if let Some(raw) = given.as_deref().filter(|v| !v.trim().is_empty()) {
        return normalize_hermes_home_root(style, facts.cwd, &expand(raw.trim()));
    }
    if let Some(dir) = facts.var("HERMES_DESKTOP_USER_DATA_DIR").filter(|v| !v.is_empty()) {
        return style.join(&style.resolve(facts.cwd, &dir), "hermes-home");
    }
    if style == PathStyle::Windows && given.is_none() {
        // Registry values may be REG_EXPAND_SZ: `%VAR%` references expand from this environment.
        if let Some(registry) = read_windows_home().filter(|v| !v.trim().is_empty()) {
            return normalize_hermes_home_root(style, facts.cwd, &expand(registry.trim()));
        }
    }
    let default = platform_default_hermes_home(facts);
    let suffixed = facts.var("HERMES_DATA_DIR_SUFFIX").is_some_and(|s| !s.is_empty());
    if style == PathStyle::Windows && !suffixed {
        let legacy = style.join(facts.user_home, ".hermes");
        if !directory_exists(&default) && directory_exists(&legacy) {
            return legacy;
        }
    }
    default
}

/// The value of `name` in `reg query HKCU\Environment /v <name>` output (`windows-user-env.ts`):
/// `    HERMES_HOME    REG_SZ    F:\Hermes\data`. Spaces inside the value are kept.
pub fn parse_reg_query(stdout: &str, name: &str) -> Option<String> {
    const TYPES: [&str; 7] =
        ["REG_SZ", "REG_EXPAND_SZ", "REG_MULTI_SZ", "REG_DWORD", "REG_QWORD", "REG_BINARY", "REG_NONE"];
    for line in stdout.lines() {
        let line = line.trim();
        let Some((key, rest)) = line.split_once(char::is_whitespace) else { continue };
        if !key.eq_ignore_ascii_case(name) {
            continue;
        }
        let rest = rest.trim_start();
        let Some((kind, value)) = rest.split_once(char::is_whitespace).or(Some((rest, ""))) else { continue };
        if TYPES.contains(&kind) {
            let value = value.trim_start();
            return (!value.is_empty()).then(|| value.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct Env {
        style: PathStyle,
        home: &'static str,
        cwd: &'static str,
        vars: BTreeMap<String, String>,
    }

    impl Env {
        fn posix() -> Env {
            Env { style: PathStyle::Posix, home: "/home/ana", cwd: "/work", vars: BTreeMap::new() }
        }
        fn windows() -> Env {
            let mut e =
                Env { style: PathStyle::Windows, home: "C:\\Users\\Ana", cwd: "C:\\work", vars: BTreeMap::new() };
            e.vars.insert("LOCALAPPDATA".into(), "C:\\Users\\Ana\\AppData\\Local".into());
            e
        }
        fn with(mut self, k: &str, v: &str) -> Env {
            self.vars.insert(k.to_owned(), v.to_owned());
            self
        }
        fn home(&self, registry: Option<&str>, dirs: &[&str]) -> String {
            let vars = &self.vars;
            let style = self.style;
            let lookup = |name: &str| {
                vars.iter()
                    .find(|(k, _)| if style == PathStyle::Windows { k.eq_ignore_ascii_case(name) } else { *k == name })
                    .map(|(_, v)| v.clone())
            };
            let facts = HomeFacts { style: self.style, user_home: self.home, cwd: self.cwd, var: &lookup };
            desktop_hermes_home(&facts, || registry.map(str::to_owned), |d| dirs.contains(&d))
        }
    }

    #[test]
    fn the_default_is_dot_hermes_or_localappdata_with_the_literal_suffix() {
        assert_eq!(Env::posix().home(None, &[]), "/home/ana/.hermes");
        assert_eq!(Env::posix().with("HERMES_DATA_DIR_SUFFIX", "-dev").home(None, &[]), "/home/ana/.hermes-dev");
        assert_eq!(Env::windows().home(None, &[]), "C:\\Users\\Ana\\AppData\\Local\\hermes");
        let no_local = Env { vars: BTreeMap::new(), ..Env::windows() };
        assert_eq!(no_local.home(None, &[]), "C:\\Users\\Ana\\AppData\\Local\\hermes");
        assert_eq!(Env::windows().with("LOCALAPPDATA", "  ").home(None, &[]), "C:\\Users\\Ana\\AppData\\Local\\hermes");
    }

    #[test]
    fn hermes_home_names_its_root_and_a_profile_names_its_parent() {
        assert_eq!(Env::posix().with("HERMES_HOME", "/data/hh/").home(None, &[]), "/data/hh");
        assert_eq!(Env::posix().with("HERMES_HOME", "/data/hh/profiles/work").home(None, &[]), "/data/hh");
        assert_eq!(Env::posix().with("HERMES_HOME", "/data/hh/Profiles/work").home(None, &[]), "/data/hh");
        assert_eq!(Env::posix().with("HERMES_HOME", "rel/../hh").home(None, &[]), "/work/hh");
        // Blank is unset.
        assert_eq!(Env::posix().with("HERMES_HOME", "  ").home(None, &[]), "/home/ana/.hermes");
        assert_eq!(
            Env::windows().with("HERMES_HOME", "D:/Hermes/profiles/w").home(Some("E:\\ignored"), &[]),
            "D:\\Hermes"
        );
    }

    #[test]
    fn hermes_home_expands_like_the_python_cli() {
        assert_eq!(Env::posix().with("HERMES_HOME", "~/hh").home(None, &[]), "/home/ana/hh");
        assert_eq!(Env::posix().with("HERMES_HOME", "$DATA/hh").with("DATA", "/srv").home(None, &[]), "/srv/hh");
        assert_eq!(Env::posix().with("HERMES_HOME", "${DATA}/hh").with("DATA", "/srv").home(None, &[]), "/srv/hh");
        assert_eq!(Env::posix().with("HERMES_HOME", "/x/$NOPE").home(None, &[]), "/x/$NOPE");
        assert_eq!(
            Env::windows()
                .with("HERMES_HOME", "%USERPROFILE%\\hh")
                .with("userprofile", "C:\\Users\\Ana")
                .home(None, &[]),
            "C:\\Users\\Ana\\hh"
        );
    }

    #[test]
    fn user_data_dir_isolates_a_rehearsal() {
        let e = Env::posix().with("HERMES_DESKTOP_USER_DATA_DIR", "/tmp/rehearsal");
        assert_eq!(e.home(None, &[]), "/tmp/rehearsal/hermes-home");
        assert_eq!(e.with("HERMES_HOME", "/data/hh").home(None, &[]), "/data/hh");
    }

    #[test]
    fn windows_reads_the_registry_only_when_hermes_home_is_unset() {
        assert_eq!(Env::windows().home(Some("F:\\Hermes\\data"), &[]), "F:\\Hermes\\data");
        assert_eq!(Env::windows().home(Some("F:\\Hermes\\profiles\\a"), &[]), "F:\\Hermes");
        assert_eq!(
            Env::windows().home(Some("%LOCALAPPDATA%\\hh"), &[]),
            "C:\\Users\\Ana\\AppData\\Local\\hh",
            "REG_EXPAND_SZ references expand"
        );
        // An explicit empty value opts out of the registry fallback.
        assert_eq!(
            Env::windows().with("HERMES_HOME", "").home(Some("F:\\Hermes"), &[]),
            "C:\\Users\\Ana\\AppData\\Local\\hermes"
        );
        // Off Windows the registry is never consulted.
        assert_eq!(Env::posix().home(Some("/nope"), &[]), "/home/ana/.hermes");
    }

    #[test]
    fn windows_keeps_a_legacy_home_until_the_default_exists() {
        let legacy = "C:\\Users\\Ana\\.hermes";
        let default = "C:\\Users\\Ana\\AppData\\Local\\hermes";
        assert_eq!(Env::windows().home(None, &[legacy]), legacy);
        assert_eq!(Env::windows().home(None, &[legacy, default]), default);
        assert_eq!(Env::windows().with("HERMES_DATA_DIR_SUFFIX", "-x").home(None, &[legacy]), format!("{default}-x"));
        assert_eq!(Env::posix().home(None, &["/home/ana/.hermes"]), "/home/ana/.hermes");
    }

    #[test]
    fn resolve_matches_node_for_both_styles() {
        let p = PathStyle::Posix;
        assert_eq!(p.resolve("/a/b", "../c/./d//"), "/a/c/d");
        assert_eq!(p.resolve("/a", "/"), "/");
        assert_eq!(p.resolve("/a", "/../x"), "/x");
        let w = PathStyle::Windows;
        assert_eq!(w.resolve("C:\\w", "D:/x/../y\\"), "D:\\y");
        assert_eq!(w.resolve("C:\\w", "\\top"), "C:\\top");
        assert_eq!(w.resolve("C:\\w", "c:rel"), "C:\\w\\rel");
        assert_eq!(w.resolve("C:\\w", "E:rel"), "E:\\rel");
        assert_eq!(w.resolve("C:\\w", "\\\\srv\\share\\a\\..\\b"), "\\\\srv\\share\\b");
        assert_eq!(w.resolve("C:\\w", "C:\\"), "C:\\");
        assert_eq!(w.dirname("C:\\a"), "C:\\");
        assert_eq!(w.basename("C:\\a\\Profiles"), "Profiles");
    }

    #[test]
    fn reg_query_output_parses_like_windows_user_env() {
        let out = "\r\nHKEY_CURRENT_USER\\Environment\r\n    HERMES_HOME    REG_SZ    F:\\My Hermes\\data\r\n\r\n";
        assert_eq!(parse_reg_query(out, "HERMES_HOME").as_deref(), Some("F:\\My Hermes\\data"));
        assert_eq!(parse_reg_query(out, "hermes_home").as_deref(), Some("F:\\My Hermes\\data"));
        assert_eq!(parse_reg_query(out, "OTHER"), None);
        assert_eq!(parse_reg_query("    HERMES_HOME    REG_SZ    \r\n", "HERMES_HOME"), None);
        assert_eq!(
            parse_reg_query("    HERMES_HOME    REG_EXPAND_SZ    %USERPROFILE%\\h\n", "HERMES_HOME").as_deref(),
            Some("%USERPROFILE%\\h")
        );
    }
}
