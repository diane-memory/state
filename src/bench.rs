//! `state bench`: the fast path measured in this process: hooks, atomic claims, task claiming,
//! memory recall, and recovery (snapshot + replay); and `state bench scale`: the same hooks and the
//! dashboard with many agents in one big repository. Both use a throwaway data folder and a
//! throwaway git repository, so that they measure the real code paths.

use crate::engine::{percentile, Engine};
use crate::hooks;
use crate::model::Body;
use crate::rig::{self, Rng};
use crate::rpc::call;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// How long `f` takes, in microseconds, each of `n` times (without letting go of what it made).
fn timed<T>(n: usize, mut f: impl FnMut(usize) -> T) -> Vec<u64> {
    let once = |i| {
        let t = Instant::now();
        let _made = f(i);
        t.elapsed().as_micros() as u64
    };
    (0..n).map(once).collect()
}

fn stats(name: &str, us: Vec<u64>) {
    let total: u64 = us.iter().sum();
    let n = us.len();
    let us = us.into();
    println!("{name:<28} n={n:<7} p50={:>6}µs  p99={:>6}µs  throughput={:>9.0}/s", percentile(&us, 0.5), percentile(&us, 0.99), n as f64 / (total as f64 / 1e6).max(1e-9));
}

/// A hook of Claude Code (or Codex), as the daemon handles it.
fn hook(engine: &Arc<Engine>, kind: &str, payload: &Value) {
    hooks::handle(engine, kind, payload.to_string().as_bytes());
}

pub fn run(n: usize) {
    let tmp = rig::temp("bench");
    let repo = tmp.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    for i in 0..50 {
        std::fs::write(repo.join(format!("src/mod{i}.ts")), format!("import {{ x }} from './mod{}';\nexport function f{i}(a: number): number {{ return a + {i}; }}\n", (i + 1) % 50)).unwrap();
    }
    rig::init(&repo);
    let engine = Engine::open(&tmp.join("data")).unwrap();
    println!("state bench — {n} hook events, data in {}", tmp.display());
    ingest(&engine, &repo.to_string_lossy(), n);
    claims(&engine);
    task_race(&engine);
    notes(&engine);
    recovery(&engine, &tmp.join("data"));
    rig::remove(&tmp);
}

/// Mostly reads, searches and shell (as in real sessions), some edits.
fn ingest(engine: &Arc<Engine>, cwd: &str, n: usize) {
    let mut us = Vec::with_capacity(n);
    let t0 = Instant::now();
    for i in 0..n {
        let agent = i % 4;
        let file = format!("{cwd}/src/mod{}.ts", (i * 7) % 50);
        let (tool, input) = match i % 10 {
            0 => ("Edit", json!({"file_path": file, "old_string": "a", "new_string": "b"})),
            1..=4 => ("Read", json!({"file_path": file})),
            5 | 6 => ("Bash", json!({"command": format!("npm test -- --grep case{}", i % 13)})),
            _ => ("Grep", json!({"pattern": "export", "path": cwd})),
        };
        let payload = json!({"hook_event_name": "PostToolUse", "session_id": format!("bench-session-{agent}"), "cwd": cwd, "tool_name": tool, "tool_input": input, "tool_response": {"ok": true}, "tool_use_id": format!("tu{i}")}).to_string();
        let t = Instant::now();
        hooks::handle(engine, if agent % 2 == 0 { "claude" } else { "codex" }, payload.as_bytes());
        us.push(t.elapsed().as_micros() as u64);
    }
    let secs = t0.elapsed().as_secs_f64();
    stats("hook ingest (PostToolUse)", us);
    println!("  -> {:.0} hooks/s end-to-end in-process, {} coordination events from {n} hooks", n as f64 / secs, engine.version());
}

/// One agent takes locks on distinct resources, another asks for the same ones.
fn claims(engine: &Arc<Engine>) {
    const N: usize = 5000;
    let take = |kind: &str| {
        let id = format!("{kind}-bench");
        engine.commit(&id, None, vec![Body::AgentSeen { agent: id.clone(), kind: kind.into(), name: kind.into(), session: id.clone(), cwd: "/bench".into(), repo: None, worktree: None, branch: None, teammate: false }]).unwrap();
        let mut granted = 0;
        let us = timed(N, |i| {
            let r = call(engine, "claim.acquire", &json!({"agent": id, "resources": [format!("doc:spec/{i}")], "ttl_s": 60})).unwrap();
            granted += usize::from(r["granted"] == true);
        });
        (us, granted)
    };
    let (us, granted) = take("claude");
    assert_eq!(granted, N);
    stats("claim.acquire", us);
    let (us, granted) = take("codex");
    stats("claim.acquire (contended)", us);
    println!("  -> {}/{N} correctly denied", N - granted);
}

/// 8 threads race for 500 tasks; every task must go to exactly one.
fn task_race(engine: &Arc<Engine>) {
    for i in 0..500 {
        call(engine, "task.create", &json!({"agent": "human", "title": format!("task {i}")})).unwrap();
    }
    let ids: Vec<String> = engine.read(|s| s.tasks.keys().cloned().collect());
    let t = Instant::now();
    let claim_all = |w: usize| ids.iter().filter(|id| call(engine, "task.claim", &json!({"agent": format!("worker-{w}"), "id": id})).unwrap()["claimed"] == true).count();
    let wins: usize = std::thread::scope(|s| {
        let claim_all = &claim_all;
        let workers: Vec<_> = (0..8).map(|w| s.spawn(move || claim_all(w))).collect();
        workers.into_iter().map(|h| h.join().unwrap()).sum()
    });
    println!("task.claim race               8 threads × 500 tasks in {:?}: {wins} winners (must be 500)", t.elapsed());
}

/// Remember (with dedup) and recall.
fn notes(engine: &Arc<Engine>) {
    let us = timed(2000, |i| {
        let m = i % 400;
        call(engine, "memory.remember", &json!({"agent": "claude-bench", "title": format!("Module {m} exports f{m} with numeric input"), "body": format!("src/mod{m}.ts adds {m} to its argument; used by the pricing pipeline variant {m}")})).unwrap();
    });
    stats("memory.remember (+dedup)", us);
    println!("  -> 2000 writes became {} notes (duplicates merged)", engine.read(|s| s.memories.len()));
    let us = timed(2000, |i| {
        call(engine, "memory.recall", &json!({"query": format!("what does module {} export pricing", i % 400)})).unwrap();
    });
    stats("memory.recall (BM25)", us);
}

/// From the latest snapshot and the events after it.
fn recovery(engine: &Engine, data: &Path) {
    std::thread::sleep(std::time::Duration::from_millis(300));
    let events = engine.version();
    let t = Instant::now();
    let mut log = crate::store::Log::open(data).unwrap();
    let (st, replayed) = log.recover().unwrap();
    println!("recovery                      {events} events -> state v{} in {:?} ({replayed} replayed after snapshot)", st.version, t.elapsed());
    let m = crate::view::metrics(engine);
    println!(
        "compaction                    raw {} KB in -> traces {} rows ({} merged) + {} events; storage {}",
        m["raw_bytes"].as_u64().unwrap_or(0) / 1024,
        m["traces_written"],
        m["traces_merged"],
        m["events_total"],
        m["storage"]
    );
}

/// Many agents in many worktrees of one big repository: how do latency and the dashboard scale?
pub fn scale(files: usize, worktrees: usize, agents: usize, ops: usize) {
    let tmp = rig::temp("scale");
    let mut rng = Rng(42);
    let wts = big_repo(&tmp, files, worktrees, &mut rng);
    let engine = Engine::open(&tmp.join("data")).unwrap();
    println!("scale — {files} files × {worktrees} worktrees, {agents} agents, {ops} operations");
    let start = |i: usize| hook(&engine, "claude", &json!({"hook_event_name": "SessionStart", "session_id": format!("s{i}"), "cwd": wts[i % worktrees]}));
    let t = Instant::now();
    for i in 0..agents.min(worktrees) {
        start(i);
        let info = engine.git_info(&wts[i]).unwrap();
        let missed = crate::observe::index_worktree(&engine, &info);
        let _ = engine.commit("git", None, missed);
    }
    let (versions, distinct) = { let idx = engine.index.read().unwrap(); (idx.file_count(), idx.unique_count()) };
    println!("index {} worktrees ({versions} file versions, {distinct} distinct in memory) in {:?}", worktrees.min(agents), t.elapsed());
    (0..agents).for_each(start);
    steps(&engine, &wts, files, agents, ops, &mut rng);
    let (n, c) = engine.read(|s| (s.notifications.len(), s.conflicts.len()));
    println!("  -> {} events, {n} notifications, {c} conflicts", engine.version());
    pages(&engine);
    rig::remove(&tmp);
}

/// A repository of modules that import each other and call each other's routes, and its worktrees.
fn big_repo(tmp: &Path, files: usize, worktrees: usize, rng: &mut Rng) -> Vec<String> {
    let repo = tmp.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    for i in 0..files {
        let a = if i > 0 { rng.below(i) } else { 0 };
        let b = if i > 0 { rng.below(i) } else { 0 };
        let route = if i % 50 == 0 { format!("router.post('/api/r{i}', h);\n") } else { String::new() };
        let call = if i % 37 == 0 { format!("fetch('/api/r{}');\n", (i / 50) * 50) } else { String::new() };
        std::fs::write(repo.join(format!("src/m{i}.ts")), format!("import {{ f{a} }} from './m{a}';\nimport {{ f{b} }} from './m{b}';\nexport interface T{i} {{ id: string; }}\nexport function f{i}(x: number): number {{ return x; }}\n{route}{call}")).unwrap();
    }
    rig::init(&repo);
    let trees: Vec<PathBuf> = (0..worktrees).map(|i| rig::worktree(&repo, tmp, i)).collect();
    trees.iter().map(|p| p.to_string_lossy().to_string()).collect()
}

/// Reads and edits by any agent of any file; one edit in three changes what the file exports.
fn steps(engine: &Arc<Engine>, wts: &[String], files: usize, agents: usize, ops: usize, rng: &mut Rng) {
    let (mut reads, mut writes, mut breaking) = (Vec::new(), Vec::new(), Vec::new());
    for op in 0..ops {
        let agent = rng.below(agents);
        let wt = &wts[agent % wts.len()];
        let path = format!("{wt}/src/m{}.ts", rng.below(files));
        let (tool, us) = match rng.below(10) {
            0..=6 => ("Read", &mut reads),
            kind => {
                let old = std::fs::read_to_string(&path).unwrap();
                if kind == 9 {
                    std::fs::write(&path, old.replace("id: string;", &format!("id: string; v{op}: number;"))).unwrap();
                    ("Edit", &mut breaking)
                } else {
                    std::fs::write(&path, format!("{old}// {op}\n")).unwrap();
                    ("Edit", &mut writes)
                }
            }
        };
        let payload = json!({"hook_event_name": "PostToolUse", "session_id": format!("s{agent}"), "cwd": wt, "tool_name": tool, "tool_input": {"file_path": path}, "tool_use_id": format!("op{op}")});
        let t = Instant::now();
        hook(engine, "claude", &payload);
        us.push(t.elapsed().as_micros() as u64);
    }
    stats("read hook", reads);
    stats("write hook (body only)", writes);
    stats("write hook (contract change)", breaking);
}

/// What the dashboard and an operator look at.
fn pages(engine: &Arc<Engine>) {
    let t = Instant::now();
    let items = crate::attention::queue(engine).len();
    println!("  attention: {items} items in {:?}", t.elapsed());
    let t = Instant::now();
    let map = engine.survey(|s| crate::impact::impact(&engine.index, s, &crate::view::display_labels(s)));
    let len = |k: &str| map[k].as_array().map(|x| x.len()).unwrap_or(0);
    println!("  impact: {} links, {} files in {:?}", len("links"), len("files"), t.elapsed());
    println!("  memory at most: {} MB", rig::rss_mb(std::process::id()));
    stats("digest (24 h)", timed(5, |_| crate::digest::digest(engine, &json!({"period": "today"}))));
    stats("agent page", timed(5, |_| crate::view::agent_view(engine, &crate::sessions::agent_id("claude", "s0"))));
    stats("events (3000)", timed(5, |_| call(engine, "events", &json!({"limit": 3000})).unwrap()));
    println!("dashboard snapshot size {} KB", crate::view::snapshot(engine).to_string().len() / 1024);
    stats("dashboard snapshot", timed(5, |_| crate::view::snapshot(engine)));
}
