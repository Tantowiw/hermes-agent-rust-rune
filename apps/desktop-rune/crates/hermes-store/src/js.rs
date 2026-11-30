//! JavaScript's loose coercions over parsed JSON, as the TypeScript normalizers apply them.
//!
//! A key absent from an object is `undefined` (passed here as `None`); a JSON `null` is
//! `Some(Value::Null)`. Both are falsy.

use serde_json::Value;

/// JavaScript truthiness: `null`, `undefined`, `false`, `""` and `0` are falsy.
pub fn falsy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        Some(_) => false,
    }
}

/// `String(value)`.
pub fn string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number(n),
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            items.iter().map(|v| if v.is_null() { String::new() } else { string(v) }).collect::<Vec<_>>().join(",")
        }
        Value::Object(_) => "[object Object]".into(),
    }
}

fn number(n: &serde_json::Number) -> String {
    if n.is_i64() || n.is_u64() {
        return n.to_string();
    }
    match n.as_f64() {
        Some(f) if f.fract() == 0.0 && f.abs() < 1e21 => format!("{f:.0}"),
        _ => n.to_string(),
    }
}

/// `String(value || '')`: the way the normalizers read a loose field.
pub fn str_of(value: Option<&Value>) -> String {
    match value {
        Some(v) if !falsy(Some(v)) => string(v),
        _ => String::new(),
    }
}

/// `str_of(value).trim()`.
pub fn trimmed(value: Option<&Value>) -> String {
    str_of(value).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn coercions_match_javascript() {
        assert_eq!(str_of(None), "");
        assert_eq!(str_of(Some(&json!(null))), "");
        assert_eq!(str_of(Some(&json!(0))), "");
        assert_eq!(str_of(Some(&json!(2200))), "2200");
        assert_eq!(str_of(Some(&json!(22.0))), "22");
        assert_eq!(str_of(Some(&json!(true))), "true");
        assert_eq!(str_of(Some(&json!({"a": 1}))), "[object Object]");
        assert_eq!(str_of(Some(&json!([1, null, "x"]))), "1,,x");
    }
}
