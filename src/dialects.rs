//! Agents whose hooks speak another JSON than Claude Code's and Codex's: Antigravity and Grok Build
//! (formerly Cursor). Their payloads are translated in and the answers back out.

use crate::engine::Engine;
use crate::fallback::answer;
use crate::hooks::{take_step, text};
use crate::params::ps;
use serde_json::{json, Value};
use std::sync::Arc;

/// The session a hook payload speaks for, in any dialect; None when State ignores the payload
/// (unreadable, no session, or a session starting with `/`), so that it binds nothing.
pub fn session_of(kind: &str, raw: &[u8]) -> Option<String> {
    let v = serde_json::from_slice::<Value>(raw).ok()?;
    let session = match kind {
        "antigravity" => text(&v, "conversationId"),
        "grok" | "cursor" => conversation(&v),
        _ => text(&v, "session_id"),
    };
    (!session.is_empty() && !session.starts_with('/')).then(|| session.to_string())
}

/// Antigravity (app, IDE and CLI): camelCase payloads keyed by `conversationId`.
pub fn antigravity(engine: &Arc<Engine>, v: &Value, raw_len: usize) -> String {
    let event = text(v, "hookEventName");
    let hook = match event {
        "SessionStart" | "PreToolUse" | "PostToolUse" | "Stop" => event,
        // the first model call of a turn carries the user's request; later ones only pick up news
        "PreInvocation" if v["invocationNum"].as_u64() == Some(0) => "UserPromptSubmit",
        "PreInvocation" => "Notify",
        _ => return answer("antigravity", event).into(),
    };
    let args = &v["toolCall"]["args"];
    let (tool, input) = match text(&v["toolCall"], "name") {
        "" => ("", Value::Null),
        "run_command" => ("Bash", json!({"command": args["CommandLine"]})),
        "read_file" => ("Read", json!({"file_path": args["Path"]})),
        "write_file" => ("Write", json!({"file_path": args["Path"]})),
        "edit_file" => ("Edit", json!({"file_path": args["Path"]})),
        other => (other, args.clone()),
    };
    // a tool's output, when it was sent to us
    let result = v["result"].as_str();
    let native = json!({
        "session_id": text(v, "conversationId"), "cwd": ps(v, "cwd").or(v["workspacePaths"][0].as_str()).unwrap_or(""), "hook_event_name": hook, "prompt": text(v, "lastUserInput"),
        "tool_name": tool, "tool_input": input, "tool_use_id": v["toolCall"]["id"], "transcript_path": text(v, "transcriptPath"),
        "tool_response": ps(v, "error").map(|e| json!({"error": e})),
        // news reaches the model only through PreInvocation and SessionStart, or after a tool whose
        // output was sent to us: everywhere else it waits instead of being marked delivered
        "hold_news": match event {
            "SessionStart" | "PreInvocation" => false,
            "PostToolUse" => result.is_none(),
            _ => true,
        },
    });
    let context = match take_step(engine, "antigravity", &native, raw_len) {
        Err(why) => return json!({"decision": "deny", "reason": why}).to_string(),
        Ok(context) => context,
    };
    match (event, result) {
        ("SessionStart" | "PreInvocation", _) if !context.is_empty() => json!({"injectSteps": [{"systemMessage": {"systemMessage": context}}]}).to_string(),
        // after a tool, news rides along with its output
        ("PostToolUse", Some(result)) if !context.is_empty() => json!({"overwriteResult": format!("{result}\n\n{context}")}).to_string(),
        _ => answer("antigravity", event).into(),
    }
}

/// Grok Build (formerly Cursor), Agents Window hooks: snake_case payloads, camelCase events.
pub fn grok(engine: &Arc<Engine>, v: &Value, raw_len: usize) -> String {
    let event = text(v, "hook_event_name");
    let hook = match event {
        "sessionStart" => "SessionStart",
        "beforeSubmitPrompt" => "UserPromptSubmit",
        "preToolUse" => "PreToolUse",
        "postToolUse" | "afterFileEdit" => "PostToolUse",
        "stop" => "Stop",
        "sessionEnd" => "SessionEnd",
        _ => return answer("grok", event).into(),
    };
    let (tool, input) = match text(v, "tool_name") {
        _ if event == "afterFileEdit" => ("Edit", json!({"file_path": text(v, "file_path")})),
        "Shell" => ("Bash", v["tool_input"].clone()),
        other => (other, v["tool_input"].clone()),
    };
    let native = json!({
        "session_id": conversation(v), "cwd": ps(v, "cwd").or(v["workspace_roots"][0].as_str()).unwrap_or(""), "hook_event_name": hook, "prompt": text(v, "prompt"),
        "tool_name": tool, "tool_input": input, "tool_use_id": v["tool_use_id"], "transcript_path": text(v, "transcript_path"),
        // only sessionStart and postToolUse answers reach the model
        "hold_news": !matches!(event, "sessionStart" | "postToolUse"),
    });
    match (event, take_step(engine, "grok", &native, raw_len)) {
        (_, Err(why)) => json!({"permission": "deny", "agent_message": why, "user_message": why}).to_string(),
        ("sessionStart" | "postToolUse", Ok(context)) if !context.is_empty() => json!({"additional_context": context}).to_string(),
        _ => answer("grok", event).into(),
    }
}

/// Grok Build's session, by either of the names it has had.
fn conversation(v: &Value) -> &str {
    ps(v, "conversation_id").unwrap_or(text(v, "session_id"))
}
