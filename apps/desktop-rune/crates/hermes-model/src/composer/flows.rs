//! The composer beyond typing, as the app drives it: the history of what was sent, a queued prompt
//! opened for editing, the next queued prompt taken, a large paste, and a typed answer to a
//! question that waits.

use super::queue::EditState;
use super::{ComposeEvent, LARGE_PASTE_CHARS, is_large_paste};
use crate::support::{answer, call, calls, ready, refused};
use crate::{Command, Event, State, Tag, step};
use serde_json::{Value, json};

fn pending(rows: Value) -> Value {
    json!({"session_id": "s1", "messages": [
        {"role": "user", "content": "satu"}, {"role": "assistant", "content": "ok"},
        {"role": "user", "content": "dua"}, {"role": "assistant", "content": "ya"}],
        "revision": 4, "execution_generation": 8, "running": true, "last_sequence": 10, "replay_epoch": "e1",
        "info": {}, "prompts": [], "pending": rows})
}

fn queued(id: &str, text: &str, controls: &[&str]) -> Value {
    json!({"admission_id": id, "status": "queued", "text": text, "controls": controls})
}

/// `s1` open and running a turn, with a queue behind it.
fn session(rows: Vec<Value>) -> State {
    let mut state = State::default();
    ready(&mut state);
    let read = step(&mut state, Event::OpenSession { session_id: "s1".into() });
    let (tag, _) = call(&read, "session.resume");
    answer(&mut state, tag, Ok(pending(Value::Array(rows))));
    state
}

fn say(state: &mut State, event: ComposeEvent) -> Vec<Command> {
    step(state, Event::Compose(event))
}

fn draft(state: &State) -> String {
    state.drafts.get("s1").cloned().unwrap_or_default()
}

fn type_(state: &mut State, text: &str) {
    step(state, Event::DraftChanged { session_id: "s1".into(), text: text.into() });
}

fn older(state: &mut State) {
    say(state, ComposeEvent::HistoryOlder { session_id: "s1".into() });
}

fn newer(state: &mut State) {
    say(state, ComposeEvent::HistoryNewer { session_id: "s1".into() });
}

#[test]
fn up_and_down_walk_what_was_sent_and_bring_the_draft_back() {
    let mut state = session(vec![]);
    type_(&mut state, "sedang kuketik");
    older(&mut state);
    assert_eq!(draft(&state), "dua", "the newest first");
    older(&mut state);
    assert_eq!(draft(&state), "satu");
    older(&mut state);
    assert_eq!(draft(&state), "satu", "the oldest stays");
    newer(&mut state);
    assert_eq!(draft(&state), "dua");
    newer(&mut state);
    assert_eq!(draft(&state), "sedang kuketik", "past the newest, what was typed comes back");
    assert!(!super::history::browsing(&state, "s1"));
    // Down with no walk does nothing.
    newer(&mut state);
    assert_eq!(draft(&state), "sedang kuketik");
}

#[test]
fn a_send_ends_the_walk_and_a_session_with_no_history_has_none_to_walk() {
    let mut state = session(vec![]);
    older(&mut state);
    assert!(super::history::browsing(&state, "s1"));
    step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i1".into() });
    assert!(!super::history::browsing(&state, "s1"));

    let mut empty = State::default();
    ready(&mut empty);
    let read = step(&mut empty, Event::OpenSession { session_id: "s1".into() });
    let (tag, _) = call(&read, "session.resume");
    answer(&mut empty, tag, Ok(json!({"session_id": "s1", "messages": [], "revision": 1, "info": {}, "prompts": []})));
    older(&mut empty);
    assert_eq!(draft(&empty), "");
    assert!(!super::history::browsing(&empty, "s1"));
}

#[test]
fn the_queue_opens_only_the_rows_the_gateway_lets_be_edited() {
    let mut state = session(vec![queued("a1", "tidak bisa", &["steer"]), queued("a2", "bisa", &["steer", "replace"])]);
    type_(&mut state, "ketikanku");
    say(&mut state, ComposeEvent::EditQueued { session_id: "s1".into(), admission_id: Some("a1".into()) });
    assert!(super::queue::editing(&state, "s1").is_none(), "no `replace`: not assumed");
    assert!(!super::queue::can_edit(&state, "s1", "a1") && super::queue::can_edit(&state, "s1", "a2"));
    // The newest editable one opens, and what was typed is kept for later.
    say(&mut state, ComposeEvent::EditQueued { session_id: "s1".into(), admission_id: None });
    assert_eq!(draft(&state), "bisa");
    assert_eq!(super::queue::editing(&state, "s1").map(|e| e.admission_id.as_str()), Some("a2"));
    say(&mut state, ComposeEvent::CancelQueueEdit { session_id: "s1".into() });
    assert_eq!(draft(&state), "ketikanku", "ending the edit gives back what was typed");
    assert!(super::queue::editing(&state, "s1").is_none());
}

#[test]
fn saving_an_edit_replaces_the_row_and_a_lost_answer_is_retried_with_the_same_identity() {
    let mut state = session(vec![queued("a1", "pertama", &["replace"]), queued("a2", "kedua", &["replace"])]);
    type_(&mut state, "draf");
    say(&mut state, ComposeEvent::EditQueued { session_id: "s1".into(), admission_id: Some("a1".into()) });
    type_(&mut state, "pertama diubah");
    // Enter in the field saves the edit and sends nothing else.
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "save-1".into() });
    assert!(out.iter().all(|c| !matches!(c, Command::Submit { .. })), "{out:?}");
    let (tag, params) = call(&out, "prompt.replace_queued");
    assert_eq!(
        params,
        json!({"session_id": "s1", "admission_id": "a1", "submission_id": "save-1", "text": "pertama diubah"})
    );
    assert_eq!(super::queue::editing(&state, "s1").map(|e| e.state.clone()), Some(EditState::Saving));
    // Saving twice at once sends once.
    assert!(step(&mut state, Event::Send { session_id: "s1".into(), input_id: "save-2".into() }).is_empty());

    // The answer never came (the connection dropped): the edit stays, and saving again is the
    // same submission, so the owner replays it instead of admitting it twice.
    answer(&mut state, tag, Err(crate::Failure::new("timed out")));
    assert!(matches!(super::queue::editing(&state, "s1").map(|e| e.state.clone()), Some(EditState::Failed(_))));
    assert_eq!(draft(&state), "pertama diubah", "what was typed is not lost");
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "save-3".into() });
    let (tag, params) = call(&out, "prompt.replace_queued");
    assert_eq!(params["submission_id"], "save-1");
    // Another text is another submission.
    answer(&mut state, tag, Err(refused("admission_conflict")));
    type_(&mut state, "pertama diubah lagi");
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "save-4".into() });
    let (tag, params) = call(&out, "prompt.replace_queued");
    assert_eq!(params["submission_id"], "save-4");

    // Accepted: the edit ends and the draft that was there before comes back.
    answer(&mut state, tag, Ok(json!({"status": "queued", "admission_id": "a3"})));
    assert!(super::queue::editing(&state, "s1").is_none());
    assert_eq!(draft(&state), "draf");
}

#[test]
fn an_edit_of_a_row_that_started_is_refused_and_kept_and_an_unchanged_one_sends_nothing() {
    let mut state = session(vec![queued("a1", "pertama", &["replace"])]);
    say(&mut state, ComposeEvent::EditQueued { session_id: "s1".into(), admission_id: None });
    // Unchanged: nothing is sent; the edit just ends.
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "s-1".into() });
    assert!(calls(&out, "prompt.replace_queued").is_empty());
    assert!(super::queue::editing(&state, "s1").is_none());

    say(&mut state, ComposeEvent::EditQueued { session_id: "s1".into(), admission_id: None });
    type_(&mut state, "diubah");
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "s-2".into() });
    let (tag, _) = call(&out, "prompt.replace_queued");
    answer(&mut state, tag, Err(refused("admission_started")));
    let edit = super::queue::editing(&state, "s1").cloned().expect("kept");
    // The gateway's code is said in words.
    assert!(matches!(&edit.state, EditState::Failed(t) if t.name() == Some("queue.refused.started")));
    assert_eq!(draft(&state), "diubah");
    // The turn took the row meanwhile: saving says it is gone, and sends nothing.
    let epoch = state.epoch();
    let frame: hermes_wire::EventFrame = serde_json::from_value(json!({"type": "session.info", "session_id": "s1",
        "payload": {"pending": [{"admission_id": "a1", "status": "started", "text": "pertama", "controls": ["replace"]}]}}))
    .expect("a frame");
    step(&mut state, Event::Gateway { epoch, event: hermes_gateway::GatewayEvent::Event { frame, replayed: false } });
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "s-3".into() });
    assert!(calls(&out, "prompt.replace_queued").is_empty());
    // The edit ends and its text stays in the field, so it is not lost and Enter sends it as a
    // message of its own; the reason is said.
    assert!(super::queue::editing(&state, "s1").is_none());
    assert_eq!(draft(&state), "diubah");
    assert_eq!(state.session("s1").and_then(|o| o.control_error.as_ref()).and_then(|t| t.name()), Some("queue.gone"));
    let out = step(&mut state, Event::SendQueued { session_id: "s1".into(), input_id: "s-4".into() });
    assert!(out.iter().any(|c| matches!(c, Command::Submit { params, .. } if params["text"] == "diubah")), "{out:?}");
}

#[test]
fn up_and_down_move_between_queued_prompts_while_one_is_open() {
    let rows =
        vec![queued("a1", "satu", &["replace"]), queued("a2", "dua", &["replace"]), queued("a3", "tiga", &["replace"])];
    let mut state = session(rows);
    say(&mut state, ComposeEvent::EditQueued { session_id: "s1".into(), admission_id: None });
    assert_eq!(draft(&state), "tiga");
    let step_ =
        |state: &mut State, newer: bool| say(state, ComposeEvent::StepQueueEdit { session_id: "s1".into(), newer });
    step_(&mut state, false);
    assert_eq!(draft(&state), "dua");
    step_(&mut state, false);
    step_(&mut state, false);
    assert_eq!(draft(&state), "satu", "the oldest stays");
    step_(&mut state, true);
    step_(&mut state, true);
    assert_eq!(draft(&state), "tiga");
    // Past the newest the edit ends.
    step_(&mut state, true);
    assert!(super::queue::editing(&state, "s1").is_none());
}

#[test]
fn a_row_is_moved_to_the_back_with_the_same_text() {
    let mut state = session(vec![queued("a1", "pertama", &["replace"]), queued("a2", "kedua", &["steer"])]);
    let moved = |state: &mut State, id: &str| {
        say(
            state,
            ComposeEvent::MoveQueuedToBack {
                session_id: "s1".into(),
                admission_id: id.into(),
                submission_id: "m-1".into(),
            },
        )
    };
    let out = moved(&mut state, "a1");
    let (tag, params) = call(&out, "prompt.replace_queued");
    assert_eq!(params, json!({"session_id": "s1", "admission_id": "a1", "submission_id": "m-1", "text": "pertama"}));
    // A row the gateway offers no `replace` for is not moved.
    assert!(moved(&mut state, "a2").is_empty());
    answer(&mut state, tag, Err(refused("queue_full")));
    assert!(state.session("s1").is_some_and(|o| o.control_error.is_some()), "a refusal is said");
}

#[test]
fn the_next_queued_prompt_is_steered_in_or_a_message_that_never_went_is_sent_again() {
    let mut state = session(vec![queued("a1", "pertama", &["replace"]), queued("a2", "kedua", &["steer"])]);
    let out = say(&mut state, ComposeEvent::TakeNextQueued { session_id: "s1".into() });
    let params = call(&out, "prompt.steer_queued").1;
    assert_eq!(params["admission_id"], "a2", "the first row that offers a steer");

    // Nothing to steer into (idle): a message that never reached the gateway goes again.
    let mut idle = State::default();
    ready(&mut idle);
    let read = step(&mut idle, Event::OpenSession { session_id: "s1".into() });
    let (tag, _) = call(&read, "session.resume");
    answer(
        &mut idle,
        tag,
        Ok(json!({"session_id": "s1", "messages": [], "revision": 1, "info": {}, "prompts": [], "running": false})),
    );
    type_(&mut idle, "pesan");
    let out = step(&mut idle, Event::Send { session_id: "s1".into(), input_id: "n1".into() });
    assert_eq!(out.iter().filter(|c| matches!(c, Command::Submit { .. })).count(), 1);
    let epoch = idle.epoch();
    step(
        &mut idle,
        Event::Gateway {
            epoch,
            event: hermes_gateway::GatewayEvent::Submission(hermes_gateway::SubmissionEvent::Deferred {
                input_id: "n1".into(),
                reason: "offline".into(),
            }),
        },
    );
    let out = say(&mut idle, ComposeEvent::TakeNextQueued { session_id: "s1".into() });
    assert!(out.iter().any(|c| matches!(c, Command::RetryInput { input_id } if input_id == "n1")), "{out:?}");
}

#[test]
fn a_large_paste_becomes_a_text_attachment_with_a_title_preview() {
    assert!(!is_large_paste(&"a".repeat(LARGE_PASTE_CHARS)) && is_large_paste(&"a".repeat(LARGE_PASTE_CHARS + 1)));
    // Characters, not bytes.
    assert!(!is_large_paste(&"é".repeat(LARGE_PASTE_CHARS)));
    let mut state = session(vec![]);
    let text = format!("{}{}", "x".repeat(1_500), "y".repeat(2_000));
    let out = say(&mut state, ComposeEvent::PasteText { session_id: "s1".into(), id: "p1".into(), text: text.clone() });
    let (tag, params) = call(&out, "file.attach");
    assert_eq!(params["name"], "pasted_content_p1.txt");
    assert!(params["data_url"].as_str().is_some_and(|u| u.starts_with("data:text/plain;base64,")));
    let chip = &state.composers["s1"].attachments[0];
    assert_eq!(chip.pasted, Some(3_500));
    // Held while it stages.
    type_(&mut state, "ringkas ini");
    assert!(step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i1".into() }).is_empty());
    answer(&mut state, tag, Ok(json!({"attached": true, "ref_text": "@file:pasted_content_p1.txt"})));
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i1".into() });
    let submit =
        out.iter().find_map(|c| if let Command::Submit { params, .. } = c { Some(params.clone()) } else { None });
    let submit = submit.expect("sent");
    assert_eq!(submit["text"], "@file:pasted_content_p1.txt ringkas ini");
    let preview = submit["title_preview"].as_str().expect("a preview");
    assert_eq!(preview.chars().count(), 1_000, "the gateway keeps the first 1,000 characters");
    assert!(preview.starts_with("xxxx") && text.starts_with(preview));
}

#[test]
fn a_paste_over_the_size_a_file_may_be_fails_where_the_chip_is() {
    let mut state = session(vec![]);
    let huge = "z".repeat(super::FILE_MAX_BYTES + 1);
    let out = say(&mut state, ComposeEvent::PasteText { session_id: "s1".into(), id: "p2".into(), text: huge.clone() });
    assert!(calls(&out, "file.attach").is_empty());
    // Nothing is lost: the text is in the field and the reason is said.
    assert!(state.composers["s1"].attachments.is_empty());
    assert_eq!(draft(&state), huge);
    assert!(state.session("s1").is_some_and(|o| o.control_error.is_some()));
}

#[test]
fn a_pasted_text_the_gateway_refuses_goes_into_the_field_after_what_is_typed() {
    let mut state = session(vec![]);
    type_(&mut state, "sebelumnya");
    let out = say(
        &mut state,
        ComposeEvent::PasteText { session_id: "s1".into(), id: "p3".into(), text: "isi tempelan".into() },
    );
    let (tag, _) = call(&out, "file.attach");
    answer(&mut state, tag, Err(refused("disk full")));
    assert!(state.composers["s1"].attachments.is_empty(), "the chip goes");
    assert_eq!(draft(&state), "sebelumnya\nisi tempelan");
    assert!(state.session("s1").is_some_and(|o| o.control_error.is_some()));
    // A paste that was staged is not kept around: a later failure of nothing changes nothing.
    assert!(state.composers["s1"].pasting_is_empty());
}

#[test]
fn a_row_is_moved_to_the_back_once_while_the_first_move_is_out() {
    let mut state = session(vec![queued("a1", "satu", &["replace"]), queued("a2", "dua", &["replace"])]);
    let mv = |state: &mut State, id: &str| {
        say(
            state,
            ComposeEvent::MoveQueuedToBack {
                session_id: "s1".into(),
                admission_id: "a1".into(),
                submission_id: id.into(),
            },
        )
    };
    let first = mv(&mut state, "m-1");
    let (tag, _) = call(&first, "prompt.replace_queued");
    assert!(mv(&mut state, "m-2").is_empty(), "a second press while the first is out asks nothing");
    answer(&mut state, tag, Ok(json!({"status": "queued"})));
    assert_eq!(mv(&mut state, "m-3").len(), 1, "once answered, it can move again");
}

#[test]
fn a_typed_answer_whose_reply_never_comes_is_given_back_when_the_connection_changes() {
    let mut state = with_clarify(json!(["biru"]), false);
    type_(&mut state, "ungu tua");
    step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i1".into() });
    assert_eq!(draft(&state), "");
    step(&mut state, Event::SelectConnection { connection_id: Some("other".into()) });
    assert_eq!(state.drafts.get("s1").map(String::as_str), Some("ungu tua"), "the words are the user's");
}

fn with_clarify(choices: Value, multi: bool) -> State {
    let mut state = session(vec![]);
    let epoch = state.epoch();
    let frame: hermes_wire::EventFrame = serde_json::from_value(json!({"type": "clarify.request", "session_id": "s1",
        "execution_generation": 8, "payload": {"prompt_id": "q1", "question": "Warna?", "choices": choices,
        "multi_select": multi, "execution_generation": 8}}))
    .expect("a frame");
    step(&mut state, Event::Gateway { epoch, event: hermes_gateway::GatewayEvent::Event { frame, replayed: false } });
    state
}

fn answers(out: &[Command]) -> Vec<Value> {
    out.iter()
        .filter_map(|c| match c {
            Command::Call { method: "clarify.respond", params, .. } => Some(params.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_typed_text_answers_the_question_that_waits() {
    // A text that is a choice (case aside) answers with the choice, as it is spelt without the note.
    let mut state = with_clarify(json!(["biru (Recommended)", "hijau"]), false);
    type_(&mut state, "  BIRU ");
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i1".into() });
    let sent = answers(&out);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["answer"], "biru");
    assert_eq!(sent[0]["prompt_id"], "q1");
    assert!(out.iter().all(|c| !matches!(c, Command::Submit { .. })), "not also a message");
    assert_eq!(draft(&state), "");

    // Any other text is the free-text answer.
    let mut state = with_clarify(json!(["biru", "hijau"]), false);
    type_(&mut state, "ungu tua");
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i1".into() });
    assert_eq!(answers(&out)[0]["answer"], "ungu tua");
    // A question with no choices takes it too.
    let mut state = with_clarify(json!([]), false);
    type_(&mut state, "Dewi");
    assert_eq!(
        answers(&step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i1".into() }))[0]["answer"],
        "Dewi"
    );
}

#[test]
fn a_command_or_an_attachment_is_not_an_answer_and_a_failed_answer_gives_the_words_back() {
    // A command runs as a command; the question stays.
    let mut state = with_clarify(json!(["biru"]), false);
    type_(&mut state, "/status");
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i1".into() });
    assert!(answers(&out).is_empty() && !calls(&out, "slash.exec").is_empty());
    assert!(state.session("s1").is_some_and(|o| o.prompts.iter().all(|p| !p.answered)));

    // An attachment cannot be an answer: the message is queued behind the question.
    let mut state = with_clarify(json!(["biru"]), false);
    state.composers.entry("s1".into()).or_default().attachments.push(super::Attachment {
        id: "a1".into(),
        name: "x.txt".into(),
        kind: super::AttachKind::File,
        state: super::AttachState::Ready,
        path: None,
        mime: None,
        ref_text: Some("@file:x.txt".into()),
        pasted: None,
        preview: None,
    });
    type_(&mut state, "biru");
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i1".into() });
    assert!(answers(&out).is_empty());
    assert!(out.iter().any(|c| matches!(c, Command::Submit { params, .. } if params["queued"] == true)));

    // The answer is refused: the words are back in the draft, and the question stays answerable.
    let mut state = with_clarify(json!(["biru"]), false);
    type_(&mut state, "ungu");
    let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: "i1".into() });
    let tag = out
        .iter()
        .find_map(|c| match c {
            Command::Call { tag: tag @ Tag::AnswerPrompt { .. }, .. } => Some(tag.clone()),
            _ => None,
        })
        .expect("an answer");
    answer(&mut state, tag, Err(refused("stale")));
    assert_eq!(draft(&state), "ungu");
    assert!(state.session("s1").is_some_and(|o| o.prompts.iter().all(|p| !p.answered) && o.control_error.is_some()));
}

#[test]
fn an_approval_is_never_answered_by_typing() {
    let mut state = session(vec![]);
    let epoch = state.epoch();
    let frame: hermes_wire::EventFrame = serde_json::from_value(json!({"type": "approval.request", "session_id": "s1",
        "execution_generation": 8, "payload": {"prompt_id": "ap1", "command": "rm -rf x", "choices": ["once", "deny"],
        "execution_generation": 8}}))
    .expect("a frame");
    step(&mut state, Event::Gateway { epoch, event: hermes_gateway::GatewayEvent::Event { frame, replayed: false } });
    for word in ["once", "yes", "y", "run", "ok", "approve"] {
        type_(&mut state, word);
        let out = step(&mut state, Event::Send { session_id: "s1".into(), input_id: format!("i-{word}") });
        assert!(
            out.iter().all(|c| !matches!(c, Command::Call { method: "approval.respond", .. })),
            "{word:?} must not approve: {out:?}"
        );
        assert!(state.session("s1").is_some_and(|o| o.prompts.iter().all(|p| !p.answered)));
    }
}
