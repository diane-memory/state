//! Tasks: a claimed task is held by one agent at a time, and a task is done at most once.
//! `verified/guarantees/tasks` proves `tasks::allows` against the rule; these tests check the copy,
//! check the statement on what State records for random task calls, and race agents for a task.

use crate::access_test::body;
use crate::engine::Engine;
use crate::model::*;
use serde_json::{json, Value};
use std::sync::Arc;

const RATTLE: &str = include_str!("../verified/guarantees/tasks/src/lib.rt");
const RUST: &str = include_str!("tasks.rs");

#[test]
fn rattle_copy_is_verbatim() {
    for name in ["same", "allows"] {
        assert_eq!(body(RUST, name, false), body(RATTLE, name, true), "`{name}` differs");
    }
    let fields = |t: &str| t[t.find("pub struct Asked<'a> {").unwrap()..].split("\n}\n").next().unwrap().to_string();
    assert_eq!(fields(RUST), fields(RATTLE));
}

fn engine(name: &str) -> (Arc<Engine>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("state-tasks-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let e = Engine::open(&dir).unwrap();
    // a session and its subagent (one family), and two other sessions
    for (id, kind, session) in [("claude-a", "claude", "sa"), ("claude-a2", "claude", "sa/sub1"), ("codex-b", "codex", "sb"), ("claude-c", "claude", "sc")] {
        e.commit(id, None, vec![Body::AgentSeen { agent: id.into(), kind: kind.into(), name: id.into(), session: session.into(), cwd: "/r".into(), repo: None, worktree: None, branch: None }]).unwrap();
    }
    assert!(e.read(|s| s.same_family("claude-a", "claude-a2") && !s.same_family("claude-a", "claude-c")));
    (e, dir)
}

/// What a task change recorded by State may be, from the statement rather than the code: a done
/// task doesn't change again; a task an agent holds changes hands or ends only by that agent (or
/// its family), the task's creator (or its family), the human or the supervisor; a claimed task
/// has someone holding it.
fn check(s: &State, before: &Task, after: &Task, by: &str, call: &Value) {
    let holder = before.assignee.clone().filter(|a| !a.is_empty());
    let changed = before.status != after.status || before.assignee.clone().filter(|a| !a.is_empty()) != after.assignee.clone().filter(|a| !a.is_empty());
    assert!(!(before.status == "done" && changed), "a done task changed: {call} {before:?} -> {after:?}");
    let held = holder.is_some() && (before.status == "claimed" || before.status == "blocked");
    let theirs = held && !s.same_family(holder.as_deref().unwrap(), by) && !s.same_family(&before.created_by, by) && !crate::reactor::is_operator(by);
    assert!(!(theirs && changed), "{by} changed a task {holder:?} holds: {call} {before:?} -> {after:?}");
}

/// Whether the statement lets `by` make the change `q` asks of the task as it is in `s`.
fn allowed(s: &State, t: &Task, by: &str, q: &Value) -> bool {
    let to = q["status"].as_str();
    let holder = t.assignee.clone().filter(|a| !a.is_empty());
    // an empty assignee is no assignee, as for every parameter
    let named = match q["assignee"].as_str().filter(|a| !a.is_empty()) {
        Some("me") | None if to == Some("open") => Some(String::new()),
        None if to == Some("claimed") && (holder.is_none() || t.status == "open") => Some(by.to_string()),
        None => None,
        Some("me") => Some(by.to_string()),
        Some(a) => Some(a.to_string()),
    };
    let operator = crate::reactor::is_operator(by);
    let changes = to.is_some() || named.is_some();
    let held = holder.is_some() && (t.status == "claimed" || t.status == "blocked");
    let theirs = held && !s.same_family(holder.as_deref().unwrap(), by) && !s.same_family(&t.created_by, by) && !operator;
    let held_after = named.map(|a| !a.is_empty()).unwrap_or(held || holder.is_some());
    let ready = t.deps.iter().all(|d| s.tasks.get(d).map(|x| x.status == "done").unwrap_or(true));
    if t.status == "done" || theirs {
        return !changes;
    }
    to != Some("claimed") || (held_after && (ready || operator))
}

/// 6,000 random task calls by five callers on a small backlog with dependencies: each recorded
/// change keeps the rule, every change the rule allows is recorded, every claimed task has a holder, and no task is done twice in the log.
#[test]
fn random_task_calls_keep_one_holder_and_one_done() {
    let (e, dir) = engine("rand");
    let mut seed: u64 = 0x7a5c_0de;
    let mut r = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let callers = ["claude-a", "claude-a2", "codex-b", "claude-c", "human", "supervisor"];
    let statuses = ["open", "claimed", "done", "cancelled", "blocked"];
    let assignees = [None, Some("me"), Some(""), Some("claude-a"), Some("codex-b"), Some("claude-c"), Some("human")];
    let mut ids: Vec<String> = vec![];
    let (mut accepted, mut refused) = (0, 0);
    for step in 0..6_000 {
        let by = callers[r(callers.len())];
        if ids.len() < 4 || r(12) == 0 {
            let mut deps: Vec<&String> = if ids.is_empty() || r(2) == 0 { vec![] } else { vec![&ids[r(ids.len())]] };
            deps.retain(|d| e.read(|s| s.tasks[*d].status != "cancelled"));
            let mut q = json!({"agent": by, "title": format!("t{step}"), "deps": deps});
            if let Some(a) = assignees[r(assignees.len())] {
                q["assignee"] = json!(a);
            }
            let id = crate::rpc::call(&e, "task.create", &q).unwrap()["id"].as_str().unwrap().to_string();
            let t = e.read(|s| s.tasks[&id].clone());
            assert!(t.status != "claimed" || t.assignee.as_deref().map(|a| !a.is_empty()).unwrap_or(false), "created claimed by nobody: {q} {t:?}");
            ids.push(id);
            continue;
        }
        let id = ids[r(ids.len())].clone();
        let (method, q) = if r(3) == 0 {
            ("task.claim", json!({"agent": by, "id": id}))
        } else {
            let mut q = json!({"agent": by, "id": id});
            if r(4) != 0 {
                q["status"] = json!(statuses[r(statuses.len())]);
            }
            if let Some(a) = assignees[r(assignees.len())] {
                q["assignee"] = json!(a);
            }
            if r(3) == 0 {
                q["note"] = json!("n");
            }
            ("task.update", q)
        };
        let before = e.read(|s| s.tasks[&id].clone());
        let want = method == "task.update" && e.read(|s| allowed(s, &before, by, &q));
        let ok = crate::rpc::call(&e, method, &q).map(|v| v.get("claimed").map(|c| c == true).unwrap_or(true)).unwrap_or(false);
        if method == "task.update" {
            assert_eq!(ok, want, "{q} on {before:?}");
        }
        let after = e.read(|s| s.tasks[&id].clone());
        e.read(|s| check(s, &before, &after, by, &q));
        if ok { accepted += 1 } else { refused += 1 }
        // sometimes a session ends, and State puts its task back
        if r(50) == 0 {
            let who = ["claude-a", "codex-b", "claude-c"][r(3)];
            let _ = e.commit(who, None, vec![Body::AgentState { agent: who.into(), status: "ended".into() }]);
            let _ = e.commit(who, None, vec![Body::AgentState { agent: who.into(), status: "active".into() }]);
        }
        e.read(|s| {
            for t in s.tasks.values() {
                assert!(t.status != "claimed" || t.assignee.as_deref().map(|a| !a.is_empty()).unwrap_or(false), "claimed by nobody: {t:?}");
            }
        });
    }
    let log = e.read(|s| s.tasks.keys().cloned().collect::<Vec<_>>());
    let events = crate::rpc::call(&e, "events", &json!({"since": 0, "limit": 100_000})).unwrap();
    for id in log {
        let dones = events.as_array().unwrap().iter().filter(|ev| ev["body"]["type"] == "task_changed" && ev["body"]["id"] == json!(id) && ev["body"]["status"] == "done").count();
        assert!(dones <= 1, "{id} done {dones} times");
    }
    assert!(accepted > 1_000 && refused > 1_000, "{accepted} accepted, {refused} refused");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Eight agents finish the same task at once, 200 times over: one of them gets it recorded.
#[test]
fn racing_agents_finish_a_task_once() {
    let (e, dir) = engine("race");
    for _ in 0..200 {
        let t = crate::rpc::call(&e, "task.create", &json!({"kind": "human", "title": "x"})).unwrap()["id"].as_str().unwrap().to_string();
        let ok: usize = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..8)
                .map(|i| {
                    let (e, t) = (e.clone(), t.clone());
                    sc.spawn(move || crate::rpc::call(&e, "task.update", &json!({"agent": format!("claude-{i}"), "id": t, "status": "done"})).is_ok() as usize)
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).sum()
        });
        assert_eq!(ok, 1, "{t} was finished {ok} times");
    }
    let _ = std::fs::remove_dir_all(&dir);
}


/// A task `codex-b` created and `claude-c` holds: another agent may add a note but can't close it
/// or take it; `codex-b` may hand it on, and the holder's family (`claude-a2` is `claude-a`'s
/// subagent) may close it once it holds it.
#[test]
fn a_held_task_is_changed_by_its_holder_its_creator_or_an_operator() {
    let (e, dir) = engine("creator");
    let call = |by: &str, q: Value| {
        let mut q = q;
        q["agent"] = json!(by);
        crate::rpc::call(&e, "task.update", &q)
    };
    let t = crate::rpc::call(&e, "task.create", &json!({"agent": "codex-b", "title": "x", "assignee": "claude-c", "status": "claimed"})).unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(e.read(|s| s.tasks[&t].assignee.clone()), Some("claude-c".into()));
    // a stranger: a note only
    assert!(call("claude-a", json!({"id": t, "note": "I can help"})).is_ok());
    let err = call("claude-a", json!({"id": t, "status": "done"})).unwrap_err();
    assert!(err.contains("codex-b") && err.contains("note"), "{err}");
    assert!(call("claude-a", json!({"id": t, "assignee": "me"})).is_err());
    assert_eq!(e.read(|s| (s.tasks[&t].status.clone(), s.tasks[&t].assignee.clone(), s.tasks[&t].note.clone())), ("claimed".into(), Some("claude-c".into()), Some("I can help".into())));
    // the creator hands it on
    assert!(call("codex-b", json!({"id": t, "assignee": "claude-a"})).is_ok());
    assert!(call("claude-c", json!({"id": t, "status": "done"})).is_err(), "the old holder no longer holds it");
    // the new holder's subagent ends it
    assert!(call("claude-a2", json!({"id": t, "status": "done"})).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `task.update` always names a holder for a claim (an empty assignee is no assignee, and a claim
/// naming nobody goes to the caller), so the random test can't reach `allows` with a claim nobody
/// holds after. The rule refuses it all the same, for the human too.
#[test]
fn a_claim_that_leaves_nobody_holding_the_task_is_refused() {
    for (operator, ready) in [(false, true), (true, true), (true, false)] {
        let a = crate::tasks::Asked { status: "open", held: false, mine: false, created: true, operator, ready, to: Some("claimed"), names_holder: true, held_after: false };
        assert!(!crate::tasks::allows(&a));
        assert!(crate::tasks::allows(&crate::tasks::Asked { held_after: true, ..a }));
    }
}
