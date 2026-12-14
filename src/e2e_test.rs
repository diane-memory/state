//! End-to-end checks of the coordination core on a real git repository with two worktrees: a
//! contract change in one worktree reaches the agent building on it in the other, in either order,
//! knowledge anchored to the old contract goes stale, and adapting closes the conflict.

use crate::engine::Engine;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

fn sh(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success();
    assert!(ok, "git {args:?}");
}

struct Fixture {
    engine: Arc<Engine>,
    a: String,
    u: String,
    _tmp: std::path::PathBuf,
}

fn fixture(name: &str) -> Fixture {
    let tmp = std::env::temp_dir().join(format!("state-e2e-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let repo = tmp.join("shop");
    std::fs::create_dir_all(repo.join("server")).unwrap();
    std::fs::create_dir_all(repo.join("web/src")).unwrap();
    std::fs::write(repo.join("server/auth.ts"), "export interface LoginRequest {\n  email: string;\n  password: string;\n}\nrouter.post('/api/auth/login', h);\n").unwrap();
    std::fs::write(repo.join("web/src/main.tsx"), "export const App = 1;\n").unwrap();
    sh(&repo, &["init", "-q", "-b", "main"]);
    sh(&repo, &["add", "."]);
    sh(&repo, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init"]);
    sh(&repo, &["worktree", "add", "-q", "../a", "-b", "a"]);
    sh(&repo, &["worktree", "add", "-q", "../u", "-b", "u"]);
    let engine = Engine::open(&tmp.join("data")).unwrap();
    let a = std::fs::canonicalize(tmp.join("a")).unwrap().to_string_lossy().to_string();
    let u = std::fs::canonicalize(tmp.join("u")).unwrap().to_string_lossy().to_string();
    for (kind, sid, cwd) in [("claude", "s-claude", &a), ("codex", "s-codex", &u)] {
        hook(&engine, kind, sid, cwd, json!({"hook_event_name": "SessionStart"}));
    }
    Fixture { engine, a, u, _tmp: tmp }
}

fn hook(e: &Arc<Engine>, kind: &str, sid: &str, cwd: &str, mut body: serde_json::Value) -> String {
    body["session_id"] = json!(sid);
    body["cwd"] = json!(cwd);
    crate::hooks::handle(e, kind, body.to_string().as_bytes())
}

fn write_form(f: &Fixture) {
    std::fs::write(Path::new(&f.u).join("web/src/LoginForm.tsx"), "import type { LoginRequest } from '../../server/auth';\nfetch('/api/auth/login', { body: '' });\n").unwrap();
    hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Write", "tool_use_id": "w1", "tool_input": {"file_path": format!("{}/web/src/LoginForm.tsx", f.u)}}));
}

fn change_contract(f: &Fixture) -> String {
    let p = Path::new(&f.a).join("server/auth.ts");
    let s = std::fs::read_to_string(&p).unwrap().replace("password: string;\n}", "password: string;\n  tenantId: string;\n}");
    std::fs::write(&p, s).unwrap();
    hook(&f.engine, "claude", "s-claude", &f.a, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": "e1", "tool_input": {"file_path": format!("{}/server/auth.ts", f.a)}}))
}

fn codex_id() -> String {
    crate::hooks::agent_id("codex", "s-codex")
}

#[test]
fn dependency_then_change() {
    let f = fixture("dc");
    let m = crate::rpc::call(&f.engine, "memory.remember", &json!({"kind": "codex", "cwd": f.u, "title": "Login takes email and password", "body": "LoginRequest is {email, password}", "anchors": ["server/auth.ts"]})).unwrap();
    write_form(&f);
    let reply = change_contract(&f);
    assert!(reply.contains("affects codex"), "author is told about the impact: {reply}");
    let (note, conflict, stale) = f.engine.read(|s| {
        let note = s.notifications.values().find(|n| n.agent == codex_id() && n.kind == "contract_changed").map(|n| n.text.clone());
        let conflict = s.conflicts.values().find(|c| c.kind == "dependency" && c.status == "open").map(|c| c.id.clone());
        let stale = s.memories.get(m["id"].as_str().unwrap()).map(|m| m.status.clone());
        (note, conflict, stale)
    });
    let note = note.expect("codex notified");
    assert!(note.contains("gained `tenantId: string`") && note.contains("LoginForm.tsx"), "{note}");
    assert!(conflict.is_some());
    assert_eq!(stale.as_deref(), Some("stale"));
    // the next hook delivers it; adapting the dependent closes the conflict
    let out = hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_use_id": "b1", "tool_input": {"command": "ls"}}));
    assert!(out.contains("tenantId"), "{out}");
    std::fs::write(Path::new(&f.u).join("web/src/LoginForm.tsx"), "import type { LoginRequest } from '../../server/auth';\nconst tenantId = '';\nfetch('/api/auth/login');\n").unwrap();
    hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Write", "tool_use_id": "w2", "tool_input": {"file_path": format!("{}/web/src/LoginForm.tsx", f.u)}}));
    let open: Vec<String> = f.engine.read(|s| s.conflicts.values().filter(|c| c.status == "open").map(|c| format!("{} {:?} {:?}", c.title, c.agents, c.resources)).collect());
    assert!(open.is_empty(), "{open:?}");
}

#[test]
fn change_then_dependency() {
    let f = fixture("cd");
    change_contract(&f);
    // codex starts building on the API only after it changed elsewhere: it must still be told
    write_form(&f);
    let note = f.engine.read(|s| s.notifications.values().find(|n| n.agent == codex_id() && n.kind == "contract_changed").map(|n| n.text.clone()));
    assert!(note.expect("late arrival notified").contains("tenantId"));
    // and only once
    hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_use_id": "r9", "tool_input": {"file_path": format!("{}/server/auth.ts", f.u)}}));
    let n = f.engine.read(|s| s.notifications.values().filter(|n| n.agent == codex_id() && n.kind == "contract_changed").count());
    assert_eq!(n, 1);
}

#[test]
fn claims_are_exclusive_and_survive_restart() {
    let f = fixture("cl");
    let a = crate::rpc::call(&f.engine, "claim.acquire", &json!({"kind": "claude", "cwd": f.a, "resources": ["server/auth.ts"]})).unwrap();
    assert_eq!(a["granted"], json!(true));
    let b = crate::rpc::call(&f.engine, "claim.acquire", &json!({"kind": "codex", "cwd": f.u, "resources": ["server/*"]})).unwrap();
    assert_eq!(b["granted"], json!(false));
    let version = f.engine.version();
    let dir = f.engine.dir.clone();
    drop(f.engine);
    let (state, _) = crate::store::Log::open(&dir).unwrap().recover().unwrap();
    assert_eq!(state.version, version);
    assert_eq!(state.claims.len(), 1);
}

#[test]
fn pause_is_enforced_and_operators_do_not_steal_messages() {
    let f = fixture("op");
    let codex = codex_id();
    // a directive is waiting for codex
    crate::rpc::call(&f.engine, "note.send", &json!({"from": "human", "to": codex, "text": "use the new client"})).unwrap();
    // an operator assistant sitting in codex's worktree reads everything...
    for m in ["state.overview", "state.report", "attention"] {
        crate::rpc::call(&f.engine, m, &json!({"kind": "human", "cwd": f.u})).unwrap();
    }
    // ...without consuming codex's message
    assert_eq!(f.engine.read(|s| s.pending_for(&codex).len()), 1);
    // pause: the next edit is refused, reads still go through
    crate::rpc::call(&f.engine, "agent.control", &json!({"by": "human", "id": codex, "paused": true, "reason": "review"})).unwrap();
    let edit = hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": {"file_path": format!("{}/web/src/main.tsx", f.u)}}));
    assert!(edit.contains("\"deny\"") && edit.contains("review"), "{edit}");
    let read = hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PreToolUse", "tool_name": "Read", "tool_input": {"file_path": format!("{}/web/src/main.tsx", f.u)}}));
    assert!(!read.contains("\"deny\""), "{read}");
    assert!(crate::view::attention(&f.engine).iter().any(|a| a["kind"] == "Paused"));
    crate::rpc::call(&f.engine, "agent.control", &json!({"by": "human", "id": codex, "paused": false})).unwrap();
    let edit = hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": {"file_path": format!("{}/web/src/main.tsx", f.u)}}));
    assert!(!edit.contains("\"deny\""), "{edit}");
    // a human freeze blocks edits to that file
    crate::rpc::call(&f.engine, "lock.freeze", &json!({"by": "human", "resources": ["server/auth.ts"], "reason": "audit"})).unwrap();
    let edit = hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": {"file_path": format!("{}/server/auth.ts", f.u)}}));
    assert!(edit.contains("\"deny\"") && edit.contains("frozen"), "{edit}");
}

/// Runs when STATE_TEST_PG points at a Postgres (e.g. postgresql://user@127.0.0.1:55432/db?sslmode=disable).
#[test]
fn postgres_log_round_trip() {
    let Ok(url) = std::env::var("STATE_TEST_PG") else { return };
    let ws = format!("test-{}", crate::model::now_ms());
    let dir = std::env::temp_dir().join(format!("state-pg-{ws}"));
    let cfg = crate::store::StoreCfg::Postgres { url: url.clone(), workspace: ws.clone() };
    let engine = crate::engine::Engine::open_cfg(&dir, &cfg, true).unwrap();
    crate::rpc::call(&engine, "task.create", &json!({"agent": "human", "title": "one"})).unwrap();
    let t = crate::rpc::call(&engine, "task.create", &json!({"agent": "human", "title": "two", "idem": "k1"})).unwrap();
    let dup = crate::rpc::call(&engine, "task.create", &json!({"agent": "human", "title": "two", "idem": "k1"})).unwrap();
    assert_eq!(dup["duplicate"], json!(true), "{t} {dup}");
    let claim = crate::rpc::call(&engine, "claim.acquire", &json!({"agent": "a", "resources": ["doc:x"]})).unwrap();
    assert_eq!(claim["granted"], json!(true));
    let version = engine.version();
    drop(engine);
    let mut log = crate::store::Log::open_cfg(&dir, &cfg).unwrap();
    let (state, _) = log.recover().unwrap();
    assert_eq!(state.version, version);
    assert_eq!(state.tasks.len(), 2);
    assert_eq!(state.claims.len(), 1);
}

#[test]
fn postgres_second_server_fences_the_first() {
    let Ok(url) = std::env::var("STATE_TEST_PG") else { return };
    let ws = format!("fence-{}", crate::model::now_ms());
    let cfg = crate::store::StoreCfg::Postgres { url, workspace: ws.clone() };
    let a = crate::engine::Engine::open_cfg(&std::env::temp_dir().join(format!("{ws}-a")), &cfg, true).unwrap();
    crate::rpc::call(&a, "task.create", &json!({"agent": "human", "title": "before"})).unwrap();
    // a deploy overlap: a second server takes the workspace
    let b = crate::engine::Engine::open_cfg(&std::env::temp_dir().join(format!("{ws}-b")), &cfg, true).unwrap();
    assert_eq!(b.read(|s| s.tasks.len()), 1, "the new owner sees what the old one wrote");
    // the old owner can no longer get anything durable...
    let r = crate::rpc::call(&a, "task.create", &json!({"agent": "human", "title": "stale writer"}));
    assert!(r.is_err(), "{r:?}");
    // ...and refuses further writes, while the new one works
    assert!(crate::rpc::call(&a, "task.create", &json!({"agent": "human", "title": "again"})).is_err());
    crate::rpc::call(&b, "task.create", &json!({"agent": "human", "title": "new owner"})).unwrap();
}

#[test]
fn wrong_notes_are_archived_and_leave_search() {
    let f = fixture("archive");
    let call = |m: &str, p: serde_json::Value| crate::rpc::call(&f.engine, m, &p).unwrap();
    let id = call("memory.remember", json!({"agent": "claude-x", "title": "Payments retry three times", "body": "The billing worker retries a failed charge three times with backoff.", "kind": "fact"}))["id"].as_str().unwrap().to_string();
    call("memory.status", json!({"agent": "human", "id": id, "status": "invalid", "reason": "wrong"}));
    std::thread::sleep(std::time::Duration::from_millis(5));
    std::env::set_var("STATE_ARCHIVE_INVALID_DAYS", "0");
    f.engine.tick();
    std::env::remove_var("STATE_ARCHIVE_INVALID_DAYS");
    assert_eq!(f.engine.read(|s| s.memories[&id].status.clone()), "archived");
    let hits = call("memory.recall", json!({"query": "billing retries charge"}));
    assert!(hits["memories"].as_array().unwrap().iter().all(|m| m["id"] != json!(id)), "archived note must not be recalled");
    // the same fact written again is a fresh note, not a confirmation of the archived one
    let again = call("memory.remember", json!({"agent": "claude-x", "title": "Payments retry three times", "body": "The billing worker retries a failed charge three times with backoff.", "kind": "fact"}));
    assert_ne!(again["id"], json!(id));
    // and an archived note can be restored
    call("memory.status", json!({"agent": "human", "id": id, "status": "active"}));
    assert_eq!(f.engine.read(|s| s.memories[&id].status.clone()), "active");
}

#[test]
fn an_edit_that_does_not_adapt_keeps_the_conflict_open() {
    let f = fixture("noadapt");
    write_form(&f);
    change_contract(&f);
    let id = f.engine.read(|s| s.conflicts.values().find(|c| c.kind == "dependency" && c.status == "open").map(|c| c.id.clone())).expect("conflict opened");
    // codex edits the form, but not for the new field
    std::fs::write(Path::new(&f.u).join("web/src/LoginForm.tsx"), "import type { LoginRequest } from '../../server/auth';\n// styling tweak\nfetch('/api/auth/login', { body: '' });\n").unwrap();
    hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Write", "tool_use_id": "w2", "tool_input": {"file_path": format!("{}/web/src/LoginForm.tsx", f.u)}}));
    let (status, check, told) = f.engine.read(|s| {
        let c = &s.conflicts[&id];
        let told = s.notifications.values().find(|n| n.agent == codex_id() && n.kind == "check").map(|n| n.text.clone());
        (c.status.clone(), c.check.clone(), told)
    });
    assert_eq!(status, "open", "an unrelated edit must not close it");
    assert!(check.unwrap_or_default().starts_with("missing"), "the verdict is recorded");
    assert!(told.expect("codex is told what is missing").contains("tenantId"));
    // the real adaptation closes it, and says why
    std::fs::write(Path::new(&f.u).join("web/src/LoginForm.tsx"), "import type { LoginRequest } from '../../server/auth';\nconst body: LoginRequest = { email, password, tenantId };\nfetch('/api/auth/login', { body });\n").unwrap();
    hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Write", "tool_use_id": "w3", "tool_input": {"file_path": format!("{}/web/src/LoginForm.tsx", f.u)}}));
    let (status, note) = f.engine.read(|s| (s.conflicts[&id].status.clone(), s.conflicts[&id].resolution.clone()));
    assert_eq!(status, "resolved");
    assert!(note.unwrap_or_default().contains("now uses `tenantId`"));
}

#[test]
fn contract_requirements_are_conservative() {
    use crate::reactor::{check_dependent, contract_requirements};
    let before = vec!["export interface LoginRequest { email: string; password: string; remember?: boolean }".to_string(), "export function legacyLogin(u: string)".to_string(), "route POST /api/v1/login".to_string()];
    let after = vec!["export interface LoginRequest { email: string; password: string; tenantId: string; sso?: string }".to_string()];
    let (must, must_not) = contract_requirements(&before, &after);
    assert_eq!(must, vec!["tenantId"], "optional fields are not required");
    assert_eq!(must_not, vec!["/api/v1/login", "legacyLogin", "remember"]);
    assert_eq!(check_dependent("send({ email, password, tenantId })", &must, &[]).0, "ok");
    assert_eq!(check_dependent("send({ email, password, tenantIdx })", &must, &[]).0, "missing", "whole words only");
    let (v, why) = check_dependent("legacyLogin(u); fetch('/api/v1/login')", &[], &must_not);
    assert_eq!(v, "missing");
    assert!(why.contains("legacyLogin") && why.contains("/api/v1/login"), "{why}");
    // a change with nothing to look for is not guessed at
    let (v, _) = check_dependent("anything", &[], &[]);
    assert_eq!(v, "unknown");
}

fn foreign(e: &Arc<Engine>, kind: &str, body: serde_json::Value) -> serde_json::Value {
    let out = crate::hooks::handle(e, kind, body.to_string().as_bytes());
    serde_json::from_str(&out).unwrap_or_else(|_| panic!("{kind} must always get JSON back, got {out:?}"))
}

#[test]
fn antigravity_and_grok_build_hooks_speak_their_own_formats() {
    let f = fixture("foreign");
    let e = &f.engine;
    // Antigravity in one worktree, Grok Build in the other
    foreign(e, "antigravity", json!({"hookEventName": "SessionStart", "conversationId": "ag-1", "cwd": f.a, "workspacePaths": [f.a]}));
    let ok = foreign(e, "grok", json!({"hook_event_name": "beforeSubmitPrompt", "conversation_id": "gb-1", "workspace_roots": [f.u], "prompt": "Build the login form"}));
    assert_eq!(ok, json!({"continue": true}));
    let (kinds, goal) = e.read(|s| {
        let kinds: std::collections::BTreeSet<String> = s.agents.values().map(|a| a.kind.clone()).collect();
        let goal = s.agents.values().find(|a| a.kind == "grok").and_then(|a| a.intention.as_ref().map(|i| i.text.clone()));
        (kinds, goal)
    });
    assert!(kinds.contains("antigravity") && kinds.contains("grok"), "{kinds:?}");
    assert_eq!(goal.as_deref(), Some("Build the login form"));

    // an ordinary edit is allowed, in each agent's own words
    let pre = |kind: &str, path: String| match kind {
        "antigravity" => foreign(e, kind, json!({"hookEventName": "PreToolUse", "conversationId": "ag-1", "cwd": f.a, "toolCall": {"id": "t1", "name": "edit_file", "args": {"Path": path}}})),
        _ => foreign(e, kind, json!({"hook_event_name": "preToolUse", "conversation_id": "gb-1", "cwd": f.u, "tool_name": "Write", "tool_input": {"file_path": path}, "tool_use_id": "t2"})),
    };
    assert_eq!(pre("antigravity", format!("{}/server/auth.ts", f.a)), json!({"decision": "allow"}));
    assert_eq!(pre("grok", format!("{}/server/auth.ts", f.u)), json!({"permission": "allow"}));

    // a frozen file is refused, in each agent's own words
    crate::rpc::call(e, "lock.freeze", &json!({"by": "human", "resources": ["server/auth.ts"], "reason": "under review"})).unwrap();
    let ag = pre("antigravity", format!("{}/server/auth.ts", f.a));
    assert_eq!(ag["decision"], "deny", "{ag}");
    assert!(ag["reason"].as_str().unwrap().contains("frozen"));
    let gb = pre("grok", format!("{}/server/auth.ts", f.u));
    assert_eq!(gb["permission"], "deny", "{gb}");
    assert!(gb["agent_message"].as_str().unwrap().contains("frozen"));

    // edits are recorded: Antigravity after a write tool, Grok Build from afterFileEdit
    std::fs::write(Path::new(&f.a).join("server/extra.ts"), "export const x = 1;\n").unwrap();
    foreign(e, "antigravity", json!({"hookEventName": "PostToolUse", "conversationId": "ag-1", "cwd": f.a, "toolCall": {"id": "t3", "name": "write_file", "args": {"Path": format!("{}/server/extra.ts", f.a)}}, "result": "ok"}));
    std::fs::write(Path::new(&f.u).join("web/src/LoginForm.tsx"), "fetch('/api/auth/login');\n").unwrap();
    foreign(e, "grok", json!({"hook_event_name": "afterFileEdit", "conversation_id": "gb-1", "workspace_roots": [f.u], "file_path": format!("{}/web/src/LoginForm.tsx", f.u), "edits": []}));
    let touched: Vec<String> = e.read(|s| s.touches.keys().filter(|r| r.ends_with("server/extra.ts") || r.ends_with("web/src/LoginForm.tsx")).cloned().collect());
    assert_eq!(touched.len(), 2, "{touched:?}");

    // news reaches them: Antigravity before its next model call, Grok Build after a tool
    let ag_id = e.read(|s| s.agents.values().find(|a| a.kind == "antigravity").map(|a| a.id.clone())).unwrap();
    let gb_id = e.read(|s| s.agents.values().find(|a| a.kind == "grok").map(|a| a.id.clone())).unwrap();
    crate::rpc::call(e, "note.send", &json!({"by": "human", "to": ag_id, "text": "Wait for the review before touching auth."})).unwrap();
    crate::rpc::call(e, "note.send", &json!({"by": "human", "to": gb_id, "text": "Use the new tenant field."})).unwrap();
    let inj = foreign(e, "antigravity", json!({"hookEventName": "PreInvocation", "invocationNum": 3, "conversationId": "ag-1", "cwd": f.a}));
    assert!(inj["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().unwrap_or("").contains("Wait for the review"), "{inj}");
    let ctx = foreign(e, "grok", json!({"hook_event_name": "postToolUse", "conversation_id": "gb-1", "cwd": f.u, "tool_name": "Shell", "tool_input": {"command": "ls"}, "tool_output": "{}"}));
    assert!(ctx["additional_context"].as_str().unwrap_or("").contains("tenant field"), "{ctx}");
    // events State does not use still get a valid answer
    assert_eq!(foreign(e, "antigravity", json!({"hookEventName": "PostInvocation", "conversationId": "ag-1"})), json!({}));
    assert_eq!(foreign(e, "grok", json!({"hook_event_name": "beforeShellExecution", "conversation_id": "gb-1"})), json!({"permission": "allow"}));
}

#[test]
fn goals_never_come_from_harness_messages() {
    use crate::hooks::prompt_goal;
    assert_eq!(prompt_goal("Add tenant support to login").as_deref(), Some("Add tenant support to login"));
    assert_eq!(prompt_goal("<agent-message from=\"ac44127c6aee16cab\">\n[Subagent hand-back] all done\n</agent-message>"), None);
    assert_eq!(prompt_goal("<system-reminder>\nrules\n</system-reminder>\nFix the flaky test"), Some("Fix the flaky test".into()));
    assert_eq!(prompt_goal("<task-notification>\n<task-id>x</task-id>\n</task-notification>"), None);
    assert_eq!(prompt_goal("<command-name>/clear</command-name>"), None);
    assert_eq!(prompt_goal("/review"), None);
    assert_eq!(prompt_goal("\n\n  Ship the docs page\nmore"), Some("Ship the docs page".into()));
}

#[test]
fn subagents_are_agents_of_their_own() {
    let f = fixture("sub");
    let e = &f.engine;
    hook(e, "claude", "parent-1", &f.a, json!({"hook_event_name": "UserPromptSubmit", "prompt": "Refactor auth"}));
    hook(e, "claude", "parent-1", &f.a, json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_use_id": "r1", "tool_input": {"file_path": format!("{}/server/auth.ts", f.a)}, "agent_id": "ab12", "agent_type": "Explore"}));
    let mine: Vec<String> = e.read(|s| s.agents.values().filter(|a| a.family() == "parent-1").map(|a| a.name.clone()).collect());
    assert_eq!(mine.len(), 2, "the parent and its subagent: {mine:?}");
    assert!(mine.iter().any(|n| n.ends_with("· Explore")), "{mine:?}");
    // the subagent writing the parent's file is not a merge conflict
    std::fs::write(Path::new(&f.a).join("server/auth.ts"), "export interface LoginRequest { email: string; }\n").unwrap();
    hook(e, "claude", "parent-1", &f.a, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": "w1", "tool_input": {"file_path": format!("{}/server/auth.ts", f.a)}}));
    hook(e, "claude", "parent-1", &f.a, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": "w2", "tool_input": {"file_path": format!("{}/server/auth.ts", f.a)}, "agent_id": "ab12", "agent_type": "Explore"}));
    let overlaps = e.read(|s| s.conflicts.values().filter(|c| c.kind == "overlap" && c.status == "open").count());
    assert_eq!(overlaps, 0, "a session and its own subagent never conflict");
    // nor are they two parties in the impact map
    let fam: std::collections::BTreeSet<String> = e.read(|s| s.agents.values().filter(|a| a.family() == "parent-1").map(|a| s.agent_label(&a.id)).collect());
    let snap: serde_json::Value = serde_json::from_slice(&crate::view::snapshot_body(e)).unwrap();
    let snap = if snap["result"].is_object() { snap["result"].clone() } else { snap };
    for l in snap["impact"]["links"].as_array().expect("impact links") {
        assert!(!(fam.contains(l["a"].as_str().unwrap()) && fam.contains(l["b"].as_str().unwrap())), "{l}");
    }
    hook(e, "claude", "parent-1", &f.a, json!({"hook_event_name": "SubagentStop", "agent_id": "ab12", "agent_type": "Explore"}));
    let sub = e.read(|s| s.agents.values().find(|a| a.name.ends_with("· Explore")).map(|a| a.status.clone()));
    assert_eq!(sub.as_deref(), Some("ended"));
    let parent = e.read(|s| s.agents.values().find(|a| a.family() == "parent-1" && !a.is_subagent()).map(|a| a.status.clone()));
    assert_eq!(parent.as_deref(), Some("active"), "the parent keeps working");
}

#[test]
fn agents_are_nudged_to_record_decisions_they_did_not() {
    let f = fixture("nudge");
    let e = &f.engine;
    let claude = crate::hooks::agent_id("claude", "s-claude");
    hook(e, "claude", "s-claude", &f.a, json!({"hook_event_name": "UserPromptSubmit", "prompt": "Add tenants to login"}));
    change_contract(&f);
    hook(e, "claude", "s-claude", &f.a, json!({"hook_event_name": "Stop"}));
    let nudge = e.read(|s| s.notifications.values().find(|n| n.agent == claude && n.kind == "nudge").map(|n| n.text.clone()));
    assert!(nudge.expect("nudged").contains("public API of server/auth.ts"));
    // a turn that recorded its decision is left alone
    hook(e, "claude", "s-claude", &f.a, json!({"hook_event_name": "UserPromptSubmit", "prompt": "Rename the field"}));
    let p = Path::new(&f.a).join("server/auth.ts");
    std::fs::write(&p, std::fs::read_to_string(&p).unwrap().replace("tenantId", "orgId")).unwrap();
    hook(e, "claude", "s-claude", &f.a, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": "e9", "tool_input": {"file_path": p.to_string_lossy()}}));
    crate::rpc::call(e, "decision.record", &json!({"agent": claude, "title": "Tenants are called orgs", "rationale": "matches billing"})).unwrap();
    hook(e, "claude", "s-claude", &f.a, json!({"hook_event_name": "Stop"}));
    let n = e.read(|s| s.notifications.values().filter(|n| n.agent == claude && n.kind == "nudge").count());
    assert_eq!(n, 1, "only the first turn is nudged");
}

#[test]
fn in_a_shared_workspace_agents_belong_to_people_and_only_owners_stop_them() {
    let tmp = std::env::temp_dir().join(format!("state-e2e-owners-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
    let (ws, admin) = c.accounts.lock().unwrap().create_workspace("team").unwrap();
    let person = |uid: &str, name: &str| crate::auth::Person { uid: uid.into(), email: format!("{uid}@x"), name: name.into() };
    let mut acc = c.accounts.lock().unwrap();
    for (uid, name) in [("u-artem", "Artem"), ("u-dana", "Dana")] {
        acc.upsert_user(&person(uid, name)).unwrap();
        acc.add_member(&ws, uid, "operator").unwrap();
    }
    let artem = acc.create_token_for(&ws, "artem-mac", "operator", Some("u-artem")).unwrap();
    let dana = acc.create_token_for(&ws, "dana-mac", "operator", Some("u-dana")).unwrap();
    let (artem, dana, admin) = (acc.check(&artem).unwrap(), acc.check(&dana).unwrap(), acc.check(&admin).unwrap());
    drop(acc);
    assert_eq!(artem.owner_name.as_deref(), Some("Artem"));
    let e = c.engine(&ws).unwrap();
    // one agent on each machine
    for (kind, sid, who) in [("claude", "s-a", &artem), ("codex", "s-d", &dana)] {
        crate::hooks::handle(&e, kind, json!({"hook_event_name": "SessionStart", "session_id": sid, "cwd": "/tmp"}).to_string().as_bytes());
        c.own(&e, who, &crate::hooks::agent_id(kind, sid));
    }
    let a = crate::hooks::agent_id("claude", "s-a");
    let d = crate::hooks::agent_id("codex", "s-d");
    // with two people in the workspace, labels say whose agent it is
    assert!(e.read(|s| s.agent_label(&a)).starts_with("Artem · "), "{}", e.read(|s| s.agent_label(&a)));
    // Artem may pause his own agent, not Dana's; an admin may pause anyone's
    let mut p = json!({"id": a});
    assert!(c.authorize(&e, &ws, &artem, "agent.control", &mut p).is_ok());
    let mut p = json!({"id": d});
    let err = c.authorize(&e, &ws, &artem, "agent.control", &mut p).unwrap_err();
    assert!(err.contains("someone else's agent"), "{err}");
    let mut p = json!({"id": d});
    assert!(c.authorize(&e, &ws, &artem, "agent.wake", &mut p).is_err());
    let mut p = json!({"id": d});
    assert!(c.authorize(&e, &ws, &admin, "agent.control", &mut p).is_ok());
    // notes still go to anyone
    let mut p = json!({"to": d, "text": "careful with auth.ts"});
    assert!(c.authorize(&e, &ws, &artem, "note.send", &mut p).is_ok());
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn identities_stay_put_and_identical_copies_are_not_conflicts() {
    let f = fixture("identity");
    let e = &f.engine;
    let claude = crate::hooks::agent_id("claude", "s-claude");
    // an MCP server started outside any repository (Antigravity starts it in "/") is the live session
    assert_eq!(crate::rpc::caller(e, &json!({"kind": "claude", "cwd": "/"})).unwrap(), claude);
    // reading files in another worktree (an extra folder) does not move the agent there
    hook(e, "claude", "s-claude", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_use_id": "r9", "tool_input": {"file_path": format!("{}/server/auth.ts", f.u)}}));
    let wt = e.read(|s| s.agents.get(&claude).and_then(|a| a.worktree.clone())).unwrap();
    assert!(wt.ends_with("/a"), "stayed in its own worktree: {wt}");
    // the same new text on two branches merges cleanly: no overlap conflict
    let text = "export interface LoginRequest {\n  email: string;\n  password: string;\n  remember: boolean;\n}\nrouter.post('/api/auth/login', h);\n";
    for (kind, sid, dir) in [("claude", "s-claude", &f.a), ("codex", "s-codex", &f.u)] {
        std::fs::write(Path::new(dir).join("server/auth.ts"), text).unwrap();
        hook(e, kind, sid, dir, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": format!("e-{kind}"), "tool_input": {"file_path": format!("{dir}/server/auth.ts")}}));
    }
    let overlaps = e.read(|s| s.conflicts.values().filter(|c| c.kind == "overlap" && c.status == "open").count());
    assert_eq!(overlaps, 0, "identical copies are not a merge conflict");
    // different text still is
    std::fs::write(Path::new(&f.u).join("server/auth.ts"), format!("{text}// codex was here\n")).unwrap();
    hook(e, "codex", "s-codex", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": "e-codex-2", "tool_input": {"file_path": format!("{}/server/auth.ts", f.u)}}));
    let overlaps = e.read(|s| s.conflicts.values().filter(|c| c.kind == "overlap" && c.status == "open").count());
    assert_eq!(overlaps, 1, "different copies are");
}

#[test]
fn news_waits_for_a_hook_the_agent_can_show() {
    let f = fixture("hold");
    let e = &f.engine;
    foreign(e, "antigravity", json!({"hookEventName": "SessionStart", "conversationId": "ag-2", "cwd": f.a, "workspacePaths": [f.a]}));
    foreign(e, "grok", json!({"hook_event_name": "sessionStart", "conversation_id": "gb-2", "workspace_roots": [f.u]}));
    let (ag, gb) = (crate::hooks::agent_id("antigravity", "ag-2"), crate::hooks::agent_id("grok", "gb-2"));
    for to in [&ag, &gb] {
        crate::rpc::call(e, "note.send", &json!({"from": "human", "to": to, "text": "use the class names from decision den"})).unwrap();
    }
    let pending = |a: &str| e.read(|s| s.pending_for(a).len());
    // tool hooks whose answer never reaches the model keep the note waiting
    foreign(e, "antigravity", json!({"hookEventName": "PreToolUse", "conversationId": "ag-2", "cwd": f.a, "toolCall": {"id": "t9", "name": "read_file", "args": {"Path": format!("{}/server/auth.ts", f.a)}}}));
    foreign(e, "antigravity", json!({"hookEventName": "PostToolUse", "conversationId": "ag-2", "cwd": f.a, "toolCall": {"id": "t9", "name": "read_file", "args": {"Path": format!("{}/server/auth.ts", f.a)}}}));
    foreign(e, "grok", json!({"hook_event_name": "preToolUse", "conversation_id": "gb-2", "cwd": f.u, "tool_name": "Read", "tool_input": {"file_path": format!("{}/server/auth.ts", f.u)}, "tool_use_id": "g9"}));
    foreign(e, "grok", json!({"hook_event_name": "beforeSubmitPrompt", "conversation_id": "gb-2", "workspace_roots": [f.u], "prompt": "carry on"}));
    assert_eq!((pending(&ag), pending(&gb)), (1, 1), "nothing was shown yet, so nothing is delivered");
    // the next model call (Antigravity) and the next tool result (Grok Build) carry it
    let a = foreign(e, "antigravity", json!({"hookEventName": "PreInvocation", "conversationId": "ag-2", "cwd": f.a, "invocationNum": 3}));
    assert!(a.to_string().contains("decision den"), "{a}");
    let g = foreign(e, "grok", json!({"hook_event_name": "postToolUse", "conversation_id": "gb-2", "cwd": f.u, "tool_name": "Read", "tool_input": {"file_path": format!("{}/server/auth.ts", f.u)}, "tool_use_id": "g9"}));
    assert!(g["additional_context"].as_str().unwrap_or("").contains("decision den"), "{g}");
    assert_eq!((pending(&ag), pending(&gb)), (0, 0));
}

#[test]
fn quieter_coordination_and_mcp_sessions_that_end() {
    let f = fixture("quiet");
    let e = &f.engine;
    let (claude, codex) = (crate::hooks::agent_id("claude", "s-claude"), crate::hooks::agent_id("codex", "s-codex"));
    // a goal that only points at a task file takes the file's heading
    std::fs::write(Path::new(&f.a).join("TASK.md"), "# Add tenants to the login API\nDetails...\n").unwrap();
    hook(e, "claude", "s-claude", &f.a, json!({"hook_event_name": "UserPromptSubmit", "prompt": "Do the task described in TASK.md in this folder."}));
    let goal = e.read(|s| s.agents.get(&claude).and_then(|a| a.intention.as_ref().map(|i| i.text.clone()))).unwrap();
    assert_eq!(goal, "Add tenants to the login API (from TASK.md)");
    // codex only read the file: claude is told nothing, codex hears what is coming, in plain English
    hook(e, "codex", "s-codex", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_use_id": "r1", "tool_input": {"file_path": format!("{}/server/auth.ts", f.u)}}));
    crate::rpc::call(e, "intent.set", &json!({"agent": claude, "text": "change the login request", "resources": ["server/auth.ts"]})).unwrap();
    let told = |a: &str| e.read(|s| s.notifications.values().filter(|n| n.agent == a && n.kind == "intention").map(|n| n.text.clone()).collect::<Vec<_>>());
    assert!(told(&claude).is_empty(), "a reader is no reason to coordinate: {:?}", told(&claude));
    let heard = told(&codex);
    assert!(heard.iter().any(|t| t.contains("(you read it)")), "{heard:?}");
    assert!(!heard.iter().any(|t| t.contains("you edits")), "{heard:?}");
    // an MCP-only agent ends when its MCP server closes
    let mcp = crate::rpc::caller(e, &json!({"kind": "gemini", "cwd": f.u})).unwrap();
    assert_eq!(e.read(|s| s.agents.get(&mcp).map(|a| a.status.clone())).as_deref(), Some("active"));
    crate::rpc::call(e, "mcp.closed", &json!({"kind": "gemini", "cwd": f.u})).unwrap();
    assert_eq!(e.read(|s| s.agents.get(&mcp).map(|a| a.status.clone())).as_deref(), Some("ended"));
    // but closing an MCP server never ends an agent that hooks report on
    crate::rpc::call(e, "mcp.closed", &json!({"kind": "codex", "cwd": f.u})).unwrap();
    assert_eq!(e.read(|s| s.agents.get(&codex).map(|a| a.status.clone())).as_deref(), Some("active"));
}

#[test]
fn review_fixes_hold() {
    // two machines called "laptop" never share an identity
    let tmp = std::env::temp_dir().join(format!("state-e2e-names-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
    let mut acc = c.accounts.lock().unwrap();
    let (ws, _) = acc.create_workspace("team").unwrap();
    let a = acc.create_token(&ws, "laptop", "operator").unwrap();
    let b = acc.create_token(&ws, "laptop", "operator").unwrap();
    let (na, nb) = (acc.check(&a).unwrap().name, acc.check(&b).unwrap().name);
    assert_eq!(na, "laptop");
    assert_ne!(na, nb, "the second laptop gets its own name");
    drop(acc);
    let _ = std::fs::remove_dir_all(&tmp);

    // a goal never reads files outside the agent's folder
    let f = fixture("review");
    assert_eq!(crate::hooks::goal_from_file("Do the task in /etc/hosts", &f.a), "Do the task in /etc/hosts");
    assert_eq!(crate::hooks::goal_from_file("Do the task in ../u/TASK.md", &f.a), "Do the task in ../u/TASK.md");

    // two agents editing one file in the same checkout still get an overlap
    let e = &f.engine;
    hook(e, "codex", "s-codex-2", &f.a, json!({"hook_event_name": "SessionStart"}));
    let p = Path::new(&f.a).join("server/auth.ts");
    for (kind, sid, id, field) in [("claude", "s-claude", "x1", "code"), ("codex", "s-codex-2", "x2", "otp")] {
        std::fs::write(&p, format!("export interface LoginRequest {{ email: string; password: string; {field}: string; }}\n")).unwrap();
        hook(e, kind, sid, &f.a, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": id, "tool_input": {"file_path": p.to_string_lossy()}}));
    }
    let overlaps = e.read(|s| s.conflicts.values().filter(|c| c.kind == "overlap" && c.status == "open").count());
    assert_eq!(overlaps, 1, "same checkout, same file: that is a real overlap");
    let title = e.read(|s| s.conflicts.values().find(|c| c.kind == "overlap" && c.status == "open").map(|c| c.title.clone()).unwrap_or_default());
    assert!(title.starts_with("Two sessions edit"), "one folder is not 'several branches': {title}");
    // it clears once only one of them is still editing
    e.commit("test", None, vec![crate::model::Body::AgentState { agent: crate::hooks::agent_id("codex", "s-codex-2"), status: "idle".into() }]).unwrap();
    e.tick();
    let overlaps = e.read(|s| s.conflicts.values().filter(|c| c.kind == "overlap" && c.status == "open").count());
    assert_eq!(overlaps, 0, "one editor left: nothing to coordinate");
}
