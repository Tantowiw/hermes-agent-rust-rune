//! The input journal through the gateway: journal first, retire on the receipt, keep on doubt,
//! retry byte for byte, never resend by itself; and the client's identity.

use crate::{Gateway, GatewayConfig, GatewayEvent, Output, Status, SubmissionEvent};
use hermes_platform::{ConnId, Effect, Input, Millis, Sensitive};
use hermes_proto::Timeout;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const STORE: &str = "journal-local";

struct H {
    gw: Gateway,
    effects: Vec<Effect>,
    events: Vec<GatewayEvent>,
    /// The durable store, as the driver keeps it.
    disk: BTreeMap<String, Vec<u8>>,
    /// Answer store effects at once (`false`: leave them pending).
    auto_store: bool,
    fail_puts: bool,
}

impl H {
    fn new() -> H {
        H {
            gw: Gateway::new(GatewayConfig::desktop("1.2.3")).with_journal(STORE),
            effects: vec![],
            events: vec![],
            disk: BTreeMap::new(),
            auto_store: true,
            fail_puts: false,
        }
    }

    fn take(&mut self, out: Output) {
        let mut answers = Vec::new();
        if self.auto_store {
            for effect in &out.effects {
                match effect {
                    Effect::KvPut { op, store, key, value } => {
                        assert_eq!(store, STORE);
                        let result = if self.fail_puts {
                            Err("disk full".to_owned())
                        } else {
                            self.disk.insert(key.clone(), value.0.clone());
                            Ok(())
                        };
                        answers.push(Input::KvDone { op: *op, result });
                    }
                    Effect::KvDelete { op, key, .. } => {
                        self.disk.remove(key);
                        answers.push(Input::KvDone { op: *op, result: Ok(()) });
                    }
                    _ => {}
                }
            }
        }
        self.effects.extend(out.effects);
        self.events.extend(out.events);
        for input in answers {
            self.feed(input);
        }
    }

    fn feed(&mut self, input: Input) {
        let out = self.gw.handle(Millis(0), input);
        self.take(out);
    }

    /// Start, discover, ticket, socket, ready.
    fn connect(&mut self) -> ConnId {
        let out = self.gw.start(Millis(0));
        self.take(out);
        let op = self.last(|e| match e {
            Effect::Discover { op, .. } => Some(*op),
            _ => None,
        });
        self.feed(Input::Discovered {
            op,
            url: "ws://127.0.0.1:1/api/ws".into(),
            api_origin: "http://127.0.0.1:1".into(),
            instance_id: "i".into(),
        });
        let op = self.last(|e| match e {
            Effect::MintTicket { op, .. } => Some(*op),
            _ => None,
        });
        self.feed(Input::TicketMinted { op, ticket: Sensitive("tk".into()) });
        let conn = self.last(|e| match e {
            Effect::WsOpen { conn, .. } => Some(*conn),
            _ => None,
        });
        self.feed(Input::WsOpened { conn, protocol: Some("hermes-gateway-v1".into()) });
        let ready = json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "gateway.ready", "payload": {}}});
        self.feed(Input::WsText { conn, text: ready.to_string().into() });
        assert_eq!(*self.gw.status(), Status::Ready);
        conn
    }

    fn last<T>(&self, pick: impl Fn(&Effect) -> Option<T>) -> T {
        self.effects.iter().rev().find_map(pick).expect("effect")
    }

    fn sent(&self, method: &str) -> Vec<Value> {
        self.effects
            .iter()
            .filter_map(|e| match e {
                Effect::WsSendText { text, .. } => serde_json::from_str::<Value>(text).ok(),
                _ => None,
            })
            .filter(|f| f["method"] == method)
            .collect()
    }

    fn submit(&mut self, id: &str, params: Value) {
        let out = self.gw.submit(Millis(0), id, params);
        self.take(out);
    }

    fn answer(&mut self, conn: ConnId, request: &Value, result: Result<Value, Value>) {
        let frame = match result {
            Ok(r) => json!({"jsonrpc": "2.0", "id": request["id"], "result": r}),
            Err(e) => json!({"jsonrpc": "2.0", "id": request["id"], "error": e}),
        };
        self.feed(Input::WsText { conn, text: frame.to_string().into() });
    }

    fn submissions(&self) -> Vec<SubmissionEvent> {
        self.events
            .iter()
            .filter_map(|e| match e {
                GatewayEvent::Submission(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }
}

fn receipt(session: &str, admission: &str, status: &str) -> Value {
    json!({"admission_id": admission, "ref": {"session_id": session, "profile_id": "p"}, "status": status,
           "authority_epoch": 1, "sequence": 3})
}

fn params() -> Value {
    json!({"session_id": "s1", "text": "halo", "submission_id": "stray", "queued": true})
}

#[test]
fn an_input_is_journaled_durably_before_it_goes_on_the_wire_and_retired_by_its_receipt() {
    let mut h = H::new();
    let conn = h.connect();
    h.auto_store = false;
    h.submit("in-1", params());
    let put = h.last(|e| match e {
        Effect::KvPut { op, key, value, .. } => Some((*op, key.clone(), value.clone())),
        _ => None,
    });
    assert_eq!(put.1, "in-1");
    assert!(h.sent("prompt.submit").is_empty(), "nothing is sent before the journal is durable");
    h.auto_store = true;
    h.disk.insert(put.1.clone(), put.2.0.clone());
    h.feed(Input::KvDone { op: put.0, result: Ok(()) });

    let sent = h.sent("prompt.submit");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["params"], json!({"session_id": "s1", "text": "halo", "queued": true, "input_id": "in-1"}));
    assert_eq!(h.gw.journal().count(), 1);

    h.answer(conn, &sent[0], Ok(receipt("s1", "adm-1", "queued")));
    assert!(matches!(&h.submissions()[..], [SubmissionEvent::Admitted { input_id, admission_id: Some(a), status, .. }]
        if input_id == "in-1" && a == "adm-1" && status == "queued"));
    assert!(h.disk.is_empty(), "retired from the store");
    assert_eq!(h.gw.journal().count(), 0);
    let journal_effects: Vec<&Effect> =
        h.effects.iter().filter(|e| matches!(e, Effect::KvPut { .. } | Effect::KvDelete { .. })).collect();
    let logged = format!("{journal_effects:?} {:?} {:?}", h.events, h.gw.journal().collect::<Vec<_>>());
    assert!(!logged.contains("halo"), "the journal never prints the text: {logged}");
}

#[test]
fn a_journal_that_cannot_be_written_sends_nothing() {
    let mut h = H::new();
    h.connect();
    h.fail_puts = true;
    h.submit("in-1", params());
    assert!(h.sent("prompt.submit").is_empty());
    assert!(matches!(&h.submissions()[..], [SubmissionEvent::NotSent { reason, .. }] if reason.contains("disk full")));
    assert_eq!(h.gw.journal().count(), 0);
}

#[test]
fn a_lost_receipt_keeps_the_input_and_only_an_explicit_retry_sends_it_again_unchanged() {
    let mut h = H::new();
    let conn = h.connect();
    h.submit("in-1", params());
    let first = h.sent("prompt.submit")[0].clone();
    h.feed(Input::WsClosed { conn, code: None, reason: "drop".into() });
    assert!(matches!(h.submissions().last(), Some(SubmissionEvent::Uncertain { .. })));
    assert_eq!(h.disk.len(), 1, "kept: it may or may not have been admitted");

    // Reconnecting resends nothing by itself.
    let Status::Reconnecting { .. } = h.gw.status().clone() else { panic!("{:?}", h.gw.status()) };
    let timer = h.last(|e| match e {
        Effect::TimerSet { timer, .. } if timer.scope() == 0 => Some(*timer),
        _ => None,
    });
    h.effects.clear();
    h.feed(Input::TimerFired { timer });
    let conn = h.connect_again();
    assert!(h.sent("prompt.submit").is_empty(), "never an automatic resend");

    let (ok, out) = h.gw.retry_submission(Millis(0), "in-1");
    assert!(ok);
    h.take(out);
    let again = h.sent("prompt.submit")[0].clone();
    assert_eq!(again["params"], first["params"], "byte for byte, same input_id");
    // The gateway had admitted it: the retry answers the same admission.
    h.answer(conn, &again, Ok(receipt("s1", "adm-1", "started")));
    assert!(matches!(h.submissions().last(), Some(SubmissionEvent::Admitted { .. })));
    assert!(h.disk.is_empty());
}

impl H {
    /// The discovery the backoff started, through to ready.
    fn connect_again(&mut self) -> ConnId {
        let op = self.last(|e| match e {
            Effect::Discover { op, .. } => Some(*op),
            _ => None,
        });
        self.feed(Input::Discovered {
            op,
            url: "ws://127.0.0.1:1/api/ws".into(),
            api_origin: "http://127.0.0.1:1".into(),
            instance_id: "i".into(),
        });
        let op = self.last(|e| match e {
            Effect::MintTicket { op, .. } => Some(*op),
            _ => None,
        });
        self.feed(Input::TicketMinted { op, ticket: Sensitive("tk".into()) });
        let conn = self.last(|e| match e {
            Effect::WsOpen { conn, .. } => Some(*conn),
            _ => None,
        });
        self.feed(Input::WsOpened { conn, protocol: Some("hermes-gateway-v1".into()) });
        let ready = json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "gateway.ready", "payload": {}}});
        self.feed(Input::WsText { conn, text: ready.to_string().into() });
        conn
    }
}

#[test]
fn a_receipt_for_another_session_or_a_refusal_keeps_it_and_a_conflict_settles_it() {
    let mut h = H::new();
    let conn = h.connect();
    h.submit("in-1", params());
    let sent = h.sent("prompt.submit")[0].clone();
    h.answer(conn, &sent, Ok(receipt("other-session", "adm-1", "queued")));
    assert!(matches!(h.submissions().last(), Some(SubmissionEvent::Uncertain { .. })));
    assert_eq!(h.disk.len(), 1);

    h.submit("in-2", json!({"session_id": "s1", "text": "b"}));
    let sent = h.sent("prompt.submit").last().cloned().expect("sent");
    h.answer(conn, &sent, Err(json!({"code": 4029, "message": "queue full", "data": {"reason": "queue_full"}})));
    assert!(
        matches!(h.submissions().last(), Some(SubmissionEvent::Refused { reason, .. }) if reason.contains("queue_full"))
    );
    assert_eq!(h.disk.len(), 2);

    // A retry whose payload no longer matches what was admitted under its id: the original stands.
    let (_, out) = h.gw.retry_submission(Millis(0), "in-2");
    h.take(out);
    let sent = h.sent("prompt.submit").last().cloned().expect("sent");
    h.answer(
        conn,
        &sent,
        Err(json!({"code": 4009, "message": "conflict",
        "data": {"reason": "admission_conflict", "field": "request_id"}})),
    );
    assert!(matches!(h.submissions().last(), Some(SubmissionEvent::Admitted { status, .. }) if status == "terminal"));
    assert_eq!(h.disk.len(), 1);

    let (ok, out) = h.gw.discard_submission(Millis(0), "in-1");
    assert!(ok);
    h.take(out);
    assert!(matches!(h.submissions().last(), Some(SubmissionEvent::Discarded { input_id }) if input_id == "in-1"));
    assert!(h.disk.is_empty());
}

#[test]
fn what_a_crashed_run_left_is_loaded_for_an_explicit_retry_and_garbage_is_left_alone() {
    // The previous run journaled two inputs and died.
    let mut previous = H::new();
    previous.connect();
    previous.submit("in-a", json!({"session_id": "s1", "text": "a"}));
    previous.submit("in-b", json!({"session_id": "s2", "text": "b", "profile": "work"}));
    let mut disk = previous.disk.clone();
    disk.insert("torn".into(), b"{not json".to_vec());

    let mut h = H::new();
    let conn = h.connect();
    let out = h.gw.load_journal(Millis(0));
    h.take(out);
    let op = h.last(|e| match e {
        Effect::KvList { op, store } if store == STORE => Some(*op),
        _ => None,
    });
    let listed = disk.iter().map(|(k, v)| (k.clone(), Sensitive(v.clone()))).collect();
    h.disk = disk;
    h.feed(Input::KvListed { op, result: Ok(listed) });
    assert!(matches!(&h.submissions()[..], [SubmissionEvent::Loaded { input_ids, unreadable }]
        if input_ids == &["in-a", "in-b"] && unreadable == &["torn"]));
    assert!(h.sent("prompt.submit").is_empty(), "loading sends nothing");
    let entry = h.gw.journal().find(|e| e.input_id == "in-b").cloned().expect("entry");
    assert_eq!((entry.session_id.as_str(), entry.profile.as_deref()), ("s2", Some("work")));

    let (_, out) = h.gw.retry_submission(Millis(0), "in-b");
    h.take(out);
    let sent = h.sent("prompt.submit")[0].clone();
    assert_eq!(sent["params"]["input_id"], "in-b");
    h.answer(conn, &sent, Ok(receipt("s2", "adm-b", "terminal")));
    assert!(!h.disk.contains_key("in-b") && h.disk.contains_key("torn"));
}

#[test]
fn a_submit_while_disconnected_is_kept_and_a_duplicate_id_is_refused() {
    let mut h = H::new();
    h.submit("in-1", params());
    assert!(
        matches!(h.submissions().last(), Some(SubmissionEvent::Deferred { reason, .. }) if reason.contains("not connected"))
    );
    assert_eq!(h.disk.len(), 1);
    h.submit("in-1", params());
    assert!(matches!(h.submissions().last(), Some(SubmissionEvent::NotSent { .. })));
    h.submit("in-2", json!({"text": "no session"}));
    assert!(matches!(h.submissions().last(), Some(SubmissionEvent::NotSent { .. })));
    let (ok, _) = Gateway::new(GatewayConfig::desktop("1")).retry_submission(Millis(0), "x");
    assert!(!ok);
}

#[test]
fn the_desktop_client_announces_itself_and_creates_sessions_as_gui() {
    let mut h = H::new();
    let conn = h.connect();
    let caps = h.sent("client.capabilities");
    let announced = caps.iter().find(|f| f["params"].get("client").is_some()).expect("identity announced");
    assert_eq!(announced["params"]["client"]["name"], crate::CLIENT_NAME);
    assert_eq!(announced["params"]["client"]["version"], "1.2.3");

    let (_, out) = h.gw.create_session(Millis(0), json!({"request_id": "c1", "source": "cli"}), Timeout::Default);
    h.take(out);
    let create = h.sent("session.create").pop().expect("sent");
    assert_eq!(create["params"]["source"], "gui");
    let (id, out) = h.gw.create_session(Millis(0), json!({}), Timeout::Default);
    assert!(matches!(&out.events[..], [GatewayEvent::Response { id: i, result: Err(_), .. }] if *i == id));
    let _ = conn;
}

#[test]
fn input_journaled_while_disconnected_goes_out_by_itself_once_connected() {
    let mut h = H::new();
    h.submit("in-1", params());
    assert!(h.sent("prompt.submit").is_empty());
    let conn = h.connect();
    let sent = h.sent("prompt.submit");
    assert_eq!(sent.len(), 1, "it never left: it goes out on connect");
    h.answer(conn, &sent[0], Ok(receipt("s1", "adm-1", "queued")));
    assert!(h.disk.is_empty());
}

#[test]
fn input_for_a_session_being_re_subscribed_waits_for_its_resume() {
    let mut h = H::new();
    let conn = h.connect();
    h.gw.watch("s1", None, Some((3, "e1".into())));
    h.feed(Input::WsClosed { conn, code: None, reason: "drop".into() });
    let timer = h.last(|e| match e {
        Effect::TimerSet { timer, .. } if timer.scope() == 0 => Some(*timer),
        _ => None,
    });
    h.effects.clear();
    h.feed(Input::TimerFired { timer });
    let conn = h.connect_again();
    let since = h.sent("session.events.since").pop().expect("replay asked");
    // The message is typed while the replay is in flight: the gateway would refuse it.
    h.submit("in-1", params());
    assert!(h.sent("prompt.submit").is_empty());
    assert!(matches!(h.submissions().last(), Some(SubmissionEvent::Deferred { .. })));
    h.answer(
        conn,
        &since,
        Ok(json!({"events": [], "replay_epoch": "e1", "snapshot_required": false, "truncated": false})),
    );
    assert!(h.sent("prompt.submit").is_empty(), "still not before session.resume answers");
    let resume = h.sent("session.resume").pop().expect("resume");
    h.answer(conn, &resume, Ok(json!({"session_id": "s1", "last_sequence": 3, "replay_epoch": "e1"})));
    assert_eq!(h.sent("prompt.submit").len(), 1, "sent right after the session is subscribed again");
}

#[test]
fn a_load_racing_a_retirement_does_not_bring_the_entry_back() {
    let mut h = H::new();
    let conn = h.connect();
    h.submit("in-1", params());
    let snapshot: Vec<(String, Sensitive<Vec<u8>>)> =
        h.disk.iter().map(|(k, v)| (k.clone(), Sensitive(v.clone()))).collect();
    let out = h.gw.load_journal(Millis(0));
    h.take(out);
    let list = h.last(|e| match e {
        Effect::KvList { op, .. } => Some(*op),
        _ => None,
    });
    h.auto_store = false;
    let sent = h.sent("prompt.submit")[0].clone();
    h.answer(conn, &sent, Ok(receipt("s1", "adm-1", "queued")));
    // The listing was taken before the removal landed.
    h.feed(Input::KvListed { op: list, result: Ok(snapshot) });
    assert!(matches!(h.submissions().last(), Some(SubmissionEvent::Loaded { input_ids, .. }) if input_ids.is_empty()));
    assert_eq!(h.gw.journal().count(), 0);
    let delete = h.last(|e| match e {
        Effect::KvDelete { op, .. } => Some(*op),
        _ => None,
    });
    h.feed(Input::KvDone { op: delete, result: Err("EIO".into()) });
    assert!(
        matches!(h.submissions().last(), Some(SubmissionEvent::StoreFailed { input_id, .. }) if input_id == "in-1")
    );
}

#[test]
fn a_conflict_on_a_first_send_is_a_reused_id_not_an_admission() {
    let mut h = H::new();
    let conn = h.connect();
    h.submit("reused", params());
    let sent = h.sent("prompt.submit")[0].clone();
    let conflict =
        json!({"code": 4009, "message": "conflict", "data": {"reason": "admission_conflict", "field": "request_id"}});
    h.answer(conn, &sent, Err(conflict));
    assert!(
        matches!(h.submissions().last(), Some(SubmissionEvent::Refused { reason, .. }) if reason.contains("already used"))
    );
    assert_eq!(h.disk.len(), 1, "kept for the user to discard");
}

#[test]
fn an_unreadable_entry_can_be_discarded() {
    let mut h = H::new();
    h.connect();
    let out = h.gw.load_journal(Millis(0));
    h.take(out);
    let op = h.last(|e| match e {
        Effect::KvList { op, .. } => Some(*op),
        _ => None,
    });
    h.disk.insert("junk".into(), b"{}".to_vec());
    let bad = json!({"version": 1, "input_id": "two-ids",
        "params": {"session_id": "s", "text": "t", "input_id": "two-ids", "submission_id": "other"}});
    h.disk.insert("two-ids".into(), bad.to_string().into_bytes());
    let listed = h.disk.iter().map(|(k, v)| (k.clone(), Sensitive(v.clone()))).collect();
    h.feed(Input::KvListed { op, result: Ok(listed) });
    assert!(
        matches!(h.submissions().last(), Some(SubmissionEvent::Loaded { unreadable, .. }) if unreadable == &["junk", "two-ids"])
    );
    let (ok, out) = h.gw.discard_submission(Millis(0), "junk");
    assert!(ok);
    h.take(out);
    assert!(!h.disk.contains_key("junk"));
}

#[test]
fn inputs_typed_while_disconnected_go_out_in_the_order_they_were_typed() {
    // Ids sort the other way round (UUIDs sort at random): the wire must follow typing.
    let mut h = H::new();
    for (id, text) in [("zz-1", "first"), ("mm-2", "second"), ("aa-3", "third")] {
        h.submit(id, json!({"session_id": "s1", "text": text}));
    }
    h.connect();
    let texts: Vec<Value> = h.sent("prompt.submit").iter().map(|f| f["params"]["text"].clone()).collect();
    assert_eq!(texts, [json!("first"), json!("second"), json!("third")]);
}

#[test]
fn a_crashed_runs_inputs_are_listed_in_typed_order_and_new_ones_come_after() {
    let mut previous = H::new();
    previous.submit("zz", json!({"session_id": "s1", "text": "first"}));
    previous.submit("aa", json!({"session_id": "s1", "text": "second"}));

    let mut h = H::new();
    h.connect();
    let out = h.gw.load_journal(Millis(0));
    h.take(out);
    let op = h.last(|e| match e {
        Effect::KvList { op, .. } => Some(*op),
        _ => None,
    });
    let listed = previous.disk.iter().map(|(k, v)| (k.clone(), Sensitive(v.clone()))).collect();
    h.disk = previous.disk.clone();
    h.feed(Input::KvListed { op, result: Ok(listed) });
    assert!(matches!(&h.submissions()[..], [SubmissionEvent::Loaded { input_ids, .. }] if input_ids == &["zz", "aa"]));
    h.submit("00-new", json!({"session_id": "s9", "text": "third"}));
    let order: Vec<&str> = h.gw.journal().map(|e| e.input_id.as_str()).collect();
    assert_eq!(order.first(), Some(&"zz"));
    let seqs: Vec<u64> = h.gw.journal().map(|e| e.seq).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}: a new input sorts after the loaded ones");
}

#[test]
fn an_entry_written_before_the_sequence_existed_still_loads() {
    let mut h = H::new();
    h.connect();
    let out = h.gw.load_journal(Millis(0));
    h.take(out);
    let op = h.last(|e| match e {
        Effect::KvList { op, .. } => Some(*op),
        _ => None,
    });
    let old = json!({"version": 1, "input_id": "old", "params": {"session_id": "s1", "text": "t", "input_id": "old"}});
    h.feed(Input::KvListed { op, result: Ok(vec![("old".into(), Sensitive(old.to_string().into_bytes()))]) });
    assert_eq!(h.gw.journal().map(|e| (e.input_id.as_str(), e.seq)).collect::<Vec<_>>(), [("old", 0)]);
}

#[test]
fn input_after_a_replay_gap_waits_for_the_fresh_resume() {
    let mut h = H::new();
    let conn = h.connect();
    h.gw.watch("s1", None, Some((3, "e1".into())));
    // The server dropped this viewer's subscription (overflow).
    let gap = json!({"jsonrpc": "2.0", "method": "event",
        "params": {"type": "session.replay_gap", "session_id": "s1", "payload": {}}});
    h.feed(Input::WsText { conn, text: gap.to_string().into() });
    let resume = h.sent("session.resume").pop().expect("a fresh resume");
    h.submit("in-1", params());
    assert!(h.sent("prompt.submit").is_empty(), "not to an unsubscribed session");
    assert!(matches!(h.submissions().last(), Some(SubmissionEvent::Deferred { .. })));
    h.answer(conn, &resume, Ok(json!({"session_id": "s1", "last_sequence": 9, "replay_epoch": "e1"})));
    assert_eq!(h.sent("prompt.submit").len(), 1, "sent once subscribed again");
}
