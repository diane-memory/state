//! The shared task list: `task.*`. Who may change a task is decided in `tasks` (proved); here is
//! what a task says, and what the next agent to take it is told.

use crate::model::*;
use crate::rpc::{caller, list, ps, req, res_list, R};
use crate::engine::Engine;
use crate::words::{quote, quote_to};
use serde_json::{json, Value};
use std::sync::Arc;

pub fn create(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let deps = list(p, "deps");
    let blocked = engine.read(|s| deps.iter().any(|d| s.tasks.get(d).map(|t| t.status != "done").unwrap_or(false)));
    let task = Task {
        id: String::new(),
        title: req(p, "title")?.to_string(),
        detail: ps(p, "detail").unwrap_or("").to_string(),
        status: if blocked { "blocked".into() } else if ps(p, "assignee").is_some() { "claimed".into() } else { "open".into() },
        assignee: ps(p, "assignee").map(|s| s.to_string()),
        created_by: agent.clone(),
        deps,
        resources: res_list(engine, &agent, p, "resources"),
        created: now_ms(),
        updated: now_ms(),
        note: ps(p, "note").map(|s| s.to_string()),
        notes: vec![],
    };
    let c = engine.commit(&agent, ps(p, "idem").map(|s| s.to_string()), vec![Body::TaskCreated { task }])?;
    Ok(json!({"id": c.first_id("task"), "duplicate": c.duplicate}))
}

pub fn claim(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let id = req(p, "id")?.to_string();
    let mut why = String::new();
    let ev = engine.commit_if(&agent, |s| {
        let Some(t) = s.tasks.get(&id) else {
            why = format!("no task {id}");
            return vec![];
        };
        if t.status != "open" {
            if t.status == "claimed" {
                engine.metrics.task_races.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            why = format!("task is {}{}", t.status, t.assignee.as_ref().map(|a| format!(" by {}", s.agent_label(a))).unwrap_or_default());
            return vec![];
        }
        let undone: Vec<&String> = t.deps.iter().filter(|d| s.tasks.get(*d).map(|x| x.status != "done").unwrap_or(false)).collect();
        if !undone.is_empty() {
            why = format!("waiting on {}", undone.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "));
            return vec![];
        }
        vec![Body::TaskChanged { id: id.clone(), status: Some("claimed".into()), assignee: Some(agent.clone()), note: None, by: agent.clone() }]
    })?;
    if ev.is_empty() {
        return Ok(json!({"claimed": false, "reason": why}));
    }
    // the task's full text comes with the claim, so the list can stay short
    let mut out = engine.read(|s| s.tasks.get(&id).map(|t| in_full(s, t, 8_000))).unwrap_or_default();
    out["claimed"] = json!(true);
    Ok(out)
}

/// One task with all that was said about it: `task.get`.
pub fn get(engine: &Engine, p: &Value) -> R {
    let id = req(p, "id")?;
    engine.read(|s| {
        let t = s.tasks.get(id).ok_or_else(|| format!("no task {id}"))?;
        let mut out = in_full(s, t, 60_000);
        out["status"] = json!(t.status);
        out["holder"] = json!(t.holder().map(|a| s.agent_label(a)));
        out["created_by"] = json!(s.agent_label(&t.created_by));
        Ok(out)
    })
}

pub fn json_list(engine: &Engine, p: &Value) -> R {
    let st = ps(p, "status");
    Ok(engine.read(|s| json!(s.tasks.values().filter(|t| st.map(|x| t.status == x).unwrap_or(true)).collect::<Vec<_>>())))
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
                v["notes"] = notes(s, d, 1_500);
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
fn last_note(s: &State, t: &Task) -> String {
    match t.notes.iter().rev().find(|n| !n.is_states()).or(t.notes.last()) {
        Some(n) if n.is_states() => format!(" — {}", quote_to(&n.text, 110)),
        Some(n) => format!(" — {} left a note: {}", s.agent_label(&n.by), quote_to(&n.text, 110)),
        None => String::new(),
    }
}

pub fn text(engine: &Engine, p: &Value) -> R {
    let me = caller(engine, p).unwrap_or_default();
    let text = list_text(engine, &me);
    // the same list again: say so in one line instead of repeating it into the context
    let h = { use std::hash::{Hash, Hasher}; let mut x = std::collections::hash_map::DefaultHasher::new(); text.hash(&mut x); x.finish() };
    let now = now_ms();
    let mut live = engine.live.lock().unwrap();
    let same = live.listed.get(&me).map(|(lh, at)| *lh == h && now - at < 10 * 60_000).unwrap_or(false);
    if same {
        return Ok(json!({"text": "The task list has not changed since you last listed it: same open tasks, same owners. To wait for a change, list again with wait_s."}));
    }
    live.listed.insert(me.clone(), (h, now));
    Ok(json!({"text": text}))
}

pub fn update(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let id = req(p, "id")?.to_string();
    let status = ps(p, "status").map(|s| s.to_string());
    if let Some(st) = &status {
        if !["open", "claimed", "done", "cancelled", "blocked"].contains(&st.as_str()) {
            return Err(format!("bad status {st}"));
        }
    }
    // agents name each other by label ("claude · r3") or themselves ("me"): store the id,
    // or the task belongs to nobody State can follow
    let named = match ps(p, "assignee") {
        _ if status.as_deref() == Some("open") => Some(String::new()),
        None => None,
        Some("") => Some(String::new()),
        Some("me" | "self") => Some(agent.clone()),
        Some(a) => Some(engine.read(|s| if s.agents.contains_key(a) || crate::reactor::is_operator(a) { Some(a.to_string()) } else { s.agents.keys().find(|k| s.agent_label(k) == a).cloned() }).ok_or_else(|| format!("no agent {a}: give its id or name from state_overview, or \"me\""))?),
    };
    // decided and recorded in one step, so two agents can't both finish or take the task
    let (mut why, mut freed) = (String::new(), 0);
    let ev = engine.commit_if(&agent, |s| {
        let Some(t) = s.tasks.get(&id) else {
            why = format!("no task {id}");
            return vec![];
        };
        let holder = t.assignee.clone().filter(|a| !a.is_empty());
        // claiming without naming anyone claims for the caller, unless someone holds it
        let assignee = match &named {
            None if status.as_deref() == Some("claimed") && holder.is_none() => Some(agent.clone()),
            n => n.clone(),
        };
        let asked = crate::tasks::Asked {
            status: &t.status,
            held: holder.is_some() && (t.status == "claimed" || t.status == "blocked"),
            mine: holder.as_ref().map(|h| s.same_family(h, &agent)).unwrap_or(false),
            created: s.same_family(&t.created_by, &agent),
            operator: crate::reactor::is_operator(&agent),
            ready: t.deps.iter().all(|d| s.tasks.get(d).map(|x| x.status == "done").unwrap_or(true)),
            to: status.as_deref(),
            names_holder: assignee.is_some(),
            held_after: match &assignee {
                Some(a) => !a.is_empty(),
                None => holder.is_some(),
            },
        };
        if !crate::tasks::allows(&asked) {
            let label = |a: &Option<String>| a.as_ref().map(|a| s.agent_label(a)).unwrap_or_else(|| "someone".into());
            why = if t.status == "done" && status.as_deref() == Some("done") {
                // a second "done" means two agents did the same work: say so
                engine.metrics.dup_done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                format!("{id} is already done (by {}). Check that your change does not duplicate theirs before you push it.", label(&holder))
            } else if t.status == "done" {
                format!("{id} is done: a done task stays done. Create a new task for what is left.")
            } else if asked.held && !asked.mine && !asked.created && !asked.operator {
                format!("{id} is held by {}: only it, {}, the human or the supervisor can end it or give it to someone else. You can add a note.", label(&holder), s.agent_label(&t.created_by))
            } else if !asked.held_after {
                format!("a claimed task needs someone to hold it: give assignee \"me\" or an agent id")
            } else {
                let undone: Vec<&str> = t.deps.iter().filter(|d| s.tasks.get(*d).map(|x| x.status != "done").unwrap_or(false)).map(|d| d.as_str()).collect();
                format!("{id} is waiting on {}", undone.join(", "))
            };
            return vec![];
        }
        // a task that ends takes its locks with it: they were for this work, and carried
        // into the agent's next task they keep others out of files it no longer needs
        let ending = matches!(status.as_deref(), Some("done" | "open" | "cancelled"));
        let release: Vec<Body> = match holder.as_ref().filter(|_| ending) {
            Some(holder) if !crate::reactor::is_operator(holder) && !s.tasks.values().any(|x| x.id != id && x.status == "claimed" && x.assignee.as_ref().map(|a| s.same_family(a, holder)).unwrap_or(false)) => {
                s.claims.values().filter(|c| c.lease_ms > 0 && s.same_family(&c.agent, holder)).map(|c| Body::ClaimReleased { id: c.id.clone(), by: c.agent.clone(), reason: format!("task {id} {}", status.clone().unwrap_or_default()), resource: c.resource.clone() }).collect()
            }
            _ => vec![],
        };
        freed = release.len();
        let mut bodies = vec![Body::TaskChanged { id: id.clone(), status: status.clone(), assignee, note: ps(p, "note").map(|s| s.to_string()), by: agent.clone() }];
        bodies.extend(release);
        bodies
    })?;
    if ev.is_empty() {
        return Err(why);
    }
    Ok(if freed > 0 { json!({"ok": true, "locks_released": freed}) } else { json!({"ok": true}) })
}

/// The task list as an agent needs it: what it can take now, what waits on what, who has what;
/// one line each, done tasks counted. (The JSON list stays for the dashboard and scripts.)
pub fn list_text(engine: &Engine, agent: &str) -> String {
    engine.read(|s| {
        let mut ts: Vec<&Task> = s.tasks.values().collect();
        ts.sort_by_key(|t| (t.id.len(), t.id.clone()));
        let undone = |t: &Task| -> Vec<String> { t.deps.iter().filter(|d| s.tasks.get(*d).map(|x| x.status != "done").unwrap_or(false)).cloned().collect() };
        let mut can = vec![];
        let mut waits = vec![];
        let mut taken = vec![];
        let mut mine = vec![];
        let mut done = 0;
        for t in ts {
            match t.status.as_str() {
                "done" | "cancelled" => done += 1,
                "claimed" if t.assignee.as_deref() == Some(agent) => mine.push(format!("- {} {}", t.id, quote(&t.title))),
                // work under way elsewhere is what your own change may have to fit: say what it is
                "claimed" => {
                    let what = t.detail.split(" Files:").next().unwrap_or("").trim();
                    let what = if what.is_empty() || what == t.title { String::new() } else { format!(": {}", quote_to(what, 110)) };
                    taken.push(format!("- {} {} → {}{what}", t.id, quote(&t.title), t.assignee.as_deref().map(|a| s.agent_label(a)).unwrap_or_default()))
                }
                _ => {
                    let u = undone(t);
                    if u.is_empty() { can.push(format!("- {} {}{}", t.id, quote(&t.title), last_note(s, t))) } else { waits.push(format!("- {} {} (after {})", t.id, quote(&t.title), u.join(", "))) }
                }
            }
        }
        let block = |title: &str, v: &Vec<String>, max: usize| -> Option<String> {
            if v.is_empty() {
                return None;
            }
            let more = if v.len() > max { format!("\n- … and {} more", v.len() - max) } else { String::new() };
            Some(format!("{title} ({}):\n{}{more}", v.len(), v[..v.len().min(max)].join("\n")))
        };
        let mut out: Vec<String> = [block("Yours", &mine, 20), block("Open, can be claimed now", &can, 20), block("Waiting on other tasks", &waits, 10), block("Taken by others", &taken, 12)].into_iter().flatten().collect();
        out.push(format!("Done: {done}. Claim one with state_task action=claim id=…; the claim answers its full description."));
        if can.is_empty() && !(waits.is_empty() && taken.is_empty()) {
            out.push("Nothing can be claimed right now: what is left waits on tasks others are doing. To wait for one, call state_task action=list with wait_s (up to 600).".into());
        }
        out.join("\n")
    })
}
