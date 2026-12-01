//! What a prompt that waits for the user asks, as the cards show it, and how an answer is worded.
//!
//! Two kinds wait on the user (Electron's `approval.tsx`, `clarify/`, `prompt-overlays.tsx`):
//!
//! - **Prompts of a turn** (`approval.request`, `clarify.request`; [`crate::Prompt`]), answered
//!   with `approval.respond {choice}` / `clarify.respond {answer}` fenced by the execution
//!   generation. The canonical answer to an approval is exactly `{choice}` and the choice must be
//!   one the prompt lists: the cards offer no other (a deny reason travels only on the legacy wire,
//!   so none is asked for).
//! - **Server requests** the UI answers with a result (`sudo`, `secret`, `display.install.sudo`;
//!   [`crate::Request`]): the reply is `{value: string}`, where `""` is "skipped, declined or
//!   cancelled". Cancelling is a reply, not a failure: silence must never read as consent.
//!
//! A secret or sudo answer is the user's: it goes into the reply and nowhere else (never into a
//! `Debug`, a log or the state).

use crate::{Prompt, Request};
use hermes_text::{Text, msg};
use serde_json::{Value, json};

/// One approval choice, in the order the cards list them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Run it this once.
    Once,
    /// Allow it for the rest of the session.
    Session,
    /// Allow it for good (the card asks to confirm first).
    Always,
    Deny,
}

impl Choice {
    /// The wire's word for it.
    pub fn wire(self) -> &'static str {
        match self {
            Choice::Once => "once",
            Choice::Session => "session",
            Choice::Always => "always",
            Choice::Deny => "deny",
        }
    }

    fn parse(word: &str) -> Option<Choice> {
        match word {
            "once" => Some(Choice::Once),
            "session" => Some(Choice::Session),
            "always" => Some(Choice::Always),
            "deny" => Some(Choice::Deny),
            _ => None,
        }
    }
}

/// An approval card's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    pub command: String,
    /// What the gateway says the command does, or our words when it says nothing (Electron's
    /// fallback, "dangerous command").
    pub description: Text,
    /// What the user may choose, in card order; never empty.
    pub choices: Vec<Choice>,
    /// How long the gateway waits for an answer, when it says.
    pub timeout_s: Option<u64>,
}

/// A clarify card's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clarify {
    pub question: String,
    /// The choices as sent (a ` (Recommended)` suffix is for show: see [`bare_choice`]); empty for
    /// a free-text question.
    pub choices: Vec<String>,
    pub multi_select: bool,
    pub timeout_s: Option<u64>,
}

fn timeout_of(payload: &Value) -> Option<u64> {
    payload.get("timeout_s").and_then(Value::as_u64).filter(|t| *t > 0)
}

impl Prompt {
    /// This prompt as an approval card, if it is one.
    pub fn approval(&self) -> Option<Approval> {
        if self.kind != "approval" {
            return None;
        }
        let p = &self.payload;
        let text = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let mut choices: Vec<Choice> = Vec::new();
        for word in p.get("choices").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            if let Some(c) = Choice::parse(word)
                && !choices.contains(&c)
            {
                choices.push(c);
            }
        }
        // The card's order, whatever order the gateway listed them in; Deny is always last.
        choices.sort_by_key(|c| match c {
            Choice::Once => 0,
            Choice::Session => 1,
            Choice::Always => 2,
            Choice::Deny => 3,
        });
        if choices.is_empty() {
            choices = vec![Choice::Once, Choice::Deny];
        }
        let description = Some(text("description"))
            .filter(|d| !d.trim().is_empty())
            .map_or_else(|| msg!("prompt.dangerous_command").into(), Text::raw);
        Some(Approval { command: text("command"), description, choices, timeout_s: timeout_of(p) })
    }

    /// This prompt as a clarify card, if it is one.
    pub fn clarify(&self) -> Option<Clarify> {
        if self.kind != "clarify" {
            return None;
        }
        let p = &self.payload;
        let choices: Vec<String> = p
            .get("choices")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned)
            .collect();
        let multi_select = !choices.is_empty() && p.get("multi_select").and_then(Value::as_bool) == Some(true);
        let question = p.get("question").and_then(Value::as_str).unwrap_or_default().to_owned();
        Some(Clarify { question, choices, multi_select, timeout_s: timeout_of(p) })
    }
}

/// A choice without the ` (Recommended)` the gateway appends to the one it suggests: what is shown
/// has it, what is answered does not.
pub fn bare_choice(choice: &str) -> &str {
    choice.strip_suffix(" (Recommended)").unwrap_or(choice)
}

/// Whether the gateway recommends this choice.
pub fn recommended(choice: &str) -> bool {
    choice.ends_with(" (Recommended)")
}

/// The answer to a clarify card: what the user picked and typed. A typed answer replaces a single
/// pick and is added to a multi-select's picks; several picks are one JSON array string
/// (`["a","b"]`, as `clarify.lock` takes them); nothing is `""`, which the gateway records as skipped.
pub fn clarify_answer(clarify: &Clarify, picked: &[String], other: &str) -> String {
    let other = other.trim();
    let picks: Vec<&str> =
        clarify.choices.iter().filter(|c| picked.iter().any(|p| p == *c)).map(|c| bare_choice(c)).collect();
    if clarify.multi_select {
        let mut all: Vec<&str> = picks;
        if !other.is_empty() {
            all.push(other);
        }
        return if all.is_empty() { String::new() } else { Value::from(all).to_string() };
    }
    if !other.is_empty() {
        return other.to_owned();
    }
    picks.first().map(|p| (*p).to_owned()).unwrap_or_default()
}

/// What a server request asks the user for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestKind {
    /// `sudo`: the password for `command`, which may be empty (the card then warns).
    Sudo { command: String },
    /// `secret`: the value of `env_var`, with the gateway's `prompt`.
    Secret { env_var: String, prompt: String },
    /// `display.install.sudo`: the password to install the Bot Screen packages, for any window.
    InstallSudo,
}

impl Request {
    /// What this request asks, if it is one the UI answers with a typed value.
    pub fn kind(&self) -> Option<RequestKind> {
        let text = |k: &str| self.params.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        match self.method.as_str() {
            "sudo" => Some(RequestKind::Sudo { command: text("command") }),
            "secret" => Some(RequestKind::Secret { env_var: text("env_var"), prompt: text("prompt") }),
            "display.install.sudo" => Some(RequestKind::InstallSudo),
            _ => None,
        }
    }
}

/// The reply to a `sudo`, `secret` or `display.install.sudo` request: `""` cancels it.
pub fn reply(value: &str) -> Value {
    json!({"value": value})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(kind: &str, payload: Value) -> Prompt {
        Prompt { prompt_id: "p".into(), kind: kind.into(), execution_generation: Some(1), payload, answered: false }
    }

    #[test]
    fn an_approval_lists_only_what_the_gateway_offers_in_the_cards_order() {
        let a = prompt(
            "approval",
            json!({"command": "rm -rf ./x", "description": "recursive delete", "choices": ["deny", "always", "once", "bogus", "once"], "timeout_s": 300}),
        )
        .approval()
        .expect("an approval");
        assert_eq!(a.choices, [Choice::Once, Choice::Always, Choice::Deny]);
        assert_eq!(
            (a.command.as_str(), a.description.clone(), a.timeout_s),
            ("rm -rf ./x", Text::raw("recursive delete"), Some(300))
        );
        // Nothing listed: run once or reject. A blank description gets Electron's words.
        let a = prompt("approval", json!({"command": "ls", "description": "  "})).approval().expect("an approval");
        assert_eq!(
            (a.choices, a.description.name()),
            (vec![Choice::Once, Choice::Deny], Some("prompt.dangerous_command"))
        );
        assert_eq!(prompt("clarify", json!({})).approval(), None);
    }

    #[test]
    fn a_clarify_answer_is_the_pick_the_typed_text_or_a_json_list_and_nothing_is_skipped() {
        let single = prompt("clarify", json!({"question": "Warna?", "choices": ["biru (Recommended)", "hijau", " "]}))
            .clarify()
            .expect("a clarify");
        assert_eq!(single.choices, ["biru (Recommended)", "hijau"]);
        assert!(!single.multi_select);
        let pick = |c: &str| vec![c.to_owned()];
        // The recommendation's suffix is for show only.
        assert_eq!(clarify_answer(&single, &pick("biru (Recommended)"), ""), "biru");
        // A typed answer replaces the pick.
        assert_eq!(clarify_answer(&single, &pick("hijau"), "  ungu "), "ungu");
        assert_eq!(clarify_answer(&single, &[], ""), "", "nothing is skipped");

        let multi = prompt(
            "clarify",
            json!({"question": "Mana saja?", "choices": ["a", "b (Recommended)", "c"], "multi_select": true}),
        )
        .clarify()
        .expect("a clarify");
        assert!(multi.multi_select);
        // In the choices' order, with the typed answer added.
        assert_eq!(clarify_answer(&multi, &["c".into(), "b (Recommended)".into()], "d"), r#"["b","c","d"]"#);
        assert_eq!(clarify_answer(&multi, &[], ""), "");
        // A question with no choices is free text, and cannot be multi-select.
        let free = prompt("clarify", json!({"question": "Nama?", "multi_select": true})).clarify().expect("a clarify");
        assert!(free.choices.is_empty() && !free.multi_select);
        assert_eq!(clarify_answer(&free, &[], "Dewi"), "Dewi");
    }

    #[test]
    fn server_requests_say_what_they_ask_and_a_cancel_is_an_empty_value() {
        let req = |method: &str, params: Value| Request {
            id: "srq-1".into(),
            method: method.into(),
            params,
            session_id: None,
        };
        assert_eq!(
            req("sudo", json!({"command": "apt install x"})).kind(),
            Some(RequestKind::Sudo { command: "apt install x".into() })
        );
        assert_eq!(
            req("secret", json!({"env_var": "OPENAI_API_KEY", "prompt": "Paste it"})).kind(),
            Some(RequestKind::Secret { env_var: "OPENAI_API_KEY".into(), prompt: "Paste it".into() })
        );
        assert_eq!(req("display.install.sudo", json!({"session_id": ""})).kind(), Some(RequestKind::InstallSudo));
        assert_eq!(req("preview.act", json!({})).kind(), None);
        assert_eq!(reply(""), json!({"value": ""}));
    }
}
