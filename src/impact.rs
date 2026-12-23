//! The impact map: where one agent's work meets another's.

use crate::api_diff::summarize_diff;
use crate::engine::{bare, Engine};
use crate::index::Index;
use crate::model::*;
use crate::reactor::agents_on;
use crate::sync::RwLock;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// The impact map for the current log version (cached; the index only changes alongside events
/// that matter to it, and a stale map for a few ms is harmless).
pub fn impact_for(engine: &Engine, s: &State, labels: &BTreeMap<String, String>) -> Arc<Value> {
    if let Some((v, m)) = engine.impact_cache.lock().unwrap().as_ref() {
        if *v == s.version {
            return m.clone();
        }
    }
    let m = Arc::new(impact(&engine.index, s, labels));
    *engine.impact_cache.lock().unwrap() = Some((s.version, m.clone()));
    m
}

/// How far back a change still counts as work in flight.
const IN_FLIGHT: Ms = 6 * 3600_000;
const LINKS_MAX: usize = 300;
const FILES_MAX: usize = 150;

/// The impact map: where one agent's work meets another's, and a sheet per file in flight.
/// Readable answers to "who is affected if this changes?" instead of a hairball graph.
///
/// Both lists have the most urgent first and are cut: the page and the agents need the top of the
/// list, not all of it.
pub fn impact(idx: &RwLock<Index>, s: &State, labels: &BTreeMap<String, String>) -> Value {
    let map = Map::new(idx, s, labels);
    let flight = map.flight();
    let (links, total_links) = map.links(&flight);
    json!({"links": links, "files": map.files(&flight), "total_links": total_links, "total_files": flight.len()})
}

/// What the map is drawn from.
///
/// The index is taken for one question at a time: held for the whole map, it would keep the next
/// edit from being indexed, and with it every step.
struct Map<'a> {
    idx: &'a RwLock<Index>,
    s: &'a State,
    labels: &'a BTreeMap<String, String>,
    now: Ms,
    since: Ms,
    /// conflicts by resource, the open ones and the recent (a scan per link was the hot spot at
    /// 100 agents)
    conflicts: HashMap<&'a str, Vec<&'a Conflict>>,
    /// who is on a resource, as asked so far
    on: RefCell<HashMap<String, BTreeMap<String, &'static str>>>,
}

/// One agent's work on `r` meets another's on `d`: the same file, or one that depends on it.
struct Meeting {
    a: String,
    how_a: &'static str,
    r: String,
    via: String,
    d: String,
    b: String,
    how_b: &'static str,
}

impl<'a> Map<'a> {
    fn new(idx: &'a RwLock<Index>, s: &'a State, labels: &'a BTreeMap<String, String>) -> Self {
        let now = now_ms();
        let since = now - IN_FLIGHT;
        let mut conflicts: HashMap<&str, Vec<&Conflict>> = HashMap::new();
        for c in s.conflicts.values().filter(|c| c.status == "open" || c.created > since) {
            // (a break between two copies of one file names it twice)
            for r in c.resources.iter().collect::<BTreeSet<_>>() {
                conflicts.entry(r.as_str()).or_default().push(c);
            }
        }
        Map { idx, s, labels, now, since, conflicts, on: Default::default() }
    }

    fn label(&self, agent: &str) -> String {
        self.labels.get(agent).cloned().unwrap_or_else(|| agent.to_string())
    }

    /// Resources in flight: written recently or claimed by a live agent, or with a recent contract
    /// change.
    fn flight(&self) -> BTreeSet<&'a str> {
        let s = self.s;
        let live = |a: &str| s.agents.get(a).is_some_and(|x| x.status != "ended");
        let written = s.touches.iter().filter(|(_, by)| by.iter().any(|(a, t)| live(a) && t.last_write >= self.since)).map(|(r, _)| r);
        let claimed = s.claims.values().filter(|c| !c.resource.ends_with('*') && live(&c.agent)).map(|c| &c.resource);
        let changed = s.contract_changes.keys().filter(|r| self.changed(r).is_some());
        written.chain(claimed).chain(changed).map(String::as_str).collect()
    }

    /// The recent change to the API of `r` that still stands.
    fn changed(&self, r: &str) -> Option<&'a ContractChange> {
        self.s.changes_of(r).find(|cc| cc.ts >= self.since && cc.stands())
    }

    fn change(&self, r: &str) -> Value {
        json!(self.changed(r).map(|cc| json!({"by": cc.agent.as_deref().map(|a| self.label(a)), "diff": summarize_diff(&cc.removed, &cc.added), "ts": cc.ts})))
    }

    fn conflicts(&self, r: &str) -> impl Iterator<Item = &'a Conflict> + '_ {
        self.conflicts.get(r).into_iter().flatten().copied()
    }

    /// What depends on `r`, and how: from the code, and as agents declared it.
    fn dependents(&self, r: &str) -> BTreeSet<(String, String)> {
        let code = self.idx.read().unwrap().dependents(r).into_iter().map(|d| (d.resource, d.via));
        let declared = self.s.edges.iter().filter(|e| e.to == r && (e.rel == "depends_on" || e.rel == "uses")).map(|e| (e.from.clone(), "depends on".into()));
        code.chain(declared).collect()
    }

    fn on(&self, r: &str) -> BTreeMap<String, &'static str> {
        if let Some(who) = self.on.borrow().get(r) {
            return who.clone();
        }
        let who = agents_on(self.s, r, self.since, self.now);
        self.on.borrow_mut().insert(r.to_string(), who.clone());
        who
    }

    /// Every place where two agents' work meets.
    fn meetings(&self, flight: &BTreeSet<&str>) -> Vec<Meeting> {
        let mut out = Vec::new();
        // (a, r, d, b)
        let mut seen: BTreeSet<[String; 4]> = BTreeSet::new();
        for &r in flight {
            let on_r = self.on(r);
            for (a, &how_a) in on_r.iter().filter(|(_, how)| matches!(**how, "edits" | "claims")) {
                let mut meet = |via: String, d: &str, b: &str, how_b: &'static str| {
                    if b != a && seen.insert([a, r, d, b].map(str::to_string)) {
                        out.push(Meeting { a: a.clone(), how_a, r: r.to_string(), via, d: d.to_string(), b: b.to_string(), how_b });
                    }
                };
                for (b, &how_b) in &on_r {
                    let via = match how_b {
                        "read" => "read",
                        // two who both edit it meet once, not once from each side
                        "edits" if how_a == "edits" && b < a => continue,
                        "edits" => "same file",
                        _ => continue,
                    };
                    meet(via.into(), r, b, how_b);
                }
                for (d, via) in self.dependents(r) {
                    for (b, how_b) in self.on(&d) {
                        meet(via.clone(), &d, &b, how_b);
                    }
                }
            }
        }
        out
    }

    /// The links between agents, the most urgent first, and how many there are in all.
    fn links(&self, flight: &BTreeSet<&str>) -> (Vec<Value>, usize) {
        // which resources have an open problem that involves an agent
        let open: HashSet<(&str, &str)> = self.open_problems().flat_map(|c| c.resources.iter().flat_map(|r| c.agents.iter().map(|a| (r.as_str(), a.as_str())))).collect();
        // a session and its own subagents are one piece of work, not two parties
        let family = |x: &str| self.s.agents.get(x).map(|g| format!("{}:{}", g.kind, g.family())).unwrap_or_else(|| x.to_string());
        let mut meetings = self.meetings(flight);
        meetings.retain(|m| family(&m.a) != family(&m.b));
        let total = meetings.len();
        meetings.sort_by_cached_key(|m| self.urgency(&m.r, open.contains(&(m.r.as_str(), m.b.as_str()))));
        let links = meetings.iter().take(LINKS_MAX).map(|m| {
            // only the problems that involve the affected agent
            let conflicts: Vec<Value> = self.conflicts(&m.r).filter(|c| c.agents.contains(&m.b)).map(brief).collect();
            json!({"repo": repo_of(&m.r), "aid": m.a, "bid": m.b, "a": self.label(&m.a), "how_a": m.how_a, "r": bare(&m.r), "via": m.via, "d": bare(&m.d), "b": self.label(&m.b), "how_b": m.how_b, "same": m.d == m.r, "change": self.change(&m.r), "conflicts": conflicts})
        });
        (links.collect(), total)
    }

    /// One sheet per file in flight, the most urgent first.
    fn files(&self, flight: &BTreeSet<&str>) -> Vec<Value> {
        let open: HashSet<&str> = self.open_problems().flat_map(|c| c.resources.iter().map(String::as_str)).collect();
        let mut files: Vec<&str> = flight.iter().copied().collect();
        files.sort_by_cached_key(|r| {
            let written = self.s.touches.get(*r).and_then(|by| by.values().map(|t| t.last_write).max()).unwrap_or(0);
            (self.urgency(r, open.contains(r)), -written)
        });
        files.truncate(FILES_MAX);
        files.into_iter().map(|r| self.sheet(r)).collect()
    }

    fn sheet(&self, r: &str) -> Value {
        let s = self.s;
        let people = |want: &str| -> Vec<String> { self.on(r).into_iter().filter(|(_, how)| *how == want).map(|(a, _)| self.label(&a)).collect() };
        let agents = |d: &str| -> Vec<String> { self.on(d).into_iter().map(|(a, how)| format!("{} ({how})", self.label(&a))).collect() };
        json!({
            "res": bare(r),
            "repo": repo_of(r),
            "editors": people("edits"),
            "readers": people("read"),
            "planners": people("plans to change"),
            "claims": s.claims.values().filter(|c| lock_covers(&c.resource, r)).map(|c| json!({"agent": self.label(&c.agent), "mode": c.mode, "reason": c.reason})).collect::<Vec<_>>(),
            "change": self.change(r),
            "dependents": self.dependents(r).into_iter().map(|(d, via)| json!({"res": bare(&d), "via": via, "agents": agents(&d)})).collect::<Vec<_>>(),
            "dependencies": self.idx.read().unwrap().dependencies(r).into_iter().map(|d| json!({"res": bare(&d.resource), "via": d.via})).collect::<Vec<_>>(),
            "decisions": s.decisions.values().filter(|d| d.status == "active" && d.scope.iter().any(|x| x == r)).map(|d| json!({"id": d.id, "title": d.title})).collect::<Vec<_>>(),
            "notes": s.memories.values().filter(|m| m.live() && m.anchors.iter().any(|a| a.resource == r)).map(|m| json!({"id": m.id, "title": m.title, "status": m.status})).collect::<Vec<_>>(),
            "conflicts": self.conflicts(r).map(brief).collect::<Vec<_>>(),
        })
    }

    fn open_problems(&self) -> impl Iterator<Item = &'a Conflict> {
        self.s.conflicts.values().filter(|c| c.status == "open")
    }

    /// What comes first: an open problem, then a changed API, the latest change first, then the rest.
    fn urgency(&self, r: &str, open: bool) -> (u8, Ms) {
        let changed = self.changed(r).map(|cc| cc.ts);
        (if open { 0 } else if changed.is_some() { 1 } else { 2 }, -changed.unwrap_or(0))
    }
}

fn brief(c: &Conflict) -> Value {
    json!({"id": c.id, "title": c.title, "status": c.status, "kind": c.kind})
}

/// "file:shop~1a2b/src/x.rs" → "shop~1a2b"
fn repo_of(r: &str) -> Option<&str> {
    r.strip_prefix("file:")?.split_once('/').map(|(repo, _)| repo)
}
