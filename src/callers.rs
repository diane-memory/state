//! Who is calling. A call names its agent outright, or gives what an MCP server knows of the
//! session that started it: the agent's kind, the folder, and the process it was started by. Hooks
//! report the same process with the session's id, so the process ties a tool call to its session,
//! also when several sessions of one agent work in one folder.

use crate::engine::Engine;
use crate::model::{Agent, Body, Ms};
use crate::params::ps;
use crate::sessions;
use serde_json::Value;
use std::collections::HashMap;

/// The process an agent's session runs in, as its hooks (or its MCP server) last reported it.
/// Kept in a file beside the log, never in the log: a restarted daemon knows whose the first call
/// is, and which sessions died while it was away.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Bound {
    pub kind: String,
    pub process: String,
    /// when that process started (`process::birth`), if it can be seen from here
    #[serde(default)]
    pub birth: Option<String>,
    pub at: Ms,
    /// a tool call came from this process too, so this session's calls are recognized by it: a
    /// call from another process is not this session's
    pub calls: bool,
    /// a second report named the same process: it is the agent's, not a wrapper started for one hook
    #[serde(default)]
    pub sure: bool,
}

const TABLE: &str = "processes.json";

/// What any call may carry about who makes it and how it travels, beside the method's own
/// parameters. A method that refuses what it does not know (tasks) lets these through.
pub const ABOUT_THE_CALL: &[&str] = &["agent", "kind", "cwd", "process", "ancestors", "tool_use", "session", "by", "via", "targets", "call_id", "idem"];

/// The table a daemon left behind.
pub fn load(dir: &std::path::Path) -> HashMap<String, Bound> {
    kept(&dir.join(TABLE))
}

/// Rarely: when a session starts, moves to another process or ends.
fn save(engine: &Engine, table: &HashMap<String, Bound>) {
    keep(&engine.dir.join(TABLE), table);
}

/// Something small that outlives the daemon, written whole or not at all.
pub fn keep(path: &std::path::Path, what: &impl serde::Serialize) {
    let tmp = path.with_extension("json.tmp");
    if serde_json::to_vec(what).ok().and_then(|b| std::fs::write(&tmp, b).ok()).is_some() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// What `keep` wrote there; nothing if that cannot be read.
pub fn kept<T: serde::de::DeserializeOwned + Default>(path: &std::path::Path) -> T {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// End the sessions whose process is gone. An agent that was killed, or whose terminal was closed,
/// sends no SessionEnd: shown as working and holding its task, it would stop its own successor.
pub fn bury(engine: &Engine) {
    if engine.remote {
        return;
    }
    let bound: Vec<(String, Bound)> = engine.live.lock().unwrap().processes.iter().map(|(id, b)| (id.clone(), b.clone())).collect();
    // (its process was here and is not any more)
    let mut gone: Vec<(String, Bound)> = bound.into_iter().filter(|(_, b)| b.sure && b.birth.is_some()).collect();
    let over = crate::process::over(&gone.iter().map(|(_, b)| (b.process.as_str(), b.birth.as_deref().unwrap_or(""))).collect::<Vec<_>>());
    let mut over = over.into_iter();
    gone.retain(|_| over.next().unwrap_or(false));
    if gone.is_empty() {
        return;
    }
    {
        let mut live = engine.live.lock().unwrap();
        // (not one that came back in another process meanwhile)
        gone.retain(|(id, b)| live.processes.get(id).is_none_or(|n| n.process == b.process && n.birth == b.birth));
        for (id, _) in &gone {
            live.processes.remove(id);
            live.ran.close(id, crate::model::now_ms());
        }
        save(engine, &live.processes);
    }
    for (id, _) in gone {
        if engine.read(|s| s.session_open(&id)) {
            let _ = engine.commit(&id, None, vec![Body::AgentState { agent: id.clone(), status: "ended".into() }]);
        }
    }
}

/// Whether `kind` can name a kind of working agent (claude, codex, grok_build): not the human's or
/// the supervisor's name, and nothing that could read as a sentence where agents are listed.
pub fn is_kind(kind: &str) -> bool {
    !crate::identities::reserved(kind) && kind.len() <= 32 && kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// A hook of this session came from `process`. (Not in the cloud: process numbers mean something
/// on one machine only, and there a token says who calls.)
pub fn seen(engine: &Engine, kind: &str, session: &str, process: &str) {
    if engine.remote || process.is_empty() || process.len() > 64 {
        return;
    }
    // a subagent runs in its parent's process and shares its MCP server
    let id = sessions::agent_id(kind, session.split('/').next().unwrap_or(session));
    bind(engine, &id, kind, process, false);
}

fn bind(engine: &Engine, id: &str, kind: &str, process: &str, calls: bool) {
    let now = crate::model::now_ms();
    let mut live = engine.live.lock().unwrap();
    if live.processes.len() > 4_000 {
        live.processes.retain(|_, b| now - b.at < 24 * 3_600_000);
    }
    let changed = match live.processes.get_mut(id).filter(|b| b.process == process) {
        Some(b) => {
            let changed = !b.sure || (calls && !b.calls);
            (b.at, b.sure, b.calls) = (now, true, b.calls || calls);
            changed
        }
        None => {
            let b = Bound { kind: kind.into(), process: process.into(), birth: crate::process::birth(process), at: now, calls, sure: false };
            live.processes.insert(id.to_string(), b);
            true
        }
    };
    if changed {
        save(engine, &live.processes);
    }
}

/// The session name of an agent known only through MCP: its folder's, and for a second client of
/// the same kind in the same folder at the same time, its process's as well.
fn mcp_session(cwd: &str, process: Option<&str>) -> String {
    let folder = &crate::index::hash_hex(cwd.as_bytes())[..6];
    match process {
        Some(p) => format!("mcp{folder}-{}", &crate::index::hash_hex(p.as_bytes())[..6]),
        None => format!("mcp{folder}"),
    }
}

/// A hook saw `agent` start the MCP call `tool_use`.
pub fn step(engine: &Engine, agent: &str, tool_use: &str) {
    let now = crate::model::now_ms();
    let mut live = engine.live.lock().unwrap();
    if live.steps.len() > 2_000 {
        live.steps.retain(|_, (_, at)| now - *at < 3_600_000);
    }
    live.steps.insert(tool_use.to_string(), (agent.to_string(), now));
}

/// The session a subagent works for (its top-level agent, while State knows it); anyone else is
/// their own.
pub fn session_agent(engine: &Engine, id: &str) -> String {
    engine.read(|s| {
        let lead = s.agents.get(id).filter(|a| a.is_subagent()).map(|a| sessions::agent_id(&a.kind, a.family()));
        lead.filter(|l| s.agents.contains_key(l)).unwrap_or_else(|| id.to_string())
    })
}

/// A call that came with the operator's key or token and names no agent, no kind and no folder is
/// the human's own. Only who has seen the key says so (`api::rpc`, `Cloud::authorize`), and it then
/// stands in the call: `caller` never takes a call that says nothing for the human's.
pub fn by_the_human(method: &str, p: &mut Value) {
    if p.is_object() && ["agent", "kind", "cwd"].iter().all(|k| ps(p, k).is_none()) {
        p[if KIND_IS_ITS_OWN.contains(&method) { "agent" } else { "kind" }] = "human".into();
    }
}

/// Methods whose `kind` may be the note's or the problem's (spec M-MEM-2 and M-CONF-1).
pub const KIND_IS_ITS_OWN: &[&str] = &["memory.remember", "conflict.open"];

/// Whether a call without the operator's key may speak for the agent it names: on a connected machine
/// for this machine's only. What the cloud decides (`rpc::FORWARD`) goes there with the machine's own
/// token, which may be an operator's, and that is believed whoever it speaks for.
pub fn of_this_machine(engine: &Engine, method: &str, p: &Value) -> Result<(), String> {
    let named = ps(p, "agent").filter(|_| crate::rpc::FORWARD.contains(&method));
    match named.filter(|a| engine.read(|s| s.agents.get(*a).is_some_and(|a| !engine.here(&a.cwd)))) {
        Some(a) => Err(format!("{a} works on another machine: without the operator key a call speaks for this machine's agents only")),
        None => Ok(()),
    }
}

/// Resolve who is calling: explicit `agent`, or `{kind, cwd, process, ancestors, tool_use}` (all an
/// MCP server knows).
pub fn caller(engine: &Engine, p: &Value) -> Result<String, String> {
    if let Some(a) = ps(p, "agent") {
        return Ok(a.to_string());
    }
    let kind = ps(p, "kind").unwrap_or("agent");
    // a supervisor (or a human through an assistant) is never mistaken for the worker whose
    // worktree it happens to sit in
    if kind == "supervisor" || kind == "human" {
        return Ok(kind.to_string());
    }
    let process = calling_process(engine, kind, p);
    // Claude Code named the step this call is, and its hook of that step said who takes it: a
    // subagent shares its parent's process and MCP server, and only this tells the two apart
    if let Some(id) = ps(p, "tool_use").and_then(|t| engine.live.lock().unwrap().steps.get(t).map(|(id, _)| id.clone())) {
        if let Some(pr) = process {
            bind(engine, &session_agent(engine, &id), kind, pr, true);
        }
        return Ok(id);
    }
    let folder = ps(p, "cwd").unwrap_or("");
    let mut call = Call { engine, kind, process, cwd: engine.ns(folder), worktree: engine.git_info(folder).map(|i| i.toplevel), others: vec![] };
    if let Some(id) = call.in_the_same_process() {
        return Ok(id);
    }
    call.others = call.from_another_process();
    if let Some(id) = call.in_the_same_folder().or_else(|| call.outside_any_repository()).or_else(|| call.not_in_the_replica_yet()) {
        return Ok(id);
    }
    if call.cwd.is_empty() {
        return Ok(format!("{kind}-anon"));
    }
    call.first_contact()
}

/// The process that started the MCP server or, when that is a launcher (`doppler run --`, `npx`),
/// the nearest one above it that some session's hooks named.
fn calling_process<'a>(engine: &Engine, kind: &str, p: &'a Value) -> Option<&'a str> {
    let first = ps(p, "process").filter(|_| !engine.remote)?;
    let above = p.get("ancestors").and_then(|a| a.as_array()).into_iter().flatten().filter_map(|v| v.as_str());
    let live = engine.live.lock().unwrap();
    let known = |pr: &&str| live.processes.values().any(|b| b.kind == kind && b.process == **pr);
    Some(std::iter::once(first).chain(above).find(known).unwrap_or(first))
}

/// What is known of a call that does not say whose it is.
struct Call<'a> {
    engine: &'a Engine,
    kind: &'a str,
    process: Option<&'a str>,
    cwd: String,
    worktree: Option<String>,
    /// the sessions here that are known to call from another process: this call is not theirs
    others: Vec<String>,
}

impl Call<'_> {
    fn bind(&self, id: &str) {
        if let Some(pr) = self.process {
            bind(self.engine, id, self.kind, pr, true);
        }
    }

    fn is_here(&self, a: &Agent) -> bool {
        a.cwd == self.cwd || (self.worktree.is_some() && a.worktree == self.worktree)
    }

    fn at_work(&self, id: &str) -> bool {
        self.engine.read(|s| s.session_open(id))
    }

    /// The session whose hooks run in the same process. An app may run many sessions in one
    /// process: then the one in this folder, then the one whose hook came last.
    fn in_the_same_process(&self) -> Option<String> {
        let process = self.process?;
        let same: Vec<(String, Ms)> = self.engine.live.lock().unwrap().processes.iter().filter(|(_, b)| b.kind == self.kind && b.process == process).map(|(id, b)| (id.clone(), b.at)).collect();
        let (id, _) = self.engine.read(|s| {
            let ended = |id: &str| s.session_over(id);
            same.into_iter().filter(|(id, _)| !ended(id)).max_by_key(|(id, at)| (s.agents.get(id).is_some_and(|a| self.is_here(a)), *at))
        })?;
        self.bind(&id);
        Some(id)
    }

    fn from_another_process(&self) -> Vec<String> {
        let Some(process) = self.process else { return vec![] };
        let calling = |b: &Bound| b.kind == self.kind && b.process != process && b.calls;
        let theirs: Vec<(String, String)> = self.engine.live.lock().unwrap().processes.iter().filter(|(_, b)| calling(b)).map(|(id, b)| (id.clone(), b.process.clone())).collect();
        let here = |id: &str| self.engine.read(|s| s.agents.get(id).is_some_and(|a| self.is_here(a)));
        theirs.into_iter().filter(|(id, process)| here(id) && crate::process::alive(process)).map(|(id, _)| id).collect()
    }

    /// One of `others`, or a subagent of one.
    fn is_other(&self, a: &Agent) -> bool {
        !self.others.is_empty() && self.others.contains(&sessions::agent_id(self.kind, a.session.split('/').next().unwrap_or(&a.session)))
    }

    /// The latest session of this kind in this folder, but none that is known to call from another
    /// process.
    fn in_the_same_folder(&self) -> Option<String> {
        let own = self.process.map(|pr| sessions::agent_id(self.kind, &mcp_session(&self.cwd, Some(pr))));
        if let Some(own) = own.filter(|id| self.at_work(id)) {
            return Some(own);
        }
        let (id, mcp) = self.engine.read(|s| {
            s.agents
                .values()
                .filter(|a| a.kind == self.kind && a.status != "ended" && self.is_here(a) && !self.is_other(a))
                // a session named after another process is that client's (ours was looked for above)
                .filter(|a| !(a.session.starts_with("mcp") && a.session.contains('-')))
                // an MCP server belongs to the session that started it, never to one of its subagents
                .max_by_key(|a| (!a.is_subagent(), a.last_seen))
                .map(|a| (a.id.clone(), a.session.starts_with("mcp")))
        })?;
        // an agent known only through MCP has no hooks to say which process it is
        if mcp {
            self.bind(&id);
        }
        Some(id)
    }

    /// An MCP server started outside any repository (Antigravity starts it in "/"): it belongs to
    /// the agent of this kind that is working right now, not to a second identity.
    fn outside_any_repository(&self) -> Option<String> {
        if self.worktree.is_some() {
            return None;
        }
        // only this machine's agents: an edge's replica also holds every other machine's
        let root = self.engine.ns("/");
        self.engine.read(|s| {
            s.agents
                .values()
                .filter(|a| a.kind == self.kind && a.status != "ended" && a.worktree.is_some() && a.cwd.starts_with(&root) && !a.session.starts_with("mcp") && !a.is_subagent() && !self.is_other(a))
                .max_by_key(|a| a.last_seen)
                .map(|a| a.id.clone())
        })
    }

    /// On an edge: a session that started here and that the cloud has not sent back yet. (One that
    /// ended after its last step here has no more calls.)
    fn not_in_the_replica_yet(&self) -> Option<String> {
        let follower = self.engine.follower.lock().unwrap().clone()?;
        let id = follower.local_agents.lock().unwrap().get(&(self.kind.to_string(), self.cwd.clone())).cloned();
        let over = |a: &String, at: Ms| self.engine.read(|s| s.agents.get(a).is_some_and(|x| x.status == "ended" && x.last_seen >= at));
        id.filter(|(a, at)| !self.others.contains(a) && !over(a, *at)).map(|(a, _)| a)
    }

    /// First contact over MCP before any hook: register a session keyed by the folder, or by the
    /// folder and the process when another client holds the folder's name.
    fn first_contact(&self) -> Result<String, String> {
        let plain = mcp_session(&self.cwd, None);
        let session = match self.process {
            Some(pr) if self.others.contains(&sessions::agent_id(self.kind, &plain)) => mcp_session(&self.cwd, Some(pr)),
            _ => plain,
        };
        let (id, _, bodies) = sessions::ensure_agent(self.engine, self.kind, &session, &self.cwd);
        if !self.engine.stage_caller(&id, bodies.clone()) {
            self.engine.commit(&id, None, bodies)?;
        }
        self.bind(&id);
        Ok(id)
    }
}

/// The client closed its MCP server: an agent known only through it is over. Returns whether there
/// was one.
pub fn closed(engine: &Engine, p: &Value) -> Result<bool, String> {
    let kind = ps(p, "kind").unwrap_or("agent");
    let cwd = engine.ns(ps(p, "cwd").unwrap_or(""));
    let process = ps(p, "process").filter(|_| !engine.remote);
    let plain = sessions::agent_id(kind, &mcp_session(&cwd, None));
    let mut ids = vec![];
    if let Some(pr) = process {
        ids.push(sessions::agent_id(kind, &mcp_session(&cwd, Some(pr))));
        // the folder's name may be another client's
        let theirs = engine.live.lock().unwrap().processes.get(&plain).map(|b| b.process != pr).unwrap_or(false);
        if !theirs {
            ids.push(plain);
        }
    } else {
        ids.push(plain);
    }
    let live: Vec<String> = engine.read(|s| ids.into_iter().filter(|id| s.session_open(id)).collect());
    for id in &live {
        engine.commit(id, None, vec![Body::AgentState { agent: id.clone(), status: "ended".into() }])?;
        let mut l = engine.live.lock().unwrap();
        l.processes.remove(id);
        save(engine, &l.processes);
    }
    Ok(!live.is_empty())
}
