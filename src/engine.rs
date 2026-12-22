//! The engine: a single writer over the coordination log. Every mutation is a batch of events
//! appended in one SQLite transaction; each event is folded into the in-memory `State` and passed
//! to the reactor, whose derived events (conflicts, notifications, invalidations) join the same
//! transaction. Reads are served from memory.

use crate::index::Index;
use crate::model::*;
use crate::store::{Log, TraceDb};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use crate::sync::{Mutex, RwLock};
use std::panic::{catch_unwind, AssertUnwindSafe};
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

/// A lease's length in words.
fn span(ms: Ms) -> String {
    if ms < 120_000 { format!("{} s", ms / 1000) } else { format!("{} min", ms / 60_000) }
}

/// How long a lock outlives its owner's last sign of life (`STATE_LEASE_S`, default 15 min).
pub fn lease_ms() -> Ms {
    std::env::var("STATE_LEASE_S").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(15 * 60).clamp(30, 24 * 3600) * 1000
}

/// `STATE_LOCKS=warn|block`; the older `STATE_STRICT=0|1` still works.
pub fn locks_block() -> bool {
    match std::env::var("STATE_LOCKS").map(|v| v.to_ascii_lowercase()) {
        Ok(v) if v == "warn" || v == "advisory" => false,
        Ok(v) if v == "block" || v == "strict" => true,
        _ => std::env::var("STATE_STRICT").map(|v| v != "0").unwrap_or(true),
    }
}

/// How long an agent holds a task before it is asked whether to split it (`STATE_TASK_NUDGE_MIN`,
/// default 10).
pub fn task_nudge_ms() -> Ms {
    std::env::var("STATE_TASK_NUDGE_MIN").ok().and_then(|v| v.parse::<f64>().ok()).map(|m| (m * 60_000.0) as Ms).unwrap_or(10 * 60_000).max(60_000)
}

pub const IDLE_AFTER: Ms = 15 * 60 * 1000;
pub const ENDED_AFTER: Ms = 3 * 3600 * 1000;
const SNAPSHOT_EVERY: usize = 2000;
/// A snapshot is due once the events since the last one outweigh it: writing one costs its size,
/// not having it costs the replay of those events at the next start (about 10 µs each). At this
/// many bytes an event, a start replays for well under a second and a large state is not
/// rewritten all day.
const SNAPSHOT_BYTES_PER_EVENT: usize = 2000;
/// How many reactions one event may set off, directly or through others.
const REACTIONS_MAX: usize = 500;

/// How long the state keeps what sessions that ended left behind: unread messages, the files they
/// read and changed, problems among them (`STATE_KEEP_DAYS`, default 7; 0 keeps all of it). The
/// log always has everything.
fn keep_ms() -> Ms {
    std::env::var("STATE_KEEP_DAYS").ok().and_then(|v| v.parse::<f64>().ok()).map(|d| (d * 86_400_000.0) as Ms).unwrap_or(7 * 86_400_000)
}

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

#[derive(Clone, Debug, serde::Serialize)]
pub struct TraceRow {
    pub ts: Ms,
    pub agent: String,
    pub hook: String,
    pub tool: String,
    pub target: String,
    pub status: String,
    pub detail: String,
    pub raw_bytes: usize,
}

#[derive(Default, Clone, serde::Serialize)]
pub struct AgentStats {
    pub tool_calls: u64,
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
    /// agent -> (hash of the task list it was last shown, when)
    pub listed: HashMap<String, (u64, Ms)>,
    /// agent -> what it was shown of the notes and decisions (knowledge.rs)
    pub knows: HashMap<String, crate::knowledge::Knows>,
    /// agent -> when it last got the news that was neither urgent nor about what it was doing
    pub digest: HashMap<String, Ms>,
    /// agent -> coalescing key -> when it was last delivered as urgent: the same subject is urgent
    /// once per quiet period, later changes to it wait for the digest
    pub urgent: HashMap<String, HashMap<String, Ms>>,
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
    /// folder and HEAD (or a commit) -> which commits its history has, and when HEAD had moved last
    pub reach: HashMap<String, (Ms, HashMap<String, bool>)>,
    /// agent -> notices this machine gives it itself, connected to a cloud (which takes none from it)
    pub aside: HashMap<String, Vec<Notification>>,
    /// machine -> when its edge last asked for news (cloud)
    pub edges: HashMap<String, Ms>,
    /// method and `call_id` -> when it came and its answer, for a caller that never got it (spec
    /// RPC-8); whoever works on the call holds the answer's lock
    pub answered: HashMap<String, (Ms, Arc<Mutex<Option<serde_json::Value>>>)>,
}

impl Live {
    pub fn record_latency(&mut self, us: u64) {
        self.latencies_us.push_back(us);
        if self.latencies_us.len() > 4096 {
            self.latencies_us.pop_front();
        }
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
    pub idems: std::collections::HashSet<String>,
}

impl Inner {
    fn snapshot_due(&self) -> bool {
        self.since_snapshot >= SNAPSHOT_EVERY.max(self.snapshot_bytes / SNAPSHOT_BYTES_PER_EVENT)
    }
}

const RECENT_MAX: usize = 20_000;

pub struct Engine {
    pub inner: Mutex<Inner>,
    /// the state as `survey` reads it, and when it last did
    copy: Mutex<(Option<State>, Ms)>,
    /// the log again, on a connection of its own: long reads of old events hold nobody up
    past: Mutex<Option<Log>>,
    cfg: crate::store::StoreCfg,
    /// when the tick last looked for something to forget
    forgot: std::sync::atomic::AtomicI64,
    /// asks the snapshot writer for one
    snapshot_tx: mpsc::SyncSender<()>,
    pub index: RwLock<Index>,
    pub live: Mutex<Live>,
    pub metrics: Metrics,
    pub bus: broadcast::Sender<String>,
    traces_tx: mpsc::SyncSender<TraceRow>,
    pub dir: PathBuf,
    pub started: Ms,
    pub replayed: usize,
    /// events after the snapshot that could not be read on start and were skipped
    pub skipped: usize,
    pub git_cache: Mutex<HashMap<String, (Ms, Option<crate::git::GitInfo>)>>,
    pub scan_tx: Mutex<Option<tokio::sync::mpsc::Sender<String>>>,
    pub semantic_tx: Mutex<Option<tokio::sync::mpsc::Sender<crate::semantic::Job>>>,
    /// Another session's lock refuses the edit (the default), or only warns (`STATE_LOCKS=warn`).
    pub locks_block: std::sync::atomic::AtomicBool,
    pub scan_lock: Mutex<()>,
    /// the last merge into the base tried for each worktree
    pub trials: Mutex<HashMap<String, crate::git::TrialRun>>,
    /// the last dashboard snapshot, serialized: (log version, when its build began, body); held
    /// while one is built, so there is one at a time
    pub snap_cache: Mutex<Option<(Seq, std::time::Instant, axum::body::Bytes)>>,
    pub wakes: Mutex<crate::wake::Wakes>,
    /// the impact map is the costliest read model: computed once per log version
    pub impact_cache: Mutex<Option<(Seq, Arc<serde_json::Value>)>>,
    /// cloud mode: the agents' machines are elsewhere; facts about their files come from edges
    pub remote: bool,
    pub remote_git: Mutex<HashMap<String, crate::git::GitInfo>>,
    pub persister: Option<Arc<crate::persist::Persister>>,
    /// edge mode: this machine's name (prefixes its worktree ids) and the link to the cloud
    pub edge: Option<String>,
    pub follower: Mutex<Option<Arc<crate::edge::Follower>>>,
    /// what to add to this machine's clock to get the cloud's (0 where State is not shared)
    pub clock: std::sync::atomic::AtomicI64,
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

impl Engine {
    pub fn open(dir: &Path) -> anyhow_lite::Result<Arc<Engine>> {
        Self::open_cfg(dir, &crate::store::StoreCfg::Sqlite, false)
    }

    /// `remote`: this engine serves machines it cannot see (cloud mode): no local git, no disk
    /// reads of agents' files — facts arrive from edge daemons.
    pub fn open_cfg(dir: &Path, cfg: &crate::store::StoreCfg, remote: bool) -> anyhow_lite::Result<Arc<Engine>> {
        Self::open_full(dir, cfg, remote, None)
    }

    /// An edge of a cloud workspace: this machine's paths are named "<machine>:<path>" there.
    pub fn open_edge(dir: &Path, machine: &str) -> anyhow_lite::Result<Arc<Engine>> {
        Self::open_full(dir, &crate::store::StoreCfg::Sqlite, false, Some(machine.to_string()))
    }

    fn open_full(dir: &Path, cfg: &crate::store::StoreCfg, remote: bool, edge: Option<String>) -> anyhow_lite::Result<Arc<Engine>> {
        std::fs::create_dir_all(dir)?;
        // a remote log is written behind the engine by a persister that owns the workspace's
        // epoch; claim it before reading the log so an older server is fenced from then on
        let epoch = match cfg {
            crate::store::StoreCfg::Postgres { url, workspace } => Some(crate::persist::acquire_epoch(url, workspace)?),
            crate::store::StoreCfg::Sqlite => None,
        };
        let mut log = Log::open_cfg(dir, cfg)?;
        let (mut state, replayed, skipped) = log.recover_counted()?;
        if skipped > 0 {
            eprintln!("state: WARNING: {skipped} event(s) in {} could not be read and were skipped: the state lacks their effects (a lock, a task or a decision may be missing). This usually follows an upgrade that changed an event's shape; the events stay in the log.", dir.display());
        }
        state.reindex();
        let persister = match (cfg, epoch) {
            (crate::store::StoreCfg::Postgres { url, workspace }, Some(epoch)) => Some(crate::persist::Persister::start(url, workspace, epoch, state.version)?),
            _ => None,
        };
        let (bus, _) = broadcast::channel(1024);
        let (traces_tx, traces_rx) = mpsc::sync_channel::<TraceRow>(20_000);
        let (snapshot_tx, snapshot_rx) = mpsc::sync_channel::<()>(1);
        let engine = Arc::new(Engine {
            inner: Mutex::new({
                let mut recent: VecDeque<Arc<Event>> = log.events_before(u64::MAX / 2, RECENT_MAX).unwrap_or_default().into_iter().map(Arc::new).collect();
                recent.make_contiguous().reverse();
                let idems = recent.iter().filter_map(|e| e.idem.clone()).collect();
                Inner { state, log, since_snapshot: replayed, snapshot_bytes: 0, recent, idems }
            }),
            copy: Mutex::new((None, 0)),
            past: Mutex::new(None),
            cfg: cfg.clone(),
            forgot: Default::default(),
            snapshot_tx,
            index: RwLock::new(Index::default()),
            live: Mutex::new(Live { processes: if remote { HashMap::new() } else { crate::callers::load(dir) }, ..Default::default() }),
            metrics: Metrics::default(),
            bus,
            traces_tx,
            dir: dir.to_path_buf(),
            started: now_ms(),
            replayed,
            skipped,
            git_cache: Mutex::new(HashMap::new()),
            scan_tx: Mutex::new(None),
            trials: Default::default(),
            semantic_tx: Mutex::new(None),
            locks_block: std::sync::atomic::AtomicBool::new(locks_block()),
            scan_lock: Mutex::new(()),
            snap_cache: Mutex::new(None),
            wakes: Mutex::new(Default::default()),
            impact_cache: Mutex::new(None),
            remote,
            remote_git: Mutex::new(HashMap::new()),
            persister,
            edge,
            follower: Mutex::new(None),
            clock: Default::default(),
        });
        let tdb = TraceDb::open(dir)?;
        let e2 = engine.clone();
        std::thread::Builder::new().name("trace-writer".into()).spawn(move || trace_writer(e2, tdb, traces_rx))?;
        let e2 = engine.clone();
        std::thread::Builder::new().name("snapshot-writer".into()).spawn(move || while snapshot_rx.recv().is_ok() {
            // (asked for again while the last one was being written)
            if e2.inner.lock().unwrap().snapshot_due() {
                e2.save_snapshot();
            }
        })?;
        Ok(engine)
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
            f.enqueue(actor, idem, with_staged(bodies));
            return Ok(Committed { events: vec![], duplicate: false });
        }
        self.step(actor, idem, 0, |_| bodies)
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
        if self.persister.as_ref().map(|p| p.fenced.load(Relaxed)).unwrap_or(false) {
            return Err("this workspace is now served by another server".into());
        }
        if let Some(k) = &idem {
            let seen = g.idems.contains(k) || (self.persister.is_none() && g.log.seq_for_idem(k).map_err(|e| e.to_string())?.is_some());
            if seen {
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
            eprintln!("state: a step of {actor} was not recorded: {e}");
            if g.state.version != before {
                Self::undo(&mut g);
            }
        }
        done.map(|events| Committed { events, duplicate: false })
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
        let Inner { state, log, since_snapshot, recent, idems, .. } = g;
        let mut fresh: Vec<Arc<Event>> = Vec::new();
        // how many reactions each event of the step may still set off, directly or through others:
        // that stops a chain that feeds itself, and one event's many never use up the next one's
        let mut budget = vec![REACTIONS_MAX; bodies.len()];
        // (body, derived, cause, which event of the step it is or follows from)
        let mut queue: VecDeque<(Body, bool, Option<Seq>, usize)> = bodies.into_iter().enumerate().map(|(i, b)| (b, false, None, i)).collect();
        let mut last_touch: Option<(String, Seq)> = None;
        let mut out = Vec::new();
        let mut first = true;
        // a late step keeps its own time, but the log's times never run backwards
        let now = now_ms();
        let ts = if late > 0 { recent.back().map(|e| (now - late).max(e.ts).min(now)).unwrap_or(now) } else { now };
        while let Some((mut body, derived, mut cause, origin)) = queue.pop_front() {
            let seq = state.version + 1;
            assign_ids(&mut body, seq);
            // a contract change follows from the edit just before it in the same step
            if let Body::ContractChanged { resource, .. } = &body {
                if let Some((r, s0)) = &last_touch {
                    if r == resource && cause.is_none() {
                        cause = Some(*s0);
                    }
                }
            }
            if let Body::Touched { resource, .. } = &body {
                last_touch = Some((resource.clone(), seq));
            }
            let ev = Event {
                seq,
                ts,
                v: SCHEMA_VERSION,
                actor: if derived { "reactor".into() } else { actor.to_string() },
                idem: if first { idem.clone() } else { None },
                cause,
                body,
            };
            first = false;
            #[cfg(test)]
            BREAK.with(|b| assert!(b.get() != Some("apply") || out.is_empty(), "a bug while a step is applied"));
            state.apply(&ev);
            if derived {
                self.metrics.derived.fetch_add(1, Relaxed);
            }
            match &ev.body {
                Body::Notified { .. } => {
                    self.metrics.notifications.fetch_add(1, Relaxed);
                }
                Body::ConflictOpened { .. } => {
                    self.metrics.conflicts.fetch_add(1, Relaxed);
                }
                _ => {}
            }
            let root = ev.cause.unwrap_or(ev.seq);
            // a bug in what should follow from an event costs its news, not the event: the
            // reactor only reads the state
            let news = catch_unwind(AssertUnwindSafe(|| {
                #[cfg(test)]
                BREAK.with(|b| assert!(b.get() != Some("react"), "a bug in the reactor"));
                crate::reactor::react(state, idx, &ev)
            }));
            if news.is_err() {
                self.metrics.failed_reactions.fetch_add(1, Relaxed);
            }
            let news = news.unwrap_or_default();
            if budget[origin] > 0 {
                budget[origin] = budget[origin].saturating_sub(news.len());
                queue.extend(news.into_iter().map(|b| (b, true, Some(root), origin)));
            } else if !news.is_empty() {
                self.metrics.reactions_cut.fetch_add(1, Relaxed);
            }
            fresh.push(Arc::new(ev.clone()));
            out.push(ev);
        }
        // the whole step (the change and everything the reactor derived from it) lands atomically:
        // synchronously in a local file, or write-behind (one group commit) for a remote log
        match &self.persister {
            Some(p) => p.submit(out.clone()),
            None => {
                self.metrics.event_bytes.fetch_add(log.append(&out)? as u64, Relaxed);
            }
        }
        if let Some(k) = out.first().and_then(|e| e.idem.clone()) {
            idems.insert(k);
            if idems.len() > 50_000 {
                idems.clear();
            }
        }
        self.metrics.events.fetch_add(out.len() as u64, Relaxed);
        recent.extend(fresh);
        // (what a database that is behind has not taken yet is to be had here only)
        let logged = |seq: Seq| self.persister.as_ref().is_none_or(|p| seq <= p.durable());
        while recent.len() > RECENT_MAX && logged(recent[0].seq) {
            recent.pop_front();
        }
        *since_snapshot += out.len();
        let version = state.version;
        if g.snapshot_due() {
            let _ = self.snapshot_tx.try_send(());
        }
        let kinds: BTreeSet<&str> = out.iter().map(|e| e.body.kind()).collect();
        let _ = self.bus.send(json!({"v": version, "kinds": kinds}).to_string());
        let us = t0.elapsed().as_micros() as u64;
        if let Some(mut live) = self.live.try_lock() {
            live.commit_us.push_back(us);
            if live.commit_us.len() > 4096 {
                live.commit_us.pop_front();
            }
        }
        Ok(out)
    }

    /// Newest-first events with seq < `before`, from memory when it covers them.
    pub fn history_before(&self, before: Seq, limit: usize) -> Vec<Arc<Event>> {
        let (mut got, first): (Vec<Arc<Event>>, Seq) = {
            let g = self.inner.lock().unwrap();
            (g.recent.iter().rev().filter(|e| e.seq < before).take(limit).cloned().collect(), g.recent.front().map(|e| e.seq).unwrap_or(0))
        };
        // enough, or memory reaches back to the first event: no need for the database
        if got.len() < limit && first > 1 {
            let left = limit - got.len();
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

    /// Oldest-first events with seq > `since`, from memory when it covers them.
    pub fn history_after(&self, since: Seq, limit: usize) -> Vec<Arc<Event>> {
        let recent = |since: Seq, limit: usize| -> Option<Vec<Arc<Event>>> {
            let g = self.inner.lock().unwrap();
            let covered = g.recent.front().map(|e| e.seq <= since + 1).unwrap_or(true);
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
        let _ = self.bus.send(json!({"v": version, "kinds": ["remote"]}).to_string());
    }

    /// Edge: start the replica from the cloud's current state.
    pub fn replace_state(&self, state: State) {
        let mut copy = self.copy.lock().unwrap();
        let mut g = self.inner.lock().unwrap();
        copy.0 = None;
        g.recent.clear();
        g.state = state;
        g.state.reindex();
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
            None => g.log.put_snapshot(version, &data).is_ok(),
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

    /// Periodic housekeeping: expire claims, mark idle agents.
    pub fn tick(&self) {
        crate::callers::bury(self);
        self.tick_at(now_ms())
    }

    pub fn tick_at(&self, now: Ms) {
        if let Some(mut copy) = self.copy.try_lock() {
            if copy.1 < now - COPY_IDLE {
                copy.0 = None;
            }
        }
        let bodies = self.read(|s| {
            let mut b = Vec::new();
            for c in s.claims.values() {
                if c.expires > 0 && c.expires < now {
                    let reason = if c.lease_ms > 0 { format!("expired: no sign of life from its owner for {}", span(c.lease_ms)) } else { "expired".into() };
                    b.push(Body::ClaimReleased { id: c.id.clone(), by: "system".into(), reason, resource: c.resource.clone() });
                }
            }
            // notes nobody stands behind any more leave the working set (they stay in the log and
            // can be restored): wrong ones after 14 days, outdated ones nobody re-confirmed after 30
            let days = |var: &str, d: i64| std::env::var(var).ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(d) * 86_400_000;
            let (invalid_after, stale_after) = (days("STATE_ARCHIVE_INVALID_DAYS", 14), days("STATE_ARCHIVE_STALE_DAYS", 30));
            for m in s.memories.values() {
                let reason = match m.status.as_str() {
                    "invalid" if m.updated < now - invalid_after => "marked wrong or replaced, and nobody restored it",
                    "stale" if m.updated < now - stale_after => "outdated, and nobody confirmed it was still true",
                    _ => continue,
                };
                b.push(Body::MemoryStatus { id: m.id.clone(), status: "archived".into(), reason: reason.into(), anchors: None });
            }
            // "same file changed" clears by itself once it no longer holds
            for c in s.conflicts.values().filter(|c| c.status == "open" && c.kind == "overlap" && c.agents.iter().any(|a| s.agents.get(a).is_some_and(|a| a.worktree.is_some()))) {
                if !crate::overlap::overlap_stands(s, c, now) {
                    b.push(Body::ConflictResolved { id: c.id.clone(), by: "system".into(), note: "At most one copy of this file, and one session in it, still has a change.".into() });
                }
            }
            // so does a dependency on a changed API whose own copy was removed: nothing is left to adapt
            for c in s.conflicts.values().filter(|c| c.status == "open" && c.kind == "dependency") {
                let (Some(user), Some(file)) = (c.agents.get(1), c.resources.get(1)) else { continue };
                if crate::overlap::folder_gone(s, user, file, now) {
                    b.push(Body::ConflictResolved { id: c.id.clone(), by: "system".into(), note: "The worktree with the code that depended on it was removed.".into() });
                }
            }
            // a task is a lease too: its agent (or its subagents) must keep working on it. One that
            // waits for other tasks may wait; one its agent marked blocked may not wait for an
            // agent that is gone
            let lease = lease_ms();
            // (when each session family was last heard of: gathered once, for the first task held)
            let families: std::cell::OnceCell<HashMap<String, Ms>> = Default::default();
            let last_seen = |a: &str| {
                let all = families.get_or_init(|| {
                    let mut last: HashMap<String, Ms> = HashMap::new();
                    for x in s.agents.values() {
                        let seen = last.entry(s.family_key(&x.id)).or_default();
                        *seen = (*seen).max(x.last_seen);
                    }
                    last
                });
                all.get(&s.family_key(a)).copied().unwrap_or(0)
            };
            for t in s.tasks.values() {
                let ready = || crate::backlog::undone(s, &t.deps).is_empty();
                let Some(a) = t.holder().filter(|_| t.status == "claimed" || t.status == "blocked" && ready()) else { continue };
                if crate::reactor::is_operator(a) || !s.agents.contains_key(a) {
                    continue;
                }
                let seen = last_seen(a);
                let taken = t.taken.unwrap_or(t.updated);
                // alive but on it for long: a task bigger than it looked holds up whoever needs it.
                // (Asked in the two minutes after; `key`: once.)
                let long = task_nudge_ms();
                let key = format!("task-long:{}:{a}", t.id);
                let waiting = || s.tasks.values().filter(|x| x.deps.contains(&t.id) && x.status != "done" && x.status != "cancelled").count();
                if t.status == "claimed" && seen >= now - lease && (now - long - 120_000..now - long).contains(&taken) && waiting() > 0 && !s.notifications.values().any(|n| n.key == key && n.agent == a) {
                    b.push(crate::reactor::notify(a, "task_long", "high", format!("You have held task {} ({}) for over {} min, and {} wait{} for it. If it is bigger than it looked, push what is done, mark the task done with a note saying what is left, and create a task for the rest (state_task action=create) so another agent can take it.", t.id, crate::words::quote(&t.title), long / 60_000, if waiting() == 1 { "another task".into() } else { format!("{} other tasks", waiting()) }, if waiting() == 1 { "s" } else { "" }), vec![], key));
                }
                if seen < now - lease && taken < now - lease {
                    b.push(crate::reactor::given_back(t, format!("{} did nothing for {}", s.agent_label(a), span(lease))));
                    b.push(crate::reactor::notify(a, "task_lost", "high", format!("Your task {} ({}) is free for others to take, after {} without activity. If you are still on it, claim it again (state_task action=claim) before going on.", t.id, crate::words::quote(&t.title), span(lease)), vec![], format!("task-lost:{}", t.id)));
                }
            }
            for a in s.agents.values() {
                if a.status == "active" && a.last_seen < now - IDLE_AFTER {
                    b.push(Body::AgentState { agent: a.id.clone(), status: "idle".into() });
                } else if a.status == "idle" && a.last_seen < now - ENDED_AFTER {
                    // a session whose subagents still work has not ended: it waits for them
                    if !a.is_subagent() && s.agents.values().any(|x| x.is_subagent() && x.last_seen >= now - ENDED_AFTER && x.status != "ended" && s.same_family(&x.id, &a.id)) {
                        continue;
                    }
                    // sessions killed without SessionEnd must not hold claims or receive notifications forever
                    b.push(Body::AgentState { agent: a.id.clone(), status: "ended".into() });
                }
            }
            // once a day, and after a start: what ended sessions left behind long ago
            let keep = keep_ms();
            if keep > 0 && now - self.forgot.load(Relaxed) > 86_400_000 {
                self.forgot.store(now, Relaxed);
                if s.has_past(now - keep) {
                    b.push(Body::Forgotten { before: now - keep });
                }
            }
            b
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

fn trace_writer(engine: Arc<Engine>, db: TraceDb, rx: mpsc::Receiver<TraceRow>) {
    // consecutive identical (agent, tool, target, status) within 30 s merge into one row with a count
    let mut last: HashMap<String, (String, i64, Ms)> = HashMap::new();
    let mut pruned_at = now_ms();
    while let Ok(first) = rx.recv() {
        let mut batch = vec![first];
        while batch.len() < 1000 {
            match rx.try_recv() {
                Ok(r) => batch.push(r),
                Err(_) => break,
            }
        }
        let Ok(tx) = db.conn.unchecked_transaction() else { continue };
        for r in batch {
            let key = format!("{}\u{1}{}\u{1}{}\u{1}{}", r.hook, r.tool, r.target, r.status);
            if let Some((k, id, ts)) = last.get(&r.agent) {
                if *k == key && r.ts - *ts < 30_000 {
                    let _ = tx.execute("UPDATE traces SET count=count+1, last_ts=?1 WHERE id=?2", rusqlite::params![r.ts, id]);
                    engine.metrics.traces_merged.fetch_add(1, Relaxed);
                    let id = *id;
                    last.insert(r.agent.clone(), (key, id, r.ts));
                    continue;
                }
            }
            let res = tx.execute(
                "INSERT INTO traces(ts,last_ts,agent,hook,tool,target,status,detail,raw_bytes) VALUES(?1,?1,?2,?3,?4,?5,?6,?7,?8)",
                rusqlite::params![r.ts, r.agent, r.hook, r.tool, r.target, r.status, r.detail, r.raw_bytes as i64],
            );
            if res.is_ok() {
                let id = tx.last_insert_rowid();
                engine.metrics.traces_written.fetch_add(1, Relaxed);
                engine.metrics.trace_bytes.fetch_add((r.target.len() + r.detail.len() + r.tool.len() + 48) as u64, Relaxed);
                last.insert(r.agent.clone(), (key, id, r.ts));
            }
        }
        let _ = tx.commit();
        // retention: 200k rows
        if now_ms() - pruned_at > 60_000 {
            pruned_at = now_ms();
            let _ = db.conn.execute("DELETE FROM traces WHERE id < (SELECT MAX(id) FROM traces) - 200000", []);
        }
    }
}

/// Tiny error type so the binary does not need anyhow.
pub mod anyhow_lite {
    pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
}
