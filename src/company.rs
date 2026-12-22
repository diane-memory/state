//! Who else works where an agent does. One that works alone is asked for nothing that only others
//! need (its plans, a look for news), and hears in one line when that is over.

use crate::engine::Engine;
use crate::model::{Agent, State};
use crate::words::{name, quote_to};
use std::collections::HashSet;
use std::path::Path;

/// They work in one repository or, outside any, in one folder or a folder inside it.
pub fn beside(one: &Agent, other: &Agent) -> bool {
    let inside = |a: &Agent, b: &Agent| Path::new(&a.cwd).starts_with(&b.cwd);
    one.repo == other.repo && (one.repo.is_some() || inside(one, other) || inside(other, one))
}

/// The agents of other families whose sessions are not over, where `me` works. (For a session in the
/// folder above some repositories, those in them too. They do not count it: whether it has to do
/// with their repository is not known.)
pub fn others<'a>(s: &'a State, me: &'a Agent) -> impl Iterator<Item = &'a Agent> {
    let below = |a: &Agent| me.repo.is_none() && Path::new(&a.cwd).starts_with(&me.cwd);
    s.active_agents().filter(move |a| a.id != me.id && !s.same_family(&a.id, &me.id) && (beside(me, a) || below(a)))
}

/// Whether nobody else works where this agent does, for an answer that says so: from then on it is
/// to hear when that is over. Never of an agent State does not know, nor while the team is out of
/// reach.
pub fn says_alone(engine: &Engine, agent: &str) -> bool {
    let alone = engine.cut_off().is_none() && engine.read(|s| s.agents.get(agent).is_some_and(|me| others(s, me).next().is_none()));
    if alone {
        engine.live.lock().unwrap().alone.insert(agent.to_string());
    }
    alone
}

/// A session was just told whether it works alone.
pub fn briefed(engine: &Engine, agent: &str, alone: bool) {
    let mut live = engine.live.lock().unwrap();
    if alone { live.alone.insert(agent.to_string()) } else { live.alone.remove(agent) };
}

/// Who may have been told that it works alone before the daemon stopped, which is not kept: who was
/// there before the others.
pub fn first_ones(s: &State) -> HashSet<String> {
    s.active_agents().filter(|a| !a.is_subagent() && others(s, a).all(|o| o.first_seen > a.first_seen)).map(|a| a.id.clone()).collect()
}

/// For an agent that was told it works alone, once: who works there too now, and what that asks of
/// it. A session that was only opened, and has done nothing yet, is not at work.
pub fn arrived(engine: &Engine, agent: &str) -> Option<String> {
    if !engine.live.lock().unwrap().alone.contains(agent) {
        return None;
    }
    let (first, more) = engine.read(|s| {
        let goal = |a: &'_ Agent| a.intention.as_ref().map(|i| i.text.clone()).filter(|t| !t.is_empty());
        let busy = |a: &Agent| a.writes > 0 || goal(a).is_some() || a.status == "active" && a.last_seen > a.first_seen || s.claims.values().any(|c| c.agent == a.id);
        // (the lead stands for its subagents, those that are done included)
        let at_work = |a: &&Agent| !a.is_subagent() && s.agents.values().any(|x| s.same_family(&x.id, &a.id) && busy(x));
        let mut found: Vec<&Agent> = others(s, s.agents.get(agent)?).filter(at_work).collect();
        found.sort_by_key(|a| std::cmp::Reverse((a.last_seen, &a.id)));
        let first = found.first()?;
        let on = first.branch.as_ref().map(|b| format!(" on {}", name(b, 100))).unwrap_or_default();
        let what = goal(first).map(|text| format!(" ({})", quote_to(&text, 100))).unwrap_or_default();
        Some((format!("{}{on}{what}", s.agent_label(&first.id)), found.len() - 1))
    })?;
    // (of two steps at once, one says it)
    if !engine.live.lock().unwrap().alone.remove(agent) {
        return None;
    }
    let work = if more == 0 { format!("{first} works") } else { format!("{first} and {more} more work") };
    Some(format!("{work} here too now. From here on say what you are about to change → state_intend, and claim first what git cannot merge (a migration number, a lockfile, a generated file, a shared database) → state_claim."))
}
