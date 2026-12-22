//! What was done in a period, counted from the log: per agent (`digest`), and by State for the team
//! (`value`).

use crate::engine::{short, Engine};
use crate::model::*;
use crate::view::display_labels;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering::Relaxed;

/// What happened in a period, per agent, in a form a person (or an agent asked "what was done
/// today?") can read in ten seconds. Deterministic: counted from the log, no model involved.
pub fn digest(engine: &Engine, p: &Value) -> Value {
    let now = now_ms();
    let period = p.get("period").and_then(|v| v.as_str()).unwrap_or("today");
    let since = p.get("since_ms").and_then(|v| v.as_i64()).unwrap_or_else(|| match period {
        "hour" => now - 3600_000,
        "day" => now - 86_400_000,
        "week" => now - 7 * 86_400_000,
        _ => {
            // local midnight is the client's business; "today" here means the last 24 h capped at 12 h before now when the log is younger
            now - 86_400_000
        }
    });
    let only = p.get("agent").and_then(|v| v.as_str()).map(|s| s.to_string());
    let repo = p.get("repo").and_then(|v| v.as_str());
    let all = engine.history_before(u64::MAX / 2, 50_000);
    let evs: Vec<&Event> = all.iter().take_while(|e| e.ts >= since).map(|e| e.as_ref()).collect();
    const BUCKETS: usize = 24;
    let span = ((now - since).max(60_000)) as f64;
    engine.survey(|s| {
        let labels = display_labels(s);
        #[derive(Default)]
        struct A {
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
        let mut per: BTreeMap<String, A> = BTreeMap::new();
        let mut totals: BTreeMap<&str, usize> = BTreeMap::new();
        let mut elsewhere = BTreeSet::new();
        for e in &evs {
            let Some(who) = crate::history::event_agent(e) else { continue };
            if !s.agents.contains_key(&who) || only.as_ref().map(|o| *o != who).unwrap_or(false) {
                continue;
            }
            if repo.is_some() && s.agents[&who].repo.as_deref().is_some_and(|r| Some(r) != repo) {
                elsewhere.insert(who);
                continue;
            }
            let a = per.entry(who.clone()).or_insert_with(|| A { buckets: vec![0; BUCKETS], first: e.ts, ..Default::default() });
            a.first = a.first.min(e.ts);
            a.last = a.last.max(e.ts);
            let b = (((e.ts - since) as f64 / span) * BUCKETS as f64).floor().clamp(0.0, (BUCKETS - 1) as f64) as usize;
            if !matches!(e.body, Body::Notified { .. }) {
                a.buckets[b] += 1;
            }
            match &e.body {
                Body::Touched { resource, action, via, .. } if action != "read" && via != "sync" => {
                    a.files.insert(short(resource));
                }
                Body::ContractChanged { resource, removed, added, .. } => {
                    a.api.push(format!("{}: {}", short(resource), crate::reactor::summarize_diff(removed, added)));
                    *totals.entry("api").or_default() += 1;
                }
                Body::DecisionRecorded { decision } => {
                    a.decisions.push(decision.title.clone());
                    *totals.entry("decisions").or_default() += 1;
                }
                Body::MemoryStored { memory } => a.notes.push(memory.title.clone()),
                Body::Commit { commit } => {
                    a.commits.push(commit.subject.clone());
                    *totals.entry("commits").or_default() += 1;
                }
                Body::TaskChanged { id, status: Some(st), .. } => {
                    let t = s.tasks.get(id).map(|t| t.title.clone()).unwrap_or(id.clone());
                    if st == "done" {
                        a.tasks_done.push(t);
                        *totals.entry("tasks_done").or_default() += 1;
                    } else if st == "claimed" {
                        a.tasks_taken.push(t);
                    }
                }
                Body::ConflictResolved { by, .. } if *by == who => a.closed += 1,
                Body::Notified { .. } => a.told += 1,
                _ => {}
            }
        }
        for c in s.conflicts.values().filter(|c| c.created >= since && repo.map(|r| s.concerns(r, &c.resources, &c.agents)).unwrap_or(true)) {
            *totals.entry("problems").or_default() += 1;
            if c.status != "open" {
                *totals.entry("problems_handled").or_default() += 1;
            }
            for (i, x) in c.agents.iter().enumerate() {
                if let Some(a) = per.get_mut(x) {
                    if i == 0 { a.problems_caused += 1 } else { a.problems_got += 1 }
                }
            }
        }
        // the text has a line for each agent that did something of its own; the rest is counted
        let mut rows: Vec<(Ms, Value, Option<String>)> = per
            .into_iter()
            .map(|(id, a)| {
                let label = labels.get(&id).cloned().unwrap_or(id.clone());
                let mut parts = Vec::new();
                if !a.files.is_empty() {
                    parts.push(format!("changed {} file{} ({})", a.files.len(), if a.files.len() == 1 { "" } else { "s" }, a.files.iter().take(3).cloned().collect::<Vec<_>>().join(", ")));
                }
                for x in a.api.iter().take(2) {
                    parts.push(format!("changed the public API of {}", crate::reactor::clip(x, 140)));
                }
                for x in a.decisions.iter().take(2) {
                    parts.push(format!("decided {}", crate::words::quote(x)));
                }
                for x in a.notes.iter().take(2) {
                    parts.push(format!("noted {}", crate::words::quote(x)));
                }
                for x in a.commits.iter().take(3) {
                    parts.push(format!("committed {}", crate::words::quote(x)));
                }
                for x in a.tasks_done.iter().take(3) {
                    parts.push(format!("finished {}", crate::words::quote(x)));
                }
                let own = !parts.is_empty() || only.is_some();
                if a.problems_got > 0 {
                    parts.push(format!("ran into {} problem{}{}", a.problems_got, if a.problems_got == 1 { "" } else { "s" }, if a.closed > 0 { format!(" (closed {} itself)", a.closed) } else { String::new() }));
                }
                let line = if parts.is_empty() { "no significant changes".to_string() } else { parts.join("; ") };
                let status = s.agents.get(&id).map(|x| if x.paused.is_some() { "paused".to_string() } else { x.status.clone() }).unwrap_or_default();
                let v = json!({
                    "agent": id, "label": label, "status": status, "summary": line,
                    "files": a.files.len(), "api": a.api, "decisions": a.decisions, "notes": a.notes, "commits": a.commits,
                    "tasks_done": a.tasks_done, "tasks_taken": a.tasks_taken, "problems_caused": a.problems_caused, "problems_got": a.problems_got,
                    "closed": a.closed, "told": a.told, "first": a.first, "last": a.last, "buckets": a.buckets,
                });
                (a.last, v, own.then(|| format!("- {label}: {line}")))
            })
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.0));
        let t = |k: &str| *totals.get(k).unwrap_or(&0);
        let what = match period { "hour" => "In the last hour", "week" => "In the last 7 days", _ => "In the last 24 hours" };
        let mut head = vec![format!("{} agent{} active", rows.len(), if rows.len() == 1 { "" } else { "s" })];
        for (n, w) in [(t("commits"), "commit"), (t("api"), "API change"), (t("decisions"), "decision"), (t("tasks_done"), "finished task")] {
            if n > 0 {
                head.push(format!("{n} {w}{}", if n == 1 { "" } else { "s" }));
            }
        }
        if t("problems") > 0 {
            head.push(format!("{} problem{} ({} handled)", t("problems"), if t("problems") == 1 { "" } else { "s" }, t("problems_handled")));
        }
        let lines: Vec<String> = rows.iter().filter_map(|r| r.2.clone()).collect();
        let idle = rows.len() - lines.len();
        let mut lines = crate::replies::rows(lines, 15);
        if idle > 0 {
            lines.push(format!("- {idle} more changed, decided and finished nothing in this time"));
        }
        if !elsewhere.is_empty() {
            lines.push(format!("- {} more in other repositories of this workspace", elsewhere.len()));
        }
        let text = format!("{what}: {}.\n{}", head.join(", "), lines.join("\n"));
        json!({"since": since, "now": now, "period": period, "headline": head.join(" · "), "agents": rows.into_iter().map(|r| r.1).collect::<Vec<_>>(), "text": text, "buckets": BUCKETS})
    })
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
