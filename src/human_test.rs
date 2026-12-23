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

/// The one who edited is blamed, not the one whose folder it was: State saw the call, with the file's path.
#[test]
fn an_edit_in_another_worktree_is_its_authors() {
    let f = fixture("blame");
    let shop = std::fs::canonicalize(f._tmp.join("shop")).unwrap().to_string_lossy().to_string();
    hook(&f.engine, "claude", "s-main", &shop, json!({"hook_event_name": "SessionStart"}));
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    call(&f, "lock.freeze", json!({"by": "human", "resources": ["server/auth.ts"], "reason": "audit"}));
    let step = |event: &str| hook(&f.engine, "claude", "s-main", &shop, json!({"hook_event_name": event, "tool_name": "Edit", "tool_use_id": "e1", "tool_input": {"file_path": format!("{}/server/auth.ts", f.a)}, "tool_response": {}}));
    if step("PreToolUse").contains("\"deny\"") {
        return; // (refused, as it should be: nothing to put down to anybody)
    }
    std::fs::write(Path::new(&f.a).join("server/auth.ts"), "export const x = 1;\n").unwrap();
    step("PostToolUse");
    scan.scan(&f.engine, &f.a);
    let (innocent, titles) = (session(&f, "s-claude"), |id: &str| f.engine.read(|s| s.conflicts.values().filter(|c| c.agents.iter().any(|a| a == id)).map(|c| c.title.clone()).collect::<Vec<_>>()));
    assert!(titles(&innocent).is_empty(), "claude in the worktree a did nothing, and the human reads: {:?}", titles(&innocent));
}

/// docs/architecture.md: refused are the shell commands whose writes are visible in the command: `mv`,
/// `cp`, `rm` … and git commands that rewrite files. A command on the folder is one on what is in it.
#[test]
fn a_command_on_a_folder_is_one_on_the_frozen_file_in_it() {
    let f = fixture("freeze-folder");
    call(&f, "lock.freeze", json!({"by": "human", "resources": ["server/auth.ts", "web/*"], "reason": "audit"}));
    let sh = |command: &str| refused(&f, "s-codex", &f.u, "Bash", json!({"command": command}));
    assert!(sh("rm server/auth.ts") && sh("git checkout a -- server/auth.ts") && sh("rm -rf web/src"));
    let through: Vec<&str> = [
        "rm -rf server", "mv server old", "rm -rf web", "git rm -r web", "git checkout -- web",
        "cp /tmp/auth.ts server/", "mv /tmp/auth.ts server/",
        "git checkout HEAD server/auth.ts", "git checkout -- .", "git restore .", "git reset --hard",
    ].into_iter().filter(|c| !sh(c)).collect();
    assert!(through.is_empty(), "went through with the files frozen: {through:#?}");
}

/// `state_tell` to "human" is for a question only the human can answer. Whoever then asks "what needs
/// me?" must see it, on the dashboard or through an assistant that looks for the first time.
#[test]
fn a_question_to_the_human_needs_the_human() {
    let f = fixture("ask-human");
    call(&f, "note.send", json!({"agent": session(&f, "s-codex"), "to": "human", "text": "Are totals in cents or in decimals?"}));
    let boss = |v: Value| hook(&f.engine, "claude", "s-boss", &f.a, v);
    boss(json!({"hook_event_name": "SessionStart"}));
    let asked = call(&f, "attention", json!({"kind": "human", "format": "text"}))["text"].as_str().unwrap().to_string();
    let after = boss(json!({"hook_event_name": "PostToolUse", "tool_name": "mcp__state-operator__state_attention", "tool_input": {}}));
    let next = boss(json!({"hook_event_name": "UserPromptSubmit", "prompt": "Did any of the agents ask me something today?"}));
    assert!([&asked, &after, &next].iter().any(|t| t.contains("cents or in decimals")), "asked what needs them: {asked:?}; then {after:?}; then {next:?}");
}
