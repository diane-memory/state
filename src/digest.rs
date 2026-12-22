//! What was done in a period, counted from the log: per agent (`digest`), and by State for the team
//! (`value`).

use crate::engine::{short, Engine};
use crate::model::*;
use crate::replies::plural;
use crate::view::display_labels;
use crate::words::quote;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering::Relaxed;

/// The activity of an agent over the period is drawn as this many bars.
const BUCKETS: usize = 24;

/// What one agent did.
#[derive(Default)]
struct Work {
    files: BTreeSet<String>,
    api: Vec<String>,
    decisions: Vec<String>,
    notes: Vec<String>,
    commits: Vec<String>,
    tasks_done: Vec<String>,
    tasks_taken: Vec<String>,
    problems_caused: usize,
    problems_got: usize,
    closed: usize,
    told: usize,
    first: Ms,
    last: Ms,
    buckets: Vec<u32>,
}

impl Work {
    fn add(&mut self, s: &State, who: &str, e: &Event) {
        match &e.body {
            Body::Touched { resource, action, via, .. } if action != "read" && via != "sync" => {
                self.files.insert(short(resource));
            }
            Body::ContractChanged { resource, removed, added, .. } => self.api.push(format!("{}: {}", short(resource), crate::reactor::summarize_diff(removed, added))),
            Body::DecisionRecorded { decision } => self.decisions.push(decision.title.clone()),
            Body::MemoryStored { memory } => self.notes.push(memory.title.clone()),
            Body::Commit { commit } => self.commits.push(commit.subject.clone()),
            Body::TaskChanged { id, status: Some(status), .. } => {
                let title = s.tasks.get(id).map(|t| t.title.clone()).unwrap_or(id.clone());
                match status.as_str() {
                    "done" => self.tasks_done.push(title),
                    "claimed" => self.tasks_taken.push(title),
                    _ => {}
                }
            }
            Body::ConflictResolved { by, .. } if by == who => self.closed += 1,
            Body::Notified { .. } => self.told += 1,
            _ => {}
        }
    }

    /// What it finished, in a few words each.
    fn results(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.files.is_empty() {
            let some: Vec<&str> = self.files.iter().take(3).map(String::as_str).collect();
            out.push(format!("changed {} ({})", plural(self.files.len(), "file"), some.join(", ")));
        }
        out.extend(self.api.iter().take(2).map(|x| format!("changed the public API of {}", crate::reactor::clip(x, 140))));
        for (did, what, max) in [("decided", &self.decisions, 2), ("noted", &self.notes, 2), ("committed", &self.commits, 3), ("finished", &self.tasks_done, 3)] {
            out.extend(what.iter().take(max).map(|x| format!("{did} {}", quote(x))));
        }
        out
    }

    fn problems(&self) -> Option<String> {
        let closed = if self.closed > 0 { format!(" (closed {} itself)", self.closed) } else { String::new() };
        (self.problems_got > 0).then(|| format!("ran into {}{closed}", plural(self.problems_got, "problem")))
    }
}

/// What happened in a period, per agent, in a form a person (or an agent asked "what was done
/// today?") can read in ten seconds. Deterministic: counted from the log, no model involved.
pub fn digest(engine: &Engine, p: &Value) -> Value {
    let now = now_ms();
    let period = p["period"].as_str().unwrap_or("today");
    // ("today" is the last 24 hours: local midnight is the client's business)
    let (length, what) = match period {
        "hour" => (3600_000, "In the last hour"),
        "week" => (7 * 86_400_000, "In the last 7 days"),
        _ => (86_400_000, "In the last 24 hours"),
    };
    let since = p["since_ms"].as_i64().unwrap_or(now - length);
    let (only, repo) = (p["agent"].as_str(), p["repo"].as_str());
    let events = engine.history_before(u64::MAX / 2, 50_000);
    engine.survey(|s| {
        let mut per: BTreeMap<String, Work> = BTreeMap::new();
        let mut elsewhere = BTreeSet::new();
        for e in events.iter().take_while(|e| e.ts >= since) {
            let Some(who) = crate::history::event_agent(e) else { continue };
            let Some(agent) = s.agents.get(&who).filter(|_| only.is_none_or(|o| o == who)) else { continue };
            if repo.is_some() && agent.repo.is_some() && agent.repo.as_deref() != repo {
                elsewhere.insert(who);
                continue;
            }
            let w = per.entry(who.clone()).or_insert_with(|| Work { buckets: vec![0; BUCKETS], first: e.ts, ..Default::default() });
            w.first = w.first.min(e.ts);
            w.last = w.last.max(e.ts);
            if !matches!(e.body, Body::Notified { .. }) {
                w.buckets[bucket(e.ts, since, now)] += 1;
            }
            w.add(s, &who, e);
        }
        let problems: Vec<&Conflict> = s.conflicts.values().filter(|c| c.created >= since && repo.is_none_or(|r| s.concerns(r, &c.resources, &c.agents))).collect();
        for c in &problems {
            for (i, x) in c.agents.iter().enumerate() {
                if let Some(w) = per.get_mut(x) {
                    if i == 0 { w.problems_caused += 1 } else { w.problems_got += 1 }
                }
            }
        }

        let sum = |n: fn(&Work) -> usize| per.values().map(n).sum::<usize>();
        let mut head = vec![format!("{} active", plural(per.len(), "agent"))];
        for (n, w) in [(sum(|w| w.commits.len()), "commit"), (sum(|w| w.api.len()), "API change"), (sum(|w| w.decisions.len()), "decision"), (sum(|w| w.tasks_done.len()), "finished task")] {
            if n > 0 {
                head.push(plural(n, w));
            }
        }
        if !problems.is_empty() {
            head.push(format!("{} ({} handled)", plural(problems.len(), "problem"), problems.iter().filter(|c| c.status != "open").count()));
        }

        // the text has a line for each agent that did something of its own; the rest is counted
        let labels = display_labels(s);
        let mut works: Vec<(String, Work)> = per.into_iter().collect();
        works.sort_by_key(|(_, w)| std::cmp::Reverse(w.last));
        let (mut agents, mut lines, mut idle) = (Vec::new(), Vec::new(), 0);
        for (id, w) in works {
            let label = labels.get(&id).cloned().unwrap_or(id.clone());
            let mut parts = w.results();
            let own = !parts.is_empty() || only.is_some();
            parts.extend(w.problems());
            let summary = if parts.is_empty() { "no significant changes".to_string() } else { parts.join("; ") };
            if own {
                lines.push(format!("- {label}: {summary}"));
            } else {
                idle += 1;
            }
            let status = s.agents.get(&id).map(|a| if a.paused.is_some() { "paused" } else { a.status.as_str() }).unwrap_or("");
            agents.push(json!({
                "agent": id, "label": label, "status": status, "summary": summary,
                "files": w.files.len(), "api": w.api, "decisions": w.decisions, "notes": w.notes, "commits": w.commits,
                "tasks_done": w.tasks_done, "tasks_taken": w.tasks_taken, "problems_caused": w.problems_caused, "problems_got": w.problems_got,
                "closed": w.closed, "told": w.told, "first": w.first, "last": w.last, "buckets": w.buckets,
            }));
        }
        let mut lines = crate::replies::rows(lines, 15);
        if idle > 0 {
            lines.push(format!("- {idle} more changed, decided and finished nothing in this time"));
        }
        if !elsewhere.is_empty() {
            lines.push(format!("- {} more in other repositories of this workspace", elsewhere.len()));
        }
        let text = format!("{what}: {}.\n{}", head.join(", "), lines.join("\n"));
        json!({"since": since, "now": now, "period": period, "headline": head.join(" · "), "agents": agents, "text": text, "buckets": BUCKETS})
    })
}

/// Which bar of the period a time falls into.
fn bucket(ts: Ms, since: Ms, now: Ms) -> usize {
    let span = (now - since).max(60_000) as f64;
    (((ts - since) as f64 / span) * BUCKETS as f64).floor().clamp(0.0, (BUCKETS - 1) as f64) as usize
}

/// What State did for the team over the last `days`, and what it cost them in attention: the
/// numbers a team needs to decide whether it pays. Counted from the log, so they survive a
/// restart; the refusals the log does not keep (a task already taken, a second "done") count
/// since the daemon started.
pub fn value(engine: &Engine, days: f64) -> Value {
    use std::collections::HashMap as Map;
    let since = now_ms() - (days.max(0.01) * 86_400_000.0) as Ms;
    let mut seq = engine.seq_before(since);
    // working time: from one step of an agent to its next, where that is no longer than a break
    let (mut worked, mut last_step): (Ms, Map<String, Ms>) = (0, Map::new());
    let mut c: Map<&'static str, u64> = Map::new();
    let mut bump = |k: &'static str| *c.entry(k).or_default() += 1;
    let mut warned: Vec<(String, Ms, Vec<String>)> = vec![];
    let mut writes: Map<String, Vec<(Ms, String)>> = Map::new();
    let (mut notes, mut urgent) = (0u64, 0u64);
    loop {
        let page = engine.history_after(seq, 5000);
        let Some(last) = page.last() else { break };
        seq = last.seq;
        for e in page.iter().filter(|e| e.ts >= since) {
            match &e.body {
                Body::Touched { agent, resource, action, via, .. } => {
                    let gap = e.ts - last_step.insert(agent.clone(), e.ts).unwrap_or(e.ts);
                    worked += if gap < 20 * 60_000 { gap.max(0) } else { 0 };
                    if action != "read" && via != "sync" {
                        writes.entry(agent.clone()).or_default().push((e.ts, resource.clone()));
                    }
                }
                Body::Notified { n } => {
                    notes += 1;
                    if n.severity == "high" {
                        urgent += 1;
                    }
                    match n.kind.as_str() {
                        "contract_changed" | "impact" => {
                            bump("api_changes_delivered");
                            warned.push((n.agent.clone(), e.ts, n.refs.clone()));
                        }
                        "decision" => bump("decisions_delivered"),
                        "migration_number" if n.severity == "high" => bump("migration_collisions"),
                        "diverged" => bump("branches_diverged"),
                        "lock_wanted" => bump("lock_holders_asked"),
                        "task_long" => bump("long_tasks_flagged"),
                        _ => {}
                    }
                }
                Body::ConflictOpened { conflict } => match (conflict.kind.as_str(), conflict.severity.as_str()) {
                    ("overlap", "info") => bump("same_file_same_branch"),
                    ("overlap", _) => bump("merge_conflicts_foreseen"),
                    ("deadlock", _) => bump("deadlocks"),
                    ("claim_violation", _) => bump("lock_violations"),
                    ("broken_dependency", _) => bump("broken_dependencies"),
                    _ => bump("other_problems"),
                },
                Body::ConflictResolved { .. } => bump("problems_resolved"),
                Body::ClaimBlocked { .. } => bump("lock_waits"),
                Body::TaskChanged { status: Some(st), by, .. } if st == "open" && by == "system" => bump("tasks_recovered"),
                Body::TaskChanged { status: Some(st), .. } if st == "done" => bump("tasks_done"),
                _ => {}
            }
        }
        if page.len() < 5000 {
            break;
        }
    }
    // news about a changed API counts as acted on when its reader then changed one of the files
    // it named within half an hour
    let acted = warned
        .iter()
        .filter(|(a, t, refs)| writes.get(a).map(|w| w.iter().any(|(wt, r)| wt > t && *wt < t + 30 * 60_000 && refs.iter().any(|x| x == r))).unwrap_or(false))
        .count() as u64;
    let agent_hours = worked as f64 / 3_600_000.0;
    // a rate from the first minutes says nothing: up to an hour of work it is the plain count
    let per_hour = |n: u64| (n as f64 / agent_hours.max(1.0) * 10.0).round() / 10.0;
    let m = &engine.metrics;
    let g = |a: &std::sync::atomic::AtomicU64| a.load(Relaxed);
    let raw = g(&m.raw_bytes).max(1) as f64;
    let n = |k: &str| c.get(k).copied().unwrap_or(0);
    json!({
        "days": days,
        "agent_hours": (agent_hours * 10.0).round() / 10.0,
        "agents": last_step.len(),
        "caught": {
            "api_changes_delivered": n("api_changes_delivered"),
            "api_changes_acted_on": acted,
            "merge_conflicts_foreseen": n("merge_conflicts_foreseen"),
            "same_file_same_branch": n("same_file_same_branch"),
            "branches_diverged": n("branches_diverged"),
            "migration_collisions": n("migration_collisions"),
            "decisions_delivered": n("decisions_delivered"),
            "lock_waits": n("lock_waits"),
            "lock_holders_asked": n("lock_holders_asked"),
            "deadlocks": n("deadlocks"),
            "lock_violations": n("lock_violations"),
            "broken_dependencies": n("broken_dependencies"),
            "tasks_recovered": n("tasks_recovered"),
            "long_tasks_flagged": n("long_tasks_flagged"),
            "problems_resolved": n("problems_resolved"),
            "tasks_done": n("tasks_done"),
        },
        "since_start": {"task_races": g(&m.task_races), "second_done_refused": g(&m.dup_done)},
        "cost": {
            "notes": notes,
            "urgent": urgent,
            "notes_per_agent_hour": per_hour(notes),
            "urgent_per_agent_hour": per_hour(urgent),
            "context_share_pct": (g(&m.context_bytes) as f64 / raw * 1000.0).round() / 10.0,
        },
    })
}
