//! Carrying out a resolved command: what the desktop does itself, and what the gateway runs for it
//! (`slash.exec`, then `command.dispatch` for the directives).

use super::{Op, Resolved, resolve, table};
use crate::composer::{self, Control, SendHow};
use crate::edits::{self, Edit};
use crate::models::REASONING_LEVELS;
use crate::{Command, Failure, State, Tag, Words};
use hermes_text::{Arg, Msg, Text, msg};
use serde_json::{Value, json};

/// Alias directives (`/bg` → another command) that chain more than this are refused: the gateway
/// would loop us otherwise.
const MAX_DEPTH: u8 = 3;

/// The draft of `session_id`, when it is a command: carried out here (true), or left in the draft for
/// the view when it owns the command (a theme, an overlay). False: it is an ordinary prompt.
pub fn try_run(state: &mut State, session_id: &str, input_id: &str, out: &mut Vec<Command>) -> bool {
    let Some(draft) = state.drafts.get(session_id).cloned() else { return false };
    let resolved = resolve(state.slash.catalog(session_id), &draft);
    match resolved {
        Resolved::Prompt => false,
        // The view's: it clears the draft when it has done it.
        Resolved::Picker(..) | Resolved::Action(super::Action::Skin, _) => true,
        // The gateway runs what it is asked: whether the desktop may ask is the catalog's word.
        Resolved::Exec { ref name, .. }
            if table::find(&format!("/{name}")).is_none() && !state.slash.decided(session_id) =>
        {
            super::ensure_catalog(state, session_id, out);
            if let Some(open) = state.open.get_mut(session_id) {
                open.control_error = Some(msg!("slash.catalog_loading").into());
                open.version += 1;
            }
            true
        }
        resolved => {
            // A command cannot ride along with attachments: the draft and the attachments stay.
            if state.composers.get(session_id).is_some_and(|c| !c.attachments.is_empty()) {
                if let Some(open) = state.open.get_mut(session_id) {
                    open.control_error = Some(msg!("slash.attachments").into());
                    open.version += 1;
                }
                return true;
            }
            run(state, session_id, input_id, resolved, 0, out);
            true
        }
    }
}

fn say(state: &mut State, session_id: &str, text: impl Into<Text>) {
    if let Some(open) = state.open.get_mut(session_id) {
        open.transcript.notice("slash", text.into());
        open.version += 1;
    }
}

/// The output of a command, under its name.
fn say_output(state: &mut State, session_id: &str, name: &str, output: &str) {
    say(state, session_id, msg!("slash.output", name = name, output = output));
}

/// The line the user sent is done with: cleared once, by the send itself. A command an earlier
/// answer led to (an alias, a retry) is not the draft's: what is typed by then is the next message.
fn clear_draft(state: &mut State, depth: u8, session_id: &str) {
    if depth == 0 {
        state.drafts.remove(session_id);
        composer::reset_browse(state, session_id);
    }
}

fn run(state: &mut State, session_id: &str, input_id: &str, resolved: Resolved, depth: u8, out: &mut Vec<Command>) {
    match resolved {
        Resolved::Prompt | Resolved::Picker(..) => {}
        // Nothing to run: the draft stays (what was typed after the `/` is not lost).
        Resolved::Empty => say(state, session_id, msg!("slash.empty")),
        Resolved::Said(text) => {
            clear_draft(state, depth, session_id);
            say(state, session_id, text);
        }
        Resolved::Action(action, arg) => {
            clear_draft(state, depth, session_id);
            act(state, session_id, input_id, action, arg, depth, out);
        }
        Resolved::Exec { command, name, arg } => {
            clear_draft(state, depth, session_id);
            exec(state, session_id, input_id, command, name, arg, depth, out);
        }
    }
}

#[allow(clippy::too_many_arguments)] // one call per kind of command; the fields are its identity
fn act(
    state: &mut State,
    session_id: &str,
    input_id: &str,
    action: super::Action,
    arg: String,
    depth: u8,
    out: &mut Vec<Command>,
) {
    use super::Action;
    match action {
        Action::New => {
            let mut params = json!({"source": "gui", "request_id": input_id});
            if !arg.is_empty() {
                params["title"] = json!(arg);
            }
            let tag = Tag::Compose {
                epoch: state.epoch(),
                session_id: session_id.to_owned(),
                op: Op::Create { input_id: input_id.to_owned(), profile: state.profile.clone() },
            };
            out.push(Command::Call { tag, method: "session.create", params });
        }
        Action::Stop => composer::control(state, session_id, Control::Interrupt, out),
        Action::Title if arg.is_empty() => say(state, session_id, msg!("slash.title_usage")),
        Action::Title => edits::start(state, session_id, Edit::Rename { title: arg }, input_id.to_owned(), out),
        Action::Help => {
            let help = help_text(state, session_id);
            say(state, session_id, help);
        }
        Action::Queue if arg.is_empty() => say(state, session_id, msg!("slash.queue_usage")),
        Action::Queue => composer::send_text(state, session_id, input_id.to_owned(), SendHow::Queue, arg, out),
        Action::Steer if arg.is_empty() => say(state, session_id, msg!("slash.steer_usage")),
        Action::Steer => composer::send_text(state, session_id, input_id.to_owned(), SendHow::Steer, arg, out),
        // A level is set the way the model menu sets it; the display words and flags are the
        // gateway's (`slash.exec`).
        Action::Reasoning if REASONING_LEVELS.contains(&arg.to_lowercase().as_str()) => {
            edits::start(state, session_id, Edit::Reasoning { effort: arg.to_lowercase() }, input_id.to_owned(), out);
        }
        Action::Reasoning => {
            let command = format!("reasoning {arg}").trim_end().to_owned();
            exec(state, session_id, input_id, command, "reasoning".to_owned(), arg, depth, out);
        }
        // Compress the context; the argument is the raw focus string the owner parses itself
        // (`--preview`, `here [N]`). One entry point with the header dialog and Fase 3's Bot Chat:
        // `edits::compress`.
        Action::Compress => {
            let line = format!("/compress {arg}").trim_end().to_owned();
            edits::compress(state, session_id, (!arg.is_empty()).then_some(arg), false, input_id.to_owned(), out);
            // Not sent (a turn runs, the session is not read): the line stays for another try,
            // what was typed after the command is not lost with it.
            let refused =
                state.open.get(session_id).and_then(|o| o.edit.as_ref()).is_some_and(|p| {
                    matches!((&p.edit, &p.state), (Edit::Compress { .. }, edits::EditState::Failed(_)))
                });
            if refused && depth == 0 && state.drafts.get(session_id).is_none_or(|d| d.trim().is_empty()) {
                state.drafts.insert(session_id.to_owned(), line);
            }
        }
        // The view's, never reached from here (see `try_run`).
        Action::Skin => {}
    }
}

/// The commands this client runs, from the gateway's own help lines.
fn help_text(state: &State, session_id: &str) -> Text {
    let Some(catalog) = state.slash.catalog(session_id) else {
        return msg!("slash.help_unknown").into();
    };
    let lines: Vec<String> = catalog
        .pairs()
        .iter()
        .filter(|(name, _)| {
            matches!(resolve(Some(catalog), name), Resolved::Action(..) | Resolved::Picker(..) | Resolved::Exec { .. })
        })
        .map(|(name, what)| format!("{name}  {what}"))
        .collect();
    if lines.is_empty() {
        return msg!("slash.help_unknown").into();
    }
    msg!("slash.help", commands = lines.join("\n")).into()
}

#[allow(clippy::too_many_arguments)] // the command's identity: what it is, what it said, how deep an alias chain is
fn exec(
    state: &mut State,
    session_id: &str,
    input_id: &str,
    command: String,
    name: String,
    arg: String,
    depth: u8,
    out: &mut Vec<Command>,
) {
    let tag = Tag::Compose {
        epoch: state.epoch(),
        session_id: session_id.to_owned(),
        op: Op::Exec { input_id: input_id.to_owned(), name, arg: Words(arg), depth },
    };
    out.push(Command::Call {
        tag,
        method: "slash.exec",
        params: json!({"session_id": session_id, "command": command}),
    });
}

// ── what the gateway answered ───────────────────────────────────────────────

/// What `command.dispatch` (or a `slash.exec` that answered with a directive) asks the client to do.
#[derive(Clone, PartialEq, Eq)]
enum Dispatch {
    /// Text to show.
    Output(Option<String>),
    /// Run another command in its place.
    Alias(String),
    /// Send `message` as a prompt, shown as `display` when the gateway gives one (the skill's body
    /// is model-facing scaffolding no surface shows).
    Send { message: String, display: Option<String>, notice: Option<String> },
    /// Put `message` in the composer.
    Prefill { message: String, notice: Option<String> },
}

fn text_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn parse_dispatch(v: &Value) -> Option<Dispatch> {
    match v.get("type")?.as_str()? {
        "exec" | "plugin" => Some(Dispatch::Output(text_of(v, "output"))),
        "alias" => Some(Dispatch::Alias(text_of(v, "target")?)),
        "send" => Some(Dispatch::Send {
            message: text_of(v, "message")?,
            display: text_of(v, "display"),
            notice: text_of(v, "notice"),
        }),
        "skill" => {
            text_of(v, "name")?;
            Some(Dispatch::Send { message: text_of(v, "message")?, display: text_of(v, "display"), notice: None })
        }
        "prefill" => Some(Dispatch::Prefill { message: text_of(v, "message")?, notice: text_of(v, "notice") }),
        _ => None,
    }
}

fn failure_said(name: &str, failure: &Failure) -> Msg {
    msg!("slash.failed", name = name, why = failure.text())
}

pub(crate) fn exec_answered(
    state: &mut State,
    session_id: &str,
    op: Op,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    let Op::Exec { input_id, name, arg, depth } = op else { return };
    if !state.open.contains_key(session_id) {
        return;
    }
    match result {
        Ok(v) => match parse_dispatch(&v) {
            Some(dispatch) => handle(state, session_id, &input_id, &name, &arg.0, depth, dispatch, out),
            None => {
                let output: Arg = match text_of(&v, "output") {
                    Some(body) => body.into(),
                    None => msg!("slash.no_output").into(),
                };
                match text_of(&v, "warning") {
                    Some(warning) => {
                        say(
                            state,
                            session_id,
                            msg!("slash.output_warning", name = name, warning = warning, output = output),
                        );
                    }
                    None => say(state, session_id, msg!("slash.output", name = name, output = output)),
                }
            }
        },
        // The slash worker may not run it (a skill, a quick command, an alias): ask the dispatcher,
        // keeping this failure, which is the real one if the dispatcher has nothing to add.
        Err(first) => {
            let tag = Tag::Compose {
                epoch: state.epoch(),
                session_id: session_id.to_owned(),
                op: Op::Dispatch {
                    input_id,
                    name: name.clone(),
                    arg: arg.clone(),
                    first: Some(Words(first.message)),
                    depth,
                },
            };
            out.push(Command::Call {
                tag,
                method: "command.dispatch",
                params: json!({"session_id": session_id, "name": name, "arg": arg.0}),
            });
        }
    }
}

/// `command.dispatch` answered: "not a quick/plugin/skill command" only means it had nothing to add.
fn nothing_to_add(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("not a quick/plugin/skill command") || lower.contains("not a quick/plugin/bundle/skill command")
}

pub(crate) fn dispatch_answered(
    state: &mut State,
    session_id: &str,
    op: Op,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    let Op::Dispatch { input_id, name, arg, first, depth } = op else { return };
    if !state.open.contains_key(session_id) {
        return;
    }
    match result {
        Ok(v) => match parse_dispatch(&v) {
            Some(dispatch) => handle(state, session_id, &input_id, &name, &arg.0, depth, dispatch, out),
            None => say(state, session_id, msg!("slash.invalid_dispatch")),
        },
        Err(e) => match first {
            Some(first) if nothing_to_add(&e.message) => {
                say(state, session_id, failure_said(&name, &Failure::new(first.0)));
            }
            _ => say(state, session_id, msg!("slash.error", why = e.text())),
        },
    }
}

#[allow(clippy::too_many_arguments)] // what the dispatch is for: the session, the command it answers, the chain depth
fn handle(
    state: &mut State,
    session_id: &str,
    input_id: &str,
    name: &str,
    arg: &str,
    depth: u8,
    dispatch: Dispatch,
    out: &mut Vec<Command>,
) {
    match dispatch {
        Dispatch::Output(Some(output)) => say_output(state, session_id, name, &output),
        Dispatch::Output(None) => {
            say(state, session_id, msg!("slash.output", name = name, output = msg!("slash.no_output")));
        }
        Dispatch::Alias(_) if depth >= MAX_DEPTH => say(state, session_id, msg!("slash.alias_loop", name = name)),
        Dispatch::Alias(target) => {
            // `/target`, however the gateway spells it (a leading slash is not a second one).
            let line = format!("/{} {arg}", target.trim_start_matches('/'));
            let resolved = resolve(state.slash.catalog(session_id), &line);
            run(state, session_id, input_id, resolved, depth + 1, out);
        }
        Dispatch::Send { message, display, notice } => {
            if let Some(notice) = notice.filter(|n| !n.trim().is_empty()) {
                say_output(state, session_id, name, notice.trim());
            }
            if !message.trim().is_empty() {
                // Its own id, derived from the send that asked for it.
                composer::send_message(
                    state,
                    session_id,
                    format!("{input_id}:send"),
                    message.trim().to_owned(),
                    display,
                    out,
                );
            }
        }
        Dispatch::Prefill { message, notice } => {
            if let Some(notice) = notice.filter(|n| !n.trim().is_empty()) {
                say_output(state, session_id, name, notice.trim());
            }
            // What the user has typed since is not overwritten.
            if state.drafts.get(session_id).is_none_or(|d| d.trim().is_empty()) {
                state.drafts.insert(session_id.to_owned(), message);
            }
        }
    }
}

// ── /new ────────────────────────────────────────────────────────────────────

/// `session.create` answered: the new session is opened from its snapshot, like a resumed one.
pub(crate) fn create_answered(
    state: &mut State,
    session_id: &str,
    profile: Option<String>,
    result: Result<Value, Failure>,
    out: &mut Vec<Command>,
) {
    match result {
        Ok(snapshot) => {
            let Some(new_id) = snapshot.get("session_id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                return say(state, session_id, msg!("slash.error", why = msg!("slash.invalid_create")));
            };
            // Shown unless the user went elsewhere while the gateway made it.
            let show = state.active_session.as_deref() == Some(session_id);
            crate::adopt_new_session(state, new_id, &snapshot, profile, show, out);
        }
        Err(e) => say(state, session_id, failure_said("new", &e)),
    }
}
