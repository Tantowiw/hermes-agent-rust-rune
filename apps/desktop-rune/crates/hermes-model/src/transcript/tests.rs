//! The stream and hydration rules of the React renderer (`use-message-stream`'s
//! `duplicate-delivery-120104`, `interim-sealing`, `interrupted-reply`, `heartbeat-complete-reorder`,
//! `late-tool-events`, ... cases; `lib/chat-messages/hydration.ts`), as behaviour of [`Transcript`].

use super::*;
use serde_json::json;

fn delta(t: &mut Transcript, text: &str, segment: u64, offset: u64) {
    t.apply("message.delta", &json!({"text": text, "turn_id": "t1", "segment": segment, "offset": offset}), Some("a1"));
}

fn start(t: &mut Transcript) {
    t.start(Some("a1"), &json!({"turn_id": "t1"}), Some(1), &[]);
}

/// What the user sees: `(kind, text)` per row, then the queued inputs.
fn seen(t: &Transcript) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = t
        .rows
        .iter()
        .map(|r| match &r.entry {
            Entry::User(u) => ("user".into(), u.text.clone()),
            Entry::Assistant(a) => (state_name(&a.state), a.text.clone()),
            Entry::Tool(tool) => (format!("tool:{}", if tool.running { "running" } else { "done" }), tool.name.clone()),
            Entry::Notice { kind, text } => (format!("notice:{kind}"), text.english()),
        })
        .collect();
    out.extend(t.queued.iter().map(|u| ("queued".to_owned(), u.text.clone())));
    out
}

fn row(kind: &str, text: &str) -> (String, String) {
    (kind.to_owned(), text.to_owned())
}

const COMPLETE: &str = "Complete { outcome: None }";

#[test]
fn a_re_sent_chunk_never_paints_twice_and_an_overlap_keeps_only_its_tail() {
    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "Halo ", 0, 0);
    delta(&mut t, "dunia", 0, 5);
    delta(&mut t, "Halo ", 0, 0);
    delta(&mut t, "dunia", 0, 5);
    delta(&mut t, "unia!", 0, 6);
    assert_eq!(seen(&t), [row("Streaming", "Halo dunia!")]);
}

#[test]
fn offsets_count_utf16_like_the_wire() {
    let mut t = Transcript::default();
    // Each emoji is two UTF-16 units: the re-sent second one starts at offset 2, not 1.
    delta(&mut t, "🙂🙂", 0, 0);
    delta(&mut t, "🙂", 0, 2);
    delta(&mut t, "!", 0, 4);
    assert_eq!(seen(&t)[0].1, "🙂🙂!");
}

#[test]
fn a_re_sent_start_is_not_a_new_turn_even_without_a_turn_id() {
    // Both recordings send `message.start` with an empty payload: the admission identifies it.
    let mut t = Transcript::default();
    assert!(t.start(Some("a1"), &json!({}), Some(1), &[]));
    t.apply("message.delta", &json!({"text": "Halo "}), Some("a1"));
    assert!(!t.start(Some("a1"), &json!({}), Some(1), &[]));
    t.apply("message.delta", &json!({"text": "dunia"}), Some("a1"));
    t.apply("message.complete", &json!({"text": "Halo dunia"}), Some("a1"));
    assert_eq!(seen(&t), [row(COMPLETE, "Halo dunia")]);
}

#[test]
fn an_interim_seal_then_more_text_then_the_completion_paints_each_once() {
    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "Satu.", 0, 0);
    t.apply("message.interim", &json!({"text": "Satu.", "turn_id": "t1", "segment": 0}), Some("a1"));
    t.apply("message.interim", &json!({"text": "Satu.", "turn_id": "t1", "segment": 0}), Some("a1"));
    delta(&mut t, "Dua.", 1, 0);
    t.apply("message.complete", &json!({"text": "Dua.", "outcome": "completed"}), Some("a1"));
    assert_eq!(seen(&t), [row("Interim", "Satu."), row("Complete { outcome: Some(\"completed\") }", "Dua.")]);
}

#[test]
fn a_completion_of_the_sealed_reply_settles_it_instead_of_pasting_a_copy() {
    // `interim-sealing` #63679: delta X, interim X, complete X is one bubble.
    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "Jawaban.", 0, 0);
    t.apply("message.interim", &json!({"text": "Jawaban.", "turn_id": "t1", "segment": 0}), Some("a1"));
    t.apply("message.complete", &json!({"text": "Jawaban."}), Some("a1"));
    assert_eq!(seen(&t), [row(COMPLETE, "Jawaban.")]);
}

#[test]
fn stop_during_a_tool_does_not_repeat_the_reply_before_it() {
    // `interrupted-reply`: the interrupted completion carries the text already shown.
    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "Let me check.", 0, 0);
    t.apply("tool.start", &json!({"tool_call_id": "c1", "tool_name": "terminal"}), Some("a1"));
    t.apply("message.complete", &json!({"text": "Let me check.", "outcome": "interrupted"}), Some("a1"));
    assert_eq!(
        seen(&t),
        [row("Complete { outcome: Some(\"interrupted\") }", "Let me check."), row("tool:done", "terminal")]
    );
    let Entry::Tool(tool) = &t.rows[1].entry else { panic!("a tool") };
    assert!(tool.stopped, "the turn ended before its result");
}

#[test]
fn an_interrupted_completion_never_shortens_what_was_shown() {
    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "Halo dunia yang", 0, 0);
    t.apply("message.complete", &json!({"text": "Halo dunia", "outcome": "interrupted"}), Some("a1"));
    assert_eq!(seen(&t)[0].1, "Halo dunia yang");
}

#[test]
fn a_completion_after_the_heartbeat_settled_the_turn_lands_on_the_same_bubble() {
    // `heartbeat-complete-reorder` V3: running:false came before message.complete.
    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "Halo dun", 0, 0);
    assert!(t.settle());
    t.apply("message.complete", &json!({"text": "Halo dunia"}), Some("a1"));
    assert_eq!(seen(&t), [row(COMPLETE, "Halo dunia")]);
}

#[test]
fn the_completion_text_is_authoritative_and_a_repeat_changes_nothing() {
    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "Halo dun", 0, 0);
    t.apply("message.complete", &json!({"text": "Halo dunia", "reasoning": "pikir"}), Some("a1"));
    t.apply("message.complete", &json!({"text": "Halo dunia"}), Some("a1"));
    assert_eq!(seen(&t), [row(COMPLETE, "Halo dunia")]);
    let Entry::Assistant(a) = &t.rows[0].entry else { panic!("assistant") };
    assert_eq!(a.reasoning, "pikir");
}

#[test]
fn status_lines_stay_out_of_the_bubbles() {
    let mut t = Transcript::default();
    start(&mut t);
    t.apply("reasoning.delta", &json!({"text": "pikir"}), Some("a1"));
    t.apply("agent.print", &json!({"text": "🔧 routed"}), Some("a1"));
    delta(&mut t, "Halo", 0, 0);
    t.apply("status.update", &json!({"kind": "lifecycle", "text": "menunggu"}), Some("a1"));
    assert_eq!(t.status.as_deref(), Some("menunggu"));
    delta(&mut t, " dunia", 0, 4);
    t.apply("message.complete", &json!({"text": "Halo dunia"}), Some("a1"));
    assert_eq!(seen(&t), [row(COMPLETE, "Halo dunia")]);
    assert_eq!(t.status, None, "the status line ends with the turn");
}

#[test]
fn another_admissions_completion_ends_nothing() {
    // The recording: a queued prompt is cancelled (empty completion) while the turn runs,
    // with and without a reply streaming.
    for streaming in [true, false] {
        let mut t = Transcript::default();
        start(&mut t);
        if streaming {
            delta(&mut t, "Halo", 0, 0);
        } else {
            t.apply("tool.start", &json!({"tool_call_id": "c1", "tool_name": "terminal"}), Some("a1"));
        }
        let ended = t.apply("message.complete", &json!({"text": "", "outcome": "cancelled"}), Some("queued"));
        assert!(!ended && t.live.is_some(), "streaming={streaming}");
    }
}

#[test]
fn a_new_turns_deltas_end_the_interrupted_ones_reply_wherever_it_is() {
    // The recording: a turn is interrupted mid-reply, a status line follows, then its steer
    // continues as a new turn (a new `turn_id`, no `message.start`).
    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "Halo", 0, 0);
    t.apply("agent.print", &json!({"text": "⚡ Interrupted"}), Some("a1"));
    t.apply("message.delta", &json!({"text": "Jawaban", "turn_id": "t2", "segment": 0, "offset": 0}), Some("a1"));
    assert_eq!(seen(&t), [row("Settled", "Halo"), row("Streaming", "Jawaban")]);
}

#[test]
fn the_end_of_a_turn_stops_its_tools_and_tool_generating_makes_no_row() {
    let mut t = Transcript::default();
    start(&mut t);
    t.apply("tool.generating", &json!({"name": "terminal"}), Some("a1"));
    assert_eq!(t.live.as_ref().and_then(|l| l.generating.as_deref()), Some("terminal"));
    assert!(t.rows.is_empty(), "a tool being prepared is not a row");
    t.apply("tool.start", &json!({"tool_call_id": "c1", "tool_name": "terminal"}), Some("a1"));
    t.apply("message.complete", &json!({"text": "selesai"}), Some("a1"));
    let Entry::Tool(tool) = &t.rows[0].entry else { panic!("tool") };
    assert!(!tool.running && tool.stopped);
}

#[test]
fn a_late_tool_completion_still_settles_its_call() {
    let mut t = Transcript::default();
    start(&mut t);
    t.apply("tool.start", &json!({"tool_call_id": "c9", "tool_name": "web"}), Some("a1"));
    t.apply("message.complete", &json!({"text": "Done"}), Some("a1"));
    t.apply(
        "tool.complete",
        &json!({"tool_call_id": "c9", "tool_name": "web", "result": "late", "is_error": true}),
        None,
    );
    let Entry::Tool(tool) = &t.rows[0].entry else { panic!("tool") };
    assert!(!tool.running && !tool.stopped && tool.error && tool.result.as_deref() == Some("late"));
}

#[test]
fn a_later_turn_reusing_a_call_id_gets_its_own_row() {
    let mut t = Transcript::default();
    start(&mut t);
    t.apply("tool.start", &json!({"tool_call_id": "call_0", "tool_name": "a"}), Some("a1"));
    t.apply("tool.complete", &json!({"tool_call_id": "call_0", "tool_name": "a", "result": "1"}), Some("a1"));
    t.apply("message.complete", &json!({"text": "x"}), Some("a1"));
    t.start(Some("a2"), &json!({}), Some(2), &[]);
    t.apply("tool.start", &json!({"tool_call_id": "call_0", "tool_name": "b"}), Some("a2"));
    let names: Vec<String> = t
        .rows
        .iter()
        .filter_map(|r| match &r.entry {
            Entry::Tool(tool) => Some(format!("{}:{}", tool.name, tool.result.as_deref().unwrap_or("-"))),
            _ => None,
        })
        .collect();
    assert_eq!(names, ["a:1", "b:-"]);
}

#[test]
fn a_deferred_tool_shows_as_the_tool_it_ran_live_and_hydrated() {
    let todos = json!({"todos": [{"id": "1", "content": "x", "status": "pending"}]});
    let one = json!({"calls": [{"name": "todo_list", "arguments": todos}]});
    assert_eq!(effective_tool_call("tool_call", &one), ("todo_list".to_owned(), todos.clone()));
    let legacy = json!({"name": "todo_list", "arguments": todos.to_string()});
    assert_eq!(effective_tool_call("tool_call", &legacy), ("todo_list".to_owned(), todos.clone()));
    let as_text = json!({"calls": json!([{"name": "todo_list", "arguments": todos}]).to_string()});
    assert_eq!(effective_tool_call("tool_call", &as_text).0, "todo_list");
    let batch = json!({"calls": [{"name": "a"}, {"name": "b"}]});
    assert_eq!(effective_tool_call("tool_call", &batch).0, "tool_call");

    let mut t = Transcript::default();
    start(&mut t);
    t.apply("tool.start", &json!({"tool_call_id": "c1", "tool_name": "tool_call", "args": one}), Some("a1"));
    assert_eq!(seen(&t), [row("tool:running", "todo_list")]);
}

#[test]
fn a_bubble_does_not_start_with_the_streams_blank_lines_and_an_empty_one_goes() {
    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "Saya cek dulu.", 0, 0);
    t.apply("tool.start", &json!({"tool_call_id": "c1", "tool_name": "todo_list"}), Some("a1"));
    delta(&mut t, "\n\nSelesai:", 0, 14);
    delta(&mut t, "\nlangkah dua", 0, 24);
    assert_eq!(seen(&t)[2].1, "Selesai:\nlangkah dua");

    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "\n\n", 0, 0);
    t.apply("message.complete", &json!({"text": ""}), Some("a1"));
    assert!(t.rows.is_empty(), "{:?}", seen(&t));
}

#[test]
fn a_failed_turn_keeps_its_error() {
    let mut t = Transcript::default();
    start(&mut t);
    t.apply("message.complete", &json!({"text": "", "status": "error", "error": "provider down"}), Some("a1"));
    assert_eq!(seen(&t), [row("Failed { error: \"provider down\" }", "")]);

    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "setengah", 0, 0);
    assert!(t.apply("error", &json!({"message": "boom"}), Some("a1")));
    assert_eq!(seen(&t), [row("Failed { error: \"boom\" }", "setengah")]);

    // The gateway gave no reason: ours, in the user's language (the error the gateway wrote is its own).
    for (kind, payload) in [("message.complete", json!({"text": "", "status": "error"})), ("error", json!({}))] {
        let mut t = Transcript::default();
        start(&mut t);
        t.apply(kind, &payload, Some("a1"));
        let failed = t.rows.iter().find_map(|r| match &r.entry {
            Entry::Assistant(a) => match &a.state {
                AssistantState::Failed { error } => Some(error.clone()),
                _ => None,
            },
            _ => None,
        });
        assert_eq!(failed.as_ref().and_then(|e| e.name()), Some("turn.failed"), "{kind}: {failed:?}");
    }
}

#[test]
fn hydration_follows_the_renderers_display_rules() {
    let messages = vec![
        json!({"role": "user", "content": [{"type": "text", "text": "cek "}, {"type": "text", "text": "ini"}],
               "display_metadata": {"submission_id": "in-1"}, "message_id": "adm-1", "row_id": 1, "timestamp": 10.5}),
        json!({"role": "user", "content": "scaffold", "display_kind": "hidden"}),
        json!({"role": "user", "content": "model copy", "display_metadata": "{\"model_only\": true}"}),
        json!({"role": "assistant", "content": "Saya cek.", "tool_calls": [
            {"id": "c1", "function": {"name": "terminal", "arguments": "{\"command\":\"ls\"}"}}]}),
        json!({"role": "tool", "tool_call_id": "c1", "content": "a.txt"}),
        json!({"role": "assistant", "content": "", "reasoning_content": "berpikir saja"}),
        json!({"role": "assistant", "content": "raw", "display_content": "ditampilkan"}),
        json!({"role": "assistant", "content": "", "display_kind": "failed_turn",
               "display_metadata": {"error": "provider down"}}),
    ];
    let t = Transcript::from_messages(&messages);
    assert_eq!(
        seen(&t),
        [
            row("user", "cek ini"),
            row(COMPLETE, "Saya cek."),
            row("tool:done", "terminal"),
            row(COMPLETE, ""),
            row(COMPLETE, "ditampilkan"),
            row("notice:failed_turn", "provider down"),
        ]
    );
    assert_eq!((t.rows[0].row_id, t.rows[0].timestamp), (Some(1), Some(10.5)));
    assert_eq!(t.input_ids().collect::<Vec<_>>(), ["in-1"]);
    let Entry::Tool(tool) = &t.rows[2].entry else { panic!("tool") };
    assert_eq!((tool.result.as_deref(), tool.args["command"].as_str()), (Some("a.txt"), Some("ls")));
    let ids: Vec<RowId> = t.rows.iter().map(|r| r.id).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "rows have distinct ids");
}

#[test]
fn a_snapshot_taken_mid_turn_keeps_the_live_reply_and_its_cursor() {
    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "Saya akan cek file itu", 0, 0);
    let id = t.rows[0].id;
    // A re-read while the turn runs: the store holds the prompt, not the unfinished reply.
    t.adopt(&[json!({"role": "user", "content": "cek"})], true, Some("a1"));
    delta(&mut t, " dulu.", 0, 22);
    // The re-sent head of the segment is still recognised.
    delta(&mut t, "Saya akan", 0, 0);
    assert_eq!(seen(&t), [row("user", "cek"), row("Streaming", "Saya akan cek file itu dulu.")]);
    assert_eq!(t.rows[1].id, id, "the reply keeps its identity");
    // Not running any more: the live turn is gone.
    t.adopt(&[json!({"role": "user", "content": "cek"}), json!({"role": "assistant", "content": "x"})], false, None);
    assert!(t.live.is_none());
    assert_eq!(seen(&t).len(), 2);
}

#[test]
fn a_prompt_another_client_queued_shows_once_when_it_starts() {
    let mut t = Transcript::default();
    let pending = vec![json!({"admission_id": "adm-7", "input_id": "web-1", "text": "dari Webapp"})];
    t.start(Some("adm-7"), &json!({}), Some(1), &pending);
    t.start(Some("adm-7"), &json!({}), Some(1), &pending);
    assert_eq!(seen(&t), [row("user", "dari Webapp")]);
}

#[test]
fn reasoning_stays_with_its_reply_on_every_turn() {
    let mut t = Transcript::default();
    for (admission, turn) in [("a1", "t1"), ("a2", "t2")] {
        t.start(Some(admission), &json!({"turn_id": turn}), Some(1), &[]);
        t.apply("reasoning.delta", &json!({"text": "pikir"}), Some(admission));
        let d = json!({"text": "Jawab", "turn_id": turn, "segment": 0, "offset": 0});
        t.apply("message.delta", &d, Some(admission));
        t.apply("message.complete", &json!({"text": "Jawab"}), Some(admission));
    }
    let replies: Vec<(&str, &str)> = t
        .rows
        .iter()
        .filter_map(|r| match &r.entry {
            Entry::Assistant(a) => Some((a.text.as_str(), a.reasoning.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(replies, [("Jawab", "pikir"), ("Jawab", "pikir")]);
}

#[test]
fn a_snapshot_holding_the_running_turns_rows_is_not_doubled() {
    let mut t = Transcript::default();
    start(&mut t);
    delta(&mut t, "Saya cek.", 0, 0);
    let tool = json!({"tool_call_id": "c1", "tool_name": "terminal"});
    t.apply("tool.start", &tool, Some("a1"));
    t.apply("tool.complete", &json!({"tool_call_id": "c1", "tool_name": "terminal", "result": "ok"}), Some("a1"));
    t.apply("message.interim", &json!({"text": "", "turn_id": "t1", "segment": 1}), Some("a1"));
    delta(&mut t, "Hasil", 2, 0);
    let live_ids: Vec<RowId> = t.rows.iter().map(|r| r.id).collect();
    // The store already wrote the prompt, the first reply and the tool; the last reply streams.
    let messages = [
        json!({"role": "user", "content": "cek", "message_id": "a1"}),
        json!({"role": "assistant", "content": "Saya cek.", "tool_calls": [{"id": "c1", "function": {"name": "terminal", "arguments": "{}"}}]}),
        json!({"role": "tool", "tool_call_id": "c1", "content": "ok"}),
    ];
    t.adopt(&messages, true, Some("a1"));
    assert_eq!(
        seen(&t),
        [row("user", "cek"), row("Interim", "Saya cek."), row("tool:done", "terminal"), row("Streaming", "Hasil")]
    );
    // The live rows keep their identities; the stream goes on where it was.
    assert_eq!(t.rows[1..].iter().map(|r| r.id).collect::<Vec<_>>(), live_ids);
    delta(&mut t, " baik.", 2, 5);
    t.apply("message.complete", &json!({"text": "Hasil baik."}), Some("a1"));
    assert_eq!(seen(&t).last(), Some(&row(COMPLETE, "Hasil baik.")));
    assert_eq!(seen(&t).len(), 4);
}

#[test]
fn a_final_after_a_reasoning_only_reply_and_a_tool_follows_the_tool() {
    let mut t = Transcript::default();
    start(&mut t);
    t.apply("reasoning.delta", &json!({"text": "rencana"}), Some("a1"));
    t.apply("tool.start", &json!({"tool_call_id": "c1", "tool_name": "terminal"}), Some("a1"));
    t.apply("tool.complete", &json!({"tool_call_id": "c1", "tool_name": "terminal", "result": "ok"}), Some("a1"));
    t.apply("message.complete", &json!({"text": "Sudah."}), Some("a1"));
    assert_eq!(seen(&t), [row("Interim", ""), row("tool:done", "terminal"), row(COMPLETE, "Sudah.")]);
}

#[test]
fn frames_after_the_turn_ended_open_nothing() {
    let mut t = Transcript::default();
    start(&mut t);
    let failed = json!({"text": "", "status": "error", "error": "HTTP 400"});
    t.apply("message.complete", &failed, Some("a1"));
    t.apply("error", &json!({"message": "HTTP 400"}), Some("a1"));
    t.apply("reasoning.available", &json!({"text": "ringkas"}), Some("a1"));
    t.apply("tool.generating", &json!({"name": "terminal"}), Some("a1"));
    assert_eq!(t.rows.len(), 1, "one failure: {:?}", seen(&t));
    assert!(t.live.is_none());
    // An error with no message still fails the turn.
    start(&mut t);
    assert!(t.apply("error", &json!({}), Some("a1")));
    assert!(
        matches!(&t.rows.last().expect("a row").entry, Entry::Assistant(a) if matches!(a.state, AssistantState::Failed { .. }))
    );
}

#[test]
fn a_re_read_keeps_the_ids_of_the_rows_it_reads_again() {
    let messages: Vec<Value> = (0..40)
        .map(|i| {
            if i % 2 == 0 {
                json!({"role": "user", "content": format!("tanya {i}"), "row_id": i})
            } else {
                json!({"role": "assistant", "content": format!("jawab {i}"), "row_id": i})
            }
        })
        .collect();
    let mut t = Transcript::from_messages(&messages);
    let ids: Vec<RowId> = t.rows.iter().map(|r| r.id).collect();
    // The same session read again, with one more turn at the end.
    let mut more = messages.clone();
    more.push(json!({"role": "user", "content": "tanya baru", "row_id": 40}));
    more.push(json!({"role": "assistant", "content": "jawab baru", "row_id": 41}));
    t.adopt(&more, false, None);
    let after: Vec<RowId> = t.rows.iter().map(|r| r.id).collect();
    assert_eq!(&after[..40], &ids[..], "what the view keyed by id (opened rows, heights) is kept");
    assert!(after[40..].iter().all(|id| !ids.contains(id)), "new rows get new ids: {after:?}");
    // A tool keeps its id by its call id, a reply with no store id by its text.
    let tool_turn = |result: &str| {
        vec![
            json!({"role": "user", "content": "jalankan"}),
            json!({"role": "assistant", "content": "Saya cek.", "tool_calls": [{"id": "c1", "function": {"name": "terminal", "arguments": "{}"}}]}),
            json!({"role": "tool", "tool_call_id": "c1", "content": result}),
        ]
    };
    let mut t = Transcript::from_messages(&tool_turn("ok"));
    let ids: Vec<RowId> = t.rows.iter().map(|r| r.id).collect();
    t.adopt(&tool_turn("ok lagi"), false, None);
    assert_eq!(t.rows.iter().map(|r| r.id).collect::<Vec<_>>(), ids);
}

/// An assistant row's state as the tests name it (a failure with its words in English).
fn state_name(state: &AssistantState) -> String {
    match state {
        AssistantState::Failed { error } => format!("Failed {{ error: {:?} }}", error.english()),
        other => format!("{other:?}"),
    }
}
