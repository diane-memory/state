//! What happened, told in sentences: an event as one line, the lines since a version, and the
//! activity list of the dashboard.

use crate::api_diff::summarize_diff;
use crate::callers::caller;
use crate::engine::{short, Engine};
use crate::model::*;
use crate::params::{about, ps, R};
use crate::reactor::{because, clip, is_operator};
use crate::replies::{gathered, rows, some};
use crate::rpc::{dashboard_url, one_agent};
use crate::words::{line, name, quote, quote_to};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

pub fn describe(s: &State, ev: &Event) -> String {
    let who = |a: &str| s.agent_label(a);
    let task = |id: &str| s.tasks.get(id).map(|t| quote(&t.title)).unwrap_or_else(|| id.to_string());
    let conflict = |id: &str| quote(s.conflicts.get(id).map(|c| c.title.as_str()).unwrap_or(id));
    let note = |id: &str| quote(s.memories.get(id).map(|m| m.title.as_str()).unwrap_or(id));
    match &ev.body {
        Body::AgentSeen { agent, branch, .. } => format!("{} started{}", who(agent), branch.as_ref().map(|b| format!(" on branch {}", name(b, 100))).unwrap_or_default()),
        Body::AgentState { agent, status } => match status.as_str() {
            "idle" => format!("{} went quiet", who(agent)),
            "ended" => format!("{}'s session ended", who(agent)),
            _ => format!("{} is back", who(agent)),
        },
        Body::Intention { agent, text, plan, .. } => {
            if text.is_empty() {
                let cur = plan.iter().find(|p| p.status == "in_progress").map(|p| p.text.clone()).unwrap_or_default();
                let done = plan.iter().filter(|p| p.status == "completed").count();
                format!("{} updated its plan ({done}/{} done){}", who(agent), plan.len(), if cur.is_empty() { String::new() } else { format!(", now: {}", quote_to(&cur, 80)) })
            } else {
                format!("{} is working on: {}", who(agent), quote_to(text, 140))
            }
        }
        Body::Touched { agent, resource, action, .. } => format!("{} {} {}", who(agent), match action.as_str() { "read" => "read", "delete" => "deleted", _ => "edited" }, short(resource)),
        Body::ContractChanged { agent, resource, removed, added, .. } => format!("{} changed the public API of {}: {}", agent.as_deref().map(who).unwrap_or("someone".into()), short(resource), summarize_diff(removed, added)),
        Body::ClaimAcquired { claim } => format!("{} {} {}{}", who(&claim.agent), if locks(claim) { "locked" } else { "works on" }, short(&claim.resource), because(&claim.reason)),
        Body::ClaimRenewed { agent, .. } => format!("{} is still working: it keeps what it holds", who(agent)),
        Body::ClaimBlocked { agent, resource, .. } => format!("{} waits for {}", who(agent), short(resource)),
        Body::ClaimReleased { by, reason, resource, .. } => format!("{} {} {}{}", if by == "system" { "Timer".to_string() } else { who(by) }, if resource.is_empty() || by == "system" || serial(resource) || is_operator(by) { "unlocked" } else { "is done with" }, if resource.is_empty() { "a file".to_string() } else { short(resource) }, because(reason)),
        Body::TaskCreated { task: t } => format!("{} added task {}{}", who(&t.created_by), quote(&t.title), t.assignee.as_ref().map(|a| format!(" for {}", who(a))).unwrap_or_default()),
        Body::TaskChanged { id, status, assignee, by, .. } => match status.as_deref() {
            Some("claimed") => format!("{} took task {}", who(assignee.as_deref().unwrap_or(by)), task(id)),
            Some("done") => format!("{} finished task {}", who(by), task(id)),
            Some("cancelled") => format!("{} cancelled task {}", who(by), task(id)),
            Some("open") => format!("Task {} is open again", task(id)),
            Some(st) => format!("Task {} is {st}", task(id)),
            None => format!("{} updated task {}", who(by), task(id)),
        },
        Body::DecisionRecorded { decision } => format!("{} decided: {}", who(&decision.by), quote(&decision.title)),
        Body::DecisionStatus { id, status, by: Some(by) } if status == "active" && !is_operator(by) => format!("{} confirmed the decision {}", who(by), quote(s.decisions.get(id).map(|d| d.title.as_str()).unwrap_or(id))),
        Body::DecisionStatus { id, status, by } => format!("Decision {} was {status}{}", quote(s.decisions.get(id).map(|d| d.title.as_str()).unwrap_or(id)), by.as_ref().map(|b| format!(" by {}", who(b))).unwrap_or_default()),
        Body::MemoryStored { memory } => format!("{} noted: {}", memory.provenance.first().map(|a| who(a)).unwrap_or_default(), quote(&memory.title)),
        Body::MemoryConfirmed { id, agent, .. } => format!("{} confirmed the note {}", who(agent), note(id)),
        Body::MemoryStatus { id, status, reason, .. } => {
            let (t, reason) = (note(id), line(reason, crate::words::SHORT));
            match status.as_str() {
                "stale" => format!("Note {t} may be outdated: {reason}"),
                "invalid" => format!("Note {t} is no longer true: {reason}"),
                _ => format!("Note {t} was confirmed"),
            }
        }
        Body::EdgeSet { edge, removed } => format!("{} {} {}{}", short(&edge.from), if *removed { "no longer depends on" } else { "depends on" }, short(&edge.to), if edge.by.is_empty() { String::new() } else { format!(" (said {})", who(&edge.by)) }),
        Body::WorktreeState { wt } => format!("{} ({}): {} uncommitted file(s)", name(&wt.name, 100), name(&wt.branch, 100), wt.dirty.len() + wt.more as usize),
        Body::Commit { commit } => format!("{} committed on {}: {}", commit.agent.as_deref().map(who).unwrap_or_else(|| name(&commit.author, 100)), name(&commit.branch, 100), quote(&commit.subject)),
        Body::ConflictOpened { conflict } => format!("Problem: {}", line(&conflict.title, crate::words::SHORT)),
        Body::ConflictJoined { id, agent } => format!("{} joined the problem {}", who(agent), conflict(id)),
        Body::AgentOwner { agent, owner_name, .. } => format!("{} runs on {owner_name}'s machine", who(agent)),
        Body::ConflictChecked { id, agent, verdict, evidence } => format!("{} checked {}: {}", who(agent), conflict(id), match verdict.as_str() { "ok" => format!("matches ({})", line(evidence, crate::words::SHORT)), "missing" => format!("not yet ({})", line(evidence, crate::words::SHORT)), _ => "needs a manual check".into() }),
        Body::ConflictResolved { id, by, note } => format!("{} closed {}{}", who(by), conflict(id), if note.is_empty() { String::new() } else { format!(": {}", quote_to(note, 100)) }),
        Body::Recalled { recall: r } => format!("{} recalled {} in {}: {}", who(&r.by), name(&r.name, 100), short(&r.resource), quote(&r.why)),
        Body::RecallClosed { id, by, note } => format!("{} closed the recall {}{}", who(by), s.recalls.get(id).map(|r| format!("of {}", name(&r.name, 100))).unwrap_or_else(|| id.clone()), if note.is_empty() { String::new() } else { format!(": {}", quote_to(note, 100)) }),
        Body::Notified { n } => format!("Told {}: {}", who(&n.agent), line(&n.text, 2 * crate::words::MESSAGE)),
        Body::Acked { agent, ids } => format!("{} received {} message(s)", who(agent), ids.len()),
        Body::Note { from, to, text, .. } => format!("{} → {}: {}", line(from, 120), to.as_deref().map(who).unwrap_or("everyone".into()), quote_to(text, crate::words::MESSAGE)),
        Body::AgentControl { agent, paused, by, reason } => format!("{} {} {}{}", who(by), if *paused { "paused" } else { "resumed" }, who(agent), because(reason)),
        Body::WakeRequested(r) => format!("{} asked {}'s machine to wake it: {}", who(r.by.as_str()), who(&r.agent), quote_to(&r.text, 100)),
        Body::Wake { agent, by, text, phase, detail } => match phase.as_str() {
            "started" => format!("{} woke {}: {}", who(by), who(agent), quote_to(text, 100)),
            "requested" => format!("{} asked {}'s machine to wake it: {}", who(by), who(agent), quote_to(text, 100)),
            "finished" => format!("{} reported after waking up ({}): {}", who(agent), line(detail, crate::words::SHORT), quote(text)),
            _ => {
                let why = crate::wake::why(detail, text);
                format!("Waking {} failed{}", who(agent), if why.is_empty() { why } else { format!(" ({why})") })
            }
        },
        Body::Asked { agent, text } => format!("{} was asked: {}", who(agent), quote_to(text, 140)),
        Body::Forgotten { .. } => "What sessions left behind that ended long ago left the working state (the log keeps it)".into(),
        Body::Snoozed { id, until, by } => format!("{} put off \"{}\" until {}", who(by), id, until),
    }
}

pub fn event_agent(e: &Event) -> Option<String> {
    match &e.body {
        Body::AgentSeen { agent, .. } | Body::AgentState { agent, .. } | Body::Intention { agent, .. } | Body::Touched { agent, .. } | Body::MemoryConfirmed { agent, .. } => Some(agent.clone()),
        Body::ContractChanged { agent, .. } => agent.clone(),
        Body::ClaimAcquired { claim } => Some(claim.agent.clone()),
        Body::TaskCreated { task } => Some(task.created_by.clone()),
        Body::TaskChanged { by, .. } => Some(by.clone()),
        Body::DecisionRecorded { decision } => Some(decision.by.clone()),
        Body::MemoryStored { memory } => memory.provenance.first().cloned(),
        Body::Notified { n } => Some(n.agent.clone()),
        Body::Commit { commit } => commit.agent.clone(),
        Body::AgentControl { agent, .. } | Body::ConflictJoined { agent, .. } | Body::Wake { agent, .. } => Some(agent.clone()),
        Body::WakeRequested(r) => Some(r.agent.clone()),
        Body::ClaimReleased { by, .. } if by != "system" => Some(by.clone()),
        Body::ConflictResolved { by, .. } | Body::RecallClosed { by, .. } => Some(by.clone()),
        Body::Recalled { recall } => Some(recall.by.clone()),
        Body::ConflictChecked { agent, .. } => Some(agent.clone()),
        Body::AgentOwner { agent, .. } => Some(agent.clone()),
        _ => None,
    }
}

/// The repository an event is about, from the first file it names ("file:<repo>/<path>") or its
/// own "repo" field (commits).
fn event_repo(e: &Event) -> Option<String> {
    fn find(v: &Value) -> Option<String> {
        match v {
            Value::String(t) => t.strip_prefix("file:").and_then(|x| x.split_once('/')).map(|(r, _)| r.to_string()),
            Value::Array(l) => l.iter().find_map(find),
            Value::Object(m) => m.get("repo").and_then(|r| r.as_str()).filter(|r| !r.is_empty()).map(str::to_string).or_else(|| m.values().find_map(find)),
            _ => None,
        }
    }
    find(&serde_json::to_value(&e.body).ok()?)
}

/// Is this event relevant to `agent`? Significant kinds only; raw traces never appear here.
fn relevant(s: &State, ev: &Event, agent: &str) -> bool {
    let r = match &ev.body {
        Body::Notified { n } => n.agent == agent,
        // (that a neighbour is gone tells whoever read or changed the same files whom not to wait for)
        Body::AgentState { agent: a, status } => a != agent && status == "ended" && s.touches.values().any(|by| by.contains_key(agent) && by.get(a).is_some_and(|t| t.writes > 0)),
        Body::Acked { .. } | Body::Asked { .. } | Body::WorktreeState { .. } | Body::MemoryConfirmed { .. } | Body::Forgotten { .. } => false,
        Body::Touched { agent: a, action, .. } => a != agent && action != "read",
        Body::AgentSeen { agent: a, .. } | Body::Intention { agent: a, .. } => a != agent,
        Body::ClaimAcquired { claim } => claim.agent != agent,
        Body::Note { to, .. } => to.as_deref().is_none_or(|t| t == agent),
        Body::ConflictOpened { conflict } => conflict.agents.iter().any(|a| a == agent),
        _ => ev.actor != agent || matches!(ev.body, Body::ContractChanged { .. }),
    };
    r && !s.agents.is_empty()
}

pub fn changes(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p).unwrap_or_default();
    // operators see everything significant, not one agent's slice
    let agent = if is_operator(&agent) { String::new() } else { agent };
    let since = p["since"].as_u64().unwrap_or(0);
    let evs = engine.history_after(since, 2000);
    Ok(engine.read(|s| {
        let mut told = BTreeSet::new();
        let lines: Vec<String> = evs
            .iter()
            // a claim taken again is given back first, on paper
            .filter(|e| !matches!(&e.body, Body::ClaimReleased { reason, .. } if reason == "renewed"))
            .filter(|e| if agent.is_empty() { !matches!(&e.body, Body::Acked { .. } | Body::Asked { .. } | Body::WorktreeState { .. } | Body::MemoryConfirmed { .. } | Body::Forgotten { .. }) && !matches!(&e.body, Body::Touched { action, .. } if action == "read") } else { relevant(s, e, &agent) })
            // news of an event that is in this list itself would say it a second time
            .filter(|e| told.insert(e.seq) && !(matches!(&e.body, Body::Notified { .. }) && e.cause.is_some_and(|c| told.contains(&c))))
            .map(|e| format!("v{} {}", e.seq, describe(s, e)))
            .collect();
        let n = lines.len();
        let lines: Vec<String> = lines.into_iter().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect();
        json!({"version": s.version, "since": since, "changes": lines, "total": n})
    }))
}

pub fn events(engine: &Arc<Engine>, p: &Value) -> R {
    let before = p["before"].as_u64().unwrap_or(u64::MAX / 2);
    let limit = p["limit"].as_u64().unwrap_or(100).min(5000) as usize;
    let since = p["since_ms"].as_i64().unwrap_or(0);
    let hide: Vec<&str> = vec!["acked", "asked", "snoozed", "claim_renewed", "forgotten"];
    let evs = engine.history_before(before, limit * 2);
    Ok(engine.read(|s| {
        json!(evs
            .iter()
            .filter(|e| !hide.contains(&e.body.kind()) && e.ts >= since)
            .take(limit)
            .map(|e| {
                let agent = event_agent(e);
                let repo = agent.as_ref().and_then(|a| s.agents.get(a)).and_then(|a| a.repo.clone()).or_else(|| event_repo(e).map(|r| s.renamed.get(&r).cloned().unwrap_or(r)));
                json!({"seq": e.seq, "ts": e.ts, "actor": e.actor, "kind": e.body.kind(), "text": describe(s, e), "agent": agent, "repo": repo, "cause": e.cause})
            })
            .collect::<Vec<_>>())
    }))
}

/// An event and everything that followed from it.
struct Story {
    ts: Ms,
    head: String,
    then: Vec<String>,
    /// it, or something in it, is what was looked for
    hit: bool,
}

impl Story {
    fn text(&self) -> String {
        let secs = self.ts / 1000;
        let head = format!("- {:02}:{:02} UTC {}", (secs / 3600) % 24, (secs / 60) % 60, self.head);
        if self.then.is_empty() {
            return head;
        }
        let then = told_once(&self.then).iter().map(|l| clip(l, 200)).collect();
        format!("{head}\n    → {}", rows(then, 3).join("\n    → "))
    }
}

/// The Activity page as text: the stories that match a query, a type, an agent and a period, the
/// newest first.
pub fn search(engine: &Engine, p: &Value) -> R {
    let since = now_ms() - match ps(p, "period").unwrap_or("today") { "hour" => 3600_000, "week" => 7 * 86_400_000, _ => 86_400_000 };
    let kinds: Option<&[&str]> = match ps(p, "type").unwrap_or("all") {
        "problems" => Some(&["conflict_opened", "conflict_resolved", "conflict_joined"]),
        "api" => Some(&["contract_changed"]),
        "decisions" | "knowledge" => Some(&["decision_recorded", "decision_status", "memory_stored", "memory_status"]),
        "commits" => Some(&["commit"]),
        "messages" => Some(&["note", "notified", "wake", "agent_control", "recalled", "recall_closed"]),
        "tasks" | "work" => Some(&["task_created", "task_changed", "claim_acquired", "claim_released"]),
        "files" => Some(&["touched"]),
        _ => None,
    };
    let agent = about(p).map(|a| one_agent(engine, a)).transpose()?;
    let query = ps(p, "query").unwrap_or("").to_lowercase();
    let events = engine.history_before(u64::MAX / 2, 20_000);
    let shown = |e: &Event| e.ts >= since && !matches!(e.body, Body::Acked { .. } | Body::Asked { .. } | Body::Snoozed { .. } | Body::Forgotten { .. } | Body::WorktreeState { .. });
    let lines: Vec<String> = engine.survey(|s| {
        let mut stories: Vec<Story> = Vec::new();
        // the story of each event that began one
        let mut of: HashMap<Seq, usize> = HashMap::new();
        for e in events.iter().rev().filter(|e| shown(e)) {
            let text = describe(s, e);
            let hit = kinds.is_none_or(|k| k.contains(&e.body.kind())) && (agent.is_none() || event_agent(e) == agent) && (query.is_empty() || text.to_lowercase().contains(&query));
            match of.get(&e.cause.unwrap_or(e.seq)) {
                Some(&i) => {
                    stories[i].then.push(text);
                    stories[i].hit |= hit;
                }
                None => {
                    of.insert(e.cause.unwrap_or(e.seq), stories.len());
                    stories.push(Story { ts: e.ts, head: text, then: vec![], hit });
                }
            }
        }
        stories.iter().rev().filter(|x| x.hit).map(Story::text).collect()
    });
    if lines.is_empty() {
        return Ok(json!({"text": "Nothing matches."}));
    }
    let found = format!("{} matching stor{} (newest first):", lines.len(), if lines.len() == 1 { "y" } else { "ies" });
    Ok(json!({"text": format!("{found}\n{}\nOpen in the dashboard: {}/#activity", rows(lines, 20).join("\n"), dashboard_url(engine, p))}))
}

/// Lines of what happened, with the same news to several agents told once: "Told a, b and 27 more: …".
fn told_once(lines: &[String]) -> Vec<String> {
    let parts = lines.iter().enumerate().map(|(i, l)| match l.strip_prefix("Told ").and_then(|t| t.split_once(": ")) {
        Some((who, text)) => ((text, None), who.to_string()),
        // (its place in the key keeps it apart from all others)
        None => ((l.as_str(), Some(i)), String::new()),
    });
    gathered(parts).into_iter().map(|((text, line), who)| if line.is_some() { text.to_string() } else { format!("Told {}: {text}", some(&who, 3)) }).collect()
}
