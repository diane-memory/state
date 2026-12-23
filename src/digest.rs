//! What was done in a period, counted from the log: per agent (`digest`), and by State for the team
//! (`value`).

use crate::engine::{short, Engine};
use crate::model::*;
use crate::replies::plural;
use crate::view::display_labels;
use crate::words::quote;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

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
            Body::ContractChanged { resource, removed, added, .. } => self.api.push(format!("{}: {}", short(resource), crate::api_diff::summarize_diff(removed, added))),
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

/// What State caught, as `value` counts it from the log.
const CAUGHT: &[&str] = &[
    "api_changes_delivered",
    "api_changes_acted_on",
    "merge_conflicts_foreseen",
    "same_file_same_branch",
    "branches_diverged",
    "migration_collisions",
    "decisions_delivered",
    "lock_waits",
    "lock_holders_asked",
    "deadlocks",
    "lock_violations",
    "broken_dependencies",
    "tasks_recovered",
    "long_tasks_flagged",
    "problems_resolved",
    "tasks_done",
];

/// Which of `CAUGHT` news counts for once an agent has heard it, and what makes it the same piece as
/// another (a change that goes on is told again, and replaces what was not heard yet).
fn heard(n: &Notification) -> Option<(&'static str, String)> {
    let each = format!("{} {}", n.agent, n.key);
    Some(match n.kind.as_str() {
        // (its author hears of it, too, as `impact`: that is not somebody who uses it)
        "contract_changed" => ("api_changes_delivered", each),
        // (an agent's decision is told, too, and is not the human's)
        "decision" if n.from.is_some() => ("decisions_delivered", each),
        "diverged" => ("branches_diverged", n.key.clone()),
        "lock_wanted" => ("lock_holders_asked", each),
        "task_long" => ("long_tasks_flagged", each),
        _ => return None,
    })
}

/// Which of `CAUGHT` an event counts for.
fn caught(body: &Body) -> Option<&'static str> {
    Some(match body {
        Body::Notified { n } if n.kind == "migration_number" && n.severity == "high" => "migration_collisions",
        Body::ConflictOpened { conflict } => match (conflict.kind.as_str(), conflict.severity.as_str()) {
            ("overlap", "info") => "same_file_same_branch",
            ("overlap", _) => "merge_conflicts_foreseen",
            ("deadlock", _) => "deadlocks",
            ("claim_violation", _) => "lock_violations",
            ("broken_dependency", _) => "broken_dependencies",
            _ => return None,
        },
        Body::ConflictResolved { .. } => "problems_resolved",
        Body::TaskChanged { status: Some(status), by, .. } => match status.as_str() {
            "open" if by == "system" => "tasks_recovered",
            "done" => "tasks_done",
            _ => return None,
        },
        _ => return None,
    })
}

/// What State did for the team over the last `days`, and what it cost them in attention: the
/// numbers a team needs to decide whether it pays. News counts when an agent has heard it, and one
/// piece of it once; what it cost counts each time. Counted from the log, so they survive a
/// restart; the refusals the log does not keep (a task already taken, a second "done") count
/// since the daemon started.
pub fn value(engine: &Engine, days: f64) -> Value {
    const BREAK: Ms = 20 * 60_000;
    let since = now_ms() - (days.max(0.01) * 86_400_000.0) as Ms;
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let (mut notes, mut urgent) = (0, 0);
    // working time: from one step of an agent to its next, where that is no longer than a break
    let mut worked: Ms = 0;
    let mut last_step: HashMap<String, Ms> = HashMap::new();
    // the news on its way, by id; the pieces that were heard, and who was refused which lock
    let mut on_its_way: HashMap<String, Notification> = HashMap::new();
    let mut pieces: BTreeSet<(&str, String)> = BTreeSet::new();
    // who heard of a changed API, which piece, when, and the files the news named; who changed what when
    let mut told: Vec<(String, String, (Seq, Ms), Vec<String>)> = vec![];
    let mut writes: HashMap<String, Vec<((Seq, Ms), String)>> = HashMap::new();
    let mut seq = engine.seq_before(since);
    loop {
        let page = engine.history_after(seq, 5000);
        for e in page.iter().filter(|e| e.ts >= since) {
            if let Some(what) = caught(&e.body) {
                *counts.entry(what).or_default() += 1;
            }
            match &e.body {
                Body::Touched { agent, resource, action, via, .. } => {
                    let gap = e.ts - last_step.insert(agent.clone(), e.ts).unwrap_or(e.ts);
                    worked += if gap < BREAK { gap.max(0) } else { 0 };
                    if action != "read" && via != "sync" {
                        writes.entry(agent.clone()).or_default().push(((e.seq, e.ts), resource.clone()));
                    }
                }
                Body::Notified { n } => {
                    on_its_way.insert(n.id.clone(), n.clone());
                }
                Body::Acked { ids, .. } => {
                    for n in ids.iter().filter_map(|id| on_its_way.remove(id)) {
                        notes += 1;
                        urgent += (n.severity == "high") as usize;
                        let Some((what, piece)) = heard(&n) else { continue };
                        if what == "api_changes_delivered" {
                            told.push((n.agent, piece.clone(), (e.seq, e.ts), n.refs));
                        }
                        pieces.insert((what, piece));
                    }
                }
                Body::ClaimBlocked { agent, claim, .. } => {
                    pieces.insert(("lock_waits", format!("{agent} {claim}")));
                }
                _ => {}
            }
        }
        match page.last() {
            Some(last) if page.len() == 5000 => seq = last.seq,
            _ => break,
        }
    }
    for (what, _) in &pieces {
        *counts.entry(what).or_default() += 1;
    }
    // news about a changed API counts as acted on when its reader then changed one of the files
    // it named within half an hour
    let acted = |(agent, _, (seq, at), files): &&(String, String, (Seq, Ms), Vec<String>)| writes.get(agent).is_some_and(|w| w.iter().any(|((later, ts), file)| later > seq && *ts < at + 30 * 60_000 && files.contains(file)));
    counts.insert("api_changes_acted_on", told.iter().filter(acted).map(|(_, piece, ..)| piece).collect::<BTreeSet<_>>().len());
    let tenth = |x: f64| (x * 10.0).round() / 10.0;
    let agent_hours = worked as f64 / 3_600_000.0;
    // a rate from the first minutes says nothing: up to an hour of work it is the plain count
    let per_hour = |n: usize| tenth(n as f64 / agent_hours.max(1.0));
    let m = &engine.metrics;
    let g = |a: &AtomicU64| a.load(Relaxed);
    json!({
        "days": days,
        "agent_hours": tenth(agent_hours),
        "agents": last_step.len(),
        "caught": CAUGHT.iter().map(|k| (*k, counts.get(k).copied().unwrap_or(0))).collect::<BTreeMap<_, _>>(),
        "since_start": {"task_races": g(&m.task_races), "second_done_refused": g(&m.dup_done)},
        "cost": {
            "notes": notes,
            "urgent": urgent,
            "notes_per_agent_hour": per_hour(notes),
            "urgent_per_agent_hour": per_hour(urgent),
            "context_share_pct": context_share(engine),
        },
    })
}

/// What State says to the agents on this machine, in percent of what their tools report to it.
pub fn context_share(engine: &Engine) -> f64 {
    let m = &engine.metrics;
    (m.context_bytes.load(Relaxed) as f64 / m.raw_bytes.load(Relaxed).max(1) as f64 * 1000.0).round() / 10.0
}
