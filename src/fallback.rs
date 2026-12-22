//! What an agent's hook answers when State has nothing to say, is unsure or is not there. Shared by
//! `state` and the tiny `state-hook` binary: standard library only.

/// Grok Build's permission hooks treat a missing or malformed answer as a refusal: without an
/// "allow" the agent would stop because State is down. Antigravity reads `{}` as an allow (its hook
/// docs: `decision` defaults to allow, and a failed hook fails open); its PreToolUse still gets the
/// explicit one (spec HOOK-1). Claude Code and Codex need no answer at all.
pub fn answer(kind: &str, event: &str) -> &'static str {
    match (kind, event) {
        ("antigravity", "PreToolUse") => r#"{"decision":"allow"}"#,
        ("antigravity", _) => "{}",
        ("grok" | "cursor", "preToolUse" | "beforeShellExecution" | "beforeMCPExecution" | "beforeReadFile") => r#"{"permission":"allow"}"#,
        ("grok" | "cursor", "beforeSubmitPrompt") => r#"{"continue":true}"#,
        // an unreadable payload names no event: allow whichever it was
        ("grok" | "cursor", "") => r#"{"continue":true,"permission":"allow"}"#,
        ("grok" | "cursor", _) => "{}",
        _ => "",
    }
}

/// The same for a payload that nobody has read.
pub fn answer_to(kind: &str, payload: &[u8]) -> &'static str {
    let payload = String::from_utf8_lossy(payload);
    answer(kind, field(&payload, if kind == "antigravity" { "hookEventName" } else { "hook_event_name" }))
}

/// The value of a top-level text field, found without a JSON parser (`"key": "value"`).
fn field<'a>(body: &'a str, key: &str) -> &'a str {
    let value = || body.split_once(&format!("\"{key}\""))?.1.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?.split('"').next();
    value().unwrap_or("")
}
