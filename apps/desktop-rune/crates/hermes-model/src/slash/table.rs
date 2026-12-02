//! The desktop's own table of commands (`apps/desktop/src/lib/desktop-slash-commands.ts`): which
//! ones this client carries out itself, which open a picker, which the gateway runs for it
//! (`slash.exec`) and which Electron carries out but this client does not yet.
//!
//! A command that is in none of these rows is the catalog's: a skill, a plugin's or a quick
//! command, run by the gateway. Adding a command is a row here, never a branch in the runner.

use super::catalog::ArgMode;

/// What this client does by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// A fresh session (`session.create`).
    New,
    /// Stop the running turn.
    Stop,
    /// Rename the session on screen.
    Title,
    /// List the commands this client runs.
    Help,
    /// The look of the window: the view's.
    Skin,
    /// Queue a prompt behind the running turn.
    Queue,
    /// Steer the running turn.
    Steer,
    /// The reasoning effort of the session on screen.
    Reasoning,
    /// Compress the session's context (`session.mutate` `compress`, the one sanctioned rewrite of
    /// past context).
    Compress,
}

/// An overlay the view opens for a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picker {
    /// The model of the session.
    Model,
    /// A saved session to open.
    Session,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Action(Action),
    Picker(Picker),
    /// Run by the gateway; its text comes back as a notice.
    Exec,
    /// Electron carries it out; this client does not yet, and says so rather than sending it to the
    /// gateway as a prompt (several would hang there: `slash.exec` refuses them).
    Later,
}

#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub surface: Surface,
    /// Typed commands run, but the popover does not list them (a picker reached from chrome).
    pub hidden: bool,
    pub args: Option<ArgMode>,
    /// The first words of an argument that may be forwarded to the gateway.
    pub subcommands: Option<&'static [&'static str]>,
}

const fn spec(name: &'static str, surface: Surface) -> Spec {
    Spec { name, aliases: &[], surface, hidden: false, args: None, subcommands: None }
}

const fn with_aliases(name: &'static str, aliases: &'static [&'static str], surface: Surface) -> Spec {
    Spec { aliases, ..spec(name, surface) }
}

const fn text(name: &'static str, surface: Surface) -> Spec {
    Spec { args: Some(ArgMode::Text), ..spec(name, surface) }
}

const fn options(name: &'static str, surface: Surface) -> Spec {
    Spec { args: Some(ArgMode::Options), ..spec(name, surface) }
}

use Action::{Compress, Help, New, Queue, Reasoning, Skin, Steer, Stop, Title};
use Surface::{Action as Do, Exec, Later, Picker as Open};

/// Every command the desktop treats on its own. The rest of the registry is the gateway's: it
/// runs when the catalog does not say the desktop has no surface for it.
pub static SPECS: &[Spec] = &[
    with_aliases("/new", &["/reset", "/clear"], Do(New)),
    spec("/stop", Do(Stop)),
    text("/title", Do(Title)),
    spec("/help", Do(Help)),
    options("/skin", Do(Skin)),
    with_aliases("/queue", &["/q"], Do(Queue)),
    Spec { args: Some(ArgMode::Text), ..with_aliases("/steer", &["/s"], Do(Steer)) },
    options("/reasoning", Do(Reasoning)),
    Spec { hidden: true, ..spec("/model", Open(Picker::Model)) },
    Spec { args: Some(ArgMode::Mixed), ..spec("/resume", Open(Picker::Session)) },
    spec("/status", Exec),
    Spec {
        args: Some(ArgMode::Options),
        subcommands: Some(&["pending", "approve", "reject", "diff", "approval"]),
        ..spec("/skills", Exec)
    },
    // Electron's own actions: not here yet.
    with_aliases("/branch", &["/fork"], Later),
    Spec { args: Some(ArgMode::Text), ..with_aliases("/compress", &["/compact"], Do(Compress)) },
    spec("/retry", Later),
    spec("/undo", Later),
    text("/rollback", Later),
    spec("/yolo", Later),
    text("/btw", Later),
    text("/bg", Later),
    with_aliases("/agents", &["/tasks"], Later),
    spec("/config", Later),
    spec("/history", Later),
    text("/save", Later),
    spec("/profile", Later),
    spec("/handoff", Later),
    spec("/wake", Later),
    spec("/browser", Later),
    with_aliases("/journey", &["/learning", "/memory-graph"], Later),
    spec("/pet", Later),
    spec("/hatch", Later),
    spec("/backup", Later),
    spec("/export", Later),
    spec("/import", Later),
    with_aliases("/timestamps", &["/ts"], Later),
    spec("/palette", Later),
];

/// Commands that live in the terminal's own process (they are in no registry): no surface here.
pub static TERMINAL_ONLY: &[&str] = &["/density", "/details", "/logs", "/mouse"];

use super::catalog::hyphenated;

/// The row for `name` (a command or one of its aliases, case and `_`/`-` aside).
pub fn find(name: &str) -> Option<&'static Spec> {
    let wanted = hyphenated(name);
    SPECS.iter().find(|s| hyphenated(s.name) == wanted || s.aliases.iter().any(|a| hyphenated(a) == wanted))
}

/// Whether `name` is one of the table's aliases rather than its command.
pub fn is_alias(name: &str) -> bool {
    let wanted = hyphenated(name);
    SPECS.iter().any(|s| s.aliases.iter().any(|a| hyphenated(a) == wanted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_or_its_alias_finds_its_row() {
        assert_eq!(find("/reset").map(|s| s.name), Some("/new"));
        assert_eq!(find("/NEW").map(|s| s.surface), Some(Do(New)));
        assert_eq!(find("/memory_graph").map(|s| s.name), Some("/journey"));
        assert!(find("/work").is_none(), "a skill is the gateway's");
        assert!(is_alias("/clear") && !is_alias("/new"));
    }

    #[test]
    fn no_name_is_in_two_rows() {
        let mut seen = std::collections::BTreeSet::new();
        for s in SPECS {
            for name in std::iter::once(&s.name).chain(s.aliases) {
                assert!(seen.insert(hyphenated(name)), "{name} is in two rows");
            }
        }
    }
}
