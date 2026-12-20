//! Where the reactor spends its time, by kind of event, in a release build:
//! `cargo test --release reactor_profile -- --ignored --nocapture`. Two workloads: the recorded
//! fifty-agent case, when `STATE_CASE` points at its runs (see `two_step_test.rs`), and a stress
//! workload of one workspace that only grows: 7 new sessions a round that never end, a third of
//! their claims on broad patterns such as `file:/r/*`, none of them released or run out.

use crate::model::{Body, Claim, Edge, Event, State};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Folds `events` and times the reactor on each, by kind; returns the total and the slowest kinds.
fn react_by_kind(events: &[Event], idx: &crate::index::Index) -> (Duration, Vec<(&'static str, Duration, usize)>) {
    let mut s = State::default();
    let mut per: BTreeMap<&'static str, (Duration, usize)> = BTreeMap::new();
    let mut total = Duration::ZERO;
    for ev in events {
        s.apply(ev);
        let t = Instant::now();
        let out = crate::reactor::react(&s, idx, ev);
        let d = t.elapsed();
        std::hint::black_box(out);
        total += d;
        let e = per.entry(ev.body.kind()).or_default();
        e.0 += d;
        e.1 += 1;
    }
    let mut v: Vec<_> = per.into_iter().map(|(k, (d, n))| (k, d, n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v.truncate(4);
    (total, v)
}

/// The stress workload: `rounds` rounds through the engine; returns its log.
fn stress(rounds: usize) -> (Vec<Event>, std::sync::Arc<crate::engine::Engine>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("state-reactor-profile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let engine = crate::engine::Engine::open(&dir).unwrap();
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rand = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for round in 0..rounds {
        let mut agents = Vec::new();
        for k in 0..7 {
            let session = format!("r{round}-s{k}");
            let id = crate::hooks::agent_id("claude", &session);
            engine.commit(&id, None, vec![Body::AgentSeen { agent: id.clone(), kind: "claude".into(), name: "claude".into(), session, cwd: "/r".into(), repo: Some("/r".into()), worktree: (k % 2 == 0).then(|| format!("/w/{round}-{k}")), branch: None }]).unwrap();
            agents.push(id);
        }
        let res = format!("file:/r/c{round}.ts");
        let deps: Vec<String> = (0..3).map(|j| format!("file:/r/d{round}-{j}.ts")).collect();
        for d in &deps {
            engine.commit("human", None, vec![Body::EdgeSet { edge: Edge { from: d.clone(), rel: "depends_on".into(), to: res.clone(), by: String::new() }, removed: false }]).unwrap();
        }
        let pool = [res.clone(), deps[0].clone(), deps[1].clone(), deps[2].clone(), format!("file:/r/u{round}.ts"), "file:/r/*".to_string(), format!("file:/r/d{round}-*")];
        for a in &agents {
            for _ in 0..rand(4) {
                let r = pool[rand(pool.len() as u64) as usize].clone();
                match rand(6) {
                    0 | 1 => {
                        let action = if rand(2) == 0 { "edit" } else { "read" };
                        engine.commit(a, None, vec![Body::Touched { agent: a.clone(), resource: pool[rand(5) as usize].clone(), action: action.into(), worktree: None, file: None, via: String::new() }]).unwrap();
                    }
                    2 | 3 => {
                        let claim = Claim { id: String::new(), agent: a.clone(), resource: r, mode: "exclusive".into(), reason: String::new(), created: 0, expires: i64::MAX / 2, lease_ms: 0, waiters: Default::default() };
                        engine.commit(a, None, vec![Body::ClaimAcquired { claim }]).unwrap();
                    }
                    4 => {
                        engine.commit(a, None, vec![Body::Intention { agent: a.clone(), text: "work on the login flow".into(), resources: vec![r], source: "tool".into(), plan: vec![] }]).unwrap();
                    }
                    _ => {}
                }
            }
        }
        let author = agents[rand(7) as usize].clone();
        for _ in 0..2 {
            engine.commit(&author, None, vec![Body::ContractChanged { agent: Some(author.clone()), resource: res.clone(), worktree: None, removed: vec!["export function f(a)".into()], added: vec!["export function f(a, b)".into()], contract: None, exports: vec!["export function f(a, b)".into()] }]).unwrap();
        }
    }
    let mut log = crate::store::Log::open_cfg(&dir, &crate::store::StoreCfg::Sqlite).unwrap();
    let events = log.events_after(0, 10_000_000).unwrap();
    (events, engine, dir)
}

#[test]
#[ignore = "a profile: cargo test --release reactor_profile -- --ignored --nocapture"]
fn reactor_profile() {
    if let Ok(root) = std::env::var("STATE_CASE") {
        for r in 1..=3 {
            let dir = std::path::PathBuf::from(&root).join(format!("run-{r}"));
            if !dir.exists() {
                continue;
            }
            let events = crate::two_step_test::case_events(&dir);
            let idx = crate::two_step_test::case_index(&dir, &events);
            let (total, top) = react_by_kind(&events, &idx);
            println!("case run-{r}: {} events, reactor {total:?}; slowest {top:?}", events.len());
        }
    }
    let rounds = std::env::var("ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(120);
    let t = Instant::now();
    let (events, engine, dir) = stress(rounds);
    let live = t.elapsed();
    let (claims, conflicts) = engine.read(|s| (s.claims.len(), s.conflicts.len()));
    let idx = engine.index.read().unwrap();
    let (total, top) = react_by_kind(&events, &idx);
    let kinds = events.iter().fold(BTreeMap::<&str, usize>::new(), |mut m, e| {
        *m.entry(e.body.kind()).or_default() += 1;
        m
    });
    println!("stress kinds {kinds:?}");
    println!("stress {rounds} rounds: {} events, {claims} claims, {conflicts} conflicts; live run {live:?}, reactor {total:?}; slowest {top:?}", events.len());
    drop(idx);
    drop(engine);
    let _ = std::fs::remove_dir_all(&dir);
}
