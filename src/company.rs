//! Who else works where an agent does. One that works alone is asked for nothing that only others
//! need (its plans, locks, a look for news), and hears in one line when that is over.

use crate::engine::Engine;
use crate::model::{Agent, State};
use crate::words::{name, quote_to};
use std::collections::HashSet;

/// They work in one repository or, outside any, in one folder or a folder inside it.
pub fn beside(one: &Agent, other: &Agent) -> bool {
    let inside = |a: &Agent, b: &Agent| std::path::Path::new(&a.cwd).starts_with(&b.cwd);
    one.repo == other.repo && (one.repo.is_some() || inside(one, other) || inside(other, one))
}

/// The agents of other families whose sessions are not over, where `me` works.
pub fn others<'a>(s: &'a State, me: &'a Agent) -> impl Iterator<Item = &'a Agent> {
    s.active_agents().filter(|a| a.id != me.id && !s.same_family(&a.id, &me.id) && beside(me, a))
}

/// Whether nobody else works where this agent does. (Of one State does not know, it can't say so.)
pub fn is_alone(s: &State, agent: &str) -> bool {
    s.agents.get(agent).is_some_and(|me| others(s, me).next().is_none())
}

/// A session was just told whether it works alone: one that does is to hear when it no longer does.
/// (`met`: the agent, while an edge still waits for the cloud to know it.)
pub fn briefed(engine: &Engine, agent: &str, met: Option<&Agent>) {
    let alone = engine.read(|s| s.agents.get(agent).or(met).is_some_and(|me| others(s, me).next().is_none()));
    let mut live = engine.live.lock().unwrap();
    if alone { live.alone.insert(agent.to_string()) } else { live.alone.remove(agent) };
}

/// Those that work alone when the daemon starts: what they were told before is not kept.
pub fn alone_at_start(s: &State) -> HashSet<String> {
    s.active_agents().filter(|a| !a.is_subagent() && others(s, a).next().is_none()).map(|a| a.id.clone()).collect()
}

/// For an agent that was told it works alone, once: who works there too now, and what that asks of
/// it. A session that was only opened, with nothing asked of it yet, is not at work.
pub fn arrived(engine: &Engine, agent: &str) -> Option<String> {
    if !engine.live.lock().unwrap().alone.contains(agent) {
        return None;
    }
    let who = engine.read(|s| {
        let at_work = |a: &&Agent| !a.is_subagent() && (a.writes > 0 || a.intention.as_ref().is_some_and(|i| !i.text.is_empty()));
        let mut found: Vec<&Agent> = others(s, s.agents.get(agent)?).filter(at_work).collect();
        found.sort_by_key(|a| std::cmp::Reverse((a.last_seen, &a.id)));
        let first = found.first()?;
        let on = first.branch.as_ref().map(|b| format!(" on {}", name(b, 100))).unwrap_or_default();
        let what = first.intention.as_ref().filter(|i| !i.text.is_empty()).map(|i| format!(" ({})", quote_to(&i.text, 100))).unwrap_or_default();
        Some((format!("{}{on}{what}", s.agent_label(&first.id)), found.len() - 1))
    });
    let (first, more) = who?;
    // (of two steps at once, one says it)
    if !engine.live.lock().unwrap().alone.remove(agent) {
        return None;
    }
    let work = if more == 0 { format!("{first} works") } else { format!("{first} and {more} more work") };
    Some(format!("{work} here too now. From here on say what you are about to change → state_intend, and claim first what git cannot merge (a migration number, a lockfile, a generated file, a shared database) → state_claim."))
}
