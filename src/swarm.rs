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

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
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

// ---------------------------------------------------------------- tiny rng

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn unit(&mut self) -> f64 {
        (self.next() % 1_000_000) as f64 / 1_000_000.0
    }
    /// exponential with this mean: the gaps between a real agent's tool calls
    fn gap(&mut self, mean: f64) -> f64 {
        -mean * (1.0 - self.unit()).max(1e-9).ln()
    }
}

// ---------------------------------------------------------------- the repository

const HOT: usize = 12;

fn git(dir: &Path, args: &[&str]) -> bool {
    Command::new("git").arg("-C").arg(dir).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

/// A TypeScript service: a few hot shared modules (types, the API client, routes) that many
/// files import, and many ordinary modules with a web of imports between them.
pub fn make_repo(dir: &Path, files: usize) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("src/shared")).unwrap();
    let mut seed = Rng(0x5eed);
    for h in 0..HOT {
        let body = match h {
            0 => "export interface User { id: string; email: string; }\nexport interface Order { id: string; userId: string; total: number; }\n".to_string(),
            1 => "import { User } from './h0';\nexport async function getUser(id: string): Promise<User> { return fetch('/api/users/' + id).then(r => r.json()); }\n".to_string(),
            2 => "import { Router } from 'express';\nexport const router = Router();\nrouter.get('/api/users/:id', (req, res) => res.json({}));\nrouter.post('/api/orders', (req, res) => res.json({}));\n".to_string(),
            _ => format!("export function shared{h}(x: number): number {{ return x * {h}; }}\nexport const LIMIT_{h} = {h}0;\n"),
        };
        std::fs::write(dir.join(format!("src/shared/h{h}.ts")), body).unwrap();
    }
    for i in 0..files {
        let a = seed.below(files);
        let h = seed.below(HOT);
        let call = if i % 9 == 0 { "fetch('/api/orders', { method: 'POST' });\n" } else { "" };
        std::fs::write(
            dir.join(format!("src/m{i}.ts")),
            format!("import {{ f{a} }} from './m{a}';\nimport * as hot from './shared/h{h}';\nexport interface T{i} {{ id: string; }}\nexport function f{i}(x: number): number {{ return x + {i}; }}\n{call}"),
        )
        .unwrap();
    }
    std::fs::write(dir.join("README.md"), "# swarm test service\n").unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["add", "."]);
    git(dir, &["-c", "user.email=s@s", "-c", "user.name=swarm", "commit", "-qm", "init"]);
}

pub(crate) fn worktree(repo: &Path, root: &Path, i: usize) -> PathBuf {
    let p = root.join(format!("wt{i}"));
    if !p.exists() {
        git(repo, &["worktree", "add", "-q", p.to_str().unwrap(), "-b", &format!("agent{i}")]);
    }
    std::fs::canonicalize(&p).unwrap()
}

// ---------------------------------------------------------------- HTTP, as state-hook does it

fn split_url(url: &str) -> (String, String) {
    let rest = url.trim_start_matches("http://");
    match rest.split_once('/') {
        Some((h, p)) => (h.to_string(), format!("/{p}")),
        None => (rest.to_string(), String::new()),
    }
}

/// POST with state-hook's timeouts: 300 ms to connect, 1.5 s for the answer. `None` = the hook
/// would have failed open (the agent goes on without State).
pub(crate) fn post(url: &str, path: &str, body: &str, headers: &str) -> Option<String> {
    let (hostport, prefix) = split_url(url);
    let addr = hostport.to_socket_addrs().ok()?.next()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    let head = format!("POST {prefix}{path} HTTP/1.1\r\nHost: {hostport}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    s.write_all(head.as_bytes()).ok()?;
    s.write_all(body.as_bytes()).ok()?;
    let mut out = Vec::new();
    s.read_to_end(&mut out).ok()?;
    let text = String::from_utf8_lossy(&out).to_string();
    let (head, body) = text.split_once("\r\n\r\n")?;
    if !head.starts_with("HTTP/1.1 2") {
        return Some(String::new());
    }
    Some(body.to_string())
}

pub(crate) fn rpc(url: &str, token: &str, method: &str, params: Value) -> Option<Value> {
    let auth = if token.is_empty() { String::new() } else { format!("Authorization: Bearer {token}\r\n") };
    let out = post(url, "/v1/rpc", &json!({"method": method, "params": params}).to_string(), &format!("x-state: 1\r\n{auth}"))?;
    serde_json::from_str::<Value>(&out).ok()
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

fn record(st: &Mutex<Stats>, agent: usize, kind: &str, us: u64, out: Option<&str>) {
    let mut s = st.lock().unwrap();
    s.lat.entry(kind.to_string()).or_default().push(us);
    s.calls[agent] += 1;
    let Some(out) = out else {
        s.failed_open += 1;
        return;
    };
    let ctx = serde_json::from_str::<Value>(out).ok().and_then(|v| {
        let h = &v["hookSpecificOutput"];
        let c = h["additionalContext"].as_str().map(|x| x.to_string()).unwrap_or_default();
        let r = h["permissionDecisionReason"].as_str().map(|x| x.to_string()).unwrap_or_default();
        Some(format!("{c}{r}"))
    });
    if let Some(c) = ctx {
        s.chars[agent] += c.chars().count() as u64;
        *s.chars_by.entry(kind.to_string()).or_insert(0) += c.chars().count() as u64;
        sort_lines(&mut s.chars_of, &c);
        for l in c.lines() {
            let l = l.trim_start();
            let i = if l.starts_with("[act]") {
                0
            } else if l.starts_with("[check]") {
                1
            } else if l.starts_with("[fyi]") {
                2
            } else {
                continue;
            };
            s.lines[agent][i] += 1;
            if s.samples.len() < 400 {
                s.samples.push(l.chars().take(200).collect());
            }
        }
    }
}

pub(crate) fn pct(v: &mut [u64], p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p).round() as usize]
}

// ---------------------------------------------------------------- one agent

struct Agent {
    i: usize,
    session: String,
    id: String,
    wt: PathBuf,
    url: String,
    token: String,
    area: Vec<usize>,
    agents: usize,
    rng: Rng,
    claims: Vec<(String, usize)>,
    step: usize,
    edits_since_commit: usize,
}

impl Agent {
    fn file(&mut self) -> String {
        if self.rng.below(100) < 25 {
            // hot files: everyone reads them, many depend on them
            format!("src/shared/h{}.ts", self.rng.below(HOT).min(self.rng.below(HOT)))
        } else {
            format!("src/m{}.ts", self.area[self.rng.below(self.area.len())])
        }
    }

    fn hook(&self, st: &Mutex<Stats>, event: &str, extra: Value) -> Option<String> {
        let mut p = json!({"hook_event_name": event, "session_id": self.session, "cwd": self.wt.to_string_lossy(), "transcript_path": ""});
        if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                o.insert(k.clone(), v.clone());
            }
        }
        let auth = if self.token.is_empty() { String::new() } else { format!("Authorization: Bearer {}\r\n", self.token) };
        let t = Instant::now();
        let out = post(&self.url, "/v1/hook/claude", &p.to_string(), &auth);
        let kind = match event {
            "PreToolUse" | "PostToolUse" => format!("{event}:{}", p["tool_name"].as_str().unwrap_or("")),
            e => e.to_string(),
        };
        record(st, self.i, &kind, t.elapsed().as_micros() as u64, out.as_deref());
        out
    }

    fn call(&self, st: &Mutex<Stats>, method: &str, mut params: Value) -> Option<Value> {
        params["agent"] = json!(self.id);
        params["cwd"] = json!(self.wt.to_string_lossy());
        let t = Instant::now();
        let out = rpc(&self.url, &self.token, method, params);
        let mut s = st.lock().unwrap();
        s.lat.entry(format!("rpc:{method}")).or_default().push(t.elapsed().as_micros() as u64);
        if out.as_ref().map(|v| v["ok"] != json!(true)).unwrap_or(true) {
            s.rpc_errors += 1;
        }
        if let Some(r) = out.as_ref().map(|v| &v["result"]) {
            let text = if method == "state.sync" { r.to_string() } else { r["notes"].as_str().unwrap_or("").to_string() };
            s.chars[self.i] += text.chars().count() as u64;
            *s.chars_by.entry(format!("rpc:{method}")).or_insert(0) += text.chars().count() as u64;
            sort_lines(&mut s.chars_of, r["text"].as_str().filter(|_| method == "state.sync").unwrap_or(&text));
        }
        out.map(|v| v["result"].clone())
    }

    fn tool(&mut self, st: &Mutex<Stats>, name: &str, input: Value, response: Value, pre: bool) -> bool {
        let tu = format!("tu{}-{}", self.i, self.step);
        if pre {
            let out = self.hook(st, "PreToolUse", json!({"tool_name": name, "tool_input": input, "tool_use_id": tu}));
            if out.map(|o| o.contains("\"deny\"")).unwrap_or(false) {
                st.lock().unwrap().denied_edits += 1;
                return false;
            }
        }
        self.hook(st, "PostToolUse", json!({"tool_name": name, "tool_input": input, "tool_response": response, "tool_use_id": tu}));
        true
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
                self.tool(st, "Read", json!({"file_path": abs}), json!({"type": "text"}), false);
            }
            400..=519 => {
                self.tool(st, "Grep", json!({"pattern": "export function", "path": self.wt.to_string_lossy()}), json!({"numFiles": 12}), false);
            }
            520..=699 => {
                let input = json!({"file_path": abs, "old_string": "return", "new_string": "return"});
                if self.tool_pre(st, "Edit", &input) {
                    let contract = self.rng.below(100) < 12;
                    self.edit(&path, contract);
                    self.hook(st, "PostToolUse", json!({"tool_name": "Edit", "tool_input": input, "tool_response": {"filePath": abs}, "tool_use_id": format!("tu{}-{}", self.i, self.step)}));
                }
            }
            700..=829 => {
                let code = if self.rng.below(10) == 0 { 1 } else { 0 };
                self.tool(st, "Bash", json!({"command": "npm test -- --silent"}), json!({"stdout": "ok", "stderr": "", "exit_code": code}), true);
            }
            830..=859 => {
                let cmd = format!("sed -i 's/x + /x +  /' {path}");
                if self.tool_pre(st, "Bash", &json!({"command": cmd})) {
                    self.edit(&path, false);
                    self.hook(st, "PostToolUse", json!({"tool_name": "Bash", "tool_input": {"command": cmd}, "tool_response": {"stdout": "", "exit_code": 0}, "tool_use_id": format!("tu{}-{}", self.i, self.step)}));
                }
            }
            860..=884 => {
                let todos: Vec<Value> = (0..4).map(|k| json!({"content": format!("step {k} of task {}", self.step / 40), "status": if k == 0 { "in_progress" } else { "pending" }})).collect();
                self.tool(st, "TodoWrite", json!({"todos": todos}), json!({}), false);
            }
            885..=899 => {
                // lock a file before a larger change, like a careful agent
                let res = path.clone();
                let out = self.call(st, "claim.acquire", json!({"resources": [res], "mode": "exclusive", "reason": "larger change"}));
                let granted = out.as_ref().map(|v| v["granted"] == json!(true)).unwrap_or(false);
                let mut s = st.lock().unwrap();
                if granted {
                    s.granted_claims += 1;
                    drop(s);
                    let until = self.step + 10 + self.rng.below(30);
                    self.claims.push((path, until));
                } else {
                    s.denied_claims += 1;
                }
            }
            900..=929 => {
                if self.edits_since_commit > 0 {
                    git(&self.wt, &["add", "-A"]);
                    git(&self.wt, &["-c", "user.email=s@s", "-c", "user.name=swarm", "commit", "-qm", &format!("agent {} step {}", self.i, self.step)]);
                    self.edits_since_commit = 0;
                    self.tool(st, "Bash", json!({"command": "git commit -am 'work'"}), json!({"stdout": "1 file changed", "exit_code": 0}), true);
                }
            }
            930..=939 => {
                if self.rng.below(3) == 0 {
                    self.call(st, "task.create", json!({"title": format!("follow-up from agent {} step {}", self.i, self.step), "resources": [path]}));
                } else if let Some(t) = self.call(st, "task.list", json!({"status": "open"})).and_then(|v| v.as_array().and_then(|a| a.first().cloned())) {
                    let id = t["id"].as_str().unwrap_or("").to_string();
                    if self.call(st, "task.claim", json!({"id": id})).map(|v| v["claimed"] == json!(true)).unwrap_or(false) {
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
                let to = if self.rng.below(10) == 0 { "all".to_string() } else { format!("{}", self.rng.below(1_000_000)) };
                let to = if to == "all" { to } else { self.peer(&to) };
                self.call(st, "note.send", json!({"to": to, "text": format!("heads up: I am changing {path}"), "from": self.id}));
            }
            _ => {
                self.tool(st, "Glob", json!({"pattern": "src/**/*.ts"}), json!({"numFiles": 400}), false);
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

    fn peer(&self, seed: &str) -> String {
        let n: usize = seed.parse().unwrap_or(0);
        crate::hooks::agent_id("claude", &format!("swarm-{}", n % self.agents.max(1)))
    }

    fn tool_pre(&mut self, st: &Mutex<Stats>, name: &str, input: &Value) -> bool {
        let out = self.hook(st, "PreToolUse", json!({"tool_name": name, "tool_input": input, "tool_use_id": format!("tu{}-{}", self.i, self.step)}));
        if out.map(|o| o.contains("\"deny\"")).unwrap_or(false) {
            st.lock().unwrap().denied_edits += 1;
            return false;
        }
        true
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

// ---------------------------------------------------------------- daemons

struct Daemons {
    children: Vec<Child>,
    /// per agent: the URL its hooks go to, and the token
    urls: Vec<(String, String)>,
}

impl Drop for Daemons {
    fn drop(&mut self) {
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

pub(crate) fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

pub(crate) fn wait_up(url: &str, path: &str) {
    for _ in 0..200 {
        let (hp, prefix) = split_url(url);
        if let Ok(mut s) = TcpStream::connect(&hp) {
            let _ = s.write_all(format!("GET {prefix}{path} HTTP/1.1\r\nHost: {hp}\r\nConnection: close\r\n\r\n").as_bytes());
            let mut b = String::new();
            let _ = s.read_to_string(&mut b);
            if b.starts_with("HTTP/1.1 200") {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("daemon at {url} did not come up");
}

pub(crate) fn spawn(args: &[&str], envs: &[(&str, String)], log: &Path) -> Child {
    let exe = std::env::current_exe().unwrap();
    let mut c = Command::new(exe);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(std::fs::File::create(log).unwrap());
    c.env_remove("STATE_URL").env_remove("STATE_TOKEN");
    for (k, v) in envs {
        c.env(k, v);
    }
    c.spawn().unwrap()
}

fn start(o: &Opts, tmp: &Path, agents: usize) -> Daemons {
    if let Some(u) = &o.url {
        return Daemons { children: vec![], urls: vec![(u.clone(), String::new()); agents] };
    }
    if o.edges == 0 {
        let port = free_port();
        let dir = tmp.join("daemon");
        let url = format!("http://127.0.0.1:{port}");
        let c = spawn(&["serve"], &[("STATE_DIR", dir.to_string_lossy().to_string()), ("STATE_ADDR", format!("127.0.0.1:{port}")), ("HOME", tmp.to_string_lossy().to_string())], &tmp.join("daemon.log"));
        // owned before waiting: if it never comes up, dropping it stops the process
        let d = Daemons { children: vec![c], urls: vec![(url.clone(), String::new()); agents] };
        wait_up(&url, "/v1/health");
        return d;
    }
    // a cloud server and N edges, as a team's machines
    let cdir = tmp.join("cloud");
    let exe = std::env::current_exe().unwrap();
    let cenv = |c: &mut Command| {
        c.env("STATE_DIR", &cdir).env("HOME", tmp).env_remove("DATABASE_URL").env_remove("STATE_URL");
    };
    let mut init = Command::new(&exe);
    init.args(["cloud", "init", "swarm"]);
    cenv(&mut init);
    let _ = init.output();
    let port = free_port();
    let cloud = spawn(&["serve", "--cloud"], &[("STATE_DIR", cdir.to_string_lossy().to_string()), ("PORT", port.to_string()), ("STATE_ADDR", format!("127.0.0.1:{port}")), ("HOME", tmp.to_string_lossy().to_string()), ("STATE_RATE_PER_S", "100000".into())], &tmp.join("cloud.log"));
    let curl = format!("http://127.0.0.1:{port}/w/swarm");
    let mut d = Daemons { children: vec![cloud], urls: vec![] };
    wait_up(&format!("http://127.0.0.1:{port}"), "/healthz");
    let mut edge_urls = Vec::new();
    for e in 0..o.edges {
        let mut tok = Command::new(&exe);
        tok.args(["cloud", "token", "swarm", &format!("machine{e}"), "operator"]);
        cenv(&mut tok);
        let out = String::from_utf8_lossy(&tok.output().unwrap().stdout).to_string();
        let token = out.trim().to_string();
        assert!(!token.is_empty(), "could not create an edge token");
        let ep = free_port();
        let edir = tmp.join(format!("edge{e}"));
        let c = spawn(
            &["serve", "--upstream", &curl, "--token", &token],
            &[("STATE_DIR", edir.to_string_lossy().to_string()), ("STATE_ADDR", format!("127.0.0.1:{ep}")), ("HOME", tmp.join(format!("home{e}")).to_string_lossy().to_string())],
            &tmp.join(format!("edge{e}.log")),
        );
        let eu = format!("http://127.0.0.1:{ep}");
        d.children.push(c);
        wait_up(&eu, "/v1/health");
        edge_urls.push(eu);
    }
    d.urls = (0..agents).map(|i| (edge_urls[i % edge_urls.len()].clone(), String::new())).collect();
    d
}

pub(crate) fn rss_mb(pid: u32) -> u64 {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok()))
        .map(|kb| kb / 1024)
        .or_else(|| {
            let o = Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output().ok()?;
            String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok().map(|kb| kb / 1024)
        })
        .unwrap_or(0)
}

/// What the log says State told agents, by kind and severity.
fn notified(dir: &Path) -> (BTreeMap<String, u64>, BTreeMap<String, u64>, BTreeMap<String, u64>, i64) {
    let (mut kinds, mut sev, mut conflicts) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let Ok(mut log) = crate::store::Log::open(dir) else { return (kinds, sev, conflicts, 0) };
    let total = log.count();
    let mut after = 0;
    while let Ok(batch) = log.events_after(after, 5000) {
        if batch.is_empty() {
            break;
        }
        for e in &batch {
            after = after.max(e.seq);
            match &e.body {
                crate::model::Body::Notified { n } if n.kind != "withdrawn" => {
                    *kinds.entry(n.kind.clone()).or_insert(0) += 1;
                    *sev.entry(n.severity.clone()).or_insert(0) += 1;
                }
                crate::model::Body::ConflictOpened { conflict } => *conflicts.entry(conflict.kind.clone()).or_insert(0) += 1,
                _ => {}
            }
        }
    }
    (kinds, sev, conflicts, total)
}

pub fn run(args: &[String]) {
    let o = opts(args);
    if let Some(dir) = &o.setup {
        make_repo(dir, o.files);
        println!("test repository in {}", dir.display());
        return;
    }
    let tmp = std::env::temp_dir().join(format!("state-swarm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let repo = o.repo.clone().unwrap_or_else(|| tmp.join("repo"));
    if o.repo.is_none() {
        make_repo(&repo, o.files);
    }
    let wts = repo.parent().unwrap().join(format!("{}-swarm-wt", repo.file_name().unwrap().to_string_lossy()));
    std::fs::create_dir_all(&wts).unwrap();
    let t = Instant::now();
    let trees: Vec<PathBuf> = (0..o.agents).map(|i| worktree(&repo, &wts, i)).collect();
    let mode = if o.url.is_some() { "an existing daemon".to_string() } else if o.edges > 0 { format!("a cloud server and {} edges", o.edges) } else { "one local daemon".to_string() };
    println!("swarm: {} agents, {} worktrees ready in {:?}, {} files, a tool call every ~{}s each, {} min, against {mode}", o.agents, trees.len(), t.elapsed(), o.files + HOT, o.pace, o.minutes);
    let d = start(&o, &tmp, o.agents);
    let st = Arc::new(Mutex::new(Stats { lines: vec![[0; 3]; o.agents], chars: vec![0; o.agents], calls: vec![0; o.agents], ..Default::default() }));
    let deadline = Instant::now() + Duration::from_secs_f64(o.minutes * 60.0);
    let started = Instant::now();
    let pid = d.children.first().map(|c| c.id());
    let peak = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let sampler = pid.map(|pid| {
        let peak = peak.clone();
        std::thread::spawn(move || {
            while Instant::now() < deadline {
                peak.fetch_max(rss_mb(pid), std::sync::atomic::Ordering::Relaxed);
                std::thread::sleep(Duration::from_secs(2));
            }
        })
    });
    let hs: Vec<_> = (0..o.agents)
        .map(|i| {
            let st = st.clone();
            let (url, token) = d.urls[i].clone();
            let wt = trees[i].clone();
            let (pace, files, agents) = (o.pace, o.files, o.agents);
            std::thread::spawn(move || {
                let session = format!("swarm-{i}");
                let mut rng = Rng(0x9e3779b97f4a7c15 ^ (i as u64 + 1).wrapping_mul(0x2545F4914F6CDD1D));
                let center = rng.below(files);
                let area: Vec<usize> = (0..12).map(|k| (center + k * 3 + rng.below(4)) % files).collect();
                let mut a = Agent { i, id: crate::hooks::agent_id("claude", &session), session, wt, url, token, area, agents, rng, claims: vec![], step: 0, edits_since_commit: 0 };
                // stagger the starts over the first pace interval
                std::thread::sleep(Duration::from_secs_f64(a.rng.unit() * pace.max(0.01)));
                a.hook(&st, "SessionStart", json!({"source": "startup"}));
                a.prompt(&st);
                while Instant::now() < deadline {
                    a.act(&st);
                    if a.step % 60 == 0 {
                        a.hook(&st, "Stop", json!({}));
                        a.prompt(&st);
                    }
                    if pace > 0.0 {
                        std::thread::sleep(Duration::from_secs_f64(a.rng.gap(pace).min(pace * 6.0)));
                    }
                }
                a.hook(&st, "Stop", json!({}));
                a.hook(&st, "SessionEnd", json!({"reason": "exit"}));
            })
        })
        .collect();
    for h in hs {
        let _ = h.join();
    }
    if let Some(s) = sampler {
        let _ = s.join();
    }
    let secs = started.elapsed().as_secs_f64();
    // let edges drain their outboxes before reading what happened
    std::thread::sleep(Duration::from_secs(if o.edges > 0 { 5 } else { 1 }));
    let metrics = d.urls.first().and_then(|(u, t)| rpc(u, t, "metrics", json!({}))).map(|v| v["result"].clone()).unwrap_or(Value::Null);
    let rss = pid.map(rss_mb).unwrap_or(0).max(peak.load(std::sync::atomic::Ordering::Relaxed));
    let edge_rss: Vec<u64> = d.children.iter().skip(1).map(|c| rss_mb(c.id())).collect();
    drop(d);
    let (kinds, sev, conflicts, events) = match (o.url.is_none(), o.edges) {
        (true, 0) => notified(&tmp.join("daemon")),
        (true, _) => notified(&tmp.join("cloud").join("ws").join("swarm")),
        _ => (BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), 0),
    };

    let mut s = st.lock().unwrap();
    let hours = secs / 3600.0;
    let total_calls: u64 = s.calls.iter().sum();
    let mut all: Vec<u64> = s.lat.values().flatten().copied().collect();
    println!("\nran {:.1} min: {} hook and RPC calls ({:.0}/s), {} failed open (would time out), {} RPC errors", secs / 60.0, all.len(), all.len() as f64 / secs, s.failed_open, s.rpc_errors);
    println!("latency, all calls: p50 {:.2} ms, p99 {:.2} ms, max {:.1} ms", pct(&mut all, 0.5) as f64 / 1000.0, pct(&mut all, 0.99) as f64 / 1000.0, pct(&mut all, 1.0) as f64 / 1000.0);
    let mut lat_json = serde_json::Map::new();
    println!("{:<28} {:>7} {:>9} {:>9} {:>9}", "call", "n", "p50 ms", "p99 ms", "max ms");
    let keys: Vec<String> = s.lat.keys().cloned().collect();
    for k in keys {
        let v = s.lat.get_mut(&k).unwrap();
        let (p50, p99, mx) = (pct(v, 0.5), pct(v, 0.99), pct(v, 1.0));
        println!("{:<28} {:>7} {:>9.2} {:>9.2} {:>9.1}", k, v.len(), p50 as f64 / 1000.0, p99 as f64 / 1000.0, mx as f64 / 1000.0);
        lat_json.insert(k.clone(), json!({"n": v.len(), "p50_ms": p50 as f64 / 1000.0, "p99_ms": p99 as f64 / 1000.0, "max_ms": mx as f64 / 1000.0}));
    }
    // what each agent got: lines and characters per agent-hour
    let per_hour = |x: u64| x as f64 / hours;
    let mut lines: Vec<u64> = s.lines.iter().map(|l| l.iter().sum()).collect();
    let mut chars = s.chars.clone();
    let act: u64 = s.lines.iter().map(|l| l[0]).sum();
    let check: u64 = s.lines.iter().map(|l| l[1]).sum();
    let fyi: u64 = s.lines.iter().map(|l| l[2]).sum();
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
    let mut by: Vec<(String, u64)> = s.chars_by.iter().map(|(k, v)| (k.clone(), *v)).collect();
    by.sort_by_key(|x| std::cmp::Reverse(x.1));
    let total_chars: u64 = by.iter().map(|x| x.1).sum::<u64>().max(1);
    println!("  where it comes from: {}", by.iter().take(6).map(|(k, v)| format!("{k} {:.0}%", *v as f64 * 100.0 / total_chars as f64)).collect::<Vec<_>>().join(", "));
    let mut of: Vec<(&String, &u64)> = s.chars_of.iter().collect();
    of.sort_by_key(|x| std::cmp::Reverse(x.1));
    println!("  what it says: {}", of.iter().take(12).map(|(k, v)| format!("{k:?} {:.0}%", **v as f64 * 100.0 / total_chars as f64)).collect::<Vec<_>>().join(", "));
    println!("edits refused by locks: {}; claims granted {}, refused {}", s.denied_edits, s.granted_claims, s.denied_claims);
    if events > 0 {
        println!("log: {events} events; notifications by kind {kinds:?}; by severity {sev:?}; conflicts opened {conflicts:?}");
    }
    println!("daemon memory peak: {rss} MB{}", if edge_rss.is_empty() { String::new() } else { format!(" (cloud); edges now {edge_rss:?} MB") });
    if !metrics.is_null() {
        println!("daemon metrics: hooks {}, events {}, derived {}, coalesced {}, delivered {}", metrics["hooks"], metrics["events_total"], metrics["derived"], metrics["coalesced"], metrics["delivered"]);
    }
    let mut seen = BTreeMap::new();
    for l in &s.samples {
        let shape: String = l.chars().filter(|c| !c.is_ascii_digit()).take(70).collect();
        *seen.entry(shape).or_insert(0) += 1;
    }
    let mut top: Vec<(String, i32)> = seen.into_iter().collect();
    top.sort_by_key(|x| -x.1);
    println!("\nmost frequent notification shapes (of {} sampled):", s.samples.len());
    for (l, c) in top.iter().take(12) {
        println!("  {c:>4} × {l}");
    }
    let report = json!({
        "agents": o.agents, "minutes": secs / 60.0, "pace_s": o.pace, "files": o.files + HOT, "edges": o.edges,
        "calls": all.len(), "failed_open": s.failed_open, "rpc_errors": s.rpc_errors,
        "latency": lat_json,
        "per_agent_hour": {"tool_calls": per_hour(total_calls) / n, "lines": per_hour(lines.iter().sum()) / n, "act": per_hour(act) / n, "check": per_hour(check) / n, "fyi": per_hour(fyi) / n, "chars": per_hour(chars.iter().sum()) / n},
        "denied_edits": s.denied_edits, "claims_granted": s.granted_claims, "claims_refused": s.denied_claims,
        "events": events, "notified_by_kind": kinds, "notified_by_severity": sev, "conflicts": conflicts,
        "daemon_rss_mb": rss, "edge_rss_mb": edge_rss, "metrics": metrics,
        "samples": std::mem::take(&mut s.samples),
    });
    if let Some(out) = &o.out {
        let _ = std::fs::write(out, serde_json::to_string_pretty(&report).unwrap());
        println!("report: {}", out.display());
    }
    if std::env::var("STATE_SWARM_KEEP").is_ok() {
        println!("kept: {} (log), {} (worktrees)", tmp.display(), wts.display());
    } else {
        if o.repo.is_none() {
            let _ = std::fs::remove_dir_all(&wts);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
