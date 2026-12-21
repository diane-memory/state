//! Who is calling. A call names its agent outright, or gives what an MCP server knows of the
//! session that started it: the agent's kind, the folder, and the process it was started by. Hooks
//! report the same process with the session's id, so the process ties a tool call to its session,
//! also when several sessions of one agent work in one folder.

use crate::engine::Engine;
use crate::hooks;
use crate::model::{Body, Ms};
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

impl Bound {
    /// The session's process was here and is not any more.
    fn gone(&self) -> bool {
        self.sure && self.birth.as_ref().is_some_and(|born| crate::process::over(&self.process, born))
    }
}

const TABLE: &str = "processes.json";

/// What any call may carry about who makes it and how it travels, beside the method's own
/// parameters. A method that refuses what it does not know (tasks) lets these through.
pub const ABOUT_THE_CALL: &[&str] = &["agent", "kind", "cwd", "process", "ancestors", "tool_use", "session", "by", "via", "targets", "call_id", "idem"];

/// The table a daemon left behind.
pub fn load(dir: &std::path::Path) -> HashMap<String, Bound> {
    std::fs::read(dir.join(TABLE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Rarely: when a session starts, moves to another process or ends.
fn save(engine: &Engine, table: &HashMap<String, Bound>) {
    let tmp = engine.dir.join(format!("{TABLE}.tmp"));
    if serde_json::to_vec(table).ok().and_then(|b| std::fs::write(&tmp, b).ok()).is_some() {
        let _ = std::fs::rename(&tmp, engine.dir.join(TABLE));
    }
}

/// End the sessions whose process is gone. An agent that was killed, or whose terminal was closed,
/// sends no SessionEnd: shown as working and holding its task, it would stop its own successor.
pub fn bury(engine: &Engine) {
    if engine.remote {
        return;
    }
    let bound: Vec<(String, Bound)> = engine.live.lock().unwrap().processes.iter().map(|(id, b)| (id.clone(), b.clone())).collect();
    let mut gone: Vec<(String, Bound)> = bound.into_iter().filter(|(_, b)| b.gone()).collect();
    if gone.is_empty() {
        return;
    }
    {
        let mut live = engine.live.lock().unwrap();
        // (not one that came back in another process meanwhile, nor one that another hook ends now)
        gone.retain(|(id, b)| live.processes.get(id).is_some_and(|n| n.process == b.process && n.birth == b.birth));
        for (id, _) in &gone {
            live.processes.remove(id);
            live.ran.close(id, crate::model::now_ms());
        }
        save(engine, &live.processes);
    }
    for (id, _) in gone {
        if engine.read(|s| s.agents.get(&id).map(|a| a.status != "ended").unwrap_or(false)) {
            let _ = engine.commit(&id, None, vec![Body::AgentState { agent: id.clone(), status: "ended".into() }]);
        }
    }
}

/// Whether `kind` can name a kind of working agent (claude, codex, grok_build): not the human's or
/// the supervisor's name, and nothing that could read as a sentence where agents are listed.
pub fn is_kind(kind: &str) -> bool {
    !crate::identities::reserved(kind) && kind.len() <= 32 && kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn text<'a>(p: &'a Value, k: &str) -> Option<&'a str> {
    p.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}

/// A hook of this session came from `process`. (Not in the cloud: process numbers mean something
/// on one machine only, and there a token says who calls.)
pub fn seen(engine: &Engine, kind: &str, session: &str, process: &str) {
    if engine.remote || process.is_empty() || process.len() > 64 {
        return;
    }
    // a subagent runs in its parent's process and shares its MCP server
    let id = hooks::agent_id(kind, session.split('/').next().unwrap_or(session));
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
        let lead = s.agents.get(id).filter(|a| a.is_subagent()).map(|a| hooks::agent_id(&a.kind, a.family()));
        lead.filter(|l| s.agents.contains_key(l)).unwrap_or_else(|| id.to_string())
    })
}

/// Resolve who is calling: explicit `agent`, or `{kind, cwd, process, ancestors, tool_use}` (all an
/// MCP server knows).
pub fn caller(engine: &Engine, p: &Value) -> Result<String, String> {
    if let Some(a) = text(p, "agent") {
        return Ok(a.to_string());
    }
    let kind = text(p, "kind").unwrap_or("agent");
    // a supervisor (or a human through an assistant) is never mistaken for the worker whose
    // worktree it happens to sit in
    if kind == "supervisor" || kind == "human" {
        return Ok(kind.to_string());
    }
    // the process that started the MCP server or, when that is a launcher (`doppler run --`, `npx`),
    // the nearest one above it that some session's hooks named
    let above = p.get("ancestors").and_then(|a| a.as_array()).into_iter().flatten().filter_map(|v| v.as_str());
    let process = text(p, "process").filter(|_| !engine.remote).map(|first| {
        let live = engine.live.lock().unwrap();
        let known = |pr: &&str| live.processes.values().any(|b| b.kind == kind && b.process == **pr);
        std::iter::once(first).chain(above).find(known).unwrap_or(first)
    });
    // Claude Code named the step this call is, and its hook of that step said who takes it: a
    // subagent shares its parent's process and MCP server, and only this tells the two apart
    if let Some(id) = text(p, "tool_use").and_then(|t| engine.live.lock().unwrap().steps.get(t).map(|(id, _)| id.clone())) {
        if let Some(pr) = process {
            bind(engine, &session_agent(engine, &id), kind, pr, true);
        }
        return Ok(id);
    }
    let cwd_raw = text(p, "cwd").unwrap_or("");
    let wt = engine.git_info(cwd_raw).map(|i| i.toplevel);
    let cwd_ns = engine.ns(cwd_raw);
    let cwd = cwd_ns.as_str();
    let ended = |id: &str| engine.read(|s| s.agents.get(id).map(|a| a.status == "ended").unwrap_or(false));
    let here = |id: &str| engine.read(|s| s.agents.get(id).map(|a| a.cwd == cwd || (wt.is_some() && a.worktree == wt)).unwrap_or(false));

    // 1. the session whose hooks run in the same process. An app may run many sessions in one
    //    process: then the one in this folder, then the one whose hook came last.
    let mut others: Vec<String> = Vec::new();
    if let Some(pr) = process {
        let (mine, taken): (Vec<(String, Ms)>, Vec<(String, String)>) = {
            let live = engine.live.lock().unwrap();
            let mine = live.processes.iter().filter(|(_, b)| b.kind == kind && b.process == pr).map(|(id, b)| (id.clone(), b.at)).collect();
            (mine, live.processes.iter().filter(|(_, b)| b.kind == kind && b.process != pr && b.calls).map(|(id, b)| (id.clone(), b.process.clone())).collect())
        };
        if let Some((id, _)) = mine.into_iter().filter(|(id, _)| !ended(id)).max_by_key(|(id, at)| (here(id), *at)) {
            bind(engine, &id, kind, pr, true);
            return Ok(id);
        }
        others = taken.into_iter().filter(|(id, theirs)| here(id) && crate::process::alive(theirs)).map(|(id, _)| id).collect();
    }

    // a session known to call from another process, or a subagent of one
    let elsewhere = |a: &crate::model::Agent| !others.is_empty() && others.contains(&hooks::agent_id(kind, a.session.split('/').next().unwrap_or(&a.session)));

    // 2. the latest session of this kind in this folder, but none that is known to call from
    //    another process
    let own = process.map(|pr| hooks::agent_id(kind, &mcp_session(cwd, Some(pr)))).filter(|id| engine.read(|s| s.agents.contains_key(id)) && !ended(id));
    let found = own.or_else(|| {
        engine.read(|s| {
            s.agents
                .values()
                .filter(|a| a.kind == kind && a.status != "ended" && (a.cwd == cwd || (wt.is_some() && a.worktree == wt)) && !elsewhere(a))
                // a session named after another process is that client's (`own` found ours)
                .filter(|a| !(a.session.starts_with("mcp") && a.session.contains('-')))
                // an MCP server belongs to the session that started it, never to one of its subagents
                .max_by_key(|a| (!a.is_subagent(), a.last_seen))
                .map(|a| (a.id.clone(), a.session.starts_with("mcp")))
        })
        .map(|(id, mcp)| {
            // an agent known only through MCP has no hooks to say which process it is
            if let (true, Some(pr)) = (mcp, process) {
                bind(engine, &id, kind, pr, true);
            }
            id
        })
    });
    if let Some(a) = found {
        return Ok(a);
    }
    // 3. an MCP server started outside any repository (Antigravity starts it in "/"): it belongs
    //    to the agent of this kind that is working right now, not to a second identity
    if wt.is_none() {
        // only this machine's agents: an edge's replica also holds every other machine's
        let root = engine.ns("/");
        let live = engine.read(|s| {
            s.agents
                .values()
                .filter(|a| a.kind == kind && a.status != "ended" && a.worktree.is_some() && a.cwd.starts_with(&root) && !a.session.starts_with("mcp") && !a.is_subagent() && !elsewhere(a))
                .max_by_key(|a| a.last_seen)
                .map(|a| a.id.clone())
        });
        if let Some(a) = live {
            return Ok(a);
        }
    }
    let local = engine.follower.lock().unwrap().as_ref().and_then(|f| f.local_agents.lock().unwrap().get(&(kind.to_string(), cwd.to_string())).cloned());
    if let Some(a) = local.filter(|a| !others.contains(a)) {
        return Ok(a);
    }
    if cwd.is_empty() {
        return Ok(text(p, "kind").map(|k| format!("{k}-anon")).unwrap_or_else(|| "human".into()));
    }
    // 4. first contact over MCP before any hook: register a session keyed by the folder, or by the
    //    folder and the process when another client holds the folder's name
    let plain = mcp_session(cwd, None);
    let session = match process {
        Some(pr) if others.contains(&hooks::agent_id(kind, &plain)) => mcp_session(cwd, Some(pr)),
        _ => plain,
    };
    let (id, _, bodies) = hooks::ensure_agent(engine, kind, &session, cwd);
    if !engine.stage_caller(&id, bodies.clone()) {
        engine.commit(&id, None, bodies)?;
    }
    if let Some(pr) = process {
        bind(engine, &id, kind, pr, true);
    }
    Ok(id)
}

/// The client closed its MCP server: an agent known only through it is over. Returns whether there
/// was one.
pub fn closed(engine: &Engine, p: &Value) -> Result<bool, String> {
    let kind = text(p, "kind").unwrap_or("agent");
    let cwd = engine.ns(text(p, "cwd").unwrap_or(""));
    let process = text(p, "process").filter(|_| !engine.remote);
    let plain = hooks::agent_id(kind, &mcp_session(&cwd, None));
    let mut ids = vec![];
    if let Some(pr) = process {
        ids.push(hooks::agent_id(kind, &mcp_session(&cwd, Some(pr))));
        // the folder's name may be another client's
        let theirs = engine.live.lock().unwrap().processes.get(&plain).map(|b| b.process != pr).unwrap_or(false);
        if !theirs {
            ids.push(plain);
        }
    } else {
        ids.push(plain);
    }
    let live: Vec<String> = engine.read(|s| ids.into_iter().filter(|id| s.agents.get(id).map(|a| a.status != "ended").unwrap_or(false)).collect());
    for id in &live {
        engine.commit(id, None, vec![Body::AgentState { agent: id.clone(), status: "ended".into() }])?;
        let mut l = engine.live.lock().unwrap();
        l.processes.remove(id);
        save(engine, &l.processes);
    }
    Ok(!live.is_empty())
}
