use serde_json::{json, Value};

/// The one refusal shape, so the three refusal paths cannot drift apart: the
/// id rides when a command named one, `ok` is `false`, the error carries the
/// fixed code and its text.
pub(super) fn refusal_body(id: u64, code: &str, text: &str) -> Value {
    json!({
        "id": id,
        "ok": false,
        "error": { "code": code, "text": text },
    })
}
