//! What the human sees and does: their freeze, their queue, their numbers.

use crate::e2e_test::{fixture, hook, sh, Fixture};
use serde_json::{json, Value};
use std::path::Path;

fn call(f: &Fixture, method: &str, p: Value) -> Value {
    crate::rpc::call(&f.engine, method, &p).unwrap()
}

fn session(f: &Fixture, sid: &str) -> String {
    f.engine.read(|s| s.agents.values().find(|a| a.session == sid).unwrap().id.clone())
}

/// Whether State refuses this tool call.
fn refused(f: &Fixture, sid: &str, cwd: &str, tool: &str, input: Value) -> bool {
    let kind = if sid == "s-codex" { "codex" } else { "claude" };
    hook(&f.engine, kind, sid, cwd, json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input})).contains("\"deny\"")
}

/// A freeze is on the file, wherever the session that edits it was started: in the main checkout while
/// it works in a worktree, or in the folder above the repository.
#[test]
fn a_frozen_file_is_frozen_in_every_copy_for_every_session() {
    let f = fixture("freeze-copies");
    let shop = std::fs::canonicalize(f._tmp.join("shop")).unwrap().to_string_lossy().to_string();
    let above = std::fs::canonicalize(&f._tmp).unwrap().to_string_lossy().to_string();
    for (sid, cwd) in [("s-main", &shop), ("s-above", &above)] {
        hook(&f.engine, "claude", sid, cwd, json!({"hook_event_name": "SessionStart"}));
    }
    call(&f, "lock.freeze", json!({"by": "human", "resources": ["server/auth.ts"], "reason": "audit"}));
    let edit = |sid: &str, cwd: &str, copy: &str| refused(&f, sid, cwd, "Edit", json!({"file_path": format!("{copy}/server/auth.ts")}));
    assert!(edit("s-main", &shop, &shop), "its own copy");
    let through: Vec<&str> = [
        ("a session of the main checkout edits a worktree", edit("s-main", &shop, &f.a)),
        ("the same after it went there (cd)", edit("s-main", &f.a, &f.a)),
        ("a shell command that goes there", refused(&f, "s-main", &shop, "Bash", json!({"command": format!("cd {} && rm server/auth.ts", f.a)}))),
        ("a session started above the repository", edit("s-above", &above, &shop)),
    ].into_iter().filter(|(_, refused)| !refused).map(|(what, _)| what).collect();
    assert!(through.is_empty(), "the frozen file was open to: {through:#?}");
}
