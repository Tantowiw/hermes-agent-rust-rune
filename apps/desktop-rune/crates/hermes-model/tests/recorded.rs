//! Real frames through the model: the recording of an isolated gateway
//! (`crates/hermes-wire/tests/fixtures/recorded.json`: reasoning, tools, an approval, a clarify,
//! a refused turn, a steered and interrupted turn) played into `step` in wire order. What the
//! model builds live must be what the gateway itself says the session holds at the end (its last
//! `session.resume`): every prompt once, every reply's final text, every tool paired with its
//! result, nothing left waiting. (A steer another client sent shows only after a re-read: no
//! event carries its text.)

use hermes_gateway::{GatewayEvent, Status};
use hermes_model::transcript::{AssistantState, Entry, Transcript};
use hermes_model::{Command, Event, State, Tag, step};
use hermes_wire::EventFrame;
use serde_json::Value;
use std::collections::BTreeMap;

const RECORDED: &str = include_str!("../../hermes-wire/tests/fixtures/recorded.json");
const RECORDED_V0_23_4: &str = include_str!("../../hermes-wire/tests/fixtures/recorded-v0.23.4.json");

struct Recording {
    /// `(dir, frame)` in wire order.
    frames: Vec<(String, Value)>,
    /// Request id → method.
    methods: BTreeMap<String, String>,
}

impl Recording {
    fn load(text: &str) -> Recording {
        let doc: Value = serde_json::from_str(text).expect("JSON");
        let frames: Vec<(String, Value)> = doc["frames"]
            .as_array()
            .expect("frames")
            .iter()
            .map(|f| (f["dir"].as_str().expect("dir").to_owned(), f["frame"].clone()))
            .collect();
        let methods = frames
            .iter()
            .filter(|(d, f)| d == "out" && f.get("method").is_some())
            .map(|(_, f)| (f["id"].to_string(), f["method"].as_str().unwrap_or_default().to_owned()))
            .collect();
        Recording { frames, methods }
    }

    /// The results of `method`, in order, with their frame index.
    fn results(&self, method: &str) -> Vec<(usize, Value)> {
        self.frames
            .iter()
            .enumerate()
            .filter(|(_, (d, f))| d == "in" && self.methods.get(&f["id"].to_string()).is_some_and(|m| m == method))
            .filter_map(|(i, (_, f))| Some((i, f.get("result")?.clone())))
            .collect()
    }
}

/// What a reader sees, in order: prompts, replies with text, failed turns (live, the reply that
/// failed; stored, the gateway's `failed_turn` row), tools (with whether a result came).
fn sequence(t: &Transcript) -> Vec<(char, String)> {
    t.rows
        .iter()
        .filter_map(|r| match &r.entry {
            Entry::User(u) => Some(('U', u.text.clone())),
            Entry::Assistant(a) if matches!(a.state, AssistantState::Failed { .. }) => Some(('F', a.text.clone())),
            Entry::Notice { kind, text } if kind == "failed_turn" => Some(('F', text.english())),
            Entry::Assistant(a) if !a.text.is_empty() => Some(('A', a.text.clone())),
            Entry::Tool(tool) => Some(('T', format!("{} {}", tool.name, tool.result.is_some()))),
            _ => None,
        })
        .collect()
}

#[test]
fn the_live_transcript_of_a_recorded_session_is_what_the_gateway_holds() {
    replay(RECORDED);
}

#[test]
fn an_older_gateways_session_builds_the_same_way() {
    replay(RECORDED_V0_23_4);
}

fn replay(text: &str) {
    let rec = Recording::load(text);
    let (created_at, created) = rec.results("session.create").into_iter().next().expect("a session.create");
    let sid = created["session_id"].as_str().expect("session_id").to_owned();

    let mut state = State::default();
    step(&mut state, Event::Gateway { epoch: 0, event: GatewayEvent::Status(Status::Ready) });
    let read = step(&mut state, Event::OpenSession { session_id: sid.clone() });
    let tag = read
        .iter()
        .find_map(|c| match c {
            Command::Call { tag: tag @ Tag::ReadSession { .. }, .. } => Some(tag.clone()),
            _ => None,
        })
        .expect("a read");
    step(&mut state, Event::Answered { tag, result: Ok(created) });

    // Every event after the session existed, as the socket delivered it.
    let mut delivered = 0;
    for (_, f) in rec.frames.iter().skip(created_at + 1).filter(|(d, f)| d == "in" && f["method"] == "event") {
        let frame: EventFrame = serde_json::from_value(f["params"].clone()).expect("an envelope");
        if frame.session_id.as_deref() == Some(sid.as_str()) {
            delivered += 1;
        }
        step(&mut state, Event::Gateway { epoch: 0, event: GatewayEvent::Event { frame, replayed: false } });
    }
    assert!(delivered > 100, "{delivered} events");

    let (_, last) = rec.results("session.resume").into_iter().last().expect("a final resume");
    let truth = Transcript::from_messages(last["messages"].as_array().expect("messages"));
    let open = state.session(&sid).expect("open");
    let mut live = sequence(&open.transcript);
    let mut stored = sequence(&truth);
    // A steer reaches the transcript as a user message, but no event carries it: only its
    // sender's `session.steer` answer and the next read. The recorder steered, not this model.
    let steered: Vec<String> =
        rec.results("session.steer").into_iter().filter_map(|(_, r)| Some(r["text"].as_str()?.to_owned())).collect();
    assert!(!steered.is_empty(), "the recording steers once");
    stored.retain(|(kind, text)| *kind != 'U' || !steered.contains(text));
    // A reply still streaming when the snapshot was taken may not be stored yet.
    let streaming = open.transcript.rows.iter().rev().find_map(|r| match &r.entry {
        Entry::Assistant(a) if a.state == AssistantState::Streaming => Some(a.text.clone()),
        _ => None,
    });
    if live.len() == stored.len() + 1 && live.last().map(|(_, t)| t) == streaming.as_ref() {
        live.pop();
    }
    // The same rows in the same order. A turn the provider refused shows the gateway's whole
    // explanation live (as Electron does); the stored `failed_turn` row keeps its last paragraph.
    assert_eq!(live.len(), stored.len(), "{live:#?}\n{stored:#?}");
    let mut differ = 0;
    for (l, s) in live.iter().zip(&stored) {
        assert_eq!(l.0, s.0, "row kinds in order: {live:#?}\n{stored:#?}");
        if l != s {
            assert!(l.0 == 'F' && l.1.ends_with(s.1.as_str()), "live {l:?}, stored {s:?}");
            differ += 1;
        }
    }
    assert_eq!(differ, 1, "only the refused turn differs");
    assert!(open.prompts.is_empty(), "nothing left waiting: {:?}", open.prompts);
    // The recording ends during the steered turn's continuation: the gateway still runs it
    // (its last snapshot says `running`), so its reply is still streaming here, and nothing else.
    let running = last["running"].as_bool() == Some(true);
    let streaming = open
        .transcript
        .rows
        .iter()
        .filter(|r| matches!(&r.entry, Entry::Assistant(a) if a.state == AssistantState::Streaming))
        .count();
    assert_eq!((open.transcript.live.is_some(), streaming), (running, usize::from(running)));
    assert!(
        open.transcript.rows.iter().any(|r| matches!(&r.entry, Entry::Assistant(a) if !a.reasoning.is_empty())),
        "reasoning kept"
    );
    assert!(open.transcript.queued.is_empty());

    // The same snapshot delivered as a re-subscription mid-turn (`Resumed`): the store already
    // holds the running turn's finished rows, and none of them doubles. What remains live is at
    // most the reply still streaming that the store has not written yet.
    let streaming_now = streaming;
    let resumed = GatewayEvent::Resumed { session_id: sid.clone(), snapshot: last.clone() };
    step(&mut state, Event::Gateway { epoch: 0, event: resumed });
    let after = sequence(&state.session(&sid).expect("open").transcript);
    let mut expected = sequence(&truth);
    if after.len() == expected.len() + 1 {
        let (kind, text) = after.last().expect("a row").clone();
        assert_eq!((kind, open_streaming_text(&state, &sid)), ('A', Some(text)));
        expected.push(after.last().expect("a row").clone());
    }
    assert_eq!(after, expected);
    assert_eq!(usize::from(running), streaming_now, "still one reply streaming while the turn runs");
}

fn open_streaming_text(state: &State, sid: &str) -> Option<String> {
    state.session(sid)?.transcript.rows.iter().find_map(|r| match &r.entry {
        Entry::Assistant(a) if a.state == AssistantState::Streaming => Some(a.text.clone()),
        _ => None,
    })
}
