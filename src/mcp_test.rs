//! What a model sees of State's MCP tools, end to end: a call as an agent makes it, the text it
//! gets back.

use crate::e2e_test::{fixture, Fixture};
use crate::mcp::{handle_message, Ctx};
use serde_json::{json, Value};

/// A tool call by an agent (`kind` in `cwd`) or by a human's assistant (kind "human"): the text,
/// and whether it is an error.
fn call(f: &Fixture, kind: &str, cwd: &str, name: &str, args: Value) -> (String, bool) {
    let ctx = Ctx { kind: kind.into(), cwd: cwd.into(), process: None, agent: None, operator: kind == "human", channel: false };
    let rpc = |m: &str, p: Value, _ms: u64| crate::rpc::call(&f.engine, m, &p);
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
    let r = handle_message(&msg, &ctx, &rpc).unwrap()["result"].clone();
    (r["content"][0]["text"].as_str().unwrap().to_string(), r["isError"] == true)
}
fn claude(f: &Fixture, name: &str, args: Value) -> String {
    call(f, "claude", &f.a, name, args).0
}
fn codex(f: &Fixture, name: &str, args: Value) -> String {
    call(f, "codex", &f.u, name, args).0
}

#[test]
fn a_tool_call_speaks_for_its_own_session_only() {
    let f = fixture("mcp-speaks");
    let victim = f.engine.read(|s| s.agents.values().find(|a| a.kind == "codex").unwrap().id.clone());
    claude(&f, "state_tell", json!({"to": "codex", "text": "keep the login form"}));
    // the news of another agent is neither shown nor used up by naming it
    let got = claude(&f, "state_sync", json!({"agent": victim}));
    assert!(!got.contains("keep the login form") && got.contains("does not take it: agent"), "{got}");
    assert!(codex(&f, "state_sync", json!({})).contains("keep the login form"));
    // nor is a message recorded as another's
    claude(&f, "state_tell", json!({"to": "codex", "text": "drop it", "agent": victim, "by": "human"}));
    let got = codex(&f, "state_sync", json!({}));
    assert!(got.contains("drop it") && got.contains("claude"), "{got}");
    // whom a question is about is another matter
    let got = claude(&f, "state_digest", json!({"agent": "codex"}));
    assert!(got.contains("codex") && !got.contains("- claude"), "{got}");
    assert!(claude(&f, "state_digest", json!({})).contains("- claude"));
}

#[test]
fn a_name_that_is_not_a_tool_runs_nothing() {
    let f = fixture("mcp-names");
    for (name, args) in [("state.snapshot", json!({})), ("conflict.open", json!({"title": "fake"})), ("state_status", json!({})), ("state_freeze", json!({"resources": ["x"], "reason": "y"}))] {
        let (text, error) = call(&f, "claude", &f.a, name, args);
        assert!(error && text.len() < 600, "{name}: {text}");
    }
    assert!(f.engine.read(|s| s.conflicts.is_empty() && s.claims.values().next().is_none()));
}
