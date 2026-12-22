//! What a cloud workspace takes from an edge (`edge.rs`): the steps it queued, and the index of its
//! worktrees. An edge speaks only for its own machine; `push.rs` has the rule.

use crate::edge::{Batch, UNREADABLE};
use crate::engine::Engine;
use crate::git::GitInfo;
use crate::index::FileInfo;
use crate::model::*;
use crate::push::Pushed;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

/// An edge speaks only for its machine: agents whose working directory is on it, worktrees
/// under its prefix. `fresh` holds agents this push itself introduces.
fn speaks_for(engine: &Engine, prefix: &str, fresh: &HashSet<String>, agent: &str) -> bool {
    fresh.contains(agent) || engine.read(|s| s.agents.get(agent).map(|a| crate::push::on(prefix, &a.cwd)).unwrap_or(false))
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
