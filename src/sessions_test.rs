//! Who is here, who was here, and what a new session learns of both.

use crate::e2e_test::{fixture, hook, Fixture};
use crate::engine::Engine;
use crate::model::{Agent, Body};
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
    (crate::sessions::agent_id("claude", sid), brief)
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
    let one = crate::sessions::agent_id("claude", "one");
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

/// The old process is seen to be gone while the session already goes on in a new one: it keeps what
/// it holds.
#[test]
fn a_session_that_comes_back_meanwhile_is_not_ended() {
    let f = fixture("comes-back");
    let e = &f.engine;
    // (many sessions to look at, so that there is a meanwhile)
    let me = std::process::id().to_string();
    let others = (0..800).flat_map(|i| [i, i]);
    others.for_each(|i| crate::callers::seen(e, "claude", &format!("other{i}"), &me));
    for round in 0..12 {
        let mut p = Proc::new();
        let (one, _) = begin(e, "one", &f.a, &p.id(), "Build the invoice service");
        p.kill();
        let q = Proc::new();
        let mut back = 0;
        std::thread::scope(|s| {
            s.spawn(|| crate::callers::bury(e));
            std::thread::sleep(std::time::Duration::from_millis(round));
            crate::callers::seen(e, "claude", "one", &q.id());
            back = e.read(|s| s.version);
        });
        let ended = |b: &Body| matches!(b, Body::AgentState { agent, status } if *agent == one && status == "ended");
        assert!(!e.history_after(back, 1000).iter().any(|ev| ended(&ev.body)), "after {round} ms");
    }
}

/// Killed, but whoever started it has not asked how it ended (a script, a container's first
/// process): the number is still taken, the process is over.
#[test]
fn a_zombie_is_over() {
    let f = fixture("zombie");
    let e = &f.engine;
    let mut p = Proc::new();
    let (one, _) = begin(e, "one", &f.a, &p.id(), "Build the invoice service");
    p.0.kill().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    e.tick();
    assert_eq!(status(e, &one), "ended");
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
    pause(&crate::sessions::agent_id("claude", "lead/s1"), true);
    assert!(write(Some("s1"), "x.ts").contains("You are paused") && !write(None, "x.ts").contains("deny") && !write(Some("new"), "y.ts").contains("deny"));
}

/// A shell behind an MCP server is a shell: Codex, whose hook has no tool filter, asks before it too.
#[test]
fn an_mcp_shell_is_held_like_any_other() {
    let f = fixture("mcp-shell");
    let run = |tool: &str, cmd: &str| hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": {"command": cmd}, "tool_use_id": "u"}));
    for tool in ["Bash", "mcp__shell__exec"] {
        assert!(run(tool, "cat ~/.state/operator.token").contains("deny"), "{tool} reads the human's key");
        assert!(!run(tool, "touch x.ts").contains("deny"));
    }
    crate::rpc::call(&f.engine, "agent.control", &json!({"kind": "human", "id": crate::sessions::agent_id("codex", "s-codex"), "paused": true})).unwrap();
    for tool in ["Bash", "mcp__shell__exec"] {
        assert!(run(tool, "touch x.ts").contains("deny"), "{tool} runs in a paused session");
    }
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
            ids.push(crate::sessions::agent_id("claude", &format!("{lead}/{sub}")));
        }
    }
    let labels: Vec<String> = e.read(|s| ids.iter().map(|a| s.agent_label(a)).collect());
    assert_eq!(e.read(|s| crate::view::display_labels(s)).into_iter().filter(|(id, _)| ids.contains(id)).map(|(_, l)| l).collect::<std::collections::BTreeSet<_>>(), labels.iter().cloned().collect());
    // (started in the same millisecond, either may be the first)
    let mut last = labels[4..].to_vec();
    last.sort();
    assert_eq!(last, ["claude · a #3 ↳ general-purpose 1", "claude · a #3 ↳ general-purpose 2"], "{labels:?}");
    assert!(labels[1].starts_with("claude · a #2 ↳ general-purpose "), "{labels:?}");
}

/// "Continue" is enough when the briefing says what the last session here was on and left.
#[test]
fn the_next_session_hears_what_the_last_one_left() {
    let f = fixture("handover");
    let e = &f.engine;
    hook(e, "claude", "s-claude", &f.a, json!({"hook_event_name": "SessionEnd"}));
    let dir = std::path::Path::new(&f.a);
    std::fs::write(dir.join("JOB.md"), "# The invoice service, in 8 steps\n").unwrap();
    let p = Proc::new();
    let (one, brief) = begin(e, "one", &f.a, &p.id(), "Do the job in JOB.md with these changes:\n- the discount is capped at 12%, not 20\n- invoices start at INV-1000");
    assert!(!brief.contains("worked in this folder"), "{brief}");
    // (one that was refused is no step of its plan)
    step(e, "one", &f.a, &p.id(), json!({"hook_event_name": "PostToolUseFailure", "tool_name": "TaskCreate", "tool_input": {"subject": "Refused"}, "error": "InputValidationError"}));
    let step = |sid: &str, tool: &str, input: Value, resp: Value| step(e, sid, &f.a, &p.id(), json!({"hook_event_name": "PostToolUse", "tool_name": tool, "tool_input": input, "tool_response": resp}));
    for (id, what) in [("1", "Read the job"), ("2", "Totals"), ("3", "Discounts")] {
        step("one", "TaskCreate", json!({"subject": what, "description": "…"}), json!({"task": {"id": id, "subject": what}}));
    }
    step("one", "TaskUpdate", json!({"taskId": "1", "status": "completed"}), json!({"success": true, "taskId": "1"}));
    let t = call(&f, &p.id(), "task.create", json!({"title": "Build the invoice service", "detail": "All 8 steps of JOB.md"}))["id"].as_str().unwrap().to_string();
    call(&f, &p.id(), "task.claim", json!({"id": t}));
    call(&f, &p.id(), "task.update", json!({"id": t, "note": "totals are half done"}));
    std::fs::write(dir.join("server/tax.ts"), "export const tax = 2;\n").unwrap();
    crate::scan::TestScanner::new().scan(e, &f.a);
    // while it works it is one of the agents, not a predecessor
    let (_, brief) = begin(e, "aside", &f.a, "p9", "look around");
    assert!(brief.contains("[active]") && !brief.contains("worked in this folder"), "{brief}");
    hook(e, "claude", "aside", &f.a, json!({"hook_event_name": "SessionEnd"}));
    hook(e, "claude", "one", &f.a, json!({"hook_event_name": "UserPromptSubmit", "prompt": "yes"}));
    hook(e, "claude", "one", &f.a, json!({"hook_event_name": "SessionEnd"}));
    let (_, brief) = begin(e, "two", &f.a, "p2", "Continue");
    for part in ["it ended just now", "The invoice service, in 8 steps", "capped at 12%, not 20", "INV-1000", "1 of 3 steps done, left: 'Totals', 'Discounts'", &format!("task {t} 'Build the invoice service' is open again: 'All 8 steps of JOB.md'"), "totals are half done", "server/tax.ts"] {
        let quoted = part.replace('\'', "\\\"");
        assert!(brief.contains(&quoted), "{quoted}\n{brief}");
    }
    // the job is done and committed: nothing is left of it a day later
    e.read(|s| {
        let me = &Agent { intention: None, ..s.agents[&crate::sessions::agent_id("claude", "two")].clone() };
        let mut s = s.clone();
        s.tasks.clear();
        s.worktrees.clear();
        s.agents.get_mut(&one).unwrap().intention.as_mut().unwrap().plan.clear();
        let now = crate::model::now_ms();
        assert!(crate::handover::from_the_last(&s, me, now).is_some());
        assert_eq!(crate::handover::from_the_last(&s, me, now + 25 * 3_600_000), None);
        // (the times are the cloud's on a connected machine, and its clock may be ahead)
        assert!(crate::handover::from_the_last(&s, me, now - 3 * 60_000).unwrap().contains("it ended just now"));
    });
    // the second one was only told to go on: the third still hears what the human asked of the first
    std::fs::write(dir.join("server/tax.ts"), "export const tax = 3;\n").unwrap();
    step("two", "Write", json!({"file_path": dir.join("server/tax.ts")}), json!({"ok": true}));
    hook(e, "claude", "two", &f.a, json!({"hook_event_name": "SessionEnd"}));
    let (_, brief) = begin(e, "three", &f.a, "p3", "Continue");
    assert!(brief.contains("nothing different here since: ") && brief.contains("capped at 12%, not 20"), "{brief}");
}

/// A job of one line is known by the goal alone: the third session of a relay hears of it too.
#[test]
fn the_third_of_a_relay_hears_what_the_first_was_on() {
    let f = fixture("handover-line");
    let e = &f.engine;
    hook(e, "claude", "s-claude", &f.a, json!({"hook_event_name": "SessionEnd"}));
    let file = std::path::Path::new(&f.a).join("server/tax.ts");
    for (sid, job) in [("one", "Add tenants to login and update every caller, page by page"), ("two", "Continue the work in this repository."), ("again", "Go on, please")] {
        begin(e, sid, &f.a, sid, job);
        std::fs::write(&file, format!("export const by = '{sid}';\n")).unwrap();
        step(e, sid, &f.a, sid, json!({"hook_event_name": "PostToolUse", "tool_name": "Write", "tool_input": {"file_path": file}}));
        hook(e, "claude", sid, &f.a, json!({"hook_event_name": "SessionEnd"}));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let (_, brief) = begin(e, "three", &f.a, "three", "Continue");
    assert!(brief.contains("it was on: \\\"Go on, please\\\"") && brief.contains("was on (just now): \\\"Add tenants to login and update every caller, page by page\\\"") && !brief.contains("Continue the work"), "{brief}");
}

/// A lead that had its subagents write did the work all the same: whoever only looked around after
/// it does not hide it.
#[test]
fn a_lead_that_delegates_is_handed_over() {
    let f = fixture("handover-family");
    let e = &f.engine;
    let ends = |sid: &str| hook(e, "claude", sid, &f.a, json!({"hook_event_name": "SessionEnd"}));
    ends("s-claude");
    begin(e, "lead", &f.a, "p1", "Build the invoice service");
    let file = std::path::Path::new(&f.a).join("server/tax.ts");
    std::fs::write(&file, "export const tax = 2;\n").unwrap();
    step(e, "lead", &f.a, "p1", json!({"hook_event_name": "PostToolUse", "agent_id": "s1", "agent_type": "general-purpose", "tool_name": "Write", "tool_input": {"file_path": file}}));
    ends("lead");
    begin(e, "aside", &f.a, "p2", "What is in this folder?");
    ends("aside");
    let (_, brief) = begin(e, "next", &f.a, "p3", "Continue");
    assert!(brief.contains("it was on: \\\"Build the invoice service"), "{brief}");
}

/// A subagent hears the decisions and who else is here, not what its own lead does.
#[test]
fn a_subagent_starts_with_what_is_decided() {
    let f = fixture("subagent-start");
    let e = &f.engine;
    let (lead, _) = begin(e, "lead", &f.a, "p1", "Lead the login work");
    call(&f, "p1", "decision.record", json!({"title": "Prices are integers in cents", "rationale": "no rounding"}));
    let start = |ev: &str, id: &str| hook(e, "claude", "lead", &f.a, json!({"hook_event_name": ev, "agent_id": id, "agent_type": "Explore", "tool_name": "Read", "tool_input": {}}));
    let brief = start("SubagentStart", "s1");
    assert!(brief.contains("Prices are integers in cents") && brief.contains("codex · u") && !brief.contains("Lead the login work"), "{brief}");
    assert!(brief.len() < 1200, "{} bytes", brief.len());
    // where nothing announces it, on its first step, once
    assert!(start("PreToolUse", "s2").contains("Prices are integers"));
    assert!(!start("PostToolUse", "s2").contains("Prices are integers") && !start("PostToolUse", "s1").contains("Prices are integers"));
    assert_eq!(status(e, &lead), "active");
}

/// A backlog the human writes before the first agent starts is this repository's.
#[test]
fn the_first_agent_is_shown_the_backlog() {
    let f = fixture("backlog-first");
    let fresh = Engine::open(&f._tmp.join("data2")).unwrap();
    let new = |title: &str, cwd: Value| crate::rpc::call(&fresh, "task.create", &json!({"kind": "human", "title": title, "resources": ["server/auth.ts"], "cwd": cwd})).unwrap();
    new("From the project's folder", json!(f.a));
    new("From nowhere", Value::Null);
    let brief = hook(&fresh, "claude", "one", &f.a, json!({"hook_event_name": "SessionStart"}));
    assert!(brief.contains("From the project's folder") && brief.contains("From nowhere") && !brief.contains("Other repositories"), "{brief}");
    let files: Vec<String> = fresh.read(|s| s.tasks.values().map(|t| t.resources[0].clone()).collect());
    let repo = fresh.read(|s| s.agents.values().next().unwrap().repo.clone().unwrap());
    assert_eq!(files[0], format!("file:{repo}/server/auth.ts"));
    // an agent outside any repository gets a count of what is in them, not all of it
    let out = f._tmp.join("notes");
    std::fs::create_dir_all(&out).unwrap();
    let brief = hook(&fresh, "claude", "elsewhere", &out.to_string_lossy(), json!({"hook_event_name": "SessionStart"}));
    assert!(brief.contains("1 agent, 1 task") && !brief.contains("From the project's folder"), "{brief}");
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
    let ids: Vec<String> = ["s1", "s2"].iter().map(|x| crate::sessions::agent_id("claude", &format!("lead/{x}"))).collect();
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

/// "You will be told when it frees": the subagent that asked for the lock is told, not its lead.
#[test]
fn a_subagent_that_waits_for_a_lock_hears_that_it_is_free() {
    let f = fixture("subagent-waits");
    let e = &f.engine;
    let (lead, _) = begin(e, "lead", &f.a, "p1", "Lead the login work");
    let codex = |m: &str| crate::rpc::call(e, m, &json!({"kind": "codex", "cwd": f.u, "resources": ["package-lock.json"]})).unwrap();
    codex("claim.acquire");
    step(e, "lead", &f.a, "p1", json!({"hook_event_name": "PreToolUse", "tool_name": "mcp__state__state_claim", "tool_use_id": "u1", "agent_id": "s1", "agent_type": "Explore"}));
    assert_eq!(call(&f, "p1", "claim.acquire", json!({"resources": ["package-lock.json"], "tool_use": "u1"}))["granted"], json!(false));
    codex("claim.release");
    let told = |a: &str| e.read(|s| s.pending_for(a).iter().any(|n| n.kind == "lock_free"));
    assert_eq!((told(&crate::sessions::agent_id("claude", "lead/s1")), told(&lead)), (true, false));
}

/// An agent without hooks says what it will change by claiming a task or stating a plan: it hears
/// of a change of the API below its files like one that has edited them, whichever came first.
#[test]
fn a_claimed_task_is_a_plan() {
    for claims_first in [true, false] {
        let f = fixture(&format!("task-plan-{claims_first}"));
        let e = &f.engine;
        let form = std::path::Path::new(&f.u).join("web/src/LoginForm.tsx");
        std::fs::write(&form, "import type { LoginRequest } from '../../server/auth';\nexport const form = 1;\n").unwrap();
        hook(e, "codex", "s-codex", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Write", "tool_input": {"file_path": form}}));
        let rpc = |m: &str, mut p: Value| {
            p["kind"] = json!("gemini");
            p["cwd"] = json!(f.u);
            crate::rpc::call(e, m, &p).unwrap()
        };
        let t = rpc("task.create", json!({"title": "The login form", "resources": ["web/src/LoginForm.tsx"]}))["id"].clone();
        let change = || {
            let auth = std::path::Path::new(&f.a).join("server/auth.ts");
            let old = std::fs::read_to_string(&auth).unwrap();
            std::fs::write(&auth, old.replace("password: string;\n}", "password: string;\n  tenantId: string;\n}")).unwrap();
            hook(e, "claude", "s-claude", &f.a, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_input": {"file_path": auth}}));
        };
        if !claims_first {
            change();
        }
        rpc("task.claim", json!({"id": t}));
        if claims_first {
            change();
        }
        let news = rpc("state.sync", json!({}))["text"].as_str().unwrap().to_string();
        assert!(news.contains("tenantId") && news.contains("LoginForm.tsx"), "claims first: {claims_first}\n{news}");
    }
}

/// A lead that waits for its subagents has stopped, its plan has not.
#[test]
fn a_waiting_leads_plan_stands_while_its_subagents_work() {
    let f = fixture("waiting-lead");
    let e = &f.engine;
    let (lead, _) = begin(e, "lead", &f.a, "p1", "Lead the login work");
    call(&f, "p1", "intent.set", json!({"text": "rework the login form", "resources": ["web/src/LoginForm.tsx"]}));
    let sub = |ev: &str| step(e, "lead", &f.a, "p1", json!({"hook_event_name": ev, "agent_id": "s1", "agent_type": "Explore"}));
    let on = |e: &Arc<Engine>| {
        let now = crate::model::now_ms();
        e.read(|s| crate::reactor::agents_on(s, &format!("file:{}/web/src/LoginForm.tsx", s.agents[&lead].repo.clone().unwrap()), now - 1000, now).contains_key(&lead))
    };
    sub("SubagentStart");
    step(e, "lead", &f.a, "p1", json!({"hook_event_name": "Stop"}));
    assert!(status(e, &lead) == "idle" && on(e));
    sub("SubagentStop");
    assert!(!on(e));
}

/// "What happened today?" from an agent is about its project; the human sees them all.
#[test]
fn an_agents_digest_is_about_its_own_repository() {
    let f = fixture("digest");
    let e = &f.engine;
    let blog = f._tmp.join("blog");
    std::fs::create_dir_all(&blog).unwrap();
    assert!(Command::new("git").args(["init", "-q"]).current_dir(&blog).status().unwrap().success());
    begin(e, "one", &f.a, "p1", "the shop");
    begin(e, "blogger", &blog.to_string_lossy(), "p2", "the blog");
    let decide = |pr: &str, cwd: &str, title: &str| crate::rpc::call(e, "decision.record", &json!({"kind": "claude", "process": pr, "cwd": cwd, "title": title, "rationale": "why"})).unwrap();
    decide("p1", &f.a, "Prices are cents");
    decide("p2", &blog.to_string_lossy(), "Posts are markdown");
    let digest = |p: Value| crate::rpc::call(e, "digest", &p).unwrap()["text"].as_str().unwrap().to_string();
    let mine = digest(json!({"kind": "claude", "process": "p1", "cwd": f.a, "about": ""}));
    assert!(mine.contains("Prices are cents") && !mine.contains("Posts are markdown") && mine.contains("1 more in other repositories"), "{mine}");
    let all = digest(json!({}));
    assert!(all.contains("Prices are cents") && all.contains("Posts are markdown"), "{all}");
}

/// What was decided about a file, and what is known of it, was news before this session came: it
/// hears of it when it says that it will work there. Once, and not what it wrote itself.
#[test]
fn who_declares_work_on_a_file_hears_what_is_decided_about_it() {
    let f = fixture("about");
    let e = &f.engine;
    let claude = |m: &str, p: Value| call(&f, "p1", m, p);
    begin(e, "one", &f.a, "p1", "look at the login");
    claude("decision.record", json!({"title": "Logout returns 204", "rationale": "the app expects no body", "scope": ["server/auth.ts"]}));
    claude("decision.record", json!({"title": "Tabs, not spaces", "scope": ["web/src/main.tsx"]}));
    claude("memory.remember", json!({"title": "Login is synchronous", "body": "auth.ts waits for the mail", "anchors": ["server/auth.ts"]}));
    let codex = |m: &str, mut p: Value| {
        p["kind"] = json!("codex");
        p["cwd"] = json!(f.u);
        crate::rpc::call(e, m, &p).unwrap()
    };
    let r = codex("intent.set", json!({"text": "return the user from logout", "resources": ["server/*"]}));
    let about: Vec<&str> = r["about"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    assert!(about.len() == 2 && about[0].contains("Logout returns 204") && about[0].contains("no body") && about[1].contains("waits for the mail"), "{about:?}");
    let said = crate::replies::text("state_intend", &json!({}), &r).unwrap();
    assert!(said.contains("On record about these files:\n- decision d"), "{said}");
    let t = codex("task.create", json!({"title": "The page", "resources": ["server/auth.ts", "web/src/main.tsx"]}))["id"].clone();
    let r = codex("task.claim", json!({"id": t}));
    assert!(r["about"].as_array().unwrap().len() == 1 && r["about"][0].as_str().unwrap().contains("Tabs"), "{r}");
    let r = claude("intent.set", json!({"text": "logout", "resources": ["server/auth.ts"]}));
    assert_eq!(r["about"], json!([]));
    // a list that was cut says so, also in the text the agent reads
    (0..10).for_each(|i| drop(claude("decision.record", json!({"title": format!("Rule {i} of the logout"), "scope": ["server/auth.ts"]}))));
    let r = codex("intent.set", json!({"text": "logout", "resources": ["server/auth.ts"]}));
    let said = crate::replies::text("state_intend", &json!({}), &r).unwrap();
    assert!(said.matches("- decision d").count() == 7 && said.contains("… and 3 more"), "{said}");
}
