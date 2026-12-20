//! In-process benchmark of the fast path: hook ingestion, atomic claims, task claiming, memory
//! recall, and recovery (snapshot + replay). Uses a throwaway data directory and a throwaway git
//! repository so it measures the real code paths.

use crate::engine::{percentile, Engine};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

fn stats(name: &str, v: &mut Vec<u64>) {
    let d: VecDeque<u64> = v.iter().copied().collect();
    let total: u64 = v.iter().sum();
    println!(
        "{name:<28} n={:<7} p50={:>6}µs  p99={:>6}µs  throughput={:>9.0}/s",
        v.len(),
        percentile(&d, 0.5),
        percentile(&d, 0.99),
        v.len() as f64 / (total as f64 / 1e6).max(1e-9)
    );
}

pub fn run(n: usize) {
    let tmp = std::env::temp_dir().join(format!("state-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let repo = tmp.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    for i in 0..50 {
        std::fs::write(repo.join(format!("src/mod{i}.ts")), format!("import {{ x }} from './mod{}';\nexport function f{i}(a: number): number {{ return a + {i}; }}\n", (i + 1) % 50)).unwrap();
    }
    let sh = |args: &[&str]| {
        std::process::Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap();
    };
    sh(&["init", "-q"]);
    sh(&["add", "."]);
    sh(&["-c", "user.email=b@b", "-c", "user.name=b", "commit", "-qm", "init"]);
    let engine: Arc<Engine> = Engine::open(&tmp.join("data")).unwrap();
    let cwd = repo.to_string_lossy().to_string();
    println!("state bench — {n} hook events, data in {}", tmp.display());

    // hook ingestion: mostly reads/searches/shell (as in real sessions), some edits
    let mut lat = Vec::with_capacity(n);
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
        let payload = json!({"hook_event_name": "PostToolUse", "session_id": format!("bench-session-{agent}"), "cwd": cwd, "tool_name": tool, "tool_input": input, "tool_response": {"ok": true}, "tool_use_id": format!("tu{i}")});
        let raw = payload.to_string();
        let t = Instant::now();
        crate::hooks::handle(&engine, if agent % 2 == 0 { "claude" } else { "codex" }, raw.as_bytes());
        lat.push(t.elapsed().as_micros() as u64);
    }
    let el = t0.elapsed();
    stats("hook ingest (PostToolUse)", &mut lat);
    println!("  -> {:.0} hooks/s end-to-end in-process, {} coordination events from {} hooks", n as f64 / el.as_secs_f64(), engine.version(), n);

    // atomic claims: acquire + release on distinct resources, plus contention
    for (kind, id) in [("claude", "claude-bench"), ("codex", "codex-bench")] {
        engine.commit(id, None, vec![crate::model::Body::AgentSeen { agent: id.into(), kind: kind.into(), name: kind.into(), session: id.into(), cwd: "/bench".into(), repo: None, worktree: None, branch: None }]).unwrap();
    }
    let mut lat = Vec::new();
    for i in 0..5000 {
        let t = Instant::now();
        let r = crate::rpc::call(&engine, "claim.acquire", &json!({"agent": "claude-bench", "resources": [format!("doc:spec/{i}")], "ttl_s": 60}));
        lat.push(t.elapsed().as_micros() as u64);
        assert!(r.unwrap()["granted"].as_bool().unwrap());
    }
    stats("claim.acquire", &mut lat);
    let mut lat = Vec::new();
    let mut denied = 0;
    for i in 0..5000 {
        let t = Instant::now();
        let r = crate::rpc::call(&engine, "claim.acquire", &json!({"agent": "codex-bench", "resources": [format!("doc:spec/{i}")], "ttl_s": 60})).unwrap();
        lat.push(t.elapsed().as_micros() as u64);
        if r["granted"] == json!(false) {
            denied += 1;
        }
    }
    stats("claim.acquire (contended)", &mut lat);
    println!("  -> {denied}/5000 correctly denied");

    // concurrent task claiming: 8 threads race for 500 tasks; every task must go to exactly one
    for i in 0..500 {
        crate::rpc::call(&engine, "task.create", &json!({"agent": "human", "title": format!("task {i}")})).unwrap();
    }
    let ids: Vec<String> = engine.read(|s| s.tasks.keys().cloned().collect());
    let wins = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let t = Instant::now();
    let hs: Vec<_> = (0..8)
        .map(|w| {
            let e = engine.clone();
            let ids = ids.clone();
            let wins = wins.clone();
            std::thread::spawn(move || {
                for id in ids {
                    let r = crate::rpc::call(&e, "task.claim", &json!({"agent": format!("worker-{w}"), "id": id})).unwrap();
                    if r["claimed"] == json!(true) {
                        wins.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    println!("task.claim race               8 threads × 500 tasks in {:?}: {} winners (must be 500)", t.elapsed(), wins.load(std::sync::atomic::Ordering::Relaxed));

    // memory: remember (with dedup) and recall
    let mut lat = Vec::new();
    for i in 0..2000 {
        let t = Instant::now();
        crate::rpc::call(&engine, "memory.remember", &json!({"agent": "claude-bench", "title": format!("Module {} exports f{} with numeric input", i % 400, i % 400), "body": format!("src/mod{}.ts adds {} to its argument; used by the pricing pipeline variant {}", i % 400, i % 400, i % 400)})).unwrap();
        lat.push(t.elapsed().as_micros() as u64);
    }
    stats("memory.remember (+dedup)", &mut lat);
    let distinct = engine.read(|s| s.memories.len());
    println!("  -> 2000 writes became {distinct} notes (duplicates merged)");
    let mut lat = Vec::new();
    for i in 0..2000 {
        let t = Instant::now();
        crate::rpc::call(&engine, "memory.recall", &json!({"query": format!("what does module {} export pricing", i % 400)})).unwrap();
        lat.push(t.elapsed().as_micros() as u64);
    }
    stats("memory.recall (BM25)", &mut lat);

    // snapshot + recovery
    std::thread::sleep(std::time::Duration::from_millis(300));
    let events = engine.version();
    let t = Instant::now();
    let mut log = crate::store::Log::open(&tmp.join("data")).unwrap();
    let (st, replayed) = log.recover().unwrap();
    println!("recovery                      {events} events -> state v{} in {:?} ({replayed} replayed after snapshot)", st.version, t.elapsed());
    let m = crate::view::metrics(&engine);
    println!(
        "compaction                    raw {} KB in -> traces {} rows ({} merged) + {} events; storage {}",
        m["raw_bytes"].as_u64().unwrap_or(0) / 1024,
        m["traces_written"],
        m["traces_merged"],
        m["events_total"],
        m["storage"]
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Many agents in many worktrees of one big repository: how do latency and the dashboard scale?
pub fn scale(files: usize, worktrees: usize, agents: usize, ops: usize) {
    let tmp = std::env::temp_dir().join(format!("state-scale-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let repo = tmp.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("web")).unwrap();
    let mut seed: u64 = 42;
    let mut rnd = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n.max(1) as u64) as usize
    };
    for i in 0..files {
        let a = if i > 0 { rnd(i) } else { 0 };
        let b = if i > 0 { rnd(i) } else { 0 };
        let route = if i % 50 == 0 { format!("router.post('/api/r{i}', h);\n") } else { String::new() };
        let call = if i % 37 == 0 { format!("fetch('/api/r{}');\n", (i / 50) * 50) } else { String::new() };
        std::fs::write(repo.join(format!("src/m{i}.ts")), format!("import {{ f{a} }} from './m{a}';\nimport {{ f{b} }} from './m{b}';\nexport interface T{i} {{ id: string; }}\nexport function f{i}(x: number): number {{ return x; }}\n{route}{call}")).unwrap();
    }
    let sh = |dir: &std::path::Path, args: &[&str]| {
        std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    };
    sh(&repo, &["init", "-q", "-b", "main"]);
    sh(&repo, &["add", "."]);
    sh(&repo, &["-c", "user.email=b@b", "-c", "user.name=b", "commit", "-qm", "init"]);
    let mut wts = Vec::new();
    for w in 0..worktrees {
        let p = tmp.join(format!("wt{w}"));
        sh(&repo, &["worktree", "add", "-q", p.to_str().unwrap(), "-b", &format!("b{w}")]);
        wts.push(std::fs::canonicalize(&p).unwrap().to_string_lossy().to_string());
    }
    let engine: Arc<Engine> = Engine::open(&tmp.join("data")).unwrap();
    println!("scale — {files} files × {worktrees} worktrees, {agents} agents, {ops} operations");
    let t = Instant::now();
    for (i, wt) in wts.iter().enumerate().take(agents.min(worktrees)) {
        let _ = i;
        crate::hooks::handle(&engine, "claude", json!({"hook_event_name": "SessionStart", "session_id": format!("s{i}"), "cwd": wt}).to_string().as_bytes());
        let info = engine.git_info(wt).unwrap();
        let missed = crate::git::index_worktree(&engine, &info);
        let _ = engine.commit("git", None, missed);
    }
    println!("index {} worktrees ({} file versions, {} distinct in memory) in {:?}", worktrees.min(agents), engine.index.read().unwrap().file_count(), engine.index.read().unwrap().unique_count(), t.elapsed());
    for i in 0..agents {
        let wt = &wts[i % worktrees];
        crate::hooks::handle(&engine, "claude", json!({"hook_event_name": "SessionStart", "session_id": format!("s{i}"), "cwd": wt}).to_string().as_bytes());
    }
    let (mut reads, mut writes, mut breaking) = (Vec::new(), Vec::new(), Vec::new());
    for op in 0..ops {
        let ag = rnd(agents);
        let wt = &wts[ag % worktrees];
        let f = rnd(files);
        let path = format!("{wt}/src/m{f}.ts");
        let kind = rnd(10);
        let (tool, lat) = if kind < 7 {
            ("Read", &mut reads)
        } else {
            let old = std::fs::read_to_string(&path).unwrap();
            if kind == 9 {
                std::fs::write(&path, old.replace("id: string;", &format!("id: string; v{op}: number;"))).unwrap();
                ("Edit", &mut breaking)
            } else {
                std::fs::write(&path, format!("{old}// {op}\n")).unwrap();
                ("Edit", &mut writes)
            }
        };
        let payload = json!({"hook_event_name": "PostToolUse", "session_id": format!("s{ag}"), "cwd": wt, "tool_name": tool, "tool_input": {"file_path": path}, "tool_use_id": format!("op{op}")});
        let t = Instant::now();
        crate::hooks::handle(&engine, "claude", payload.to_string().as_bytes());
        lat.push(t.elapsed().as_micros() as u64);
    }
    stats("read hook", &mut reads);
    stats("write hook (body only)", &mut writes);
    stats("write hook (contract change)", &mut breaking);
    let (n, c) = engine.read(|s| (s.notifications.len(), s.conflicts.len()));
    println!("  -> {} events, {n} notifications, {c} conflicts", engine.version());
    {
        let t = Instant::now();
        let a = crate::view::attention(&engine);
        println!("  attention: {} items in {:?}", a.len(), t.elapsed());
        let idx = engine.index.read().unwrap();
        let t = Instant::now();
        let im = engine.read(|s| crate::view::impact(&idx, s, &crate::view::display_labels(s)));
        println!("  impact: {} links, {} files in {:?}", im["links"].as_array().map(|x| x.len()).unwrap_or(0), im["files"].as_array().map(|x| x.len()).unwrap_or(0), t.elapsed());
    }
    let rss = || std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().unwrap_or(0) / 1024).unwrap_or(0);
    println!("  memory now: {} MB", rss());
    for (name, f) in [
        ("digest (24 h)", Box::new(|| { crate::view::digest(&engine, &json!({"period": "today"})); }) as Box<dyn Fn()>),
        ("agent page", Box::new(|| { crate::view::agent_view(&engine, &crate::hooks::agent_id("claude", "s0")); })),
        ("events (3000)", Box::new(|| { crate::rpc::call(&engine, "events", &json!({"limit": 3000})).unwrap(); })),
    ] {
        let mut v = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            f();
            v.push(t.elapsed().as_micros() as u64);
        }
        stats(name, &mut v);
    }
    let mut snap = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        let v = crate::view::snapshot(&engine);
        snap.push(t.elapsed().as_micros() as u64);
        if snap.len() == 1 {
            println!("dashboard snapshot size {} KB", v.to_string().len() / 1024);
        }
    }
    stats("dashboard snapshot", &mut snap);
    let _ = std::fs::remove_dir_all(&tmp);
}
