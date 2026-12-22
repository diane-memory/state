//! Edge mode: the local daemon on a developer machine, attached to a cloud workspace.
//!
//! The edge is a follower replica plus an outbox:
//!   * it keeps a copy of the workspace state, folded from the cloud's event stream (downlink);
//!   * hooks are answered from that copy — pause/freeze checks, briefings, notifications — with no
//!     network on the hook path;
//!   * what only this machine can know (git status, file analysis, contract changes) is computed
//!     here and queued; an uplink thread ships the queue to the cloud in batches;
//!   * the code index is shipped once per worktree as a manifest of content hashes; the cloud asks
//!     only for the files it has not seen (shared across machines with the same files).
//! The cloud runs the coordination logic for every machine and is the only place where claims are
//! decided; the edge proxies those requests and waits for the answer.

use crate::engine::Engine;
use crate::git::GitInfo;
use crate::index::FileInfo;
use crate::model::*;
use crate::push::Pushed;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use crate::sync::Mutex;
use std::sync::{Arc, Condvar};
use std::time::Duration;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct IndexDelta {
    pub wt: String,
    pub repo: String,
    pub rel: String,
    pub info: Option<FileInfo>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Batch {
    pub seq: u64,
    pub actor: String,
    #[serde(default)]
    pub idem: Option<String>,
    pub bodies: Vec<Body>,
    #[serde(default)]
    pub index: Vec<IndexDelta>,
    #[serde(default)]
    pub git: Vec<GitInfoAt>,
    /// when it was queued, by this machine's clock
    #[serde(default)]
    pub at: Ms,
    /// how long it waited, told to the cloud when it is sent: clocks differ, an age does not
    #[serde(default)]
    pub late_ms: Ms,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct GitInfoAt {
    pub cwd: String,
    pub info: GitInfo,
}

/// A wake-up asked longer ago than this is reported as failed, not run.
pub const WAKE_WITHIN: Ms = 10 * 60_000;

/// A link silent for this long is down.
const CUT_OFF: Ms = 40_000;

/// How long an agent's call waits for the cloud: less than its MCP server waits for this daemon
/// (`mcp::CALL_MS`), so that the agent hears what happened from here.
const CALL_WAIT: Duration = Duration::from_secs(4);

/// Calls that add something: asked twice, they would do it twice. The others set how something stands
/// (a lock, a pause): asked again they are decided again, since the first answer may no longer be true.
const ADDS: &[&str] = &["task.create", "task.update", "decision.record", "memory.remember", "note.send", "agent.wake"];

/// How a call that got no answer in time is reported.
const NO_ANSWER: &str = "No answer from the team's State server";

/// How one is reported that did not reach the cloud, or that something on the way (a gateway) or
/// the server itself failed on.
const UNREACHABLE: &str = "The team's State server cannot be reached right now";

const OUTBOX_MAX: usize = 20_000;

/// Most batches in one push.
const PUSH_MAX: usize = 500;

/// Whether the cloud will never take a request it answered with `e` (`Follower::post`'s error):
/// one it cannot read, or one too big. Anything else (storage that did not confirm, another server
/// taking over, a proxy's own error) may pass later, so the work waits.
fn never_taken(e: &str) -> bool {
    match e.split_once(": ") {
        Some(("413" | "422", _)) => true,
        Some(("400", body)) => serde_json::from_str::<Value>(body).map(|v| v["error"].as_str().unwrap_or("").starts_with(UNREADABLE)).unwrap_or(false),
        _ => false,
    }
}

/// How the cloud's refusal of a push it cannot read starts.
pub const UNREADABLE: &str = "bad batches";

enum StoreOp {
    Put(Batch),
    Del(Vec<u64>),
}

/// Group commit for the on-disk outbox: everything queued since the last write goes in one
/// transaction (a burst of hooks costs one write).
fn outbox_writer(mut db: rusqlite::Connection, rx: std::sync::mpsc::Receiver<StoreOp>) {
    while let Ok(first) = rx.recv() {
        let mut ops = vec![first];
        while let Ok(op) = rx.try_recv() {
            ops.push(op);
            if ops.len() >= 5_000 {
                break;
            }
        }
        let Ok(tx) = db.transaction() else { continue };
        for op in ops {
            match op {
                StoreOp::Put(b) => {
                    if let Ok(j) = serde_json::to_string(&b) {
                        let _ = tx.execute("INSERT OR REPLACE INTO outbox(seq, batch) VALUES(?1, ?2)", rusqlite::params![b.seq as i64, j]);
                    }
                }
                StoreOp::Del(seqs) => {
                    for s in seqs {
                        let _ = tx.execute("DELETE FROM outbox WHERE seq=?1", [s as i64]);
                    }
                }
            }
        }
        let _ = tx.commit();
    }
}

pub struct Follower {
    pub upstream: String,
    /// replaced when the machine joins again while this daemon runs (`renew_token`)
    token: Mutex<String>,
    /// one pooled client: connections (and TLS sessions) are reused across batches
    http: ureq::Agent,
    pub name: String,
    out: Mutex<VecDeque<Batch>>,
    /// the outbox on disk (SQLite in the edge's data dir): written by its own thread, so hooks
    /// never wait on disk; a batch leaves it only once the cloud has acknowledged it
    store: Mutex<Option<std::sync::mpsc::Sender<StoreOp>>>,
    cv: Condvar,
    next_seq: AtomicU64,
    pending_index: Mutex<Vec<IndexDelta>>,
    pending_git: Mutex<HashMap<String, GitInfo>>,
    announce: Mutex<VecDeque<GitInfo>>,
    announced: Mutex<HashSet<String>>,
    /// overlays over the replica while it catches up with what this edge just sent
    recent_touch: Mutex<HashMap<(String, String), Ms>>,
    pub delivered: Mutex<HashSet<String>>,
    /// (kind, cwd) → agent id this edge registered, until the replica has it
    pub local_agents: Mutex<HashMap<(String, String), String>>,
    /// calls the cloud did not answer: (method and parameters) → (their `call_id`, when)
    unanswered: Mutex<HashMap<String, (String, Ms)>>,
    pub connected: AtomicBool,
    pub sent: AtomicU64,
    pub dropped: AtomicU64,
    /// when the cloud last answered the downlink (0: not since this daemon started)
    heard: AtomicI64,
    started: Ms,
    /// wake-ups up to this event have been seen to
    woke: AtomicU64,
    /// the cloud's last answer was that this machine's token doesn't work
    token_refused: AtomicBool,
}

fn http() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(3)).max_idle_connections_per_host(4).build()
}

impl Follower {
    pub fn new(upstream: &str, token: &str, name: &str) -> Arc<Follower> {
        // batch numbers only need to grow: start from the clock so a restart never reuses one
        Arc::new(Follower {
            upstream: upstream.trim_end_matches('/').to_string(),
            token: Mutex::new(token.to_string()),
            http: http(),
            name: name.to_string(),
            out: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            next_seq: AtomicU64::new(now_ms() as u64 * 1000),
            store: Mutex::new(None),
            pending_index: Mutex::new(Vec::new()),
            pending_git: Mutex::new(HashMap::new()),
            announce: Mutex::new(VecDeque::new()),
            announced: Mutex::new(HashSet::new()),
            recent_touch: Mutex::new(HashMap::new()),
            delivered: Mutex::new(HashSet::new()),
            local_agents: Mutex::new(HashMap::new()),
            unanswered: Mutex::new(HashMap::new()),
            connected: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            heard: AtomicI64::new(0),
            started: now_ms(),
            woke: AtomicU64::new(0),
            token_refused: AtomicBool::new(false),
        })
    }

    /// One request with this machine's token. A refused token may have been replaced meanwhile
    /// (`state join` again): then once more with the new one.
    fn send(&self, path: &str, body: &Value, wait: Duration) -> Result<ureq::Response, Box<ureq::Error>> {
        let go = || {
            let token = self.token.lock().unwrap().clone();
            self.http.post(&format!("{}{path}", self.upstream)).set("Authorization", &format!("Bearer {token}")).set("X-State", "1").timeout(wait).send_json(body)
        };
        let r = match go() {
            Err(ureq::Error::Status(401, _)) if self.renew_token() => go(),
            r => r,
        };
        if matches!(&r, Ok(_) | Err(ureq::Error::Status(..))) {
            self.token_refused.store(matches!(&r, Err(ureq::Error::Status(401, _))), Relaxed);
        }
        r.map_err(Box::new)
    }

    /// What an agent has to know when this machine is cut off from the team: what it sees of the
    /// others is old. None while the link is up (an idle one answers every 25 s).
    pub fn cut_off(&self) -> Option<String> {
        if self.token_refused.load(Relaxed) {
            return Some("The team's State server no longer accepts this machine's token (revoked or expired): the team doesn't see this work, and what the others do is unknown here. Tell your human: `state join` with a new link brings the machine back, with everything it did meanwhile.".into());
        }
        let heard = self.heard.load(Relaxed);
        let away = now_ms() - if heard > 0 { heard } else { self.started };
        (away > CUT_OFF).then(|| {
            let min = (away / 60_000).max(1);
            let since = if heard > 0 { format!("for {min} min") } else { format!("since State started here {min} min ago") };
            format!("This machine has had no contact with the team's State server {since}: locks, changes and messages of the others after that are unknown here. What you do is recorded and reaches them when the server answers again.")
        })
    }

    /// Take the token the config has for this workspace now, if it is another one for the same name.
    fn renew_token(&self) -> bool {
        let Some(c) = crate::hub::Config::load_checked().ok().and_then(|c| c.workspaces.get(&self.upstream).cloned()) else { return false };
        let mut t = self.token.lock().unwrap();
        let new = c.name == self.name && c.token != *t;
        if new {
            *t = c.token;
        }
        new
    }

    pub fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        let r = self.send(path, body, Duration::from_secs(60)).map_err(|e| *e);
        match r {
            Ok(resp) => resp.into_json::<Value>().map_err(|e| e.to_string()),
            Err(ureq::Error::Status(code, resp)) => Err(format!("{code}: {}", resp.into_string().unwrap_or_default())),
            Err(e) => Err(e.to_string()),
        }
    }

    /// A call the cloud decides, for an agent that waits. One that gets no answer in `CALL_WAIT` may
    /// have gone through all the same: asked again, one of `ADDS` goes with the same `call_id`, and
    /// the cloud gives the first answer instead of doing it twice (spec RPC-8).
    pub fn decide(&self, method: &str, mut params: Value) -> Result<Value, String> {
        if !ADDS.contains(&method) {
            return self.rpc(method, params, CALL_WAIT);
        }
        let what = format!("{method} {params}");
        let now = now_ms();
        let id = {
            let mut open = self.unanswered.lock().unwrap();
            open.retain(|_, (_, at)| now - *at < 10 * 60_000);
            open.entry(what.clone()).or_insert_with(|| (crate::accounts::new_token()[3..19].to_string(), now)).0.clone()
        };
        params["call_id"] = json!(id);
        let r = self.rpc(method, params, CALL_WAIT);
        let open = matches!(&r, Err(e) if e.starts_with(NO_ANSWER) || e.starts_with(UNREACHABLE) || crate::errors::code(axum::http::StatusCode::BAD_REQUEST, e) == "unavailable");
        if !open {
            self.unanswered.lock().unwrap().remove(&what);
        }
        r
    }

    /// One call to the cloud. When it cannot be reached the agent is told what that means for it,
    /// not shown a socket error; the cloud's own refusals come through as they are.
    pub fn rpc(&self, method: &str, params: Value, wait: Duration) -> Result<Value, String> {
        let asked = std::time::Instant::now();
        let r = self.send("/v1/rpc", &json!({"method": method, "params": params}), wait).map_err(|e| *e);
        let v = match r {
            Ok(resp) => resp.into_json::<Value>().map_err(|e| e.to_string())?,
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                match serde_json::from_str::<Value>(&body).ok().and_then(|v| v["error"].as_str().map(|s| s.to_string())) {
                    Some(e) if code < 500 => return Err(e),
                    _ => return Err(unreachable_text(&format!("it answered {code}"))),
                }
            }
            // connected, and then nothing: it may be done
            Err(ureq::Error::Transport(t)) if t.kind() == ureq::ErrorKind::Io => {
                let how = if asked.elapsed() >= wait { format!("in {} s", wait.as_secs()) } else { "(the connection broke)".into() };
                return Err(format!("{NO_ANSWER} {how}, so this may or may not have gone through. Ask for the same thing again in a moment: it is not done twice, and you get the answer. Meanwhile go on with work that needs no lock: what you do is recorded on this machine."));
            }
            Err(e) => return Err(unreachable_text(&e.to_string())),
        };
        if v["ok"] == json!(true) {
            Ok(v["result"].clone())
        } else {
            Err(v["error"].as_str().unwrap_or("error").to_string())
        }
    }

    /// Queue a step for the cloud. Called instead of committing locally.
    pub fn enqueue(&self, actor: &str, idem: Option<String>, mut bodies: Vec<Body>) {
        let mut index = std::mem::take(&mut *self.pending_index.lock().unwrap());
        // what this machine keeps to itself never enters the outbox
        let w = withhold();
        if w.any() {
            bodies.iter_mut().for_each(|b| w.body(b));
            for d in &mut index {
                if let Some(f) = d.info.as_mut() {
                    w.file(f);
                }
            }
        }
        let git: Vec<GitInfoAt> = self.pending_git.lock().unwrap().drain().map(|(cwd, info)| GitInfoAt { cwd, info }).collect();
        if bodies.is_empty() && index.is_empty() && git.is_empty() {
            return;
        }
        let now = now_ms();
        {
            let mut rt = self.recent_touch.lock().unwrap();
            let mut dl = self.delivered.lock().unwrap();
            for b in &bodies {
                match b {
                    Body::Touched { agent, resource, action, .. } => {
                        rt.insert((format!("{agent}\u{1}{action}"), resource.clone()), now);
                    }
                    Body::Acked { ids, .. } => dl.extend(ids.iter().cloned()),
                    _ => {}
                }
            }
        }
        let batch = Batch { seq: self.next_seq.fetch_add(1, Relaxed), actor: actor.to_string(), idem, bodies, index, git, at: now, late_ms: 0 };
        let store = self.store.lock().unwrap().clone();
        if let Some(tx) = &store {
            let _ = tx.send(StoreOp::Put(batch.clone()));
        }
        let mut q = self.out.lock().unwrap();
        if q.len() >= OUTBOX_MAX {
            // shed what matters least first: reads and worktree snapshots, then the oldest
            let pos = q.iter().position(|b| b.index.is_empty() && b.git.is_empty() && b.bodies.iter().all(|x| matches!(x, Body::Touched { action, .. } if action == "read") || matches!(x, Body::WorktreeState { .. })));
            if let Some(shed) = q.remove(pos.unwrap_or(0)) {
                if let Some(tx) = &store {
                    let _ = tx.send(StoreOp::Del(vec![shed.seq]));
                }
            }
            if self.dropped.fetch_add(1, Relaxed) % 1000 == 0 {
                eprintln!("state edge: {OUTBOX_MAX} steps wait for the cloud, no more fit: the least important (reads, folder states), then the oldest, are dropped");
            }
        }
        q.push_back(batch);
        self.cv.notify_one();
    }

    /// Keep the outbox on disk under `dir`: load what an earlier run left unsent (it goes first),
    /// and from now on write every batch there until the cloud acknowledges it.
    pub fn attach_store(&self, dir: &std::path::Path) -> Result<usize, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let db = rusqlite::Connection::open(dir.join("outbox.db")).map_err(|e| e.to_string())?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; CREATE TABLE IF NOT EXISTS outbox(seq INTEGER PRIMARY KEY, batch TEXT NOT NULL);").map_err(|e| e.to_string())?;
        let left: Vec<Batch> = {
            let mut st = db.prepare("SELECT batch FROM outbox ORDER BY seq").map_err(|e| e.to_string())?;
            let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
            rows.filter_map(|r| r.ok()).filter_map(|j| serde_json::from_str(&j).ok()).collect()
        };
        let n = left.len();
        if let Some(top) = left.iter().map(|b| b.seq).max() {
            // batch numbers are idempotency keys on the cloud: never reuse one
            self.next_seq.fetch_max(top + 1, Relaxed);
        }
        {
            let mut q = self.out.lock().unwrap();
            for b in left.into_iter().rev() {
                q.push_front(b);
            }
        }
        let (tx, rx) = std::sync::mpsc::channel::<StoreOp>();
        std::thread::Builder::new().name("edge-outbox".into()).spawn(move || outbox_writer(db, rx)).map_err(|e| e.to_string())?;
        *self.store.lock().unwrap() = Some(tx);
        self.cv.notify_one();
        Ok(n)
    }

    /// Wait until the cloud has everything queued so far, `wait` at most: a call that follows on what
    /// was queued must not arrive before it.
    pub fn settle(&self, wait: Duration) {
        let (top, until) = (self.next_seq.load(Relaxed), std::time::Instant::now() + wait);
        while self.out.lock().unwrap().front().map(|b| b.seq < top).unwrap_or(false) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn queued(&self) -> usize {
        self.out.lock().unwrap().len()
    }

    pub fn index_delta(&self, d: IndexDelta) {
        self.pending_index.lock().unwrap().push(d);
    }

    pub fn note_git(&self, cwd: &str, info: &GitInfo) {
        self.pending_git.lock().unwrap().insert(cwd.to_string(), info.clone());
    }

    pub fn announce(&self, info: &GitInfo) {
        if !self.announced.lock().unwrap().contains(&info.toplevel) {
            self.announce.lock().unwrap().push_back(info.clone());
            self.cv.notify_one();
        }
    }

    /// A worktree is gone; one in the same place later is announced again.
    pub fn forget(&self, wt: &str) {
        self.announced.lock().unwrap().remove(wt);
        self.announce.lock().unwrap().retain(|i| i.toplevel != wt);
    }

    /// The overlay's view of the last time `agent` did `action` on `res` (0 if none).
    pub fn recent(&self, agent: &str, action: &str, res: &str) -> Ms {
        *self.recent_touch.lock().unwrap().get(&(format!("{agent}\u{1}{action}"), res.to_string())).unwrap_or(&0)
    }

    /// Ship the index of a worktree: manifest first, then only the files the cloud lacks.
    fn sync_index(&self, engine: &Engine, info: &GitInfo) -> Result<(), String> {
        let entries: Vec<(String, FileInfo)> = {
            let idx = engine.index.read().unwrap();
            let prefix = format!("file:{}/", info.repo);
            idx.files
                .iter()
                .filter_map(|(res, m)| m.get(&info.toplevel).and_then(|f| res.strip_prefix(&prefix).map(|rel| (rel.to_string(), (**f).clone()))))
                .collect()
        };
        let manifest: Vec<Value> = entries.iter().map(|(rel, f)| json!([rel, f.hash])).collect();
        let r = self.post("/v1/edge/manifest", &json!({"wt": info.toplevel, "repo": info.repo, "branch": info.branch, "entries": manifest}))?;
        let missing: HashSet<String> = r["result"]["missing"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(|s| s.to_string())).collect();
        let files: Vec<Value> = entries.into_iter().filter(|(rel, _)| missing.contains(rel)).map(|(rel, f)| json!({"rel": rel, "info": f})).collect();
        for chunk in files.chunks(500) {
            self.post("/v1/edge/files", &json!({"wt": info.toplevel, "repo": info.repo, "files": chunk}))?;
        }
        self.post("/v1/edge/files", &json!({"wt": info.toplevel, "repo": info.repo, "files": [], "done": true}))?;
        self.announced.lock().unwrap().insert(info.toplevel.clone());
        Ok(())
    }

    /// Uplink: ship queued steps (and index manifests) in batches, oldest first.
    pub fn uplink(self: Arc<Self>, engine: Arc<Engine>) {
        let mut backoff = 200u64;
        let mut most = PUSH_MAX;
        loop {
            {
                let q = self.out.lock().unwrap();
                if q.is_empty() && self.announce.lock().unwrap().is_empty() {
                    let _ = self.cv.wait_timeout(q, Duration::from_secs(1)).unwrap();
                }
            }
            // index manifests go first: the cloud needs them to see dependencies
            let wts: Vec<GitInfo> = self.announce.lock().unwrap().drain(..).collect();
            for info in wts {
                if let Err(e) = self.sync_index(&engine, &info) {
                    if self.connected.swap(false, Relaxed) {
                        eprintln!("state edge: index sync for {} failed, trying again until it works: {e}", info.toplevel);
                    }
                    self.announce.lock().unwrap().push_back(info);
                    std::thread::sleep(Duration::from_millis(backoff));
                    backoff = (backoff * 2).min(5_000);
                }
            }
            // let a burst of hook events coalesce into one request
            std::thread::sleep(Duration::from_millis(4));
            // up to ~2 MB per request (the cloud refuses bodies over its limit)
            let batches: Vec<Batch> = {
                let q = self.out.lock().unwrap();
                let mut out = Vec::new();
                let mut bytes = 0usize;
                for b in q.iter().take(most) {
                    let n = serde_json::to_vec(b).map(|v| v.len()).unwrap_or(0);
                    if !out.is_empty() && bytes + n > 2_000_000 {
                        break;
                    }
                    bytes += n;
                    out.push(Batch { late_ms: if b.at > 0 { (now_ms() - b.at).max(0) } else { 0 }, ..b.clone() });
                }
                out
            };
            if batches.is_empty() {
                continue;
            }
            let sent: HashSet<u64> = batches.iter().map(|b| b.seq).collect();
            let forget = |me: &Self| {
                me.out.lock().unwrap().retain(|b| !sent.contains(&b.seq));
                if let Some(tx) = me.store.lock().unwrap().as_ref() {
                    let _ = tx.send(StoreOp::Del(sent.iter().copied().collect()));
                }
            };
            match self.post("/v1/edge/push", &json!({"batches": batches})) {
                // a request the cloud will never take: send less at a time until the one batch it
                // is about stands alone, and drop only that one
                Err(e) if never_taken(&e) && batches.len() > 1 => most = batches.len() / 2,
                Err(e) if never_taken(&e) => {
                    eprintln!("state edge: the cloud can't take a step of {}, dropping it: {}", batches[0].actor, e.chars().take(200).collect::<String>());
                    self.dropped.fetch_add(1, Relaxed);
                    forget(&self);
                }
                Ok(r) => {
                    let n = batches.len();
                    forget(&self);
                    most = (most * 2).min(PUSH_MAX);
                    self.sent.fetch_add(n as u64, Relaxed);
                    if let Some(k) = r["result"]["refused"].as_u64().filter(|k| *k > 0) {
                        eprintln!("state edge: the cloud refused {k} event(s): they are about agents or folders it does not count as this machine's (\"{}\"), or it is older than this State, or failed on them (its log says where)", self.name);
                    }
                    self.connected.store(true, Relaxed);
                    backoff = 200;
                    // the cloud lost a worktree's index (restart): send it again
                    for wt in r["result"]["need_index"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
                        self.announced.lock().unwrap().remove(wt);
                        if let Some(info) = engine.git_info(&engine.real(wt)) {
                            self.announce(&info);
                        }
                    }
                }
                Err(e) => {
                    if self.connected.swap(false, Relaxed) {
                        eprintln!("state edge: cloud unreachable ({e}); queueing locally");
                    }
                    std::thread::sleep(Duration::from_millis(backoff));
                    backoff = (backoff * 2).min(5_000);
                }
            }
        }
    }

    /// Downlink: keep the replica current (snapshot once, then every event after it).
    pub fn downlink(self: Arc<Self>, engine: Arc<Engine>, rt: tokio::runtime::Handle) {
        loop {
            let mut said = false;
            loop {
                match self.rpc("log.snapshot", json!({}), Duration::from_secs(60)) {
                    Ok(v) => {
                        if let Ok(s) = serde_json::from_value::<State>(v["state"].clone()) {
                            // a lock table State's proved steps could not have built is not taken:
                            // the replica then folds the cloud's log from its start
                            engine.replace_state(s.loaded(now_ms()).unwrap_or_else(|| {
                                eprintln!("state edge: the cloud's snapshot holds a lock table State's steps could not have built; following its log from the start");
                                State::default()
                            }));
                            self.heard.store(now_ms(), Relaxed);
                            if let Some(theirs) = v["now"].as_i64() {
                                engine.clock.store(theirs - now_ms(), Relaxed);
                            }
                            engine.snapshot_now();
                            self.missed_wakes(&engine, &rt);
                            break;
                        }
                    }
                    // once, not every 2 s for a night without the server
                    Err(e) if !said => {
                        eprintln!("state edge: waiting for the cloud ({e})");
                        said = true;
                    }
                    Err(_) => {}
                }
                std::thread::sleep(Duration::from_secs(2));
            }
            self.follow(&engine, &rt);
        }
    }

    /// The wake-ups asked while this machine did not listen: a snapshot holds no requests, so the
    /// last events are read once after it.
    fn missed_wakes(&self, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
        let since = engine.version().saturating_sub(2_000);
        if let Ok(v) = self.rpc("log.after", json!({"since": since, "limit": 2_000}), Duration::from_secs(60)) {
            let events: Vec<Event> = v["events"].as_array().into_iter().flatten().filter_map(|e| serde_json::from_value(e.clone()).ok()).collect();
            self.run_wakes(engine, rt, &events);
        }
    }

    /// Wake-ups asked of this machine's agents run here, each once, only on a person's (or a
    /// supervisor's) word, and only soon after it: a CLI that starts by itself a day later, on a
    /// message that is no longer true, is not what they asked for.
    fn run_wakes(&self, engine: &Arc<Engine>, rt: &tokio::runtime::Handle, events: &[Event]) {
        let prefix = crate::identities::machine(&self.name);
        for (i, ev) in events.iter().enumerate() {
            if self.woke.fetch_max(ev.seq, Relaxed) >= ev.seq {
                continue;
            }
            for (agent, text, by) in wakes_to_start(engine, &prefix, std::slice::from_ref(ev)) {
                // this machine answered it before it restarted
                if events[i..].iter().any(|e| matches!(&e.body, Body::Wake { agent: a, .. } if *a == agent)) {
                    continue;
                }
                let late = engine.now() - ev.ts;
                let eng = engine.clone();
                rt.spawn_blocking(move || {
                    let r = if late > WAKE_WITHIN {
                        Err(format!("its machine was not connected when you asked, {} min ago. Ask again if it still matters", late / 60_000))
                    } else {
                        crate::wake::wake(&eng, &agent, &text, &by).map(|_| ())
                    };
                    if let Err(why) = r {
                        let _ = eng.commit(&agent, None, vec![Body::Wake { agent: agent.clone(), by: by.as_str().into(), text, phase: "failed".into(), detail: why }]);
                    }
                });
            }
        }
    }

    /// Fold the cloud's events into the replica until something does not line up (a gap, a
    /// cloud restart, an event this version cannot read); then the caller starts over.
    fn follow(&self, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
        let mut boot: Option<i64> = None;
        let (mut saved, mut saved_at) = (engine.version(), now_ms());
        loop {
            // the copy a restart without the cloud works from: pauses, freezes and locks still hold
            if engine.version() != saved && now_ms() - saved_at > 60_000 {
                engine.snapshot_now();
                (saved, saved_at) = (engine.version(), now_ms());
            }
            let since = engine.version();
            let v = match self.rpc("state.wait", json!({"since": since, "timeout_s": 25, "events": true, "limit": 5000}), Duration::from_secs(35)) {
                Ok(v) => v,
                Err(_) => {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };
            self.heard.store(now_ms(), Relaxed);
            // leases run by the server's clock, whatever this machine's says
            if let Some(theirs) = v["now"].as_i64() {
                engine.clock.store(theirs - now_ms(), Relaxed);
            }
            let raw = v["events"].as_array().cloned().unwrap_or_default();
            let events: Vec<Event> = raw.iter().filter_map(|e| serde_json::from_value(e.clone()).ok()).collect();
            let cloud_boot = v["boot"].as_i64();
            let restarted = boot.is_some() && cloud_boot.is_some() && boot != cloud_boot;
            boot = cloud_boot.or(boot);
            let gap = events.len() != raw.len() || events.windows(2).any(|w| w[1].seq != w[0].seq + 1) || events.first().map(|e| e.seq != since + 1).unwrap_or(false);
            if restarted || gap {
                eprintln!("state edge: replica out of line with the cloud ({}); taking a fresh snapshot", if gap { "gap" } else { "cloud restarted" });
                return;
            }
            self.run_wakes(engine, rt, &events);
            engine.apply_remote(events);
            // the replica now has what we sent: retire overlay entries older than its view
            let cutoff = now_ms() - 120_000;
            self.recent_touch.lock().unwrap().retain(|_, t| *t > cutoff);
            let acked: HashSet<String> = engine.read(|s| s.notifications.values().filter(|n| n.acked).map(|n| n.id.clone()).collect());
            self.delivered.lock().unwrap().retain(|id| !acked.contains(id));
        }
    }
}

// ---------------------------------------------------------------- what stays on this machine

/// What this machine keeps out of the cloud (`STATE_WITHHOLD`, comma-separated, or `all`):
/// - `goals`: the line taken from each prompt (and from a TASK.md it points to);
/// - `plans`: the text of plan items (their count and status still go);
/// - `commits`: commit subjects and authors (sha, branch, files and times still go);
/// - `api`: export signatures, sent as fingerprints: other machines still learn *that* an API
///   changed and who depends on it, not what it says.
/// Paths, branches and the import graph always go: coordination is about them.
#[derive(Clone, Copy, Default, Debug)]
pub struct Withhold {
    pub goals: bool,
    pub plans: bool,
    pub commits: bool,
    pub api: bool,
}

pub fn withhold() -> Withhold {
    static W: std::sync::OnceLock<Withhold> = std::sync::OnceLock::new();
    *W.get_or_init(|| Withhold::parse(&std::env::var("STATE_WITHHOLD").unwrap_or_default()))
}

impl Withhold {
    pub fn parse(v: &str) -> Withhold {
        let has = |k: &str| v.split([',', ' ']).any(|x| x.trim().eq_ignore_ascii_case(k) || x.trim().eq_ignore_ascii_case("all"));
        Withhold { goals: has("goals"), plans: has("plans"), commits: has("commits"), api: has("api") }
    }

    pub fn any(&self) -> bool {
        self.goals || self.plans || self.commits || self.api
    }

    pub fn body(&self, b: &mut Body) {
        match b {
            Body::Intention { text, source, plan, .. } => {
                if self.goals && source == "prompt" && !text.is_empty() {
                    *text = "(goal kept on its machine)".into();
                }
                if self.plans {
                    for (i, p) in plan.iter_mut().enumerate() {
                        p.text = format!("step {}", i + 1);
                    }
                }
            }
            Body::Commit { commit } if self.commits => {
                commit.subject.clear();
                commit.author.clear();
            }
            Body::WorktreeState { wt } if self.commits => wt.subject.clear(),
            Body::Touched { file: Some(f), .. } if self.api => f.exports = f.exports.iter().map(|l| crate::index::api_line(l)).collect(),
            Body::ContractChanged { removed, added, exports, .. } if self.api => {
                for v in [removed, added, exports] {
                    *v = v.iter().map(|l| crate::index::api_line(l)).collect();
                }
            }
            _ => {}
        }
    }

    pub fn file(&self, f: &mut FileInfo) {
        if self.api {
            f.exports = f.exports.iter().map(|l| crate::index::api_line(l)).collect();
            // names of the API too: without them the cloud links direct imports only
            f.uses.clear();
            f.passes.clear();
        }
    }
}

// ---------------------------------------------------------------- cloud side

/// An edge speaks only for its machine: agents whose working directory is on it, worktrees
/// under its prefix. `fresh` holds agents this push itself introduces.
fn speaks_for(engine: &Engine, prefix: &str, fresh: &HashSet<String>, agent: &str) -> bool {
    fresh.contains(agent) || engine.read(|s| s.agents.get(agent).map(|a| crate::push::on(prefix, &a.cwd)).unwrap_or(false))
}

/// The wake-ups among `events` that the edge whose paths start with `prefix` carries out, as
/// `(agent, text, by)`: the requests (`wake_requested`) `wakes::starts` allows, from what State
/// knows of each agent. Nothing else starts a CLI here.
pub(crate) fn wakes_to_start(engine: &Engine, prefix: &str, events: &[Event]) -> Vec<(String, String, crate::wakes::Operator)> {
    events
        .iter()
        .filter_map(|e| match &e.body {
            Body::WakeRequested(r) => {
                let home = engine.read(|s| s.agents.get(&r.agent).map(|a| a.cwd.clone()));
                let asked = crate::wakes::Asked { by: r.by.as_str(), actor: &e.actor, home: home.as_deref() };
                crate::wakes::starts(&asked, prefix).then(|| (r.agent.clone(), r.text.clone(), r.by.clone()))
            }
            _ => None,
        })
        .collect()
}

/// May the edge push `b`? This gathers what State knows about the event (where its agent works,
/// whose claim it renews, whose conflict it checks) and asks `push::admits`, the proved rule. An
/// agent an admitted `agent_seen` introduces counts as this machine's for the rest of the push.
pub(crate) fn admitted(engine: &Engine, prefix: &str, fresh: &mut HashSet<String>, b: &Body) -> bool {
    let (agent, phase, cwd, worktree): (Option<&str>, &str, &str, Option<&str>) = match b {
        Body::AgentSeen { agent, cwd, worktree, .. } => (Some(agent), "", cwd, worktree.as_deref()),
        Body::AgentState { agent, .. } | Body::Intention { agent, .. } | Body::Acked { agent, .. } | Body::ClaimBlocked { agent, .. } | Body::ClaimRenewed { agent, .. } | Body::ConflictChecked { agent, .. } => (Some(agent), "", "", None),
        Body::Wake { agent, phase, .. } => (Some(agent), phase, "", None),
        Body::Touched { agent, worktree, .. } => (Some(agent), "", "", worktree.as_deref()),
        Body::ContractChanged { agent, worktree, .. } => (agent.as_deref(), "", "", worktree.as_deref()),
        Body::WorktreeState { wt } => (wt.agent.as_deref(), "", "", Some(wt.path.as_str())),
        Body::Commit { commit } => (commit.agent.as_deref(), "", "", Some(commit.worktree.as_str())),
        _ => (None, "", "", None),
    };
    let ok = engine.read(|s| {
        let own_claim = match b {
            Body::ClaimRenewed { id, agent, .. } => s.claims.get(id).map(|c| c.agent.as_str()).or_else(|| s.tasks.get(id).and_then(|t| t.holder())).map(|h| s.same_family(h, agent)).unwrap_or(false),
            _ => false,
        };
        let dependent = match b {
            Body::ConflictChecked { id, agent, .. } => s.conflicts.get(id).map(|c| c.agents.get(1) == Some(agent)).unwrap_or(false),
            _ => false,
        };
        let p = Pushed {
            kind: b.kind(),
            phase,
            agent,
            home: agent.and_then(|a| s.agents.get(a)).map(|a| a.cwd.as_str()),
            fresh: agent.map(|a| fresh.contains(a)).unwrap_or(false),
            cwd,
            worktree,
            reserved: matches!(b, Body::AgentSeen { .. }) && agent.map(crate::identities::reserved).unwrap_or(false),
            own_claim,
            dependent,
        };
        crate::push::admits(&p, prefix)
    });
    if let (true, Body::AgentSeen { agent, .. }) = (ok, b) {
        fresh.insert(agent.clone());
    }
    ok
}

/// A batch as an edge sent it. What this server can't read (an event kind of a newer edge) is
/// refused by itself: the rest of the step counts.
fn read_batch(v: &Value, refused: &mut usize) -> Option<Batch> {
    use serde::Deserialize;
    if let Ok(b) = Batch::deserialize(v) {
        return Some(b);
    }
    let mut v = v.clone();
    if let Some(bodies) = v.get_mut("bodies").and_then(|b| b.as_array_mut()) {
        let n = bodies.len();
        bodies.retain(|b| Body::deserialize(b).is_ok());
        *refused += n - bodies.len();
    }
    Batch::deserialize(&v).map_err(|_| *refused += 1).ok()
}

/// Apply batches pushed by an edge: their git facts and index changes first (so the reactor
/// sees new dependencies), then their events. Each batch is idempotent by (edge, batch seq).
pub fn push(engine: &Engine, edge: &str, body: &Value) -> Result<Value, String> {
    let batches = body["batches"].as_array().ok_or(format!("{UNREADABLE}: a list is needed"))?;
    let mut need_index: HashSet<String> = HashSet::new();
    let prefix = crate::identities::machine(edge);
    let mut fresh: HashSet<String> = HashSet::new();
    let mut refused = 0usize;
    let mut seen: Vec<String> = Vec::new();
    for b in batches {
        let Some(b) = read_batch(b, &mut refused) else { continue };
        for g in &b.git {
            if crate::push::on(&prefix, &g.info.toplevel) {
                engine.remote_git.lock().unwrap().insert(g.cwd.clone(), GitInfo { root: String::new(), ..g.info.clone() });
            }
        }
        if !b.index.is_empty() {
            let mut idx = engine.index.write().unwrap();
            for d in b.index {
                if !crate::push::on(&prefix, &d.wt) {
                    continue;
                }
                let res = crate::index::file_res(&d.repo, &d.rel);
                match d.info {
                    Some(f) => {
                        idx.put(res, &d.wt, Arc::new(f));
                    }
                    None => {
                        idx.remove(&res, &d.wt);
                    }
                }
                if !idx.scanned.contains(&d.wt) {
                    need_index.insert(d.wt.clone());
                }
            }
        }
        // an edge speaks only for its own machine
        let n = b.bodies.len();
        let bodies: Vec<Body> = b.bodies.into_iter().filter(|x| admitted(engine, &prefix, &mut fresh, x)).collect();
        refused += n - bodies.len();
        for b in &bodies {
            if let Body::AgentSeen { agent, .. } = b {
                seen.push(agent.clone());
            }
        }
        let actor = if b.actor == "git" || speaks_for(engine, &prefix, &fresh, &b.actor) { b.actor.clone() } else { format!("{edge} (edge)") };
        let mut gone: Vec<String> = Vec::new();
        for body in &bodies {
            if let Body::WorktreeState { wt: Worktree { path, gone: true, .. } } = body {
                gone.push(path.clone());
            } else if let Body::Touched { worktree: Some(w), .. } | Body::WorktreeState { wt: Worktree { path: w, .. } } = body {
                if !engine.index.read().unwrap().scanned.contains(w) {
                    need_index.insert(w.clone());
                }
            }
        }
        if !bodies.is_empty() {
            // the usual trip is not "late": those steps keep the server's time
            let late = if b.late_ms > 5_000 { b.late_ms } else { 0 };
            let n = bodies.len();
            match engine.commit_late(&actor, Some(format!("edge:{edge}:{}", b.seq)), bodies, late) {
                // it would fail each time it is sent, and hold up all that the machine did after it
                Err(e) if e == crate::engine::BROKEN => {
                    refused += n;
                    continue;
                }
                r => r?,
            };
        }
        for wt in gone {
            engine.forget_worktree(&wt);
            need_index.remove(&wt);
        }
    }
    // acknowledge only what the log holds: the edge drops acknowledged batches
    if !engine.wait_durable(engine.version(), 5_000) {
        return Err("storage did not confirm in time; retry".into());
    }
    if refused > 0 {
        eprintln!("state: refused {refused} event(s) from edge {edge} about agents or worktrees that are not on it");
    }
    Ok(json!({"need_index": need_index.into_iter().collect::<Vec<_>>(), "refused": refused, "seen": seen}))
}

/// Which files of a worktree's manifest the cloud does not know yet (by content hash).
pub fn manifest(engine: &Engine, edge: &str, body: &Value) -> Result<Value, String> {
    let wt = body["wt"].as_str().unwrap_or("");
    let repo = body["repo"].as_str().unwrap_or("");
    if !crate::push::describes(&crate::identities::machine(edge), wt, repo) {
        return Err("an edge may only describe its own worktrees".into());
    }
    let mut missing = Vec::new();
    let mut idx = engine.index.write().unwrap();
    for e in body["entries"].as_array().into_iter().flatten() {
        let (Some(rel), Some(hash)) = (e[0].as_str(), e[1].as_str()) else { continue };
        let res = crate::index::file_res(repo, rel);
        // an edge's claims about content only ever stand for that edge
        let key = format!("{edge}|{res}#{hash}");
        match idx.blobs.get(&key).cloned() {
            Some(f) => {
                idx.put(res, wt, f);
            }
            None => missing.push(rel.to_string()),
        }
    }
    Ok(json!({"missing": missing}))
}

pub fn files(engine: &Engine, edge: &str, body: &Value) -> Result<Value, String> {
    let wt = body["wt"].as_str().unwrap_or("").to_string();
    let repo = body["repo"].as_str().unwrap_or("");
    if !crate::push::describes(&crate::identities::machine(edge), &wt, repo) {
        return Err("an edge may only describe its own worktrees".into());
    }
    let mut idx = engine.index.write().unwrap();
    for f in body["files"].as_array().into_iter().flatten() {
        let Some(rel) = f["rel"].as_str() else { continue };
        let Ok(info) = serde_json::from_value::<FileInfo>(f["info"].clone()) else { continue };
        let res = crate::index::file_res(repo, rel);
        let a = Arc::new(info);
        idx.blobs.insert(format!("{edge}|{res}#{}", a.hash), a.clone());
        idx.put(res, &wt, a);
    }
    if body["done"] == json!(true) {
        idx.scanned.insert(wt);
    }
    engine.metrics.index_files.store(idx.file_count() as u64, Relaxed);
    Ok(json!({"ok": true}))
}

/// What an agent is told when something only the cloud decides (a lock, a task, a decision)
/// cannot be decided now.
pub fn unreachable_text(why: &str) -> String {
    format!("{UNREACHABLE} ({why}), so locks, tasks and decisions are unavailable for the moment. What you do is still recorded on this machine and reaches the team when the connection is back. Go on with work that needs no lock, and try again in a minute.")
}
