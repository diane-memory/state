//! The shared task list: `task.*`. Who may change a task is decided in `tasks` (proved); here is
//! what a task says, and what the next agent to take it is told.

use crate::callers::caller;
use crate::engine::Engine;
use crate::model::*;
use crate::params::{list, ps, req, res_list, R};
use crate::reactor::{is_operator, live, notify, said};
use crate::tasks::{allows, Asked};
use crate::words::{line, quote, quote_to};
use serde_json::{json, Value};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

/// The fields `task.create` and `task.update` take, beside those that say who calls (and through
/// what). A field State would drop is refused by name: an agent told "ok" would believe that what
/// it wrote there reaches the next one.
fn only_known(p: &Value, own: &[&str]) -> Result<(), String> {
    let text = ["id", "title", "detail", "status", "assignee", "note"];
    for (k, v) in p.as_object().into_iter().flatten().filter(|(_, v)| !v.is_null()) {
        if crate::callers::ABOUT_THE_CALL.contains(&k.as_str()) || ["action", "wait_s"].contains(&k.as_str()) {
            continue;
        }
        if !own.contains(&k.as_str()) {
            return Err(format!("a task has no '{}': nothing was changed. It takes {}; what does not fit goes in 'note'.", line(k, 40), own.join(", ")));
        }
        if text.contains(&k.as_str()) && !v.is_string() {
            return Err(format!("'{k}' must be text: nothing was changed"));
        }
    }
    Ok(())
}

/// Agents name each other by label ("claude · r3") or themselves ("me"): the id, or the task
/// belongs to nobody State can follow.
fn named_agent(engine: &Engine, me: &str, name: &str) -> Result<String, String> {
    if name == "me" || name == "self" || name == me {
        return Ok(me.to_string());
    }
    engine
        .read(|s| if s.agents.contains_key(name) || is_operator(name) { Some(name.to_string()) } else { s.agents.keys().find(|k| s.agent_label(k) == name).cloned() })
        .ok_or_else(|| format!("no agent {name}: give its id or name from state_overview, or \"me\""))
}

/// The tasks a task waits for: each must exist, or it would wait for nothing, and none may be
/// cancelled or wait for the task itself (`id`), or it would never start.
fn check_deps(s: &State, id: &str, deps: &[String]) -> Result<(), String> {
    if let Some(d) = deps.iter().find(|d| !s.tasks.contains_key(*d)) {
        let mut open: Vec<&Task> = s.tasks.values().filter(|t| !matches!(t.status.as_str(), "done" | "cancelled")).collect();
        open.sort_by_key(|t| std::cmp::Reverse(t.created));
        let some: Vec<String> = open.iter().take(8).map(|t| format!("{} {}", t.id, quote_to(&t.title, 60))).collect();
        return Err(format!("no task {}: deps takes the ids that action=create answered{}", line(d, 60), if some.is_empty() { ". Create that task first".into() } else { format!(", such as {}", some.join(", ")) }));
    }
    if let Some(d) = deps.iter().find(|d| s.tasks[*d].status == "cancelled") {
        return Err(format!("{d} is cancelled: a task that waits for it would never start. Leave it out of deps"));
    }
    let mut todo: Vec<&str> = deps.iter().map(|d| d.as_str()).collect();
    let mut seen = std::collections::BTreeSet::new();
    while let Some(d) = todo.pop() {
        if d == id {
            return Err(format!("{id} would wait for itself through {}", deps.join(", ")));
        }
        if seen.insert(d) {
            todo.extend(s.tasks.get(d).into_iter().flat_map(|t| &t.deps).map(|d| d.as_str()));
        }
    }
    Ok(())
}

/// Which of `deps` are not done yet.
pub(crate) fn undone<'a>(s: &State, deps: &'a [String]) -> Vec<&'a str> {
    deps.iter().filter(|d| s.tasks.get(*d).is_some_and(|x| x.status != "done")).map(|d| d.as_str()).collect()
}

pub fn create(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    only_known(p, &["title", "detail", "assignee", "status", "deps", "resources", "note"])?;
    let title = req(p, "title")?.to_string();
    let assignee = ps(p, "assignee").map(|a| named_agent(engine, &agent, a)).transpose()?;
    let deps = list(p, "deps");
    let blocked = engine.read(|s| check_deps(s, "", &deps).map(|_| !undone(s, &deps).is_empty()))?;
    let status = if blocked { "blocked" } else if assignee.is_some() { "claimed" } else { "open" };
    if let Some(st) = ps(p, "status").filter(|st| *st != status) {
        return Err(format!("this task would be {status}, not {}: nothing was created. Leave 'status' out, then change it with task.update.", quote_to(st, 20)));
    }
    let task = Task {
        id: String::new(),
        title,
        detail: ps(p, "detail").unwrap_or("").to_string(),
        status: status.into(),
        assignee,
        created_by: agent.clone(),
        deps,
        resources: res_list(engine, &agent, p, "resources"),
        created: now_ms(),
        updated: now_ms(),
        note: ps(p, "note").map(|s| s.to_string()),
        notes: vec![],
        left_by: None,
        taken: None,
    };
    let c = engine.commit(&agent, ps(p, "idem").map(|s| s.to_string()), vec![Body::TaskCreated { task }])?;
    Ok(json!({"id": c.first_id("task"), "duplicate": c.duplicate}))
}

fn sorted(s: &State) -> Vec<&Task> {
    let mut ts: Vec<&Task> = s.tasks.values().collect();
    ts.sort_by_key(|t| (t.id.len(), t.id.clone()));
    ts
}

/// Open, with nothing left to wait for: whoever claims it first has it.
fn can_start(s: &State, t: &Task) -> bool {
    t.status == "open" && undone(s, &t.deps).is_empty()
}

/// A task that can be claimed, as an answer names it: whom it is meant for is told, too.
fn offer(s: &State, me: &str, t: &Task) -> Value {
    let mut out = json!({"id": t.id, "title": t.title});
    if let Some(h) = t.holder().filter(|h| *h != me) {
        out["meant_for"] = json!(s.agent_label(h));
    }
    out
}

/// Whether another session works on something the caller might wait for. (A task meant for it that
/// waits for others is not under way: it may wait for the caller's own.)
fn others_work(s: &State, me: &str) -> bool {
    s.tasks.values().any(|t| (t.status == "claimed" || t.status == "blocked" && undone(s, &t.deps).is_empty()) && t.holder().is_some_and(|h| !s.same_family(h, me)))
}

pub fn claim(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let id = req(p, "id")?.to_string();
    let mut why = String::new();
    let mut last = None;
    let ev = engine.commit_if(&agent, |s| {
        let Some(t) = s.tasks.get(&id) else {
            why = format!("no task {id}");
            return vec![];
        };
        // a task marked blocked is anyone's to take up again once nobody holds it
        let free = t.status == "open" || t.status == "blocked" && t.holder().is_none_or(|h| h == agent);
        if !free {
            if t.status == "claimed" {
                engine.metrics.task_races.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            why = match t.holder() {
                Some(h) if h == agent => "is yours already (state_task action=get shows it)".into(),
                h => format!("task is {}{}", t.status, h.map(|a| format!(" by {}", s.agent_label(a))).unwrap_or_default()),
            };
            return vec![];
        }
        let undone = undone(s, &t.deps);
        if !undone.is_empty() {
            why = format!("waiting on {}", undone.join(", "));
            let gone: Vec<&str> = undone.into_iter().filter(|d| s.tasks[*d].status == "cancelled").collect();
            if !gone.is_empty() {
                why += &format!("; {} was cancelled, so it cannot start until its deps are changed (state_task action=update)", gone.join(", "));
            }
            return vec![];
        }
        last = t.left_by.clone();
        vec![Body::TaskChanged { id: id.clone(), status: Some("claimed".into()), assignee: Some(agent.clone()), note: ps(p, "note").map(str::to_string), edit: None, by: agent.clone() }]
    })?;
    if ev.is_empty() {
        // what is free now, so the next claim need not be a guess from an old list
        let open: Vec<Value> = engine.read(|s| sorted(s).into_iter().filter(|t| can_start(s, t)).take(12).map(|t| offer(s, &agent, t)).collect());
        let mut out = json!({"claimed": false, "reason": why});
        if !open.is_empty() {
            out["open"] = json!(open);
        }
        return Ok(out);
    }
    // the task's full text comes with the claim, so the list can stay short
    let mut out = engine.read(|s| s.tasks.get(&id).map(|t| in_full(s, t, 8_000))).unwrap_or_default();
    out["claimed"] = json!(true);
    let files = engine.read(|s| s.tasks.get(&id).map(|t| t.resources.clone())).unwrap_or_default();
    out["about"] = json!(crate::knowledge::about(engine, &agent, &files));
    not_arrived(engine, &agent, &id, last.as_deref(), &mut out);
    Ok(out)
}

/// One task with all that was said about it: `task.get`.
pub fn get(engine: &Engine, p: &Value) -> R {
    let id = req(p, "id")?;
    let mut out = engine.read(|s| {
        let t = s.tasks.get(id).ok_or_else(|| format!("no task {id}"))?;
        let mut out = in_full(s, t, 60_000);
        out["status"] = json!(t.status);
        out["holder"] = json!(t.holder().map(|a| s.agent_label(a)));
        out["created_by"] = json!(s.agent_label(&t.created_by));
        Ok::<Value, String>(out)
    })?;
    if out["status"] != "done" {
        not_arrived(engine, &caller(engine, p).unwrap_or_default(), id, None, &mut out);
    }
    Ok(out)
}

/// What earlier holders did for the task and nobody else has (`stranded`).
pub(crate) fn not_arrived(engine: &Engine, me: &str, id: &str, last: Option<&str>, out: &mut Value) {
    let work = crate::stranded::for_task(engine, me, id, last);
    if !work.is_empty() {
        out["work"] = json!(work);
    }
}

pub fn json_list(engine: &Engine, p: &Value) -> R {
    let st = ps(p, "status");
    let row = |s: &State, t: &Task| {
        let mut v = json!(t);
        v["holder"] = json!(t.holder().map(|a| s.agent_label(a)));
        v
    };
    Ok(engine.read(|s| json!(s.tasks.values().filter(|t| st.is_none_or(|x| t.status == x)).map(|t| row(s, t)).collect::<Vec<_>>())))
}

/// What whoever takes the task needs: its text, the notes left on it, and the notes left on the
/// tasks it comes after, where the agent before this one said what it did.
fn in_full(s: &State, t: &Task, room: usize) -> Value {
    let mut out = json!({"id": t.id, "title": t.title, "detail": t.detail});
    if !t.resources.is_empty() {
        out["resources"] = json!(t.resources);
    }
    if !t.notes.is_empty() {
        out["notes"] = notes(s, t, room);
    }
    let after: Vec<Value> = t
        .deps
        .iter()
        .filter_map(|d| s.tasks.get(d))
        .map(|d| {
            let mut v = json!({"id": d.id, "title": d.title, "status": d.status});
            if !d.notes.is_empty() {
                // a task that joins the work of many gets a little of each
                v["notes"] = notes(s, d, (room / t.deps.len()).clamp(200, 1_500));
            }
            v
        })
        .collect();
    if !after.is_empty() {
        out["after"] = json!(after);
    }
    out
}

/// A task's notes, the oldest first, with who left each. What does not fit in `room` characters is
/// cut from the oldest, and says where the rest is.
fn notes(s: &State, t: &Task, mut room: usize) -> Value {
    let mut out = Vec::new();
    for (i, n) in t.notes.iter().enumerate().rev() {
        let by = if n.is_states() { "State".into() } else { s.agent_label(&n.by) };
        let len = n.text.chars().count();
        let text = if len <= room { n.text.clone() } else { format!("{}… (cut: state_task action=get id={} shows it)", n.text.chars().take(room).collect::<String>(), t.id) };
        out.push(json!({"by": by, "ago_min": (now_ms() - n.ts).max(0) / 60_000, "text": text}));
        room = room.saturating_sub(len);
        if room < 80 && i > 0 {
            out.push(json!({"by": "State", "text": format!("{i} earlier: state_task action=get id={}", t.id)}));
            break;
        }
    }
    out.reverse();
    json!(out)
}

/// The last thing said about a task, for the list: an agent's note before one of State's.
pub fn last_note(s: &State, t: &Task) -> String {
    match t.notes.iter().rev().find(|n| !n.is_states()).or(t.notes.last()) {
        Some(n) if n.is_states() => format!(" — {}", quote_to(&n.text, 110)),
        Some(n) => format!(" — {} left a note: {}", s.agent_label(&n.by), quote_to(&n.text, 110)),
        None => String::new(),
    }
}

/// Whether State holds no task that is about the project `agent` works in. Many projects keep a list
/// of their own, whose ids look the same (`t06` of a TASKS.json).
fn holds_none(s: &State, agent: &str) -> bool {
    let Some(repo) = s.agents.get(agent).and_then(|a| a.repo.as_deref()) else { return s.tasks.is_empty() };
    !s.tasks.values().any(|t| s.concerns(repo, &t.resources, std::iter::once(&t.created_by).chain(&t.assignee)))
}

/// `task.text`. With an `id` that State does not know, in a project whose tasks it does not hold:
/// that this is so, as `none`.
pub fn text(engine: &Engine, p: &Value) -> R {
    let me = caller(engine, p).unwrap_or_default();
    if let Some(id) = ps(p, "id") {
        if engine.read(|s| !s.tasks.contains_key(id) && holds_none(s, &me)) {
            return Ok(json!({"none": true, "text": format!("State holds no tasks for this repository, so {} is probably from a list that the project keeps itself. Nothing need be recorded here, and nothing was.", line(id, 60))}));
        }
    }
    if engine.read(|s| s.tasks.is_empty()) {
        return Ok(json!({"text": "State holds no tasks for this repository. If the project keeps a list of its own, that one counts, and nothing need be recorded here."}));
    }
    let text = list_text(engine, &me);
    // the same list again: say so in one line instead of repeating it into the context, but always
    // what can be claimed. (A task taken and given back leaves the list as it was.)
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    let hash = hasher.finish();
    let now = now_ms();
    {
        let mut live = engine.live.lock().unwrap();
        if !live.listed.get(&me).is_some_and(|(before, at)| *before == hash && now - at < 10 * 60_000) {
            live.listed.insert(me, (hash, now));
            return Ok(json!({"text": text}));
        }
    }
    let next = engine.read(|s| {
        let can: Vec<String> = sorted(s).into_iter().filter(|t| can_start(s, t)).take(8).map(|t| format!("{} {}", t.id, quote(&t.title))).collect();
        if can.is_empty() { nothing_to_claim(s, &me).into() } else { format!("You can claim: {}.", can.join(", ")) }
    });
    Ok(json!({"text": format!("The task list has not changed since you last listed it. {next}")}))
}

fn nothing_to_claim(s: &State, me: &str) -> &'static str {
    if others_work(s, me) {
        "Nothing can be claimed right now: what is left waits on tasks others are doing. To wait for one, call state_task action=list with wait_s (up to 600)."
    } else {
        "Nothing can be claimed, and no other agent holds a task: waiting would not change that."
    }
}

/// For an agent that waits for a task, a lock or the others (the MCP server asks every few seconds):
/// whether a task can be claimed, whether any will without it, and whether it has news to act on,
/// which a waiting agent would otherwise get only when the wait is over. With `landed`, for one that
/// waits for the others: any news at all, their work that came (`landed.rs`), and whether nobody
/// is left to wait for.
pub fn ready(engine: &Engine, p: &Value) -> R {
    let me = caller(engine, p)?;
    crate::sessions::alive(engine, &me);
    let heard = engine.follower.lock().unwrap().as_ref().map(|f| f.delivered.lock().unwrap().clone()).unwrap_or_default();
    let waits = |urgent: bool| engine.read(|s| s.pending_for(&me).iter().any(|n| (n.severity == "high" || !urgent) && !heard.contains(&n.id)));
    let mut answer = engine.read(|s| json!({"claimable": s.tasks.values().any(|t| can_start(s, t)), "others_work": others_work(s, &me)}));
    answer["news"] = json!(waits(true));
    if p["landed"] == true {
        let seen = p["seen"].as_array().map(|_| list(p, "seen"));
        let came = crate::landed::landed(engine, &me, &res_list(engine, &me, p, "resources"), seen.as_deref());
        answer["any_news"] = json!(waits(false));
        answer["landed"] = json!(came.news);
        answer["seen"] = json!(came.seen);
        answer["alone"] = json!(crate::company::alone(engine, &me));
    }
    Ok(answer)
}

/// What `task.update` asks for.
struct Change {
    id: String,
    /// who asks
    agent: String,
    status: Option<String>,
    /// who shall hold it; "": nobody
    assignee: Option<String>,
    note: Option<String>,
    edit: TaskEdit,
}

impl Change {
    fn to(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// It changes what the task says.
    fn edits(&self) -> bool {
        let e = &self.edit;
        e.title.is_some() || e.detail.is_some() || e.deps.is_some() || e.resources.is_some()
    }
}

pub fn update(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let id = req(p, "id")?.to_string();
    let status = ps(p, "status").map(str::to_string);
    if let Some(st) = status.as_ref().filter(|st| !["open", "claimed", "done", "cancelled", "blocked"].contains(&st.as_str())) {
        return Err(format!("bad status {st}"));
    }
    only_known(p, &["id", "title", "detail", "assignee", "status", "deps", "resources", "note"])?;
    // a task put back is held by nobody, or meant for another agent
    let reopens = status.as_deref() == Some("open");
    let assignee = match ps(p, "assignee") {
        None => reopens.then(String::new),
        Some(a) => Some(named_agent(engine, &agent, a)?).map(|a| if a == agent && reopens { String::new() } else { a }),
    };
    let edit = TaskEdit {
        title: ps(p, "title").map(str::to_string),
        detail: ps(p, "detail").map(str::to_string),
        deps: (!p["deps"].is_null()).then(|| list(p, "deps")),
        resources: (!p["resources"].is_null()).then(|| res_list(engine, &agent, p, "resources")),
    };
    let change = Change { id, agent, status, assignee, note: ps(p, "note").map(str::to_string), edit };
    // decided and recorded in one step, so two agents can't both finish or take the task
    let (mut why, mut freed) = (String::new(), 0);
    let ev = engine.commit_if(&change.agent, |s| match changed(engine, s, &change) {
        Ok((task, released, lost)) => {
            freed = released.len();
            std::iter::once(task).chain(released).chain(lost).collect()
        }
        Err(e) => {
            why = e;
            vec![]
        }
    })?;
    if ev.is_empty() {
        return Err(why);
    }
    let mut out = json!({"ok": true});
    if freed > 0 {
        out["locks_released"] = json!(freed);
    }
    // what waited for it: whoever finished it is the first who is free to go on
    if change.to() == Some("done") {
        let next: Vec<Value> = engine.read(|s| sorted(s).into_iter().filter(|t| t.deps.contains(&change.id) && can_start(s, t)).take(12).map(|t| offer(s, &change.agent, t)).collect());
        if !next.is_empty() {
            out["can_start"] = json!(next);
        }
    }
    Ok(out)
}

/// The change as an event, the locks that go with it, and the word to who loses the task by it; or
/// why it may not be (`tasks::allows`).
fn changed(engine: &Engine, s: &State, c: &Change) -> Result<(Body, Vec<Body>, Option<Body>), String> {
    let t = s.tasks.get(&c.id).ok_or_else(|| format!("no task {}", c.id))?;
    let holder = t.holder();
    // claiming without naming anyone claims for the caller, unless someone holds it (an open task is
    // only meant for someone)
    let for_me = c.assignee.is_none() && c.to() == Some("claimed") && (holder.is_none() || t.status == "open");
    let assignee = if for_me { Some(c.agent.clone()) } else { c.assignee.clone() };
    check_deps(s, &c.id, c.edit.deps.as_deref().unwrap_or(&[]))?;
    let waits = undone(s, c.edit.deps.as_ref().unwrap_or(&t.deps));
    let asked = Asked {
        status: &t.status,
        held: holder.is_some() && (t.status == "claimed" || t.status == "blocked"),
        mine: holder.is_some_and(|h| s.same_family(h, &c.agent)),
        created: s.same_family(&t.created_by, &c.agent),
        operator: is_operator(&c.agent),
        ready: waits.is_empty(),
        to: c.to(),
        // what a task says changes by the same rule as who holds it
        names_holder: assignee.is_some() || c.edits(),
        held_after: match &assignee {
            Some(a) => !a.is_empty(),
            None => holder.is_some(),
        },
    };
    if !allows(&asked) {
        if t.status == "done" && c.to() == Some("done") {
            engine.metrics.dup_done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        return Err(refusal(s, t, &asked, &waits));
    }
    // (given to somebody of another session, it is over for its holder)
    let next = assignee.as_deref().filter(|a| holder.is_some_and(|h| !a.is_empty() && !s.same_family(a, h)));
    let ends = match (c.to(), next) {
        (Some(to @ ("done" | "open" | "cancelled")), _) => Some(to.to_string()),
        (_, Some(a)) => Some(format!("given to {}", s.agent_label(a))),
        _ => None,
    };
    let released = match (holder.filter(|_| asked.held), ends) {
        (Some(h), Some(ends)) => locks_of(s, t, h, c, &ends),
        _ => vec![],
    };
    let lost = holder.filter(|h| asked.held && assignee.as_deref().is_some_and(|a| a != *h)).and_then(|h| lost(s, t, h, assignee.as_deref().unwrap_or_default(), c));
    // new dependencies decide whether a task nobody works on can start
    let status = c.status.clone().or_else(|| match t.status.as_str() {
        "open" if c.edit.deps.is_some() && !waits.is_empty() => Some("blocked".to_string()),
        "blocked" if c.edit.deps.is_some() && waits.is_empty() && !undone(s, &t.deps).is_empty() => Some("open".to_string()),
        _ => None,
    });
    let task = Body::TaskChanged { id: c.id.clone(), status, assignee, note: c.note.clone(), edit: c.edits().then(|| c.edit.clone()), by: c.agent.clone() };
    Ok((task, released, lost))
}

/// To the holder whose task another agent or the human gives to somebody else or puts back: once
/// that is done, the task no longer says who had it.
fn lost(s: &State, t: &Task, holder: &str, to: &str, c: &Change) -> Option<Body> {
    if s.same_family(holder, &c.agent) || !live(s, holder) {
        return None;
    }
    let what = if to.is_empty() { "put it back on the list, for anyone to take".to_string() } else if s.same_family(to, &c.agent) { "took it over".into() } else { format!("gave it to {}", s.agent_label(to)) };
    // (what is shown as the human's holds nobody else's words)
    let title = if is_operator(&c.agent) { String::new() } else { format!(" {}", quote(&t.title)) };
    let note = c.note.as_ref().map(|n| format!(": {}", quote(n))).unwrap_or_default();
    let text = format!("Task {}{title} is not yours any more: {} {what}{note}. What you did on it so far is worth a note there (state_task action=update).", t.id, s.agent_label(&c.agent));
    Some(said(&c.agent, notify(holder, "task_lost", "high", text, vec![t.id.clone()], format!("task-lost:{}", t.id))))
}

/// Why `tasks::allows` said no, and what the caller can do.
fn refusal(s: &State, t: &Task, asked: &Asked, waits: &[&str]) -> String {
    let id = &t.id;
    let holder = t.holder().map(|a| s.agent_label(a)).unwrap_or_else(|| "someone".into());
    if t.status == "done" && asked.to == Some("done") {
        // two agents did the same work: say so
        format!("{id} is already done (by {holder}). Check that your change does not duplicate theirs before you push it.")
    } else if t.status == "done" {
        format!("{id} is done: a done task stays done. Create a new task for what is left.")
    } else if asked.held && !asked.mine && !asked.created && !asked.operator {
        format!("{id} is held by {holder}: only it, {}, the human or the supervisor can end it, change it or give it to someone else. You can add a note.", s.agent_label(&t.created_by))
    } else if !asked.held_after {
        "a claimed task needs someone to hold it: give assignee \"me\" or an agent id".into()
    } else {
        format!("{id} is waiting on {}", waits.join(", "))
    }
}

/// A task that ends, or is given to another session, takes its holder's locks with it, unless the
/// holder has another one: they were for this work, and carried into the agent's next task they keep others out of files it no longer
/// needs. A subagent holds its locks in its session's name: with its task go those it asked for, not
/// what its lead or another subagent holds.
fn locks_of(s: &State, task: &Task, holder: &str, c: &Change, ends: &str) -> Vec<Body> {
    let works_on = |t: &Task| t.id != task.id && t.status == "claimed" && t.assignee.as_ref().is_some_and(|a| s.same_family(a, holder));
    if is_operator(holder) || s.tasks.values().any(works_on) {
        return vec![];
    }
    let sub = s.agents.get(holder).is_some_and(|a| a.is_subagent());
    let its = |l: &&Claim| l.lease_ms > 0 && s.same_family(&l.agent, holder) && (!sub || l.asker.as_deref() == Some(holder));
    s.claims.values().filter(its).map(|l| Body::ClaimReleased { id: l.id.clone(), by: c.agent.clone(), reason: format!("task {} {ends}", task.id), resource: l.resource.clone() }).collect()
}

/// The task list as an agent needs it: what it can take now, what waits on what, who has what;
/// one line each, done tasks counted. (The JSON list stays for the dashboard and scripts.)
pub fn list_text(engine: &Engine, agent: &str) -> String {
    engine.read(|s| {
        let mut can = vec![];
        let mut waits = vec![];
        let mut stuck = vec![];
        let mut taken = vec![];
        let mut told = std::collections::HashSet::new();
        let mut mine = vec![];
        let mut done = 0;
        for t in sorted(s) {
            let task = format!("- {} {}", t.id, quote(&t.title));
            let after = undone(s, &t.deps);
            let after = if after.is_empty() { String::new() } else { format!(" (after {})", after.join(", ")) };
            let whose = t.holder().filter(|h| *h != agent).map(|a| s.agent_label(a));
            match t.status.as_str() {
                "done" | "cancelled" => done += 1,
                "claimed" | "blocked" if t.holder() == Some(agent) => {
                    // what another left on it, or handed over with it; its own notes it knows
                    let note = if t.notes.iter().rev().find(|n| !n.is_states()).is_some_and(|n| n.by != agent) { last_note(s, t) } else { String::new() };
                    let mark = if t.status == "blocked" { format!(" [blocked]{after}") } else { String::new() };
                    mine.push(format!("{task}{mark}{note}"))
                }
                // work under way elsewhere is what your own change may have to fit: say what it is
                // (once: a text that many tasks share says nothing about each)
                "claimed" => {
                    let what = t.detail.split(" Files:").next().unwrap_or("").trim();
                    let what = if what.is_empty() || what == t.title || !told.insert(what) { String::new() } else { format!(": {}", quote_to(what, 110)) };
                    taken.push(format!("{task} → {}{what}{}", whose.unwrap_or_default(), last_note(s, t)))
                }
                _ if !after.is_empty() => waits.push(task + &after),
                "blocked" => stuck.push(format!("{task}{}{}", whose.map(|w| format!(" → {w}")).unwrap_or_default(), last_note(s, t))),
                _ => can.push(format!("{task}{}{}", whose.map(|w| format!(" (meant for {w})")).unwrap_or_default(), last_note(s, t))),
            }
        }
        let block = |title: &str, v: &Vec<String>, max: usize| -> Option<String> {
            if v.is_empty() {
                return None;
            }
            let more = if v.len() > max { format!("\n- … and {} more", v.len() - max) } else { String::new() };
            Some(format!("{title} ({}):\n{}{more}", v.len(), v[..v.len().min(max)].join("\n")))
        };
        let mut out: Vec<String> = [block("Yours", &mine, 20), block("Open, can be claimed now", &can, 20), block("Waiting on other tasks", &waits, 10), block("Marked blocked; one nobody holds can be claimed by whoever gets past what blocks it", &stuck, 10), block("Taken by others", &taken, 12)].into_iter().flatten().collect();
        out.push(format!("Done: {done}. Claim one with state_task action=claim id=…; the claim answers its full description."));
        if can.is_empty() && !(waits.is_empty() && taken.is_empty() && stuck.is_empty() && mine.is_empty()) {
            out.push(nothing_to_claim(s, agent).into());
        }
        out.join("\n")
    })
}
