//! What a cloud workspace takes from an edge (`edge.rs`): the steps it queued, and the index of its
//! worktrees. An edge speaks only for its own machine; `push.rs` has the rule.

use crate::edge::{Batch, IndexDelta, UNREADABLE};
use crate::engine::Engine;
use crate::git::GitInfo;
use crate::analyze::FileInfo;
use crate::model::*;
use crate::push::Pushed;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::Ordering::Relaxed;

/// The refusal of a push from an edge that followed another log than this one (spec EDGE-10).
pub const ANOTHER_LOG: &str = "this server's log is not the one these steps were made under (it was restored from a backup): take a snapshot, then send them again without the ids of the other log";

/// An edge speaks only for its machine: agents whose working directory is on it, worktrees
/// under its prefix. `fresh` holds agents this push itself introduces.
fn speaks_for(engine: &Engine, prefix: &str, fresh: &HashSet<String>, agent: &str) -> bool {
    fresh.contains(agent) || engine.read(|s| s.agents.get(agent).map(|a| crate::push::on(prefix, &a.cwd)).unwrap_or(false))
}

/// Whether somebody of this machine works in a project, or a worktree of its is there: only then may
/// the machine say that the project has another id now.
fn works_in(engine: &Engine, prefix: &str, repo: &str) -> bool {
    engine.read(|s| s.worktrees.values().any(|w| w.repo == repo && crate::push::on(prefix, &w.path)) || s.agents.values().any(|a| a.repo.as_deref() == Some(repo) && crate::push::on(prefix, &a.cwd)))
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

/// An agent's id, kind and status as State makes them (spec ID-2), and a name an agent can have: they
/// are shown to people and to other agents as State's own words. An agent that is called something
/// else gets the name its kind and folder give it. False: not an agent's id, kind or status.
fn proper(b: &mut Body) -> bool {
    match b {
        Body::AgentSeen { agent, kind, name, cwd, worktree, .. } => {
            if !crate::sessions::is_name(name) {
                *name = crate::sessions::called(kind, worktree.as_deref().unwrap_or(cwd), None);
            }
            let id = !agent.is_empty() && agent.len() <= 64 && agent.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            id && crate::callers::is_kind(kind)
        }
        Body::AgentState { status, .. } => ["active", "idle", "ended"].contains(&status.as_str()),
        _ => true,
    }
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
    // what it knew was of another log: the ids it names are other things here, and this log may lack
    // the very sessions that did the work
    let mut knew: Vec<Place> = batches.iter().filter_map(|b| serde::Deserialize::deserialize(&b["knows"]).ok()).collect();
    knew.dedup();
    if !knew.into_iter().all(|p| engine.holds(p)) {
        return Err(ANOTHER_LOG.into());
    }
    let prefix = crate::identities::machine(edge);
    // worktrees whose index this server lacks: the edge sends it again
    let mut need_index: HashSet<String> = HashSet::new();
    let mut fresh: HashSet<String> = HashSet::new();
    let mut refused = 0usize;
    let mut seen: Vec<String> = Vec::new();
    for b in batches {
        let Some(Batch { seq, actor, bodies, index, git, late_ms, .. }) = read_batch(b, &mut refused) else { continue };
        for g in git.into_iter().filter(|g| crate::push::on(&prefix, &g.cwd) && crate::push::on(&prefix, &g.info.toplevel)) {
            engine.remote_git.lock().unwrap().insert(g.cwd, GitInfo { root: String::new(), ..g.info });
        }
        take_index(engine, index.into_iter().filter(|d| crate::push::on(&prefix, &d.wt)).collect(), &mut need_index);
        let sent = bodies.len();
        let mut bodies: Vec<Body> = bodies.into_iter().filter_map(|mut x| (proper(&mut x) && admitted(engine, &prefix, &mut fresh, &x)).then_some(x)).collect();
        refused += sent - bodies.len();
        for body in &mut bodies {
            if let Body::WorktreeState { wt } = body {
                if !wt.was.is_empty() && !works_in(engine, &prefix, &wt.was) {
                    wt.was.clear();
                }
            }
        }
        let mut gone: Vec<String> = Vec::new();
        for body in &bodies {
            match body {
                Body::AgentSeen { agent, .. } => seen.push(agent.clone()),
                Body::WorktreeState { wt: Worktree { path, gone: true, .. } } => gone.push(path.clone()),
                Body::Touched { worktree: Some(w), .. } | Body::WorktreeState { wt: Worktree { path: w, .. } } if !engine.index.read().unwrap().scanned.contains(w) => {
                    need_index.insert(w.clone());
                }
                _ => {}
            }
        }
        if bodies.is_empty() {
            continue;
        }
        let actor = if actor == "git" || speaks_for(engine, &prefix, &fresh, &actor) { actor } else { format!("{edge} (edge)") };
        // the usual trip is not "late": those steps keep the server's time
        let late = if late_ms > 5_000 { late_ms } else { 0 };
        let taken = bodies.len();
        match engine.commit_late(&actor, Some(format!("edge:{edge}:{seq}")), bodies, late) {
            // it would fail each time it is sent, and hold up all that the machine did after it
            Err(e) if e == crate::engine::BROKEN => {
                refused += taken;
                continue;
            }
            r => r?,
        };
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

/// The files of a machine's worktrees that changed. `need`: the worktrees they are in that this
/// server has no index of.
fn take_index(engine: &Engine, changed: Vec<IndexDelta>, need: &mut HashSet<String>) {
    if changed.is_empty() {
        return;
    }
    let mut idx = engine.index.write().unwrap();
    for d in changed {
        let res = crate::index::file_res(&d.repo, &d.rel);
        match d.info {
            Some(f) => {
                let f = idx.one_copy(&res, f);
                idx.put(res, &d.wt, f)
            }
            None => idx.remove(&res, &d.wt),
        };
        if !idx.scanned.contains(&d.wt) {
            need.insert(d.wt);
        }
    }
}

/// Which files of a worktree's manifest the cloud does not know yet (by content hash).
pub fn manifest(engine: &Engine, edge: &str, body: &Value) -> Result<Value, String> {
    let wt = body["wt"].as_str().unwrap_or("");
    let repo = body["repo"].as_str().unwrap_or("");
    if !crate::push::describes(&crate::identities::machine(edge), wt, repo) {
        return Err("an edge may only describe its own worktrees".into());
    }
    // (it can tell more of a file now than when it sent it)
    let functions = body["functions"].as_u64();
    let stale = |f: &FileInfo| functions.is_some() && f.functions.as_ref().map(|f| f.scheme as u64) != functions;
    let mut missing = Vec::new();
    let mut idx = engine.index.write().unwrap();
    for e in body["entries"].as_array().into_iter().flatten() {
        let (Some(rel), Some(hash)) = (e[0].as_str(), e[1].as_str()) else { continue };
        let res = crate::index::file_res(repo, rel);
        // an edge's claims about content only ever stand for that edge
        let key = format!("{edge}|{res}#{hash}");
        match idx.blobs.get(&key).filter(|f| !stale(f)).cloned() {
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
        let a = idx.one_copy(&res, info);
        idx.blobs.insert(format!("{edge}|{res}#{}", a.hash), a.clone());
        idx.put(res, &wt, a);
    }
    let new = body["done"] == json!(true) && idx.scanned.insert(wt.clone());
    engine.metrics.index_files.store(idx.file_count() as u64, Relaxed);
    drop(idx);
    if new {
        missed(engine, &wt)?;
    }
    Ok(json!({"ok": true}))
}

/// A copy whose files this server knows only now (it was started a moment ago, or the copy is new): what
/// changed meanwhile in the APIs its agents build on is told to them, as if it had known them then.
/// (File by file: after a restart all machines come at once, and nobody's step waits for all of it.)
fn missed(engine: &Engine, wt: &str) -> Result<(), String> {
    use crate::api_news::{late_arrival, plan_arrival};
    let now = engine.now();
    let lately = |at: Ms| at > now - crate::engine::OVERLAP_WINDOW;
    let how = |t: &Touch| if lately(t.last_write) { Some("edits") } else { lately(t.last_read).then_some("read") };
    let agents: Vec<(String, Vec<String>)> = engine.read(|s| s.active_agents().filter(|a| a.worktree.as_deref() == Some(wt)).map(|a| (a.id.clone(), a.intention.as_ref().map_or(vec![], |i| i.resources.clone()))).collect());
    for (a, plans) in agents {
        let files: Vec<(String, &str)> = engine.read(|s| s.touches.iter().filter_map(|(r, by)| Some((r.clone(), how(by.get(&a)?)?))).collect());
        let mut news = Vec::new();
        let look = |f: &mut dyn FnMut(&State, &crate::index::Index)| {
            let idx = engine.index.read().unwrap();
            engine.read(|s| f(s, &idx));
        };
        look(&mut |s, idx| plan_arrival(s, idx, &a, &plans, now, &mut news));
        for (r, how) in &files {
            look(&mut |s, idx| late_arrival(s, idx, &a, r, how, now, &mut news));
        }
        engine.commit("reactor", None, news)?;
    }
    Ok(())
}
