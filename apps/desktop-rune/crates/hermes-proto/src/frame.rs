//! Classifying inbound JSON-RPC frames the way `JsonRpcRequestChannel.handleFrame` does.

use serde_json::{Value, json};

/// A JSON-RPC error object. Its `Debug` shows `data`'s shape only ([`JsonShape`]): an error's data
/// may echo what was sent.
#[derive(Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl std::fmt::Debug for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcError")
            .field("code", &self.code)
            .field("message", &self.message)
            .field("data", &self.data.as_ref().map(JsonShape))
            .finish()
    }
}

/// A JSON value's shape for `Debug`: `{3 keys}`, `[12 items]`, `<40 chars>`; other scalars as
/// they are. Frames carry the conversation, which does not belong in a log.
pub struct JsonShape<'a>(pub &'a Value);

impl std::fmt::Debug for JsonShape<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Value::Object(o) => write!(f, "{{{} keys}}", o.len()),
            Value::Array(a) => write!(f, "[{} items]", a.len()),
            Value::String(s) => write!(f, "<{} chars>", s.chars().count()),
            other => write!(f, "{other}"),
        }
    }
}

impl RpcError {
    /// `-32601`: the method does not exist (or the gateway does not serve it here).
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// `-32603`: internal error (a handler failed).
    pub const INTERNAL_ERROR: i64 = -32603;
    /// `4404`: the client declined a server request because the session is not shown
    /// (`JSON_RPC_SESSION_NOT_SHOWN`; only sent to a backend that counts declines).
    pub const SESSION_NOT_SHOWN: i64 = 4404;

    pub fn method_not_found(method: &str) -> RpcError {
        RpcError { code: Self::METHOD_NOT_FOUND, message: format!("method not found: {method}"), data: None }
    }

    /// The `data.reason` string the gateway attaches to many errors.
    pub fn reason(&self) -> Option<&str> {
        self.data.as_ref()?.get("reason")?.as_str()
    }

    pub(crate) fn from_value(v: &Value) -> RpcError {
        RpcError {
            code: v.get("code").and_then(Value::as_i64).unwrap_or(0),
            message: v.get("message").and_then(Value::as_str).unwrap_or_default().to_owned(),
            data: v.get("data").cloned(),
        }
    }

    pub(crate) fn to_value(&self) -> Value {
        match &self.data {
            Some(data) => json!({"code": self.code, "message": self.message, "data": data}),
            None => json!({"code": self.code, "message": self.message}),
        }
    }
}

/// What one inbound text frame is.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    /// A server→client request: a string id and a method.
    ServerRequest { id: String, method: String, params: Value },
    /// A response to one of our requests (or a pong, whose id is a string).
    Response { id: Value, result: Result<Value, RpcError> },
    /// `{"method":"event","params":{"type":...}}`.
    Event(Value),
    /// An error frame without a request id.
    UncorrelatedError(RpcError),
    /// Valid JSON object that is none of the above.
    Other,
}

/// Classify one text frame; `None` when it is not a JSON object.
pub fn classify(text: &str) -> Option<Incoming> {
    let frame: Value = serde_json::from_str(text).ok()?;
    let obj = frame.as_object()?;

    let id = obj.get("id").filter(|id| !id.is_null());
    let method = obj.get("method").and_then(Value::as_str);
    let params = || match obj.get("params") {
        Some(p) if p.is_object() => p.clone(),
        _ => Value::Object(Default::default()),
    };

    // A string id plus a method is a server→client request, except `event` notifications
    // (`isServerRequestFrame` in the TS channel excludes them too).
    if let (Some(Value::String(id)), Some(method)) = (id, method)
        && method != "event"
    {
        return Some(Incoming::ServerRequest { id: id.clone(), method: method.to_owned(), params: params() });
    }
    if let Some(id) = id {
        let result = match obj.get("error") {
            Some(e) if !e.is_null() => Err(RpcError::from_value(e)),
            _ => Ok(obj.get("result").cloned().unwrap_or(Value::Null)),
        };
        return Some(Incoming::Response { id: id.clone(), result });
    }
    if let Some(e) = obj.get("error").filter(|e| !e.is_null()) {
        return Some(Incoming::UncorrelatedError(RpcError::from_value(e)));
    }
    if method == Some("event") && obj.get("params").and_then(|p| p.get("type")).and_then(Value::as_str).is_some() {
        return Some(Incoming::Event(params()));
    }
    Some(Incoming::Other)
}
