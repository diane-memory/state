//! Whose a change found on disk is, and whose a commit: the session whose command made it, as far as
//! that can be told, else nobody. (`steps.rs` keeps which commands ran when.)

use crate::engine::Engine;
use crate::git::{changed_at, Move};
use crate::model::*;
use crate::observe::overlay;
use crate::steps::Who;

/// Who changed a file: the session whose command ran when it changed. With several, their common
/// lead if they are one party, else nobody. When no command ran, `otherwise`, unless the file is
/// older than that session.
pub fn writer(engine: &Engine, place: &str, root: &str, rel: &str, res: &str, otherwise: Option<&str>) -> Option<String> {
    let at = changed_at(root, rel);
    let who = engine.live.lock().unwrap().ran.wrote(place, res, at);
    session(engine, who).unwrap_or_else(|| {
        let a = shared_writer(engine, place, &[res.to_string()]).unwrap_or_else(|| otherwise.map(|a| a.to_string()))?;
        let seen = engine.live.lock().unwrap().ran.first_seen(&a).unwrap_or(Ms::MAX);
        let since = engine.read(|s| s.agents.get(&a).map(|a| a.first_seen)).unwrap_or(0).min(seen);
        (at + 10 >= since).then_some(a)
    })
}

/// Whose command it was: with several sessions, their common lead if there is one. None when no
/// command ran.
pub fn session(engine: &Engine, who: Who) -> Option<Option<String>> {
    match who {
        Who::One(a) => Some(Some(a)),
        Who::Several(all) => Some(common_lead(engine, &all)),
        Who::Unknown => None,
    }
}

/// The session these agents all belong to, themselves or as its subagents. None with a teammate among
/// them: the others would hear of the lead's change, which it did not make.
fn common_lead(engine: &Engine, all: &[String]) -> Option<String> {
    engine.read(|s| {
        let first = s.agents.get(all.first()?)?;
        if !all.iter().all(|a| s.same_family(a, &first.id) && s.agents.get(a).is_some_and(|a| !a.teammate)) {
            return None;
        }
        s.agents.values().find(|a| a.kind == first.kind && a.session == first.family()).map(|a| a.id.clone())
    })
}

/// Who made a commit in this worktree: the session whose command did it; without such a command,
/// whoever wrote its files, or works here.
pub fn committer(engine: &Engine, place: &str, subject: &str, made: Option<&Move>, res: &[String], otherwise: Option<&str>) -> Option<String> {
    let who = made.map(|m| engine.live.lock().unwrap().ran.committed(place, subject, &m.verb, m.at)).unwrap_or(Who::Unknown);
    session(engine, who).or_else(|| shared_writer(engine, place, res)).unwrap_or_else(|| otherwise.map(|a| a.to_string()).or_else(|| worktree_owner(engine, place)))
}

/// Who a change found on disk belongs to when no command accounts for it: the main session working
/// in that worktree right now. Nobody when no agent there is live: a change made from outside (a
/// person, a script, another worktree's agent copying files) must not be blamed on an agent that
/// has ended or moved on.
pub fn worktree_agent(engine: &Engine, path: &str) -> Option<String> {
    let live = working_in(engine, path);
    // the main session, not its subagents
    live.into_iter().max_by_key(|a| (!a.is_subagent(), a.last_seen)).map(|a| a.id)
}

/// The agents at work in a worktree: heard of within ten minutes. One that reads, thinks or tests
/// for longer without a word is still there when nobody else is and its process runs.
pub fn working_in(engine: &Engine, path: &str) -> Vec<Agent> {
    let now = now_ms();
    let here: Vec<Agent> = engine.read(|s| s.agents.values().filter(|a| a.worktree.as_deref() == Some(path) && a.status != "ended").cloned().collect());
    let (live, quiet): (Vec<Agent>, Vec<Agent>) = here.into_iter().partition(|a| now - a.last_seen <= 10 * 60_000);
    if !live.is_empty() {
        return live;
    }
    let live = engine.live.lock().unwrap();
    let there = |a: &Agent| a.status == "active" && !a.is_subagent() && now - a.last_seen < 6 * 3_600_000 && live.processes.get(&a.id).map(|b| crate::process::alive(&b.process)).unwrap_or(true);
    let quiet: Vec<Agent> = quiet.into_iter().filter(there).collect();
    if quiet.len() == 1 { quiet } else { vec![] }
}

/// In a checkout shared by several live sessions, a change found on disk belongs to the session
/// whose own tool calls last wrote these files (within half an hour); when none did, to nobody
/// rather than to a guess. None when the checkout is not shared: the caller keeps its usual pick.
fn shared_writer(engine: &Engine, path: &str, res: &[String]) -> Option<Option<String>> {
    let now = now_ms();
    let live = working_in(engine, path);
    if live.iter().filter(|a| a.stands_alone()).count() < 2 {
        return None;
    }
    let last = |a: &str| -> Ms { engine.read(|s| res.iter().map(|r| s.touches.get(r).and_then(|m| m.get(a)).map(|t| t.last_write).unwrap_or(0)).max().unwrap_or(0)).max(res.iter().map(|r| overlay(engine, a, "write", r)).max().unwrap_or(0)) };
    Some(live.into_iter().map(|a| (last(&a.id), a.id)).filter(|(t, _)| *t > now - 30 * 60_000).max().map(|(_, a)| a))
}

/// For a commit: the live agent, else whoever last worked in the worktree.
fn worktree_owner(engine: &Engine, path: &str) -> Option<String> {
    worktree_agent(engine, path).or_else(|| engine.read(|s| s.worktrees.get(path).and_then(|w| w.agent.clone())))
}
