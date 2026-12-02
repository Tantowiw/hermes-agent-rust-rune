//! The gateway's `commands.catalog`: what it says about each command (whether the desktop may run
//! it, how its argument reads, which subcommands may be forwarded), the names it retired, and the
//! help lines it writes. Parsed once; a malformed catalog is no catalog (the gateway still decides
//! when a command runs).
//!
//! Names are matched as the gateway matches them (`@hermes/shared/slash`): case does not matter,
//! `_` and `-` are one character, and the exact registered spelling wins over a respelling (two
//! plugins may differ only by that).

use hermes_wire::types::CommandsCatalogResult;
use serde_json::Value;
use std::collections::BTreeMap;

/// How the text after a command reads (`argument_mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgMode {
    /// A finite list: choosing one finishes the command.
    Options,
    /// Free prose: Enter sends it.
    Text,
    /// Offers subcommands but also takes prose.
    Mixed,
}

impl ArgMode {
    fn parse(word: &str) -> Option<ArgMode> {
        match word {
            "options" => Some(ArgMode::Options),
            "text" => Some(ArgMode::Text),
            "mixed" => Some(ArgMode::Mixed),
            _ => None,
        }
    }
}

/// Why a command has no desktop surface (`desktop` in the catalog).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Advanced,
    ComposerVoice,
    Messaging,
    Settings,
    Terminal,
}

impl Why {
    fn parse(word: &str) -> Option<Why> {
        match word {
            "advanced" => Some(Why::Advanced),
            "composer-voice" => Some(Why::ComposerVoice),
            "messaging" => Some(Why::Messaging),
            "settings" => Some(Why::Settings),
            "terminal" => Some(Why::Terminal),
            _ => None,
        }
    }
}

/// What the catalog says about one command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    /// No desktop surface, and why (`None`: the desktop may run it).
    pub unavailable: Option<Why>,
    /// Offered when the user browses `/`? `desktop: "hidden"` runs when typed but is not listed.
    pub hidden: bool,
    pub arg_mode: Option<ArgMode>,
    /// The first words of an argument the desktop may forward (`None`: any).
    pub subcommands: Option<Vec<String>>,
}

/// A skill's weight in the list (`usage`) and where it came from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillInfo {
    pub bundled: bool,
    pub usage: i64,
}

/// A session's command catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Catalog {
    canon: BTreeMap<String, String>,
    commands: BTreeMap<String, Meta>,
    retired: BTreeMap<String, String>,
    skills: BTreeMap<String, SkillInfo>,
    /// `(command, description)`, in the gateway's order (`/help`).
    pairs: Vec<(String, String)>,
}

/// `/Memory_Graph` → `/memory-graph`.
pub fn hyphenated(name: &str) -> String {
    name.to_lowercase().replace('_', "-")
}

/// The key `map` registered for `name`: the exact spelling first, then any respelling.
fn registered<'a, T>(map: &'a BTreeMap<String, T>, name: &str) -> Option<(&'a String, &'a T)> {
    if let Some(found) = map.get_key_value(name) {
        return Some(found);
    }
    let hyphen = hyphenated(name);
    // The key already in hyphen spelling wins among the respellings.
    map.iter().filter(|(k, _)| hyphenated(k) == hyphen).min_by_key(|(k, _)| k.to_lowercase() != **k || k.contains('_'))
}

impl Catalog {
    /// A catalog from the gateway's answer; `None` when it is not one.
    pub fn parse(value: &Value) -> Option<Catalog> {
        let raw: CommandsCatalogResult = serde_json::from_value(value.clone()).ok()?;
        let mut catalog = Catalog { canon: raw.canon.unwrap_or_default(), ..Catalog::default() };
        for (name, meta) in raw.commands.unwrap_or_default() {
            let desktop = meta.desktop.as_deref();
            catalog.commands.insert(
                name,
                Meta {
                    unavailable: desktop.and_then(Why::parse),
                    hidden: desktop == Some("hidden"),
                    arg_mode: meta
                        .argument_mode
                        .as_ref()
                        .and_then(|m| serde_json::to_value(m).ok().and_then(|v| v.as_str().and_then(ArgMode::parse))),
                    subcommands: meta
                        .desktop_subcommands
                        .map(|subs| subs.into_iter().filter(|s| !s.trim().is_empty()).collect()),
                },
            );
        }
        catalog.retired =
            raw.retired.unwrap_or_default().into_iter().map(|(name, notice)| (hyphenated(&name), notice)).collect();
        for (name, entry) in raw.skills.unwrap_or_default() {
            let bundled = serde_json::to_value(&entry.origin).ok().and_then(|v| v.as_str().map(|s| s == "bundled"));
            catalog
                .skills
                .insert(name, SkillInfo { bundled: bundled.unwrap_or(false), usage: entry.usage.unwrap_or(0) });
        }
        catalog.pairs = raw
            .pairs
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| Some((p.first()?.clone(), p.get(1).cloned().unwrap_or_default())))
            .collect();
        Some(catalog)
    }

    /// The canonical name for `name` (`/s` → `/steer`), or `name` itself.
    pub fn canonical(&self, name: &str) -> String {
        if let Some((_, canonical)) = registered(&self.canon, name) {
            return canonical.clone();
        }
        // A plugin's own spelling: `/my-tool` typed for the `/my_tool` it registered.
        registered(&self.commands, name).map_or_else(|| name.to_owned(), |(registered, _)| registered.clone())
    }

    pub fn meta(&self, name: &str) -> Option<&Meta> {
        registered(&self.commands, name).map(|(_, meta)| meta)
    }

    /// The catalog lists `name` as a command or as an alias of one.
    pub fn advertises(&self, name: &str) -> bool {
        registered(&self.canon, name).is_some() || registered(&self.commands, name).is_some()
    }

    /// The notice for a command the gateway retired (`/set_home` → "`/set-home` is now `/sethome`").
    pub fn retired(&self, name: &str) -> Option<&str> {
        self.retired.get(&hyphenated(name)).map(String::as_str)
    }

    pub fn skill(&self, name: &str) -> Option<&SkillInfo> {
        registered(&self.skills, name).map(|(_, info)| info)
    }

    pub fn pairs(&self) -> &[(String, String)] {
        &self.pairs
    }

    /// The name `typed` is registered under, for what is submitted (`/my-tool` → `/my_tool`).
    pub fn submitted(&self, typed: &str) -> String {
        let canonical = self.canonical(typed);
        if hyphenated(&canonical) == hyphenated(typed) { canonical } else { typed.to_owned() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Catalog {
        Catalog::parse(&json!({
            "canon": {"/q": "/queue", "/Memory_Graph": "/memory-graph"},
            "commands": {
                "/status": {"argument_mode": "text"},
                "/model": {"desktop": "hidden"},
                "/logs": {"desktop": "terminal"},
                "/skills": {"argument_mode": "options", "desktop_subcommands": ["pending", "approve"]},
                "/my_tool": {}, "/other_tool": {}, "/other-tool": {}
            },
            "retired": {"/set_home": "`/set-home` is now `/sethome`."},
            "skills": {"/work": {"origin": "bundled", "usage": 3}},
            "pairs": [["/help", "Show help"], ["/new", "Start a new session"]]
        }))
        .expect("a catalog")
    }

    #[test]
    fn names_match_as_the_gateway_matches_them() {
        let c = sample();
        assert_eq!(c.canonical("/q"), "/queue");
        assert_eq!(c.canonical("/memory_graph"), "/memory-graph", "case and underscores do not matter");
        assert_eq!(c.canonical("/unknown"), "/unknown");
        assert!(c.advertises("/Status") && c.advertises("/q") && !c.advertises("/nope"));
        // A plugin's `/my_tool` typed `/my-tool` is submitted as the name it registered; an alias
        // is submitted as typed (the gateway resolves it); two plugins that differ only by `_`/`-`
        // stay apart.
        assert_eq!(c.submitted("/my-tool"), "/my_tool");
        assert_eq!(c.submitted("/q"), "/q");
        assert_eq!(c.submitted("/other_tool"), "/other_tool");
        assert_eq!(c.submitted("/other-tool"), "/other-tool");
    }

    #[test]
    fn what_the_catalog_says_about_a_command() {
        let c = sample();
        assert_eq!(c.meta("/status").and_then(|m| m.arg_mode), Some(ArgMode::Text));
        assert!(c.meta("/model").is_some_and(|m| m.hidden && m.unavailable.is_none()));
        assert_eq!(c.meta("/logs").and_then(|m| m.unavailable), Some(Why::Terminal));
        assert_eq!(
            c.meta("/skills").and_then(|m| m.subcommands.clone()),
            Some(vec!["pending".into(), "approve".into()])
        );
        assert_eq!(c.retired("/Set_Home"), Some("`/set-home` is now `/sethome`."));
        assert_eq!(c.skill("/work"), Some(&SkillInfo { bundled: true, usage: 3 }));
        assert_eq!(c.pairs().len(), 2);
    }

    #[test]
    fn something_that_is_not_a_catalog_is_none() {
        assert_eq!(Catalog::parse(&json!({"commands": "no"})), None);
        assert_eq!(Catalog::parse(&json!(null)).map(|c| c.pairs().len()), None);
    }
}
