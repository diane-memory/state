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

use crate::swarm::{free_port, make_repo, pct, rpc, spawn, wait_up, worktree};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn session(i: usize) -> String {
    format!("chaos-{i}")
}

fn agent(i: usize) -> String {
    crate::hooks::agent_id("claude", &session(i))
}

fn hook(url: &str, i: usize, wt: &Path, event: &str, extra: Value) -> (u64, Option<Result<String, String>>) {
    let mut p = json!({"hook_event_name": event, "session_id": session(i), "cwd": wt.to_string_lossy(), "transcript_path": ""});
    if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            o.insert(k.clone(), v.clone());
        }
    }
    let t = Instant::now();
    let out = send(url, "/v1/hook/claude", &p.to_string(), "");
    (t.elapsed().as_micros() as u64, out)
}

/// One request as state-hook makes it, with its timeouts. None: no answer (the hook fails open);
/// Some(Err): an answer that is not a success; Some(Ok(body)): a success, often an empty body.
fn send(url: &str, path: &str, body: &str, headers: &str) -> Option<Result<String, String>> {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    let hp = url.trim_start_matches("http://").split('/').next()?.to_string();
    let addr = hp.to_socket_addrs().ok()?.next()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    let head = format!("POST {path} HTTP/1.1\r\nHost: {hp}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    s.write_all(head.as_bytes()).ok()?;
    s.write_all(body.as_bytes()).ok()?;
    let mut out = Vec::new();
    s.read_to_end(&mut out).ok()?;
    let text = String::from_utf8_lossy(&out).to_string();
    let (head, body) = text.split_once("\r\n\r\n")?;
    Some(if head.starts_with("HTTP/1.1 2") { Ok(body.to_string()) } else { Err(format!("{} {body}", head.lines().next().unwrap_or(""))) })
}

/// An edit as an agent makes it: the check before, the write, the report after.
fn edit(url: &str, i: usize, wt: &Path, rel: &str, step: usize) -> Vec<(u64, Option<Result<String, String>>)> {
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

    fn record(&self, (us, out): (u64, Option<Result<String, String>>)) {
        let ph = self.phase.lock().unwrap().clone();
        let mut m = self.phases.lock().unwrap();
        let e = m.entry(ph).or_default();
        match out {
            None => e.failed_open += 1,
            Some(Err(_)) => e.errors += 1,
            Some(Ok(_)) => e.lat.push(us),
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
            println!("    {:<16} {:>7} {:>9.2} {:>9.2} {:>9.1} {:>12} {:>7}", ph, n, pct(&mut e.lat, 0.5) as f64 / 1000.0, pct(&mut e.lat, 0.99) as f64 / 1000.0, pct(&mut e.lat, 1.0) as f64 / 1000.0, e.failed_open, e.errors);
        }
    }

    fn p99_ms(&self, ph: &str) -> f64 {
        self.phases.lock().unwrap().get_mut(ph).map(|e| pct(&mut e.lat, 0.99) as f64 / 1000.0).unwrap_or(f64::MAX)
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

fn result(v: Option<Value>) -> Value {
    v.map(|v| if v.get("result").is_some() { v["result"].clone() } else { v }).unwrap_or(Value::Null)
}

fn trees(dir: &Path, n: usize) -> Vec<PathBuf> {
    let repo = dir.join("repo");
    make_repo(&repo, 100);
    let wts = dir.join("wt");
    std::fs::create_dir_all(&wts).unwrap();
    (0..n).map(|i| worktree(&repo, &wts, i)).collect()
}

struct Kill(Vec<Child>);
impl Drop for Kill {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn check(ok: bool, what: &str) -> bool {
    println!("  {} {what}", if ok { "PASS" } else { "FAIL" });
    ok
}

fn daemon(dir: &Path, port: u16, lease: &str) -> Child {
    spawn(&["serve"], &[("STATE_DIR", dir.join("daemon").to_string_lossy().to_string()), ("STATE_ADDR", format!("127.0.0.1:{port}")), ("HOME", dir.to_string_lossy().to_string()), ("STATE_LEASE_S", lease.into())], &dir.join("daemon.log"))
}

// ---------------------------------------------------------------- a: the daemon dies

fn crash(tmp: &Path) -> bool {
    println!("\na. The daemon is killed (SIGKILL) under 30 agents and started again 10 s later");
    let dir = tmp.join("a");
    let trees = trees(&dir, 30);
    let port = free_port();
    let url = format!("http://127.0.0.1:{port}");
    let mut kill = Kill(vec![daemon(&dir, port, "600")]);
    wait_up(&url, "/v1/health");
    for i in 0..2 {
        hook(&url, i, &trees[i], "SessionStart", json!({"source": "startup"}));
    }
    let lock = result(rpc(&url, "", "claim.acquire", json!({"agent": agent(0), "resources": ["src/m1.ts"], "cwd": trees[0].to_string_lossy(), "reason": "chaos"})));
    let task = result(rpc(&url, "", "task.create", json!({"kind": "human", "title": "survive a crash"})))["id"].as_str().unwrap_or("").to_string();
    result(rpc(&url, "", "task.claim", json!({"agent": agent(1), "id": task})));
    let load = Load::new("before");
    let hs = load.run(vec![url.clone()], &trees, 2);
    std::thread::sleep(Duration::from_secs(15));

    load.set("daemon down");
    let mut c = kill.0.pop().unwrap();
    let _ = c.kill();
    let _ = c.wait();
    let down = Instant::now();
    let mut hook_ms: Vec<f64> = vec![];
    let mut answers = vec![];
    for _ in 0..10 {
        let (ms, out) = real_hook(&url, &trees[0]);
        hook_ms.push(ms);
        answers.push(out);
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(Duration::from_secs(10).saturating_sub(down.elapsed()));

    let t = Instant::now();
    kill.0.push(daemon(&dir, port, "600"));
    wait_up(&url, "/v1/health");
    let back_ms = t.elapsed().as_millis();
    load.set("after restart");
    std::thread::sleep(Duration::from_secs(15));
    load.finish(hs);

    for i in 2..3 {
        hook(&url, i, &trees[i], "SessionStart", json!({"source": "startup"}));
    }
    let other = result(rpc(&url, "", "claim.acquire", json!({"agent": agent(2), "resources": ["src/m1.ts"], "cwd": trees[2].to_string_lossy(), "reason": "try"})));
    let tasks = result(rpc(&url, "", "task.list", json!({})));
    let held = tasks.as_array().map(|ts| ts.iter().any(|t| t["id"] == task.as_str() && t["status"] == "claimed" && t["assignee"] == agent(1).as_str())).unwrap_or(false);
    load.report();
    let max_hook = hook_ms.iter().cloned().fold(0.0, f64::max);
    println!("    the real state-hook while the daemon was down: {:.0} ms at most over {} calls, answer {:?} (empty: Claude Code goes on)", max_hook, hook_ms.len(), answers.iter().find(|a| !a.is_empty()).cloned().unwrap_or_default());
    println!("    restart to first answer: {back_ms} ms");
    let mut ok = check(lock["granted"] == true, "the lock was taken before the crash");
    ok &= check(max_hook < 1000.0 && answers.iter().all(|a| a.is_empty()), "while the daemon is down, the agent's hook answers within a second and lets the edit through");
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
    let exe = std::env::current_exe().unwrap();
    let cdir = dir.join("cloud");
    let cenv = |c: &mut Command| {
        c.env("STATE_DIR", &cdir).env("HOME", &dir).env_remove("DATABASE_URL").env_remove("STATE_URL");
    };
    let mut init = Command::new(&exe);
    init.args(["cloud", "init", "swarm"]);
    cenv(&mut init);
    let _ = init.output();
    let pc = free_port();
    let cloud = || spawn(&["serve", "--cloud"], &[("STATE_DIR", cdir.to_string_lossy().to_string()), ("PORT", pc.to_string()), ("STATE_ADDR", format!("127.0.0.1:{pc}")), ("HOME", dir.to_string_lossy().to_string()), ("STATE_RATE_PER_S", "100000".into())], &dir.join("cloud.log"));
    let mut kill = Kill(vec![cloud()]);
    wait_up(&format!("http://127.0.0.1:{pc}"), "/healthz");
    let mut edges = vec![];
    for e in 0..2 {
        let mut tok = Command::new(&exe);
        tok.args(["cloud", "token", "swarm", &format!("machine{e}"), "operator"]);
        cenv(&mut tok);
        let token = String::from_utf8_lossy(&tok.output().unwrap().stdout).trim().to_string();
        let ep = free_port();
        kill.0.push(spawn(
            &["serve", "--upstream", &format!("http://127.0.0.1:{pc}/w/swarm"), "--token", &token],
            &[("STATE_DIR", dir.join(format!("edge{e}")).to_string_lossy().to_string()), ("STATE_ADDR", format!("127.0.0.1:{ep}")), ("HOME", dir.join(format!("home{e}")).to_string_lossy().to_string())],
            &dir.join(format!("edge{e}.log")),
        ));
        let eu = format!("http://127.0.0.1:{ep}");
        wait_up(&eu, "/v1/health");
        edges.push(eu);
    }
    let e0 = edges[0].clone();
    hook(&e0, 0, &trees[0], "SessionStart", json!({"source": "startup"}));
    let load = Load::new("before");
    let hs = load.run(edges.clone(), &trees, 2);
    std::thread::sleep(Duration::from_secs(15));

    load.set("cloud gone");
    let mut c = kill.0.remove(0);
    let _ = c.kill();
    let _ = c.wait();
    std::thread::sleep(Duration::from_secs(2));
    let t = Instant::now();
    let claim_down = send(&e0, "/v1/rpc", &json!({"method": "claim.acquire", "params": {"agent": agent(0), "resources": ["src/m2.ts"], "cwd": trees[0].to_string_lossy(), "reason": "during the outage"}}).to_string(), "x-state: 1\r\n");
    let claim_ms = t.elapsed().as_millis();
    // a fact only this outage produces: a new file, written and reported through edge 0
    let marker = format!("src/outage-{}.ts", std::process::id());
    std::fs::write(trees[0].join(&marker), "export const outage = 1;\n").unwrap();
    let wrote = hook(&e0, 0, &trees[0], "PostToolUse", json!({"tool_name": "Write", "tool_input": {"file_path": trees[0].join(&marker).to_string_lossy()}, "tool_use_id": "outage"}));
    std::thread::sleep(Duration::from_secs(13));

    kill.0.insert(0, cloud());
    wait_up(&format!("http://127.0.0.1:{pc}"), "/healthz");
    let back = Instant::now();
    load.set("cloud back");
    let mut regained = None;
    while back.elapsed() < Duration::from_secs(60) {
        let r = result(rpc(&e0, "", "claim.acquire", json!({"agent": agent(0), "resources": ["src/m2.ts"], "cwd": trees[0].to_string_lossy(), "reason": "after the outage"})));
        if r["granted"] == true {
            regained = Some(back.elapsed().as_millis());
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    std::thread::sleep(Duration::from_secs(10));
    load.finish(hs);
    std::thread::sleep(Duration::from_secs(3));
    let seen = rusqlite::Connection::open(cdir.join("ws").join("swarm").join("state.db"))
        .and_then(|db| db.query_row("SELECT count(*) FROM events WHERE kind = 'touched' AND body LIKE ?1", [format!("%{marker}%")], |r| r.get::<_, i64>(0)))
        .unwrap_or(-1);
    load.report();
    let refused = match &claim_down {
        Some(Err(e)) => Some(e.clone()),
        Some(Ok(b)) if !b.contains("\"granted\":true") => Some(b.clone()),
        _ => None,
    };
    println!("    a lock asked for while the cloud was gone, answered in {claim_ms} ms: {}", format!("{claim_down:?}").chars().take(240).collect::<String>());
    println!("    cloud back to the first lock granted through an edge: {}", regained.map(|m| format!("{m} ms")).unwrap_or_else(|| "never".into()));
    println!("    the file written during the outage, in the cloud's log: {seen} time(s)");
    let mut ok = check(load.p99_ms("cloud gone") < 10.0 && load.phases.lock().unwrap().get("cloud gone").map(|e| e.failed_open).unwrap_or(1) == 0, "while the cloud is gone, the edges answer every hook, p99 under 10 ms");
    ok &= check(matches!(wrote.1, Some(Ok(_))), "the agent's report of a new file is accepted during the outage");
    ok &= check(refused.is_some(), "a lock is refused with a reason during the outage, not granted");
    ok &= check(regained.map(|m| m < 30_000).unwrap_or(false), "once the cloud is back, locks work again within 30 s");
    ok &= check(seen == 1, "what happened during the outage reaches the cloud exactly once");
    ok &= check(load.errors() == 0, "no hook returned an error");
    ok
}

// ---------------------------------------------------------------- c: an agent vanishes

fn vanish(tmp: &Path) -> bool {
    println!("\nc. An agent holding a lock and a task disappears; another ends its session properly (lease 30 s)");
    let dir = tmp.join("c");
    let trees = trees(&dir, 4);
    let port = free_port();
    let url = format!("http://127.0.0.1:{port}");
    let _kill = Kill(vec![daemon(&dir, port, "30")]);
    wait_up(&url, "/v1/health");
    for i in 0..4 {
        hook(&url, i, &trees[i], "SessionStart", json!({"source": "startup"}));
    }
    let lock = |i: usize, f: &str| result(rpc(&url, "", "claim.acquire", json!({"agent": agent(i), "resources": [f], "cwd": trees[i].to_string_lossy(), "reason": "chaos"})))["granted"] == true;
    let a = lock(0, "src/m1.ts");
    let task = result(rpc(&url, "", "task.create", json!({"kind": "human", "title": "outlive its agent"})))["id"].as_str().unwrap_or("").to_string();
    result(rpc(&url, "", "task.claim", json!({"agent": agent(0), "id": task})));
    let b = lock(2, "src/m2.ts");
    let gone = Instant::now();

    // agent 2 ends its session properly: agent 3 should get its file at once
    hook(&url, 2, &trees[2], "SessionEnd", json!({"reason": "exit"}));
    let t = Instant::now();
    let mut polite = None;
    while t.elapsed() < Duration::from_secs(10) {
        if lock(3, "src/m2.ts") {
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
        if lock_free.is_none() && lock(1, "src/m1.ts") {
            lock_free = Some(gone.elapsed().as_secs_f64());
        }
        if task_open.is_none() {
            let ts = result(rpc(&url, "", "task.list", json!({})));
            if ts.as_array().map(|ts| ts.iter().any(|x| x["id"] == task.as_str() && x["status"] == "open")).unwrap_or(false) {
                task_open = Some(gone.elapsed().as_secs_f64());
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let fmt = |v: Option<f64>| v.map(|s| format!("{s:.0} s")).unwrap_or_else(|| "never".into());
    println!("    ended properly: the next agent had the file after {}", polite.map(|m| format!("{m} ms")).unwrap_or_else(|| "never".into()));
    println!("    vanished: the lock went to the waiting agent after {}, the task back to the backlog after {}", fmt(lock_free), fmt(task_open));
    let mut ok = check(a && b, "both locks were taken");
    ok &= check(polite.map(|m| m < 1000).unwrap_or(false), "a session that ends properly frees its lock at once");
    ok &= check(lock_free.map(|s| s <= 45.0).unwrap_or(false), "a vanished agent's lock frees within the lease and a tick (45 s)");
    ok &= check(task_open.map(|s| s <= 45.0).unwrap_or(false), "a vanished agent's task goes back to the backlog within the lease and a tick (45 s)");
    ok
}

pub fn run(args: &[String]) {
    let only = args.iter().position(|a| a == "--only").and_then(|i| args.get(i + 1)).cloned().unwrap_or_default();
    let tmp = std::env::temp_dir().join(format!("state-chaos-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let mut ok = true;
    if only.is_empty() || only == "a" {
        ok &= crash(&tmp);
    }
    if only.is_empty() || only == "b" {
        ok &= partition(&tmp);
    }
    if only.is_empty() || only == "c" {
        ok &= vanish(&tmp);
    }
    if std::env::var("STATE_SWARM_KEEP").is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    println!("\n{}", if ok { "all checks passed" } else { "some checks FAILED" });
    if !ok {
        std::process::exit(1);
    }
}
