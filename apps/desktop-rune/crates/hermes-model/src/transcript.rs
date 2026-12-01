//! One session's transcript: hydrated from a snapshot (`session.resume` / `session.create`
//! `messages`, `apps/desktop/src/lib/chat-messages/hydration.ts`) and grown by live events
//! (`apps/desktop/src/app/session/hooks/use-message-stream`).
//!
//! - **Rows have identities** ([`Row::id`], stable for the transcript's life; `row_id` and
//!   `timestamp` from the store when it had them). The live turn ([`LiveTurn`]) names its open
//!   reply and every row it made by id, so nothing appended meanwhile (an input sent mid-turn, a
//!   completion of another admission) splits or orphans a bubble.
//! - **Segment identity** (`segment-identity.ts`): a stamped `message.delta` (`turn_id`,
//!   `segment`, `offset` in UTF-16 units) applies only past what the turn already holds; a re-sent
//!   seal seals nothing new. Unstamped frames (older backends) append.
//! - **Turns**: `message.start` opens a turn for its admission; a re-sent start of the live
//!   admission (or turn) is not a new one. A delta of another `turn_id` (a steer continuing after
//!   an interrupt) ends the reply before it. The turn ends on its own admission's
//!   `message.complete`, or when the gateway says the session is not running
//!   ([`Transcript::settle`]): every streaming reply of the turn settles, every tool still running
//!   stops. Another admission's completion (a queued prompt cancelled before it ran) ends nothing.
//! - **Completion**: its text is the reply's final text, set on the turn's open reply, or on its
//!   last sealed/settled reply when the text continues it (an interim seal, a heartbeat settle),
//!   never pasted as a second copy; an interrupted completion never shortens what was shown. An
//!   errored turn keeps its error.
//! - **Tools** pair by `tool_call_id` within the live turn (a later turn may reuse an id); a late
//!   `tool.complete` still finds its call. `tool.generating` only names what is being prepared
//!   ([`LiveTurn::generating`]); the deferred-tool bridge shows as the tool it ran.
//! - **Not in the transcript**: live status lines (`status.update`, `agent.print`) are the turn's
//!   [`Transcript::status`]; this client's inputs not started yet are [`Transcript::queued`],
//!   shown after the rows and moved in when their admission starts.

use hermes_text::{Text, msg};
use serde_json::{Map, Value};

pub type RowId = u64;

/// What became of an input this client sent (the journal's view, for its bubble).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sending {
    /// Being written to the journal.
    Journaling,
    /// Journaled, waiting for the connection (or the session's re-subscription).
    Deferred(String),
    /// Admitted by the gateway, not started yet (queued behind a running turn).
    Admitted { status: String },
    /// May or may not have been admitted: retry or discard, explicitly.
    Uncertain(String),
    /// Refused before admission: retry once fixed, or discard.
    Refused(String),
    /// Not journaled, so not sent (the draft held new text): send again or drop.
    NotSent(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct UserEntry {
    pub text: String,
    /// The input id it was sent under (`display_metadata.submission_id`, or this client's).
    pub input_id: Option<String>,
    pub admission_id: Option<String>,
    /// Set while this client's own input waits ([`Transcript::queued`]).
    pub sending: Option<Sending>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssistantState {
    Streaming,
    /// Sealed by `message.interim` or by a tool after it: the turn went on.
    Interim,
    /// Ended because the gateway said the session stopped, before (or without) its completion.
    Settled,
    /// The turn's final reply; `outcome` as the gateway said (`completed`, `interrupted`, ...).
    Complete {
        outcome: Option<String>,
    },
    /// The turn failed; the error as the gateway said it.
    Failed {
        error: Text,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct AssistantEntry {
    pub text: String,
    pub reasoning: String,
    pub state: AssistantState,
    pub admission_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolEntry {
    pub call_id: Option<String>,
    pub name: String,
    pub context: Option<String>,
    pub args: Value,
    pub result: Option<String>,
    pub error: bool,
    pub running: bool,
    /// The turn ended before the tool reported a result.
    pub stopped: bool,
}

/// What a row shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    User(UserEntry),
    Assistant(AssistantEntry),
    Tool(ToolEntry),
    /// A row the gateway wrote, not a person (`display_kind`: `model_switch`, `failed_turn`,
    /// `content_refused`, ...).
    Notice {
        kind: String,
        text: Text,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// Stable for this transcript's life (a re-read keeps the live turn's rows' ids).
    pub id: RowId,
    /// The store's row id, when the row came from it.
    pub row_id: Option<i64>,
    pub timestamp: Option<f64>,
    pub entry: Entry,
}

/// How far a turn's streamed reply has been applied (`SegmentCursor`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Cursor {
    turn_id: String,
    segment: u64,
    end: u64,
}

/// The turn running now, as this transcript saw it start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveTurn {
    pub admission_id: Option<String>,
    pub turn_id: Option<String>,
    pub execution_generation: Option<i64>,
    /// The reply deltas extend.
    reply: Option<RowId>,
    /// Every row the turn made.
    rows: Vec<RowId>,
    /// A tool the model is preparing (`tool.generating`), not called yet.
    pub generating: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcript {
    pub rows: Vec<Row>,
    /// This client's inputs not started yet, shown after the rows.
    pub queued: Vec<UserEntry>,
    pub live: Option<LiveTurn>,
    /// The live turn's last status line (`status.update`, `agent.print`).
    pub status: Option<String>,
    cursor: Option<Cursor>,
    next_id: RowId,
}

fn text_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => {
            parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("")
        }
        _ => String::new(),
    }
}

fn str_of(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn utf16_len(s: &str) -> u64 {
    s.encode_utf16().count() as u64
}

/// `s` without its first `units` UTF-16 code units (never splitting a character).
fn skip_utf16(s: &str, units: u64) -> &str {
    let mut seen = 0u64;
    for (i, c) in s.char_indices() {
        if seen >= units {
            return &s[i..];
        }
        seen += c.len_utf16() as u64;
    }
    ""
}

/// A delta's or seal's stamp: `(turn_id, segment, offset)`.
fn stamp(payload: &Value) -> Option<(String, u64, Option<u64>)> {
    let turn = payload.get("turn_id")?.as_str().filter(|t| !t.is_empty())?.to_owned();
    let segment = payload.get("segment")?.as_u64()?;
    Some((turn, segment, payload.get("offset").and_then(Value::as_u64)))
}

/// The tool a call really ran (`effectiveToolCall` in `apps/desktop/src/lib/tool-media-renderers.ts`,
/// the backend's `normalize_tool_call_entries`): the deferred-tool bridge `tool_call` runs one tool
/// per call, named in `args.calls[0]` (or the legacy `{name, arguments}` shape, or `calls` as a
/// JSON string). A multi-entry batch stays the bridge.
pub fn effective_tool_call(name: &str, args: &Value) -> (String, Value) {
    if name != "tool_call" {
        return (name.to_owned(), args.clone());
    }
    let calls = match args.get("calls") {
        Some(Value::String(text)) => serde_json::from_str::<Value>(text).ok(),
        Some(calls) => Some(calls.clone()),
        None => Some(args.clone()),
    };
    let entries = match calls {
        Some(Value::Array(items)) => items,
        Some(single @ Value::Object(_)) => vec![single],
        _ => Vec::new(),
    };
    let [entry] = entries.as_slice() else { return (name.to_owned(), args.clone()) };
    match entry.get("name").and_then(Value::as_str).map(str::trim) {
        Some(inner) if !inner.is_empty() && inner != "tool_call" => {
            let arguments = match entry.get("arguments") {
                Some(Value::String(text)) => serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone())),
                Some(arguments) => arguments.clone(),
                None => Value::Null,
            };
            (inner.to_owned(), arguments)
        }
        _ => (name.to_owned(), args.clone()),
    }
}

/// `display_kind`s that are the gateway's own rows (`hydration.ts` `NOTICE_DISPLAY_KINDS`).
const NOTICE_KINDS: [&str; 8] = [
    "model_switch",
    "async_delegation_complete",
    "process_complete",
    "auto_continue",
    "personality_switch",
    "failed_turn",
    "content_refused",
    "plugin_card",
];

fn metadata(m: &Value) -> Option<Map<String, Value>> {
    match m.get("display_metadata")? {
        Value::String(text) => serde_json::from_str::<Value>(text).ok()?.as_object().cloned(),
        Value::Object(o) => Some(o.clone()),
        _ => None,
    }
}

impl Transcript {
    /// The transcript a snapshot's `messages` describe.
    pub fn from_messages(messages: &[Value]) -> Transcript {
        let mut t = Transcript::default();
        t.hydrate(messages);
        t
    }

    fn row(&mut self, row_id: Option<i64>, timestamp: Option<f64>, entry: Entry) -> RowId {
        let id = self.next_id;
        self.next_id += 1;
        self.rows.push(Row { id, row_id, timestamp, entry });
        id
    }

    /// Append the rows `messages` describe (`hydration.ts`): hidden and model-only rows are
    /// skipped, `display_content` wins over `content`, the gateway's own rows are notices.
    fn hydrate(&mut self, messages: &[Value]) {
        for m in messages {
            let meta = metadata(m);
            if m.get("display_kind").and_then(Value::as_str) == Some("hidden")
                || meta.as_ref().and_then(|d| d.get("model_only")).and_then(Value::as_bool) == Some(true)
            {
                continue;
            }
            let text = match m.get("display_content") {
                Some(shown) => text_of(Some(shown)),
                None => text_of(m.get("content")),
            };
            let row_id = m.get("row_id").and_then(Value::as_i64);
            let timestamp = m.get("timestamp").and_then(Value::as_f64);
            if let Some(kind) = m.get("display_kind").and_then(Value::as_str).filter(|k| NOTICE_KINDS.contains(k)) {
                let text = match (kind, meta.as_ref().and_then(|d| str_of(d.get("error")))) {
                    ("failed_turn", Some(error)) if text.is_empty() => error,
                    _ => text,
                };
                self.row(row_id, timestamp, Entry::Notice { kind: kind.to_owned(), text: Text::raw(text) });
                continue;
            }
            match m.get("role").and_then(Value::as_str) {
                Some("user") => {
                    let input_id = meta.as_ref().and_then(|d| str_of(d.get("submission_id")));
                    let admission_id = str_of(m.get("message_id"));
                    let user = UserEntry { text, input_id, admission_id, sending: None };
                    self.row(row_id, timestamp, Entry::User(user));
                }
                Some("assistant") => {
                    let reasoning =
                        str_of(m.get("reasoning")).or_else(|| str_of(m.get("reasoning_content"))).unwrap_or_default();
                    if !text.is_empty() || !reasoning.is_empty() {
                        let reply = AssistantEntry {
                            text,
                            reasoning,
                            state: AssistantState::Complete { outcome: None },
                            admission_id: None,
                        };
                        self.row(row_id, timestamp, Entry::Assistant(reply));
                    }
                    for call in m.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
                        let raw = call.pointer("/function/arguments").and_then(Value::as_str);
                        let raw = raw.and_then(|a| serde_json::from_str(a).ok()).unwrap_or(Value::Null);
                        let name = str_of(call.pointer("/function/name")).unwrap_or_default();
                        let (name, args) = effective_tool_call(&name, &raw);
                        let tool = ToolEntry {
                            call_id: str_of(call.get("id")),
                            name,
                            context: None,
                            args,
                            result: None,
                            error: false,
                            running: false,
                            stopped: false,
                        };
                        self.row(None, timestamp, Entry::Tool(tool));
                    }
                }
                Some("tool") => {
                    let id = str_of(m.get("tool_call_id"));
                    if let Some(tool) = self.tool_by_id(id.as_deref(), true) {
                        tool.result = Some(text);
                    }
                }
                _ => {}
            }
        }
    }

    /// Take a snapshot. With `running` and a live turn here, the live turn's rows, its segment
    /// cursor and its open reply carry over: a row the store already holds for this turn (it
    /// writes each finished message as it goes) takes the live row's id and state in place, the
    /// rest follow the stored rows. `started`: the admission the snapshot's queue says is running
    /// (it becomes the live turn when this transcript saw none start).
    pub fn adopt(&mut self, messages: &[Value], running: bool, started: Option<&str>) {
        let carried: Vec<Row> = match (&self.live, running) {
            (Some(live), true) => self
                .rows
                .iter()
                .filter(|r| live.rows.contains(&r.id) && !matches!(r.entry, Entry::User(_)))
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
        let admission = self.live.as_ref().and_then(|l| l.admission_id.clone());
        let before = std::mem::take(&mut self.rows);
        self.hydrate(messages);
        self.keep_ids(&before);
        self.graft(carried, admission.as_deref());
        if !running {
            self.live = None;
            self.status = None;
        } else if self.live.is_none() {
            self.live = Some(LiveTurn { admission_id: started.map(str::to_owned), ..LiveTurn::default() });
        }
        // Inputs the store holds now are not this client's to show any more.
        let held: Vec<String> = self.input_ids().map(str::to_owned).collect();
        self.queued.retain(|u| u.input_id.as_ref().is_none_or(|id| !held.contains(id)));
    }

    /// A re-read gives the rows it hydrated the ids of the rows they are (the same stored row, the
    /// same tool call, the same prompt or reply), so what the view keys by id (a row opened, its
    /// measured height, a scroll position) survives it. Rows are matched in order.
    fn keep_ids(&mut self, before: &[Row]) {
        let mut at = 0;
        for row in &mut self.rows {
            let window = before.len().min(at + 64);
            if let Some(i) = (at..window).find(|&i| same_row(&before[i], row)) {
                row.id = before[i].id;
                at = i + 1;
            }
        }
        // New rows (ids not yet used) are numbered after every id in use.
        let top = self.rows.iter().map(|r| r.id + 1).chain(before.iter().map(|r| r.id + 1)).max().unwrap_or(0);
        self.next_id = self.next_id.max(top);
    }

    /// Put the live turn's `carried` rows back after a re-read. The store's rows of the turn are
    /// those after its prompt (`admission_id`); each carried row that one of them represents (a
    /// tool by call id, a reply whose text it continues or repeats) takes that stored row's place,
    /// in order; the others are appended.
    fn graft(&mut self, carried: Vec<Row>, admission_id: Option<&str>) {
        let anchor = admission_id.and_then(|a| {
            self.rows.iter().rposition(|r| matches!(&r.entry, Entry::User(u) if u.admission_id.as_deref() == Some(a)))
        });
        let mut next = anchor.map_or(self.rows.len(), |i| i + 1);
        for row in carried {
            let found = (next..self.rows.len()).find(|&i| represents(&self.rows[i].entry, &row.entry));
            match found {
                Some(i) => {
                    let stored = &mut self.rows[i];
                    stored.id = row.id;
                    match (&mut stored.entry, row.entry) {
                        // A reply still streaming keeps what the stream applied (its cursor
                        // counts from there); a finished one is the store's.
                        (Entry::Assistant(s), Entry::Assistant(live)) => {
                            if matches!(live.state, AssistantState::Streaming) {
                                s.text = live.text;
                            }
                            if s.reasoning.is_empty() {
                                s.reasoning = live.reasoning;
                            }
                            s.state = live.state;
                            s.admission_id = live.admission_id;
                        }
                        (Entry::Tool(s), Entry::Tool(live)) => {
                            s.context = live.context.or(s.context.take());
                            if s.result.is_none() {
                                s.running = live.running;
                                s.result = live.result;
                                s.error = live.error;
                            }
                        }
                        _ => {}
                    }
                    next = i + 1;
                }
                None => self.rows.push(row),
            }
        }
    }

    /// The input ids the transcript's user rows carry.
    pub fn input_ids(&self) -> impl Iterator<Item = &str> {
        self.rows.iter().filter_map(|r| match &r.entry {
            Entry::User(u) => u.input_id.as_deref(),
            _ => None,
        })
    }

    pub fn row_mut(&mut self, id: RowId) -> Option<&mut Row> {
        self.rows.iter_mut().find(|r| r.id == id)
    }

    fn reply_ref(&self, id: RowId) -> Option<&AssistantEntry> {
        match &self.rows.iter().find(|r| r.id == id)?.entry {
            Entry::Assistant(a) => Some(a),
            _ => None,
        }
    }

    fn reply_mut(&mut self, id: RowId) -> Option<&mut AssistantEntry> {
        match &mut self.row_mut(id)?.entry {
            Entry::Assistant(a) => Some(a),
            _ => None,
        }
    }

    /// A row this client wrote about what it did (a steer sent): not a person's message.
    pub fn notice(&mut self, kind: &str, text: Text) {
        self.row(None, None, Entry::Notice { kind: kind.to_owned(), text });
    }

    /// Queue this client's input (shown after the rows until its turn starts).
    pub fn queue(&mut self, user: UserEntry) {
        self.queued.push(user);
    }

    pub fn queued_mut(&mut self, input_id: &str) -> Option<&mut UserEntry> {
        self.queued.iter_mut().find(|u| u.input_id.as_deref() == Some(input_id))
    }

    /// Remove a queued input.
    pub fn unqueue(&mut self, input_id: &str) -> Option<UserEntry> {
        let i = self.queued.iter().position(|u| u.input_id.as_deref() == Some(input_id))?;
        Some(self.queued.remove(i))
    }

    /// The live turn, opened for `admission_id` when none is.
    fn live_mut(&mut self, admission_id: Option<&str>) -> &mut LiveTurn {
        self.live
            .get_or_insert_with(|| LiveTurn { admission_id: admission_id.map(str::to_owned), ..LiveTurn::default() })
    }

    /// The live turn's open reply, made at the end when it has none.
    fn open_reply(&mut self, admission_id: Option<&str>) -> RowId {
        if let Some(id) = self.live.as_ref().and_then(|l| l.reply)
            && self.reply_mut(id).is_some_and(|r| r.state == AssistantState::Streaming)
        {
            return id;
        }
        let entry = AssistantEntry {
            text: String::new(),
            reasoning: String::new(),
            state: AssistantState::Streaming,
            admission_id: admission_id.map(str::to_owned),
        };
        let id = self.row(None, None, Entry::Assistant(entry));
        let live = self.live_mut(admission_id);
        live.reply = Some(id);
        live.rows.push(id);
        id
    }

    /// Seal the live turn's open reply (a tool runs after it, or another turn begins); an empty
    /// one goes.
    fn seal_reply(&mut self, state: AssistantState) {
        let Some(id) = self.live.as_mut().and_then(|l| l.reply.take()) else { return };
        let Some(reply) = self.reply_mut(id) else { return };
        if reply.state != AssistantState::Streaming {
            return;
        }
        if reply.text.is_empty() && reply.reasoning.is_empty() {
            self.rows.retain(|r| r.id != id);
        } else {
            reply.state = state;
        }
    }

    /// The tool row for `call_id`: within the live turn, or (`anywhere`, a late result, or no
    /// turn live) in the whole transcript, latest first.
    fn tool_by_id(&mut self, call_id: Option<&str>, anywhere: bool) -> Option<&mut ToolEntry> {
        let call_id = call_id?;
        let live: Vec<RowId> = self.live.as_ref().map(|l| l.rows.clone()).unwrap_or_default();
        let is_call = |r: &Row| matches!(&r.entry, Entry::Tool(t) if t.call_id.as_deref() == Some(call_id));
        let in_live = self.rows.iter().rposition(|r| live.contains(&r.id) && is_call(r));
        let index = match in_live {
            Some(i) => i,
            None if anywhere || self.live.is_none() => self.rows.iter().rposition(is_call)?,
            None => return None,
        };
        match &mut self.rows[index].entry {
            Entry::Tool(t) => Some(t),
            _ => None,
        }
    }

    /// A turn starts for `admission_id`. `pending`: `session.info`'s queue, which names the
    /// prompt (with its text) when another client sent it. Whether it is a new turn.
    pub fn start(
        &mut self,
        admission_id: Option<&str>,
        payload: &Value,
        generation: Option<i64>,
        pending: &[Value],
    ) -> bool {
        let turn_id = str_of(payload.get("turn_id"));
        if let Some(live) = &self.live {
            let same_admission = admission_id.is_some() && live.admission_id.as_deref() == admission_id;
            let same_turn = turn_id.is_some() && live.turn_id == turn_id;
            if same_admission || same_turn {
                return false; // a re-sent start of the live turn
            }
            self.end_turn();
        }
        // A new turn numbers its segments afresh.
        self.cursor = None;
        self.live = Some(LiveTurn {
            admission_id: admission_id.map(str::to_owned),
            turn_id,
            execution_generation: generation,
            ..LiveTurn::default()
        });
        if let Some(admission) = admission_id {
            self.show_prompt(admission, pending);
        }
        true
    }

    /// The prompt `admission_id` starts: this client's queued input moves into the rows; one
    /// another client queued (its text from `pending`) shows, once.
    fn show_prompt(&mut self, admission_id: &str, pending: &[Value]) {
        let shown = |r: &Row| matches!(&r.entry, Entry::User(u) if u.admission_id.as_deref() == Some(admission_id));
        if self.rows.iter().any(shown) {
            return;
        }
        let row = pending.iter().find(|p| p.get("admission_id").and_then(Value::as_str) == Some(admission_id));
        let input_id = row.and_then(|r| str_of(r.get("input_id")));
        let own = self.queued.iter().position(|u| {
            u.admission_id.as_deref() == Some(admission_id) || (input_id.is_some() && u.input_id == input_id)
        });
        let user = match (own, row) {
            (Some(i), _) => {
                let mut user = self.queued.remove(i);
                user.sending = None;
                user.admission_id = Some(admission_id.to_owned());
                user
            }
            (None, Some(row)) => UserEntry {
                text: text_of(row.get("text")),
                input_id,
                admission_id: Some(admission_id.to_owned()),
                sending: None,
            },
            (None, None) => return,
        };
        self.row(None, None, Entry::User(user));
    }

    /// Apply one live event of this session (`admission_id`: the frame envelope's). Returns
    /// whether it ended the live turn.
    pub fn apply(&mut self, kind: &str, payload: &Value, admission_id: Option<&str>) -> bool {
        match kind {
            "message.delta" => self.delta(payload, admission_id),
            "message.interim" => self.interim(payload, admission_id),
            // A turn's summary or a tool being prepared after the turn ended opens nothing.
            "reasoning.available" | "tool.generating" if self.live.is_none() => {}
            "reasoning.delta" | "reasoning.available" => {
                let text = text_of(payload.get("text"));
                let id = self.open_reply(admission_id);
                if let Some(reply) = self.reply_mut(id)
                    && (kind == "reasoning.delta" || reply.reasoning.is_empty())
                {
                    reply.reasoning.push_str(&text);
                }
            }
            "tool.generating" => self.live_mut(admission_id).generating = str_of(payload.get("name")),
            "tool.start" | "tool.complete" => self.tool(kind, payload, admission_id),
            "message.complete" => return self.complete(payload, admission_id),
            "status.update" | "agent.print" => {
                let text = text_of(payload.get("text"));
                if !text.is_empty() {
                    self.status = Some(text);
                }
            }
            "error" => {
                let error = str_of(payload.get("message"))
                    .or_else(|| str_of(payload.get("error")))
                    .map_or_else(|| Text::from(msg!("turn.failed")), Text::raw);
                // The turn already failed (its completion said so): the same failure, once.
                if self.live.is_none()
                    && let Some(Entry::Assistant(a)) = self.rows.last_mut().map(|r| &mut r.entry)
                    && matches!(a.state, AssistantState::Failed { .. })
                {
                    a.state = AssistantState::Failed { error };
                    return false;
                }
                let id = self.open_reply(admission_id);
                if let Some(reply) = self.reply_mut(id) {
                    reply.state = AssistantState::Failed { error };
                }
                if let Some(live) = &mut self.live {
                    live.reply = None;
                }
                return self.end_turn();
            }
            _ => {}
        }
        false
    }

    fn delta(&mut self, payload: &Value, admission_id: Option<&str>) {
        let text = text_of(payload.get("text"));
        let admitted = match stamp(payload) {
            None => text,
            Some((turn, segment, offset)) => {
                // A steer continues after an interrupt as a new turn, without a start of its own:
                // the interrupted reply is done. (Reasoning streamed so far stays with the text
                // that follows it, as one bubble.)
                let open_text = self.live.as_ref().and_then(|l| l.reply).and_then(|id| self.reply_ref(id));
                if self.cursor.as_ref().is_some_and(|c| c.turn_id != turn)
                    && open_text.is_some_and(|r| !r.text.is_empty())
                {
                    self.seal_reply(AssistantState::Settled);
                }
                if let Some(live) = &mut self.live {
                    live.turn_id = Some(turn.clone());
                }
                let offset = offset.unwrap_or(0);
                let end = offset + utf16_len(&text);
                match &mut self.cursor {
                    Some(c) if c.turn_id == turn && segment == c.segment => {
                        if end <= c.end {
                            String::new()
                        } else {
                            let tail = skip_utf16(&text, c.end.saturating_sub(offset)).to_owned();
                            c.end = end;
                            tail
                        }
                    }
                    Some(c) if c.turn_id == turn && segment < c.segment => String::new(),
                    _ => {
                        self.cursor = Some(Cursor { turn_id: turn, segment, end });
                        text
                    }
                }
            }
        };
        if admitted.is_empty() {
            return;
        }
        let id = self.open_reply(admission_id);
        if let Some(reply) = self.reply_mut(id) {
            if reply.text.is_empty() {
                // The stream separates a turn's iterations with blank lines; a bubble does not
                // start with them (nor does the stored reply).
                reply.text.push_str(admitted.trim_start_matches(['\n', '\r']));
            } else {
                reply.text.push_str(&admitted);
            }
        }
    }

    fn interim(&mut self, payload: &Value, admission_id: Option<&str>) {
        if let Some((turn, segment, _)) = stamp(payload) {
            if self.cursor.as_ref().is_some_and(|c| c.turn_id == turn && segment < c.segment) {
                return; // an earlier copy of this seal already moved past it
            }
            self.cursor = Some(Cursor { turn_id: turn, segment: segment + 1, end: 0 });
        }
        let text = text_of(payload.get("text"));
        let open = self.live.as_ref().and_then(|l| l.reply);
        match open.and_then(|id| self.reply_mut(id)) {
            Some(reply) => {
                if !text.is_empty() {
                    reply.text = text;
                }
                reply.state = AssistantState::Interim;
                if let Some(live) = &mut self.live {
                    live.reply = None;
                }
            }
            None if !text.is_empty() => {
                let entry = AssistantEntry {
                    text,
                    reasoning: String::new(),
                    state: AssistantState::Interim,
                    admission_id: admission_id.map(str::to_owned),
                };
                let id = self.row(None, None, Entry::Assistant(entry));
                self.live_mut(admission_id).rows.push(id);
            }
            None => {}
        }
    }

    fn tool(&mut self, kind: &str, payload: &Value, admission_id: Option<&str>) {
        let call_id = str_of(payload.get("tool_call_id")).or_else(|| str_of(payload.get("tool_id")));
        let name = str_of(payload.get("tool_name")).or_else(|| str_of(payload.get("name"))).unwrap_or_default();
        let (name, args) = effective_tool_call(&name, payload.get("args").unwrap_or(&Value::Null));
        let late = kind == "tool.complete";
        if self.tool_by_id(call_id.as_deref(), late).is_none() {
            self.seal_reply(AssistantState::Interim);
            let tool = ToolEntry {
                call_id: call_id.clone(),
                name: name.clone(),
                context: None,
                args: Value::Null,
                result: None,
                error: false,
                running: true,
                stopped: false,
            };
            let id = self.row(None, None, Entry::Tool(tool));
            let live = self.live_mut(admission_id);
            live.rows.push(id);
            live.generating = None;
        }
        let Some(tool) = self.tool_by_id(call_id.as_deref(), late) else { return };
        tool.name = name;
        if let Some(context) = str_of(payload.get("context")) {
            tool.context = Some(context);
        }
        if !args.is_null() {
            tool.args = args;
        }
        if late {
            tool.running = false;
            tool.stopped = false;
            tool.error = payload.get("is_error").and_then(Value::as_bool) == Some(true);
            tool.result = Some(text_of(payload.get("result")));
        }
    }

    /// End the live turn: its streaming replies settle (an empty one goes), its running tools
    /// stop. Whether one was live.
    fn end_turn(&mut self) -> bool {
        let Some(live) = self.live.take() else { return false };
        for row in self.rows.iter_mut().filter(|r| live.rows.contains(&r.id)) {
            match &mut row.entry {
                Entry::Assistant(a) if a.state == AssistantState::Streaming => a.state = AssistantState::Settled,
                Entry::Tool(t) if t.running => {
                    t.running = false;
                    t.stopped = t.result.is_none();
                }
                _ => {}
            }
        }
        // An empty bubble (a newline-only chunk) does not stay; an empty failure does (its error).
        self.rows.retain(|r| {
            !(live.rows.contains(&r.id)
                && matches!(&r.entry, Entry::Assistant(a) if a.text.is_empty() && a.reasoning.is_empty()
                    && !matches!(a.state, AssistantState::Failed { .. })))
        });
        self.status = None;
        true
    }

    /// The gateway says the session is not running (`session.info` `running: false`): the turn
    /// is over even if its completion never comes. Whether one was live.
    pub fn settle(&mut self) -> bool {
        self.end_turn()
    }

    /// A queued prompt `admission_id` was withdrawn before it ran (an admission-only
    /// `message.complete`): this client's input of it is not waiting any more. No turn changes.
    pub fn cancel_queued(&mut self, admission_id: &str) {
        self.queued.retain(|u| u.admission_id.as_deref() != Some(admission_id));
    }

    /// Apply a `message.complete`; whether it ended the live turn (or found none live).
    fn complete(&mut self, payload: &Value, admission_id: Option<&str>) -> bool {
        let text = text_of(payload.get("text"));
        let reasoning = str_of(payload.get("reasoning"));
        let outcome = str_of(payload.get("outcome"));
        let error = (payload.get("status").and_then(Value::as_str) == Some("error"))
            .then(|| str_of(payload.get("error")).map_or_else(|| Text::from(msg!("turn.failed")), Text::raw));
        if let Some(live) = &self.live
            && let (Some(theirs), Some(ours)) = (admission_id, live.admission_id.as_deref())
            && theirs != ours
        {
            // Another admission's: a queued prompt cancelled before it ran. This client's own
            // input of it is not waiting any more.
            self.queued.retain(|u| u.admission_id.as_deref() != Some(theirs));
            return false;
        }
        let interrupted = matches!(outcome.as_deref(), Some("interrupted" | "cancelled"));
        let state = match error {
            Some(error) => AssistantState::Failed { error },
            None => AssistantState::Complete { outcome },
        };
        let target = self.target_reply(&text);
        match target.and_then(|id| self.reply_mut(id)) {
            Some(reply) => {
                // An interrupted completion never shortens what was shown.
                if !text.is_empty() && !(interrupted && reply.text.starts_with(text.as_str())) {
                    reply.text = text;
                }
                if reply.reasoning.is_empty()
                    && let Some(r) = reasoning
                {
                    reply.reasoning = r;
                }
                reply.state = state;
            }
            None if !text.is_empty() || matches!(state, AssistantState::Failed { .. }) => {
                let entry = AssistantEntry {
                    text,
                    reasoning: reasoning.unwrap_or_default(),
                    state,
                    admission_id: admission_id.map(str::to_owned),
                };
                let id = self.row(None, None, Entry::Assistant(entry));
                if let Some(live) = &mut self.live {
                    live.rows.push(id);
                }
            }
            None => {}
        }
        if let Some(live) = &mut self.live {
            live.reply = None;
        }
        let was_live = self.live.is_some();
        self.end_turn();
        was_live || self.live.is_none()
    }

    /// The reply a completion with `text` finishes: the live turn's open one, or (the turn's, or
    /// with none live the transcript's) last reply since the prompt that `text` continues or
    /// repeats: sealed by an interim, settled by a heartbeat, or already complete (a replay).
    fn target_reply(&self, text: &str) -> Option<RowId> {
        if let Some(id) = self.live.as_ref().and_then(|l| l.reply) {
            return Some(id);
        }
        let live_rows = self.live.as_ref().map(|l| l.rows.as_slice());
        for r in self.rows.iter().rev() {
            match &r.entry {
                Entry::User(_) => return None,
                Entry::Assistant(a) if live_rows.is_none_or(|rows| rows.contains(&r.id)) => {
                    // A reply with no text yet (reasoning, then a tool) is not what a final text
                    // continues: that final follows the tool.
                    let related = text.is_empty()
                        || (!a.text.is_empty() && (text.starts_with(a.text.as_str()) || a.text.starts_with(text)));
                    return related.then_some(r.id);
                }
                _ => {}
            }
        }
        None
    }
}

/// Whether `new` (just read) is the row `old` was: the same stored row, tool call, prompt or reply.
fn same_row(old: &Row, new: &Row) -> bool {
    if let (Some(a), Some(b)) = (old.row_id, new.row_id) {
        return a == b;
    }
    match (&old.entry, &new.entry) {
        (Entry::Tool(a), Entry::Tool(b)) => a.call_id.is_some() && a.call_id == b.call_id,
        (Entry::User(a), Entry::User(b)) => a.text == b.text,
        (Entry::Assistant(a), Entry::Assistant(b)) => {
            represents(&Entry::Assistant(b.clone()), &Entry::Assistant(a.clone()))
        }
        (Entry::Notice { kind: ka, text: ta }, Entry::Notice { kind: kb, text: tb }) => ka == kb && ta == tb,
        _ => false,
    }
}

/// Whether a stored row is the live `row` (the same tool call; a reply whose text continues or
/// repeats the live one's).
fn represents(stored: &Entry, row: &Entry) -> bool {
    match (stored, row) {
        (Entry::Tool(s), Entry::Tool(l)) => s.call_id.is_some() && s.call_id == l.call_id,
        (Entry::Assistant(s), Entry::Assistant(l)) => {
            !s.text.is_empty() && !l.text.is_empty() && (s.text.starts_with(&l.text) || l.text.starts_with(&s.text))
        }
        _ => false,
    }
}

/// `object` merged into `into` key by key (a partial update never clears what it does not name).
pub fn merge(into: &mut Map<String, Value>, object: &Value) {
    if let Some(o) = object.as_object() {
        for (k, v) in o {
            into.insert(k.clone(), v.clone());
        }
    }
}

#[cfg(test)]
mod tests;
