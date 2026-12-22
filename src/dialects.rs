//! Agents whose hooks speak another JSON than Claude Code's and Codex's: Antigravity and Grok Build
//! (formerly Cursor). Their payloads are translated in and the answers back out.

use crate::engine::Engine;
use crate::hooks::{handle_native, s};
use serde_json::{json, Value};
use std::sync::Arc;

/// The session a hook payload speaks for, in any dialect; None when State ignores the payload
/// (unreadable, no session, or a session starting with `/`), so that it binds nothing.
pub fn session_of(kind: &str, raw: &[u8]) -> Option<String> {
    let v = serde_json::from_slice::<Value>(raw).ok()?;
    let session = match kind {
        "antigravity" => s(&v, "conversationId"),
        "grok" | "cursor" => Some(s(&v, "conversation_id")).filter(|x| !x.is_empty()).unwrap_or(s(&v, "session_id")),
        _ => s(&v, "session_id"),
    };
    (!session.is_empty() && !session.starts_with('/')).then(|| session.to_string())
}

/// What a foreign agent must get when State has nothing to say (or is unsure): Grok Build's
/// permission hooks treat a missing or malformed answer as a refusal. Antigravity reads `{}` as an
/// allow (its hook docs: `decision` defaults to allow, and a failed hook fails open); its
/// PreToolUse still gets the explicit allow (spec HOOK-1).
pub fn foreign_default(kind: &str, event: &str) -> String {
    match (kind, event) {
        ("antigravity", "PreToolUse") => json!({"decision": "allow"}).to_string(),
        ("antigravity", _) => "{}".into(),
        ("grok" | "cursor", "preToolUse" | "beforeShellExecution" | "beforeMCPExecution" | "beforeReadFile") => json!({"permission": "allow"}).to_string(),
        ("grok" | "cursor", "beforeSubmitPrompt") => json!({"continue": true}).to_string(),
        // an unreadable payload names no event: allow whichever it was
        ("grok" | "cursor", "") => json!({"permission": "allow", "continue": true}).to_string(),
        ("grok" | "cursor", _) => "{}".into(),
        _ => String::new(),
    }
}

/// The native answer: (refusal reason if denied, context to show the agent).
fn native_answer(out: &str) -> (Option<String>, String) {
    let v: Value = serde_json::from_str(out).unwrap_or(Value::Null);
    let h = &v["hookSpecificOutput"];
    let deny = (h["permissionDecision"] == "deny").then(|| h["permissionDecisionReason"].as_str().unwrap_or("blocked by State").to_string());
    (deny, h["additionalContext"].as_str().unwrap_or("").to_string())
}

/// Antigravity (app, IDE and CLI): camelCase payloads keyed by `conversationId`.
pub fn antigravity(engine: &Arc<Engine>, v: &Value, raw_len: usize) -> String {
    let event = s(v, "hookEventName").to_string();
    let cwd = Some(s(v, "cwd")).filter(|c| !c.is_empty()).map(|c| c.to_string()).or_else(|| v["workspacePaths"][0].as_str().map(|x| x.to_string())).unwrap_or_default();
    let (tool, input) = match v["toolCall"]["name"].as_str().unwrap_or("") {
        "" => (String::new(), Value::Null),
        "run_command" => ("Bash".to_string(), json!({"command": v["toolCall"]["args"]["CommandLine"]})),
        "read_file" => ("Read".to_string(), json!({"file_path": v["toolCall"]["args"]["Path"]})),
        "write_file" => ("Write".to_string(), json!({"file_path": v["toolCall"]["args"]["Path"]})),
        "edit_file" => ("Edit".to_string(), json!({"file_path": v["toolCall"]["args"]["Path"]})),
        other => (other.to_string(), v["toolCall"]["args"].clone()),
    };
    let hook = match event.as_str() {
        "SessionStart" => "SessionStart",
        // the first model call of a turn carries the user's request; later ones only pick up news
        "PreInvocation" if v["invocationNum"].as_u64() == Some(0) => "UserPromptSubmit",
        "PreInvocation" => "Notify",
        "PreToolUse" => "PreToolUse",
        "PostToolUse" => "PostToolUse",
        "Stop" => "Stop",
        _ => return foreign_default("antigravity", &event),
    };
    let native = json!({
        "session_id": s(v, "conversationId"), "cwd": cwd, "hook_event_name": hook, "prompt": s(v, "lastUserInput"),
        "tool_name": tool, "tool_input": input, "tool_use_id": v["toolCall"]["id"], "transcript_path": s(v, "transcriptPath"),
        "tool_response": if s(v, "error").is_empty() { Value::Null } else { json!({"error": s(v, "error")}) },
        // news reaches the model only through PreInvocation and SessionStart, or after a tool whose
        // output was sent to us: everywhere else it waits instead of being marked delivered
        "hold_news": match event.as_str() {
            "SessionStart" | "PreInvocation" => false,
            "PostToolUse" => v.get("result").and_then(|r| r.as_str()).is_none(),
            _ => true,
        },
    });
    let (deny, ctx) = native_answer(&handle_native(engine, "antigravity", &native, raw_len));
    match event.as_str() {
        "PreToolUse" => match deny {
            Some(r) => json!({"decision": "deny", "reason": r}).to_string(),
            None => json!({"decision": "allow"}).to_string(),
        },
        "SessionStart" | "PreInvocation" if !ctx.is_empty() => json!({"injectSteps": [{"systemMessage": {"systemMessage": ctx}}]}).to_string(),
        // after a tool, news rides along with its output (only when the output was sent to us)
        "PostToolUse" if !ctx.is_empty() && v.get("result").and_then(|r| r.as_str()).is_some() => json!({"overwriteResult": format!("{}\n\n{ctx}", s(v, "result"))}).to_string(),
        _ => "{}".into(),
    }
}

/// Grok Build (formerly Cursor), Agents Window hooks: snake_case payloads, camelCase events.
pub fn grok(engine: &Arc<Engine>, v: &Value, raw_len: usize) -> String {
    let event = s(v, "hook_event_name").to_string();
    let session = Some(s(v, "conversation_id")).filter(|x| !x.is_empty()).unwrap_or(s(v, "session_id")).to_string();
    let cwd = Some(s(v, "cwd")).filter(|c| !c.is_empty()).map(|c| c.to_string()).or_else(|| v["workspace_roots"][0].as_str().map(|x| x.to_string())).unwrap_or_default();
    let raw_tool = s(v, "tool_name");
    let mut input = v.get("tool_input").cloned().unwrap_or(Value::Null);
    let tool = match raw_tool {
        "Shell" => "Bash".to_string(),
        other => other.to_string(),
    };
    let hook = match event.as_str() {
        "sessionStart" => "SessionStart",
        "beforeSubmitPrompt" => "UserPromptSubmit",
        "preToolUse" => "PreToolUse",
        "postToolUse" => "PostToolUse",
        "afterFileEdit" => {
            input = json!({"file_path": s(v, "file_path")});
            "PostToolUse"
        }
        "stop" => "Stop",
        "sessionEnd" => "SessionEnd",
        _ => return foreign_default("grok", &event),
    };
    let tool = if event == "afterFileEdit" { "Edit".to_string() } else { tool };
    let native = json!({
        "session_id": session, "cwd": cwd, "hook_event_name": hook, "prompt": s(v, "prompt"),
        "tool_name": tool, "tool_input": input, "tool_use_id": v.get("tool_use_id").cloned().unwrap_or(Value::Null), "transcript_path": s(v, "transcript_path"),
        // only sessionStart and postToolUse answers reach the model
        "hold_news": !matches!(event.as_str(), "sessionStart" | "postToolUse"),
    });
    let (deny, ctx) = native_answer(&handle_native(engine, "grok", &native, raw_len));
    match event.as_str() {
        "preToolUse" => match deny {
            Some(r) => json!({"permission": "deny", "agent_message": r, "user_message": r}).to_string(),
            None => json!({"permission": "allow"}).to_string(),
        },
        "beforeSubmitPrompt" => json!({"continue": true}).to_string(),
        "sessionStart" | "postToolUse" if !ctx.is_empty() => json!({"additional_context": ctx}).to_string(),
        _ => "{}".into(),
    }
}
