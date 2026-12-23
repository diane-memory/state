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
//! decided; the edge proxies those requests and waits for the answer. What it takes from an edge is
//! in `intake.rs`.

use crate::engine::Engine;
use crate::git::GitInfo;
use crate::analyze::FileInfo;
use crate::model::*;
use crate::sync::Mutex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::RecvTimeoutError;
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
    /// how far this machine's copy of the cloud's log was: the ids in `bodies` are of that log
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knows: Option<Place>,
}

/// Whether an event names a thing by an id, which is made of its place in the log.
fn names_an_id(b: &Body) -> bool {
    matches!(b, Body::Acked { .. } | Body::ClaimRenewed { .. } | Body::ClaimBlocked { .. } | Body::ConflictChecked { .. })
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

/// Whether a call failed because the cloud did not answer it, and not because it refused.
pub fn silent(e: &str) -> bool {
    e.starts_with(NO_ANSWER) || e.starts_with(UNREACHABLE)
}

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
/// transaction (a burst of hooks costs one write). What the disk does not take (it is full) stays
/// and is tried again; `unsaved` says why while it lasts.
/// Without `db` (it could not be opened) it is opened when that works.
fn outbox_writer(dir: std::path::PathBuf, mut db: Option<rusqlite::Connection>, rx: std::sync::mpsc::Receiver<StoreOp>, unsaved: Arc<Mutex<Option<String>>>, problems: Arc<Mutex<Vec<String>>>) {
    // batch -> what is on disk of it once this is written (None: nothing)
    let mut due: BTreeMap<u64, Option<String>> = BTreeMap::new();
    loop {
        let op = if due.is_empty() && db.is_some() { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { rx.recv_timeout(Duration::from_secs(1)) };
        if matches!(op, Err(RecvTimeoutError::Disconnected)) {
            return;
        }
        for op in op.into_iter().chain(rx.try_iter().take(5_000)) {
            match op {
                StoreOp::Put(b) => drop(serde_json::to_string(&b).map(|j| due.insert(b.seq, Some(j)))),
                StoreOp::Del(seqs) => due.extend(seqs.into_iter().map(|s| (s, None))),
            }
        }
        if db.is_none() {
            // (what is in it is in `due` too)
            db = open_outbox(&dir, &mut problems.lock().unwrap()).0.ok();
        }
        // (why it cannot be opened was said)
        let Some(db) = db.as_mut() else { continue };
        let said = write_outbox(db, &due).err().map(|e| e.to_string());
        if said.is_none() {
            due.clear();
        }
        let mut unsaved = unsaved.lock().unwrap();
        match (&said, unsaved.is_some()) {
            (Some(e), false) => eprintln!("state edge: the outbox cannot be written to disk ({e}); its steps are kept in memory, and written once it can"),
            (None, true) => eprintln!("state edge: the outbox is on disk again"),
            _ => {}
        }
        *unsaved = said;
    }
}

fn write_outbox(db: &mut rusqlite::Connection, due: &BTreeMap<u64, Option<String>>) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    for (seq, batch) in due {
        match batch {
            Some(j) => tx.execute("INSERT OR REPLACE INTO outbox(seq, batch) VALUES(?1, ?2)", rusqlite::params![*seq as i64, j])?,
            None => tx.execute("DELETE FROM outbox WHERE seq=?1", [*seq as i64])?,
        };
    }
    tx.commit()
}

/// The outbox in `dir` and the batches in it, oldest first; those also when it cannot be written to.
/// From a damaged one the batches that can be read go into a new one, and `problems` says so.
fn open_outbox(dir: &std::path::Path, problems: &mut Vec<String>) -> (Result<rusqlite::Connection, String>, Vec<String>) {
    const TABLE: &str = "CREATE TABLE IF NOT EXISTS outbox(seq INTEGER PRIMARY KEY, batch TEXT NOT NULL);";
    let open = || -> rusqlite::Result<rusqlite::Connection> {
        let db = rusqlite::Connection::open(dir.join("outbox.db"))?;
        db.execute_batch(&format!("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; {TABLE}"))?;
        Ok(db)
    };
    if let Err(e) = crate::store::finish_replace(dir, "outbox.db") {
        return (Err(e), vec![]);
    }
    // (until something in it is damaged)
    let read = |db: &rusqlite::Connection, order: &str, left: &mut BTreeMap<i64, String>| -> rusqlite::Result<()> {
        let mut st = db.prepare(&format!("SELECT seq, batch FROM outbox ORDER BY seq {order}"))?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            // (text that is none any more: one batch, not the file; whoever reads it says so)
            if let Ok(seq) = r.get(0) {
                left.insert(seq, r.get(1).unwrap_or_default());
            }
        }
        Ok(())
    };
    let mut left = BTreeMap::new();
    let why = match open().and_then(|db| read(&db, "ASC", &mut left).inspect_err(|_| drop(read(&db, "DESC", &mut left))).map(|_| db)) {
        Ok(db) => return (Ok(db), left.into_values().collect()),
        Err(e) => e.to_string(),
    };
    if !crate::store::damaged(&why) {
        return (Err(why), left.into_values().collect());
    }
    left.retain(|_, j| !j.is_empty());
    // (the damaged one goes only when what was read is on disk again)
    let copy = || -> rusqlite::Result<()> {
        let mut db = rusqlite::Connection::open(crate::store::beside(dir, "outbox.db"))?;
        db.execute_batch(TABLE)?;
        write_outbox(&mut db, &left.iter().map(|(seq, j)| (*seq as u64, Some(j.clone()))).collect())
    };
    let replaced = copy().map_err(|e| e.to_string()).and_then(|_| crate::store::replace(dir, "outbox.db"));
    let aside = match replaced {
        Ok(aside) => aside,
        Err(e) => {
            crate::store::beside(dir, "outbox.db");
            return (Err(format!("outbox.db is damaged, and a new one cannot be written: {e}")), left.into_values().collect());
        }
    };
    problems.push(format!("outbox.db, the steps that wait for the team's server, was damaged ({why}): {} could be read and will be sent, others may be missing in the team's log. The damaged file is kept as {aside} in {}", crate::replies::plural(left.len(), "step"), dir.display()));
    (open().map_err(|e| e.to_string()), left.into_values().collect())
}

/// The wait between two tries, longer each time.
struct Pause(Duration);

impl Pause {
    fn new() -> Pause {
        Pause(Duration::from_millis(200))
    }

    fn sleep(&mut self) {
        std::thread::sleep(self.0);
        self.0 = (self.0 * 2).min(Duration::from_secs(5));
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
    /// why the outbox is not on disk now, if it isn't
    unsaved: Arc<Mutex<Option<String>>>,
    /// what was wrong with the outbox when this daemon opened it
    problems: Arc<Mutex<Vec<String>>>,
    cv: Condvar,
    next_seq: AtomicU64,
    pending_index: Mutex<Vec<IndexDelta>>,
    pending_git: Mutex<HashMap<String, GitInfo>>,
    announce: Mutex<VecDeque<GitInfo>>,
    announced: Mutex<HashSet<String>>,
    /// overlays over the replica while it catches up with what this edge just sent
    recent_touch: Mutex<HashMap<(String, String), Ms>>,
    /// (file, worktree) → the version this machine told last and the replica does not show yet (None:
    /// the file is gone), and when it told
    said: Mutex<HashMap<(String, String), (Option<FileVer>, Ms)>>,
    pub delivered: Mutex<HashSet<String>>,
    /// (kind, cwd) → agent id this edge registered, until the replica has it, and when it last took a step
    pub local_agents: Mutex<HashMap<(String, String), (String, Ms)>>,
    /// calls the cloud did not answer: (method and parameters) → (their `call_id`, when)
    unanswered: Mutex<HashMap<String, (String, Ms)>>,
    pub connected: AtomicBool,
    pub sent: AtomicU64,
    pub dropped: AtomicU64,
    /// when a question last got no answer (`ask`)
    unheard: AtomicI64,
    /// when the cloud last answered the downlink (0: not since this daemon started)
    heard: AtomicI64,
    started: Ms,
    /// which start of the cloud answered last (0: none yet)
    boot: AtomicI64,
    /// wake-ups up to this event have been seen to; one is new when its number or its time is
    woke: Mutex<Place>,
    /// how far the replica is, for the steps queued now
    place: Mutex<Option<Place>>,
    /// the cloud's last answer was that this machine's token doesn't work
    token_refused: AtomicBool,
}

impl Follower {
    pub fn new(upstream: &str, token: &str, name: &str) -> Arc<Follower> {
        // batch numbers only need to grow: start from the clock so a restart never reuses one
        Arc::new(Follower {
            upstream: upstream.trim_end_matches('/').to_string(),
            token: Mutex::new(token.to_string()),
            http: ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(3)).max_idle_connections_per_host(4).build(),
            name: name.to_string(),
            out: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            next_seq: AtomicU64::new(now_ms() as u64 * 1000),
            store: Mutex::new(None),
            unsaved: Default::default(),
            problems: Default::default(),
            pending_index: Mutex::new(Vec::new()),
            pending_git: Mutex::new(HashMap::new()),
            announce: Mutex::new(VecDeque::new()),
            announced: Mutex::new(HashSet::new()),
            recent_touch: Mutex::new(HashMap::new()),
            said: Default::default(),
            delivered: Mutex::new(HashSet::new()),
            local_agents: Mutex::new(HashMap::new()),
            unanswered: Mutex::new(HashMap::new()),
            connected: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            unheard: AtomicI64::new(0),
            heard: AtomicI64::new(0),
            started: now_ms(),
            boot: AtomicI64::new(0),
            woke: Default::default(),
            place: Default::default(),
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
        let open = matches!(&r, Err(e) if silent(e) || crate::errors::code(axum::http::StatusCode::BAD_REQUEST, e) == "unavailable");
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

    /// A question about what the cloud knows and this machine does not. Not asked while the link is
    /// down, nor right after one that got no answer: the answer from here may need the log too, and whoever
    /// waits for it (`mcp::CALL_MS`) has waited once already.
    pub fn ask(&self, method: &str, params: Value) -> Result<Value, String> {
        if self.cut_off().is_some() || now_ms() - self.unheard.load(Relaxed) < CALL_WAIT.as_millis() as Ms {
            return Err(unreachable_text("no contact"));
        }
        let r = self.rpc(method, params, CALL_WAIT);
        if r.as_ref().is_err_and(|e| silent(e)) {
            self.unheard.store(now_ms(), Relaxed);
        }
        r
    }

    /// Up to `limit` events before `before` from the cloud's log, the oldest first; none when it
    /// does not answer.
    pub fn before(&self, before: Seq, limit: usize) -> Vec<Event> {
        let limit = limit.min(5_000) as u64;
        let since = before.saturating_sub(limit + 1);
        let v = self.ask("log.after", json!({"since": since, "limit": limit.min(before.saturating_sub(1))})).unwrap_or_default();
        v["events"].as_array().into_iter().flatten().filter_map(|e| serde_json::from_value(e.clone()).ok()).filter(|e: &Event| e.seq < before).collect()
    }

    /// Queue a step for the cloud. Called instead of committing locally.
    pub fn enqueue(&self, actor: &str, idem: Option<String>, mut bodies: Vec<Body>) {
        let mut index = std::mem::take(&mut *self.pending_index.lock().unwrap());
        // what this machine keeps to itself never enters the outbox
        let w = crate::withhold::withhold();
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
        let batch = Batch { seq: self.next_seq.fetch_add(1, Relaxed), actor: actor.to_string(), idem, bodies, index, git, at: now, late_ms: 0, knows: *self.place.lock().unwrap() };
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
        // (opening it says when there is no such folder)
        let _ = std::fs::create_dir_all(dir);
        let (db, found) = open_outbox(dir, &mut self.problems.lock().unwrap());
        *self.unsaved.lock().unwrap() = db.as_ref().err().cloned();
        let mut left: Vec<Batch> = found.iter().filter_map(|j| serde_json::from_str(j).ok()).collect();
        let n = left.len();
        if n < found.len() {
            self.problems.lock().unwrap().push(format!("{} that waited for the team's server cannot be read by this State, so the team does not get them. They stay in outbox.db in {}: a State that can read them (a newer one, after a downgrade) sends them", crate::replies::plural(found.len() - n, "step"), dir.display()));
        }
        // sessions are introduced (`introduce`) before their work, whenever that was queued
        left.sort_by_key(|b| !(b.knows.is_none() && !b.bodies.is_empty() && b.bodies.iter().all(|x| matches!(x, Body::AgentSeen { .. }))));
        if let Some(top) = left.iter().map(|b| b.seq).max() {
            // batch numbers are idempotency keys on the cloud: never reuse one
            self.next_seq.fetch_max(top + 1, Relaxed);
        }
        let (tx, rx) = std::sync::mpsc::channel::<StoreOp>();
        if db.is_err() {
            // (there is no telling what of it is on disk)
            left.iter().for_each(|b| drop(tx.send(StoreOp::Put(b.clone()))));
        }
        {
            let mut q = self.out.lock().unwrap();
            for b in left.into_iter().rev() {
                q.push_front(b);
            }
        }
        let (db, failed) = match db {
            Ok(db) => (Some(db), None),
            Err(e) => (None, Some(e)),
        };
        let (dir, unsaved, problems) = (dir.to_path_buf(), self.unsaved.clone(), self.problems.clone());
        std::thread::Builder::new().name("edge-outbox".into()).spawn(move || outbox_writer(dir, db, rx, unsaved, problems)).map_err(|e| e.to_string())?;
        *self.store.lock().unwrap() = Some(tx);
        self.cv.notify_one();
        failed.map_or(Ok(n), Err)
    }

    /// The version of a file that was last told: by a step that waits here, or that the replica does
    /// not show yet, else as the replica has it. What is compared with the replica alone is found
    /// changed at every look, for as long as the cloud does not answer.
    pub fn version(&self, engine: &Engine, res: &str, wt: &str) -> Option<FileVer> {
        let said = self.said.lock().unwrap().get(&(res.to_string(), wt.to_string())).map(|(v, _)| v.clone());
        said.unwrap_or_else(|| engine.read(|s| s.files.get(res)?.get(wt).cloned()))
    }

    /// These steps are told: what they make of the files, as `State::apply` does it.
    pub fn note(&self, engine: &Engine, bodies: &[Body]) {
        for b in bodies {
            let (Body::Touched { resource, worktree: Some(wt), .. } | Body::ContractChanged { resource, worktree: Some(wt), .. }) = b else { continue };
            let mut v = self.version(engine, resource, wt);
            match b {
                Body::Touched { action, .. } if action == "delete" => v = None,
                Body::Touched { file: Some(f), .. } => {
                    let same = f.exports.is_empty() && v.as_ref().is_some_and(|v| v.contract == f.contract);
                    let exports = if same { v.unwrap_or_default().exports } else { f.exports.clone() };
                    v = Some(FileVer { exports, ..f.clone() });
                }
                Body::ContractChanged { contract, exports, .. } => {
                    let f = v.get_or_insert_with(Default::default);
                    (f.contract, f.exports) = (contract.clone(), exports.clone());
                }
                _ => continue,
            }
            self.said.lock().unwrap().insert((resource.clone(), wt.clone()), (v, now_ms()));
        }
    }

    /// After a start: what an earlier run told and did not get to the cloud (`attach_store`) is told.
    pub fn recall(&self, engine: &Engine) {
        let left: Vec<Body> = self.out.lock().unwrap().iter().flat_map(|b| b.bodies.clone()).collect();
        self.note(engine, &left);
    }

    /// Wait until the cloud has everything queued so far, `wait` at most: a call that follows on what
    /// was queued must not arrive before it.
    pub fn settle(&self, wait: Duration) {
        let (top, until) = (self.next_seq.load(Relaxed), std::time::Instant::now() + wait);
        while self.out.lock().unwrap().front().map(|b| b.seq < top).unwrap_or(false) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// What is lost or in danger of the steps that wait (`Engine::problems`).
    pub fn problems(&self) -> Vec<String> {
        let mut out = self.problems.lock().unwrap().clone();
        if let Some(why) = self.unsaved.lock().unwrap().as_ref() {
            out.push(format!("the steps that wait for the team's server ({} now) cannot be written to disk ({why}): they are kept in memory, and a restart of State before they are sent loses them. If the disk is full, make room; State goes on by itself", self.queued()));
        }
        let dropped = self.dropped.load(Relaxed);
        if dropped > 0 {
            out.push(format!("{} for the team's server had to be dropped since State started: more waited than fit, or the server could not take them", crate::replies::plural(dropped as usize, "step")));
        }
        out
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
        let mut entries: Vec<(String, FileInfo)> = {
            let idx = engine.index.read().unwrap();
            let prefix = format!("file:{}/", info.repo);
            idx.files
                .iter()
                .filter_map(|(res, m)| m.get(&info.toplevel).and_then(|f| res.strip_prefix(&prefix).map(|rel| (rel.to_string(), (**f).clone()))))
                .collect()
        };
        // (what this machine keeps to itself, as in `enqueue`)
        let w = crate::withhold::withhold();
        entries.iter_mut().for_each(|(_, f)| w.file(f));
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
        let mut pause = Pause::new();
        let mut most = PUSH_MAX;
        loop {
            {
                let q = self.out.lock().unwrap();
                if q.is_empty() && self.announce.lock().unwrap().is_empty() {
                    let _ = self.cv.wait_timeout(q, Duration::from_secs(1)).unwrap();
                }
            }
            // index manifests go first: the cloud needs them to see dependencies
            let new: Vec<GitInfo> = self.announce.lock().unwrap().drain(..).collect();
            for info in new {
                if let Err(e) = self.sync_index(&engine, &info) {
                    if self.connected.swap(false, Relaxed) {
                        eprintln!("state edge: index sync for {} failed, trying again until it works: {e}", info.toplevel);
                    }
                    self.announce.lock().unwrap().push_back(info);
                    pause.sleep();
                }
            }
            // let a burst of hook events coalesce into one request
            std::thread::sleep(Duration::from_millis(4));
            let batches = self.next_push(most);
            if batches.is_empty() {
                continue;
            }
            match self.post("/v1/edge/push", &json!({"batches": batches})) {
                Ok(r) => {
                    self.leave_outbox(&batches);
                    most = (most * 2).min(PUSH_MAX);
                    pause = Pause::new();
                    self.connected.store(true, Relaxed);
                    self.sent.fetch_add(batches.len() as u64, Relaxed);
                    self.pushed(&engine, &r["result"]);
                }
                // a request the cloud will never take: send less at a time until the one batch it
                // is about stands alone, and drop only that one
                Err(e) if never_taken(&e) && batches.len() > 1 => most = batches.len() / 2,
                Err(e) if never_taken(&e) => {
                    eprintln!("state edge: the cloud can't take a step of {}, dropping it: {}", batches[0].actor, e.chars().take(200).collect::<String>());
                    self.dropped.fetch_add(1, Relaxed);
                    self.leave_outbox(&batches);
                }
                // it came back from its backup: the downlink takes its snapshot meanwhile
                Err(e) if e.starts_with("409: ") => {
                    self.drop_old_ids();
                    pause.sleep();
                }
                Err(e) => {
                    if self.connected.swap(false, Relaxed) {
                        eprintln!("state edge: cloud unreachable ({e}); queueing locally");
                    }
                    pause.sleep();
                }
            }
        }
    }

    /// The oldest batches that wait, `most` of them and up to ~2 MB (the cloud refuses bodies over
    /// its limit), each with how long it waited.
    fn next_push(&self, most: usize) -> Vec<Batch> {
        let q = self.out.lock().unwrap();
        let mut out = Vec::new();
        let mut bytes = 0usize;
        for b in q.iter().take(most) {
            bytes += serde_json::to_vec(b).map(|v| v.len()).unwrap_or(0);
            if !out.is_empty() && bytes > 2_000_000 {
                break;
            }
            out.push(Batch { late_ms: if b.at > 0 { (now_ms() - b.at).max(0) } else { 0 }, ..b.clone() });
        }
        out
    }

    fn leave_outbox(&self, batches: &[Batch]) {
        let done: HashSet<u64> = batches.iter().map(|b| b.seq).collect();
        self.out.lock().unwrap().retain(|b| !done.contains(&b.seq));
        if let Some(tx) = self.store.lock().unwrap().as_ref() {
            let _ = tx.send(StoreOp::Del(done.into_iter().collect()));
        }
    }

    /// The steps that wait were made under another log than the cloud has now. The events about an
    /// id of that log go: a message is told again, a lock renewed again. The work itself stays.
    fn drop_old_ids(&self) {
        let now = *self.place.lock().unwrap();
        let store = self.store.lock().unwrap().clone();
        for b in self.out.lock().unwrap().iter_mut().filter(|b| b.knows != now) {
            b.bodies.retain(|x| !names_an_id(x));
            b.knows = now;
            if let Some(tx) = &store {
                let _ = tx.send(StoreOp::Put(b.clone()));
            }
        }
    }

    /// The sessions of this machine that the replica knows and the cloud, which came back from its
    /// backup, does not: they are introduced before what waits, or it would not take their work.
    fn introduce(&self, engine: &Engine, theirs: &State) {
        let bodies: Vec<Body> = engine.read(|s| {
            let unknown = s.agents.values().filter(|a| a.status != "ended" && engine.here(&a.cwd) && !theirs.agents.contains_key(&a.id)).cloned();
            unknown.map(|a| Body::AgentSeen { agent: a.id, kind: a.kind, name: a.name, session: a.session, cwd: a.cwd, repo: a.repo, worktree: a.worktree, branch: a.branch }).collect()
        });
        if bodies.is_empty() {
            return;
        }
        let batch = Batch { seq: self.next_seq.fetch_add(1, Relaxed), actor: "git".into(), idem: None, bodies, index: vec![], git: vec![], at: now_ms(), late_ms: 0, knows: None };
        if let Some(tx) = self.store.lock().unwrap().as_ref() {
            let _ = tx.send(StoreOp::Put(batch.clone()));
        }
        self.out.lock().unwrap().push_front(batch);
        self.cv.notify_one();
    }

    /// What the cloud said to a push it took.
    fn pushed(&self, engine: &Engine, said: &Value) {
        if let Some(k) = said["refused"].as_u64().filter(|k| *k > 0) {
            eprintln!("state edge: the cloud refused {k} event(s): they are about agents or folders it does not count as this machine's (\"{}\"), or it is older than this State, or failed on them (its log says where)", self.name);
        }
        // the cloud lost a worktree's index (restart): send it again
        self.index_again(engine, said["need_index"].as_array().into_iter().flatten().filter_map(|v| v.as_str()));
    }

    fn index_again<'a>(&self, engine: &Engine, worktrees: impl Iterator<Item = &'a str>) {
        for wt in worktrees {
            self.announced.lock().unwrap().remove(wt);
            if let Some(info) = engine.git_info(&engine.real(wt)) {
                self.announce(&info);
            }
        }
    }

    /// Downlink: keep the replica current (snapshot once, then every event after it).
    pub fn downlink(self: Arc<Self>, engine: Arc<Engine>, rt: tokio::runtime::Handle) {
        let mut another = false;
        loop {
            let mut said = false;
            let boot = loop {
                match self.start_over(&engine, another) {
                    Ok(boot) => break boot,
                    // once, not every 2 s for a night without the server
                    Err(e) if !said => {
                        eprintln!("state edge: waiting for the cloud ({e})");
                        said = true;
                    }
                    Err(_) => {}
                }
                std::thread::sleep(Duration::from_secs(2));
            };
            self.missed_wakes(&engine, &rt);
            another = self.follow(&engine, &rt, boot);
        }
    }

    /// Take the cloud's snapshot for the replica; `another`: of another log than it had. Returns
    /// which start of the cloud it is from.
    fn start_over(&self, engine: &Engine, another: bool) -> Result<Option<i64>, String> {
        let v = self.rpc("log.snapshot", json!({}), Duration::from_secs(60))?;
        let state: State = serde_json::from_value(v["state"].clone()).map_err(|e| format!("this State cannot read its snapshot: {e}"))?;
        self.introduce(engine, &state);
        // a lock table State's proved steps could not have built is not taken: the replica then
        // folds the cloud's log from its start
        engine.replace_state(state.loaded(now_ms()).unwrap_or_else(|| {
            eprintln!("state edge: the cloud's snapshot holds a lock table State's steps could not have built; following its log from the start");
            State::default()
        }));
        self.follows(engine);
        if another {
            self.drop_old_ids();
            self.delivered.lock().unwrap().clear();
            engine.forget_places();
        }
        self.answered(engine, &v);
        engine.snapshot_now();
        Ok(v["boot"].as_i64())
    }

    /// Steps queued from now on are made under the replica as it is.
    pub fn follows(&self, engine: &Engine) {
        *self.place.lock().unwrap() = engine.read(State::place);
    }

    /// The link is up; leases run by the server's clock, whatever this machine's says. One that was
    /// started again knows no file: it gets the index of every copy here, also where nobody edits now.
    fn answered(&self, engine: &Engine, v: &Value) {
        if let Some(boot) = v["boot"].as_i64() {
            let had = self.boot.swap(boot, Relaxed);
            if had != 0 && had != boot {
                let here: Vec<String> = engine.index.read().unwrap().scanned.iter().cloned().collect();
                self.index_again(engine, here.iter().map(String::as_str));
            }
        }
        self.heard.store(now_ms(), Relaxed);
        if let Some(theirs) = v["now"].as_i64() {
            engine.clock.store(theirs - now_ms(), Relaxed);
        }
    }

    /// Asked without waiting for news: whether the cloud is there, and still the same one. In a quiet
    /// night a new one would show with the first event otherwise, which it could not react to as it should.
    fn greet(&self, engine: &Engine) {
        if let Ok(v) = self.rpc("log.after", json!({"since": engine.version(), "limit": 0}), CALL_WAIT) {
            self.answered(engine, &v);
        }
    }

    /// The wake-ups asked while this machine did not listen: a snapshot holds no requests, so the
    /// last events are read once after it. They stay in memory: the human's assistant goes on from
    /// where it was in the log.
    fn missed_wakes(&self, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
        let since = engine.version().saturating_sub(2_000);
        if let Ok(v) = self.rpc("log.after", json!({"since": since, "limit": 2_000}), Duration::from_secs(60)) {
            let events: Vec<Event> = v["events"].as_array().into_iter().flatten().filter_map(|e| serde_json::from_value(e.clone()).ok()).collect();
            engine.remember_older(&events);
            self.run_wakes(engine, rt, &events);
        }
    }

    /// Wake-ups asked of this machine's agents run here, each once, only on a person's (or a
    /// supervisor's) word, and only soon after it: a CLI that starts by itself a day later, on a
    /// message that is no longer true, is not what they asked for.
    fn run_wakes(&self, engine: &Arc<Engine>, rt: &tokio::runtime::Handle, events: &[Event]) {
        let prefix = crate::identities::machine(&self.name);
        for (i, ev) in events.iter().enumerate() {
            {
                let mut woke = self.woke.lock().unwrap();
                if ev.seq <= woke.seq && ev.ts <= woke.ts {
                    continue;
                }
                *woke = Place { seq: ev.seq.max(woke.seq), ts: ev.ts.max(woke.ts) };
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
                        let _ = eng.commit(&agent, None, vec![Body::Wake { agent: agent.clone(), by: by.as_str().into(), text: String::new(), phase: "failed".into(), detail: why }]);
                    }
                });
            }
        }
    }

    /// Fold the cloud's events into the replica until something does not line up (a gap, a
    /// cloud restart, an event this version cannot read); then the caller starts over. Returns
    /// whether the cloud has another log now.
    fn follow(&self, engine: &Arc<Engine>, rt: &tokio::runtime::Handle, mut boot: Option<i64>) -> bool {
        let (mut saved, mut saved_at) = (engine.version(), now_ms());
        loop {
            // the copy a restart without the cloud works from: pauses, freezes and locks still hold
            if engine.version() != saved && now_ms() - saved_at > 60_000 {
                engine.snapshot_now();
                (saved, saved_at) = (engine.version(), now_ms());
            }
            let (since, ts) = engine.read(|s| (s.version, s.place().map(|p| p.ts)));
            let Ok(v) = self.rpc("state.wait", json!({"since": since, "ts": ts, "timeout_s": 25, "events": true, "limit": 5000}), Duration::from_secs(35)) else {
                std::thread::sleep(Duration::from_secs(2));
                self.greet(engine);
                continue;
            };
            self.answered(engine, &v);
            let cloud_boot = v["boot"].as_i64();
            let restarted = boot.is_some() && cloud_boot.is_some() && boot != cloud_boot;
            boot = cloud_boot.or(boot);
            // (a server from before it could say so: a log that ends before what this machine has
            // is another)
            if v["other_log"] == json!(true) || restarted && v["version"].as_u64().is_some_and(|n| n < since) {
                eprintln!("state edge: {} came back with an older log (restored from a backup?): what the team did after that is gone there; following it from a fresh snapshot, and sending what waits here", self.upstream);
                return true;
            }
            let raw = v["events"].as_array().cloned().unwrap_or_default();
            let events: Vec<Event> = raw.iter().filter_map(|e| serde_json::from_value(e.clone()).ok()).collect();
            let gap = events.len() != raw.len() || events.windows(2).any(|w| w[1].seq != w[0].seq + 1) || events.first().map(|e| e.seq != since + 1).unwrap_or(false);
            if restarted || gap {
                eprintln!("state edge: replica out of line with the cloud ({}); taking a fresh snapshot", if gap { "gap" } else { "cloud restarted" });
                return false;
            }
            self.run_wakes(engine, rt, &events);
            engine.apply_remote(events);
            self.follows(engine);
            self.retire_overlays(engine);
            if engine.version() == since {
                self.greet(engine);
            }
        }
    }

    /// The replica now has what we sent: forget the overlay entries older than its view.
    fn retire_overlays(&self, engine: &Engine) {
        let cutoff = now_ms() - 120_000;
        self.recent_touch.lock().unwrap().retain(|_, t| *t > cutoff);
        // (or the cloud did not take it, and never will)
        let sent = self.out.lock().unwrap().is_empty();
        let told = self.said.lock().unwrap().clone();
        let there = |v: &Option<FileVer>, has: Option<&FileVer>| match (v, has) {
            (Some(v), Some(h)) => v.hash == h.hash && (v.contract == h.contract || !crate::analyze::comparable(&v.contract, &h.contract)),
            (v, h) => v.is_none() && h.is_none(),
        };
        let over: Vec<_> = engine.read(|s| told.into_iter().filter(|((res, wt), (v, at))| there(v, s.files.get(res).and_then(|m| m.get(wt))) || sent && *at < cutoff).collect());
        let mut said = self.said.lock().unwrap();
        for (k, (_, at)) in over {
            if said.get(&k).is_some_and(|(_, last)| *last == at) {
                said.remove(&k);
            }
        }
        drop(said);
        let mut acked = self.delivered.lock().unwrap().clone();
        engine.read(|s| acked.retain(|id| s.notifications.get(id).is_some_and(|n| n.acked)));
        self.delivered.lock().unwrap().retain(|id| !acked.contains(id));
    }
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

/// What an agent is told when something only the cloud decides (a lock, a task, a decision)
/// cannot be decided now.
fn unreachable_text(why: &str) -> String {
    format!("{UNREACHABLE} ({why}), so locks, tasks and decisions are unavailable for the moment. What you do is still recorded on this machine and reaches the team when the connection is back. Go on with work that needs no lock, and try again in a minute.")
}
