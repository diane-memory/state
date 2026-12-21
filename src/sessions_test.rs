//! Who is here, who was here, and what a new session learns of both.

use crate::e2e_test::{fixture, hook, Fixture};
use crate::engine::Engine;
use serde_json::{json, Value};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

/// A process of its own for a session, to be killed.
struct Proc(Child);

impl Proc {
    fn new() -> Proc {
        Proc(Command::new("sleep").arg("300").stdout(Stdio::null()).spawn().unwrap())
    }
    fn id(&self) -> String {
        self.0.id().to_string()
    }
    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        self.kill()
    }
}

/// A hook of a session, sent from its process.
fn step(e: &Arc<Engine>, sid: &str, cwd: &str, process: &str, body: Value) -> String {
    crate::callers::seen(e, "claude", sid, process);
    hook(e, "claude", sid, cwd, body)
}

fn begin(e: &Arc<Engine>, sid: &str, cwd: &str, process: &str, prompt: &str) -> (String, String) {
    let brief = step(e, sid, cwd, process, json!({"hook_event_name": "SessionStart"}));
    step(e, sid, cwd, process, json!({"hook_event_name": "UserPromptSubmit", "prompt": prompt}));
    (crate::hooks::agent_id("claude", sid), brief)
}

fn status(e: &Arc<Engine>, id: &str) -> String {
    e.read(|s| s.agents[id].status.clone())
}

fn call(f: &Fixture, process: &str, m: &str, mut p: Value) -> Value {
    p["kind"] = json!("claude");
    p["cwd"] = json!(f.a);
    p["process"] = json!(process);
    crate::rpc::call(&f.engine, m, &p).unwrap()
}

/// A killed agent says nothing to State. Its successor in the folder must not find it "active",
/// holding the task it came to finish.
#[test]
fn a_killed_session_is_over_at_once_and_frees_its_task() {
    let f = fixture("killed");
    let e = &f.engine;
    hook(e, "claude", "s-claude", &f.a, json!({"hook_event_name": "SessionEnd"}));
    let mut p = Proc::new();
    let (one, _) = begin(e, "one", &f.a, &p.id(), "Build the invoice service");
    let t = call(&f, &p.id(), "task.create", json!({"title": "Invoices"}))["id"].as_str().unwrap().to_string();
    call(&f, &p.id(), "task.claim", json!({"id": t}));
    call(&f, &p.id(), "claim.acquire", json!({"resources": ["package-lock.json"]}));
    e.tick();
    assert_eq!(status(e, &one), "active", "while its process runs it is here");
    p.kill();
    let next = Proc::new();
    let (_, brief) = begin(e, "two", &f.a, &next.id(), "Continue");
    assert_eq!(status(e, &one), "ended");
    assert!(!brief.contains("Build the invoice service\" [active]") && !brief.contains("[active] on a"), "{brief}");
    assert_eq!(e.read(|s| (s.tasks[&t].status.clone(), s.claims.values().count())), ("open".to_string(), 0));
    // it is resumed: here again, in another process
    let back = Proc::new();
    begin(e, "one", &f.a, &back.id(), "go on with it");
    e.tick();
    assert_eq!(status(e, &one), "active");
}

/// A hook's process proves nothing about its session when it is only there for that hook (an
/// unknown shell, a script), when it has a name instead of a number, or when it is in a container.
#[test]
fn a_process_that_is_not_the_agents_ends_nobody() {
    let f = fixture("wrappers");
    let e = &f.engine;
    let one = crate::hooks::agent_id("claude", "one");
    for ev in ["SessionStart", "Stop"] {
        let mut wrapper = Proc::new();
        step(e, "one", &f.a, &wrapper.id(), json!({"hook_event_name": ev}));
        wrapper.kill();
    }
    for process in ["999999991", "my-wrapper"] {
        begin(e, "one", &f.a, process, "work on the login form");
        e.tick();
        assert_eq!(status(e, &one), "active", "{process}");
    }
}

/// The daemon restarts on every upgrade; the first call after it is often a state_* call.
#[test]
fn a_restarted_daemon_knows_whose_call_it_is_and_who_died_meanwhile() {
    let f = fixture("restart");
    let (p, q, mut r) = (Proc::new(), Proc::new(), Proc::new());
    let (one, _) = begin(&f.engine, "one", &f.a, &p.id(), "the login form");
    let (two, _) = begin(&f.engine, "two", &f.a, &q.id(), "the logout form");
    let (three, _) = begin(&f.engine, "three", &f.a, &r.id(), "the reset form");
    let gemini = |e: &Arc<Engine>, pr: &str| crate::rpc::caller(e, &json!({"kind": "gemini", "cwd": f.a, "process": pr})).unwrap();
    let before = (gemini(&f.engine, "g1"), gemini(&f.engine, "g2"));
    r.kill();
    let again = Engine::open(&f._tmp.join("data")).unwrap();
    let who = |pr: &Proc| crate::rpc::caller(&again, &json!({"kind": "claude", "cwd": f.a, "process": pr.id()})).unwrap();
    assert_eq!((who(&p), who(&q)), (one.clone(), two));
    assert_eq!((gemini(&again, "g1"), gemini(&again, "g2")), before);
    again.tick();
    assert_eq!((status(&again, &three), status(&again, &one)), ("ended".to_string(), "active".to_string()));
}

/// `doppler run -- state mcp`: the launcher stays between the agent and its MCP server.
#[test]
fn a_call_from_behind_a_launcher_is_its_sessions() {
    let f = fixture("launcher");
    let e = &f.engine;
    let (one, _) = begin(e, "one", &f.a, "p1", "one");
    let (two, _) = begin(e, "two", &f.a, "p2", "two");
    let who = |above: Value| crate::rpc::caller(e, &json!({"kind": "claude", "cwd": f.a, "process": "launcher", "ancestors": above})).unwrap();
    assert_eq!((who(json!(["p1", "9"])), who(json!(["p2", "9"])), who(json!(["p1"]))), (one.clone(), two, one));
}

/// A pause of a session holds its subagents too: a lead that delegates edits nothing itself.
#[test]
fn a_paused_leads_subagents_write_nothing() {
    let f = fixture("pause-family");
    let e = &f.engine;
    let (lead, _) = begin(e, "lead", &f.a, "p1", "Lead the login work");
    let write = |sub: Option<&str>, path: &str| {
        let mut b = json!({"hook_event_name": "PreToolUse", "tool_name": "Write", "tool_input": {"file_path": format!("{}/{path}", f.a)}});
        if let Some(s) = sub {
            b["agent_id"] = json!(s);
        }
        step(e, "lead", &f.a, "p1", b)
    };
    write(Some("s1"), "x.ts");
    let pause = |id: &str, on: bool| crate::rpc::call(e, "agent.control", &json!({"kind": "human", "id": id, "paused": on, "reason": "wait"})).unwrap();
    pause(&lead, true);
    let out = write(Some("s1"), "x.ts");
    assert!(out.contains("deny") && out.contains("The session you work for is paused by your human"), "{out}");
    assert!(write(Some("new"), "y.ts").contains("deny") && write(None, "x.ts").contains("You are paused"));
    pause(&lead, false);
    assert!(!write(Some("s1"), "x.ts").contains("deny"));
    // one subagent on its own can still be paused
    pause(&crate::hooks::agent_id("claude", "lead/s1"), true);
    assert!(write(Some("s1"), "x.ts").contains("You are paused") && !write(None, "x.ts").contains("deny") && !write(Some("new"), "y.ts").contains("deny"));
}

/// Two teams in one folder: a subagent's name says whose it is.
#[test]
fn a_subagent_goes_by_its_sessions_name() {
    let f = fixture("team-names");
    let e = &f.engine;
    hook(e, "claude", "s-claude", &f.a, json!({"hook_event_name": "SessionEnd"}));
    let mut ids = vec![];
    for lead in ["one", "two"] {
        ids.push(begin(e, lead, &f.a, lead, "Lead a part").0);
        for sub in ["s1", "s2"] {
            step(e, lead, &f.a, lead, json!({"hook_event_name": "SubagentStart", "agent_id": sub, "agent_type": "general-purpose"}));
            ids.push(crate::hooks::agent_id("claude", &format!("{lead}/{sub}")));
        }
    }
    let labels: Vec<String> = e.read(|s| ids.iter().map(|a| s.agent_label(a)).collect());
    assert_eq!(e.read(|s| crate::view::display_labels(s)).into_iter().filter(|(id, _)| ids.contains(id)).map(|(_, l)| l).collect::<std::collections::BTreeSet<_>>(), labels.iter().cloned().collect());
    assert_eq!(labels[4..], ["claude · a #3 ↳ general-purpose 1", "claude · a #3 ↳ general-purpose 2"].map(String::from), "{labels:?}");
    assert!(labels[1].starts_with("claude · a #2 ↳ general-purpose "), "{labels:?}");
}

/// Subagents share their lead's process and MCP server. The hook before a state_* call says which
/// of them makes it: its plan, its task and its messages are its own, a lock is the session's.
#[test]
fn a_subagents_calls_are_its_own() {
    let f = fixture("subagent-calls");
    let e = &f.engine;
    let (lead, _) = begin(e, "lead", &f.a, "p1", "Lead the login work");
    let sub = |id: &str, body: Value| {
        let mut b = json!({"agent_id": id, "agent_type": "general-purpose"});
        b.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
        step(e, "lead", &f.a, "p1", b)
    };
    let ids: Vec<String> = ["s1", "s2"].iter().map(|x| crate::hooks::agent_id("claude", &format!("lead/{x}"))).collect();
    let tool = |id: &str, use_id: &str, m: &str, mut p: Value| {
        sub(id, json!({"hook_event_name": "PreToolUse", "tool_name": "mcp__state__x", "tool_use_id": use_id}));
        p["tool_use"] = json!(use_id);
        call(&f, "p1", m, p)
    };
    tool("s1", "u1", "intent.set", json!({"text": "write the tax part", "resources": ["src/tax.js"]}));
    tool("s2", "u2", "intent.set", json!({"text": "write the invoice part", "resources": ["src/invoice.js"]}));
    let plans: Vec<String> = e.read(|s| ids.iter().chain([&lead]).map(|a| s.agents[a].intention.as_ref().map(|i| i.text.clone()).unwrap_or_default()).collect());
    assert_eq!(plans, ["write the tax part", "write the invoice part", "Lead the login work"]);
    // a message to the lead waits for the lead, whichever subagent asks for news
    crate::rpc::call(e, "note.send", &json!({"kind": "codex", "cwd": f.u, "to": lead, "text": "the API is ready"})).unwrap();
    let news = tool("s1", "u3", "state.sync", json!({}));
    assert!(!news["text"].as_str().unwrap().contains("the API is ready"), "{news}");
    assert!(call(&f, "p1", "state.sync", json!({}))["text"].as_str().unwrap().contains("the API is ready"));
    // a lock outlives the subagent that took it, and so does a task: the session has them
    tool("s1", "u4", "claim.acquire", json!({"resources": ["package-lock.json"]}));
    let t = call(&f, "p1", "task.create", json!({"title": "Tax"}))["id"].as_str().unwrap().to_string();
    tool("s1", "u5", "task.claim", json!({"id": t}));
    assert_eq!(e.read(|s| s.tasks[&t].assignee.clone()), Some(ids[0].clone()));
    sub("s1", json!({"hook_event_name": "SubagentStop"}));
    assert_eq!((status(e, &ids[0]), status(e, &ids[1])), ("ended".to_string(), "active".to_string()));
    e.read(|s| {
        assert_eq!((s.tasks[&t].assignee.clone(), s.tasks[&t].status.as_str()), (Some(lead.clone()), "claimed"));
        assert_eq!(s.claims.values().map(|c| c.agent.clone()).collect::<Vec<_>>(), [lead.clone()]);
        assert!(s.pending_for(&lead).iter().any(|n| n.text.contains("it is yours now")));
    });
    // the lead goes, and nobody of its team is left behind as "active"
    step(e, "lead", &f.a, "p1", json!({"hook_event_name": "SessionEnd"}));
    assert_eq!(status(e, &ids[1]), "ended");
    assert_eq!(e.read(|s| (s.tasks[&t].status.clone(), s.claims.values().count())), ("open".to_string(), 0));
}
