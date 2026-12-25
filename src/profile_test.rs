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
fn stress(rounds: usize) -> (Vec<Event>, std::sync::Arc<crate::engine::Engine>) {
    let dir = crate::scratch::dir("reactor-profile");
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
            let id = crate::sessions::agent_id("claude", &session);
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
                        engine.commit(a, None, vec![Body::Touched { agent: a.clone(), resource: pool[rand(5) as usize].clone(), action: action.into(), worktree: None, file: None, via: String::new(), recalled: vec![] }]).unwrap();
                    }
                    2 | 3 => {
                        let claim = Claim { id: String::new(), agent: a.clone(), resource: r, mode: "exclusive".into(), reason: String::new(), created: 0, expires: i64::MAX / 2, lease_ms: 0, waiters: Default::default(), asker: None };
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
    (events, engine)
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
    let (events, engine) = stress(rounds);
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
}

/// What the news of code that builds on a file (`builton.rs`) costs a step, on a real import graph:
/// `STATE_REPO=<a checkout> cargo test --release built_on_profile -- --ignored --nocapture`.
/// Fifty branches of agents that are gone, with 300 commits, and one agent that reads and edits files
/// of the repository. The checkout is only read.
#[test]
#[ignore = "a profile: STATE_REPO=<a checkout> cargo test --release built_on_profile -- --ignored --nocapture"]
fn built_on_profile() {
    use crate::index::{file_res, Index};
    use crate::model::{now_ms, CommitRec, FileVer, Worktree};
    use std::sync::Arc;
    let root = std::path::PathBuf::from(std::env::var("STATE_REPO").expect("STATE_REPO"));
    let list = std::process::Command::new("git").arg("-C").arg(&root).args(["ls-files"]).output().unwrap().stdout;
    let files: Vec<String> = String::from_utf8_lossy(&list).lines().filter(|f| crate::analyze::is_code(f)).map(String::from).collect();
    let mut idx = Index::default();
    let mut infos = Vec::new();
    for f in &files {
        if let Some(i) = crate::analyze::analyze_path(&root, f) {
            infos.push((f.clone(), Arc::new(i)));
        }
    }
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rand = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    const BRANCHES: usize = 50;
    let wt = |i: usize| format!("/w/{i}");
    let me = crate::sessions::agent_id("claude", "me");
    let who = |i: usize| if i == 0 { me.clone() } else { crate::sessions::agent_id("claude", &format!("s{i}")) };
    let mut s = State::default();
    let mut seq = 0;
    // (the best of a few: the reactor is a pure function, and the machine has other work)
    fn best(mut f: impl FnMut()) -> Duration {
        let once = |_| {
            let t = Instant::now();
            f();
            t.elapsed()
        };
        (0..5).map(once).min().unwrap()
    }
    let mut step = |s: &mut State, idx: &Index, body: Body, measure: bool| {
        seq += 1;
        let ev = Event { seq, ts: now_ms(), v: 1, actor: String::new(), idem: None, cause: None, body };
        s.apply(&ev);
        if measure { best(|| drop(std::hint::black_box(crate::reactor::react(s, idx, &ev)))) } else { Duration::ZERO }
    };
    for i in 0..=BRANCHES {
        for (f, info) in &infos {
            idx.put(file_res("shop", f), &wt(i), info.clone());
        }
        step(&mut s, &idx, Body::AgentSeen { agent: who(i), kind: "claude".into(), name: "claude".into(), session: if i == 0 { "me".into() } else { format!("s{i}") }, cwd: wt(i), repo: Some("shop".into()), worktree: Some(wt(i)), branch: Some(format!("b{i}")) }, false);
        step(&mut s, &idx, Body::WorktreeState { wt: Worktree { path: wt(i), repo: "shop".into(), name: format!("{i}"), branch: format!("b{i}"), base: "main".into(), ahead: 6, updated: now_ms(), ..Default::default() } }, false);
    }
    for c in 0..300 {
        let i = 1 + c % BRANCHES;
        let mut changed = Vec::new();
        for k in 0..6 {
            let (f, info) = &infos[rand(infos.len())];
            // (two of them new files that import what an old one does)
            let rel = if k < 2 { format!("{}/new_{c}_{k}.{}", f.rsplit_once('/').map_or("", |x| x.0), f.rsplit('.').next().unwrap()) } else { f.clone() };
            idx.put(file_res("shop", &rel), &wt(i), Arc::new(crate::analyze::FileInfo { hash: format!("{c}-{k}"), ..(**info).clone() }));
            changed.push(rel);
        }
        step(&mut s, &idx, Body::Commit { commit: CommitRec { sha: format!("{c:040}"), repo: "shop".into(), worktree: wt(i), branch: format!("b{i}"), subject: "work".into(), author: "t".into(), ts: now_ms(), files: changed, agent: Some(who(i)) } }, false);
    }
    for i in 1..=BRANCHES {
        step(&mut s, &idx, Body::AgentState { agent: who(i), status: "ended".into() }, false);
    }
    step(&mut s, &idx, Body::Intention { agent: me.clone(), text: "make the loading of the list of users faster and return the error to the caller".into(), resources: vec![], source: "prompt".into(), plan: vec![] }, false);
    let show = |what: &str, mut v: Vec<Duration>| {
        v.sort();
        println!("{what:<28} p50 {:>9.1?}  p90 {:>9.1?}  p99 {:>9.1?}  max {:>9.1?}", v[v.len() / 2], v[v.len() * 9 / 10], v[v.len() * 99 / 100], v[v.len() - 1]);
    };
    println!("{} files, {} branches, {} commits", infos.len(), BRANCHES, s.commits.len());
    let samples = std::env::var("SAMPLES").ok().and_then(|v| v.parse().ok()).unwrap_or(400);
    for (action, pick) in [("read", "any"), ("edit", "any"), ("edit", "imported")] {
        let pool: Vec<&String> = infos.iter().map(|(f, _)| f).filter(|f| pick == "any" || !idx.dependents(&file_res("shop", f)).is_empty()).collect();
        let (mut whole, mut news, mut links, mut told) = (Vec::new(), Vec::new(), Vec::new(), 0);
        for n in 0..samples {
            let res = file_res("shop", pool[rand(pool.len())]);
            let file = (action == "edit").then(|| FileVer { hash: format!("e{n}"), contract: None, exports: vec![] });
            whole.push(step(&mut s, &idx, Body::Touched { agent: me.clone(), resource: res.clone(), action: action.into(), worktree: Some(wt(0)), file, via: String::new(), recalled: vec![] }, true));
            let mut out = Vec::new();
            news.push(best(|| {
                out.clear();
                match action {
                    "read" => crate::builton::read(&s, &idx, now_ms(), &me, &res, &mut out),
                    _ => crate::builton::edited(&s, &idx, now_ms(), &me, &res, &mut out),
                }
            }));
            links.push(best(|| drop(std::hint::black_box(idx.dependents(&res)))));
            told += out.len();
            // (each file is the first it works on)
            s.touches.remove(&res);
        }
        show(&format!("{action} {pick}: whole reaction"), whole);
        show("  of it this news", news);
        show("  who depends on the file", links);
        println!("  told {told}");
    }
}
