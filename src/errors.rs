//! Refusals over HTTP: `{"ok": false, "error": <sentence>, "code": <code>}` (spec: HTTP-10).
//! The sentence is for people; the code is for programs, so a client can tell an unknown id
//! from a bad parameter without reading English.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

/// The code of a refusal, from its HTTP status and, for 400s, its sentence.
pub fn code(status: StatusCode, msg: &str) -> &'static str {
    match status {
        StatusCode::UNAUTHORIZED => return "unauthenticated",
        StatusCode::FORBIDDEN => return "forbidden",
        StatusCode::INTERNAL_SERVER_ERROR => return "internal",
        StatusCode::SERVICE_UNAVAILABLE => return "unavailable",
        StatusCode::CONFLICT => return "conflict",
        _ => {}
    }
    let m = msg.to_ascii_lowercase();
    if m.starts_with("unknown method") || m.starts_with("unknown edge call") {
        "unknown_method"
    } else if m.contains("storage did not confirm") || m.contains("served by another server") || m.contains("needs the daemon") || m.contains("needs the machine") {
        "unavailable"
    } else if m.contains(" is already ") {
        "conflict"
    } else if m.starts_with("no ") || m.starts_with("unknown ") || m.contains("is unknown or expired") {
        "not_found"
    } else {
        "bad_param"
    }
}

/// A refusal with its sentence and code.
pub fn answer(status: StatusCode, msg: impl AsRef<str>) -> Response {
    let msg = msg.as_ref();
    (status, Json(json!({"ok": false, "error": msg, "code": code(status, msg)}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::code;
    use axum::http::StatusCode as S;

    #[test]
    fn codes() {
        assert_eq!(code(S::BAD_REQUEST, "unknown method x.y"), "unknown_method");
        assert_eq!(code(S::BAD_REQUEST, "missing 'title'"), "bad_param");
        assert_eq!(code(S::BAD_REQUEST, "mode must be exclusive|shared"), "bad_param");
        assert_eq!(code(S::BAD_REQUEST, "no task t9"), "not_found");
        assert_eq!(code(S::BAD_REQUEST, "no active agent matches 'x'"), "not_found");
        assert_eq!(code(S::BAD_REQUEST, "t3 is already done (by a). Check"), "conflict");
        assert_eq!(code(S::BAD_REQUEST, "decided, but storage did not confirm it in time — retry"), "unavailable");
        assert_eq!(code(S::FORBIDDEN, "missing x-state header"), "forbidden");
        assert_eq!(code(S::UNAUTHORIZED, "signed out"), "unauthenticated");
    }
}
