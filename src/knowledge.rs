//! Decisions and notes as agents use them: recording one, finding them again, and hearing of
//! those the others wrote. What makes two of them the same, and the search, are in `memory.rs`.

use crate::callers::caller;
use crate::engine::{bare, Engine};
use crate::memory;
use crate::model::*;
use crate::params::{list, ps, req, res_list, R};
use crate::reactor::{clip, colleagues, is_operator};
use crate::words::quote;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

/// Why an agent may not change a decision: the same answer whichever way it tried.
pub fn only_the_human(id: &str) -> String {
    format!("{id} is a decision: only the human changes decisions. Ask them with state_tell (to: \"human\"), saying which decision and why.")
}

pub fn decide(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let old = match ps(p, "supersedes") {
        Some(x) => Some(engine.read(|s| s.decisions.get(x).cloned()).ok_or_else(|| format!("no decision {x}"))?),
        None => None,
    };
    if let Some(o) = old.as_ref().filter(|o| is_operator(&o.by) && !is_operator(&agent)) {
        return Err(only_the_human(&o.id).replace("is a decision", "is your human's decision"));
    }
    let title = req(p, "title")?.to_string();
    let topic = ps(p, "topic").map(|s| s.trim().to_lowercase());
    let choice = ps(p, "choice").map(|s| s.to_string());
    let scope = res_list(engine, &agent, p, "scope");
    // what replaces a decision is about the same topic, or its disagreements would go unnoticed
    let inherited = topic.clone().or_else(|| old.as_ref().and_then(|o| o.topic.clone()));
    let d = Decision {
        id: String::new(),
        title: title.clone(),
        rationale: ps(p, "rationale").unwrap_or("").to_string(),
        topic: inherited,
        choice: choice.clone().or_else(|| old.as_ref().filter(|o| memory::same(&o.title, &title)).and_then(|o| o.choice.clone())),
        scope: scope.clone(),
        evidence: list(p, "evidence"),
        status: "active".into(),
        supersedes: old.as_ref().map(|o| o.id.clone()),
        by: agent.clone(),
        created: now_ms(),
        history: vec![],
    };
    // the same decision recorded twice (e.g. by the slow path and by the agent) is one decision;
    // with another topic, choice or scope it says something the first one does not. Another
    // project's is not this one's, and an agent's does not stand in for the human's.
    let says = |s: &State, d: &Decision| {
        memory::same(&d.title, &title)
            && (topic.is_none() || d.topic == topic)
            && choice.as_ref().is_none_or(|c| d.choice.as_ref().is_some_and(|o| memory::same(o, c)))
            && scope.iter().all(|r| d.scope.contains(r))
            && (is_operator(&d.by) || !is_operator(&agent))
            && (!scope.is_empty() || colleagues(s, &d.by, &agent))
    };
    // or the same in other words (one that names no files has no other scope, as above)
    let separate = p["separate"] == true;
    let no_more = |s: &State, o: &Decision| {
        !separate && crate::agree::one_topic(o.topic.as_deref().unwrap_or(""), topic.as_deref().unwrap_or("")) && crate::agree::says_no_more(&o.statement(), &d.statement()) && (o.scope.is_empty() || scope.iter().all(|r| o.scope.contains(r)))
            && (is_operator(&o.by) || !is_operator(&agent)) && colleagues(s, &o.by, &agent)
    };
    // what the human said is no agent's decision: those whom it concerns had it from State
    if old.is_none() && !separate && !is_operator(&agent) {
        let idx = engine.index.read().unwrap();
        if engine.read(|s| crate::reactor::all_heard_it(s, &idx, &d)) {
            return Ok(json!({"id": null, "duplicate": true, "said": "human"}));
        }
    }
    let mut standing = None;
    let mut first = None;
    // looked up and recorded in one step: several agents may say it at the same moment
    let events = engine.commit_if(&agent, |s| {
        let others = || s.decisions.values().filter(|d| d.status == "active" && old.as_ref().is_none_or(|o| o.id != d.id));
        let exact = others().find(|d| says(s, d));
        let found = exact.or_else(|| others().find(|o| no_more(s, o)));
        standing = found.map(|d| d.id.clone());
        first = found.filter(|_| exact.is_none()).map(|o| json!({"title": o.title, "choice": o.choice, "by": if is_operator(&o.by) { "your human".into() } else { s.agent_label(&o.by) }}));
        // whoever else says it confirms it, once
        let confirms = found.filter(|o| !is_operator(&agent) && !s.same_family(&o.by, &agent) && !o.confirmed_by().any(|a| a == agent));
        let mut out: Vec<Body> = confirms.map(|o| Body::DecisionStatus { id: o.id.clone(), status: "active".into(), by: Some(agent.clone()) }).into_iter().collect();
        match (&standing, &old) {
            (None, _) => out.push(Body::DecisionRecorded { decision: d.clone() }),
            // the winner of a disagreement, recorded before: it stands, and the other one goes
            (Some(id), Some(o)) if o.status == "active" => out.push(Body::DecisionStatus { id: o.id.clone(), status: "superseded".into(), by: Some(id.clone()) }),
            _ => {}
        }
        out
    })?;
    if let Some(id) = standing {
        crate::delivery::said_already(engine, &agent, &id);
        let mut v = json!({"id": id, "duplicate": true});
        if let Some(o) = old {
            v["superseded"] = json!(o.id);
        }
        if let Some(first) = first {
            v["first"] = first;
        }
        return Ok(v);
    }
    let (mut id, mut conflicts) = (None, Vec::new());
    for e in events {
        match e.body {
            Body::DecisionRecorded { decision } => id = id.or(Some(decision.id)),
            Body::ConflictOpened { conflict } => conflicts.push(format!("{} {}", conflict.id, conflict.title)),
            _ => {}
        }
    }
    Ok(json!({"id": id, "conflicts": conflicts}))
}

/// The status a call asks for: one of `all`.
fn status(p: &Value, all: &[&str], why: &str) -> Result<String, String> {
    let status = req(p, "status")?;
    if !all.contains(&status) {
        return Err(format!("status must be {}{why}", all.join("|")));
    }
    Ok(status.to_string())
}

/// `decision.status`
pub fn set_decision_status(engine: &Engine, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let id = req(p, "id")?.to_string();
    let status = status(p, &["active", "superseded", "revoked", "rejected"], "")?;
    if !engine.read(|s| s.decisions.contains_key(&id)) {
        return Err(format!("no decision {id}"));
    }
    engine.commit(&agent, None, vec![Body::DecisionStatus { id, status, by: Some(agent.clone()) }])?;
    Ok(json!({"ok": true}))
}

/// `memory.status`
pub fn set_note_status(engine: &Engine, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let id = req(p, "id")?.to_string();
    let status = status(p, &["active", "stale", "invalid", "archived"], " (active restores an archived note)")?;
    // verifying a note re-anchors it to the current contract of its resources
    let anchors = if status == "active" {
        let m = engine.read(|s| s.memories.get(&id).cloned()).ok_or(format!("no memory {id}"))?;
        Some(m.anchors.iter().map(|a| anchor_now(engine, &agent, &a.resource)).collect())
    } else {
        None
    };
    // (why a note changed is State's text everywhere else, so here it says whose words it holds)
    let reason = ps(p, "reason").map(|r| format!("{}: {}", engine.read(|s| s.agent_label(&agent)), quote(r))).unwrap_or("manual".into());
    engine.commit(&agent, None, vec![Body::MemoryStatus { id, status, reason, anchors }])?;
    Ok(json!({"ok": true}))
}

fn anchor_now(engine: &Engine, agent: &str, res: &str) -> Anchor {
    // a caller met in this call is registered with its step: its worktree is in the staged events
    let wt = engine.read(|s| s.agents.get(agent).map(|a| a.worktree.clone())).or_else(|| engine.staged_place(agent).map(|(_, wt)| wt)).flatten();
    // the note must record the contract it was written against, so index the worktree first
    if let Some(info) = wt.as_deref().and_then(|w| engine.git_info(w)) {
        let missed = crate::observe::index_worktree(engine, &info);
        if !missed.is_empty() {
            let _ = engine.commit("git", None, missed);
        }
    }
    let idx = engine.index.read().unwrap();
    let f = wt.as_deref().and_then(|w| idx.get(res, w)).or_else(|| idx.files.get(res).and_then(|m| m.values().next()).map(|v| &**v));
    Anchor { resource: res.to_string(), contract: f.and_then(|f| f.contract.clone()), hash: f.map(|f| f.hash.clone()) }
}

pub fn remember(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let (whole, body) = (req(p, "title")?.trim(), ps(p, "body").unwrap_or(""));
    let title = clip(whole, 120);
    // a fact often stands in the title alone, and what matters at its end: the text keeps all of it
    let body = clip(if whole.chars().count() <= 120 { body.to_string() } else { format!("{whole}\n{body}") }.trim(), 1200);
    let anchors: Vec<Anchor> = res_list(engine, &agent, p, "anchors").iter().map(|r| anchor_now(engine, &agent, r)).collect();
    let m = Memory {
        id: String::new(),
        fingerprint: memory::fingerprint(&title, &body),
        title: title.clone(),
        body: body.clone(),
        keywords: list(p, "keywords"),
        // `kind` here is deprecated (spec M-MEM-2): it also names the caller's kind
        kind: ps(p, "note_kind").or_else(|| ps(p, "kind")).unwrap_or("fact").to_string(),
        anchors: anchors.clone(),
        derived_from: list(p, "derived_from"),
        status: "active".into(),
        status_reason: None,
        provenance: vec![agent.clone()],
        confirmations: 0,
        importance: p["importance"].as_u64().unwrap_or(3).min(5) as u8,
        created: now_ms(),
        updated: now_ms(),
    };
    let mut known = None;
    // what the first note says and whose it is, where this one says the same in other words
    let mut first = None;
    let separate = p["separate"] == true;
    // (as with decisions: several may find out the same thing at the same moment)
    let events = engine.commit_if(&agent, |s| {
        let live = || s.memories.values().filter(|m| m.live());
        known = memory::find_duplicate(live(), &title, &body).map(|m| m.id.clone());
        if known.is_none() && !separate {
            let also = names_of(s, &agent);
            let same = crate::noted::said_before(live().filter(|m| m.provenance.first().is_some_and(|by| colleagues(s, by, &agent))), &title, &body, &also);
            known = same.map(|m| m.id.clone());
            first = same.map(|m| json!({"title": m.title, "body": m.body, "by": m.provenance.first().map(|a| s.agent_label(a))}));
        }
        vec![match &known {
            Some(id) => Body::MemoryConfirmed { id: id.clone(), agent: agent.clone(), anchors },
            None => Body::MemoryStored { memory: m },
        }]
    })?;
    let merged = known.is_some();
    if let Some(id) = &known {
        crate::delivery::said_already(engine, &agent, id);
    }
    let stored = events.into_iter().find_map(|e| if let Body::MemoryStored { memory } = e.body { Some(memory.id) } else { None });
    let mut v = json!({"id": known.or(stored), "merged": merged});
    if let Some(first) = first {
        v["first"] = first;
    }
    Ok(v)
}

/// The words an agent calls itself by: its branch, and those of its name.
fn names_of(s: &State, agent: &str) -> Vec<String> {
    let a = s.agents.get(agent);
    let name = a.map(|a| a.name.split([' ', '·', '-', '/']).map(str::to_string).collect::<Vec<_>>()).unwrap_or_default();
    a.and_then(|a| a.branch.clone()).into_iter().chain(name).filter(|w| w.len() > 1).collect()
}

/// What a session was shown of the team's knowledge, so that it is not shown it again. In memory
/// only: after a restart it may hear something twice.
#[derive(Default)]
pub struct Knows {
    /// id -> when it was answered in full
    full: HashMap<String, Ms>,
    /// the newest note it has heard of (ids count up: two notes may have one time)
    upto: Option<(usize, String)>,
}

/// How long an agent is taken to remember what it read (its context may be summarized since).
const REMEMBERS_MS: Ms = 30 * 60_000;

/// The agent's context starts anew (a new, cleared or summarized session): what it was shown is gone.
pub fn forget(engine: &Engine, agent: &str) {
    if let Some(k) = engine.live.lock().unwrap().knows.get_mut(agent) {
        k.full.clear();
    }
    crate::known::forget(engine, agent);
}

/// The agent was just shown the decision or note `id`.
pub fn shown(engine: &Engine, agent: &str, id: &str) {
    knows(engine, agent, |k| k.full.insert(id.to_string(), now_ms()));
}

/// Whether it was, lately.
pub fn was_shown(engine: &Engine, agent: &str, id: &str) -> bool {
    knows(engine, agent, |k| k.full.get(id).is_some_and(|t| now_ms() - t < REMEMBERS_MS))
}

fn knows<T>(engine: &Engine, agent: &str, f: impl FnOnce(&mut Knows) -> T) -> T {
    let mut live = engine.live.lock().unwrap();
    if live.knows.len() > 4_000 && !live.knows.contains_key(agent) {
        live.knows.clear();
    }
    f(live.knows.entry(agent.to_string()).or_default())
}

/// The decisions that govern `files` and the notes about them, one line each: an agent that says
/// where it will work follows them only if it hears of them, and they were news when they were
/// made, perhaps before it was here. Only what others wrote and what it was not shown lately.
pub fn about(engine: &Engine, agent: &str, files: &[String]) -> Vec<String> {
    let now = now_ms();
    let shown: HashMap<String, Ms> = knows(engine, agent, |k| k.full.clone());
    let news = |id: &str| !shown.get(id).is_some_and(|t| now - t < REMEMBERS_MS);
    let touches = |r: &str| files.iter().any(|f| patterns_overlap(r, f));
    let found: Vec<(String, String)> = engine.read(|s| {
        let others = |by: &str| !s.same_family(by, agent);
        let mut ds: Vec<&Decision> = s.decisions.values().filter(|d| d.status == "active" && news(&d.id) && others(&d.by) && d.scope.iter().any(|r| touches(r))).collect();
        ds.sort_by_key(|d| (!is_operator(&d.by), std::cmp::Reverse(d.created)));
        let mut ms: Vec<&Memory> = s.memories.values().filter(|m| m.live() && news(&m.id) && m.provenance.iter().any(|a| others(a)) && m.anchors.iter().any(|a| touches(&a.resource))).collect();
        ms.sort_by(|a, b| memory::prior(b, now).partial_cmp(&memory::prior(a, now)).unwrap_or(std::cmp::Ordering::Equal));
        let why = |t: &str| if t.trim().is_empty() { String::new() } else { format!(": {}", quote(t)) };
        let ds = ds.into_iter().map(|d| (d.id.clone(), format!("decision {} by {}: {}{}", d.id, if is_operator(&d.by) { "your human".into() } else { s.agent_label(&d.by) }, quote(&d.title), why(&d.rationale).replacen(": ", ", because ", 1))));
        let ms = ms.into_iter().map(|m| (m.id.clone(), format!("note {}{}: {}{}", m.id, if m.status == "stale" { " (STALE: verify)" } else { "" }, quote(&m.title), why(&m.body))));
        ds.chain(ms).collect()
    });
    const ROWS: usize = 7;
    knows(engine, agent, |k| k.full.extend(found.iter().take(ROWS).map(|(id, _)| (id.clone(), now))));
    let more = found.len().saturating_sub(ROWS);
    found.into_iter().take(ROWS).map(|(_, line)| line).chain((more > 0).then(|| format!("… and {more} more (state_recall finds them)"))).collect()
}

/// Search notes and decisions. A query that is an id answers that one; an empty one or `*`, the
/// latest. With `brief`, what the caller got in full a while ago comes as a title.
pub fn recall(engine: &Arc<Engine>, p: &Value) -> R {
    let q = ps(p, "query").unwrap_or("").trim();
    let limit = p["limit"].as_u64().unwrap_or(8) as usize;
    let all = p["all"] == true;
    let brief = p["brief"] == true;
    let me = if brief { caller(engine, p).ok() } else { None };
    let now = now_ms();
    let shown: HashMap<String, Ms> = me.as_ref().map(|a| knows(engine, a, |k| k.full.clone())).unwrap_or_default();
    let seen = |id: &str| id != q && shown.get(id).is_some_and(|t| now - t < REMEMBERS_MS);
    let answer = engine.read(|s| {
        let label = |a: &String| s.agent_label(a);
        let note = |m: &Memory, score: f64| {
            let mut v = json!({"id": m.id, "title": m.title, "status": m.status, "why_stale": m.status_reason, "score": (score * 100.0).round() / 100.0, "by": m.provenance, "by_names": m.provenance.iter().map(label).collect::<Vec<_>>(), "anchors": m.anchors.iter().map(|a| bare(&a.resource)).collect::<Vec<_>>()});
            if seen(&m.id) { v["seen"] = json!(true) } else { v["body"] = json!(m.body) }
            v
        };
        let decision = |d: &Decision| {
            let mut v = json!({"id": d.id, "title": d.title, "status": d.status, "by": d.by, "by_name": label(&d.by)});
            if seen(&d.id) {
                v["seen"] = json!(true);
            } else {
                v["rationale"] = json!(d.rationale);
                v["topic"] = json!(d.topic);
                v["choice"] = json!(d.choice);
                v["scope"] = json!(d.scope.iter().map(|r| bare(r)).collect::<Vec<_>>());
            }
            v
        };
        // an id that was named in the news or the overview answers that very item, whatever its status
        let (named_m, named_d) = (s.memories.get(q), s.decisions.get(q));
        if named_m.is_some() || named_d.is_some() {
            return json!({"memories": named_m.iter().map(|m| note(m, 1.0)).collect::<Vec<_>>(), "decisions": named_d.iter().map(|d| decision(d)).collect::<Vec<_>>()});
        }
        let pool: Vec<&Memory> = s.memories.values().filter(|m| all || m.live()).collect();
        let (hits, more_m) = memory::search(&pool, q, limit, now);
        let ds: Vec<&Decision> = s.decisions.values().filter(|d| all || d.status == "active").collect();
        let (found, more_d) = memory::search_decisions(&ds, q, limit.min(5));
        let mut v = json!({"memories": hits.iter().map(|h| note(h.memory, h.score)).collect::<Vec<_>>(), "decisions": found.into_iter().map(decision).collect::<Vec<_>>()});
        if more_m + more_d > 0 {
            v["more"] = json!({"memories": more_m, "decisions": more_d});
        }
        v
    });
    if let Some(a) = me {
        let ids: Vec<String> = ["memories", "decisions"].iter().flat_map(|k| answer[k].as_array().into_iter().flatten()).filter(|x| x.get("seen").is_none()).filter_map(|x| x["id"].as_str().map(String::from)).collect();
        knows(engine, &a, |k| {
            k.full.retain(|_, t| now - *t < REMEMBERS_MS);
            k.full.extend(ids.into_iter().map(|id| (id, now)));
        });
    }
    Ok(answer)
}

/// Orders notes as they were written: ids count up in base 36.
fn nth(m: &Memory) -> (usize, &str) {
    (m.id.len(), &m.id)
}

/// The notes that name no file or id and that the others wrote since `agent` last asked: nothing
/// it does would lead it to them, so a call to State says that they are there, in one line. (A note
/// about something is news to those who work on that: `reactor.rs`.)
pub fn news(engine: &Engine, agent: &str) -> Option<String> {
    let (upto, shown): (_, Vec<String>) = knows(engine, agent, |k| (k.upto.clone(), k.full.keys().cloned().collect()));
    let (new, latest) = engine.read(|s| {
        let since = s.agents.get(agent).map(|a| a.first_seen).unwrap_or(Ms::MAX);
        let mut new: Vec<&Memory> = s
            .memories
            .values()
            .filter(|m| upto.as_ref().map_or(m.created > since, |(len, id)| nth(m) > (*len, id.as_str())) && m.live() && m.anchors.is_empty() && !shown.contains(&m.id))
            .filter(|m| m.provenance.first().is_some_and(|by| !s.same_family(by, agent) && s.agents.get(agent).is_some_and(|a| crate::reactor::together(s, by, a))))
            .collect();
        new.sort_by_key(|m| std::cmp::Reverse(nth(m)));
        let titles: Vec<String> = new.iter().take(3).map(|m| format!("{} ({}, {})", quote(&m.title), m.id, s.agent_label(&m.provenance[0]))).collect();
        let more = if new.len() > 3 { format!(" and {} more", new.len() - 3) } else { String::new() };
        let text = (!new.is_empty()).then(|| format!("[state] New notes by others: {}{more}. state_recall with an id has the text.", titles.join("; ")));
        (text, s.memories.values().map(nth).max().map(|(len, id)| (len, id.to_string())))
    });
    knows(engine, agent, |k| k.upto = k.upto.take().max(latest));
    new
}
