//! What time alone brings about: leases that ran out, tasks whose agent went silent, sessions that
//! went quiet, notes nobody stands behind, problems that no longer hold. Each rule reads the state
//! and says what to append; `Engine::tick` records it.

use crate::engine::lease_ms;
use crate::model::*;
use crate::overlap::{folder_gone, overlap_stands};
use crate::reactor::{given_back, is_operator, notify};
use crate::settings::number;
use crate::words::quote;
use std::collections::HashMap;

/// A session is idle after this long without a step, and over after that long.
pub const IDLE_AFTER: Ms = 15 * 60 * 1000;
const ENDED_AFTER: Ms = 3 * 3600 * 1000;

pub const DAY: Ms = 86_400_000;

/// How long an agent holds a task before it is asked whether to split it (`STATE_TASK_NUDGE_MIN`,
/// default 10).
fn task_nudge_ms() -> Ms {
    ((number("STATE_TASK_NUDGE_MIN", 10.0) * 60_000.0) as Ms).max(60_000)
}

/// How long the state keeps what sessions that ended left behind: unread messages, the files they
/// read and changed, problems among them (`STATE_KEEP_DAYS`, default 7; 0 keeps all of it). The
/// log always has everything.
fn keep_ms() -> Ms {
    (number("STATE_KEEP_DAYS", 7.0) * DAY as f64) as Ms
}

/// A lease's length in words.
fn span(ms: Ms) -> String {
    if ms < 120_000 { format!("{} s", ms / 1000) } else { format!("{} min", ms / 60_000) }
}

/// Everything that is due at `now`.
pub fn due(s: &State, now: Ms) -> Vec<Body> {
    let mut out = Vec::new();
    expired_claims(s, now, &mut out);
    abandoned_notes(s, now, &mut out);
    settled_problems(s, now, &mut out);
    held_tasks(s, now, &mut out);
    quiet_sessions(s, now, &mut out);
    out
}

/// What ended sessions left behind long ago, if there is any.
pub fn left_behind(s: &State, now: Ms) -> Option<Body> {
    let keep = keep_ms();
    (keep > 0 && s.has_past(now - keep)).then(|| Body::Forgotten { before: now - keep })
}

fn expired_claims(s: &State, now: Ms, out: &mut Vec<Body>) {
    for c in s.claims.values().filter(|c| c.expires > 0 && c.expires < now) {
        let reason = if c.lease_ms > 0 { format!("expired: no sign of life from its owner for {}", span(c.lease_ms)) } else { "expired".into() };
        out.push(Body::ClaimReleased { id: c.id.clone(), by: "system".into(), reason, resource: c.resource.clone() });
    }
}

/// Notes nobody stands behind any more leave the working set (they stay in the log and can be
/// restored): wrong ones after 14 days, outdated ones nobody re-confirmed after 30.
fn abandoned_notes(s: &State, now: Ms, out: &mut Vec<Body>) {
    let invalid_after = number("STATE_ARCHIVE_INVALID_DAYS", 14) * DAY;
    let stale_after = number("STATE_ARCHIVE_STALE_DAYS", 30) * DAY;
    for m in s.memories.values() {
        let reason = match m.status.as_str() {
            "invalid" if m.updated < now - invalid_after => "marked wrong or replaced, and nobody restored it",
            "stale" if m.updated < now - stale_after => "outdated, and nobody confirmed it was still true",
            _ => continue,
        };
        out.push(Body::MemoryStatus { id: m.id.clone(), status: "archived".into(), reason: reason.into(), anchors: None });
    }
}

/// Problems that cleared by themselves.
fn settled_problems(s: &State, now: Ms, out: &mut Vec<Body>) {
    let open = |kind: &'static str| s.conflicts.values().filter(move |c| c.status == "open" && c.kind == kind);
    let mut settle = |c: &Conflict, note: &str| out.push(Body::ConflictResolved { id: c.id.clone(), by: "system".into(), note: note.into() });
    let in_a_worktree = |a: &String| s.agents.get(a).is_some_and(|a| a.worktree.is_some());
    for c in open("overlap").filter(|c| c.agents.iter().any(in_a_worktree)) {
        if !overlap_stands(s, c, now) {
            settle(c, "At most one copy of this file, and one session in it, still has a change.");
        }
    }
    // a dependency on a changed API whose own copy was removed: nothing is left to adapt
    for c in open("dependency") {
        let (Some(user), Some(file)) = (c.agents.get(1), c.resources.get(1)) else { continue };
        if folder_gone(s, user, file, now) {
            settle(c, "The worktree with the code that depended on it was removed.");
        }
    }
    // (a claim made again is another one, and opens its own)
    for c in open("claim_overlap").filter(|c| c.refs.iter().any(|id| !s.claims.contains_key(id))) {
        settle(c, "One of the two locks is gone.");
    }
    // a task that waited for a cancelled one waits for it no longer, or is over itself
    for c in open("broken_dependency") {
        let [task, gone] = &c.refs[..] else { continue };
        // (or the cancelled one was put back)
        let off = s.tasks.get(gone).is_none_or(|g| g.status == "cancelled");
        let waits = |t: &Task| off && t.status != "done" && t.status != "cancelled" && t.deps.contains(gone);
        if !s.tasks.get(task).is_some_and(waits) {
            settle(c, "The task does not wait for it any more.");
        }
    }
}

/// A task is a lease too: its agent (or its subagents) must keep working on it. One that waits for
/// other tasks may wait; one its agent marked blocked may not wait for an agent that is gone.
fn held_tasks(s: &State, now: Ms, out: &mut Vec<Body>) {
    let held: Vec<(&Task, &str)> = s
        .tasks
        .values()
        .filter(|t| t.status == "claimed" || t.status == "blocked")
        .filter_map(|t| Some((t, t.holder()?)))
        .filter(|(t, _)| t.status == "claimed" || crate::backlog::undone(s, &t.deps).is_empty())
        .filter(|(_, a)| !is_operator(a) && s.agents.contains_key(*a))
        .collect();
    if held.is_empty() {
        return;
    }
    // when each session family was last heard of
    let mut last_seen: HashMap<String, Ms> = HashMap::new();
    for a in s.agents.values() {
        let seen = last_seen.entry(s.family_key(&a.id)).or_default();
        *seen = (*seen).max(a.last_seen);
    }
    let lease = lease_ms();
    for (t, a) in held {
        let seen = last_seen.get(&s.family_key(a)).copied().unwrap_or(0);
        let taken = t.taken.unwrap_or(t.updated);
        if t.status == "claimed" && seen >= now - lease {
            out.extend(held_long(s, t, a, taken, now));
        }
        if seen < now - lease && taken < now - lease {
            out.push(given_back(t, format!("{} did nothing for {}", s.agent_label(a), span(lease))));
            let text = format!("Your task {} ({}) is free for others to take, after {} without activity. If you are still on it, claim it again (state_task action=claim) before going on.", t.id, quote(&t.title), span(lease));
            out.push(notify(a, "task_lost", "high", text, vec![], format!("task-lost:{}", t.id)));
        }
    }
}

/// Its agent is alive but on it for long, and others wait: a task bigger than it looked holds them
/// up. Asked in the two minutes after `task_nudge_ms`, once.
fn held_long(s: &State, t: &Task, agent: &str, taken: Ms, now: Ms) -> Option<Body> {
    let long = task_nudge_ms();
    if !(now - long - 120_000..now - long).contains(&taken) {
        return None;
    }
    let waiting = s.tasks.values().filter(|x| x.deps.contains(&t.id) && x.status != "done" && x.status != "cancelled").count();
    let key = format!("task-long:{}:{agent}", t.id);
    if waiting == 0 || s.notifications.values().any(|n| n.key == key && n.agent == agent) {
        return None;
    }
    let wait = if waiting == 1 { "another task waits".into() } else { format!("{waiting} other tasks wait") };
    let text = format!("You have held task {} ({}) for over {} min, and {wait} for it. If it is bigger than it looked, push what is done, mark the task done with a note saying what is left, and create a task for the rest (state_task action=create) so another agent can take it.", t.id, quote(&t.title), long / 60_000);
    Some(notify(agent, "task_long", "high", text, vec![], key))
}

/// Sessions killed without SessionEnd must not hold claims or receive notifications forever.
fn quiet_sessions(s: &State, now: Ms, out: &mut Vec<Body>) {
    let mut turn = |a: &Agent, status: &str| out.push(Body::AgentState { agent: a.id.clone(), status: status.into() });
    for a in s.agents.values() {
        if a.status == "active" && a.last_seen < now - IDLE_AFTER {
            turn(a, "idle");
        } else if a.status == "idle" && a.last_seen < now - ENDED_AFTER {
            // a session whose subagents still work has not ended: it waits for them
            let works = |x: &Agent| x.is_subagent() && x.last_seen >= now - ENDED_AFTER && x.status != "ended" && s.same_family(&x.id, &a.id);
            if a.is_subagent() || !s.agents.values().any(works) {
                turn(a, "ended");
            }
        }
    }
}
