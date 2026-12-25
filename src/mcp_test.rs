//! What a model sees of State's MCP tools, end to end: a call as an agent makes it, the text it
//! gets back.

use crate::e2e_test::{fixture, Fixture};
use crate::mcp::{handle_message, Ctx};
use serde_json::{json, Value};

/// A tool call by an agent (`kind` in `cwd`) or by a human's assistant (kind "human"): the text,
/// and whether it is an error.
fn call(f: &Fixture, kind: &str, cwd: &str, name: &str, args: Value) -> (String, bool) {
    let ctx = Ctx { kind: kind.into(), cwd: cwd.into(), process: Some(format!("test-{kind}")), agent: None, operator: kind == "human", channel: false };
    // with all that the real server adds to a call (mcp.rs `serve`)
    let rpc = |m: &str, mut p: Value, _ms: u64| {
        p["ancestors"] = json!(["test-1", "test-2"]);
        crate::rpc::call(&f.engine, m, &p)
    };
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args, "_meta": {"claudecode/toolUseId": "toolu_test"}}});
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
    claude(&f, "state_decide", json!({"title": "Use cents", "rationale": "floats lose money"}));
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

const MONEY: &str = "`export function money(n: number): string` is now `export function money(n: number, cur: string): string`";

/// Thirty agents hit by one change.
fn busy(name: &str) -> Fixture {
    let f = fixture(name);
    hit(&f, 0..30, MONEY);
    f
}

fn hit(f: &Fixture, who: std::ops::Range<usize>, change: &str) {
    use crate::model::{now_ms, Body, Conflict};
    let (me, other) = f.engine.read(|s| (s.agents.values().find(|a| a.kind == "claude").unwrap().id.clone(), s.agents.values().find(|a| a.kind == "codex").unwrap().id.clone()));
    let hit = |i: usize| Body::ConflictOpened {
        conflict: Conflict {
            id: String::new(), key: format!("dep:shared:{i}"), kind: "dependency".into(), severity: "high".into(),
            title: format!("claude · a's change to src/shared.ts may break codex · u{i}'s src/m{i}.ts"),
            detail: format!("src/m{i}.ts imports, served by src/shared.ts (on branch a). Change: {change}"),
            agents: vec![me.clone(), other.clone()], resources: vec!["file:shop/src/shared.ts".into()], refs: vec![],
            status: "open".into(), created: now_ms(), resolved_by: None, resolution: None, resolved_at: None, check: None,
        },
    };
    f.engine.commit(&me, None, who.map(hit).collect()).unwrap();
}

/// Problems with one author and one file can come from different changes: each is told.
#[test]
fn problems_of_one_cause_name_every_change() {
    let f = busy("mcp-two-changes");
    hit(&f, 30..32, "`export function tax` is gone");
    for t in [call(&f, "human", &f.a, "state_attention", json!({})).0, claude(&f, "state_report", json!({}))] {
        assert!(t.contains("may break 32 files") && t.matches("is now").count() == 1 && t.matches("tax` is gone").count() == 1, "{t}");
    }
    // one id that is wrong hides neither what was closed nor the others
    let ids: Vec<String> = f.engine.read(|s| s.conflicts.keys().take(2).cloned().collect());
    let (t, error) = call(&f, "human", &f.a, "state_resolve", json!({"ids": [ids[0], "x999", ids[1]]}));
    assert!(error && t.contains("no conflict x999. Closed 2 problems."), "{t}");
    assert_eq!(f.engine.read(|s| s.conflicts.values().filter(|c| c.status == "open").count()), 30);
}

#[test]
fn a_change_that_hits_thirty_agents_is_told_once() {
    let f = busy("mcp-busy");
    let human = |name: &str, args: Value| call(&f, "human", &f.a, name, args).0;
    for (what, text, max) in [
        ("report", claude(&f, "state_report", json!({})), 2_500),
        ("overview", claude(&f, "state_overview", json!({})), 1_500),
        ("attention", human("state_attention", json!({})), 1_800),
        ("agent", human("state_agent", json!({"id": "claude"})), 2_500),
    ] {
        assert!(text.len() < max && text.contains("may break 30 files") && text.contains("and 24 more"), "{what}, {} bytes: {text}", text.len());
        assert!(text.matches("is now").count() <= 1, "{what} spells the change out again: {text}");
    }
    // everything needed to act on it is there, in calls a model can make
    let text = human("state_attention", json!({}));
    let ids: Vec<String> = f.engine.read(|s| s.conflicts.keys().cloned().collect());
    assert!(ids.iter().all(|id| text.contains(id.as_str())) && text.contains("state_resolve id="), "{text}");
    assert!(!text.contains("conflict.resolve") && !text.contains("note.send"), "{text}");
    let text = human("state_resolve", json!({"ids": ids, "note": "callers updated"}));
    assert_eq!(text, "Closed 30 problems.");
    assert!(human("state_attention", json!({})).starts_with("Nothing needs attention"));
}

#[test]
fn replies_are_sentences_with_the_next_step() {
    let f = fixture("mcp-replies");
    let no_json = |t: String| {
        assert!(!t.contains("{\"") && !t.contains("file:") && !t.contains("[]"), "{t}");
        t
    };
    let mine = |name: &str, args: Value| no_json(claude(&f, name, args));
    let theirs = |name: &str, args: Value| no_json(codex(&f, name, args));
    assert!(mine("state_claim", json!({"resources": ["package-lock.json"], "reason": "add zod"})).starts_with("Yours: package-lock.json (c"));
    let t = theirs("state_claim", json!({"resources": ["package-lock.json"]}));
    assert!(t.starts_with("Not granted: package-lock.json is held by claude") && t.contains("\"add zod\"") && t.contains("wait_s"), "{t}");
    let t = mine("state_claim", json!({"resources": ["server/auth.ts"]}));
    assert!(t.starts_with("Noted that you work on server/auth.ts") && t.contains("no lock"), "{t}");
    assert!(mine("state_release", json!({"ids": ["c999"]})).starts_with("Nothing released: c999 is not claimed by you."));
    assert!(mine("state_release", json!({})).starts_with("Released 2 claims."));
    assert!(mine("state_release", json!({})).starts_with("You hold no claims."));

    let t = mine("state_task", json!({"action": "create", "title": "Add retries"}));
    let id = t.trim_start_matches("Created ").split('.').next().unwrap().to_string();
    let t = mine("state_task", json!({"action": "claim", "id": id}));
    assert!(t.starts_with(&format!("{id} is yours: \"Add retries\"")) && t.contains("status=done"), "{t}");
    assert!(theirs("state_task", json!({"action": "claim", "id": id})).starts_with(&format!("Not claimed: {id} is claimed by claude")));
    assert!(mine("state_task", json!({"action": "release", "id": id, "reason": "out of time"})).starts_with(&format!("{id} is open again.")));
    assert!(mine("state_task", json!({"action": "get", "id": id})).contains("out of time"));
    assert!(mine("state_task", json!({"action": "list", "status": "open"})).starts_with(&format!("1 task open:\n- {id} \"Add retries\"")));
    assert!(mine("state_task", json!({"action": "list", "status": "done"})).starts_with("No task is done."));
    // what is said with a claim is kept, and a list names people, not ids
    mine("state_task", json!({"action": "claim", "id": id, "note": "I start with the client"}));
    assert!(theirs("state_task", json!({"action": "get", "id": id})).contains("I start with the client"));
    assert!(theirs("state_task", json!({"action": "list", "status": "claimed"})).contains("→ claude · a"));
    assert!(call(&f, "claude", &f.a, "state_task", json!({"action": "claim", "id": "tzz"})).1, "no such task is an error");

    assert!(mine("state_decide", json!({"title": "Use cents", "rationale": "floats lose money"})).starts_with("Recorded as d"));
    assert!(mine("state_remember", json!({"title": "Tokens live an hour", "body": "The refresh job runs every 50 minutes.", "anchors": ["server/auth.ts"]})).starts_with("Saved as m"));
    let t = mine("state_recall", json!({"query": "tokens hour"}));
    assert!(t.contains("\"Tokens live an hour\"") && t.contains("server/auth.ts") && t.contains("50 minutes") && !t.contains("score"), "{t}");
    // what was chosen, not only what was decided about
    mine("state_decide", json!({"title": "Session storage", "topic": "auth.session", "choice": "redis", "rationale": "it survives restarts"}));
    let t = theirs("state_recall", json!({"query": "session storage"}));
    assert!(t.contains("chosen \"redis\"") && t.contains("topic \"auth.session\""), "{t}");
    assert!(mine("state_recall", json!({"query": "zebra"})).starts_with("No notes or decisions match \"zebra\""));
    assert!(mine("state_deps", json!({"resource": "server/auth.ts"})).contains("server/auth.ts"));
    let t = call(&f, "human", &f.a, "state_file", json!({"resource": "server/auth.ts"})).0;
    assert!(no_json(t).starts_with("server/auth.ts"));

    // names that fit no one say who there is
    let (t, error) = call(&f, "claude", &f.a, "state_tell", json!({"to": "r7", "text": "x"}));
    assert!(error && t.contains("Working now:") && t.contains("codex"), "{t}");
    // the supervisor reads a message whole, and its claims run their time
    let since = f.engine.version();
    mine("state_tell", json!({"to": "codex", "text": format!("{}the end", "word ".repeat(100))}));
    assert!(call(&f, "human", &f.a, "state_watch", json!({"since": since, "timeout_s": 1})).0.contains("the end"));
    let t = call(&f, "human", &f.a, "state_claim", json!({"resources": ["db:prod"]})).0;
    assert!(t.contains("for 4 hours") && !t.contains("stop working"), "{t}");
    // scripts still get the daemon's JSON
    let v: Value = serde_json::from_str(&claude(&f, "state_claim", json!({"resources": ["db:x"], "format": "json"}))).unwrap();
    assert_eq!(v["granted"], true);
}

#[test]
fn news_comes_once_with_a_reply() {
    let f = fixture("mcp-once");
    codex(&f, "state_tell", json!({"to": "claude", "text": "the form is yours"}));
    let t = claude(&f, "state_intend", json!({"text": "Rework the form", "resources": ["web/src/main.tsx"]}));
    assert_eq!(t.matches("the form is yours").count(), 1, "{t}");
}

#[test]
fn a_message_says_who_got_it() {
    let f = fixture("mcp-sent");
    for sid in ["s-2", "s-3"] {
        crate::e2e_test::hook(&f.engine, "codex", sid, &f.u, json!({"hook_event_name": "SessionStart"}));
    }
    let (t, error) = call(&f, "claude", &f.a, "state_tell", json!({"to": "codex", "text": "x"}));
    assert!(error && t.contains("all_matching=true"), "{t}");
    let t = claude(&f, "state_tell", json!({"to": "codex", "text": "x", "all_matching": true}));
    assert!(t.starts_with("Sent to 3 agents: codex"), "{t}");
    assert!(claude(&f, "state_tell", json!({"text": "x"})).starts_with("Sent to every session at work."));
}

/// Between two turns nobody reads: the sender hears that, and does not wait for what will not come.
#[test]
fn a_message_to_an_idle_agent_says_that_it_waits() {
    let f = fixture("mcp-idle");
    let step = |event: &str| crate::e2e_test::hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": event, "prompt": "go on"}));
    step("UserPromptSubmit");
    let tell = || claude(&f, "state_tell", json!({"to": "codex", "text": "x"}));
    assert!(!tell().contains("idle"));
    step("Stop");
    let t = tell();
    assert!(t.starts_with("Sent to codex · u. It is idle: its turn is over"), "{t}");
    step("UserPromptSubmit");
    assert!(!tell().contains("idle"));
    // in a call that takes 20 minutes its turn is not over, and State does not see it either
    f.engine.commit("system", None, vec![crate::model::Body::AgentState { agent: crate::sessions::agent_id("codex", "s-codex"), status: "idle".into() }]).unwrap();
    assert!(tell().contains("or State has seen no step of it for 15 min"));
}

/// A name that fits an agent fits its subagents too: the agent is meant. A subagent is written to by
/// its id, or by a name that fits no session.
#[test]
fn a_message_to_an_agent_is_not_for_its_subagents() {
    let f = fixture("mcp-family");
    let start = |sub: &str| crate::e2e_test::hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "SubagentStart", "agent_id": sub, "agent_type": "Explore"}));
    start("one");
    start("two");
    let id = |session: &str| crate::sessions::agent_id("codex", session);
    let got = |word: &str| -> Vec<String> { f.engine.read(|s| s.notifications.values().filter(|n| n.kind == "directive" && n.text.contains(word)).map(|n| n.agent.clone()).collect()) };
    for (to, all, word) in [("u", false, "by-branch"), ("codex", false, "by-name"), ("codex", true, "to-all")] {
        let (t, error) = call(&f, "claude", &f.a, "state_tell", json!({"to": to, "text": word, "all_matching": all}));
        assert!(!error && t.starts_with("Sent to codex · u."), "{t}");
        assert_eq!(got(word), [id("s-codex")], "{word}");
    }
    let (t, error) = call(&f, "claude", &f.a, "state_tell", json!({"to": "explore", "text": "x"}));
    assert!(error && t.contains(&id("s-codex/one")) && t.contains(&id("s-codex/two")) && !t.contains(&id("s-codex")), "{t}");
    claude(&f, "state_tell", json!({"to": "explore 2", "text": "to-the-second"}));
    claude(&f, "state_tell", json!({"to": id("s-codex/one"), "text": "to-the-first"}));
    assert_eq!((got("to-the-first"), got("to-the-second")), (vec![id("s-codex/one")], vec![id("s-codex/two")]));
    // a session that writes to its own does not mean itself
    let (t, error) = call(&f, "codex", &f.u, "state_tell", json!({"to": "codex", "text": "x"}));
    assert!(error && t.contains("matches several agents"), "{t}");
    // two sessions stay two
    crate::e2e_test::hook(&f.engine, "codex", "s-2", &f.u, json!({"hook_event_name": "SessionStart"}));
    let (t, error) = call(&f, "claude", &f.a, "state_tell", json!({"to": "u", "text": "x"}));
    assert!(error && t.contains(&id("s-2")) && !t.contains("Explore"), "{t}");
    // to everyone: an agent's to the sessions, the human's to whoever is at work
    claude(&f, "state_tell", json!({"text": "for-everyone"}));
    let mut sessions = vec![id("s-codex"), id("s-2")];
    sessions.sort();
    let sorted = |mut v: Vec<String>| { v.sort(); v };
    assert_eq!(sorted(got("for-everyone")), sessions);
    call(&f, "human", &f.a, "state_tell", json!({"text": "stop-now"}));
    assert_eq!(got("stop-now").len(), 5);
}

/// A subagent in a worktree of its own is meant by its branch, though a session's has that name in it.
#[test]
fn a_message_to_the_branch_of_a_subagent_goes_to_no_session_with_a_longer_name() {
    let f = fixture("mcp-sub-branch");
    let own = std::path::Path::new(&f.a).parent().unwrap().join("own");
    let own = own.to_string_lossy();
    crate::e2e_test::sh(std::path::Path::new(&f.a), &["worktree", "add", "-q", &own, "-b", "fix/api"]);
    crate::e2e_test::sh(std::path::Path::new(&f.u), &["checkout", "-q", "-b", "fix/api-v2"]);
    crate::e2e_test::hook(&f.engine, "claude", "s-claude/one", &own, json!({"hook_event_name": "SessionStart"}));
    f.engine.git_cache.lock().unwrap().clear();
    crate::e2e_test::hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "SessionStart"}));
    let (t, error) = call(&f, "human", &f.a, "state_tell", json!({"to": "fix/api", "text": "x"}));
    let to: Vec<String> = f.engine.read(|s| s.notifications.values().filter(|n| n.kind == "directive").map(|n| n.agent.clone()).collect());
    assert!(!error && to == [crate::sessions::agent_id("claude", "s-claude/one")], "{t}");
}

/// A subagent that works on after its session ended hears for itself what an agent tells everyone.
#[test]
fn a_message_to_everyone_reaches_a_subagent_whose_session_ended() {
    let f = fixture("mcp-orphan");
    let step = |call: &str| crate::e2e_test::hook(&f.engine, "claude", "s-claude", &f.a, json!({"hook_event_name": "PostToolUse", "agent_id": "one", "agent_type": "Explore", "tool_name": "Bash", "tool_use_id": call, "tool_input": {"command": "true"}}));
    step("t1");
    crate::e2e_test::hook(&f.engine, "claude", "s-claude", &f.a, json!({"hook_event_name": "SessionEnd"}));
    step("t2");
    codex(&f, "state_tell", json!({"text": "main is red"}));
    let to: Vec<String> = f.engine.read(|s| s.notifications.values().filter(|n| n.kind == "directive").map(|n| n.agent.clone()).collect());
    assert_eq!(to, [crate::sessions::agent_id("claude", "s-claude/one")]);
}

/// What is sent to a session that ended waits for that session, not for one of its subagents, which
/// ended with it.
#[test]
fn a_message_to_an_agent_that_left_waits_for_it() {
    let f = fixture("mcp-family-left");
    for sub in ["one", "two", "three", "four"] {
        crate::e2e_test::hook(&f.engine, "claude", "s-claude", &f.a, json!({"hook_event_name": "SubagentStart", "agent_id": sub, "agent_type": "Explore"}));
    }
    let lead = crate::sessions::agent_id("claude", "s-claude");
    f.engine.commit(&lead, None, vec![crate::model::Body::AgentState { agent: lead.clone(), status: "ended".into() }]).unwrap();
    let t = codex(&f, "state_tell", json!({"to": "claude", "text": "the form is yours"}));
    assert!(t.starts_with("Sent to claude · a, whose session ended"), "{t}");
}

/// A claim on a code file stops nobody (spec LOCK-2), so the news of it must not read as an order.
#[test]
fn a_claim_on_code_is_told_as_news_not_as_a_lock() {
    let f = fixture("mcp-advisory");
    let edit = |kind: &str, sid: &str, wt: &str, path: &str| {
        std::fs::create_dir_all(std::path::Path::new(wt).join(path).parent().unwrap()).unwrap();
        std::fs::write(std::path::Path::new(wt).join(path), "export const App = 2;\n").unwrap();
        crate::e2e_test::hook(&f.engine, kind, sid, wt, json!({"hook_event_name": "PostToolUse", "tool_name": "Write", "tool_use_id": path, "tool_input": {"file_path": format!("{wt}/{path}")}}));
    };
    edit("codex", "s-codex", &f.u, "web/src/main.tsx");
    codex(&f, "state_sync", json!({}));
    claude(&f, "state_claim", json!({"resources": ["web/src/main.tsx"], "reason": "new header"}));
    let t = codex(&f, "state_sync", json!({}));
    assert!(t.contains("[fyi]") && t.contains("works on web/src/main.tsx (\"new header\")") && !t.contains("locked") && !t.contains("coordinate"), "{t}");
    // two agents that say they work on one code file are no problem to settle
    codex(&f, "state_claim", json!({"resources": ["web/src/main.tsx"]}));
    assert!(f.engine.read(|s| s.conflicts.values().all(|c| c.kind != "claim_overlap")));
    let t = claude(&f, "state_sync", json!({}));
    assert!(t.contains("works on web/src/main.tsx too"), "{t}");
    // said again while it works, it is no news
    codex(&f, "state_claim", json!({"resources": ["web/src/main.tsx"]}));
    assert!(!claude(&f, "state_sync", json!({})).contains("works on"));
    // a plan for the file does not call the claim a lock either, to neither of them
    let from = f.engine.version();
    let t = claude(&f, "state_intend", json!({"text": "Rework the header", "resources": ["web/src/main.tsx"]}));
    assert!(t.contains("codex · u claimed it") && !t.contains("locked"), "{t}");
    assert!(!codex(&f, "state_sync", json!({})).contains("locked"));
    // looking back, it finds what it was told about its own step, which no other line says
    let t = claude(&f, "state_sync", json!({"since": from}));
    assert!(t.contains("Others on web/src/main.tsx"), "{t}");
    // what git cannot merge is still a lock
    edit("codex", "s-codex", &f.u, "package-lock.json");
    claude(&f, "state_claim", json!({"resources": ["package-lock.json"]}));
    let t = codex(&f, "state_sync", json!({}));
    assert!(t.contains("[check]") && t.contains("locked package-lock.json"), "{t}");
}

#[test]
fn a_text_that_many_tasks_share_is_shown_once() {
    let f = fixture("mcp-shared-detail");
    for i in 0..3 {
        let t = codex(&f, "state_task", json!({"action": "create", "title": format!("Part {i}"), "detail": "All tests pass and no TODO is left.", "assignee": "me"}));
        assert!(t.starts_with("Created t"), "{t}");
    }
    let t = claude(&f, "state_task", json!({"action": "list"}));
    assert!(t.contains("Part 2") && t.matches("no TODO is left").count() == 1, "{t}");
}

/// Every call brought all that waited, ten long lines at a time, until nobody read them. Now the
/// answer brings what a step on the files it names would, and state_sync the rest.
#[test]
fn an_answer_brings_the_news_of_a_step() {
    use crate::model::{now_ms, Body, Notification};
    let f = fixture("mcp-step");
    let told = |agent: &str, kind: &str, severity: &str, path: &str| {
        let res = crate::params::resolve_res(&f.engine, agent, path);
        let n = Notification { id: String::new(), agent: agent.into(), kind: kind.into(), severity: severity.into(), text: format!("{kind} on {path}."), refs: vec![res], created: now_ms(), acked: false, key: format!("{kind}:{path}"), from: None, parts: vec![] };
        f.engine.commit("test", None, vec![Body::Notified { n }]).unwrap();
    };
    codex(&f, "state_sync", json!({}));
    let me = f.engine.read(|s| s.agents.values().find(|a| a.kind == "codex").unwrap().id.clone());
    told(&me, "decision", "info", "server/auth.ts");
    told(&me, "check", "warn", "web/src/main.tsx");
    told(&me, "lock_lost", "high", "package-lock.json");
    let t = codex(&f, "state_recall", json!({"query": "login"}));
    assert!(t.contains("lock_lost on") && !t.contains("check on") && !t.contains("decision on"), "{t}");
    let t = codex(&f, "state_intend", json!({"text": "restyle", "resources": ["web/src/main.tsx"]}));
    assert!(t.contains("check on") && !t.contains("decision on"), "{t}");
    assert!(codex(&f, "state_sync", json!({})).contains("decision on"));
    // an agent without hooks has no step or prompt to hear the rest at
    let gemini = |tool: &str| call(&f, "gemini", &f.u, tool, json!({"query": "login"})).0;
    gemini("state_sync");
    let me = f.engine.read(|s| s.agents.values().find(|a| a.kind == "gemini").unwrap().id.clone());
    told(&me, "decision", "info", "server/auth.ts");
    assert!(gemini("state_recall").contains("decision on"));
}

/// Agents read a file before they say that they will change it: that they read it takes nothing
/// from the plan. Who only read it is not told, and not named.
#[test]
fn two_plans_for_a_file_that_both_have_read_are_told() {
    let f = fixture("read-then-plan");
    let read = |kind: &str, sid: &str, cwd: &str| crate::e2e_test::hook(&f.engine, kind, sid, cwd, json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_use_id": format!("r-{sid}"), "tool_input": {"file_path": format!("{cwd}/server/auth.ts")}}));
    read("claude", "s-claude", &f.a);
    read("codex", "s-codex", &f.u);
    let first = claude(&f, "state_intend", json!({"text": "tenant ids in the login", "resources": ["server/auth.ts"]}));
    assert!(!first.contains("Others on") && !codex(&f, "state_sync", json!({})).contains("auth.ts"), "codex has only read it: {first}");
    let second = codex(&f, "state_intend", json!({"text": "log failed logins", "resources": ["server/auth.ts"]}));
    assert!(second.contains("Others on server/auth.ts: claude") && second.contains("plan to change it"), "{second}");
    let heard = claude(&f, "state_sync", json!({}));
    assert!(heard.contains("is about to work on server/auth.ts (you plan to change it): \"log failed logins\""), "{heard}");
}
