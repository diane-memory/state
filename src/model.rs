//! Versioned event schema and the coordination state it folds into.
//!
//! Everything authoritative is an `Event` in the append-only log. `State` is a pure fold of those
//! events (`State::apply`), so it can be rebuilt from any snapshot plus the events after it.
//! Derived reactions (conflicts, notifications) are events too: they are produced once, live,
//! by the reactor and simply re-applied on replay.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const SCHEMA_VERSION: u16 = 1;
pub type Seq = u64;
pub type Ms = i64;

#[cfg(test)]
thread_local! {
    /// A test's clock, on its own thread: events it commits carry this time instead of the wall
    /// clock's.
    pub static TEST_NOW: std::cell::Cell<Option<Ms>> = const { std::cell::Cell::new(None) };
}

pub fn now_ms() -> Ms {
    #[cfg(test)]
    if let Some(t) = TEST_NOW.with(|c| c.get()) {
        return t;
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Inverse of `make_id`: the log position an id was created at.
pub fn id_seq(id: &str) -> Option<Seq> {
    u64::from_str_radix(id.get(1..)?, 36).ok()
}

/// Short, stable, sortable ids: prefix + base36(seq).
pub fn make_id(prefix: &str, seq: Seq) -> String {
    const D: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut n = seq;
    let mut buf = Vec::new();
    loop {
        buf.push(D[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    buf.reverse();
    format!("{prefix}{}", String::from_utf8(buf).unwrap())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub seq: Seq,
    pub ts: Ms,
    pub v: u16,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idem: Option<String>,
    /// The event this one follows from (for reactions and the follow-ups in the same step), so a
    /// whole cause-and-effect thread can be shown as one story.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Seq>,
    pub body: Body,
}

/// A file as the index sees it in one worktree.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FileVer {
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<String>,
    /// The export surface itself (only for files that have one): the persisted baseline that
    /// contract changes are measured against, across restarts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exports: Vec<String>,
}

impl FileVer {
    /// The file is written: it is `f` now. One that comes without its surface, and with the same
    /// contract, keeps the surface it had.
    pub fn follow(&mut self, f: &FileVer) {
        let keep = if f.exports.is_empty() && f.contract == self.contract { std::mem::take(&mut self.exports) } else { f.exports.clone() };
        *self = FileVer { hash: f.hash.clone(), contract: f.contract.clone(), exports: keep };
    }
}

pub use crate::changes::ContractChange;
use crate::recall::{Closed, Part, Recall};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Body {
    AgentSeen {
        agent: String,
        kind: String,
        name: String,
        session: String,
        cwd: String,
        #[serde(default)]
        repo: Option<String>,
        #[serde(default)]
        worktree: Option<String>,
        #[serde(default)]
        branch: Option<String>,
    },
    AgentState {
        agent: String,
        status: String,
    },
    Intention {
        agent: String,
        text: String,
        #[serde(default)]
        resources: Vec<String>,
        source: String,
        #[serde(default)]
        plan: Vec<PlanItem>,
    },
    Touched {
        agent: String,
        resource: String,
        action: String,
        #[serde(default)]
        worktree: Option<String>,
        #[serde(default)]
        file: Option<FileVer>,
        #[serde(default)]
        via: String,
        /// what of recalled code this edit began to use or copy, by the machine that has the file
        /// (`recall::begins`)
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        recalled: Vec<Part>,
    },
    ContractChanged {
        #[serde(default)]
        agent: Option<String>,
        resource: String,
        #[serde(default)]
        worktree: Option<String>,
        removed: Vec<String>,
        added: Vec<String>,
        #[serde(default)]
        contract: Option<String>,
        #[serde(default)]
        exports: Vec<String>,
    },
    ClaimAcquired {
        claim: Claim,
    },
    ClaimReleased {
        id: String,
        by: String,
        reason: String,
        #[serde(default)]
        resource: String,
    },
    /// The owner is still working: its lease runs to `expires`.
    ClaimRenewed {
        id: String,
        agent: String,
        expires: Ms,
    },
    /// `agent` was refused an edit or a claim because of `claim`: it waits for it.
    ClaimBlocked {
        agent: String,
        claim: String,
        resource: String,
    },
    TaskCreated {
        task: Task,
    },
    TaskChanged {
        id: String,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        assignee: Option<String>,
        #[serde(default)]
        note: Option<String>,
        /// what the task says from now on, where it changed
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edit: Option<TaskEdit>,
        by: String,
    },
    DecisionRecorded {
        decision: Decision,
    },
    DecisionStatus {
        id: String,
        status: String,
        #[serde(default)]
        by: Option<String>,
    },
    MemoryStored {
        memory: Memory,
    },
    MemoryConfirmed {
        id: String,
        agent: String,
        #[serde(default)]
        anchors: Vec<Anchor>,
    },
    MemoryStatus {
        id: String,
        status: String,
        reason: String,
        #[serde(default)]
        anchors: Option<Vec<Anchor>>,
    },
    EdgeSet {
        edge: Edge,
        removed: bool,
    },
    WorktreeState {
        wt: Worktree,
    },
    Commit {
        commit: CommitRec,
    },
    ConflictOpened {
        conflict: Conflict,
    },
    ConflictResolved {
        id: String,
        by: String,
        note: String,
    },
    /// Set by the cloud from the token an agent came through: whose agent it is.
    AgentOwner {
        agent: String,
        owner: String,
        owner_name: String,
    },
    /// The machine that has a dependent file checked it against the contract change behind a
    /// dependency conflict. verdict: "ok" (matches), "missing" (still uses removed parts or lacks
    /// new required ones), "unknown" (the change has nothing checkable). Logged, so replay is pure.
    ConflictChecked {
        id: String,
        agent: String,
        verdict: String,
        evidence: String,
    },
    ConflictJoined {
        id: String,
        agent: String,
    },
    /// A wake-up asked of an agent's machine, by an operator (`wakes::Request`): its edge starts the
    /// agent's CLI. Logs from before 0.2.0 have the request as a `wake` in phase `requested`, which
    /// starts nothing now.
    WakeRequested(crate::wakes::Request),
    /// An agent's CLI was started again with a message (see wake.rs).
    Wake {
        agent: String,
        by: String,
        text: String,
        phase: String,
        #[serde(default)]
        detail: String,
    },
    /// More of what the human asked an agent than its goal says (never sent to a cloud workspace).
    Asked {
        agent: String,
        text: String,
    },
    /// Hide an attention item until a time.
    Snoozed {
        id: String,
        until: Ms,
        by: String,
    },
    /// What sessions left behind that ended before a time (`over_since`) leaves the state.
    /// The log keeps all of it.
    Forgotten {
        before: Ms,
    },
    /// A human or supervisor pauses or resumes an agent. Enforced in PreToolUse where hooks exist.
    AgentControl {
        agent: String,
        paused: bool,
        by: String,
        reason: String,
    },
    /// A function was called back (`recall.rs`).
    Recalled {
        recall: Recall,
    },
    RecallClosed {
        id: String,
        by: String,
        #[serde(default)]
        note: String,
    },
    Notified {
        n: Notification,
    },
    Acked {
        agent: String,
        ids: Vec<String>,
    },
    Note {
        from: String,
        #[serde(default)]
        to: Option<String>,
        text: String,
        /// to the human: it asks nothing of them
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        report: bool,
    },
}

impl Body {
    pub fn kind(&self) -> &'static str {
        match self {
            Body::AgentSeen { .. } => "agent_seen",
            Body::AgentState { .. } => "agent_state",
            Body::Intention { .. } => "intention",
            Body::Touched { .. } => "touched",
            Body::ContractChanged { .. } => "contract_changed",
            Body::ClaimAcquired { .. } => "claim_acquired",
            Body::ClaimReleased { .. } => "claim_released",
            Body::ClaimRenewed { .. } => "claim_renewed",
            Body::ClaimBlocked { .. } => "claim_blocked",
            Body::TaskCreated { .. } => "task_created",
            Body::TaskChanged { .. } => "task_changed",
            Body::DecisionRecorded { .. } => "decision_recorded",
            Body::DecisionStatus { .. } => "decision_status",
            Body::MemoryStored { .. } => "memory_stored",
            Body::MemoryConfirmed { .. } => "memory_confirmed",
            Body::MemoryStatus { .. } => "memory_status",
            Body::EdgeSet { .. } => "edge_set",
            Body::WorktreeState { .. } => "worktree_state",
            Body::Commit { .. } => "commit",
            Body::ConflictOpened { .. } => "conflict_opened",
            Body::ConflictResolved { .. } => "conflict_resolved",
            Body::ConflictChecked { .. } => "conflict_checked",
            Body::AgentOwner { .. } => "agent_owner",
            Body::ConflictJoined { .. } => "conflict_joined",
            Body::AgentControl { .. } => "agent_control",
            Body::Wake { .. } => "wake",
            Body::WakeRequested(_) => "wake_requested",
            Body::Asked { .. } => "asked",
            Body::Snoozed { .. } => "snoozed",
            Body::Forgotten { .. } => "forgotten",
            Body::Recalled { .. } => "recalled",
            Body::RecallClosed { .. } => "recall_closed",
            Body::Notified { .. } => "notified",
            Body::Acked { .. } => "acked",
            Body::Note { .. } => "note",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PlanItem {
    pub text: String,
    pub status: String,
    /// the tool's own id of the step, where it changes one step at a time
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Intention {
    pub text: String,
    pub resources: Vec<String>,
    pub source: String,
    pub ts: Ms,
    #[serde(default)]
    pub plan: Vec<PlanItem>,
    /// What the agent declared, and when, if a prompt or a step in its to-do list came after it and
    /// its files (or its text) still stand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stated: Option<(String, Ms)>,
}

impl Intention {
    /// What the agent itself said that it does, and when; not what its human asked.
    pub fn said(&self) -> Option<(&str, Ms)> {
        let first = (self.source == "declared").then_some((self.text.as_str(), self.ts));
        self.stated.as_ref().map(|(t, ts)| (t.as_str(), *ts)).or(first).filter(|(t, _)| !t.is_empty())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub session: String,
    pub cwd: String,
    pub repo: Option<String>,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub status: String,
    pub first_seen: Ms,
    pub last_seen: Ms,
    pub intention: Option<Intention>,
    pub writes: u32,
    /// its human's words where the goal does not hold them all: the first prompt and the last two
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asked: Vec<String>,
    #[serde(default)]
    pub paused: Option<Pause>,
    /// the person whose machine (token) this agent runs on, in a cloud workspace
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub owner_name: Option<String>,
}

impl Agent {
    /// The event that introduces it as it is.
    pub fn seen(self) -> Body {
        Body::AgentSeen { agent: self.id, kind: self.kind, name: self.name, session: self.session, cwd: self.cwd, repo: self.repo, worktree: self.worktree, branch: self.branch }
    }

    /// A subagent's session is "<parent session>/<subagent id>".
    pub fn is_subagent(&self) -> bool {
        self.session.contains('/')
    }

    /// Whether news comes to it with its steps. One known only by its calls (`mcp…`, over remote MCP
    /// `remote:<token>`) gets it with their answers.
    pub fn has_hooks(&self) -> bool {
        !self.session.starts_with("mcp") && !self.session.starts_with("remote:")
    }

    /// A subagent's label: "claude · shop #1 ↳ Explore 2", the second of its session's by that role.
    pub fn team_label(&self, lead: &str, n: usize, of: usize) -> String {
        let role = self.name.rsplit(" · ").next().unwrap_or(&self.name);
        format!("{lead} ↳ {role}{}", if of > 1 { format!(" {n}") } else { String::new() })
    }

    /// The top-level session this agent belongs to (itself, or its parent's).
    pub fn family(&self) -> &str {
        self.session.split('/').next().unwrap_or(&self.session)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Pause {
    pub by: String,
    pub reason: String,
    pub ts: Ms,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Claim {
    pub id: String,
    pub agent: String,
    /// A resource id, or a prefix ending in `*` (e.g. `file:shop/server/*`).
    pub resource: String,
    pub mode: String,
    pub reason: String,
    pub created: Ms,
    pub expires: Ms,
    /// A claim is a lease: while its owner (or one of its subagents) keeps working, every sign of
    /// life pushes `expires` to `lease_ms` from now; an agent that crashed or hangs loses it after
    /// one lease. 0 (claims from before leases, human freezes) means a fixed expiry.
    #[serde(default)]
    pub lease_ms: Ms,
    /// Agents refused an edit or a claim because of this one (-> when, last): told when it frees.
    #[serde(default)]
    pub waiters: BTreeMap<String, Ms>,
    /// The subagent that asked for it, if one did: it is held in its session's name, and goes with
    /// that subagent's task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asker: Option<String>,
}

impl Claim {
    /// For a text: how long it lasts yet, at least a minute.
    pub fn minutes_left(&self, now: Ms) -> Ms {
        ((self.expires - now) / 60_000).max(1)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    pub status: String,
    #[serde(default)]
    pub assignee: Option<String>,
    pub created_by: String,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub resources: Vec<String>,
    pub created: Ms,
    pub updated: Ms,
    /// the last note an agent or the human left
    #[serde(default)]
    pub note: Option<String>,
    /// every note with who left it and when, the oldest first
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<TaskNote>,
    /// who held it last, while nobody does
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_by: Option<String>,
    /// when it last changed hands: its holder's lease runs from here, not from others' notes
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken: Option<Ms>,
}

/// What an update changes of a task's text; the rest stays.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TaskEdit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deps: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Vec<String>>,
}

/// A note on a task. State leaves some too (`by` is `system`): why the task is open again.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskNote {
    pub by: String,
    pub ts: Ms,
    pub text: String,
}

impl TaskNote {
    /// State's own words, not an agent's or the human's.
    pub fn is_states(&self) -> bool {
        self.by == "system" || self.by == "reactor"
    }
}

/// How many notes a task keeps (the log keeps them all).
const TASK_NOTES: usize = 50;

impl Task {
    /// A note stays beside the ones before it: whoever takes the task next needs them all. One of
    /// State's own never replaces `note`, and is the first to go when there are too many.
    fn add_note(&mut self, by: &str, ts: Ms, text: &str) {
        let n = TaskNote { by: by.to_string(), ts, text: text.to_string() };
        if !n.is_states() {
            self.note = Some(n.text.clone());
        }
        self.notes.push(n);
        if self.notes.len() > TASK_NOTES {
            let i = self.notes.iter().position(|n| n.is_states()).unwrap_or(0);
            self.notes.remove(i);
        }
    }

    fn take(&mut self, e: &TaskEdit) {
        let TaskEdit { title, detail, deps, resources } = e.clone();
        self.title = title.unwrap_or(std::mem::take(&mut self.title));
        self.detail = detail.unwrap_or(std::mem::take(&mut self.detail));
        self.deps = deps.unwrap_or(std::mem::take(&mut self.deps));
        self.resources = resources.unwrap_or(std::mem::take(&mut self.resources));
    }

    /// Who holds the task, or is meant to do it.
    pub fn holder(&self) -> Option<&str> {
        self.assignee.as_deref().filter(|a| !a.is_empty())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Decision {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub choice: Option<String>,
    #[serde(default)]
    pub scope: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<String>,
    pub status: String,
    #[serde(default)]
    pub supersedes: Option<String>,
    pub by: String,
    pub created: Ms,
    #[serde(default)]
    pub history: Vec<String>,
}

impl Decision {
    pub fn statement(&self) -> crate::agree::Statement<'_> {
        crate::agree::Statement { title: &self.title, choice: self.choice.as_deref().unwrap_or(""), why: &self.rationale, scope: &self.scope }
    }

    /// The agents that said the same after it was made: a status of `active`, by one that may not
    /// change it. (Its history has a line for each: when, the status, by whom.)
    pub fn confirmed_by(&self) -> impl Iterator<Item = &str> {
        self.history.iter().filter_map(|h| h.split_once(" active by ")).map(|(_, by)| by).filter(|by| !crate::reactor::is_operator(by))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Anchor {
    pub resource: String,
    /// The contract (export surface) hash the note was written against; falls back to content hash.
    #[serde(default)]
    pub contract: Option<String>,
    #[serde(default)]
    pub hash: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub anchors: Vec<Anchor>,
    #[serde(default)]
    pub derived_from: Vec<String>,
    pub status: String,
    #[serde(default)]
    pub status_reason: Option<String>,
    pub provenance: Vec<String>,
    pub confirmations: u32,
    pub importance: u8,
    pub created: Ms,
    pub updated: Ms,
    pub fingerprint: String,
}

impl Memory {
    /// Still part of what agents are told and searched against (active or awaiting a re-check).
    pub fn live(&self) -> bool {
        self.status == "active" || self.status == "stale"
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Edge {
    pub from: String,
    pub rel: String,
    pub to: String,
    #[serde(default)]
    pub by: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DirtyFile {
    pub path: String,
    pub status: String,
    pub add: i64,
    pub del: i64,
}

/// A safe fragment for an id: lowercase letters, digits and dashes.
pub fn slug_kind(s: &str) -> String {
    let out: String = s.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).take(32).collect();
    if out.is_empty() { "agent".into() } else { out }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Worktree {
    pub path: String,
    pub repo: String,
    pub name: String,
    pub branch: String,
    pub head: String,
    pub subject: String,
    pub dirty: Vec<DirtyFile>,
    #[serde(default)]
    pub agent: Option<String>,
    pub updated: Ms,
    /// the branch this one will be merged into, and how far apart they are
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub ahead: u32,
    #[serde(default)]
    pub behind: u32,
    /// the project's remote ("github.com/org/shop"), the branch it tracks there ("origin/x"),
    /// and commits not yet pushed / not yet pulled; empty upstream = never pushed
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub upstream: String,
    #[serde(default)]
    pub unpushed: u32,
    #[serde(default)]
    pub unpulled: u32,
    /// the merge into `base`, tried without making it; None = not tried (yet)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<Trial>,
    /// names the git repository on that machine: worktrees with the same one see each other's
    /// branches, clones do not
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub store: String,
    /// uncommitted files that `dirty` does not list: untracked ones no agent touched, past a limit
    #[serde(default, skip_serializing_if = "none")]
    pub more: u32,
    /// the last tests and builds here that say something about a commit (`broken.rs`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<Run>,
    /// the tests and errors that failed for agents here, and what became of them (`known.rs`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fails: Vec<Failure>,
    /// it was removed: the row leaves the state (never set on a row of the state itself)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
    /// the project's id until now, when it got another one: from here on the two are one
    /// (never set on a row of the state itself)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub was: String,
}

impl Worktree {
    /// What git knows its commits by: the branch, or the commit itself where none is checked out
    /// (git says "HEAD (no branch)" then, which names nothing).
    pub fn rev(&self) -> &str {
        if self.detached() { crate::git::short_sha(&self.head) } else { &self.branch }
    }

    /// Whether what is committed in one is there in the other, pushed or not.
    pub fn one_store(&self, other: &Worktree) -> bool {
        !self.store.is_empty() && self.store == other.store
    }

    /// Whether it is on this branch. (Git calls every worktree on no branch `HEAD (no branch)`: two of
    /// them have no branch in common.)
    pub fn is_on(&self, branch: &str) -> bool {
        self.branch == branch && !self.detached()
    }

    pub fn detached(&self) -> bool {
        on_no_branch(&self.branch)
    }
}

/// What git says in the place of a branch where a commit is checked out: `HEAD`, or `HEAD (no branch)`.
pub fn on_no_branch(branch: &str) -> bool {
    branch == "HEAD" || branch.starts_with("HEAD (")
}

fn none(n: &u32) -> bool {
    *n == 0
}

/// What merging a worktree into its base would give, uncommitted work included.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Trial {
    /// files git could not merge by itself; empty = it merges cleanly
    pub files: Vec<String>,
    /// when the last of them started to collide
    #[serde(default)]
    pub since: Ms,
}

/// A command that tests or builds the code, run in a worktree: how it went at which commit.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// the command itself: no redirection, timeout or variables; `cd web && npm test` below the root
    pub command: String,
    pub commit: String,
    pub ok: bool,
    /// it passed with changes that are not committed yet
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
    /// the first line of the error; empty: none was seen, or it is kept on its machine
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    pub by: String,
    pub ts: Ms,
    /// of one that passed: the commits in its history where it had failed
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mends: Vec<String>,
}

/// A test or an error that failed for agents, whatever they had changed. From a machine in a cloud
/// workspace `file`, `test`, `error` and the commands come as fingerprints (`#…`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub test: String,
    /// without its numbers, folders and values; empty: not known
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// the note that speaks of it, where one was found for who met it
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    pub met: Vec<Met>,
}

/// Who met a failure, once for each agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Met {
    pub by: String,
    pub ts: Ms,
    /// where HEAD was
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub commit: String,
    /// the command, if it is one that tests or builds the code and nothing else did there
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// it passed again for them
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over: Option<Over>,
}

/// How a failure ended for who met it: when, at which commit, and the files they had changed since.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Over {
    pub ts: Ms,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub commit: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommitRec {
    pub sha: String,
    pub repo: String,
    pub worktree: String,
    pub branch: String,
    pub subject: String,
    pub author: String,
    pub ts: Ms,
    pub files: Vec<String>,
    #[serde(default)]
    pub agent: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Conflict {
    pub id: String,
    pub key: String,
    pub kind: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
    pub agents: Vec<String>,
    pub resources: Vec<String>,
    #[serde(default)]
    pub refs: Vec<String>,
    pub status: String,
    pub created: Ms,
    #[serde(default)]
    pub resolved_by: Option<String>,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub resolved_at: Option<Ms>,
    /// the last check of the dependent file: "missing: …" / "unknown: …"
    #[serde(default)]
    pub check: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Notification {
    pub id: String,
    pub agent: String,
    pub kind: String,
    pub severity: String,
    pub text: String,
    #[serde(default)]
    pub refs: Vec<String>,
    pub created: Ms,
    #[serde(default)]
    pub acked: bool,
    /// Coalescing key: a second notification with the same key replaces the first instead of piling up.
    #[serde(default)]
    pub key: String,
    /// "human" when the human (or the supervisor they run) said it: such news is shown first, as
    /// theirs. None: State's own news, or another agent's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// news of a recall: what of the agent's work it is about
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Touch {
    pub last_write: Ms,
    pub last_read: Ms,
    pub writes: u32,
    pub reads: u32,
    pub worktree: Option<String>,
}

/// An event's place in one log. A server restored from its backup goes on with a shorter log, and
/// gives the same numbers, and the ids made of them, to other events. Those come later, so the time
/// tells the two apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub seq: Seq,
    pub ts: Ms,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub version: Seq,
    /// when the event `version` was recorded (0: not known)
    #[serde(default)]
    pub at: Ms,
    /// the people agents belong to (AgentOwner), kept so labels need not scan every agent
    #[serde(default)]
    pub owners: BTreeSet<String>,
    pub agents: BTreeMap<String, Agent>,
    /// The lock table: it changes only through its proved steps (`locktable::LockTable`).
    pub claims: crate::locktable::LockTable,
    pub tasks: BTreeMap<String, Task>,
    pub decisions: BTreeMap<String, Decision>,
    pub memories: BTreeMap<String, Memory>,
    pub edges: Vec<Edge>,
    pub worktrees: BTreeMap<String, Worktree>,
    pub commits: VecDeque<CommitRec>,
    pub conflicts: BTreeMap<String, Conflict>,
    pub notifications: BTreeMap<String, Notification>,
    /// resource -> agent -> touch summary
    pub touches: BTreeMap<String, BTreeMap<String, Touch>>,
    /// resource -> worktree -> last known version (from agent touches)
    pub files: BTreeMap<String, BTreeMap<String, FileVer>>,
    pub notes: VecDeque<(Ms, String, Option<String>, String)>,
    /// what agents wrote to the human, by the event's number, until the human answers that agent or
    /// settles it ("q<number>" in calls)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub questions: BTreeMap<Seq, Question>,
    /// The latest contract change of a resource, kept so that agents who start depending on it
    /// later (in any order) are still told; and those of other authors, copies and branches that
    /// still stand. Read them all with `changes_of`.
    #[serde(default)]
    pub contract_changes: BTreeMap<String, ContractChange>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub other_changes: BTreeMap<String, Vec<ContractChange>>,
    /// code that was called back (`recall.rs`)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub recalls: BTreeMap<String, Recall>,
    /// attention item id -> hidden until
    #[serde(default)]
    pub snoozed: BTreeMap<String, Ms>,
    /// the ids projects had, and the one each has now (`renamed.rs`)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub renamed: BTreeMap<String, String>,
    /// Claims released by the step being applied, so the reactor can tell their owner and the
    /// agents waiting for them. Not part of the persisted state.
    #[serde(skip)]
    pub released: BTreeMap<String, Claim>,
    /// Whether the three below are there. They are derived from the rest, so not persisted: the
    /// first `apply` after the state is made or loaded builds them, and until then what asks them
    /// scans instead.
    #[serde(skip)]
    pub indexed: bool,
    /// The unacknowledged notifications by (agent, key): what waits for an agent, and what a new
    /// notification replaces.
    #[serde(skip)]
    pub unacked: BTreeMap<(String, String), BTreeSet<String>>,
    /// The open conflicts by key: the reactor asks for one on every overlapping touch, claim and
    /// change, and the conflicts, resolved ones included, only grow.
    #[serde(skip)]
    pub open: BTreeMap<String, BTreeSet<String>>,
    /// The agents by name, in order of appearance: labels number those that share one, and every
    /// line State writes has a label.
    #[serde(skip)]
    pub named: BTreeMap<String, BTreeSet<(Ms, String)>>,
}

/// A message from an agent that waits for the human.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Question {
    pub agent: String,
    pub text: String,
    pub ts: Ms,
    /// it only says what was done or found: to read, not to answer
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub report: bool,
}

/// Take an id out of `State::open` or `State::unacked`.
fn unindex<K: Ord>(index: &mut BTreeMap<K, BTreeSet<String>>, key: &K, id: &str) {
    if let Some(ids) = index.get_mut(key) {
        ids.remove(id);
        if ids.is_empty() {
            index.remove(key);
        }
    }
}

/// `State::open`, from the conflicts.
fn open_by_key(conflicts: &BTreeMap<String, Conflict>) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for c in conflicts.values().filter(|c| c.status == "open") {
        out.entry(c.key.clone()).or_default().insert(c.id.clone());
    }
    out
}

/// `State::named`, from the agents.
fn agents_by_name(agents: &BTreeMap<String, Agent>) -> BTreeMap<String, BTreeSet<(Ms, String)>> {
    let mut out: BTreeMap<String, BTreeSet<(Ms, String)>> = BTreeMap::new();
    for a in agents.values() {
        out.entry(a.name.clone()).or_default().insert((a.first_seen, a.id.clone()));
    }
    out
}

/// `State::unacked`, from the notifications.
fn unacked_by_key(notifications: &BTreeMap<String, Notification>) -> BTreeMap<(String, String), BTreeSet<String>> {
    let mut out: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for n in notifications.values().filter(|n| !n.acked) {
        out.entry((n.agent.clone(), n.key.clone())).or_default().insert(n.id.clone());
    }
    out
}

/// The sessions that ended and were last heard of before `before`. They stay in the state (who was
/// here, and their numbers in labels); what they read, were told and quarrelled about goes with
/// `Body::Forgotten`.
fn over_since(agents: &BTreeMap<String, Agent>, before: Ms) -> BTreeSet<String> {
    agents.values().filter(|a| a.status == "ended" && a.last_seen < before).map(|a| a.id.clone()).collect()
}

/// Whether nobody has a use for a conflict any more: closed before `before`, or open since before
/// it among sessions that are all over.
fn conflict_over(c: &Conflict, over: &BTreeSet<String>, before: Ms) -> bool {
    if c.status != "open" {
        return c.resolved_at.unwrap_or(c.created) < before;
    }
    c.created < before && !c.agents.is_empty() && c.agents.iter().all(|a| over.contains(a))
}

/// The edits an open problem that stays is about, by (session, resource): what tells whether it
/// still stands, also when one of its sessions is over.
fn still_open(conflicts: &BTreeMap<String, Conflict>, over: &BTreeSet<String>, before: Ms) -> BTreeSet<(String, String)> {
    let open = conflicts.values().filter(|c| c.status == "open" && !conflict_over(c, over, before));
    open.flat_map(|c| c.agents.iter().filter(|a| over.contains(*a)).flat_map(|a| c.resources.iter().map(|r| (a.clone(), r.clone())))).collect()
}

const MAX_COMMITS: usize = 300;
const MAX_NOTES: usize = 100;
/// How many of one agent's messages wait for the human, and how many of its reports: the latest (the log has all).
pub const MAX_QUESTIONS: usize = 20;
const MAX_ACKED_NOTIFICATIONS: usize = 400;

/// Whether a claim keeps others out: one on what git cannot merge, or an operator's.
pub fn locks(c: &Claim) -> bool {
    serial(&c.resource) || crate::reactor::is_operator(&c.agent)
}

/// Whether one writer at a time matters for this resource. Git merges source files line by line,
/// so a lock on ordinary code only tells the others who works there; it never stops them. What
/// git cannot merge is serial: anything that is not a file (a test database, a staging slot),
/// numbered migrations, lockfiles, generated and binary files, and paths in `STATE_SERIAL`
/// (comma-separated substrings). `STATE_LOCKS=all` makes every lock serial, as before.
pub fn serial(resource: &str) -> bool {
    if lock_all() {
        return true;
    }
    let Some(path) = resource.strip_prefix("file:") else { return true };
    let path = path.trim_end_matches('*');
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    const LOCKFILES: &[&str] = &["package-lock.json", "yarn.lock", "pnpm-lock.yaml", "cargo.lock", "poetry.lock", "gemfile.lock", "go.sum", "composer.lock", "uv.lock"];
    const BINARY: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "ico", "pdf", "zip", "gz", "woff", "woff2", "ttf", "mp3", "mp4", "sqlite", "db", "bin", "wasm"];
    let ext = name.rsplit_once('.').map(|x| x.1).unwrap_or("");
    path.contains("/migrations/")
        || path.ends_with("/migrations")
        || path.contains("/generated/")
        || name.contains(".generated.")
        || name.contains(".min.")
        || LOCKFILES.contains(&name.as_str())
        || BINARY.contains(&ext)
        || std::env::var("STATE_SERIAL").map(|v| v.split(',').map(str::trim).any(|x| !x.is_empty() && path.contains(x))).unwrap_or(false)
}

/// `STATE_LOCKS=all`: every lock keeps other writers out, code included.
fn lock_all() -> bool {
    std::env::var("STATE_LOCKS").map(|v| v.eq_ignore_ascii_case("all")).unwrap_or(false)
}

/// Whether a lock keeps others' edits of `resource` out: a human's freeze always does, an agent's
/// lock only on a serial resource.
pub fn lock_binds(c: &Claim, resource: &str) -> bool {
    c.mode == "exclusive" && (crate::reactor::is_operator(&c.agent) || serial(resource) || serial(&c.resource))
}

pub fn claim_covers(pattern: &str, resource: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        resource.starts_with(prefix)
    } else {
        pattern == resource
    }
}

pub fn patterns_overlap(a: &str, b: &str) -> bool {
    let pa = a.strip_suffix('*');
    let pb = b.strip_suffix('*');
    match (pa, pb) {
        (None, None) => a == b,
        (Some(p), None) => b.starts_with(p),
        (None, Some(p)) => a.starts_with(p),
        (Some(p), Some(q)) => p.starts_with(q) || q.starts_with(p),
    }
}

/// A migration by the number in its name: `file:shop/migrations/0004_cents.sql` is
/// (`file:shop/migrations`, `0004`, `0004_cents.sql`). The number may be all there is of it
/// (`migrations/0004`, claimed before the file exists), and the name a folder with the migration
/// in it (Prisma, Diesel).
pub fn migration(resource: &str) -> Option<(&str, &str, &str)> {
    let mut at = resource.rfind("/migrations/")? + "/migrations/".len();
    loop {
        let name = resource[at..].split('/').next().unwrap_or("");
        let end = at + name.len();
        // a folder inside: Alembic's versions/, one per year
        if end < resource.len() && (name == "versions" || name.bytes().all(|b| b.is_ascii_digit())) {
            at = end + 1;
            continue;
        }
        let len = migration_number(name.as_bytes());
        return (len > 0 && (len == name.len() || name[len..].starts_with(['_', '-', '.']))).then(|| (&resource[..at - 1], &name[..len], name));
    }
}

/// How much of a migration's name is its number: a counter or a timestamp. A date alone is none,
/// since a day may have several migrations.
fn migration_number(name: &[u8]) -> usize {
    let digits = |from: usize| name[from.min(name.len())..].iter().take_while(|b| b.is_ascii_digit()).count();
    let sep = |i: usize| matches!(name.get(i), Some(b'-' | b'_'));
    match digits(0) {
        4 if sep(4) && digits(5) == 2 && sep(7) && digits(8) == 2 => if sep(10) && digits(11) >= 4 { 11 + digits(11) } else { 0 },
        8 => 0,
        n => n,
    }
}

/// What a lock on `resource` is compared by. One number is one migration, whatever the file is
/// called: git keeps both files of two agents and the numbers collide on main, so a migration
/// goes by its folder and number. Everything else goes by its name.
pub fn lock_key(resource: &str) -> &str {
    match migration(resource) {
        Some((dir, num, _)) => &resource[..dir.len() + 1 + num.len()],
        None => resource,
    }
}

/// `claim_covers` as locks mean it (`lock_key`).
pub fn lock_covers(pattern: &str, resource: &str) -> bool {
    claim_covers(lock_key(pattern), lock_key(resource))
}

/// `agent`'s session family as one string (`State::family_key`), from the agents State knows:
/// `families::known` for an agent State knows, `families::stranger` for one it doesn't.
pub fn family_key(agents: &BTreeMap<String, Agent>, agent: &str) -> String {
    match agents.get(agent) {
        Some(a) => crate::families::known(&a.kind, a.family()),
        None => crate::families::stranger(agent),
    }
}

impl State {
    pub fn apply(&mut self, ev: &Event) {
        self.version = ev.seq;
        self.at = ev.ts;
        let ts = ev.ts;
        if !self.indexed {
            self.unacked = unacked_by_key(&self.notifications);
            self.open = open_by_key(&self.conflicts);
            self.named = agents_by_name(&self.agents);
            self.indexed = true;
        }
        match &ev.body {
            Body::AgentSeen { agent, kind, name, session, cwd, repo, worktree, branch } => {
                let before = self.agents.get(agent).map(|a| (a.name.clone(), a.first_seen));
                let a = self.agents.entry(agent.clone()).or_insert_with(|| Agent {
                    id: agent.clone(),
                    first_seen: ts,
                    status: "active".into(),
                    ..Default::default()
                });
                a.kind = kind.clone();
                a.name = name.clone();
                a.session = session.clone();
                a.cwd = cwd.clone();
                a.repo = repo.clone();
                a.worktree = worktree.clone();
                a.branch = branch.clone();
                a.last_seen = ts;
                if a.status != "ended" {
                    a.status = "active".into();
                }
                if before.as_ref().map(|(n, _)| n) != Some(name) {
                    if let Some((old, first)) = before {
                        self.named.entry(old).or_default().remove(&(first, agent.clone()));
                    }
                    self.named.entry(name.clone()).or_default().insert((a.first_seen, agent.clone()));
                }
                if let Some(wt) = worktree {
                    if let Some(w) = self.worktrees.get_mut(wt) {
                        w.agent = Some(agent.clone());
                    }
                }
            }
            Body::AgentState { agent, status } => {
                if let Some(a) = self.agents.get_mut(agent) {
                    a.status = status.clone();
                    a.last_seen = a.last_seen.max(ts);
                }
            }
            Body::Intention { agent, text, resources, source, plan } => {
                if let Some(a) = self.agents.get_mut(agent) {
                    // a plan update keeps the stated goal; a new goal keeps the plan only if none is given
                    let prev = a.intention.take();
                    let mut i = Intention { text: text.clone(), resources: resources.clone(), source: source.clone(), ts, plan: plan.clone(), stated: None };
                    if let Some(p) = prev {
                        let said = p.said().map(|(t, at)| (t.into(), at));
                        if plan.is_empty() {
                            i.plan = p.plan;
                        }
                        let same_goal = text.is_empty() || (source == "prompt" && text.chars().count() < 30 && !p.text.is_empty());
                        // what was declared stays so while it is kept: a to-do step or a "go on" takes nothing back
                        if p.source == "declared" && resources.is_empty() && (same_goal || !p.resources.is_empty()) {
                            i.stated = said;
                            i.source = p.source;
                        }
                        if same_goal {
                            i.text = p.text;
                        }
                        if resources.is_empty() {
                            i.resources = p.resources;
                        }
                    }
                    a.intention = Some(i);
                    a.last_seen = ts;
                }
            }
            Body::Asked { agent, text } => {
                if let Some(a) = self.agents.get_mut(agent) {
                    if a.asked.last() != Some(text) {
                        a.asked.push(text.clone());
                    }
                    if a.asked.len() > 3 {
                        a.asked.remove(1);
                    }
                    a.last_seen = ts;
                }
            }
            Body::Touched { agent, resource, action, worktree, file, via, .. } => {
                let t = self.touches.entry(resource.clone()).or_default().entry(agent.clone()).or_default();
                if via == "sync" {
                    // a pull or a rebase only moves the baseline (below): it is not the agent's edit
                } else if action == "read" {
                    t.last_read = ts;
                    t.reads += 1;
                } else {
                    t.last_write = ts;
                    t.writes += 1;
                    if let Some(a) = self.agents.get_mut(agent) {
                        a.writes += 1;
                    }
                }
                t.worktree = worktree.clone();
                if let (Some(wt), Some(f)) = (worktree, file) {
                    self.files.entry(resource.clone()).or_default().entry(wt.clone()).or_default().follow(f);
                }
                // a copy that is gone, or that got another name, is no version of the file
                if let (true, Some(wt), Some(m)) = (action == "delete", worktree, self.files.get_mut(resource)) {
                    m.remove(wt);
                }
                if let Some(a) = self.agents.get_mut(agent) {
                    a.last_seen = ts;
                }
            }
            Body::ContractChanged { agent, resource, worktree, removed, added, contract, exports } => {
                if let Some(wt) = worktree {
                    let f = self.files.entry(resource.clone()).or_default().entry(wt.clone()).or_default();
                    f.contract = contract.clone();
                    f.exports = exports.clone();
                }
                let mut all = self.other_changes.remove(resource).unwrap_or_default();
                all.extend(self.contract_changes.remove(resource));
                let branch = worktree.as_ref().and_then(|w| self.worktrees.get(w)).map(|w| w.branch.clone()).unwrap_or_default();
                let edit = crate::changes::Edit { agent, worktree, branch: &branch, ts, seq: ev.seq, removed, added, contract, exports };
                let (change, others) = crate::changes::record(all, &edit);
                self.contract_changes.insert(resource.clone(), change);
                if !others.is_empty() {
                    self.other_changes.insert(resource.clone(), others);
                }
            }
            Body::ClaimAcquired { claim } => {
                let agents = &self.agents;
                self.claims.acquire(claim.clone(), ts, |a| family_key(agents, a));
            }
            Body::ClaimReleased { id, .. } => {
                if let Some(c) = self.claims.release(id) {
                    if self.released.len() > 64 {
                        self.released.clear();
                    }
                    self.released.insert(id.clone(), c);
                }
            }
            Body::ClaimRenewed { id, agent, expires } => {
                self.claims.renew(id, *expires, ts);
                if let Some(a) = self.agents.get_mut(agent) {
                    a.last_seen = a.last_seen.max(ts);
                }
            }
            Body::ClaimBlocked { agent, claim, .. } => {
                self.claims.wait(claim, agent, ts);
            }
            Body::TaskCreated { task } => {
                let mut t = task.clone();
                t.taken = t.holder().map(|_| ts);
                if let Some(n) = &task.note {
                    t.add_note(&task.created_by, ts, n);
                }
                self.tasks.insert(t.id.clone(), t);
            }
            Body::TaskChanged { id, status, assignee, note, edit, by } => {
                if let Some(t) = self.tasks.get_mut(id) {
                    if assignee.is_some() || status.as_deref() == Some("claimed") {
                        t.taken = Some(ts);
                    }
                    if let Some(s) = status {
                        t.status = s.clone();
                    }
                    if let Some(a) = assignee {
                        t.left_by = if a.is_empty() { t.assignee.take().or(t.left_by.take()) } else { None };
                        t.assignee = if a.is_empty() { None } else { Some(a.clone()) };
                    }
                    if let Some(n) = note {
                        t.add_note(by, ts, n);
                    }
                    if let Some(e) = edit {
                        t.take(e);
                    }
                    t.updated = ts;
                }
            }
            Body::DecisionRecorded { decision } => {
                self.decisions.insert(decision.id.clone(), decision.clone());
            }
            Body::DecisionStatus { id, status, by } => {
                if let Some(d) = self.decisions.get_mut(id) {
                    d.history.push(format!("{} {}{}", ts, status, by.as_ref().map(|b| format!(" by {b}")).unwrap_or_default()));
                    d.status = status.clone();
                }
            }
            Body::MemoryStored { memory } => {
                self.memories.insert(memory.id.clone(), memory.clone());
            }
            Body::MemoryConfirmed { id, agent, anchors } => {
                if let Some(m) = self.memories.get_mut(id) {
                    m.confirmations += 1;
                    if !m.provenance.contains(agent) {
                        m.provenance.push(agent.clone());
                    }
                    for a in anchors {
                        if let Some(x) = m.anchors.iter_mut().find(|x| x.resource == a.resource) {
                            *x = a.clone();
                        } else {
                            m.anchors.push(a.clone());
                        }
                    }
                    m.updated = ts;
                }
            }
            Body::MemoryStatus { id, status, reason, anchors } => {
                if let Some(m) = self.memories.get_mut(id) {
                    m.status = status.clone();
                    m.status_reason = if status == "active" { None } else { Some(reason.clone()) };
                    if let Some(a) = anchors {
                        m.anchors = a.clone();
                    }
                    m.updated = ts;
                }
            }
            Body::EdgeSet { edge, removed } => {
                self.edges.retain(|e| !(e.from == edge.from && e.rel == edge.rel && e.to == edge.to));
                if !removed {
                    self.edges.push(edge.clone());
                }
            }
            Body::WorktreeState { wt } if wt.gone => {
                self.worktrees.remove(&wt.path);
                self.files.retain(|_, by| {
                    by.remove(&wt.path);
                    !by.is_empty()
                });
            }
            Body::WorktreeState { wt } => {
                if !wt.was.is_empty() {
                    self.rename_project(&wt.was, &wt.repo, ts);
                }
                let mut w = Worktree { was: String::new(), ..wt.clone() };
                if w.agent.is_none() {
                    w.agent = self.worktrees.get(&wt.path).and_then(|o| o.agent.clone());
                }
                self.worktrees.insert(wt.path.clone(), w);
            }
            Body::Commit { commit } => {
                match self.commits.iter_mut().find(|c| c.sha == commit.sha) {
                    // a clone that pulled it told of it first; the one that made it knows by whom
                    Some(c) if c.agent.is_none() => *c = commit.clone(),
                    Some(_) => {}
                    None => {
                        self.commits.push_front(commit.clone());
                        self.commits.truncate(MAX_COMMITS);
                    }
                }
            }
            Body::ConflictOpened { conflict } => {
                if let Some(old) = self.conflicts.insert(conflict.id.clone(), conflict.clone()) {
                    unindex(&mut self.open, &old.key, &old.id);
                }
                if conflict.status == "open" {
                    self.open.entry(conflict.key.clone()).or_default().insert(conflict.id.clone());
                }
            }
            Body::ConflictJoined { id, agent } => {
                if let Some(c) = self.conflicts.get_mut(id) {
                    if !c.agents.contains(agent) {
                        c.agents.push(agent.clone());
                    }
                }
            }
            Body::Wake { .. } | Body::WakeRequested(_) => {}
            Body::Snoozed { id, until, .. } => {
                self.snoozed.retain(|_, u| *u > ts);
                self.snoozed.insert(id.clone(), *until);
            }
            Body::AgentControl { agent, paused, by, reason } => {
                if let Some(a) = self.agents.get_mut(agent) {
                    a.paused = if *paused { Some(Pause { by: by.clone(), reason: reason.clone(), ts }) } else { None };
                }
            }
            Body::AgentOwner { agent, owner, owner_name } => {
                self.owners.insert(owner.clone());
                if let Some(a) = self.agents.get_mut(agent) {
                    a.owner = Some(owner.clone());
                    a.owner_name = Some(owner_name.clone());
                }
            }
            Body::ConflictChecked { id, verdict, evidence, .. } => {
                if let Some(c) = self.conflicts.get_mut(id) {
                    c.check = Some(format!("{verdict}: {evidence}"));
                }
            }
            Body::ConflictResolved { id, by, note } => {
                if let Some(c) = self.conflicts.get_mut(id) {
                    unindex(&mut self.open, &c.key, &c.id);
                    c.status = "resolved".into();
                    c.resolved_by = Some(by.clone());
                    c.resolution = Some(note.clone());
                    c.resolved_at = Some(ts);
                }
            }
            Body::Recalled { recall } => {
                self.recall_made(recall);
            }
            Body::RecallClosed { id, by, note } => {
                self.recall_over(id, Closed { by: by.clone(), at: ts, note: note.clone() });
            }
            Body::Notified { n } => {
                self.recall_told(n);
                if !n.key.is_empty() {
                    // the unacknowledged ones with this agent and key, from the index
                    let stale = self.unacked.remove(&(n.agent.clone(), n.key.clone())).unwrap_or_default();
                    for id in stale {
                        self.notifications.remove(&id);
                    }
                }
                if n.kind == "contract_changed" {
                    if let Some(r) = n.refs.first() {
                        // the change this news is about; a key of an older build names none
                        let other = self.other_changes.get_mut(r).and_then(|all| all.iter_mut().find(|c| c.key(r) == n.key));
                        if let Some(cc) = other.or(self.contract_changes.get_mut(r)) {
                            cc.notified.insert(n.agent.clone());
                            cc.told.insert(n.agent.clone(), cc.seq);
                        }
                    }
                }
                // a withdrawal only takes back what was not delivered yet
                if n.kind != "withdrawn" {
                    if let Some(old) = self.notifications.insert(n.id.clone(), n.clone()) {
                        unindex(&mut self.unacked, &(old.agent.clone(), old.key.clone()), &old.id);
                    }
                    if !n.acked {
                        self.unacked.entry((n.agent.clone(), n.key.clone())).or_default().insert(n.id.clone());
                    }
                }
            }
            Body::Acked { agent, ids } => {
                // nothing heard, only a step taken: a sign of life
                if let Some(a) = self.agents.get_mut(agent).filter(|_| ids.is_empty()) {
                    a.last_seen = a.last_seen.max(ts);
                }
                for id in ids {
                    self.recall_heard(id);
                    if let Some(n) = self.notifications.get_mut(id) {
                        if let Some(r) = n.refs.first().filter(|_| n.kind == "contract_changed" && !n.acked) {
                            let changes = self.contract_changes.get_mut(r).into_iter().chain(self.other_changes.get_mut(r).into_iter().flatten());
                            for cc in changes.filter(|c| c.key(r) == n.key) {
                                cc.heard.extend(cc.told.get(&n.agent).map(|t| (n.agent.clone(), *t)));
                            }
                        }
                        n.acked = true;
                        unindex(&mut self.unacked, &(n.agent.clone(), n.key.clone()), id);
                    }
                }
                if agent.starts_with("human") {
                    self.questions.retain(|seq, _| !ids.contains(&format!("q{seq}")));
                }
                if self.notifications.values().filter(|n| n.acked).count() > MAX_ACKED_NOTIFICATIONS {
                    let mut acked: Vec<(Ms, String)> = self.notifications.values().filter(|n| n.acked).map(|n| (n.created, n.id.clone())).collect();
                    acked.sort();
                    for (_, id) in acked.iter().take(acked.len() - MAX_ACKED_NOTIFICATIONS) {
                        self.notifications.remove(id);
                    }
                }
            }
            Body::Forgotten { before } => {
                let over = over_since(&self.agents, *before);
                self.conflicts.retain(|_, c| !conflict_over(c, &over, *before));
                self.notifications.retain(|_, n| !(n.created < *before && over.contains(&n.agent)));
                self.questions.retain(|_, q| !(q.ts < *before && over.contains(&q.agent)));
                let kept = still_open(&self.conflicts, &over, *before);
                self.touches.retain(|r, by| {
                    by.retain(|a, _| !over.contains(a) || kept.contains(&(a.clone(), r.clone())));
                    !by.is_empty()
                });
                self.forget_recalls(*before);
                self.unacked = unacked_by_key(&self.notifications);
                self.open = open_by_key(&self.conflicts);
            }
            Body::Note { from, to, text, report } => {
                self.notes.push_front((ts, from.clone(), to.clone(), text.clone()));
                self.notes.truncate(MAX_NOTES);
                let by_agent = self.agents.contains_key(&ev.actor);
                match to {
                    Some(to) if to == "human" && by_agent => {
                        self.questions.insert(ev.seq, Question { agent: ev.actor.clone(), text: text.clone(), ts, report: *report });
                        // (each has room of its own: no report pushes a question out)
                        let of: Vec<Seq> = self.questions.iter().filter(|(_, q)| q.agent == ev.actor && q.report == *report).map(|(seq, _)| *seq).collect();
                        if of.len() > MAX_QUESTIONS {
                            self.questions.remove(&of[0]);
                        }
                    }
                    // the human wrote back
                    Some(to) if !by_agent && ev.actor.starts_with("human") => self.questions.retain(|_, q| q.agent != *to),
                    _ => {}
                }
            }
        }
    }

    /// Whether `Body::Forgotten { before }` would find anything.
    pub fn has_past(&self, before: Ms) -> bool {
        let over = over_since(&self.agents, before);
        let kept = still_open(&self.conflicts, &over, before);
        self.conflicts.values().any(|c| conflict_over(c, &over, before))
            || self.notifications.values().any(|n| n.created < before && over.contains(&n.agent))
            || self.questions.values().any(|q| q.ts < before && over.contains(&q.agent))
            || self.recalls.values().any(|r| r.closed.as_ref().is_some_and(|c| c.at < before))
            || self.touches.iter().any(|(r, by)| by.keys().any(|a| over.contains(a) && !kept.contains(&(a.clone(), r.clone()))))
    }

    /// Whether State knows the agent and its session is not over (it may be quiet).
    pub fn session_open(&self, agent: &str) -> bool {
        self.agents.get(agent).is_some_and(|a| a.status != "ended")
    }

    /// Whether State knows the agent and its session is over.
    pub fn session_over(&self, agent: &str) -> bool {
        self.agents.get(agent).is_some_and(|a| a.status == "ended")
    }

    pub fn active_agents(&self) -> impl Iterator<Item = &Agent> {
        self.agents.values().filter(|a| a.status != "ended")
    }

    /// The last event in it, as a place in the log it was folded from.
    pub fn place(&self) -> Option<Place> {
        (self.at > 0).then_some(Place { seq: self.version, ts: self.at })
    }

    /// A state read from a snapshot, ready to use: its lock table taken only if the proved steps
    /// could have built it (`LockTable::load`, at `now`), and what is derived rebuilt. None when
    /// they couldn't: the caller rebuilds the state from the log, from its start.
    pub fn loaded(mut self, now: Ms) -> Option<State> {
        let agents = &self.agents;
        if !self.claims.load(now, |a| family_key(agents, a)) {
            return None;
        }
        self.reindex();
        Some(self)
    }

    /// Rebuild what is derived from the rest, and what a snapshot of an older State lacks.
    pub fn reindex(&mut self) {
        self.owners = self.agents.values().filter_map(|a| a.owner.clone()).collect();
        self.unacked = unacked_by_key(&self.notifications);
        self.open = open_by_key(&self.conflicts);
        self.named = agents_by_name(&self.agents);
        self.indexed = true;
        // a task from before notes were a list has one, and nobody knows whose
        for t in self.tasks.values_mut().filter(|t| t.notes.is_empty()) {
            t.notes.extend(t.note.iter().map(|n| TaskNote { by: "someone".into(), ts: t.updated, text: n.clone() }));
        }
    }

    /// A session and its own subagents: one task, one working copy, one set of locks. Two agents
    /// are one family exactly when their family keys are equal.
    pub fn same_family(&self, a: &str, b: &str) -> bool {
        a == b || self.family_key(a) == self.family_key(b)
    }

    /// The session family `agent` is in, as one string (`families`): a known agent's holds its kind
    /// and its top-level session; an unknown one (the human, the supervisor) is a family of its own.
    pub fn family_key(&self, agent: &str) -> String {
        family_key(&self.agents, agent)
    }

    /// Whether something about `resources`, made by or involving `agents`, concerns `repo`: it
    /// names a file there, or someone working there. With no repository to its name (a human's
    /// general decision, a shared test database) it concerns everyone.
    pub fn concerns<'a>(&self, repo: &str, resources: impl IntoIterator<Item = &'a String>, agents: impl IntoIterator<Item = &'a String>) -> bool {
        let mut known = false;
        // (a name no repository has: a path written down before State knew the repository)
        let has = |r: &str| r == repo || self.agents.values().any(|a| a.repo.as_deref() == Some(r)) || self.worktrees.values().any(|w| w.repo == r);
        let files = resources.into_iter().filter_map(|r| r.strip_prefix("file:").and_then(|x| x.split('/').next()).filter(|r| has(r)).map(str::to_string));
        let people = agents.into_iter().filter_map(|a| self.agents.get(a).and_then(|a| a.repo.clone()));
        for r in files.chain(people) {
            if r == repo {
                return true;
            }
            known = true;
        }
        !known
    }

    /// The exclusive claim that stops `agent` from changing `res`: another session's live lock
    /// or a human's freeze. Its own claims and its family's never do, nor an expired lease or
    /// the lock of a session that ended.
    pub fn blocking_claim(&self, agent: &str, res: &str, now: Ms) -> Option<&Claim> {
        let (kind, session) = self.agents.get(agent).map(|a| (a.kind.as_str(), a.session.as_str())).unwrap_or(("", ""));
        self.blocking_claim_for(agent, kind, session, res, now)
    }

    /// Whether `owner` belongs to the session family (`kind`, top-level session) — known even
    /// before that agent's first event reached the log (an edge's replica lags its own facts).
    pub fn in_family(&self, owner: &str, kind: &str, family: &str) -> bool {
        self.agents.get(owner).map(|a| crate::families::known(&a.kind, a.family()) == crate::families::known(kind, family)).unwrap_or(false)
    }

    /// `blocking_claim` for an agent known by its kind and session, which may not be in the log yet.
    pub fn blocking_claim_for(&self, agent: &str, kind: &str, session: &str, res: &str, now: Ms) -> Option<&Claim> {
        let family = session.split('/').next().unwrap_or(session);
        let mine = |owner: &str| owner == agent || self.same_family(owner, agent) || (!family.is_empty() && self.in_family(owner, kind, family));
        self.claims
            .values()
            .filter(|c| c.expires > now && lock_covers(&c.resource, res) && lock_binds(c, res) && !mine(&c.agent))
            .filter(|c| crate::reactor::live(self, &c.agent))
            // a freeze first: it is never negotiable
            .min_by_key(|c| (!crate::reactor::is_operator(&c.agent), c.created))
    }

    /// The session a subagent works for, if State knows it.
    pub fn lead_of(&self, a: &Agent) -> Option<&Agent> {
        a.is_subagent().then(|| self.agents.get(&crate::sessions::agent_id(&a.kind, a.family()))).flatten()
    }

    pub fn agent_label(&self, id: &str) -> String {
        let label = self.agent_label_bare(id);
        // in a workspace shared by several people, say whose agent it is
        match self.agents.get(id).and_then(|a| a.owner_name.clone()) {
            Some(o) if self.owners.len() > 1 => format!("{o} · {label}"),
            _ => label,
        }
    }

    fn agent_label_bare(&self, id: &str) -> String {
        let Some(a) = self.agents.get(id) else {
            return match id {
                "human" => "the human".into(),
                "supervisor" => "the supervisor".into(),
                x if x.starts_with("human via ") => format!("the human ({})", crate::words::line(&x[6..], 120)),
                x => crate::words::name(x, 120),
            };
        };
        // a subagent goes by its session's name: whose team it is on is what others need to know
        if let Some(lead) = self.lead_of(a) {
            let same: Vec<&Agent> = self.namesakes(a).into_iter().filter(|o| o.is_subagent() && o.kind == a.kind && o.family() == a.family()).collect();
            let n = same.iter().position(|o| o.id == a.id).unwrap_or(0) + 1;
            return a.team_label(&self.agent_label_bare(&lead.id), n, same.len());
        }
        // sessions of the same tool in the same worktree share a name: number them
        let same = self.namesakes(a);
        if same.len() < 2 {
            return a.name.clone();
        }
        let n = same.iter().position(|o| o.id == a.id).unwrap_or(0) + 1;
        format!("{} #{n}", a.name)
    }

    /// The agents that share `a`'s name, itself included, in order of appearance.
    fn namesakes(&self, a: &Agent) -> Vec<&Agent> {
        if self.indexed {
            return self.named.get(&a.name).into_iter().flatten().filter_map(|(_, id)| self.agents.get(id)).collect();
        }
        let mut same: Vec<&Agent> = self.agents.values().filter(|o| o.name == a.name).collect();
        same.sort_by_key(|o| (o.first_seen, &o.id));
        same
    }

    pub fn open_conflict_by_key(&self, key: &str) -> Option<&Conflict> {
        if !self.indexed {
            return self.conflicts.values().find(|c| c.key == key && c.status == "open");
        }
        self.open.get(key).and_then(|ids| ids.first()).and_then(|id| self.conflicts.get(id))
    }

    /// The changes to the public API of `resource` that still count, the latest first.
    pub fn changes_of(&self, resource: &str) -> impl Iterator<Item = &ContractChange> + Clone {
        self.contract_changes.get(resource).into_iter().chain(self.other_changes.get(resource).into_iter().flatten())
    }

    /// What `agent` has not seen yet under this coalescing key.
    pub fn undelivered(&self, agent: &str, key: &str) -> Option<&Notification> {
        if !self.indexed {
            return self.notifications.values().find(|n| !n.acked && n.agent == agent && n.key == key);
        }
        self.unacked.get(&(agent.to_string(), key.to_string())).and_then(|ids| ids.first()).and_then(|id| self.notifications.get(id))
    }

    pub fn pending_for(&self, agent: &str) -> Vec<&Notification> {
        let mut v: Vec<&Notification> = if self.indexed {
            self.unacked.range((agent.to_string(), String::new())..).take_while(|((a, _), _)| a == agent).flat_map(|(_, ids)| ids).filter_map(|id| self.notifications.get(id)).collect()
        } else {
            self.notifications.values().filter(|n| n.agent == agent && !n.acked).collect()
        };
        let rank = |s: &str| match s {
            "high" => 0,
            "warn" => 1,
            _ => 2,
        };
        // the human's words before everything else. Then by urgency; within it State's own news
        // comes newest first (the latest about a file is the one that counts) and before other
        // agents' messages, which come in the order they were sent: however many one agent
        // sends, they hide neither the human's word nor a changed API
        v.sort_by_key(|&n| {
            let message = n.kind == "directive";
            (n.from.is_none(), rank(&n.severity), message, if message { n.created } else { -n.created }, n.id.len(), n.id.as_str())
        });
        v
    }
}
