//! The engine: a single writer over the coordination log. Every mutation is a batch of events
//! appended in one SQLite transaction; each event is folded into the in-memory `State` and passed
//! to the reactor, whose derived events (conflicts, notifications, invalidations) join the same
//! transaction. Reads are served from memory.

use crate::housekeeping;
use crate::index::Index;
use crate::model::*;
use crate::persist;
use crate::settings::number;
use crate::store::{self, Log, Start, StoreCfg};
use crate::sync::{Mutex, RwLock};
use crate::traces::TraceDb;
pub use crate::traces::TraceRow;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use tokio::sync::broadcast;

thread_local! {
    /// Inside an RPC call (`with_staged_callers`): the registration of a caller met for the first
    /// time, waiting for the call's first step.
    static STAGED: std::cell::RefCell<Option<Option<(String, Vec<Body>)>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Tests: where the next steps of this thread hit a bug ("apply": after a step's first event).
    pub static BREAK: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// The bodies of a step, after a held-back registration if there is one.
fn with_staged(bodies: Vec<Body>) -> Vec<Body> {
    let staged = STAGED.with(|s| s.borrow_mut().as_mut().and_then(|slot| slot.take()));
    match staged {
        Some((_, mut first)) => {
            first.extend(bodies);
            first
        }
        None => bodies,
    }
}

/// How a step ends that State itself failed on: it would fail again.
pub const BROKEN: &str = "State failed on this step (a bug in State; its log says where)";
pub const OVERLAP_WINDOW: Ms = 2 * 3600 * 1000;
pub const READ_DEDUP: Ms = 30 * 60 * 1000;
pub const WRITE_DEDUP: Ms = 10 * 60 * 1000;

/// How long a lock outlives its owner's last sign of life (`STATE_LEASE_S`, default 15 min).
pub fn lease_ms() -> Ms {
    number::<i64>("STATE_LEASE_S", 15 * 60).clamp(30, 24 * 3600) * 1000
}

/// `STATE_LOCKS=warn|block`; the older `STATE_STRICT=0|1` still works.
pub fn locks_block() -> bool {
    match std::env::var("STATE_LOCKS").map(|v| v.to_ascii_lowercase()) {
        Ok(v) if v == "warn" || v == "advisory" => false,
        Ok(v) if v == "block" || v == "strict" => true,
        _ => std::env::var("STATE_STRICT").map(|v| v != "0").unwrap_or(true),
    }
}

const SNAPSHOT_EVERY: usize = 2000;
/// A snapshot is due once the events since the last one outweigh it: writing one costs its size,
/// not having it costs the replay of those events at the next start (about 10 µs each). At this
/// many bytes an event, a start replays for well under a second and a large state is not
/// rewritten all day.
const SNAPSHOT_BYTES_PER_EVENT: usize = 2000;
/// How many reactions one event may set off, directly or through others.
const REACTIONS_MAX: usize = 500;

/// The second copy of the state (`survey`) is given up when nobody has looked at it for this long.
const COPY_IDLE: Ms = 10 * 60 * 1000;

#[derive(Default)]
pub struct Metrics {
    pub hooks: AtomicU64,
    pub raw_bytes: AtomicU64,
    pub traces_written: AtomicU64,
    pub traces_merged: AtomicU64,
    pub traces_dropped: AtomicU64,
    /// edits refused at the hook (a lock or a freeze)
    pub refused: AtomicU64,
    pub trace_bytes: AtomicU64,
    pub events: AtomicU64,
    pub event_bytes: AtomicU64,
    pub derived: AtomicU64,
    pub coalesced: AtomicU64,
    pub notifications: AtomicU64,
    pub delivered: AtomicU64,
    pub conflicts: AtomicU64,
    pub git_scans: AtomicU64,
    pub fs_events: AtomicU64,
    pub git_scan_us: AtomicU64,
    pub index_files: AtomicU64,
    pub semantic_jobs: AtomicU64,
    pub semantic_dropped: AtomicU64,
    pub llm_calls: AtomicU64,
    pub llm_ms: AtomicU64,
    pub rpc: AtomicU64,
    pub snapshots: AtomicU64,
    /// steps that could not be recorded (the disk is full, the log is locked, a bug): nothing of
    /// them was kept, and whoever sent them was told
    pub failed_steps: AtomicU64,
    /// why the last of them could not be
    pub last_failed: Mutex<String>,
    /// events whose reactions were lost to a bug: the event stands, its news went to nobody
    pub failed_reactions: AtomicU64,
    /// events whose own reactions were dropped because the step's event they follow from had set
    /// off `REACTIONS_MAX` already
    pub reactions_cut: AtomicU64,
    /// what State put into agents' context through hooks, in bytes
    pub context_bytes: AtomicU64,
    /// a task claimed by someone else already: the second agent took another
    pub task_races: AtomicU64,
    /// a second "done" on one task: two agents did the same work, and the second was told
    pub dup_done: AtomicU64,
    /// what the file watcher cannot watch, and what to do about it; empty when all is well
    pub watch_problem: Mutex<String>,
}

/// A pause between two tool calls that is this long is not work.
const ACTIVE_GAP: Ms = 5 * 60_000;

#[derive(Default, Clone, serde::Serialize)]
pub struct AgentStats {
    pub tool_calls: u64,
    /// the time between its tool calls, where one came within `ACTIVE_GAP` of the last
    pub active_ms: Ms,
    pub errors: u64,
    pub last_tool: String,
    pub last_target: String,
    pub last_ts: Ms,
}

#[derive(Default)]
pub struct Live {
    pub traces: VecDeque<TraceRow>,
    pub agents: HashMap<String, AgentStats>,
    pub latencies_us: VecDeque<u64>,
    pub commit_us: VecDeque<u64>,
    pub warned: HashMap<String, Ms>,
    /// claim id -> when this machine last asked to renew it (an edge's replica lags its own asks)
    pub renewed: HashMap<String, Ms>,
    /// worktree -> the id its project had, the one it has now, and when this machine last said so to a
    /// cloud that has not answered yet (`Engine::place`)
    pub moving: HashMap<String, (String, String, Ms)>,
    /// agent -> (hash of the task list it was last shown, when)
    pub listed: HashMap<String, (u64, Ms)>,
    /// agent -> what it was shown of the notes and decisions (knowledge.rs)
    pub knows: HashMap<String, crate::knowledge::Knows>,
    /// agent -> when it last got the news that was neither urgent nor about what it was doing
    pub digest: HashMap<String, Ms>,
    /// agent -> what it was told in the last quiet period, and when (delivery.rs)
    pub heard: HashMap<String, HashMap<crate::delivery::Told, Ms>>,
    /// the shape of the last hook payloads (field names and small identifiers, never contents),
    /// to see what each agent actually sends
    pub shapes: VecDeque<serde_json::Value>,
    /// operator seat (one per folder) -> where it is in the log (see feed.rs)
    pub seats: HashMap<String, crate::feed::Seat>,
    /// session agent id -> its operator seat, for sessions that act as the human's assistant
    pub operators: HashMap<String, String>,
    /// agent -> its plan, where its tool changes one step at a time (hooks.rs)
    pub plans: HashMap<String, Vec<PlanItem>>,
    /// agent -> the process its session runs in (see callers.rs)
    pub processes: HashMap<String, crate::callers::Bound>,
    /// the id of an MCP call -> the agent that makes it, and when (see callers.rs)
    pub steps: HashMap<String, (String, Ms)>,
    /// the tool calls that ran lately: whose work a change on disk is
    pub ran: crate::steps::Steps,
    /// worktree -> tests and builds that ran there since its last scan (see broken.rs)
    pub checks: HashMap<String, Vec<crate::broken::Outcome>>,
    /// worktree -> what the green light remembers of it (light.rs)
    pub lights: HashMap<String, Arc<std::sync::Mutex<crate::light::Seat>>>,
    /// repository -> what holds for all its folders when work lands (light/repo.rs)
    pub repos: crate::light::repo::Repos,
    /// worktree -> what failed and passed for its agents since its last scan (see known.rs)
    pub fails: HashMap<String, Vec<crate::known::Step>>,
    /// project -> the sessions in whose runs many tests failed, and when last (see known.rs)
    pub red: HashMap<String, HashMap<String, Ms>>,
    /// folder and HEAD (or a commit) -> which commits its history has, and when HEAD had moved last
    pub reach: HashMap<String, (Ms, HashMap<String, bool>)>,
    /// agent -> notices this machine gives it itself, connected to a cloud (which takes none from it)
    pub aside: HashMap<String, Vec<Notification>>,
    /// agents that were told they work alone, and not yet that others came (see company.rs)
    pub alone: HashSet<String>,
    /// machine -> when its edge last asked for news (cloud)
    pub edges: HashMap<String, Ms>,
    /// method and `call_id` -> when it came and its answer, for a caller that never got it (spec
    /// RPC-8); whoever works on the call holds the answer's lock
    pub answered: HashMap<String, (Ms, Arc<Mutex<Option<serde_json::Value>>>)>,
}

impl Live {
    pub fn record_latency(&mut self, us: u64) {
        sample(&mut self.latencies_us, us);
    }
}

/// Add a time to the last ones, which `percentile` reads.
fn sample(times: &mut VecDeque<u64>, us: u64) {
    times.push_back(us);
    if times.len() > 4096 {
        times.pop_front();
    }
}

pub fn percentile(v: &VecDeque<u64>, p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    let mut s: Vec<u64> = v.iter().copied().collect();
    s.sort_unstable();
    s[((s.len() - 1) as f64 * p).round() as usize]
}

pub struct Inner {
    pub state: State,
    pub log: Log,
    /// events since the last snapshot, and how large that one was
    since_snapshot: usize,
    snapshot_bytes: usize,
    /// the most recent events, so history views never touch SQLite or re-parse JSON
    pub recent: VecDeque<Arc<Event>>,
    /// idempotency keys of recent steps: checked in memory, never with a database round trip
    pub idems: HashSet<String>,
}

impl Inner {
    fn new(start: Start) -> Inner {
        let recent: VecDeque<Arc<Event>> = start.recent.into_iter().rev().map(Arc::new).collect();
        let idems = idems(&recent);
        Inner { state: start.state, log: start.log, since_snapshot: start.replayed, snapshot_bytes: 0, recent, idems }
    }

    fn snapshot_due(&self) -> bool {
        self.since_snapshot >= SNAPSHOT_EVERY.max(self.snapshot_bytes / SNAPSHOT_BYTES_PER_EVENT)
    }
}

/// How often open problems are looked at again (`observe::look_again`).
const LOOK_AGAIN: Ms = 5 * 60_000;
const RECENT_MAX: usize = 20_000;
/// At this many idempotency keys, those of events no longer in `recent` are forgotten.
const IDEMS_MAX: usize = 50_000;

fn idems(recent: &VecDeque<Arc<Event>>) -> HashSet<String> {
    recent.iter().filter_map(|e| e.idem.clone()).collect()
}

/// The engine that keeps a repository, or None when it is the one asked.
pub type Keeper = Box<dyn Fn(&crate::git::GitInfo) -> Option<Arc<Engine>> + Send + Sync>;

pub struct Engine {
    pub inner: Mutex<Inner>,
    /// which notes have which words (noted.rs)
    pub noted: Mutex<crate::noted::Words>,
    /// the state as `survey` reads it, and when it last did
    copy: Mutex<(Option<State>, Ms)>,
    /// the log again, on a connection of its own: long reads of old events hold nobody up
    past: Mutex<Option<Log>>,
    cfg: StoreCfg,
    /// when the tick last looked for something to forget
    forgot: AtomicI64,
    /// when the tick last looked at the open problems again
    looked: AtomicI64,
    /// when the open recalls were last held against the index (`recall::look_again`)
    pub recalls_looked: AtomicI64,
    /// asks the snapshot writer for one
    snapshot_tx: mpsc::SyncSender<()>,
    pub index: RwLock<Index>,
    pub live: Mutex<Live>,
    pub metrics: Arc<Metrics>,
    pub bus: broadcast::Sender<String>,
    traces_tx: mpsc::SyncSender<TraceRow>,
    pub dir: PathBuf,
    pub started: Ms,
    pub replayed: usize,
    /// events of the log that could not be read, at this start or an earlier one, and were skipped
    pub skipped: usize,
    /// what a person should know of this State's files since it started, a sentence or two each
    problems: Mutex<Vec<String>>,
    pub git_cache: Mutex<HashMap<String, (Ms, Option<crate::git::GitInfo>)>>,
    pub scan_tx: Mutex<Option<tokio::sync::mpsc::Sender<String>>>,
    pub semantic_tx: Mutex<Option<tokio::sync::mpsc::Sender<crate::semantic::Job>>>,
    /// Another session's lock refuses the edit (the default), or only warns (`STATE_LOCKS=warn`).
    pub locks_block: AtomicBool,
    pub scan_lock: Mutex<()>,
    /// the last merge into the base tried for each worktree
    pub trials: Mutex<HashMap<String, crate::premerge::TrialRun>>,
    /// the last dashboard snapshot, serialized: (log version, when its build began, body); held
    /// while one is built, so there is one at a time
    pub snap_cache: Mutex<Option<(Seq, std::time::Instant, axum::body::Bytes)>>,
    pub wakes: Mutex<crate::wake::Wakes>,
    /// the impact map is the costliest read model: computed once per log version
    pub impact_cache: Mutex<Option<(Seq, Arc<serde_json::Value>)>>,
    /// cloud mode: the agents' machines are elsewhere; facts about their files come from edges
    pub remote: bool,
    pub remote_git: Mutex<HashMap<String, crate::git::GitInfo>>,
    pub persister: Option<Arc<persist::Persister>>,
    /// edge mode: this machine's name (prefixes its worktree ids) and the link to the cloud
    pub edge: Option<String>,
    pub follower: Mutex<Option<Arc<crate::edge::Follower>>>,
    /// on a machine in several workspaces: who keeps a repository, when it is not this engine (`hub.rs`)
    pub keeper: std::sync::OnceLock<Keeper>,
    /// what to add to this machine's clock to get the cloud's (0 where State is not shared)
    pub clock: AtomicI64,
}

pub struct Committed {
    pub events: Vec<Event>,
    pub duplicate: bool,
}

impl Committed {
    pub fn first_id(&self, kind: &str) -> Option<String> {
        self.events.iter().find_map(|e| match (&e.body, kind) {
            (Body::ClaimAcquired { claim }, "claim") => Some(claim.id.clone()),
            (Body::TaskCreated { task }, "task") => Some(task.id.clone()),
            (Body::DecisionRecorded { decision }, "decision") => Some(decision.id.clone()),
            (Body::MemoryStored { memory }, "memory") => Some(memory.id.clone()),
            _ => None,
        })
    }
}

/// Fill ids the caller (or the reactor) left empty: prefix + base36(seq).
fn assign_ids(body: &mut Body, seq: Seq) {
    match body {
        Body::ClaimAcquired { claim } if claim.id.is_empty() => claim.id = make_id("c", seq),
        Body::TaskCreated { task } if task.id.is_empty() => task.id = make_id("t", seq),
        Body::DecisionRecorded { decision } if decision.id.is_empty() => decision.id = make_id("d", seq),
        Body::MemoryStored { memory } if memory.id.is_empty() => memory.id = make_id("m", seq),
        Body::ConflictOpened { conflict } if conflict.id.is_empty() => conflict.id = make_id("x", seq),
        Body::Recalled { recall } if recall.id.is_empty() => recall.id = make_id("r", seq),
        Body::Notified { n } if n.id.is_empty() => n.id = make_id("n", seq),
        _ => {}
    }
}

fn within(res: &str) -> &str {
    res.strip_prefix("file:").map(|rest| rest.split_once('/').map(|x| x.1).unwrap_or(rest)).unwrap_or(res)
}

/// A resource in a text: a file by its path in the repository. A name is someone's words too
/// (`words.rs`): one that is not a single word stands in quotes.
pub fn short(res: &str) -> String {
    short_to(res, crate::words::SHORT)
}

pub fn short_to(res: &str, max: usize) -> String {
    crate::words::name(within(res), max)
}

/// A resource as a value in an answer's data, for the dashboard and for `replies.rs`, which shows
/// it with `short`: never part of a text.
pub fn bare(res: &str) -> String {
    crate::words::line(within(res), crate::words::SHORT)
}

fn skipped_text(n: usize) -> String {
    format!("{} of the log could not be read, so what {} recorded (a lock, a task, a decision) may be missing. After an upgrade or a downgrade, the State that wrote them reads them again; if state.db was damaged, a backup may still have them", crate::replies::plural(n, "event"), if n == 1 { "it" } else { "they" })
}

impl Engine {
    pub fn open(dir: &Path) -> anyhow_lite::Result<Arc<Engine>> {
        Self::open_cfg(dir, &StoreCfg::Sqlite, false)
    }

    /// `remote`: this engine serves machines it cannot see (cloud mode): no local git, no disk
    /// reads of agents' files — facts arrive from edge daemons.
    pub fn open_cfg(dir: &Path, cfg: &StoreCfg, remote: bool) -> anyhow_lite::Result<Arc<Engine>> {
        Self::open_full(dir, cfg, remote, None)
    }

    /// An edge of a cloud workspace: this machine's paths are named "<machine>:<path>" there.
    pub fn open_edge(dir: &Path, machine: &str) -> anyhow_lite::Result<Arc<Engine>> {
        Self::open_full(dir, &StoreCfg::Sqlite, false, Some(machine.to_string()))
    }

    fn open_full(dir: &Path, cfg: &StoreCfg, remote: bool, edge: Option<String>) -> anyhow_lite::Result<Arc<Engine>> {
        std::fs::create_dir_all(dir)?;
        // a remote log is written behind the engine by a persister that owns the workspace's
        // epoch; claim it before reading the log so an older server is fenced from then on
        let epoch = match cfg {
            StoreCfg::Postgres { url, workspace } => Some(persist::acquire_epoch(url, workspace)?),
            StoreCfg::Sqlite => None,
        };
        let mut problems = vec![];
        let mut start = store::start(dir, cfg, edge.is_some(), RECENT_MAX, &mut problems)?;
        let (replayed, skipped) = (start.replayed, start.skipped);
        if skipped > 0 {
            eprintln!("state: WARNING: {}: {}", dir.display(), skipped_text(skipped));
        }
        start.state.reindex();
        let traces = TraceDb::open(dir, &mut problems)?;
        let persister = match (cfg, epoch) {
            (StoreCfg::Postgres { url, workspace }, Some(epoch)) => Some(persist::Persister::start(url, workspace, epoch, start.state.version)?),
            _ => None,
        };
        let (bus, _) = broadcast::channel(1024);
        let (traces_tx, traces_rx) = mpsc::sync_channel::<TraceRow>(20_000);
        let (snapshot_tx, snapshot_rx) = mpsc::sync_channel::<()>(1);
        let engine = Arc::new(Engine {
            live: Mutex::new(Live { processes: if remote { HashMap::new() } else { crate::callers::load(dir) }, alone: if remote { HashSet::new() } else { crate::company::load(dir, &start.state) }, repos: if remote { HashMap::new() } else { crate::light::repo::load(dir) }, ..Default::default() }),
            inner: Mutex::new(Inner::new(start)),
            noted: Default::default(),
            copy: Mutex::new((None, 0)),
            past: Mutex::new(None),
            cfg: cfg.clone(),
            forgot: Default::default(),
            // (a minute after the start: by then the copies are indexed again)
            looked: (now_ms() - LOOK_AGAIN + 60_000).into(),
            recalls_looked: now_ms().into(),
            snapshot_tx,
            index: RwLock::new(Index::default()),
            metrics: Arc::new(Metrics::default()),
            bus,
            traces_tx,
            dir: dir.to_path_buf(),
            started: now_ms(),
            replayed,
            skipped,
            problems: Mutex::new(problems),
            git_cache: Mutex::new(HashMap::new()),
            scan_tx: Mutex::new(None),
            trials: Default::default(),
            semantic_tx: Mutex::new(None),
            locks_block: AtomicBool::new(locks_block()),
            scan_lock: Mutex::new(()),
            snap_cache: Mutex::new(None),
            wakes: Mutex::new(Default::default()),
            impact_cache: Mutex::new(None),
            remote,
            remote_git: Mutex::new(HashMap::new()),
            persister,
            edge,
            follower: Mutex::new(None),
            keeper: Default::default(),
            clock: Default::default(),
        });
        // (neither keeps the engine: both end with it)
        let metrics = engine.metrics.clone();
        std::thread::Builder::new().name("trace-writer".into()).spawn(move || traces.write(&metrics, traces_rx))?;
        let weak = Arc::downgrade(&engine);
        std::thread::Builder::new().name("snapshot-writer".into()).spawn(move || while snapshot_rx.recv().is_ok() {
            let Some(e2) = weak.upgrade() else { break };
            // (asked for again while the last one was being written)
            if e2.inner.lock().unwrap().snapshot_due() {
                e2.save_snapshot();
            }
        })?;
        Ok(engine)
    }

    /// What is lost or damaged here, for the health answer and `state status`: what it means, and what
    /// to do about it.
    pub fn problems(&self) -> Vec<String> {
        let mut out = self.problems.lock().unwrap().clone();
        if self.skipped > 0 {
            out.push(skipped_text(self.skipped));
        }
        let failed = self.metrics.failed_steps.load(Relaxed);
        if failed > 0 {
            out.push(format!("{} could not be recorded since State started, so what an agent did or asked for then is missing (the last time: {}). If the disk is full, make room; State goes on by itself", crate::replies::plural(failed as usize, "step"), self.metrics.last_failed.lock().unwrap()));
        }
        let follower = self.follower.lock().unwrap().clone();
        out.extend(follower.into_iter().flat_map(|f| f.problems()));
        out
    }

    pub fn version(&self) -> Seq {
        self.inner.lock().unwrap().state.version
    }

    /// Read the state under the writer lock: for a look at a few entries. Whatever goes through
    /// the whole workspace uses `survey`.
    pub fn read<T>(&self, f: impl FnOnce(&State) -> T) -> T {
        let g = self.inner.lock().unwrap();
        f(&g.state)
    }

    /// Read the state without holding the writer up: for the dashboard, a report, the attention
    /// queue, a snapshot. On a log of weeks these take long, and a hook that waits for them gives
    /// up, so that a locked file becomes editable. They read a second copy of the state, brought
    /// up to date with the steps recorded since it was last read.
    ///
    /// One at a time, so no survey inside a survey. The copy's lock comes before the index and
    /// the writer lock: never call this while holding either.
    pub fn survey<T>(&self, f: impl FnOnce(&State) -> T) -> T {
        let mut copy = self.copy.lock().unwrap();
        copy.1 = now_ms();
        // (taken out while it is brought up to date: a bug on the way must not leave half of it)
        let (mut state, missed) = {
            let had = copy.0.take();
            let g = self.inner.lock().unwrap();
            let first = g.recent.front().map(|e| e.seq).unwrap_or(g.state.version + 1);
            match had {
                Some(s) if s.version <= g.state.version && first <= s.version + 1 => {
                    let mut missed: Vec<Arc<Event>> = g.recent.iter().rev().take_while(|e| e.seq > s.version).cloned().collect();
                    missed.reverse();
                    (s, missed)
                }
                _ => (g.state.clone(), vec![]),
            }
        };
        for ev in missed {
            state.apply(&ev);
        }
        f(copy.0.insert(state))
    }

    /// Run an RPC call with first contacts held back (spec HTTP-5): a caller met for the first
    /// time is registered with the call's first step, or after the call if it appends nothing,
    /// and not at all if the call is refused.
    pub fn with_staged_callers<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        if STAGED.with(|s| s.borrow().is_some()) {
            return f(); // a call inside a call: the outer one decides
        }
        STAGED.with(|s| *s.borrow_mut() = Some(None));
        let r = f();
        let left = STAGED.with(|s| s.borrow_mut().take()).flatten();
        if let (Ok(_), Some((id, bodies))) = (&r, left) {
            self.commit(&id, None, bodies)?;
        }
        r
    }

    /// Hold back a first contact's registration until the call's first step; false outside a
    /// call (the caller then commits it at once).
    pub fn stage_caller(&self, id: &str, bodies: Vec<Body>) -> bool {
        STAGED.with(|s| match s.borrow_mut().as_mut() {
            Some(slot) => {
                *slot = Some((id.to_string(), bodies));
                true
            }
            None => false,
        })
    }

    /// The repository and worktree of a caller whose registration is held back.
    pub fn staged_place(&self, id: &str) -> Option<(Option<String>, Option<String>)> {
        STAGED.with(|s| {
            let s = s.borrow();
            let (_, bodies) = s.as_ref()?.as_ref()?;
            bodies.iter().find_map(|b| match b {
                Body::AgentSeen { agent, repo, worktree, .. } if agent == id => Some((repo.clone(), worktree.clone())),
                _ => None,
            })
        })
    }

    /// Append a batch atomically. `idem` makes the whole batch idempotent.
    pub fn commit(&self, actor: &str, idem: Option<String>, bodies: Vec<Body>) -> Result<Committed, String> {
        if bodies.is_empty() {
            return Ok(Committed { events: vec![], duplicate: false });
        }
        // on an edge the cloud decides: queue the step and let the replica catch up
        let follower = self.follower.lock().unwrap().clone();
        if let Some(f) = follower {
            let bodies = with_staged(bodies);
            f.note(self, &bodies);
            f.enqueue(actor, idem, bodies);
            return Ok(Committed { events: vec![], duplicate: false });
        }
        self.step(actor, idem, 0, |_| bodies)
    }

    /// The version of a file in a worktree that was last told (on an edge also what the cloud has not
    /// answered yet: `Follower::version`).
    pub fn told_version(&self, res: &str, wt: &str) -> Option<FileVer> {
        let follower = self.follower.lock().unwrap().clone();
        match follower {
            Some(f) => f.version(self, res, wt),
            None => self.read(|s| s.files.get(res)?.get(wt).cloned()),
        }
    }

    /// `commit` for a step that happened `late` ms ago, on a machine that could not send it then.
    pub fn commit_late(&self, actor: &str, idem: Option<String>, bodies: Vec<Body>, late: Ms) -> Result<Committed, String> {
        self.step(actor, idem, late, |_| bodies)
    }

    /// Check-and-append under the writer lock: `decide` sees the current state and returns the
    /// events to append (or none). This is what makes claims and task claiming atomic.
    pub fn commit_if(&self, actor: &str, decide: impl FnOnce(&State) -> Vec<Body>) -> Result<Vec<Event>, String> {
        self.step(actor, None, 0, decide).map(|c| c.events)
    }

    /// One step under the writer lock, recorded whole or not at all.
    fn step(&self, actor: &str, idem: Option<String>, late: Ms, decide: impl FnOnce(&State) -> Vec<Body>) -> Result<Committed, String> {
        let idx = self.index.read().unwrap();
        let mut g = self.inner.lock().unwrap();
        if self.persister.as_ref().is_some_and(|p| p.fenced.load(Relaxed)) {
            return Err("this workspace is now served by another server".into());
        }
        if let Some(k) = &idem {
            let logged = || match &g.log {
                Log::Sqlite(log) => log.has_idem(k).map_err(|e| e.to_string()),
                // (not asked: that would hold the writer lock for a round trip)
                Log::Postgres(_) => Ok(false),
            };
            if g.idems.contains(k) || logged()? {
                return Ok(Committed { events: vec![], duplicate: true });
            }
        }
        let bodies = decide(&g.state);
        if bodies.is_empty() {
            return Ok(Committed { events: vec![], duplicate: false });
        }
        let before = g.state.version;
        let done = catch_unwind(AssertUnwindSafe(|| self.commit_locked(&mut g, &idx, actor, idem, late, bodies)))
            .unwrap_or_else(|_| Err(BROKEN.into()));
        if let Err(e) = &done {
            self.metrics.failed_steps.fetch_add(1, Relaxed);
            *self.metrics.last_failed.lock().unwrap() = e.clone();
            eprintln!("state: a step of {actor} was not recorded: {e}");
            if g.state.version != before {
                Self::undo(&mut g);
            }
        }
        drop((g, idx));
        self.follow_names(done.iter().flatten().map(|e| &e.body));
        done.map(|events| Committed { events, duplicate: false })
    }

    /// Projects that got another id (`Worktree::was`): what is kept beside the state goes by it, too.
    fn follow_names<'a>(&self, bodies: impl Iterator<Item = &'a Body>) {
        for body in bodies {
            let Body::WorktreeState { wt: Worktree { was, repo, .. } } = body else { continue };
            if !was.is_empty() {
                self.index.write().unwrap().rename(was, repo);
                self.git_cache.lock().unwrap().retain(|_, (_, i)| i.as_ref().is_none_or(|i| i.repo != *was));
                self.remote_git.lock().unwrap().values_mut().filter(|i| i.repo == *was).for_each(|i| i.repo = repo.clone());
            }
        }
    }

    /// Take back a step that memory holds and the log does not: the state is rebuilt from the
    /// log, then from the steps a remote log has yet to receive.
    fn undo(g: &mut Inner) {
        match g.log.recover() {
            Ok((mut state, _)) => {
                for ev in g.recent.iter().filter(|ev| ev.seq > state.version).cloned().collect::<Vec<_>>() {
                    state.apply(&ev);
                }
                state.reindex();
                g.state = state;
            }
            Err(e) => eprintln!("state: could not rebuild the state from the log: {e}"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_locked(&self, g: &mut Inner, idx: &Index, actor: &str, idem: Option<String>, late: Ms, bodies: Vec<Body>) -> Result<Vec<Event>, String> {
        let bodies = with_staged(bodies);
        let t0 = std::time::Instant::now();
        // a late step keeps its own time, but the log's times never run backwards
        let now = now_ms();
        let ts = if late > 0 { g.recent.back().map(|e| (now - late).max(e.ts).min(now)).unwrap_or(now) } else { now };
        let events = self.fold(&mut g.state, idx, actor, idem, ts, bodies);
        // the whole step (the change and everything the reactor derived from it) lands atomically:
        // synchronously in a local file, or write-behind (one group commit) for a remote log
        match &self.persister {
            Some(p) => p.submit(events.clone()),
            None => {
                self.metrics.event_bytes.fetch_add(g.log.file()?.append(&events).map_err(|e| e.to_string())? as u64, Relaxed);
            }
        }
        self.remember(g, &events);
        let kinds: BTreeSet<&str> = events.iter().map(|e| e.body.kind()).collect();
        let _ = self.bus.send(json!({"v": g.state.version, "kinds": kinds}).to_string());
        let us = t0.elapsed().as_micros() as u64;
        if let Some(mut live) = self.live.try_lock() {
            sample(&mut live.commit_us, us);
        }
        Ok(events)
    }

    /// Make events of a step's bodies and fold them into the state, one by one, each followed by
    /// what the reactor derives from it.
    fn fold(&self, state: &mut State, idx: &Index, actor: &str, mut idem: Option<String>, ts: Ms, bodies: Vec<Body>) -> Vec<Event> {
        struct Next {
            body: Body,
            derived: bool,
            cause: Option<Seq>,
            /// which of the step's bodies it is, or follows from
            origin: usize,
        }
        // how many reactions each body of the step may still set off: that stops a chain that feeds
        // itself, and one event's many never use up the next one's
        let mut budget = vec![REACTIONS_MAX; bodies.len()];
        let mut queue: VecDeque<Next> = bodies.into_iter().enumerate().map(|(origin, body)| Next { body, derived: false, cause: None, origin }).collect();
        let mut last_touch: Option<(String, Seq)> = None;
        let mut out: Vec<Event> = Vec::new();
        while let Some(Next { mut body, derived, mut cause, origin }) = queue.pop_front() {
            let seq = state.version + 1;
            assign_ids(&mut body, seq);
            match &body {
                Body::Touched { resource, .. } => last_touch = Some((resource.clone(), seq)),
                // a contract change follows from the edit just before it in the same step
                Body::ContractChanged { resource, .. } if cause.is_none() => cause = last_touch.as_ref().filter(|(r, _)| r == resource).map(|(_, touch)| *touch),
                _ => {}
            }
            let actor = if derived { "reactor" } else { actor };
            let ev = Event { seq, ts, v: SCHEMA_VERSION, actor: actor.to_string(), idem: idem.take(), cause, body };
            #[cfg(test)]
            BREAK.with(|b| assert!(b.get() != Some("apply") || out.is_empty(), "a bug while a step is applied"));
            state.apply(&ev);
            self.count(&ev, derived);
            let news = self.react(state, idx, &ev);
            if budget[origin] > 0 {
                budget[origin] = budget[origin].saturating_sub(news.len());
                let root = ev.cause.unwrap_or(ev.seq);
                queue.extend(news.into_iter().map(|body| Next { body, derived: true, cause: Some(root), origin }));
            } else if !news.is_empty() {
                self.metrics.reactions_cut.fetch_add(1, Relaxed);
            }
            out.push(ev);
        }
        out
    }

    /// What follows from an event. A bug there costs its news, not the event: the reactor only
    /// reads the state.
    fn react(&self, state: &State, idx: &Index, ev: &Event) -> Vec<Body> {
        let news = catch_unwind(AssertUnwindSafe(|| {
            #[cfg(test)]
            BREAK.with(|b| assert!(b.get() != Some("react"), "a bug in the reactor"));
            crate::reactor::react(state, idx, ev)
        }));
        news.unwrap_or_else(|_| {
            self.metrics.failed_reactions.fetch_add(1, Relaxed);
            vec![]
        })
    }

    fn count(&self, ev: &Event, derived: bool) {
        if derived {
            self.metrics.derived.fetch_add(1, Relaxed);
        }
        match &ev.body {
            Body::Notified { .. } => self.metrics.notifications.fetch_add(1, Relaxed),
            Body::ConflictOpened { .. } => self.metrics.conflicts.fetch_add(1, Relaxed),
            _ => return,
        };
    }

    /// Keep a recorded step at hand: its events, its idempotency key, and how far the last snapshot
    /// is behind.
    fn remember(&self, g: &mut Inner, events: &[Event]) {
        self.metrics.events.fetch_add(events.len() as u64, Relaxed);
        g.recent.extend(events.iter().cloned().map(Arc::new));
        // (what a database that is behind has not taken yet is to be had here only)
        let logged = |seq: Seq| self.persister.as_ref().is_none_or(|p| seq <= p.durable());
        while g.recent.len() > RECENT_MAX && logged(g.recent[0].seq) {
            g.recent.pop_front();
        }
        g.idems.extend(events.iter().filter_map(|e| e.idem.clone()));
        if g.idems.len() > IDEMS_MAX.max(2 * g.recent.len()) {
            g.idems = idems(&g.recent);
        }
        g.since_snapshot += events.len();
        if g.snapshot_due() {
            let _ = self.snapshot_tx.try_send(());
        }
    }

    /// Newest-first events with seq < `before`, from memory when it covers them. (An edge has no log
    /// of its own: what its memory lacks it asks of the cloud and keeps. Never in a hook.)
    pub fn history_before(&self, before: Seq, limit: usize) -> Vec<Arc<Event>> {
        let (mut got, first): (Vec<Arc<Event>>, Seq) = {
            let g = self.inner.lock().unwrap();
            (g.recent.iter().rev().filter(|e| e.seq < before).take(limit).cloned().collect(), g.recent.front().map(|e| e.seq).unwrap_or(if self.edge.is_some() { g.state.version + 1 } else { 0 }))
        };
        // enough, or memory reaches back to the first event: no need for the database
        if got.len() < limit && first > 1 {
            let left = limit - got.len();
            let follower = self.follower.lock().unwrap().clone();
            if let Some(f) = follower {
                let older = f.before(before.min(first), left);
                self.remember_older(&older);
                got.extend(older.into_iter().rev().map(Arc::new));
                return got;
            }
            got.extend(self.past(|log| log.events_before(before.min(first), left)).into_iter().map(Arc::new));
        }
        got
    }

    /// Old events, read from the log without the writer lock.
    fn past(&self, read: impl FnOnce(&mut Log) -> Result<Vec<Event>, String>) -> Vec<Event> {
        let mut past = self.past.lock().unwrap();
        if past.is_none() {
            *past = Log::open_cfg(&self.dir, &self.cfg).ok();
        }
        let got = past.as_mut().map(read);
        if let Some(Err(e)) = &got {
            // the next read opens it again
            eprintln!("state: reading old events failed: {e}");
            *past = None;
        }
        got.and_then(|r| r.ok()).unwrap_or_default()
    }

    /// Edge: events from before those in memory, the oldest first. A copy of the state comes without.
    /// Only those that lead up to it: a new copy may have been taken since they were asked for, and what
    /// is missing in between would be missed by nobody.
    pub fn remember_older(&self, events: &[Event]) {
        let mut g = self.inner.lock().unwrap();
        for ev in events.iter().rev() {
            let first = g.recent.front().map_or(g.state.version + 1, |e| e.seq);
            if ev.seq + 1 == first && g.recent.len() < RECENT_MAX {
                g.recent.push_front(Arc::new(ev.clone()));
            }
        }
    }

    /// Up to where the past is not at hand: an edge knows what came with its copy of the state and
    /// since. 0 where State has its log.
    pub fn forgotten(&self) -> Seq {
        let g = self.inner.lock().unwrap();
        if self.edge.is_none() { 0 } else { g.recent.front().map_or(g.state.version, |e| e.seq - 1) }
    }

    /// Oldest-first events with seq > `since`, from memory when it covers them (an edge has no more).
    pub fn history_after(&self, since: Seq, limit: usize) -> Vec<Arc<Event>> {
        let recent = |since: Seq, limit: usize| -> Option<Vec<Arc<Event>>> {
            let g = self.inner.lock().unwrap();
            let covered = self.edge.is_some() || g.recent.front().map(|e| e.seq <= since + 1).unwrap_or(true);
            covered.then(|| g.recent.iter().filter(|e| e.seq > since).take(limit).cloned().collect())
        };
        if let Some(got) = recent(since, limit) {
            return got;
        }
        let mut got: Vec<Arc<Event>> = self.past(|log| log.events_after(since, limit)).into_iter().map(Arc::new).collect();
        // where the log ends for now (a remote one is written behind), memory goes on
        if let Some(last) = got.last().map(|e| e.seq).filter(|_| got.len() < limit) {
            got.extend(recent(last, limit - got.len()).unwrap_or_default());
        }
        got
    }

    /// The last seq before `ts` (the log's times never run backwards): where a period begins.
    pub fn seq_before(&self, ts: Ms) -> Seq {
        let (mut before, mut after) = (0, self.version() + 1);
        while after - before > 1 {
            let middle = before + (after - before) / 2;
            match self.history_after(middle - 1, 1).first() {
                Some(e) if e.ts < ts => before = e.seq,
                _ => after = middle,
            }
        }
        before
    }

    /// Edge: fold events from the cloud into the replica (no reactor: the cloud already reacted).
    pub fn apply_remote(&self, events: Vec<Event>) {
        if events.is_empty() {
            return;
        }
        let renamed: Vec<Body> = events.iter().map(|e| &e.body).filter(|b| matches!(b, Body::WorktreeState { wt } if !wt.was.is_empty())).cloned().collect();
        let version = {
            let mut g = self.inner.lock().unwrap();
            for ev in events {
                if ev.seq <= g.state.version {
                    continue;
                }
                g.state.apply(&ev);
                g.recent.push_back(Arc::new(ev));
            }
            while g.recent.len() > RECENT_MAX {
                g.recent.pop_front();
            }
            g.state.version
        };
        self.follow_names(renamed.iter());
        let _ = self.bus.send(json!({"v": version, "kinds": ["remote"]}).to_string());
    }

    /// Edge: start the replica from the cloud's current state.
    pub fn replace_state(&self, state: State) {
        {
            let mut copy = self.copy.lock().unwrap();
            let mut g = self.inner.lock().unwrap();
            copy.0 = None;
            g.recent.clear();
            g.state = state;
            g.state.reindex();
        }
        // (kept by version, which may now be another state's)
        *self.snap_cache.lock().unwrap() = None;
        *self.impact_cache.lock().unwrap() = None;
    }

    /// Edge: the cloud goes on with another log than the one this machine followed. What is
    /// remembered here by a place in it, or by an id made of one, is of things that are no more.
    pub fn forget_places(&self) {
        let version = self.version();
        let mut live = self.live.lock().unwrap();
        live.knows.clear();
        live.renewed.clear();
        live.seats.values_mut().for_each(|s| s.seq = s.seq.min(version));
    }

    /// Whether the log has this event. (One it has and cannot read is taken for it.)
    pub fn holds(&self, p: Place) -> bool {
        // another server that takes over may have written on: this one is behind then, in the same log
        if p.seq > self.version() && self.persister.is_some() {
            return self.past(|log| log.events_before(p.seq + 1, 1)).first().is_some_and(|e| (e.seq, e.ts) == (p.seq, p.ts));
        }
        p.seq <= self.version() && self.history_before(p.seq + 1, 1).first().is_none_or(|e| e.seq != p.seq || e.ts == p.ts)
    }

    /// A path as the shared state names it: on an edge, prefixed with the machine's name.
    pub fn ns(&self, path: &str) -> String {
        match &self.edge {
            Some(e) if !path.is_empty() && !path.starts_with(&format!("{e}:")) => format!("{e}:{path}"),
            _ => path.to_string(),
        }
    }

    /// The time by the clock that leases run by: the cloud's, on an edge.
    pub fn now(&self) -> Ms {
        now_ms() + self.clock.load(Relaxed)
    }

    /// On an edge that lost the cloud: what that means for an agent, in a sentence or two.
    pub fn cut_off(&self) -> Option<String> {
        self.follower.lock().unwrap().clone()?.cut_off()
    }

    /// Whether a path of the shared state is on this machine (always, where State is not shared).
    pub fn here(&self, path: &str) -> bool {
        self.edge.as_ref().map(|e| path.starts_with(&crate::identities::machine(e))).unwrap_or(true)
    }

    /// A state path back to this machine's disk path.
    pub fn real(&self, path: &str) -> String {
        match &self.edge {
            Some(e) => path.strip_prefix(&format!("{e}:")).unwrap_or(path).to_string(),
            None => path.to_string(),
        }
    }

    /// The highest seq the log is known to hold (on a local file: everything).
    pub fn durable_seq(&self) -> Seq {
        match &self.persister {
            Some(p) => p.durable(),
            None => self.version(),
        }
    }

    /// Wait until the durable log holds `seq` (immediately true for a local file).
    pub fn wait_durable(&self, seq: Seq, timeout_ms: u64) -> bool {
        match &self.persister {
            Some(p) => p.wait(seq, std::time::Duration::from_millis(timeout_ms)),
            None => true,
        }
    }

    pub fn snapshot_now(&self) {
        self.save_snapshot();
        self.wait_durable(self.version(), 5_000);
    }

    /// Put the state into the log as a snapshot; the writer waits only while SQLite takes it.
    fn save_snapshot(&self) {
        let (version, data) = self.survey(|s| (s.version, serde_json::to_vec(s)));
        let Ok(data) = data else { return };
        let mut g = self.inner.lock().unwrap();
        // (one that fails is tried again after as many events, not on every step)
        g.since_snapshot = g.state.version.saturating_sub(version) as usize;
        g.snapshot_bytes = data.len();
        let saved = match &self.persister {
            Some(p) => {
                p.snapshot(version, data);
                true
            }
            None => g.log.file().is_ok_and(|log| log.put_snapshot(version, &data).is_ok()),
        };
        if saved {
            self.metrics.snapshots.fetch_add(1, Relaxed);
        }
    }

    pub fn trace(&self, row: TraceRow) {
        {
            let mut live = self.live.lock().unwrap();
            let st = live.agents.entry(row.agent.clone()).or_default();
            st.tool_calls += 1;
            if row.status == "error" {
                st.errors += 1;
            }
            if !row.tool.is_empty() {
                st.last_tool = row.tool.clone();
                st.last_target = row.target.clone();
            }
            if st.last_ts > 0 && (0..ACTIVE_GAP).contains(&(row.ts - st.last_ts)) {
                st.active_ms += row.ts - st.last_ts;
            }
            st.last_ts = row.ts;
            live.traces.push_front(row.clone());
            live.traces.truncate(400);
        }
        // backpressure lands on telemetry only: a full queue drops raw traces, never coordination events
        if self.traces_tx.try_send(row).is_err() {
            self.metrics.traces_dropped.fetch_add(1, Relaxed);
        }
    }

    pub fn request_scan(&self, worktree: &str) {
        if let Some(tx) = self.scan_tx.lock().unwrap().as_ref() {
            let _ = tx.try_send(worktree.to_string());
        }
    }

    /// A worktree is gone: drop what this process remembers of it, so that a new one in the same
    /// place starts afresh.
    pub fn forget_worktree(&self, wt: &str) {
        self.index.write().unwrap().forget(wt);
        self.trials.lock().unwrap().remove(wt);
        self.live.lock().unwrap().lights.remove(wt);
        self.git_cache.lock().unwrap().remove(&self.real(wt));
        self.remote_git.lock().unwrap().retain(|_, i| i.toplevel != wt);
        if let Some(f) = self.follower.lock().unwrap().as_ref() {
            f.forget(wt);
        }
    }

    pub fn submit_semantic(&self, job: crate::semantic::Job) {
        if let Some(tx) = self.semantic_tx.lock().unwrap().as_ref() {
            if tx.try_send(job).is_ok() {
                self.metrics.semantic_jobs.fetch_add(1, Relaxed);
            } else {
                self.metrics.semantic_dropped.fetch_add(1, Relaxed);
            }
        }
    }

    /// What time alone brings about (`housekeeping`), every few seconds.
    pub fn tick(&self) {
        self.look_here();
        self.tick_at(now_ms());
    }

    /// The part of it that needs this machine's processes and files: a cloud keeps the time of its
    /// edges, and leaves this to each of them.
    pub fn look_here(&self) {
        crate::callers::bury(self);
        let now = now_ms();
        if now - self.looked.load(Relaxed) > LOOK_AGAIN {
            self.looked.store(now, Relaxed);
            crate::observe::look_again(self);
        }
    }

    pub fn tick_at(&self, now: Ms) {
        if let Some(mut copy) = self.copy.try_lock() {
            if copy.1 < now - COPY_IDLE {
                copy.0 = None;
            }
        }
        let bodies = self.read(|s| {
            let mut due = housekeeping::due(s, now);
            // once a day, and after a start
            if now - self.forgot.load(Relaxed) > housekeeping::DAY {
                self.forgot.store(now, Relaxed);
                due.extend(housekeeping::left_behind(s, now));
            }
            due
        });
        if !bodies.is_empty() {
            let _ = self.commit("system", None, bodies);
        }
    }

    pub fn storage_bytes(&self) -> Value {
        let size = |n: &str| {
            let base = std::fs::metadata(self.dir.join(n)).map(|m| m.len()).unwrap_or(0);
            let wal = std::fs::metadata(self.dir.join(format!("{n}-wal"))).map(|m| m.len()).unwrap_or(0);
            base + wal
        };
        json!({"state_db": size("state.db"), "traces_db": size("traces.db")})
    }
}

/// Tiny error type so the binary does not need anyhow.
pub mod anyhow_lite {
    pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
}
