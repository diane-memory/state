//! `state bench chaos`: what happens to working agents when something breaks. Simulated agents
//! keep making tool calls over the same HTTP path and timeouts as `state-hook` while the bench
//! breaks things on purpose, and checks what State promises:
//!
//! - a: the daemon is killed (SIGKILL) and started again. Agents must go on without it (the real
//!   `state-hook` answers at once and lets the tool call through), and locks and tasks must be
//!   there after the restart.
//! - b: a cloud server and two edges; the cloud goes away for a while. Edges must keep answering
//!   hooks, locks must be refused with a reason rather than granted, and what the agents did
//!   meanwhile must reach the cloud exactly once after it is back.
//! - c: an agent holding a lock and a task disappears without a word. The lock must go to whoever
//!   waits for it, and the task back to the backlog, within the lease; an agent that ends its
//!   session properly frees its lock at once.
//!
//!   state bench chaos [--only a|b|c]

use crate::loopback::Answer;
use crate::rig::{self, ask, free_port, make_repo, pct_ms, rpc, worktree, Server};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn session(i: usize) -> String {
    format!("chaos-{i}")
}

fn agent(i: usize) -> String {
    crate::sessions::agent_id("claude", &session(i))
}

fn hook(url: &str, i: usize, wt: &Path, event: &str, extra: Value) -> (u64, Option<Answer>) {
    rig::hook(url, &session(i), wt, event, extra)
}

/// An edit as an agent makes it: the check before, the write, the report after.
fn edit(url: &str, i: usize, wt: &Path, rel: &str, step: usize) -> Vec<(u64, Option<Answer>)> {
    let path = wt.join(rel);
    let input = json!({"file_path": path.to_string_lossy()});
    let mut out = vec![hook(url, i, wt, "PreToolUse", json!({"tool_name": "Edit", "tool_input": input, "tool_use_id": format!("e{i}-{step}")}))];
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = std::fs::write(&path, format!("{old}// step {step}\n"));
    out.push(hook(url, i, wt, "PostToolUse", json!({"tool_name": "Edit", "tool_input": input, "tool_use_id": format!("e{i}-{step}")})));
    out
}

#[derive(Default)]
struct Phase {
    lat: Vec<u64>,
    failed_open: u64,
    errors: u64,
}

/// Background agents: each reads and edits files in its worktree every ~1.5 s, and every call
/// is counted under the phase the bench is in.
struct Load {
    phase: Mutex<String>,
    order: Mutex<Vec<String>>,
    phases: Mutex<BTreeMap<String, Phase>>,
    stop: AtomicBool,
}

impl Load {
    fn new(first: &str) -> Arc<Load> {
        Arc::new(Load { phase: Mutex::new(first.into()), order: Mutex::new(vec![first.into()]), phases: Mutex::new(BTreeMap::new()), stop: AtomicBool::new(false) })
    }

    fn set(&self, p: &str) {
        *self.phase.lock().unwrap() = p.into();
        self.order.lock().unwrap().push(p.into());
    }

    fn record(&self, (us, answer): (u64, Option<Answer>)) {
        let ph = self.phase.lock().unwrap().clone();
        let mut m = self.phases.lock().unwrap();
        let e = m.entry(ph).or_default();
        match answer {
            None => e.failed_open += 1,
            Some(a) if a.status != 200 => e.errors += 1,
            Some(_) => e.lat.push(us),
        }
    }

    fn run(self: &Arc<Self>, urls: Vec<String>, trees: &[PathBuf], from: usize) -> Vec<std::thread::JoinHandle<()>> {
        (from..trees.len())
            .map(|i| {
                let (me, url, wt) = (self.clone(), urls[i % urls.len()].clone(), trees[i].clone());
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis((i as u64 * 97) % 1500));
                    me.record(hook(&url, i, &wt, "SessionStart", json!({"source": "startup"})));
                    let mut step = 0;
                    while !me.stop.load(Ordering::Relaxed) {
                        step += 1;
                        let rel = format!("src/m{}.ts", (i * 7 + step) % 100);
                        let read = json!({"tool_name": "Read", "tool_input": {"file_path": wt.join(&rel).to_string_lossy()}, "tool_use_id": format!("r{i}-{step}")});
                        me.record(hook(&url, i, &wt, "PostToolUse", read));
                        if step % 3 == 0 {
                            for r in edit(&url, i, &wt, &rel, step) {
                                me.record(r);
                            }
                        }
                        std::thread::sleep(Duration::from_millis(1500));
                    }
                })
            })
            .collect()
    }

    fn finish(&self, hs: Vec<std::thread::JoinHandle<()>>) {
        self.stop.store(true, Ordering::Relaxed);
        for h in hs {
            let _ = h.join();
        }
    }

    fn report(&self) {
        println!("    {:<16} {:>7} {:>9} {:>9} {:>9} {:>12} {:>7}", "phase", "calls", "p50 ms", "p99 ms", "max ms", "failed open", "errors");
        let mut m = self.phases.lock().unwrap();
        for ph in self.order.lock().unwrap().iter() {
            let Some(e) = m.get_mut(ph) else { continue };
            let n = e.lat.len() as u64 + e.failed_open + e.errors;
            println!("    {:<16} {:>7} {:>9.2} {:>9.2} {:>9.1} {:>12} {:>7}", ph, n, pct_ms(&mut e.lat, 0.5), pct_ms(&mut e.lat, 0.99), pct_ms(&mut e.lat, 1.0), e.failed_open, e.errors);
        }
    }

    fn p99_ms(&self, ph: &str) -> f64 {
        self.phases.lock().unwrap().get_mut(ph).map(|e| pct_ms(&mut e.lat, 0.99)).unwrap_or(f64::MAX)
    }

    fn errors(&self) -> u64 {
        self.phases.lock().unwrap().values().map(|e| e.errors).sum()
    }
}

/// The agent's real hook binary, as Claude Code runs it before an edit: how long it takes and
/// what it answers when State is not there.
fn real_hook(url: &str, wt: &Path) -> (f64, String) {
    let exe = std::env::current_exe().unwrap().with_file_name("state-hook");
    let body = json!({"hook_event_name": "PreToolUse", "session_id": session(0), "cwd": wt.to_string_lossy(), "tool_name": "Edit", "tool_input": {"file_path": wt.join("src/m1.ts").to_string_lossy()}}).to_string();
    let t = Instant::now();
    let mut c = Command::new(exe).arg("claude").env("STATE_URL", url).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("state-hook next to state");
    use std::io::Write;
    let _ = c.stdin.take().unwrap().write_all(body.as_bytes());
    let out = c.wait_with_output().unwrap();
    (t.elapsed().as_secs_f64() * 1000.0, String::from_utf8_lossy(&out.stdout).to_string())
}

/// The answer to a call that may be refused: then it is null.
fn call(url: &str, method: &str, params: Value) -> Value {
    rpc(url, method, params).unwrap_or(Value::Null)
}

/// Agent `i` asks for a lock.
fn claim(url: &str, i: usize, trees: &[PathBuf], what: &str) -> Value {
    call(url, "claim.acquire", json!({"agent": agent(i), "resources": [what], "cwd": trees[i].to_string_lossy(), "reason": "chaos"}))
}

/// A task that agent `i` holds.
fn claimed_task(url: &str, i: usize, title: &str) -> String {
    let id = call(url, "task.create", json!({"kind": "lead", "title": title}))["id"].as_str().unwrap_or("").to_string();
    call(url, "task.claim", json!({"agent": agent(i), "id": id}));
    id
}

/// The task as the list shows it.
fn task(url: &str, id: &str) -> Value {
    call(url, "task.list", json!({})).as_array().into_iter().flatten().find(|t| t["id"] == id).cloned().unwrap_or(Value::Null)
}

fn trees(dir: &Path, n: usize) -> Vec<PathBuf> {
    let repo = dir.join("repo");
    make_repo(&repo, 100);
    let wts = dir.join("wt");
    std::fs::create_dir_all(&wts).unwrap();
    (0..n).map(|i| worktree(&repo, &wts, i)).collect()
}

fn check(ok: bool, what: &str) -> bool {
    println!("  {} {what}", if ok { "PASS" } else { "FAIL" });
    ok
}

// ---------------------------------------------------------------- a: the daemon dies

fn crash(tmp: &Path) -> bool {
    println!("\na. The daemon is killed (SIGKILL) under 30 agents and started again 10 s later");
    let dir = tmp.join("a");
    let trees = trees(&dir, 30);
    let port = free_port();
    let daemon = || Server::daemon(&dir, port, &[("STATE_LEASE_S", "600")]);
    let first = daemon();
    let url = first.url.clone();
    for i in 0..2 {
        hook(&url, i, &trees[i], "SessionStart", json!({"source": "startup"}));
    }
    let lock = claim(&url, 0, &trees, "db:chaos");
    let id = claimed_task(&url, 1, "survive a crash");
    let load = Load::new("before");
    let hs = load.run(vec![url.clone()], &trees, 2);
    std::thread::sleep(Duration::from_secs(15));

    load.set("daemon down");
    drop(first);
    let down = Instant::now();
    let mut hooks: Vec<(f64, String)> = vec![];
    for _ in 0..10 {
        hooks.push(real_hook(&url, &trees[0]));
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(Duration::from_secs(10).saturating_sub(down.elapsed()));

    let t = Instant::now();
    let _second = daemon();
    let back_ms = t.elapsed().as_millis();
    load.set("after restart");
    std::thread::sleep(Duration::from_secs(15));
    load.finish(hs);

    hook(&url, 2, &trees[2], "SessionStart", json!({"source": "startup"}));
    let other = claim(&url, 2, &trees, "db:chaos");
    let task = task(&url, &id);
    let held = task["status"] == "claimed" && task["assignee"] == agent(1).as_str();
    load.report();
    let max_hook = hooks.iter().map(|h| h.0).fold(0.0, f64::max);
    println!("    the real state-hook while the daemon was down: {:.0} ms at most over {} calls, answer {:?} (empty: Claude Code goes on)", max_hook, hooks.len(), hooks.iter().map(|h| h.1.as_str()).find(|a| !a.is_empty()).unwrap_or_default());
    println!("    restart to first answer: {back_ms} ms");
    let mut ok = check(lock["granted"] == true, "the lock was taken before the crash");
    ok &= check(max_hook < 1000.0 && hooks.iter().all(|h| h.1.is_empty()), "while the daemon is down, the agent's hook answers within a second and lets the edit through");
    ok &= check(other["granted"] == false, "after the restart the lock is still held: another agent is refused");
    ok &= check(held, "after the restart the task is still claimed by its agent");
    ok &= check(load.p99_ms("after restart") < 10.0, "after the restart p99 is back under 10 ms");
    ok &= check(load.errors() == 0, "no call returned an error");
    ok
}

// ---------------------------------------------------------------- b: the edges lose the cloud

fn partition(tmp: &Path) -> bool {
    println!("\nb. A cloud server and two edges, 20 agents; the cloud is gone for 15 s");
    let dir = tmp.join("b");
    let trees = trees(&dir, 20);
    let port = free_port();
    let cloud = Server::cloud(&dir, port);
    let edges: Vec<Server> = (0..2).map(|n| Server::edge(&dir, &cloud, n)).collect();
    let e0 = edges[0].url.clone();
    hook(&e0, 0, &trees[0], "SessionStart", json!({"source": "startup"}));
    let load = Load::new("before");
    let hs = load.run(edges.iter().map(|e| e.url.clone()).collect(), &trees, 2);
    std::thread::sleep(Duration::from_secs(15));

    load.set("cloud gone");
    drop(cloud);
    std::thread::sleep(Duration::from_secs(2));
    let t = Instant::now();
    let claim_down = ask(&e0, "claim.acquire", json!({"agent": agent(0), "resources": ["db:outage"], "cwd": trees[0].to_string_lossy(), "reason": "during the outage"}));
    let claim_ms = t.elapsed().as_millis();
    // a fact only this outage produces: a new file, written and reported through edge 0
    let marker = format!("src/outage-{}.ts", std::process::id());
    std::fs::write(trees[0].join(&marker), "export const outage = 1;\n").unwrap();
    let wrote = hook(&e0, 0, &trees[0], "PostToolUse", json!({"tool_name": "Write", "tool_input": {"file_path": trees[0].join(&marker).to_string_lossy()}, "tool_use_id": "outage"}));
    std::thread::sleep(Duration::from_secs(13));

    let _cloud = Server::cloud(&dir, port);
    let back = Instant::now();
    load.set("cloud back");
    let mut regained = None;
    while back.elapsed() < Duration::from_secs(60) {
        if claim(&e0, 0, &trees, "db:outage")["granted"] == true {
            regained = Some(back.elapsed().as_millis());
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    std::thread::sleep(Duration::from_secs(10));
    load.finish(hs);
    std::thread::sleep(Duration::from_secs(3));
    let seen = rusqlite::Connection::open(rig::cloud_data(&dir).join("state.db"))
        .and_then(|db| db.query_row("SELECT count(*) FROM events WHERE kind = 'touched' AND body LIKE ?1", [format!("%{marker}%")], |r| r.get::<_, i64>(0)))
        .unwrap_or(-1);
    load.report();
    let said = claim_down.as_ref().map(|a| a.body.as_str()).unwrap_or("nothing");
    let refused = claim_down.is_some() && !said.contains("\"granted\":true");
    println!("    a lock asked for while the cloud was gone, answered in {claim_ms} ms: {}", said.chars().take(240).collect::<String>());
    println!("    cloud back to the first lock granted through an edge: {}", regained.map(|m| format!("{m} ms")).unwrap_or_else(|| "never".into()));
    println!("    the file written during the outage, in the cloud's log: {seen} time(s)");
    let mut ok = check(load.p99_ms("cloud gone") < 10.0 && load.phases.lock().unwrap().get("cloud gone").map(|e| e.failed_open).unwrap_or(1) == 0, "while the cloud is gone, the edges answer every hook, p99 under 10 ms");
    ok &= check(wrote.1.is_some_and(|a| a.status == 200), "the agent's report of a new file is accepted during the outage");
    ok &= check(refused, "a lock is refused with a reason during the outage, not granted");
    ok &= check(regained.is_some_and(|m| m < 30_000), "once the cloud is back, locks work again within 30 s");
    ok &= check(seen == 1, "what happened during the outage reaches the cloud exactly once");
    ok &= check(load.errors() == 0, "no hook returned an error");
    ok
}

// ---------------------------------------------------------------- c: an agent vanishes

fn vanish(tmp: &Path) -> bool {
    println!("\nc. An agent holding a lock and a task disappears; another ends its session properly (lease 30 s)");
    let dir = tmp.join("c");
    let trees = trees(&dir, 4);
    let daemon = Server::daemon(&dir, free_port(), &[("STATE_LEASE_S", "30")]);
    let url = daemon.url.clone();
    for i in 0..4 {
        hook(&url, i, &trees[i], "SessionStart", json!({"source": "startup"}));
    }
    let lock = |i: usize, what: &str| claim(&url, i, &trees, what)["granted"] == true;
    let a = lock(0, "db:one");
    let id = claimed_task(&url, 0, "outlive its agent");
    let b = lock(2, "db:two");
    let gone = Instant::now();

    // agent 2 ends its session properly: agent 3 should get its file at once
    hook(&url, 2, &trees[2], "SessionEnd", json!({"reason": "exit"}));
    let t = Instant::now();
    let mut polite = None;
    while t.elapsed() < Duration::from_secs(10) {
        if lock(3, "db:two") {
            polite = Some(t.elapsed().as_millis());
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // agent 0 says nothing more; agent 1 keeps working and waits for its file
    let (mut lock_free, mut task_open) = (None, None);
    let mut step = 0;
    while gone.elapsed() < Duration::from_secs(120) && (lock_free.is_none() || task_open.is_none()) {
        step += 1;
        edit(&url, 1, &trees[1], "src/m5.ts", step);
        if lock_free.is_none() && lock(1, "db:one") {
            lock_free = Some(gone.elapsed().as_secs_f64());
        }
        if task_open.is_none() && task(&url, &id)["status"] == "open" {
            task_open = Some(gone.elapsed().as_secs_f64());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let fmt = |v: Option<f64>| v.map(|s| format!("{s:.0} s")).unwrap_or_else(|| "never".into());
    println!("    ended properly: the next agent had the file after {}", polite.map(|m| format!("{m} ms")).unwrap_or_else(|| "never".into()));
    println!("    vanished: the lock went to the waiting agent after {}, the task back to the backlog after {}", fmt(lock_free), fmt(task_open));
    let mut ok = check(a && b, "both locks were taken");
    ok &= check(polite.is_some_and(|m| m < 1000), "a session that ends properly frees its lock at once");
    ok &= check(lock_free.is_some_and(|s| s <= 45.0), "a vanished agent's lock frees within the lease and a tick (45 s)");
    ok &= check(task_open.is_some_and(|s| s <= 45.0), "a vanished agent's task goes back to the backlog within the lease and a tick (45 s)");
    ok
}

pub fn run(args: &[String]) {
    let only = args.iter().position(|a| a == "--only").and_then(|i| args.get(i + 1)).cloned().unwrap_or_default();
    let tmp = rig::temp("chaos");
    let mut ok = true;
    for (name, breaks) in [("a", crash as fn(&Path) -> bool), ("b", partition), ("c", vanish)] {
        if only.is_empty() || only == name {
            ok &= breaks(&tmp);
        }
    }
    rig::remove(&tmp);
    println!("\n{}", if ok { "all checks passed" } else { "some checks FAILED" });
    if !ok {
        std::process::exit(1);
    }
}
