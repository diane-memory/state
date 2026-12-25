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
const CONTRACTS: &str = include_str!("contracts.rs");
const CHANGES: &str = include_str!("changes.rs");
const RENAMED: &str = include_str!("renamed.rs");
const RECALLS: &str = include_str!("recall/state.rs");
/// What a pure function has no use for.
const IMPURE: &[&str] = &["now_ms(", "SystemTime", "Instant", "env::", "rand::", "thread_rng", "static ", "std::fs", "std::process", "std::net", "HashMap", "HashSet", "Mutex", "RefCell", "Cell<", "unsafe", "as_ptr"];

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
    for word in IMPURE {
        assert!(!apply.contains(word), "State::apply uses `{word}`");
        // (the word itself is one it reads in the lines of an API)
        assert!(!CONTRACTS.replace("\"unsafe\"", "").contains(word), "contracts.rs uses `{word}`");
        assert!(!CHANGES.contains(word), "changes.rs uses `{word}`");
        assert!(!RENAMED.contains(word), "renamed.rs uses `{word}`");
        assert!(!RECALLS.contains(word), "recall/state.rs uses `{word}`");
    }
    // apply calls no free function of another module (its own in model.rs, such as
    // `unacked_by_key`, are under the checks below), only methods of containers and constructors,
    // and the lock table's rules in `locktable.rs`, which Rattle proves total and pure (the table's
    // own steps, `acquire`, `release`, `renew` and `wait`, are its methods), a task's `add_note` and
    // `take`, a plan's `said`, and `contracts.rs` and `changes.rs`, functions of their arguments that call nothing
    // outside themselves; and `rename_project` in `renamed.rs`, which sends the state through its
    // own JSON, as a snapshot does; and the `recall_…` methods in `recall/state.rs`, which take nothing
    // from elsewhere but the types of the model
    assert!(!CONTRACTS.contains("crate::") && !CONTRACTS.replace("use super::", "").contains("super::"), "contracts.rs calls out");
    assert!(!CHANGES.contains("crate::") && !CHANGES.replace("use super::", "").contains("super::"), "changes.rs calls out");
    assert_eq!(RECALLS.matches("crate::").count(), 1, "recall/state.rs calls out");
    let calls: Vec<&str> = apply.match_indices("crate::").map(|(i, _)| &apply[i..(i + 40).min(apply.len())]).filter(|c| !c.starts_with("crate::locktable::") && !c.starts_with("crate::contracts::") && !c.starts_with("crate::changes::")).collect();
    assert!(calls.is_empty(), "State::apply calls out: {calls:?}");
    // the methods it calls are the standard library's, on containers, strings and options: a new
    // one is reviewed and added here
    const STD: &[&str] = &["acquire", "release", "renew", "wait", "add_note", "holder", "said", "rename_project", "recall_made", "recall_over", "recall_told", "recall_heard", "forget_recalls", "and_then", "any", "as_deref", "as_ref", "chain", "chars", "clear", "clone", "collect", "contains", "contains_key", "count", "entry", "extend", "filter", "find", "first", "flatten", "follow", "get", "get_mut", "insert", "into", "into_iter", "is_empty", "is_none", "is_some", "iter", "iter_mut", "key", "last", "len", "map", "max", "or", "or_default", "or_insert_with", "push", "push_front", "remove", "retain", "sort", "starts_with", "take", "truncate", "unwrap_or_default", "values"];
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
    let dir = crate::scratch::dir("replay");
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
        let id = crate::sessions::agent_id(kind, &session);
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
                engine.commit(&a, None, vec![Body::Touched { agent: a.clone(), resource: f, action: if rand(2) == 0 { "read".into() } else { "edit".into() }, worktree, file, via: String::new(), recalled: vec![] }]).map(|_| ())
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
                let claim = Claim { id: String::new(), agent: a.clone(), resource: f, mode: "exclusive".into(), reason: "x".into(), created: now_ms(), expires: now_ms() - 1, lease_ms: 60_000, waiters: Default::default(), asker: None };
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
    // the index of unacknowledged notifications, kept step by step, is the one a rebuild gives
    engine.read(|s| {
        let mut rebuilt = s.clone();
        rebuilt.reindex();
        assert!(!s.unacked.is_empty() && s.unacked == rebuilt.unacked, "the notification index drifted");
        assert!(!s.open.is_empty() && s.open == rebuilt.open, "the open-conflict index drifted");
    });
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
        let restored = serde_json::from_slice::<State>(&serde_json::to_vec(&first).unwrap()).unwrap().loaded(now_ms()).expect("the table a snapshot holds is one the steps built");
        assert!(state_json(&fold(&events[k..], restored)) == live, "a snapshot at event {k} gives another state");
    }
    // a second engine opened on the same log
    let again = crate::engine::Engine::open(&dir).unwrap();
    assert!(again.read(state_json) == live, "a reopened engine differs");
}

/// An event the log holds but can no longer read (a damaged row, or one written before
/// an event changed its shape) is skipped on replay. It must not go unnoticed: the engine counts
/// it, and the count reaches the dashboard's metrics (and the health check, from the same field).
#[test]
fn a_skipped_event_is_counted_and_shown() {
    let dir = crate::scratch::dir("skipped");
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
}

/// What an update could not read, the next one may: the state has it then, and until then every start
/// says that something is missing, not only the first.
#[test]
fn an_event_skipped_once_is_missed_until_it_can_be_read() {
    let d = crate::scratch::dir("skipped-again");
    let e = crate::engine::Engine::open(&d).unwrap();
    e.commit("human", None, vec![Body::Snoozed { id: "x".into(), until: 0, by: "human".into() }]).unwrap();
    let task = crate::rpc::call(&e, "task.create", &json!({"title": "keep me", "by": "human"})).unwrap()["id"].as_str().unwrap().to_string();
    drop(e);
    let db = rusqlite::Connection::open(d.join("state.db")).unwrap();
    let kind = |from: &str, to: &str| assert_eq!(db.execute("UPDATE events SET body=replace(body, ?1, ?2) WHERE kind='task_created'", [from, to]).unwrap(), 1);
    // a State that does not know this shape of it starts, and stops as every daemon does
    kind("\"task_created\"", "\"task_made\"");
    let e = crate::engine::Engine::open(&d).unwrap();
    assert_eq!(e.skipped, 1);
    e.snapshot_now();
    drop(e);
    let e = crate::engine::Engine::open(&d).unwrap();
    let still = e.skipped;
    e.snapshot_now();
    drop(e);
    // and then one that does
    kind("\"task_made\"", "\"task_created\"");
    let e = crate::engine::Engine::open(&d).unwrap();
    assert_eq!((still, e.read(|s| s.tasks.contains_key(&task))), (1, true), "(events it says it lacks at the second start, the task is back once it can be read)");
}

/// The same with the log in Postgres, when STATE_TEST_PG points at one.
#[test]
fn postgres_remembers_what_it_could_not_read() {
    let Ok(url) = std::env::var("STATE_TEST_PG") else { return };
    let ws = format!("missed-{}", now_ms());
    let cfg = StoreCfg::Postgres { url: url.clone(), workspace: ws.clone() };
    let (d, mut db) = (crate::scratch::dir("missed-pg"), crate::store::pg_connect(&url).unwrap());
    let open = || crate::engine::Engine::open_cfg(&d, &cfg, true).unwrap();
    let e = open();
    let task = crate::rpc::call(&e, "task.create", &json!({"title": "keep me", "by": "human"})).unwrap()["id"].as_str().unwrap().to_string();
    e.snapshot_now();
    let mut kind = |from: &str, to: &str| assert_eq!(db.execute("UPDATE state_events SET body=replace(body, $2, $3) WHERE ws=$1 AND kind='task_created'", &[&ws, &from, &to]).unwrap(), 1);
    let wait = || std::thread::sleep(std::time::Duration::from_secs(1)); // (a snapshot follows the events)
    wait();
    kind("\"task_created\"", "\"task_made\"");
    let mut other = crate::store::pg_connect(&url).unwrap();
    other.execute("DELETE FROM state_snapshots WHERE ws=$1", &[&ws]).unwrap();
    let e = open();
    assert_eq!(e.skipped, 1);
    e.commit("human", None, vec![Body::Snoozed { id: "x".into(), until: 0, by: "human".into() }]).unwrap();
    e.snapshot_now();
    wait();
    let e = open();
    assert_eq!((e.skipped, e.replayed), (1, 0));
    kind("\"task_made\"", "\"task_created\"");
    let e = open();
    assert!(e.skipped == 0 && e.read(|s| s.tasks.contains_key(&task)));
}

/// The recorded logs in `testdata/replay`, one folder per vintage, named by the version of the
/// build that wrote it: a few hundred events of every kind that build had, and the state it folded
/// them to. See `testdata/replay/README.md` for when to record one.
fn recordings() -> Vec<(String, String, Value)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/replay");
    let mut out = Vec::new();
    for e in std::fs::read_dir(&root).unwrap().flatten() {
        if e.path().is_dir() {
            let events = std::fs::read_to_string(e.path().join("events.jsonl")).unwrap();
            let state = serde_json::from_str(&std::fs::read_to_string(e.path().join("state.json")).unwrap()).unwrap();
            out.push((e.file_name().to_string_lossy().to_string(), events, state));
        }
    }
    out.sort_by_key(|(v, _, _)| v.split('.').map(|n| n.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>());
    assert!(!out.is_empty(), "no recording in {}", root.display());
    out
}

/// The kinds of event this build has, as `Body::kind` names them.
fn kinds_of_this_build() -> std::collections::BTreeSet<&'static str> {
    let f = &MODEL[MODEL.find("pub fn kind(&self) -> &'static str {").unwrap()..];
    let f = &f[..f.find("\n    }\n").unwrap()];
    f.lines().filter_map(|l| l.split("=> \"").nth(1)).map(|k| k.trim_end_matches("\",")).collect()
}

/// A log written by an older build must fold to the same state in this one. Replay is
/// deterministic within one build (the tests above); across builds, a change to `State::apply` or
/// to an event's shape changes what an existing log folds to, and nothing else would notice.
///
/// When this fails, read the difference before touching a recording:
/// - an event no longer reads: its shape changed. Give the new field a `#[serde(default)]`, or
///   keep reading the old shape (a migration), so that users' logs still load;
/// - it reads, but the state differs: `apply` now does something else with an old event. If that
///   is not meant, fix `apply`. If it is meant (a new rule, a new field of the state), check that a
///   user's log folds to what they should see, and only then fold the recordings anew, keeping
///   their events: `STATE_RECORD=refold cargo test record_the_replay_log -- --ignored`.
#[test]
fn the_recorded_log_folds_to_the_recorded_state() {
    for (vintage, events, want) in recordings() {
        let mut state = State::default();
        let mut kinds = std::collections::BTreeSet::new();
        for (i, line) in events.lines().enumerate() {
            let ev: crate::model::Event = serde_json::from_str(line).unwrap_or_else(|e| panic!("{vintage}: recorded event {} no longer reads ({e}): its shape changed; see this test's doc", i + 1));
            kinds.insert(ev.body.kind());
            state.apply(&ev);
            // the index of open conflicts answers as a scan of every conflict would
            for c in state.conflicts.values() {
                let scan = state.conflicts.values().find(|x| x.key == c.key && x.status == "open").map(|x| &x.id);
                assert_eq!(state.open_conflict_by_key(&c.key).map(|x| &x.id), scan, "{vintage}: event {}", i + 1);
            }
        }
        assert!(kinds.len() >= 30, "{vintage}: the recording has {} kinds of event: {kinds:?}", kinds.len());
        let got = state_json(&state);
        if got != want {
            let (g, w) = (got.as_object().unwrap(), want.as_object().unwrap());
            let differ: std::collections::BTreeSet<&String> = g.keys().chain(w.keys()).filter(|k| g.get(*k) != w.get(*k)).collect();
            panic!("{vintage}: the recorded log folds to another state; these parts differ: {differ:?}. See this test's doc.");
        }
    }
}

/// The newest recording has every kind of event this build has, each in the shape this build
/// writes. Run before each release (`release.yml` does): when it fails, the release changes what
/// a log looks like, so record a new vintage before tagging (`testdata/replay/README.md`).
#[test]
#[ignore = "run before a release: cargo test newest_recording -- --ignored"]
fn the_newest_recording_has_this_builds_event_shapes() {
    let (vintage, events, _) = recordings().pop().unwrap();
    let mut kinds = std::collections::BTreeSet::new();
    for (i, line) in events.lines().enumerate() {
        let ev: crate::model::Event = serde_json::from_str(line).unwrap();
        kinds.insert(ev.body.kind());
        let written: Value = serde_json::to_value(&ev).unwrap();
        let recorded: Value = serde_json::from_str(line).unwrap();
        assert_eq!(written, recorded, "event {} of {vintage} ({}) is written in another shape now: record a new vintage", i + 1, ev.body.kind());
    }
    assert!(kinds_of_this_build().len() >= 30, "Body::kind no longer reads as expected: {:?}", kinds_of_this_build());
    let missing: Vec<_> = kinds_of_this_build().into_iter().filter(|k| !kinds.contains(k)).collect();
    assert!(missing.is_empty(), "{vintage} has no event of the kinds {missing:?}: record a new vintage that does");
}

/// Records `testdata/replay` (see its README):
/// - `STATE_RECORD=new`: a new vintage, `testdata/replay/<this version>/`, from a workload through
///   the engine (the reactor included) and an event of each kind the workload doesn't produce. It
///   never overwrites a vintage: bump the version first.
/// - `STATE_RECORD=refold`: every vintage's `state.json` folded anew from its unchanged events,
///   for a change of `apply` that is meant.
#[test]
#[ignore = "records testdata/replay; run with STATE_RECORD=new or STATE_RECORD=refold"]
fn record_the_replay_log() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/replay");
    match std::env::var("STATE_RECORD").as_deref() {
        Ok("refold") => {
            for (vintage, events, _) in recordings() {
                let events: Vec<crate::model::Event> = events.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
                std::fs::write(root.join(&vintage).join("state.json"), serde_json::to_string_pretty(&fold(&events, State::default())).unwrap() + "\n").unwrap();
                eprintln!("folded {vintage} anew");
            }
            return;
        }
        Ok("new") => {}
        _ => return,
    }
    let out = root.join(env!("CARGO_PKG_VERSION"));
    assert!(!out.exists(), "{} is recorded already: bump the version in Cargo.toml first", out.display());
    use crate::model::{Anchor, CommitRec, Worktree};
    let dir = crate::scratch::dir("record");
    let engine = crate::engine::Engine::open(&dir).unwrap();
    let mut seed: u64 = 0x0dd_b1a5_e5_ca1e;
    let mut rand = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut agents = Vec::new();
    for (k, kind) in ["claude", "codex", "claude", "claude"].iter().enumerate() {
        let session = if k == 3 { "s0/sub1".to_string() } else { format!("s{k}") };
        let id = crate::sessions::agent_id(kind, &session);
        let worktree = Some(format!("/w/{k}"));
        engine.commit(&id, None, vec![Body::AgentSeen { agent: id.clone(), kind: kind.to_string(), name: kind.to_string(), session, cwd: "/r".into(), repo: Some("/r".into()), worktree, branch: Some(format!("b{k}")) }]).unwrap();
        agents.push(id);
    }
    let files = ["file:/r/server/auth.ts", "file:/r/web/login.tsx", "file:/r/server/migrations/0001.sql", "file:/r/lib/api.ts", "db:test"];
    for (from, to) in [(1, 0), (3, 0)] {
        engine.commit("human", None, vec![Body::EdgeSet { edge: Edge { from: files[from].into(), rel: "depends_on".into(), to: files[to].into(), by: "human".into() }, removed: false }]).unwrap();
    }
    for step in 0..170 {
        let a = agents[rand(agents.len() as u64) as usize].clone();
        let f = files[rand(files.len() as u64) as usize].to_string();
        let exports: Vec<String> = (0..1 + rand(2)).map(|i| format!("export function f{i}(x{})", rand(3))).collect();
        let worktree = engine.read(|s| s.agents.get(&a).and_then(|x| x.worktree.clone()));
        let _ = match rand(10) {
            0..=2 => {
                let file = Some(FileVer { hash: format!("h{}", rand(100)), contract: Some(exports.join(";")), exports: exports.clone() });
                engine.commit(&a, None, vec![Body::Touched { agent: a.clone(), resource: f, action: if rand(2) == 0 { "read".into() } else { "edit".into() }, worktree, file, via: String::new(), recalled: vec![] }]).map(|_| ())
            }
            3 => engine.commit(&a, None, vec![Body::ContractChanged { agent: Some(a.clone()), resource: f, worktree, removed: vec!["export function f0(x0)".into()], added: exports.clone(), contract: Some(exports.join(";")), exports }]).map(|_| ()),
            4 => crate::rpc::call(&engine, "claim.acquire", &json!({"agent": a, "resources": [f], "mode": "exclusive"})).map(|_| ()),
            5 => crate::rpc::call(&engine, "intent.set", &json!({"agent": a, "text": format!("rework the login flow, step {step}"), "resources": [f]})).map(|_| ()),
            6 => crate::rpc::call(&engine, "task.create", &json!({"agent": a, "title": format!("task {step}"), "detail": "x"})).map(|_| ()),
            7 => {
                let choice = ["cookies", "tokens"][rand(2) as usize];
                crate::rpc::call(&engine, "decision.record", &json!({"agent": a, "title": format!("use {choice} for sessions"), "topic": "sessions", "choice": choice, "why": "simpler"})).map(|_| ())
            }
            8 => crate::rpc::call(&engine, "memory.remember", &json!({"agent": a, "title": format!("the login API takes {} fields", rand(5)), "body": "seen in server/auth.ts", "anchors": [files[0]]})).map(|_| ()),
            _ => crate::rpc::call(&engine, "note.send", &json!({"from": a, "to": agents[0], "text": format!("ping {step}")})).map(|_| ()),
        };
    }
    // one of each kind the workload above doesn't make
    let (a0, a1) = (agents[0].clone(), agents[1].clone());
    let (claim, task, decision, memory, conflict, notes) = engine.read(|s| {
        (
            s.claims.values().next().map(|c| (c.id.clone(), c.resource.clone())).unwrap(),
            s.tasks.keys().next().cloned().unwrap(),
            s.decisions.keys().next().cloned().unwrap(),
            s.memories.keys().next().cloned().unwrap(),
            s.conflicts.keys().next().cloned().unwrap(),
            s.notifications.values().filter(|n| n.agent == a0).map(|n| n.id.clone()).take(3).collect::<Vec<_>>(),
        )
    });
    let now = crate::model::now_ms();
    let wt = Worktree { path: "/w/0".into(), repo: "/r".into(), name: "w0".into(), branch: "b0".into(), head: "abc123".into(), subject: "start".into(), updated: now, base: "main".into(), runs: vec![crate::model::Run { command: "npm test".into(), commit: "abc123".into(), error: "no such file".into(), by: a0.clone(), ts: now, ..Default::default() }], ..Default::default() };
    // what is written only where there is something to say: a merge that was tried, a test that
    // passes again, files not listed, and a copy that was removed
    let mended = crate::model::Run { command: "npm test".into(), commit: "def456".into(), ok: true, open: true, by: a1.clone(), ts: now, mends: vec!["abc123".into()], ..Default::default() };
    let trial = Some(crate::model::Trial { files: vec!["server/auth.ts".into()], since: now });
    let wt1 = Worktree { path: "/w/1".into(), name: "w1".into(), branch: "b1".into(), head: "def456".into(), trial, store: "/r/.git".into(), more: 3, runs: vec![mended], ..wt.clone() };
    let print = crate::recall::Print { scheme: 1, tokens: 80, exact: "0a".into(), shape: "0b".into(), sketch: vec![1, 2, 3] };
    let called_back = crate::recall::Recall { id: "r1".into(), resource: files[0].into(), name: "Store.get".into(), line: 12, why: "it retries what must not be".into(), by: "human".into(), created: now, print, ..Default::default() };
    let used = crate::recall::Part { recall: "r1".into(), worktree: "/w/1".into(), file: files[1].into(), name: "submit".into(), how: "uses".into(), of: "Copy.get".into(), shape: "0c".into() };
    let bodies = vec![
        Body::ClaimRenewed { id: claim.0.clone(), agent: a0.clone(), expires: now + 900_000 },
        Body::ClaimBlocked { agent: a1.clone(), claim: claim.0.clone(), resource: claim.1.clone() },
        Body::TaskChanged { id: task.clone(), status: Some("claimed".into()), assignee: Some(a1.clone()), note: None, edit: None, by: a1.clone() },
        Body::TaskChanged { id: task.clone(), status: None, assignee: None, note: Some("the form is left".into()), edit: Some(crate::model::TaskEdit { title: Some("login with tenants".into()), detail: Some("both pages".into()), deps: Some(vec![]), resources: Some(vec![files[1].into()]) }), by: a1.clone() },
        Body::DecisionStatus { id: decision, status: "superseded".into(), by: Some("human".into()) },
        Body::MemoryConfirmed { id: memory.clone(), agent: a1.clone(), anchors: vec![Anchor { resource: files[0].into(), contract: None, hash: None }] },
        Body::MemoryStatus { id: memory, status: "stale".into(), reason: "the API changed".into(), anchors: None },
        Body::WorktreeState { wt: wt.clone() },
        Body::WorktreeState { wt: Worktree { was: wt.repo.clone(), repo: "/r2".into(), ..wt } },
        Body::WorktreeState { wt: wt1.clone() },
        Body::WorktreeState { wt: Worktree { gone: true, ..wt1 } },
        Body::Commit { commit: CommitRec { sha: "abc123".into(), repo: "/r".into(), worktree: "/w/0".into(), branch: "b0".into(), subject: "fix the login".into(), author: "dev".into(), ts: now, files: vec![files[0].into()], agent: Some(a0.clone()) } },
        Body::AgentOwner { agent: a0.clone(), owner: "u-1".into(), owner_name: "Dana".into() },
        Body::ConflictJoined { id: conflict.clone(), agent: agents[2].clone() },
        Body::ConflictChecked { id: conflict.clone(), agent: a1.clone(), verdict: "missing".into(), evidence: "still calls f0".into() },
        Body::ConflictResolved { id: conflict.clone(), by: "human".into(), note: "done".into() },
        Body::Snoozed { id: conflict, until: now + 3_600_000, by: "human".into() },
        Body::AgentControl { agent: a1.clone(), paused: true, by: "human".into(), reason: "wait for the migration".into() },
        Body::Wake { agent: a1.clone(), by: "human".into(), text: "go on".into(), phase: "requested".into(), detail: String::new() },
        Body::WakeRequested(crate::wakes::Request { agent: a1.clone(), by: crate::wakes::Operator::check("human").unwrap(), text: "go on".into() }),
        Body::Acked { agent: a0.clone(), ids: notes },
        Body::Note { from: "human".into(), to: Some(a0.clone()), text: "thanks".into(), report: false },
        Body::Asked { agent: a0.clone(), text: "Add tenants to login.\nThe tenant comes first; keep logout as it is.".into() },
        Body::Recalled { recall: called_back.clone() },
        Body::Touched { agent: a1.clone(), resource: files[1].into(), action: "write".into(), worktree: Some("/w/1".into()), file: None, via: "hook".into(), recalled: vec![used] },
        Body::RecallClosed { id: "r1".into(), by: "human".into(), note: "repaired".into() },
        Body::Forgotten { before: now - 7 * 86_400_000 },
        Body::AgentState { agent: agents[3].clone(), status: "ended".into() },
        Body::ClaimReleased { id: claim.0, by: a0.clone(), reason: "done".into(), resource: claim.1 },
    ];
    // what an agent writes only now and then: a lock that a subagent asked for, a report to the human
    let lock = Claim { id: String::new(), agent: a1.clone(), resource: "db:staging".into(), mode: "exclusive".into(), reason: "x".into(), created: now, expires: now + 900_000, lease_ms: 900_000, waiters: Default::default(), asker: Some(format!("{a1}-sub")) };
    for (i, b) in [Body::ClaimAcquired { claim: lock }, Body::Note { from: a1.clone(), to: Some("human".into()), text: "the login is done".into(), report: true }].into_iter().enumerate() {
        engine.commit(&a1, Some(format!("own-{i}")), vec![b]).unwrap();
    }
    for (i, b) in bodies.into_iter().enumerate() {
        engine.commit("human", Some(format!("step-{i}")), vec![b]).unwrap();
    }
    let mut log = Log::open_cfg(&dir, &StoreCfg::Sqlite).unwrap();
    let events = log.events_after(0, 1_000_000).unwrap();
    let kinds: std::collections::BTreeSet<&str> = events.iter().map(|e| e.body.kind()).collect();
    let missing: Vec<_> = kinds_of_this_build().into_iter().filter(|k| !kinds.contains(k)).collect();
    assert!(missing.is_empty(), "the workload makes no event of the kinds {missing:?}: add them above");
    let lines: Vec<String> = events.iter().map(|e| serde_json::to_string(e).unwrap()).collect();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("events.jsonl"), lines.join("\n") + "\n").unwrap();
    std::fs::write(out.join("state.json"), serde_json::to_string_pretty(&fold(&events, State::default())).unwrap() + "\n").unwrap();
    eprintln!("recorded {} events of {} kinds in {}", events.len(), kinds.len(), out.display());
}
