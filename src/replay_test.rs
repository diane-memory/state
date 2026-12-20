//! Guarantee 4, replay is deterministic, checked on State's own code.
//!
//! The state is a fold of the event log: `State::apply` over the events in order. Replay is
//! deterministic when `apply` is a function of the state and the event alone (no clock, no
//! environment, no randomness, no iteration in hash order), and when what the log keeps (each
//! event as JSON, snapshots of the state as JSON) brings back exactly what was applied. The first
//! test checks the source of `apply` and of the state's types for anything that would break that;
//! the second runs a mixed workload through the engine, reactor included, and rebuilds the state
//! from the log every way State does.

use crate::model::{now_ms, Body, Claim, Edge, FileVer, State};
use crate::store::{Log, StoreCfg};
use serde_json::{json, Value};

const MODEL: &str = include_str!("model.rs");

/// The source of `State::apply`.
fn apply_source() -> &'static str {
    let start = MODEL.find("    pub fn apply(&mut self, ev: &Event) {").expect("no State::apply");
    let len = MODEL[start..].find("\n    }\n").expect("no end to State::apply");
    &MODEL[start..start + len]
}

#[test]
fn apply_reads_nothing_but_the_state_and_the_event() {
    let apply = apply_source();
    assert!(apply.len() > 5_000, "State::apply not found whole");
    for word in ["now_ms(", "SystemTime", "Instant", "env::", "rand::", "thread_rng", "static ", "std::fs", "std::process", "std::net", "HashMap", "HashSet", "Mutex", "RefCell", "Cell<", "unsafe", "as_ptr"] {
        assert!(!apply.contains(word), "State::apply uses `{word}`");
    }
    // apply calls no free function, only methods of the state's own containers and constructors
    let calls: Vec<&str> = apply.match_indices("crate::").map(|(i, _)| &apply[i..(i + 40).min(apply.len())]).collect();
    assert!(calls.is_empty(), "State::apply calls out: {calls:?}");
    // the methods it calls are the standard library's, on containers, strings and options: a new
    // one is reviewed and added here
    const STD: &[&str] = &["and_then", "any", "as_ref", "chars", "clear", "clone", "collect", "contains", "count", "entry", "filter", "find", "first", "get", "get_mut", "insert", "into", "is_empty", "is_none", "is_some", "iter", "iter_mut", "len", "map", "max", "or_default", "or_insert_with", "push", "push_front", "remove", "retain", "sort", "take", "truncate", "unwrap_or_default", "values"];
    for (i, _) in apply.match_indices('.') {
        let name: String = apply[i + 1..].chars().take_while(|c| c.is_ascii_lowercase() || *c == '_').collect();
        if !name.is_empty() && apply[i + 1 + name.len()..].starts_with('(') {
            assert!(STD.contains(&name.as_str()), "State::apply calls `.{name}(`: check that it is pure, then add it");
        }
    }
    // the state and everything in it iterate in a fixed order
    assert!(!MODEL.contains("HashMap") && !MODEL.contains("HashSet"), "model.rs holds a hash-ordered container");
}

fn state_json(s: &State) -> Value {
    serde_json::to_value(s).unwrap()
}

fn fold(events: &[crate::model::Event], from: State) -> State {
    let mut s = from;
    for ev in events {
        s.apply(ev);
    }
    s
}

#[test]
fn every_way_of_rebuilding_the_state_gives_the_same_state() {
    let dir = std::env::temp_dir().join(format!("state-replay-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let engine = crate::engine::Engine::open(&dir).unwrap();
    let mut seed: u64 = 0x5851_f42d_4c95_7f2d;
    let mut rand = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut agents = Vec::new();
    for (k, kind) in ["claude", "codex", "claude", "grok", "claude"].iter().enumerate() {
        let session = if k == 4 { "s0/sub1".to_string() } else { format!("s{k}") };
        let id = crate::hooks::agent_id(kind, &session);
        let worktree = (k % 2 == 0).then(|| format!("/w/{k}"));
        engine.commit(&id, None, vec![Body::AgentSeen { agent: id.clone(), kind: kind.to_string(), name: kind.to_string(), session, cwd: "/r".into(), repo: Some("/r".into()), worktree, branch: Some(format!("b{k}")) }]).unwrap();
        agents.push(id);
    }
    let files = ["file:/r/server/auth.ts", "file:/r/web/login.tsx", "file:/r/server/migrations/0001.sql", "file:/r/web/package-lock.json", "file:/r/lib/api.ts", "db:test"];
    for (from, to) in [(1, 0), (4, 0), (1, 4)] {
        engine.commit("human", None, vec![Body::EdgeSet { edge: Edge { from: files[from].into(), rel: "depends_on".into(), to: files[to].into(), by: "human".into() }, removed: false }]).unwrap();
    }
    for step in 0..1500 {
        let a = agents[rand(agents.len() as u64) as usize].clone();
        let f = files[rand(files.len() as u64) as usize].to_string();
        let exports: Vec<String> = (0..1 + rand(3)).map(|i| format!("export function f{i}(x{})", rand(3))).collect();
        let result = match rand(14) {
            0..=3 => {
                let worktree = engine.read(|s| s.agents.get(&a).and_then(|x| x.worktree.clone()));
                let file = worktree.as_ref().map(|_| FileVer { hash: format!("h{}", rand(100)), contract: Some(exports.join(";")), exports: exports.clone() });
                engine.commit(&a, None, vec![Body::Touched { agent: a.clone(), resource: f, action: if rand(2) == 0 { "read".into() } else { "edit".into() }, worktree, file, via: String::new() }]).map(|_| ())
            }
            4 => {
                let worktree = engine.read(|s| s.agents.get(&a).and_then(|x| x.worktree.clone()));
                engine.commit(&a, None, vec![Body::ContractChanged { agent: Some(a.clone()), resource: f, worktree, removed: vec!["export function f0(x0)".into()], added: exports.clone(), contract: Some(exports.join(";")), exports }]).map(|_| ())
            }
            5 | 6 => crate::rpc::call(&engine, "claim.acquire", &json!({"agent": a, "resources": [f], "mode": if rand(3) == 0 { "shared" } else { "exclusive" }})).map(|_| ()),
            7 => crate::rpc::call(&engine, "claim.release", &json!({"agent": a})).map(|_| ()),
            8 => crate::rpc::call(&engine, "intent.set", &json!({"agent": a, "text": format!("rework the login flow, step {step}"), "resources": [f]})).map(|_| ()),
            9 => crate::rpc::call(&engine, "task.create", &json!({"agent": a, "title": format!("task {}", rand(50)), "detail": "x"})).map(|_| ()),
            10 => crate::rpc::call(&engine, "decision.record", &json!({"agent": a, "title": format!("use {} for sessions", ["cookies", "tokens", "both"][rand(3) as usize]), "why": "simpler"})).map(|_| ()),
            11 => crate::rpc::call(&engine, "memory.remember", &json!({"agent": a, "title": format!("the login API takes {} fields", rand(5)), "body": "seen in server/auth.ts"})).map(|_| ()),
            12 => {
                let to = agents[rand(agents.len() as u64) as usize].clone();
                crate::rpc::call(&engine, "note.send", &json!({"from": a, "to": to, "text": format!("ping {step}")})).map(|_| ())
            }
            _ => {
                // a lease that runs out, then the tick
                let claim = Claim { id: String::new(), agent: a.clone(), resource: f, mode: "exclusive".into(), reason: "x".into(), created: now_ms(), expires: now_ms() - 1, lease_ms: 60_000, waiters: Default::default() };
                engine.commit(&a, None, vec![Body::ClaimAcquired { claim }]).unwrap();
                engine.tick_at(now_ms());
                Ok(())
            }
        };
        let _ = result; // a refusal is part of the workload
        if step % 400 == 399 {
            engine.snapshot_now();
        }
    }
    let live = engine.read(state_json);
    let mut log = Log::open_cfg(&dir, &StoreCfg::Sqlite).unwrap();
    let events = log.events_after(0, 1_000_000).unwrap();
    let kinds: std::collections::BTreeSet<&str> = events.iter().map(|e| e.body.kind()).collect();
    assert!(events.len() > 3000 && kinds.len() >= 15, "{} events of {} kinds: {kinds:?}", events.len(), kinds.len());
    assert_eq!(events.last().unwrap().seq, engine.version(), "the log holds every event");
    // the log, read back from its JSON, folded from nothing: the state the engine holds
    assert!(state_json(&fold(&events, State::default())) == live, "folding the log differs from the live state");
    // twice: the same
    assert!(state_json(&fold(&events, State::default())) == state_json(&fold(&events, State::default())));
    // as State recovers on start: the latest snapshot, then the events after it
    let (mut recovered, replayed) = log.recover().unwrap();
    recovered.reindex();
    assert!(replayed < events.len(), "no snapshot was used");
    assert!(state_json(&recovered) == live, "snapshot and replay differ from the live state");
    // a snapshot taken at any point, written and read back, then the rest of the log
    for k in [1, 17, 500, events.len() / 2, events.len() - 3] {
        let first = fold(&events[..k], State::default());
        let restored: State = serde_json::from_slice(&serde_json::to_vec(&first).unwrap()).unwrap();
        assert!(state_json(&fold(&events[k..], restored)) == live, "a snapshot at event {k} gives another state");
    }
    // a second engine opened on the same log
    let again = crate::engine::Engine::open(&dir).unwrap();
    assert!(again.read(state_json) == live, "a reopened engine differs");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Finding F4: an event the log holds but can no longer read (a damaged row, or one written before
/// an event changed its shape) is skipped on replay. It must not go unnoticed: the engine counts
/// it, and the count reaches the dashboard's metrics (and the health check, from the same field).
#[test]
fn a_skipped_event_is_counted_and_shown() {
    let dir = std::env::temp_dir().join(format!("state-skipped-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let engine = crate::engine::Engine::open(&dir).unwrap();
        for k in 0..5 {
            crate::rpc::call(&engine, "task.create", &json!({"agent": "claude-1", "title": format!("task {k}"), "detail": "x"})).unwrap();
        }
        assert_eq!(engine.skipped, 0);
    }
    let conn = rusqlite::Connection::open(dir.join("state.db")).unwrap();
    let seq: i64 = conn.query_row("SELECT seq FROM events WHERE body LIKE '%task 2%' LIMIT 1", [], |r| r.get(0)).unwrap();
    conn.execute("UPDATE events SET body = '{\"no longer\": \"an event\"}' WHERE seq = ?1", [seq]).unwrap();
    drop(conn);
    let engine = crate::engine::Engine::open(&dir).unwrap();
    assert_eq!(engine.skipped, 1, "the unreadable event is counted");
    assert_eq!(engine.read(|s| s.tasks.len()), 4, "and its effect is missing");
    assert_eq!(crate::view::metrics(&engine)["skipped_on_start"], 1);
    let _ = std::fs::remove_dir_all(&dir);
}
