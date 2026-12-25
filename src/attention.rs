//! The attention queue: what a human or a supervisor should look at, and what can be done about it.

use crate::engine::{bare, short, Engine};
use crate::model::*;
use crate::replies::plural;
use crate::view::display_labels;
use crate::words::{name, quote, quote_to, MESSAGE};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

fn act(label: &str, method: &str, params: Value) -> Value {
    json!({"label": label, "method": method, "params": params})
}

/// How long every agent involved in a problem must have been silent before it stops counting.
const DORMANT_MS: Ms = 6 * 3600_000;

/// The queue as people and supervisors see it: what work that stopped left behind is one line per
/// repository, with the items themselves in `items`.
pub fn queue(engine: &Engine) -> Vec<Value> {
    engine.survey(|s| queue_in(engine, s, &display_labels(s)))
}

pub fn queue_in(engine: &Engine, s: &State, labels: &BTreeMap<String, String>) -> Vec<Value> {
    let now = now_ms();
    fold_leftovers(items_in(engine, s, labels)).into_iter().filter(|v| awake(s, v, now)).collect()
}

/// Whether an item is to be shown now (it was not put off, or its time has come).
fn awake(s: &State, v: &Value, now: Ms) -> bool {
    v["id"].as_str().and_then(|id| s.snoozed.get(id)).map(|until| *until <= now).unwrap_or(true)
}

/// How many of a repository's leftovers its line carries; `all_items` has every one.
const LEFTOVERS_MAX: usize = 100;

/// Items nobody has worked on for hours and that are not urgent, folded per repository; and so what
/// agents only report.
pub(crate) fn fold_leftovers(items: Vec<Value>) -> Vec<Value> {
    let (old, mut out): (Vec<Value>, Vec<Value>) = items.into_iter().partition(|v| v["repo"].is_string() && (v["kind"] == REPORTS || v["dormant"] == true && v["severity"] == "info"));
    let mut by_repo: BTreeMap<(bool, String), Vec<Value>> = BTreeMap::new();
    for v in old {
        by_repo.entry((v["kind"] == REPORTS, v["repo"].as_str().unwrap_or("").to_string())).or_default().push(v);
    }
    for ((reports, repo), mut items) in by_repo {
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
        let (count, name) = (items.len(), repo.split('~').next().unwrap_or(&repo).to_string());
        let (id, kind, title, detail) = match reports {
            true => (format!("reports:{repo}"), REPORTS, format!("Reports to you from {count} agents in {name}"), String::new()),
            false => (format!("leftovers:{repo}"), "Left over", format!("{count} things left in {name} by work that stopped"), detail),
        };
        // the newest: what is oldest is least likely to be anybody's any more
        items.sort_by_key(|v| std::cmp::Reverse(v["since"].as_i64()));
        items.truncate(LEFTOVERS_MAX);
        out.push(json!({"id": id, "kind": kind, "severity": "info", "dormant": true, "repo": repo, "title": title, "detail": detail,
            "agents": [], "resources": [], "since": since, "items": items,
            "actions": [act("Later", "attention.snooze", json!({"id": id, "hours": 4}))]}));
    }
    out
}

/// Everything a human or a supervisor should look at, each item on its own, most urgent first. An
/// item carries the exact API calls that resolve it, so a supervisor agent can act on it directly.
pub fn all_items(engine: &Engine) -> Vec<Value> {
    engine.survey(|s| items_in(engine, s, &display_labels(s)))
}

/// An item on its way into the queue.
struct Item {
    /// 0 is the most urgent; the same for all items of a kind but unread messages and problems
    rank: u8,
    since: Ms,
    v: Value,
}

pub fn items_in(engine: &Engine, s: &State, labels: &BTreeMap<String, String>) -> Vec<Value> {
    let desk = Desk::new(engine, s, labels);
    // (one that is only to know, as a file that copies of one branch change, asks nothing of anybody)
    let mut out: Vec<Item> = s.conflicts.values().filter(|c| c.status == "open" && c.severity != "info").map(|c| desk.problem(c)).collect();
    for a in s.agents.values() {
        out.extend(desk.asks(a));
        out.extend(desk.reports(a));
        out.extend(desk.paused(a));
        out.extend(desk.unread(a));
        if a.status != "active" {
            out.extend(desk.locks_left(a));
            out.extend(desk.tasks_left(a));
            out.extend(desk.uncommitted(a));
        }
        out.extend(desk.failing(a));
    }
    out.extend(s.memories.values().filter(|m| m.status == "stale").map(stale_note));
    out.extend(s.tasks.values().filter(|t| t.status == "blocked").map(|t| blocked_task(s, t)));
    let failing: BTreeSet<&str> = s.worktrees.values().filter(|w| !w.fails.is_empty()).map(|w| w.repo.as_str()).collect();
    out.extend(failing.into_iter().flat_map(|repo| failing_for_many(engine, s, repo)));
    out.iter_mut().for_each(|item| desk.place(item));
    out.sort_by_key(|item| (item.rank, item.since));
    // every item can be put off; snoozed ones stay hidden until their time
    let mut shown: Vec<Value> = out.into_iter().map(|item| item.v).filter(|v| awake(s, v, desk.now)).collect();
    for v in &mut shown {
        let later = act("Later", "attention.snooze", json!({"id": v["id"], "hours": 4}));
        if let Some(actions) = v["actions"].as_array_mut() {
            actions.push(later);
        }
    }
    shown
}

/// What the items are made from. What they ask per agent is gathered in one pass.
struct Desk<'a> {
    engine: &'a Engine,
    s: &'a State,
    labels: &'a BTreeMap<String, String>,
    now: Ms,
    /// the tasks each agent holds
    holds: HashMap<&'a str, Vec<&'a Task>>,
    /// worktree -> its latest main session
    latest_in: HashMap<&'a str, &'a Agent>,
    /// worktree -> who worked there in the last minutes
    busy_in: HashMap<&'a str, Vec<&'a str>>,
    /// agent -> what it wrote to the human that waits, the oldest first
    wrote: HashMap<&'a str, Vec<(Seq, &'a Question)>>,
    /// agent -> how many of its tool calls failed lately, and how the last one did
    errors: HashMap<String, (usize, String)>,
}

impl<'a> Desk<'a> {
    fn new(engine: &'a Engine, s: &'a State, labels: &'a BTreeMap<String, String>) -> Self {
        let now = now_ms();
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
            if !o.is_subagent() && latest_in.get(w).is_none_or(|l| o.last_seen >= l.last_seen) {
                latest_in.insert(w, o);
            }
            if o.status != "ended" && now - o.last_seen < 10 * 60_000 {
                busy_in.entry(w).or_default().push(&o.id);
            }
        }
        let mut errors: HashMap<String, (usize, String)> = HashMap::new();
        for t in engine.live.lock().unwrap().traces.iter().filter(|t| t.status == "error" && now - t.ts < 15 * 60_000) {
            errors.entry(t.agent.clone()).or_insert((0, t.detail.clone())).0 += 1;
        }
        let mut wrote: HashMap<&str, Vec<(Seq, &Question)>> = HashMap::new();
        for (seq, q) in &s.questions {
            wrote.entry(&q.agent).or_default().push((*seq, q));
        }
        Desk { engine, s, labels, now, holds, latest_in, busy_in, wrote, errors }
    }

    fn label(&self, agent: &str) -> String {
        self.labels.get(agent).cloned().unwrap_or_else(|| self.s.agent_label(agent))
    }

    fn message(&self, agent: &str) -> Value {
        act(&format!("Message {}", self.label(agent)), "note.send", json!({"to": agent, "text": ""}))
    }

    /// To start the agent's CLI again, if `wake.rs` knows how; not a subagent whose session works.
    fn wake(&self, label: &str, a: &Agent, text: &str) -> Option<Value> {
        let session = self.s.lead_of(a).unwrap_or(a);
        (session.status != "active" && matches!(a.kind.as_str(), "claude" | "codex")).then(|| act(label, "agent.wake", json!({"id": a.id, "text": text})))
    }

    fn problem(&self, c: &Conflict) -> Item {
        let rank = match c.severity.as_str() {
            "high" => 0,
            "warn" => 1,
            _ => 2,
        };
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
        let (detail, looks) = self.branches(c).unwrap_or_else(|| (c.detail.clone(), vec![]));
        actions.extend(looks);
        let mut reached = BTreeSet::new();
        for a in c.agents.iter().filter_map(|a| self.s.agents.get(a)) {
            // (a subagent that is done is reached through its session)
            let a = if a.status == "active" { a } else { self.s.lead_of(a).unwrap_or(a) };
            if !reached.insert(&a.id) {
                continue;
            }
            if a.status == "active" {
                actions.push(self.message(&a.id));
            } else {
                actions.extend(self.wake(&format!("Wake {} to fix it", self.label(&a.id)), a, &format!("There is a problem that involves your work: {}. {} Look at it, fix your side if needed, and say what you did.", c.title, c.detail)));
            }
        }
        let resources: Vec<String> = c.resources.iter().map(|r| bare(r)).collect();
        Item { rank, since: c.created, v: json!({"id": format!("problem:{}", c.id), "kind": kind, "severity": c.severity, "title": c.title, "detail": detail, "agents": c.agents, "resources": resources, "since": c.created, "actions": actions}) }
    }

    /// For the same file on several branches: who has it where and in what state, and the links to
    /// each side's changes.
    fn branches(&self, c: &Conflict) -> Option<(String, Vec<Value>)> {
        let folder = |a: &String| self.s.agents.get(a)?.worktree.as_ref();
        if c.kind != "overlap" || c.agents.iter().filter_map(folder).collect::<BTreeSet<_>>().len() <= 1 {
            return None;
        }
        let file = c.resources.first().and_then(|r| r.strip_prefix("file:")).and_then(|r| r.split_once('/')).map(|(_, path)| path).unwrap_or("");
        let (mut sides, mut looks, mut seen) = (Vec::new(), Vec::new(), BTreeSet::new());
        for a in &c.agents {
            let Some(w) = folder(a).and_then(|w| self.s.worktrees.get(w)).filter(|w| seen.insert(&w.path)) else { continue };
            let state = if w.dirty.iter().any(|d| d.path == file) {
                "not committed yet"
            } else if w.ahead > 0 {
                "committed, not merged"
            } else {
                "no change left"
            };
            let (branch, it) = if w.branch.is_empty() { ("a detached checkout".into(), "it") } else { (name(&w.branch, 100), w.branch.as_str()) };
            sides.push(format!("{} on {branch} ({state})", self.label(a)));
            looks.insert(0, open_act(&format!("See changes on {it}"), "diff", &w.path));
        }
        (!sides.is_empty()).then(|| (format!("{}. Whoever merges second will have to combine both versions; agree who goes first, or let one side take the other's change before merging.", sides.join("; ")), looks))
    }

    fn paused(&self, a: &Agent) -> Option<Item> {
        let p = a.paused.as_ref()?;
        Some(Item { rank: 1, since: p.ts, v: json!({"id": format!("paused:{}", a.id), "kind": PAUSED, "severity": "warn", "title": format!("{} is paused", self.label(&a.id)), "detail": p.reason, "agents": [a.id], "resources": [], "since": p.ts, "actions": [act("Resume", "agent.control", json!({"id": a.id, "paused": false, "reason": ""}))]}) })
    }

    /// What an agent wrote to the human and they have not answered: a question only they can answer
    /// waits also when the agent stopped to wait for them.
    fn asks(&self, a: &Agent) -> Option<Item> {
        let texts: Vec<_> = self.wrote.get(a.id.as_str())?.iter().filter(|(_, q)| !q.report).collect();
        let (last, q) = texts.last()?;
        let who = self.label(&a.id);
        let title = match texts.len() {
            1 => format!("{who} writes to you: {}", quote_to(&q.text, 160)),
            n => format!("{who} wrote to you {}{n} times, last: {}", if n < MAX_QUESTIONS { "" } else { "at least " }, quote_to(&q.text, 160)),
        };
        // the last one is there whole, here or in the title: nobody can answer half a question
        let last_whole = Some(quote_to(&q.text, MESSAGE)).filter(|_| q.text.chars().count() > 160);
        let earlier = texts.iter().rev().skip(1).take(4).map(|(_, q)| quote_to(&q.text, 300));
        let more = Some(texts.len()).filter(|n| *n > 5).map(|n| format!("and {} before that, under Activity", n - 5));
        let detail = last_whole.into_iter().chain(earlier).chain(more).collect::<Vec<_>>().join(" · ");
        let mut actions = Vec::new();
        if a.status != "ended" {
            actions.push(act("Answer", "note.send", json!({"to": a.id, "text": ""})));
        }
        if a.status != "active" {
            actions.extend(self.wake("Wake it with your answer", a, &format!("You wrote to your human: {}. Their answer: ", quote_to(&q.text, 300))));
        }
        actions.push(act("Mark as handled", "conflict.resolve", json!({"id": format!("q{last}"), "note": "read"})));
        Some(Item { rank: 1, since: texts[0].1.ts, v: json!({"id": format!("asks:q{last}"), "kind": TO_YOU, "severity": "warn", "title": title, "detail": detail, "agents": [a.id], "resources": [], "since": texts[0].1.ts, "actions": actions}) })
    }

    /// What an agent said that it did or found, and asks nothing about: to read when the human looks.
    fn reports(&self, a: &Agent) -> Option<Item> {
        let texts: Vec<_> = self.wrote.get(a.id.as_str())?.iter().filter(|(_, q)| q.report).collect();
        let (last, q) = texts.last()?;
        let earlier = Some(texts.len() - 1).filter(|n| *n > 0).map(|n| format!(" ({n} before that, under Activity)")).unwrap_or_default();
        let detail = Some(quote_to(&q.text, MESSAGE)).filter(|_| q.text.chars().count() > 160).unwrap_or_default();
        let actions = vec![act("Mark as read", "conflict.resolve", json!({"id": format!("q{last}"), "note": "read"}))];
        Some(Item { rank: 3, since: q.ts, v: json!({"id": format!("report:q{last}"), "kind": REPORTS, "severity": "info", "title": format!("{}: {}{earlier}", self.label(&a.id), quote_to(&q.text, 160)), "detail": detail, "agents": [a.id], "resources": [], "since": q.ts, "actions": actions}) })
    }

    fn unread(&self, a: &Agent) -> Option<Item> {
        if a.status == "ended" {
            return None;
        }
        // a "you may continue" note is for the agent's information, not something to chase
        let waiting: Vec<&Notification> = self.s.pending_for(&a.id).into_iter().filter(|n| self.now - n.created > 3 * 60_000 && n.kind != "resumed").collect();
        let since = waiting.iter().map(|n| n.created).min()?;
        let urgent = waiting.iter().any(|n| n.severity == "high");
        // a quiet agent reads them when it next runs; only urgent ones are worth a wake-up now
        let quiet = a.status == "idle";
        let latest = &waiting[0].text;
        let detail = if quiet {
            format!("It has been quiet for {} min, so it will only see {} the next time it runs — state cannot start an agent by itself. Latest: {latest}", (self.now - a.last_seen) / 60_000, if waiting.len() == 1 { "it" } else { "them" })
        } else {
            format!("Latest: {latest}")
        };
        let actions = if quiet { Vec::from_iter(self.wake("Wake it to read them", a, "You have unread messages in the shared workspace. Call state_sync, act on them, then report.")) } else { vec![] };
        Some(Item { rank: if urgent { 1 } else { 2 }, since, v: json!({"id": format!("waiting:{}", a.id), "kind": "Message not read", "severity": if quiet && !urgent { "info" } else { "warn" },
            "title": format!("{} has {}", self.label(&a.id), plural(waiting.len(), "unread message")), "detail": detail, "agents": [a.id], "resources": [], "since": since, "actions": actions}) })
    }

    fn locks_left(&self, a: &Agent) -> Option<Item> {
        let locks: Vec<&Claim> = self.s.claims.values().filter(|c| c.agent == a.id).collect();
        if locks.is_empty() {
            return None;
        }
        let files: Vec<String> = locks.iter().map(|c| short(&c.resource)).collect();
        let resources: Vec<String> = locks.iter().map(|c| bare(&c.resource)).collect();
        let ids: Vec<&String> = locks.iter().map(|c| &c.id).collect();
        let mut actions = vec![act("Unlock", "claim.release", json!({"ids": ids, "by": "human", "reason": "agent went quiet"}))];
        actions.extend(self.wake("Wake it to finish", a, "You still hold locks in the shared workspace. Finish what you locked them for, or release them with state_release, then report."));
        Some(Item { rank: 1, since: a.last_seen, v: json!({"id": format!("locks:{}", a.id), "kind": LOCK_LEFT, "severity": "warn",
            "title": format!("{} {} but still locks {}", self.label(&a.id), stopped(a), files.join(", ")),
            "detail": "Other agents cannot safely change these files.", "agents": [a.id], "resources": resources, "since": a.last_seen,
            "actions": actions}) })
    }

    fn tasks_left<'d>(&'d self, a: &'d Agent) -> impl Iterator<Item = Item> + 'd {
        self.holds.get(a.id.as_str()).into_iter().flatten().map(move |t| {
            let title = quote(&t.title);
            let mut actions = vec![act("Put task back", "task.update", json!({"id": t.id, "status": "open"}))];
            actions.extend(self.wake("Wake it to finish", a, &format!("You took the task {title} and stopped. Finish it and mark it done (state_task update), or put it back if you cannot.")));
            Item { rank: 2, since: a.last_seen, v: json!({"id": format!("task:{}", t.id), "kind": "Task held by a quiet agent", "severity": "info",
                "title": format!("{} took {title} and {}", self.label(&a.id), stopped(a)),
                "detail": "Put it back so another agent can pick it up.", "agents": [a.id], "resources": [], "since": a.last_seen,
                "actions": actions}) }
        })
    }

    /// One owner per worktree: its latest main agent, and only when nobody there is busy (a
    /// subagent's leftovers belong to the session that started it).
    fn uncommitted(&self, a: &Agent) -> Option<Item> {
        let w = self.s.worktrees.get(a.worktree.as_ref()?).filter(|w| !w.dirty.is_empty())?;
        let latest = self.latest_in.get(w.path.as_str()).is_some_and(|o| o.id == a.id);
        let busy = self.busy_in.get(w.path.as_str()).is_some_and(|b| b.iter().any(|o| *o != a.id));
        if !latest || busy || self.now - a.last_seen <= 10 * 60_000 {
            return None;
        }
        let woke = self.engine.wakes.lock().unwrap().runs.get(&a.id).cloned();
        if woke.as_ref().is_some_and(|r| r.status == "running") {
            return None;
        }
        let said = woke.filter(|r| !r.report.is_empty()).map(|r| format!(" Last time it was woken it said: {}", quote_to(&r.report, 240))).unwrap_or_default();
        let files: Vec<String> = w.dirty.iter().take(5).map(|d| name(&d.path, 200)).collect();
        let branch = name(&w.branch, 100);
        let mut actions = Vec::from_iter(self.wake("Wake it to commit", a, &format!("You stopped with uncommitted changes on {branch}. Review them, commit with a clear message (or explain why not), then report what is left.")));
        actions.push(open_act("See changes", "diff", &w.path));
        Some(Item { rank: 2, since: a.last_seen, v: json!({"id": format!("dirty:{}", a.id), "kind": "Uncommitted work", "severity": "info",
            "title": format!("{} stopped with {} on {branch}", self.label(&a.id), plural(w.dirty.len() + w.more as usize, "uncommitted file")),
            "detail": format!("{}. Commit it, or look at it first.{said}", files.join(", ")), "agents": [a.id], "resources": [], "since": a.last_seen,
            "actions": actions}) })
    }

    fn failing(&self, a: &Agent) -> Option<Item> {
        let (n, last) = self.errors.get(&a.id).filter(|(n, _)| *n >= 3)?;
        Some(Item { rank: 2, since: self.now, v: json!({"id": format!("errors:{}", a.id), "kind": "Failing tool calls", "severity": "info",
            "title": format!("{} hit {n} failing tool calls in 15 min", self.label(&a.id)), "detail": quote(last), "agents": [a.id], "resources": [], "since": self.now,
            "actions": [open_act("Open agent", "agent", &a.id), self.message(&a.id)]}) })
    }

    /// Each item names its repository, so a dashboard filtered to one project counts only its own.
    /// Problems whose agents have all been silent for hours are kept but no longer counted as
    /// needing the human: nobody is going to make them worse, and they clear when branches merge.
    fn place(&self, item: &mut Item) {
        let v = &mut item.v;
        let agents: Vec<&Agent> = v["agents"].as_array().into_iter().flatten().filter_map(|a| self.s.agents.get(a.as_str()?)).collect();
        let of_problem = || {
            let c = self.s.conflicts.get(v["id"].as_str()?.strip_prefix("problem:")?)?;
            c.resources.iter().find_map(|r| r.strip_prefix("file:")?.split('/').next()).map(str::to_string)
        };
        let repo = agents.iter().find_map(|a| a.repo.clone()).or_else(of_problem);
        let last = agents.iter().map(|a| a.last_seen).max().unwrap_or(self.now);
        // every agent involved has ended, or none has been heard from for hours
        let dormant = !agents.is_empty() && (agents.iter().all(|a| a.status == "ended") || (agents.iter().all(|a| a.status != "active") && self.now - last > DORMANT_MS));
        v["repo"] = json!(repo);
        if dormant {
            v["dormant"] = json!(true);
            if item.rank < 2 && ![PAUSED, LOCK_LEFT, TO_YOU, FAILS_FOR_MANY].iter().any(|k| v["kind"] == *k) {
                item.rank = 2;
                v["severity"] = json!("info");
            }
        }
    }
}

/// Kinds that stay urgent however long their agent has been silent.
const PAUSED: &str = "Paused";
pub const TO_YOU: &str = "Message to you";
const REPORTS: &str = "Reports to you";
const LOCK_LEFT: &str = "Lock held by a quiet agent";
const FAILS_FOR_MANY: &str = "Fails for several agents";

fn stopped(a: &Agent) -> &'static str {
    if a.status == "ended" { "ended" } else { "went quiet" }
}

fn stale_note(m: &Memory) -> Item {
    let resources: Vec<String> = m.anchors.iter().map(|a| bare(&a.resource)).collect();
    Item { rank: 2, since: m.updated, v: json!({"id": format!("note:{}", m.id), "kind": "Note needs a check", "severity": "info", "title": quote(&m.title), "detail": m.status_reason.clone().unwrap_or_default(),
        "agents": m.provenance, "resources": resources, "since": m.updated,
        "actions": [act("Still true", "memory.status", json!({"id": m.id, "status": "active", "reason": "checked"})), act("Wrong", "memory.status", json!({"id": m.id, "status": "invalid", "reason": "no longer true"}))]}) }
}

fn blocked_task(s: &State, t: &Task) -> Item {
    let waits: Vec<String> = t.deps.iter().filter_map(|d| s.tasks.get(d)).filter(|x| x.status != "done").map(|x| quote(&x.title)).collect();
    // an agent that marked it blocked says why in a note
    let detail = if waits.is_empty() { crate::backlog::last_note(s, t).trim_start_matches(" — ").to_string() } else { format!("Waits for {}", waits.join(", ")) };
    Item { rank: 2, since: t.updated, v: json!({"id": format!("blocked:{}", t.id), "kind": "Blocked task", "severity": "info", "title": quote(&t.title), "detail": detail, "agents": [], "resources": [], "since": t.updated,
        "actions": [act("Unblock", "task.update", json!({"id": t.id, "status": "open"})), act("Cancel", "task.update", json!({"id": t.id, "status": "cancelled"}))]}) }
}

/// So many sessions that met one failure are no longer each one's own affair.
const MANY: usize = 3;
/// More such failures than this are one item: the project's tests are what is broken.
const EACH: usize = 3;

/// What fails for many agents and nobody got to pass: they can only work around it.
fn failing_for_many(engine: &Engine, s: &State, repo: &str) -> Vec<Item> {
    let open = crate::known::met_by_many(s, repo, MANY);
    let print = |t: &str| crate::index::hash_hex(t.as_bytes())[..8].to_string();
    let item = |id: String, title: String, detail: String, met: &[&Met]| {
        let agents: Vec<&str> = met.iter().map(|m| m.by.as_str()).collect();
        let since = met.iter().map(|m| m.ts).min().unwrap_or(0);
        let task = json!({"title": format!("Repair or skip: {title}"), "detail": detail});
        let leave = json!({"id": id, "hours": 24 * 14});
        Item { rank: 2, since, v: json!({"id": id, "kind": FAILS_FOR_MANY, "severity": "warn", "title": title, "detail": detail, "agents": agents, "resources": [], "since": since,
            "actions": [act("Make it a task", "task.create", task), act("Leave it for two weeks", "attention.snooze", leave)]}) }
    };
    // (where many fail for everybody, the human knows: it can wait)
    let red = crate::known::is_red(s, repo, crate::known::reds(engine, repo));
    if open.len() > EACH || red && !open.is_empty() {
        let names: Vec<String> = open.iter().filter_map(|o| o.failure.title()).collect();
        let met: Vec<&Met> = open.iter().flat_map(|o| o.by.iter().copied()).collect();
        let mut one_each = BTreeSet::new();
        let met: Vec<&Met> = met.into_iter().filter(|m| one_each.insert(&m.by)).collect();
        let mut one = item(format!("failing:{repo}"), format!("{} for {MANY} agents or more, and nobody has got them to pass", if open.len() == 1 { "1 test fails".into() } else { format!("{} tests fail", open.len()) }), crate::reactor::few(&names), &met);
        if red {
            one.v["severity"] = json!("info");
        }
        return vec![one];
    }
    let one = |o: crate::known::Open| {
        let f = o.failure;
        let what = f.title().unwrap_or_else(|| "One test or build (its name stays on their machines)".into());
        let error = if f.test.is_empty() || f.error.is_empty() || f.error.starts_with('#') { String::new() } else { format!("{}. ", quote_to(&f.error, 160)) };
        let note = s.memories.get(o.note).map(|m| format!(" Note {}: {}", m.id, quote_to(&if m.body.is_empty() { m.title.clone() } else { format!("{}: {}", m.title, m.body) }, 400))).unwrap_or_default();
        let id = format!("failing:{repo}:{}", print(&if f.test.is_empty() { format!("{} {}", f.file, f.error) } else { f.test.clone() }));
        item(id, format!("{what} fails for {} agents, and nobody has got it to pass", o.by.len()), format!("{error}Met by {}.{note}", crate::known::who(s, &o.by)), &o.by)
    };
    open.into_iter().map(one).collect()
}

fn open_act(label: &str, page: &str, arg: &str) -> Value {
    // a navigation hint for the dashboard; supervisors can ignore it
    act(label, "ui.open", json!({"page": page, "arg": arg}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_that_are_not_listed_count_too() {
        let e = Engine::open(&crate::scratch::dir("attention")).unwrap();
        let long_ago = now_ms() - 3600_000;
        let agent = Agent { id: "claude-1".into(), name: "claude · shop".into(), status: "idle".into(), last_seen: long_ago, worktree: Some("/w".into()), ..Default::default() };
        let wt = Worktree { path: "/w".into(), branch: "main".into(), dirty: vec![DirtyFile { path: "a.ts".into(), ..Default::default() }], more: 2, ..Default::default() };
        let s = State { agents: [(agent.id.clone(), agent)].into(), worktrees: [(wt.path.clone(), wt)].into(), ..Default::default() };
        let items = items_in(&e, &s, &display_labels(&s));
        assert_eq!(items[0]["title"], "claude · shop stopped with 3 uncommitted files on main");
    }
}
