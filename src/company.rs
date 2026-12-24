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

/// The agents of other parties whose sessions are not over, where `me` works. (For a session in the
/// folder above some repositories, those in them too. They do not count it: whether it has to do
/// with their repository is not known.)
pub fn others<'a>(s: &'a State, me: &'a Agent) -> impl Iterator<Item = &'a Agent> {
    let below = |a: &Agent| me.repo.is_none() && Path::new(&a.cwd).starts_with(&me.cwd);
    s.active_agents().filter(move |a| a.id != me.id && !s.same_party(&a.id, &me.id) && (beside(me, a) || below(a)))
}

/// Whether nobody else works where this agent does. Never of an agent State does not know, nor while
/// the team is out of reach.
pub fn alone(engine: &Engine, agent: &str) -> bool {
    engine.cut_off().is_none() && engine.read(|s| s.agents.get(agent).is_some_and(|me| others(s, me).next().is_none()))
}

/// The same for an answer that says so: from then on the agent is to hear when that is over.
pub fn says_alone(engine: &Engine, agent: &str) -> bool {
    let alone = alone(engine, agent);
    if alone {
        briefed(engine, agent, true);
    }
    alone
}

/// The agent was just told whether it works alone, or is gone. True: that is new.
pub fn briefed(engine: &Engine, agent: &str, alone: bool) -> bool {
    // (a session that was killed says no goodbye)
    let told: Vec<String> = if alone { engine.live.lock().unwrap().alone.iter().cloned().collect() } else { vec![] };
    let over = engine.read(|s| told.into_iter().filter(|a| s.session_over(a)).collect::<Vec<_>>());
    let mut live = engine.live.lock().unwrap();
    live.alone.retain(|a| !over.contains(a));
    let new = if alone { live.alone.insert(agent.to_string()) } else { live.alone.remove(agent) };
    if new && !engine.remote {
        crate::callers::keep(&engine.dir.join(TOLD), &live.alone);
    }
    new
}

const TOLD: &str = "alone.json";

/// Those who were told so before the daemon stopped and have not heard otherwise.
pub fn load(dir: &Path, s: &State) -> HashSet<String> {
    let told: HashSet<String> = crate::callers::kept(&dir.join(TOLD));
    told.into_iter().filter(|a| s.session_open(a)).collect()
}

/// For an agent that was told it works alone, once: who works there too now, and what that asks of
/// it. A session that was only opened, and has done nothing yet, is not at work.
pub fn arrived(engine: &Engine, agent: &str) -> Option<String> {
    if !engine.live.lock().unwrap().alone.contains(agent) {
        return None;
    }
    let (first, more, team) = engine.read(|s| {
        let goal = |a: &'_ Agent| a.intention.as_ref().map(|i| i.text.clone()).filter(|t| !t.is_empty());
        let busy = |a: &Agent| a.writes > 0 || goal(a).is_some() || a.status == "active" && a.last_seen > a.first_seen || s.claims.values().any(|c| c.agent == a.id);
        let me = s.agents.get(agent)?;
        // (the lead stands for its subagents, those that are done included; a subagent, which is soon
        // done itself, needs to know of those that are at work right now)
        let now = |a: &Agent| !me.is_subagent() || a.status == "active";
        // (in its own team each stands for itself, and that its lead is there is nothing new to a teammate)
        let at_work = |a: &&Agent| match s.apart(agent, &a.id) {
            true => a.teammate && now(a) && busy(a),
            false => !a.is_subagent() && now(a) && s.agents.values().any(|x| s.same_family(&x.id, &a.id) && busy(x)),
        };
        let mut found: Vec<&Agent> = others(s, me).filter(at_work).collect();
        found.sort_by_key(|a| std::cmp::Reverse((a.last_seen, &a.id)));
        let first = found.first()?;
        let on = first.branch.as_ref().map(|b| format!(" on {}", name(b, 100))).unwrap_or_default();
        let what = goal(first).map(|text| format!(" ({})", quote_to(&text, 100))).unwrap_or_default();
        let team = found.iter().all(|a| s.apart(agent, &a.id));
        Some((format!("{}{on}{what}", s.agent_label(&first.id)), found.len() - 1, team))
    })?;
    // (of two steps at once, one says it)
    if !briefed(engine, agent, false) {
        return None;
    }
    let work = if more == 0 { format!("{first} works") } else { format!("{first} and {more} more work") };
    if team {
        // (a team shares its locks: a claim keeps none of them out)
        return Some(format!("{work} here too now, in your team. From here on say what you are about to change → state_intend."));
    }
    Some(format!("{work} here too now. From here on say what you are about to change → state_intend, and claim first what git cannot merge (a migration number, a lockfile, a generated file, a shared database) → state_claim."))
}
