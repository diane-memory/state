//! The impact map: where one agent's work meets another's.

use crate::engine::{bare, Engine};
use crate::index::Index;
use crate::model::*;
use crate::sync::RwLock;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The impact map for the current log version (cached; the index only changes alongside events
/// that matter to it, and a stale map for a few ms is harmless).
pub fn impact_for(engine: &Engine, s: &State, labels: &BTreeMap<String, String>) -> std::sync::Arc<Value> {
    if let Some((v, m)) = engine.impact_cache.lock().unwrap().as_ref() {
        if *v == s.version {
            return m.clone();
        }
    }
    let m = std::sync::Arc::new(impact(&engine.index, s, labels));
    *engine.impact_cache.lock().unwrap() = Some((s.version, m.clone()));
    m
}

/// The impact map: where one agent's work meets another's, and a sheet per file in flight.
/// Readable answers to "who is affected if this changes?" instead of a hairball graph.
///
/// The index is taken for one question at a time: held for the whole map, it would keep the
/// next edit from being indexed, and with it every step.
pub fn impact(idx: &RwLock<Index>, s: &State, labels: &BTreeMap<String, String>) -> Value {
    use crate::reactor::{agents_on, summarize_diff};
    let now = now_ms();
    let since = now - 6 * 3600_000;
    let live = |a: &str| s.agents.get(a).map(|x| x.status != "ended").unwrap_or(false);
    let label = |a: &str| labels.get(a).cloned().unwrap_or_else(|| a.to_string());
    // resources in flight: written recently or claimed by a live agent, or with a recent contract change
    let mut flight: BTreeSet<String> = BTreeSet::new();
    for (r, m) in &s.touches {
        if m.iter().any(|(a, t)| live(a) && t.last_write >= since) {
            flight.insert(r.clone());
        }
    }
    for c in s.claims.values() {
        if !c.resource.ends_with('*') && live(&c.agent) {
            flight.insert(c.resource.clone());
        }
    }
    let changed = |r: &str| s.changes_of(r).find(|cc| cc.ts >= since && cc.stands());
    for r in s.contract_changes.keys() {
        if changed(r).is_some() {
            flight.insert(r.clone());
        }
    }
    let change_of = |r: &str| changed(r).map(|cc| json!({"by": cc.agent.as_deref().map(label), "diff": summarize_diff(&cc.removed, &cc.added), "ts": cc.ts}));
    // conflicts by resource, built once (a per-link scan was the hot spot at 100 agents)
    let mut by_res: HashMap<&str, Vec<&Conflict>> = HashMap::new();
    for c in s.conflicts.values().filter(|c| c.status == "open" || now - c.created < 6 * 3600_000) {
        for r in &c.resources {
            by_res.entry(r.as_str()).or_default().push(c);
        }
    }
    let conflicts_of = |r: &str, with: Option<&String>| -> Vec<Value> {
        by_res.get(r).into_iter().flatten().filter(|c| with.map(|a| c.agents.contains(a)).unwrap_or(true)).map(|c| json!({"id": c.id, "title": c.title, "status": c.status, "kind": c.kind})).collect()
    };
    let dependents_of = |r: &str| -> Vec<(String, String)> {
        let mut v: BTreeSet<(String, String)> = idx.read().unwrap().dependents(r).into_iter().map(|d| (d.resource, d.via)).collect();
        for e in &s.edges {
            if e.to == r && (e.rel == "depends_on" || e.rel == "uses") {
                v.insert((e.from.clone(), "depends on".into()));
            }
        }
        v.into_iter().collect()
    };

    // 1. links between agents. Collected as cheap tuples, ranked, cut, and only then rendered.
    let on_cache: std::cell::RefCell<HashMap<String, BTreeMap<String, &'static str>>> = Default::default();
    let on = |r: &str| -> BTreeMap<String, &'static str> {
        if let Some(v) = on_cache.borrow().get(r) {
            return v.clone();
        }
        let v = agents_on(s, r, since, now);
        on_cache.borrow_mut().insert(r.to_string(), v.clone());
        v
    };
    // (a, how_a, r, via, d, b, how_b, same)
    let mut raw: Vec<(String, &'static str, String, String, String, String, &'static str, bool)> = Vec::new();
    let mut seen = BTreeSet::new();
    for r in &flight {
        let on_r = on(r);
        for (a, how_a) in &on_r {
            if *how_a != "edits" && *how_a != "claims" {
                continue;
            }
            for (b, how_b) in &on_r {
                if b != a && (*how_b == "edits" || *how_b == "read") && !seen.contains(&(b.clone(), r.clone(), r.clone(), a.clone())) && seen.insert((a.clone(), r.clone(), r.clone(), b.clone())) {
                    raw.push((a.clone(), how_a, r.clone(), if *how_b == "read" { "read".into() } else { "same file".into() }, r.clone(), b.clone(), how_b, true));
                }
            }
            for (d, via) in dependents_of(r) {
                for (b, how_b) in on(&d) {
                    if b != *a && seen.insert((a.clone(), r.clone(), d.clone(), b.clone())) {
                        raw.push((a.clone(), how_a, r.clone(), via.clone(), d.clone(), b, how_b, false));
                    }
                }
            }
        }
    }
    // which (resource, agent) pairs have an open problem, and which resources do: built once
    let mut open_pairs: std::collections::HashSet<(&str, &str)> = Default::default();
    let mut open_res: std::collections::HashSet<&str> = Default::default();
    for c in s.conflicts.values().filter(|c| c.status == "open") {
        for r in &c.resources {
            open_res.insert(r.as_str());
            for a in &c.agents {
                open_pairs.insert((r.as_str(), a.as_str()));
            }
        }
    }
    // a session and its own subagents are one piece of work, not two parties
    let family = |x: &str| s.agents.get(x).map(|g| format!("{}:{}", g.kind, g.family())).unwrap_or_else(|| x.to_string());
    raw.retain(|(a, _, _, _, _, b, _, _)| family(a) != family(b));
    let total_links = raw.len();
    raw.sort_by_cached_key(|(_, _, r, _, _, b, _, _)| {
        let changed = changed(r).map(|cc| cc.ts).unwrap_or(0);
        (if open_pairs.contains(&(r.as_str(), b.as_str())) { 0 } else if changed > 0 { 1 } else { 2 }, -changed)
    });
    raw.truncate(LINKS_MAX);
    let links: Vec<Value> = raw
        .into_iter()
        .map(|(a, how_a, r, via, d, b, how_b, same)| {
            // only the problems that involve the affected agent
            let cs = conflicts_of(&r, Some(&b));
            json!({"repo": repo_of(&r), "aid": a.clone(), "bid": b.clone(), "a": label(&a), "how_a": how_a, "r": bare(&r), "via": via, "d": bare(&d), "b": label(&b), "how_b": how_b, "same": same, "change": change_of(&r), "conflicts": cs})
        })
        .collect();

    // 2. one sheet per file in flight, most urgent first
    let total_files = flight.len();
    let mut ranked: Vec<&String> = flight.iter().collect();
    ranked.sort_by_cached_key(|r| {
        let open = open_res.contains(r.as_str());
        let changed = changed(r).map(|cc| cc.ts).unwrap_or(0);
        let last = s.touches.get(*r).map(|m| m.values().map(|t| t.last_write).max().unwrap_or(0)).unwrap_or(0);
        (if open { 0 } else if changed > 0 { 1 } else { 2 }, -changed, -last)
    });
    ranked.truncate(FILES_MAX);
    let files: Vec<Value> = ranked
        .into_iter()
        .map(|r| {
            let people = |want: &[&str]| -> Vec<String> { on(r).into_iter().filter(|(_, h)| want.contains(h)).map(|(a, _)| label(&a)).collect() };
            json!({
                "res": bare(r),
                "repo": repo_of(r),
                "editors": people(&["edits"]),
                "readers": people(&["read"]),
                "planners": people(&["plans to change"]),
                "claims": s.claims.values().filter(|c| lock_covers(&c.resource, r)).map(|c| json!({"agent": label(&c.agent), "mode": c.mode, "reason": c.reason})).collect::<Vec<_>>(),
                "change": change_of(r),
                "dependents": dependents_of(r).into_iter().map(|(d, via)| json!({"res": bare(&d), "via": via, "agents": on(&d).into_iter().map(|(a, h)| format!("{} ({h})", label(&a))).collect::<Vec<_>>()})).collect::<Vec<_>>(),
                "dependencies": idx.read().unwrap().dependencies(r).into_iter().map(|d| json!({"res": bare(&d.resource), "via": d.via})).collect::<Vec<_>>(),
                "decisions": s.decisions.values().filter(|d| d.status == "active" && d.scope.iter().any(|x| x == r)).map(|d| json!({"id": d.id, "title": d.title})).collect::<Vec<_>>(),
                "notes": s.memories.values().filter(|m| m.live() && m.anchors.iter().any(|a| a.resource == *r)).map(|m| json!({"id": m.id, "title": m.title, "status": m.status})).collect::<Vec<_>>(),
                "conflicts": conflicts_of(r, None),
            })
        })
        .collect();
    // most urgent first, and bounded: the page and the agents need the top of the list, not all of it
    json!({"links": links, "files": files, "total_links": total_links, "total_files": total_files})
}

/// "file:shop~1a2b/src/x.rs" → "shop~1a2b"
fn repo_of(r: &str) -> Option<String> {
    r.strip_prefix("file:").and_then(|x| x.split_once('/')).map(|(repo, _)| repo.to_string())
}

const LINKS_MAX: usize = 300;
const FILES_MAX: usize = 150;
