//! The attention queue: what a human or a supervisor should look at, and what can be done about it.

use crate::engine::{bare, short, Engine};
use crate::model::*;
use crate::view::display_labels;
use crate::words::{name, quote};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

fn act(label: &str, method: &str, params: Value) -> Value {
    json!({"label": label, "method": method, "params": params})
}

/// How long every agent involved in a problem must have been silent before it stops counting.
const DORMANT_MS: Ms = 6 * 3600_000;

/// The queue as people and supervisors see it: what work that stopped left behind is one line per
/// repository, with the items themselves in `items`.
pub fn attention(engine: &Engine) -> Vec<Value> {
    engine.survey(|s| queue(engine, s, &display_labels(s)))
}

pub(crate) fn queue(engine: &Engine, s: &State, labels: &BTreeMap<String, String>) -> Vec<Value> {
    let now = now_ms();
    fold_leftovers(items(engine, s, labels)).into_iter().filter(|v| awake(s, v, now)).collect()
}

/// Whether an item is to be shown now (it was not put off, or its time has come).
fn awake(s: &State, v: &Value, now: Ms) -> bool {
    v["id"].as_str().and_then(|id| s.snoozed.get(id)).map(|until| *until <= now).unwrap_or(true)
}

/// How many of a repository's leftovers its line carries; `attention` with `all` has every one.
const LEFTOVERS_MAX: usize = 100;

/// Items nobody has worked on for hours and that are not urgent, folded per repository.
pub(crate) fn fold_leftovers(items: Vec<Value>) -> Vec<Value> {
    let (old, mut out): (Vec<Value>, Vec<Value>) = items.into_iter().partition(|v| v["dormant"] == true && v["severity"] == "info" && v["repo"].is_string());
    let mut by_repo: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for v in old {
        by_repo.entry(v["repo"].as_str().unwrap_or("").to_string()).or_default().push(v);
    }
    for (repo, mut items) in by_repo {
        if items.len() == 1 {
            out.extend(items);
            continue;
        }
        let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
        for v in &items {
            *kinds.entry(v["kind"].as_str().unwrap_or("")).or_default() += 1;
        }
        let mut kinds: Vec<(&str, usize)> = kinds.into_iter().collect();
        kinds.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        let detail = kinds.iter().map(|(k, n)| format!("{k}: {n}")).collect::<Vec<_>>().join(" · ");
        let since = items.iter().filter_map(|v| v["since"].as_i64()).max().unwrap_or(0);
        let id = format!("leftovers:{repo}");
        let count = items.len();
        // the newest: what is oldest is least likely to be anybody's any more
        items.sort_by_key(|v| std::cmp::Reverse(v["since"].as_i64()));
        items.truncate(LEFTOVERS_MAX);
        out.push(json!({"id": id, "kind": "Left over", "severity": "info", "dormant": true, "repo": repo,
            "title": format!("{count} things left in {} by work that stopped", repo.split('~').next().unwrap_or(&repo)), "detail": detail,
            "agents": [], "resources": [], "since": since, "items": items,
            "actions": [act("Later", "attention.snooze", json!({"id": id, "hours": 4}))]}));
    }
    out
}

/// Everything a human or a supervisor should look at, each item on its own, most urgent first. An
/// item carries the exact API calls that resolve it, so a supervisor agent can act on it directly.
pub fn attention_items(engine: &Engine) -> Vec<Value> {
    engine.survey(|s| items(engine, s, &display_labels(s)))
}

pub(crate) fn items(engine: &Engine, s: &State, labels: &BTreeMap<String, String>) -> Vec<Value> {
    let now = now_ms();
    let errors: BTreeMap<String, (usize, String)> = {
        let live = engine.live.lock().unwrap();
        let mut m: BTreeMap<String, (usize, String)> = BTreeMap::new();
        for t in live.traces.iter().filter(|t| t.status == "error" && now - t.ts < 15 * 60_000) {
            let e = m.entry(t.agent.clone()).or_insert((0, t.detail.clone()));
            e.0 += 1;
        }
        m
    };
    let mut out: Vec<(u8, Ms, Value)> = Vec::new();
    let label = |a: &str| labels.get(a).cloned().unwrap_or_else(|| s.agent_label(a));
    let sev = |x: &str| match x {
        "high" => 0u8,
        "warn" => 1,
        _ => 2,
    };
    for c in s.conflicts.values().filter(|c| c.status == "open") {
        let kind = match c.kind.as_str() {
            "dependency" => "Breaking change",
            "overlap" if c.title.starts_with("Two sessions") => "Same file, same folder",
            "overlap" => "Same file on several branches",
            "claim_violation" => "Edited a locked file",
            "contradiction" => "Decisions disagree",
            "claim_overlap" => "Two locks on one file",
            "broken_dependency" => "Task waits for a cancelled task",
            _ => "Problem",
        };
        let mut actions = vec![act("Mark as handled", "conflict.resolve", json!({"id": c.id, "note": ""}))];
        for a in &c.agents {
            match s.agents.get(a) {
                Some(x) if x.status == "active" => actions.push(act(&format!("Message {}", label(a)), "note.send", json!({"to": a, "text": ""}))),
                Some(x) if x.status != "ended" || matches!(x.kind.as_str(), "claude" | "codex") => actions.push(wake_act(&format!("Wake {} to fix it", label(a)), a, &format!("There is a problem that involves your work: {}. {} Look at it, fix your side if needed, and say what you did.", c.title, c.detail))),
                _ => {}
            }
        }
        // for the same file on several branches: say who has it where, and in what state
        let mut detail = c.detail.clone();
        let one_folder = c.agents.iter().filter_map(|a| s.agents.get(a)).filter_map(|a| a.worktree.as_ref()).collect::<BTreeSet<_>>().len() <= 1;
        if c.kind == "overlap" && !one_folder {
            let rel = c.resources.first().and_then(|r| r.strip_prefix("file:")).and_then(|r| r.split_once('/')).map(|(_, p)| p.to_string()).unwrap_or_default();
            let mut sides = Vec::new();
            let mut seen = BTreeSet::new();
            for a in &c.agents {
                let Some(w) = s.agents.get(a).and_then(|x| x.worktree.as_ref()).and_then(|w| s.worktrees.get(w)) else { continue };
                if !seen.insert(w.path.clone()) {
                    continue;
                }
                let state = if w.dirty.iter().any(|d| d.path == rel) { "not committed yet" } else if w.ahead > 0 { "committed, not merged" } else { "no change left" };
                sides.push(format!("{} on {} ({state})", label(a), if w.branch.is_empty() { "a detached checkout".into() } else { name(&w.branch, 100) }));
                actions.insert(actions.len().min(1), open_act(&format!("See changes on {}", if w.branch.is_empty() { "it" } else { &w.branch }), "diff", &w.path));
            }
            if !sides.is_empty() {
                detail = format!("{}. Whoever merges second will have to combine both versions; agree who goes first, or let one side take the other's change before merging.", sides.join("; "));
            }
        }
        out.push((sev(&c.severity), c.created, json!({"id": format!("problem:{}", c.id), "kind": kind, "severity": c.severity, "title": c.title, "detail": detail, "agents": c.agents, "resources": c.resources.iter().map(|r| bare(r)).collect::<Vec<_>>(), "since": c.created, "actions": actions})));
    }
    // what the loop below asks per agent, gathered in one pass: the tasks each one holds, the
    // latest main session of each worktree, and who is busy there
    let mut holds: HashMap<&str, Vec<&Task>> = HashMap::new();
    for t in s.tasks.values().filter(|t| t.status == "claimed") {
        if let Some(a) = &t.assignee {
            holds.entry(a).or_default().push(t);
        }
    }
    let mut latest_in: HashMap<&str, &Agent> = HashMap::new();
    let mut busy_in: HashMap<&str, Vec<&str>> = HashMap::new();
    for o in s.agents.values() {
        let Some(w) = o.worktree.as_deref() else { continue };
        if !o.is_subagent() && latest_in.get(w).map(|l| o.last_seen >= l.last_seen).unwrap_or(true) {
            latest_in.insert(w, o);
        }
        if o.status != "ended" && now - o.last_seen < 10 * 60_000 {
            busy_in.entry(w).or_default().push(&o.id);
        }
    }
    for a in s.agents.values() {
        if let Some(p) = &a.paused {
            out.push((1, p.ts, json!({"id": format!("paused:{}", a.id), "kind": "Paused", "severity": "warn", "title": format!("{} is paused", label(&a.id)), "detail": p.reason, "agents": [a.id], "resources": [], "since": p.ts, "actions": [act("Resume", "agent.control", json!({"id": a.id, "paused": false, "reason": ""}))]})));
        }
        // a "you may continue" note is for the agent's information, not something to chase
        let waiting: Vec<&Notification> = if a.status == "ended" { vec![] } else { s.pending_for(&a.id) }.into_iter().filter(|n| now - n.created > 3 * 60_000 && n.kind != "resumed").collect();
        if !waiting.is_empty() {
            let oldest = waiting.iter().map(|n| n.created).min().unwrap_or(now);
            let quiet = a.status == "idle";
            out.push((if waiting.iter().any(|n| n.severity == "high") { 1 } else { 2 }, oldest, json!({
                // a quiet agent reads them when it next runs; only urgent ones are worth a wake-up now
                "id": format!("waiting:{}", a.id), "kind": "Message not read", "severity": if quiet && !waiting.iter().any(|n| n.severity == "high") { "info" } else { "warn" },
                "title": format!("{} has {} unread message{}", label(&a.id), waiting.len(), if waiting.len() == 1 { "" } else { "s" }),
                "detail": if quiet { format!("It has been quiet for {} min, so it will only see {} the next time it runs — state cannot start an agent by itself. Latest: {}", (now - a.last_seen) / 60_000, if waiting.len() == 1 { "it" } else { "them" }, waiting[0].text) } else { format!("Latest: {}", waiting[0].text) },
                "agents": [a.id], "resources": [], "since": oldest,
                "actions": if quiet { vec![wake_act("Wake it to read them", &a.id, "You have unread messages in the shared workspace. Call state_sync, act on them, then report.")] } else { vec![] }})));
        }
        if a.status != "active" {
            let locks: Vec<&Claim> = s.claims.values().filter(|c| c.agent == a.id).collect();
            if !locks.is_empty() {
                out.push((1, a.last_seen, json!({"id": format!("locks:{}", a.id), "kind": "Lock held by a quiet agent", "severity": "warn",
                    "title": format!("{} {} but still locks {}", label(&a.id), if a.status == "ended" { "ended" } else { "went quiet" }, locks.iter().map(|c| short(&c.resource)).collect::<Vec<_>>().join(", ")),
                    "detail": "Other agents cannot safely change these files.", "agents": [a.id], "resources": locks.iter().map(|c| bare(&c.resource)).collect::<Vec<_>>(), "since": a.last_seen,
                    "actions": [act("Unlock", "claim.release", json!({"ids": locks.iter().map(|c| c.id.clone()).collect::<Vec<_>>(), "by": "human", "reason": "agent went quiet"})), wake_act("Wake it to finish", &a.id, "You still hold locks in the shared workspace. Finish what you locked them for, or release them with state_release, then report.")]})));
            }
            for t in holds.remove(a.id.as_str()).unwrap_or_default() {
                out.push((2, a.last_seen, json!({"id": format!("task:{}", t.id), "kind": "Task held by a quiet agent", "severity": "info",
                    "title": format!("{} took {} and {}", label(&a.id), quote(&t.title), if a.status == "ended" { "ended" } else { "went quiet" }),
                    "detail": "Put it back so another agent can pick it up.", "agents": [a.id], "resources": [], "since": a.last_seen,
                    "actions": [act("Put task back", "task.update", json!({"id": t.id, "status": "open"})), wake_act("Wake it to finish", &a.id, &format!("You took the task {} and stopped. Finish it and mark it done (state_task update), or put it back if you cannot.", quote(&t.title)))]})));
            }
            if let Some(w) = a.worktree.as_ref().and_then(|w| s.worktrees.get(w)) {
                let woke = engine.wakes.lock().unwrap().runs.get(&a.id).cloned();
                // one owner per worktree: its latest main agent, and only when nobody there is busy
                // (a subagent's leftovers belong to the session that started it)
                let latest = latest_in.get(w.path.as_str()).map(|o| o.id == a.id).unwrap_or(false);
                let busy = busy_in.get(w.path.as_str()).map(|b| b.iter().any(|o| *o != a.id)).unwrap_or(false);
                if latest && !busy && !w.dirty.is_empty() && now - a.last_seen > 10 * 60_000 && !woke.as_ref().map(|r| r.status == "running").unwrap_or(false) {
                    let last = woke.filter(|r| !r.report.is_empty()).map(|r| format!(" Last time it was woken it said: {}", crate::words::quote_to(&r.report, 240))).unwrap_or_default();
                    out.push((2, a.last_seen, json!({"id": format!("dirty:{}", a.id), "kind": "Uncommitted work", "severity": "info",
                        "title": format!("{} stopped with {} uncommitted file{} on {}", label(&a.id), w.dirty.len() + w.more as usize, if w.dirty.len() == 1 { "" } else { "s" }, name(&w.branch, 100)),
                        "detail": format!("{}. Commit it, or look at it first.{last}", w.dirty.iter().take(5).map(|d| name(&d.path, 200)).collect::<Vec<_>>().join(", ")), "agents": [a.id], "resources": [], "since": a.last_seen,
                        "actions": [wake_act("Wake it to commit", &a.id, &format!("You stopped with uncommitted changes on {}. Review them, commit with a clear message (or explain why not), then report what is left.", name(&w.branch, 100))), open_act("See changes", "diff", &w.path)]})));
                }
            }
        }
        if let Some((n, last)) = errors.get(&a.id) {
            if *n >= 3 {
                out.push((2, now, json!({"id": format!("errors:{}", a.id), "kind": "Failing tool calls", "severity": "info",
                    "title": format!("{} hit {n} failing tool calls in 15 min", label(&a.id)), "detail": quote(last), "agents": [a.id], "resources": [], "since": now,
                    "actions": [open_act("Open agent", "agent", &a.id), act(&format!("Message {}", label(&a.id)), "note.send", json!({"to": a.id, "text": ""}))]})));
            }
        }
    }
    for m in s.memories.values().filter(|m| m.status == "stale") {
        out.push((2, m.updated, json!({"id": format!("note:{}", m.id), "kind": "Note needs a check", "severity": "info", "title": quote(&m.title), "detail": m.status_reason.clone().unwrap_or_default(),
            "agents": m.provenance, "resources": m.anchors.iter().map(|a| bare(&a.resource)).collect::<Vec<_>>(), "since": m.updated,
            "actions": [act("Still true", "memory.status", json!({"id": m.id, "status": "active", "reason": "checked"})), act("Wrong", "memory.status", json!({"id": m.id, "status": "invalid", "reason": "no longer true"}))]})));
    }
    for t in s.tasks.values().filter(|t| t.status == "blocked") {
        // an agent that marked it blocked says why in a note
        let waits: Vec<String> = t.deps.iter().filter_map(|d| s.tasks.get(d)).filter(|x| x.status != "done").map(|x| quote(&x.title)).collect();
        let detail = if waits.is_empty() { crate::backlog::last_note(s, t).trim_start_matches(" — ").to_string() } else { format!("Waits for {}", waits.join(", ")) };
        out.push((2, t.updated, json!({"id": format!("blocked:{}", t.id), "kind": "Blocked task", "severity": "info", "title": quote(&t.title), "detail": detail, "agents": [], "resources": [], "since": t.updated,
            "actions": [act("Unblock", "task.update", json!({"id": t.id, "status": "open"})), act("Cancel", "task.update", json!({"id": t.id, "status": "cancelled"}))]})));
    }
    // Each item names its repository, so a dashboard filtered to one project counts only its own.
    // Problems whose agents have all been silent for hours are kept but no longer counted as
    // needing the human: nobody is going to make them worse, and they clear when branches merge.
    for (sev, _, v) in out.iter_mut() {
        let agents: Vec<&Agent> = v["agents"].as_array().map(|l| l.iter().filter_map(|a| a.as_str().and_then(|a| s.agents.get(a))).collect()).unwrap_or_default();
        let repo = agents.iter().find_map(|a| a.repo.clone()).or_else(|| {
            v["id"].as_str().and_then(|id| id.strip_prefix("problem:")).and_then(|c| s.conflicts.get(c)).and_then(|c| c.resources.iter().find_map(|r| r.strip_prefix("file:").and_then(|r| r.split('/').next()).map(str::to_string)))
        });
        v["repo"] = json!(repo);
        let last = agents.iter().map(|a| a.last_seen).max().unwrap_or(now);
        // every agent involved has ended, or none has been heard from for hours
        let dormant = !agents.is_empty() && (agents.iter().all(|a| a.status == "ended") || (agents.iter().all(|a| a.status != "active") && now - last > DORMANT_MS));
        if dormant {
            v["dormant"] = json!(true);
            if *sev < 2 && v["kind"] != "Paused" && v["kind"] != "Lock held by a quiet agent" {
                *sev = 2;
                v["severity"] = json!("info");
            }
        }
    }
    out.sort_by_key(|(sev, since, _)| (*sev, *since));
    // every item can be put off; snoozed ones stay hidden until their time
    out.into_iter()
        .map(|x| x.2)
        .filter(|v| awake(s, v, now))
        .map(|mut v| {
            let id = v["id"].clone();
            if let Some(a) = v["actions"].as_array_mut() {
                a.push(act("Later", "attention.snooze", json!({"id": id, "hours": 4})));
            }
            v
        })
        .collect()
}

fn wake_act(label: &str, agent: &str, text: &str) -> Value {
    act(label, "agent.wake", json!({"id": agent, "text": text}))
}

fn open_act(label: &str, page: &str, arg: &str) -> Value {
    // a navigation hint for the dashboard; supervisors can ignore it
    act(label, "ui.open", json!({"page": page, "arg": arg}))
}
