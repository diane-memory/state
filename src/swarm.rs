//! `state bench swarm`: many simulated agents working at once against a real daemon, over the
//! same HTTP path and timeouts as `state-hook`. Each agent has its own worktree of one repository,
//! an area of files it mostly works in, and a share of hot files everyone touches; it reads,
//! edits (sometimes changing an exported contract), runs shell commands (some of which write),
//! commits, takes and releases locks, creates and claims tasks, records decisions and notes, and
//! messages other agents. Agents are paced like real ones (a tool call every few seconds).
//!
//! It answers two questions: does the daemon keep up (hook latency, hooks that would time out and
//! fail open, memory), and how much does State put into each agent's context (notification lines
//! and characters per agent per hour, by kind and severity).
//!
//!   state bench swarm [--agents 100] [--minutes 5] [--pace 4] [--files 400] [--edges 0]
//!                     [--repo DIR] [--url URL] [--setup DIR] [--out report.json]
//!
//! `--edges N` runs a cloud server and N edges (agents spread over them), as machines in a team
//! would. `--setup DIR` only creates the test repository (for mixing in real agents), `--repo`
//! and `--url` use an existing repository and daemon.

use crate::sessions::agent_id;
use crate::rig::{self, git, make_repo, pct, pct_ms, rpc, rss_mb, worktree, Rng, Server, HOT};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Opts {
    agents: usize,
    minutes: f64,
    pace: f64,
    files: usize,
    edges: usize,
    repo: Option<PathBuf>,
    url: Option<String>,
    setup: Option<PathBuf>,
    out: Option<PathBuf>,
}

fn opts(args: &[String]) -> Opts {
    let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let num = |k: &str, d: f64| get(k).and_then(|v| v.parse().ok()).unwrap_or(d);
    Opts {
        agents: num("--agents", 100.0) as usize,
        minutes: num("--minutes", 5.0),
        pace: num("--pace", 4.0),
        files: num("--files", 400.0) as usize,
        edges: num("--edges", 0.0) as usize,
        repo: get("--repo").map(PathBuf::from),
        url: get("--url"),
        setup: get("--setup").map(PathBuf::from),
        out: get("--out").map(PathBuf::from),
    }
}

// ---------------------------------------------------------------- measurements

#[derive(Default)]
struct Stats {
    lat: BTreeMap<String, Vec<u64>>,
    failed_open: u64,
    denied_edits: u64,
    denied_claims: u64,
    granted_claims: u64,
    rpc_errors: u64,
    /// per agent: notification lines seen, by severity, and characters of context added
    lines: Vec<[u64; 3]>,
    chars: Vec<u64>,
    chars_by: BTreeMap<String, u64>,
    /// characters of context by how a line begins
    chars_of: BTreeMap<String, u64>,
    calls: Vec<u64>,
    samples: Vec<String>,
}

/// What the text is made of: news by its mark, the rest by its first words.
fn sort_lines(of: &mut BTreeMap<String, u64>, text: &str) {
    for l in text.lines() {
        let words = if l.trim_start().starts_with("[state]") { 3 } else if l.trim_start().starts_with('[') { 1 } else { 2 };
        let start: Vec<String> = l.split_whitespace().take(words).map(|w| w.chars().filter(|c| !c.is_ascii_digit()).collect()).collect();
        *of.entry(start.join(" ")).or_insert(0) += l.chars().count() as u64 + 1;
    }
}

/// A hook of an agent, and what it brought. `out`: None when it failed open.
fn record(st: &Mutex<Stats>, agent: usize, kind: &str, us: u64, out: Option<&str>) {
    let mut s = st.lock().unwrap();
    s.lat.entry(kind.to_string()).or_default().push(us);
    s.calls[agent] += 1;
    let Some(out) = out else {
        s.failed_open += 1;
        return;
    };
    let Ok(v) = serde_json::from_str::<Value>(out) else { return };
    let said = |k: &str| v["hookSpecificOutput"][k].as_str().unwrap_or("").to_string();
    let context = said("additionalContext") + &said("permissionDecisionReason");
    let chars = context.chars().count() as u64;
    s.chars[agent] += chars;
    *s.chars_by.entry(kind.to_string()).or_insert(0) += chars;
    sort_lines(&mut s.chars_of, &context);
    for l in context.lines().map(str::trim_start) {
        let Some(severity) = ["[act]", "[check]", "[fyi]"].iter().position(|mark| l.starts_with(mark)) else { continue };
        s.lines[agent][severity] += 1;
        if s.samples.len() < 400 {
            s.samples.push(l.chars().take(200).collect());
        }
    }
}

// ---------------------------------------------------------------- one agent

fn session(i: usize) -> String {
    format!("swarm-{i}")
}

struct Agent {
    i: usize,
    session: String,
    id: String,
    wt: PathBuf,
    url: String,
    /// the ordinary files it works in
    area: Vec<usize>,
    agents: usize,
    rng: Rng,
    /// what it holds, and the step after which it lets go
    claims: Vec<(String, usize)>,
    step: usize,
    edits_since_commit: usize,
}

impl Agent {
    fn new(i: usize, o: &Opts, url: &str, wt: &Path) -> Agent {
        let mut rng = Rng(0x9e3779b97f4a7c15 ^ (i as u64 + 1).wrapping_mul(0x2545F4914F6CDD1D));
        let center = rng.below(o.files);
        let area = (0..12).map(|k| (center + k * 3 + rng.below(4)) % o.files).collect();
        Agent { i, session: session(i), id: agent_id("claude", &session(i)), wt: wt.into(), url: url.into(), area, agents: o.agents, rng, claims: vec![], step: 0, edits_since_commit: 0 }
    }

    /// Works until the deadline, a tool call every `pace` seconds or so.
    fn work(mut self, st: &Mutex<Stats>, pace: f64, deadline: Instant) {
        // stagger the starts over the first pace interval
        std::thread::sleep(Duration::from_secs_f64(self.rng.unit() * pace.max(0.01)));
        self.hook(st, "SessionStart", json!({"source": "startup"}));
        self.prompt(st);
        while Instant::now() < deadline {
            self.act(st);
            if self.step % 60 == 0 {
                self.hook(st, "Stop", json!({}));
                self.prompt(st);
            }
            if pace > 0.0 {
                std::thread::sleep(Duration::from_secs_f64(self.rng.gap(pace).min(pace * 6.0)));
            }
        }
        self.hook(st, "Stop", json!({}));
        self.hook(st, "SessionEnd", json!({"reason": "exit"}));
    }

    fn file(&mut self) -> String {
        if self.rng.below(100) < 25 {
            // hot files: everyone reads them, many depend on them
            format!("src/shared/h{}.ts", self.rng.below(HOT).min(self.rng.below(HOT)))
        } else {
            format!("src/m{}.ts", self.area[self.rng.below(self.area.len())])
        }
    }

    fn hook(&self, st: &Mutex<Stats>, event: &str, extra: Value) -> Option<String> {
        let kind = match extra["tool_name"].as_str() {
            Some(tool) => format!("{event}:{tool}"),
            None => event.to_string(),
        };
        let (us, answer) = rig::hook(&self.url, &self.session, &self.wt, event, extra);
        let out = answer.map(|a| if a.status == 200 { a.body } else { String::new() });
        record(st, self.i, &kind, us, out.as_deref());
        out
    }

    fn call(&self, st: &Mutex<Stats>, method: &str, mut params: Value) -> Option<Value> {
        params["agent"] = json!(self.id);
        params["cwd"] = json!(self.wt.to_string_lossy());
        let t = Instant::now();
        let result = rpc(&self.url, method, params);
        let mut s = st.lock().unwrap();
        s.lat.entry(format!("rpc:{method}")).or_default().push(t.elapsed().as_micros() as u64);
        let Some(r) = &result else {
            s.rpc_errors += 1;
            return None;
        };
        let text = if method == "state.sync" { r.to_string() } else { r["notes"].as_str().unwrap_or("").to_string() };
        let chars = text.chars().count() as u64;
        s.chars[self.i] += chars;
        *s.chars_by.entry(format!("rpc:{method}")).or_insert(0) += chars;
        sort_lines(&mut s.chars_of, r["text"].as_str().filter(|_| method == "state.sync").unwrap_or(&text));
        result
    }

    /// Before a tool runs: whether State lets it.
    fn before(&self, st: &Mutex<Stats>, tool: &str, input: &Value) -> bool {
        let out = self.hook(st, "PreToolUse", json!({"tool_name": tool, "tool_input": input, "tool_use_id": self.tool_use()}));
        let denied = out.is_some_and(|o| o.contains("\"deny\""));
        st.lock().unwrap().denied_edits += u64::from(denied);
        !denied
    }

    fn after(&self, st: &Mutex<Stats>, tool: &str, input: &Value, response: Value) {
        self.hook(st, "PostToolUse", json!({"tool_name": tool, "tool_input": input, "tool_response": response, "tool_use_id": self.tool_use()}));
    }

    fn tool_use(&self) -> String {
        format!("tu{}-{}", self.i, self.step)
    }

    /// A shell command; State is asked before it.
    fn shell(&self, st: &Mutex<Stats>, command: &str, response: Value) {
        let input = json!({"command": command});
        if self.before(st, "Bash", &input) {
            self.after(st, "Bash", &input, response);
        }
    }

    fn prompt(&mut self, st: &Mutex<Stats>) {
        let f = self.file();
        let text = format!("Task {}: refactor {} and update its callers, keep the API stable", self.step, f);
        self.hook(st, "UserPromptSubmit", json!({"prompt": text}));
    }

    fn act(&mut self, st: &Mutex<Stats>) {
        self.step += 1;
        // per mille, so that rare actions keep a realistic rate: at a tool call every ~5 s an
        // agent makes ~700 calls an hour, records ~2 decisions and sends ~2 messages
        let r = self.rng.below(1000);
        let path = self.file();
        let abs = self.wt.join(&path).to_string_lossy().to_string();
        match r {
            0..=399 => {
                self.after(st, "Read", &json!({"file_path": abs}), json!({"type": "text"}));
            }
            400..=519 => {
                self.after(st, "Grep", &json!({"pattern": "export function", "path": self.wt.to_string_lossy()}), json!({"numFiles": 12}));
            }
            520..=699 => {
                let input = json!({"file_path": abs, "old_string": "return", "new_string": "return"});
                if self.before(st, "Edit", &input) {
                    let contract = self.rng.below(100) < 12;
                    self.edit(&path, contract);
                    self.after(st, "Edit", &input, json!({"filePath": abs}));
                }
            }
            700..=829 => {
                let failed = self.rng.below(10) == 0;
                // (one of a few tests that fail for many, as in a swarm on one repository)
                let n = self.rng.below(40);
                let out = if failed { format!("FAIL src/area{}/t{n}.test.ts\n  ● Cart {n} › totals the order of area {n}\n\n    TypeError: cannot read price_total_{n}\n\n      at src/area{}/t{n}.test.ts:12:5\n\nTests:       1 failed, 41 passed, 42 total", n % 8, n % 8) } else { "Tests:       42 passed, 42 total".into() };
                self.shell(st, "npm test -- --silent", json!({"stdout": out, "stderr": "", "exit_code": failed as u8}));
                if failed && self.rng.below(8) == 0 {
                    self.call(st, "memory.remember", json!({"title": format!("Cart {n} › totals the order of area {n} fails without a warm cache"), "body": "Load the prices first."}));
                }
            }
            830..=859 => {
                let input = json!({"command": format!("sed -i 's/x + /x +  /' {path}")});
                if self.before(st, "Bash", &input) {
                    self.edit(&path, false);
                    self.after(st, "Bash", &input, json!({"stdout": "", "exit_code": 0}));
                }
            }
            860..=884 => {
                let todos: Vec<Value> = (0..4).map(|k| json!({"content": format!("step {k} of task {}", self.step / 40), "status": if k == 0 { "in_progress" } else { "pending" }})).collect();
                self.after(st, "TodoWrite", &json!({"todos": todos}), json!({}));
            }
            885..=899 => {
                // lock a file before a larger change, like a careful agent
                let answer = self.call(st, "claim.acquire", json!({"resources": [path], "mode": "exclusive", "reason": "larger change"}));
                if answer.is_some_and(|v| v["granted"] == true) {
                    st.lock().unwrap().granted_claims += 1;
                    let until = self.step + 10 + self.rng.below(30);
                    self.claims.push((path, until));
                } else {
                    st.lock().unwrap().denied_claims += 1;
                }
            }
            900..=929 => {
                if self.edits_since_commit > 0 {
                    git(&self.wt, &["add", "-A"]);
                    git(&self.wt, &["commit", "-qm", &format!("agent {} step {}", self.i, self.step)]);
                    self.edits_since_commit = 0;
                    self.shell(st, "git commit -am 'work'", json!({"stdout": "1 file changed", "exit_code": 0}));
                }
            }
            930..=939 => {
                if self.rng.below(3) == 0 {
                    self.call(st, "task.create", json!({"title": format!("follow-up from agent {} step {}", self.i, self.step), "resources": [path]}));
                } else if let Some(t) = self.call(st, "task.list", json!({"status": "open"})).and_then(|v| v.as_array().and_then(|a| a.first().cloned())) {
                    let id = t["id"].as_str().unwrap_or("").to_string();
                    if self.call(st, "task.claim", json!({"id": id})).is_some_and(|v| v["claimed"] == true) {
                        self.call(st, "task.update", json!({"id": id, "status": "done", "note": "done"}));
                    }
                }
            }
            940..=942 => {
                self.call(st, "decision.record", json!({"title": format!("Keep {} pure", path), "rationale": "callers rely on it", "resources": [path]}));
            }
            943..=945 => {
                self.call(st, "memory.remember", json!({"title": format!("{} needs a warm cache", path), "body": "found while testing", "resources": [path]}));
            }
            946..=969 => {
                // state_sync at the start of a task and before risky edits
                self.call(st, "state.sync", json!({}));
            }
            970..=972 => {
                // mostly direct messages, sometimes to everyone
                let to = if self.rng.below(10) == 0 { "all".to_string() } else { agent_id("claude", &session(self.rng.below(self.agents))) };
                self.call(st, "note.send", json!({"to": to, "text": format!("heads up: I am changing {path}"), "from": self.id}));
            }
            _ => {
                self.after(st, "Glob", &json!({"pattern": "src/**/*.ts"}), json!({"numFiles": 400}));
            }
        }
        // release locks whose work is done
        let now = self.step;
        let done: Vec<String> = self.claims.iter().filter(|(_, u)| *u <= now).map(|(r, _)| r.clone()).collect();
        if !done.is_empty() {
            self.claims.retain(|(_, u)| *u > now);
            for r in done {
                self.call(st, "claim.release", json!({"resources": [r]}));
            }
        }
    }

    fn edit(&mut self, rel: &str, contract: bool) {
        let p = self.wt.join(rel);
        let Ok(old) = std::fs::read_to_string(&p) else { return };
        let new = if contract {
            // a breaking change: a new required field or a changed signature
            if old.contains("id: string;") {
                old.replacen("id: string;", &format!("id: string; v{}: number;", self.step), 1)
            } else {
                old.replacen("(x: number)", &format!("(x: number, y{}: number)", self.step), 1)
            }
        } else {
            format!("{old}// agent {} step {}\n", self.i, self.step)
        };
        let _ = std::fs::write(&p, new);
        self.edits_since_commit += 1;
    }
}

// ---------------------------------------------------------------- the whole run

/// The servers of this run, the one everything is decided on first, and the addresses the agents'
/// hooks go to, spread over the agents in turn.
fn start(o: &Opts, tmp: &Path) -> (Vec<Server>, Vec<String>) {
    if let Some(url) = &o.url {
        return (vec![], vec![url.clone()]);
    }
    if o.edges == 0 {
        let daemon = Server::daemon(tmp, rig::free_port(), &[]);
        let url = daemon.url.clone();
        return (vec![daemon], vec![url]);
    }
    let mut servers = vec![Server::cloud(tmp, rig::free_port())];
    for n in 0..o.edges {
        servers.push(Server::edge(tmp, &servers[0], n));
    }
    let urls = servers[1..].iter().map(|s| s.url.clone()).collect();
    (servers, urls)
}

/// What the log says State told agents.
#[derive(Default)]
struct Told {
    events: i64,
    kinds: BTreeMap<String, u64>,
    severities: BTreeMap<String, u64>,
    conflicts: BTreeMap<String, u64>,
}

fn told(data: &Path) -> Told {
    let mut t = Told::default();
    let Ok(mut log) = crate::store::Log::open(data) else { return t };
    t.events = log.count();
    let mut after = 0;
    while let Ok(batch) = log.events_after(after, 5000) {
        if batch.is_empty() {
            break;
        }
        for e in &batch {
            after = after.max(e.seq);
            match &e.body {
                crate::model::Body::Notified { n } if n.kind != "withdrawn" => {
                    *t.kinds.entry(n.kind.clone()).or_insert(0) += 1;
                    *t.severities.entry(n.severity.clone()).or_insert(0) += 1;
                }
                crate::model::Body::ConflictOpened { conflict } => *t.conflicts.entry(conflict.kind.clone()).or_insert(0) += 1,
                _ => {}
            }
        }
    }
    t
}

/// How the servers fared.
struct Servers {
    rss: u64,
    edge_rss: Vec<u64>,
    metrics: Value,
    told: Told,
}

pub fn run(args: &[String]) {
    let o = opts(args);
    if let Some(dir) = &o.setup {
        make_repo(dir, o.files);
        println!("test repository in {}", dir.display());
        return;
    }
    let tmp = rig::temp("swarm");
    let repo = o.repo.clone().unwrap_or_else(|| tmp.join("repo"));
    if o.repo.is_none() {
        make_repo(&repo, o.files);
    }
    // beside the repository: real agents (tools/swarm-mixed.sh) work there too
    let wts = repo.with_file_name(format!("{}-swarm-wt", repo.file_name().unwrap().to_string_lossy()));
    std::fs::create_dir_all(&wts).unwrap();
    let t = Instant::now();
    let trees: Vec<PathBuf> = (0..o.agents).map(|i| worktree(&repo, &wts, i)).collect();
    let against = if o.url.is_some() { "an existing daemon".to_string() } else if o.edges > 0 { format!("a cloud server and {} edges", o.edges) } else { "one local daemon".to_string() };
    println!("swarm: {} agents, {} worktrees ready in {:?}, {} files, a tool call every ~{}s each, {} min, against {against}", o.agents, trees.len(), t.elapsed(), o.files + HOT, o.pace, o.minutes);

    let (servers, urls) = start(&o, &tmp);
    let started = Instant::now();
    let (mut stats, peak) = work(&o, &trees, &urls, servers.first().map(Server::pid));
    let secs = started.elapsed().as_secs_f64();
    // let edges drain their outboxes before reading what happened
    std::thread::sleep(Duration::from_secs(if o.edges > 0 { 5 } else { 1 }));
    let metrics = rpc(&urls[0], "metrics", json!({})).unwrap_or(Value::Null);
    let rss: Vec<u64> = servers.iter().map(|s| rss_mb(s.pid())).collect();
    drop(servers);
    let told = match (&o.url, o.edges) {
        (Some(_), _) => Told::default(),
        (None, 0) => told(&tmp.join("daemon")),
        (None, _) => told(&rig::cloud_data(&tmp)),
    };
    let servers = Servers { rss: rss.first().copied().unwrap_or(0).max(peak), edge_rss: rss.into_iter().skip(1).collect(), metrics, told };

    let report = report(&o, &mut stats, &servers, secs);
    if let Some(out) = &o.out {
        let _ = std::fs::write(out, serde_json::to_string_pretty(&report).unwrap());
        println!("report: {}", out.display());
    }
    // (a repository of the person's own keeps its worktrees; the others are in `tmp`)
    rig::remove(&tmp);
}

/// All agents at work until the time is up: what they measured, and the most memory the first
/// server held meanwhile.
fn work(o: &Opts, trees: &[PathBuf], urls: &[String], server: Option<u32>) -> (Stats, u64) {
    let st = Mutex::new(Stats { lines: vec![[0; 3]; o.agents], chars: vec![0; o.agents], calls: vec![0; o.agents], ..Default::default() });
    let peak = AtomicU64::new(0);
    let deadline = Instant::now() + Duration::from_secs_f64(o.minutes * 60.0);
    std::thread::scope(|s| {
        for (i, wt) in trees.iter().enumerate() {
            let (agent, st) = (Agent::new(i, o, &urls[i % urls.len()], wt), &st);
            s.spawn(move || agent.work(st, o.pace, deadline));
        }
        while let Some(pid) = server.filter(|_| Instant::now() < deadline) {
            peak.fetch_max(rss_mb(pid), Relaxed);
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    (st.into_inner().unwrap(), peak.into_inner())
}

/// Prints what was measured, and gives it as JSON.
fn report(o: &Opts, s: &mut Stats, servers: &Servers, secs: f64) -> Value {
    let hours = secs / 3600.0;
    let total_calls: u64 = s.calls.iter().sum();
    let mut all: Vec<u64> = s.lat.values().flatten().copied().collect();
    println!("\nran {:.1} min: {} hook and RPC calls ({:.0}/s), {} failed open (would time out), {} RPC errors", secs / 60.0, all.len(), all.len() as f64 / secs, s.failed_open, s.rpc_errors);
    println!("latency, all calls: p50 {:.2} ms, p99 {:.2} ms, max {:.1} ms", pct_ms(&mut all, 0.5), pct_ms(&mut all, 0.99), pct_ms(&mut all, 1.0));
    let mut lat_json = serde_json::Map::new();
    println!("{:<28} {:>7} {:>9} {:>9} {:>9}", "call", "n", "p50 ms", "p99 ms", "max ms");
    for (k, v) in &mut s.lat {
        let (p50, p99, max) = (pct_ms(v, 0.5), pct_ms(v, 0.99), pct_ms(v, 1.0));
        println!("{k:<28} {:>7} {p50:>9.2} {p99:>9.2} {max:>9.1}", v.len());
        lat_json.insert(k.clone(), json!({"n": v.len(), "p50_ms": p50, "p99_ms": p99, "max_ms": max}));
    }
    // what each agent got: lines and characters per agent-hour
    let per_hour = |x: u64| x as f64 / hours;
    let mut lines: Vec<u64> = s.lines.iter().map(|l| l.iter().sum()).collect();
    let mut chars = s.chars.clone();
    let [act, check, fyi] = [0, 1, 2].map(|i| s.lines.iter().map(|l| l[i]).sum::<u64>());
    let n = o.agents as f64;
    println!(
        "\nper agent per hour: {:.0} tool calls; {:.1} notification lines (median {:.1}, max {:.1}): {:.1} [act], {:.1} [check], {:.1} [fyi]",
        per_hour(total_calls) / n,
        per_hour(lines.iter().sum()) / n,
        per_hour(pct(&mut lines, 0.5)),
        per_hour(pct(&mut lines, 1.0)),
        per_hour(act) / n,
        per_hour(check) / n,
        per_hour(fyi) / n
    );
    println!(
        "context State added per agent per hour: {:.0} chars (~{:.0} tokens), median {:.0}, max {:.0} chars",
        per_hour(chars.iter().sum()) / n,
        per_hour(chars.iter().sum()) / n / 4.0,
        per_hour(pct(&mut chars, 0.5)),
        per_hour(pct(&mut chars, 1.0))
    );
    let largest = |of: &BTreeMap<String, u64>| {
        let mut of: Vec<(String, u64)> = of.iter().map(|(k, v)| (k.clone(), *v)).collect();
        of.sort_by_key(|x| std::cmp::Reverse(x.1));
        of
    };
    let share = |chars: u64| chars as f64 * 100.0 / s.chars_by.values().sum::<u64>().max(1) as f64;
    println!("  where it comes from: {}", largest(&s.chars_by).iter().take(6).map(|(k, v)| format!("{k} {:.0}%", share(*v))).collect::<Vec<_>>().join(", "));
    println!("  what it says: {}", largest(&s.chars_of).iter().take(12).map(|(k, v)| format!("{k:?} {:.0}%", share(*v))).collect::<Vec<_>>().join(", "));
    println!("edits refused by locks: {}; claims granted {}, refused {}", s.denied_edits, s.granted_claims, s.denied_claims);
    let Servers { rss, edge_rss, metrics, told } = servers;
    if told.events > 0 {
        println!("log: {} events; notifications by kind {:?}; by severity {:?}; conflicts opened {:?}", told.events, told.kinds, told.severities, told.conflicts);
    }
    println!("daemon memory peak: {rss} MB{}", if edge_rss.is_empty() { String::new() } else { format!(" (cloud); edges now {edge_rss:?} MB") });
    if !metrics.is_null() {
        println!("daemon metrics: hooks {}, events {}, derived {}, coalesced {}, delivered {}", metrics["hooks"], metrics["events_total"], metrics["derived"], metrics["coalesced"], metrics["delivered"]);
    }
    let mut shapes: BTreeMap<String, u64> = BTreeMap::new();
    for l in &s.samples {
        *shapes.entry(l.chars().filter(|c| !c.is_ascii_digit()).take(70).collect()).or_insert(0) += 1;
    }
    println!("\nmost frequent notification shapes (of {} sampled):", s.samples.len());
    for (l, c) in largest(&shapes).iter().take(12) {
        println!("  {c:>4} × {l}");
    }
    json!({
        "agents": o.agents, "minutes": secs / 60.0, "pace_s": o.pace, "files": o.files + HOT, "edges": o.edges,
        "calls": all.len(), "failed_open": s.failed_open, "rpc_errors": s.rpc_errors,
        "latency": lat_json,
        "per_agent_hour": {"tool_calls": per_hour(total_calls) / n, "lines": per_hour(lines.iter().sum()) / n, "act": per_hour(act) / n, "check": per_hour(check) / n, "fyi": per_hour(fyi) / n, "chars": per_hour(chars.iter().sum()) / n},
        "denied_edits": s.denied_edits, "claims_granted": s.granted_claims, "claims_refused": s.denied_claims,
        "events": told.events, "notified_by_kind": told.kinds, "notified_by_severity": told.severities, "conflicts": told.conflicts,
        "daemon_rss_mb": rss, "edge_rss_mb": edge_rss, "metrics": metrics,
        "samples": s.samples,
    })
}
