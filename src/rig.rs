//! What `state bench swarm` and `state bench chaos` stand on: a repository with a worktree for each
//! agent, State's servers as programs of their own, and the calls an agent's hooks and tools make,
//! with their timeouts.

use crate::loopback;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Small, quick and the same in every run.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    pub fn unit(&mut self) -> f64 {
        (self.next() % 1_000_000) as f64 / 1_000_000.0
    }
    /// Exponential with this mean: the gaps between a real agent's tool calls.
    pub fn gap(&mut self, mean: f64) -> f64 {
        -mean * (1.0 - self.unit()).max(1e-9).ln()
    }
}

/// The value at `p` of the way through the sorted list.
pub fn pct(v: &mut [u64], p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p).round() as usize]
}

/// The same, of microseconds, in milliseconds.
pub fn pct_ms(us: &mut [u64], p: f64) -> f64 {
    pct(us, p) as f64 / 1000.0
}

// ---------------------------------------------------------------- the repository

/// The modules that many files import.
pub const HOT: usize = 12;

pub fn git(dir: &Path, args: &[&str]) -> bool {
    Command::new("git").arg("-C").arg(dir).args(["-c", "user.email=bench@state.invalid", "-c", "user.name=bench"]).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// What stands in `dir` as the first commit of a repository.
pub fn init(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "init"]);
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
    init(dir);
}

/// The worktree of agent `i`, on a branch of its own.
pub fn worktree(repo: &Path, root: &Path, i: usize) -> PathBuf {
    let p = root.join(format!("wt{i}"));
    if !p.exists() {
        git(repo, &["worktree", "add", "-q", p.to_str().unwrap(), "-b", &format!("agent{i}")]);
    }
    std::fs::canonicalize(&p).unwrap()
}

/// A new empty folder in the system's temporary one.
pub fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("state-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Unless the person wants to look into it.
pub fn remove(dir: &Path) {
    if std::env::var("STATE_SWARM_KEEP").is_ok() {
        println!("kept: {}", dir.display());
    } else {
        let _ = std::fs::remove_dir_all(dir);
    }
}

// ---------------------------------------------------------------- servers

pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// A State server as a program of its own, stopped (killed) when it is dropped. Its data is in the
/// folder `name` of `tmp`, its output beside it.
pub struct Server {
    pub url: String,
    child: Child,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The cloud server's workspace.
const TEAM: &str = "swarm";

impl Server {
    fn start(name: &str, args: &[&str], tmp: &Path, port: u16, env: &[(&str, &str)]) -> Server {
        let mut c = command(args, name, tmp);
        c.env("STATE_ADDR", format!("127.0.0.1:{port}")).envs(env.iter().copied());
        let log = std::fs::File::create(tmp.join(format!("{name}.log"))).unwrap();
        // owned before waiting: if it never comes up, dropping it stops the process
        let server = Server { url: format!("http://127.0.0.1:{port}"), child: c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(log).spawn().unwrap() };
        let health = format!("{}{}", server.url, if args.contains(&"--cloud") { "/healthz" } else { "/v1/health" });
        for _ in 0..200 {
            if ureq::get(&health).timeout(Duration::from_secs(5)).call().is_ok() {
                return server;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{name} did not come up on {}", server.url);
    }

    pub fn daemon(tmp: &Path, port: u16, env: &[(&str, &str)]) -> Server {
        Server::start("daemon", &["serve"], tmp, port, env)
    }

    /// A server for a team, with one workspace.
    pub fn cloud(tmp: &Path, port: u16) -> Server {
        let _ = command(&["cloud", "init", TEAM], "cloud", tmp).output();
        Server::start("cloud", &["serve", "--cloud"], tmp, port, &[("STATE_RATE_PER_S", "100000")])
    }

    /// The daemon of one machine of the team.
    pub fn edge(tmp: &Path, cloud: &Server, n: usize) -> Server {
        let out = command(&["cloud", "token", TEAM, &format!("machine{n}"), "operator"], "cloud", tmp).output().unwrap();
        let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
        assert!(!token.is_empty(), "could not create an edge token");
        Server::start(&format!("edge{n}"), &["serve", "--upstream", &format!("{}/w/{TEAM}", cloud.url), "--token", &token], tmp, free_port(), &[])
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }
}

/// Where the cloud server keeps the team's log.
pub fn cloud_data(tmp: &Path) -> PathBuf {
    tmp.join("cloud/ws").join(TEAM)
}

/// This program with its data in `tmp/name`, away from the person's own State.
fn command(args: &[&str], name: &str, tmp: &Path) -> Command {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(args).env("STATE_DIR", tmp.join(name)).env("HOME", tmp);
    for theirs in ["STATE_URL", "STATE_TOKEN", "DATABASE_URL"] {
        c.env_remove(theirs);
    }
    c
}

/// The most memory a process has held (macOS: what it holds now).
pub fn rss_mb(pid: u32) -> u64 {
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

// ---------------------------------------------------------------- what agents ask

/// How long `state-hook` waits for an answer.
const HOOK_MS: u64 = 1500;

/// A hook of a session, as `state-hook` sends it: how long it took (µs) and what came back. No
/// answer: the hook fails open, the agent goes on without State.
pub fn hook(url: &str, session: &str, cwd: &Path, event: &str, extra: Value) -> (u64, Option<loopback::Answer>) {
    let mut payload = json!({"hook_event_name": event, "session_id": session, "cwd": cwd.to_string_lossy(), "transcript_path": ""});
    if let (Some(p), Value::Object(extra)) = (payload.as_object_mut(), extra) {
        p.extend(extra);
    }
    let t = Instant::now();
    let answer = loopback::post(url, "/v1/hook/claude", "", payload.to_string().as_bytes(), HOOK_MS);
    (t.elapsed().as_micros() as u64, answer)
}

pub fn ask(url: &str, method: &str, params: Value) -> Option<loopback::Answer> {
    loopback::post(url, "/v1/rpc", "X-State: 1\r\n", json!({"method": method, "params": params}).to_string().as_bytes(), HOOK_MS)
}

/// The result of a call; None: refused, or no answer.
pub fn rpc(url: &str, method: &str, params: Value) -> Option<Value> {
    let v: Value = serde_json::from_str(&ask(url, method, params)?.body).ok()?;
    (v["ok"] == true).then(|| v["result"].clone())
}
