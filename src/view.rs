//! Read models for the dashboard: one snapshot call with everything a human needs to see the
//! environment at a glance, plus ingestion/storage/compaction metrics.

use crate::engine::{bare, percentile, short, Engine};
use crate::index::Index;
use crate::model::*;
use crate::sync::RwLock;
use crate::words::{name, quote};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::Ordering::Relaxed;

pub fn metrics(engine: &Engine) -> Value {
    let m = &engine.metrics;
    let g = |a: &std::sync::atomic::AtomicU64| a.load(Relaxed);
    let (p50, p99, c50, c99) = {
        let live = engine.live.lock().unwrap();
        (percentile(&live.latencies_us, 0.5), percentile(&live.latencies_us, 0.99), percentile(&live.commit_us, 0.5), percentile(&live.commit_us, 0.99))
    };
    // (every number from 1 on is one event: LOG-1)
    let events_total = engine.version();
    let raw = g(&m.raw_bytes);
    let stored = g(&m.trace_bytes) + g(&m.event_bytes);
    let hooks = g(&m.hooks);
    let coord = g(&m.events);
    json!({
        "uptime_s": (now_ms() - engine.started) / 1000,
        "replayed_on_start": engine.replayed,
        "skipped_on_start": engine.skipped,
        "failed_steps": g(&m.failed_steps),
        "failed_reactions": g(&m.failed_reactions),
        "reactions_cut": g(&m.reactions_cut),
        "hooks": hooks,
        "raw_bytes": raw,
        "traces_written": g(&m.traces_written),
        "traces_merged": g(&m.traces_merged),
        "traces_dropped": g(&m.traces_dropped),
        "trace_bytes": g(&m.trace_bytes),
        "events_session": coord,
        "events_total": events_total,
        "event_bytes": g(&m.event_bytes),
        "derived": g(&m.derived),
        "coalesced": g(&m.coalesced),
        "notifications": g(&m.notifications),
        "delivered": g(&m.delivered),
        "conflicts": g(&m.conflicts),
        "git_scans": g(&m.git_scans),
        "fs_events": g(&m.fs_events),
        "watch_problem": *m.watch_problem.lock().unwrap(),
        "git_scan_avg_ms": if g(&m.git_scans) > 0 { (g(&m.git_scan_us) as f64 / g(&m.git_scans) as f64 / 1000.0 * 10.0).round() / 10.0 } else { 0.0 },
        "index_files": g(&m.index_files),
        "semantic_jobs": g(&m.semantic_jobs),
        "semantic_dropped": g(&m.semantic_dropped),
        "llm_calls": g(&m.llm_calls),
        "llm_ms": g(&m.llm_ms),
        "rpc": g(&m.rpc),
        "snapshots": g(&m.snapshots),
        "hook_p50_us": p50,
        "hook_p99_us": p99,
        "commit_p50_us": c50,
        "commit_p99_us": c99,
        "compaction_ratio": if stored > 0 { ((raw as f64 / stored as f64) * 10.0).round() / 10.0 } else { 0.0 },
        "signal_ratio": if hooks > 0 { ((coord as f64 / hooks as f64) * 100.0).round() / 100.0 } else { 0.0 },
        "storage": engine.storage_bytes(),
    })
}

/// One agent = one session. Several sessions of the same tool in the same worktree share a name,
/// so number them in order of appearance: "claude · shop-auth #1", "#2". A subagent goes by its
/// session's name. (`State::agent_label` for all of them at once.)
pub fn display_labels(s: &State) -> BTreeMap<String, String> {
    let mut groups: BTreeMap<&str, Vec<&Agent>> = BTreeMap::new();
    let mut teams: BTreeMap<(&str, &str), Vec<&Agent>> = BTreeMap::new();
    for a in s.agents.values() {
        match s.lead_of(a) {
            Some(lead) => teams.entry((lead.id.as_str(), a.name.as_str())).or_default().push(a),
            None => groups.entry(a.name.as_str()).or_default().push(a),
        }
    }
    // a workspace shared by several people says whose agent it is
    let people = s.owners.len();
    let mut out = BTreeMap::new();
    for (name, mut list) in groups {
        list.sort_by_key(|a| a.first_seen);
        let many = list.len() > 1;
        for (i, a) in list.iter().enumerate() {
            let base = if many { format!("{name} #{}", i + 1) } else { name.to_string() };
            out.insert(a.id.clone(), match (&a.owner_name, people > 1) {
                (Some(o), true) => format!("{o} · {base}"),
                _ => base,
            });
        }
    }
    for ((lead, _), mut list) in teams {
        list.sort_by_key(|a| (a.first_seen, &a.id));
        for (i, a) in list.iter().enumerate() {
            out.insert(a.id.clone(), a.team_label(&out[lead], i + 1, list.len()));
        }
    }
    out
}

fn node(id: &str, kind: &str, label: String, extra: Value) -> Value {
    json!({"id": id, "kind": kind, "label": label, "meta": extra})
}

/// Graph of everything connected: agents, files they touch, the code dependencies among those
/// files, claims, tasks, decisions and notes with their anchors.
pub fn graph(idx: &RwLock<Index>, s: &State) -> Value {
    let now = now_ms();
    let mut nodes: BTreeMap<String, Value> = BTreeMap::new();
    let mut edges: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut focus: BTreeSet<String> = BTreeSet::new();
    let labels = display_labels(s);
    for a in s.agents.values().filter(|a| a.status != "ended") {
        nodes.insert(a.id.clone(), node(&a.id, "agent", labels[&a.id].clone(), json!({"status": a.status})));
    }
    for (res, by) in &s.touches {
        for (a, t) in by {
            if !nodes.contains_key(a) || now - t.last_write.max(t.last_read) > 6 * 3600_000 {
                continue;
            }
            focus.insert(res.clone());
            edges.insert((a.clone(), if t.last_write >= t.last_read { "edits".into() } else { "reads".into() }, res.clone()));
        }
    }
    for c in s.claims.values() {
        focus.insert(c.resource.clone());
        edges.insert((c.agent.clone(), format!("claims ({})", c.mode), c.resource.clone()));
    }
    for d in s.decisions.values().filter(|d| d.status == "active") {
        nodes.insert(d.id.clone(), node(&d.id, "decision", d.title.clone(), json!({})));
        for r in &d.scope {
            focus.insert(r.clone());
            edges.insert((d.id.clone(), "governs".into(), r.clone()));
        }
        if let Some(x) = &d.supersedes {
            edges.insert((d.id.clone(), "supersedes".into(), x.clone()));
        }
    }
    for m in s.memories.values().filter(|m| m.live()).take(60) {
        nodes.insert(m.id.clone(), node(&m.id, "memory", m.title.clone(), json!({"status": m.status})));
        for a in &m.anchors {
            focus.insert(a.resource.clone());
            edges.insert((m.id.clone(), "about".into(), a.resource.clone()));
        }
        for d in &m.derived_from {
            edges.insert((m.id.clone(), "derived from".into(), d.clone()));
        }
    }
    for t in s.tasks.values().filter(|t| t.status != "done" && t.status != "cancelled") {
        nodes.insert(t.id.clone(), node(&t.id, "task", t.title.clone(), json!({"status": t.status})));
        for d in &t.deps {
            edges.insert((t.id.clone(), "after".into(), d.clone()));
        }
        for r in &t.resources {
            focus.insert(r.clone());
            edges.insert((t.id.clone(), "touches".into(), r.clone()));
        }
        if let Some(a) = &t.assignee {
            edges.insert((a.clone(), "works on".into(), t.id.clone()));
        }
    }
    for e in &s.edges {
        focus.insert(e.from.clone());
        focus.insert(e.to.clone());
        edges.insert((e.from.clone(), e.rel.clone(), e.to.clone()));
    }
    let links = idx.read().unwrap().edges_among(&focus);
    for (from, via, to) in links {
        // keep the graph about the work in flight: one hop around touched resources
        if focus.contains(&from) || focus.contains(&to) {
            edges.insert((from, via, to));
        }
    }
    for (f, _, t) in edges.iter() {
        for r in [f, t] {
            if !nodes.contains_key(r) {
                let kind = if r.starts_with("file:") { "file" } else if r.starts_with("api:") { "api" } else if r.starts_with('t') || r.starts_with('d') || r.starts_with('m') { "ref" } else { "resource" };
                nodes.insert(r.clone(), node(r, kind, bare(r), json!({})));
            }
        }
    }
    let conflicted: BTreeSet<String> = s.conflicts.values().filter(|c| c.status == "open").flat_map(|c| c.resources.iter().cloned()).collect();
    for r in &conflicted {
        if let Some(n) = nodes.get_mut(r) {
            n["meta"]["conflict"] = json!(true);
        }
    }
    let nodes: Vec<Value> = nodes.into_values().take(220).collect();
    let ids: BTreeSet<String> = nodes.iter().filter_map(|n| n["id"].as_str().map(|s| s.to_string())).collect();
    let edges: Vec<Value> = edges.into_iter().filter(|(f, _, t)| ids.contains(f) && ids.contains(t)).map(|(f, r, t)| json!({"from": f, "rel": r, "to": t})).collect();
    json!({"nodes": nodes, "edges": edges})
}

pub fn snapshot(engine: &Engine) -> Value {
    let (stats, traces) = {
        let live = engine.live.lock().unwrap();
        (live.agents.clone(), live.traces.iter().take(150).cloned().collect::<Vec<_>>())
    };
    let metrics = metrics(engine);
    let mut out = engine.survey(|s| {
        // one pass over the touches and the locks, not one per agent
        let mut editing: HashMap<&str, Vec<String>> = HashMap::new();
        for (r, by) in &s.touches {
            for a in by.iter().filter(|(_, t)| t.last_write > 0).map(|(a, _)| a) {
                let files = editing.entry(a).or_default();
                if files.len() < 20 {
                    files.push(bare(r));
                }
            }
        }
        let mut locks: HashMap<&str, Vec<String>> = HashMap::new();
        for c in s.claims.values() {
            locks.entry(&c.agent).or_default().push(bare(&c.resource));
        }
        // sessions that ended long ago stay in the log and in `labels`, not on the page
        let recent = now_ms() - 7 * 86_400_000;
        let agents: Vec<Value> = s
            .agents
            .values()
            .rev()
            .filter(|a| a.status != "ended" || a.last_seen >= recent)
            .map(|a| {
                let mut v = json!(a);
                v["stats"] = json!(stats.get(&a.id).cloned().unwrap_or_default());
                v["editing"] = json!(editing.remove(a.id.as_str()).unwrap_or_default());
                v["claims"] = json!(locks.remove(a.id.as_str()).unwrap_or_default());
                v["pending"] = json!(s.pending_for(&a.id).len());
                v
            })
            .collect();
        let mut notes: Vec<&Notification> = s.notifications.values().collect();
        notes.sort_by_key(|n| std::cmp::Reverse(n.created));
        let mut conflicts: Vec<&Conflict> = s.conflicts.values().collect();
        conflicts.sort_by_key(|c| (c.status != "open", std::cmp::Reverse(c.created)));
        let archived = s.memories.values().filter(|m| m.status == "archived").count();
        let mut memories: Vec<&Memory> = s.memories.values().filter(|m| m.status != "archived").collect();
        memories.sort_by_key(|m| (match m.status.as_str() { "stale" => 0, "active" => 1, _ => 2 }, std::cmp::Reverse(m.updated)));
        let labels = display_labels(s);
        let att = queue(engine, s, &labels);
        json!({
            "version": s.version,
            "agents": agents,
            "labels": labels,
            "claims": s.claims.values().collect::<Vec<_>>(),
            "tasks": s.tasks.values().rev().collect::<Vec<_>>(),
            "decisions": s.decisions.values().rev().collect::<Vec<_>>(),
            "memories": memories.into_iter().take(200).collect::<Vec<_>>(),
            "memories_archived": archived,
            "worktrees": s.worktrees.values().collect::<Vec<_>>(),
            "commits": s.commits.iter().take(60).collect::<Vec<_>>(),
            "conflicts": conflicts.into_iter().take(100).collect::<Vec<_>>(),
            "notifications": notes.into_iter().take(80).collect::<Vec<_>>(),
            "notes": s.notes.iter().take(30).map(|(ts, from, to, text)| json!({"ts": ts, "from": from, "to": to, "text": text})).collect::<Vec<_>>(),
            "impact": (*impact_for(engine, s, &labels)).clone(),
            "attention_total": att.len(),
            "attention": att.into_iter().take(150).collect::<Vec<_>>(),
        })
    });
    out["traces"] = json!(traces);
    out["metrics"] = metrics;
    out["wakes"] = json!(engine.wakes.lock().unwrap().runs.values().cloned().collect::<Vec<_>>());
    out
}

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

// ---------------------------------------------------------------- attention

fn act(label: &str, method: &str, params: Value) -> Value {
    json!({"label": label, "method": method, "params": params})
}

/// One queue of everything a human or a supervisor should look at, most urgent first. Every item
/// carries the exact API calls that resolve it, so a supervisor agent can act on it directly.
/// How long every agent involved in a problem must have been silent before it stops counting.
const DORMANT_MS: Ms = 6 * 3600_000;

/// The queue as people and supervisors see it: what work that stopped left behind is one line per
/// repository, with the items themselves in `items`.
pub fn attention(engine: &Engine) -> Vec<Value> {
    engine.survey(|s| queue(engine, s, &display_labels(s)))
}

fn queue(engine: &Engine, s: &State, labels: &BTreeMap<String, String>) -> Vec<Value> {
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

/// Every item on its own, most urgent first.
pub fn attention_items(engine: &Engine) -> Vec<Value> {
    engine.survey(|s| items(engine, s, &display_labels(s)))
}

fn items(engine: &Engine, s: &State, labels: &BTreeMap<String, String>) -> Vec<Value> {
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

// ---------------------------------------------------------------- agent page

pub fn agent_view(engine: &Engine, id: &str) -> Value {
    let now = now_ms();
    let (stats, traces) = {
        let live = engine.live.lock().unwrap();
        (live.agents.get(id).cloned().unwrap_or_default(), live.traces.iter().filter(|t| t.agent == id).take(80).cloned().collect::<Vec<_>>())
    };
    // active time: sum of gaps between this agent's tool calls shorter than 5 minutes
    let active_ms: Ms = traces.windows(2).map(|w| (w[0].ts - w[1].ts).max(0)).filter(|g| *g < 5 * 60_000).sum();
    let evs = engine.history_before(u64::MAX / 2, 3000);
    engine.survey(|s| {
        let Some(a) = s.agents.get(id) else { return json!({"error": "no such agent"}) };
        let labels = display_labels(s);
        let attention: Vec<Value> = items(engine, s, &labels).into_iter().filter(|a| a["agents"].as_array().map(|x| x.iter().any(|v| v == id)).unwrap_or(false)).collect();
        let me = labels.get(id).cloned().unwrap_or(id.to_string());
        let mine: Vec<&Event> = evs.iter().filter(|e| crate::history::event_agent(e).as_deref() == Some(id) && !matches!(e.body, Body::Notified { .. } | Body::Acked { .. })).map(|e| e.as_ref()).collect();
        let timeline: Vec<Value> = mine.iter().take(60).map(|e| json!({"seq": e.seq, "ts": e.ts, "kind": e.body.kind(), "text": crate::history::describe(s, e)})).collect();
        // coupling with other agents, both directions
        let imp = impact_for(engine, s, &labels);
        let mut coupled: Vec<Value> = Vec::new();
        for l in imp["links"].as_array().cloned().unwrap_or_default() {
            let (dir, other) = if l["a"] == me.as_str() { ("affects", l["b"].clone()) } else if l["b"] == me.as_str() { ("affected by", l["a"].clone()) } else { continue };
            let state = match l["conflicts"].as_array().and_then(|c| c.first()) {
                Some(c) if c["status"] == "open" => "not adapted yet",
                Some(_) => "adapted",
                None => if l["change"].is_null() { "no change yet" } else { "changed" },
            };
            coupled.push(json!({"direction": dir, "agent": other, "file": l["r"], "dependent": l["d"], "via": l["via"], "state": state, "change": l["change"]}));
        }
        // its work
        let dirty: BTreeSet<String> = a.worktree.as_ref().and_then(|w| s.worktrees.get(w)).map(|w| w.dirty.iter().map(|d| d.path.clone()).collect()).unwrap_or_default();
        let mut files: Vec<Value> = s.touches.iter().filter_map(|(r, m)| m.get(id).filter(|t| t.last_write > 0).map(|t| (r, t))).map(|(r, t)| json!({"file": bare(r), "edits": t.writes, "last": t.last_write, "uncommitted": dirty.contains(&bare(r))})).collect();
        files.sort_by_key(|f| std::cmp::Reverse(f["last"].as_i64().unwrap_or(0)));
        let read: Vec<String> = s.touches.iter().filter(|(_, m)| m.get(id).map(|t| t.last_read > 0 && t.last_write == 0).unwrap_or(false)).map(|(r, _)| bare(r)).take(30).collect();
        let commits: Vec<&CommitRec> = s.commits.iter().filter(|c| c.agent.as_deref() == Some(id)).collect();
        // what it was told, and what it did right after
        let mut told: Vec<Value> = s.notifications.values().filter(|n| n.agent == id).map(|n| {
            let at = id_seq(&n.id).unwrap_or(0);
            let reaction = evs.iter().rev().find(|e| e.seq > at && crate::history::event_agent(e).as_deref() == Some(id) && matches!(e.body, Body::Touched { .. } | Body::Commit { .. } | Body::Intention { .. } | Body::DecisionRecorded { .. } | Body::MemoryStored { .. } | Body::TaskChanged { .. } | Body::ConflictResolved { .. }));
            json!({"text": n.text, "severity": n.severity, "at": n.created, "sent": n.acked, "then": reaction.map(|e| json!({"text": crate::history::describe(s, e), "ts": e.ts}))})
        }).collect();
        told.sort_by_key(|t| std::cmp::Reverse(t["at"].as_i64().unwrap_or(0)));
        told.truncate(30);
        let caused: Vec<&Conflict> = s.conflicts.values().filter(|c| c.agents.first().map(|x| x == id).unwrap_or(false)).collect();
        let received: Vec<&Conflict> = s.conflicts.values().filter(|c| c.agents.iter().skip(1).any(|x| x == id)).collect();
        let adapt: Vec<Ms> = s.conflicts.values().filter(|c| c.kind == "dependency" && c.resolved_by.as_deref() == Some(id)).filter_map(|c| c.resolved_at.map(|r| r - c.created)).collect();
        json!({
            "id": id, "label": me, "kind": a.kind, "status": a.status, "branch": a.branch, "worktree": a.worktree, "paused": a.paused,
            "first_seen": a.first_seen, "last_seen": a.last_seen,
            "intention": a.intention, "last_tool": stats.last_tool, "last_target": bare(&stats.last_target), "last_ts": stats.last_ts,
            "waiting": s.pending_for(id).iter().map(|n| json!({"text": n.text, "severity": n.severity, "at": n.created})).collect::<Vec<_>>(),
            "attention": attention,
            "coupled": coupled,
            "files": files, "read": read,
            "commits": commits,
            "locks": s.claims.values().filter(|c| c.agent == id).collect::<Vec<_>>(),
            "tasks": s.tasks.values().filter(|t| t.assignee.as_deref() == Some(id) || t.created_by == id).collect::<Vec<_>>(),
            "told": told,
            "decisions": s.decisions.values().filter(|d| d.by == id).collect::<Vec<_>>(),
            "notes": s.memories.values().filter(|m| m.provenance.first().map(|p| p == id).unwrap_or(false)).collect::<Vec<_>>(),
            "timeline": timeline,
            "tool_calls": traces,
            "wake": engine.wakes.lock().unwrap().runs.get(id).cloned(),
            "stats": {
                "session_ms": a.last_seen - a.first_seen,
                "active_ms": active_ms,
                "quiet_for_ms": now - a.last_seen,
                "uncommitted": dirty.len(),
                "commits": commits.len(),
                "problems_caused": caused.len(),
                "problems_received": received.len(),
                "self_resolved": s.conflicts.values().filter(|c| c.resolved_by.as_deref() == Some(id)).count(),
                "adapt_ms_avg": if adapt.is_empty() { Value::Null } else { json!(adapt.iter().sum::<Ms>() / adapt.len() as Ms) },
                "failed_calls": stats.errors,
                "calls": stats.tool_calls,
                "waiting": s.pending_for(id).len(),
            },
        })
    })
}

// ---------------------------------------------------------------- file page

pub fn file_view(engine: &Engine, res: &str) -> Value {
    let evs = engine.history_before(u64::MAX / 2, 5000);
    engine.survey(|s| {
        let labels = display_labels(s);
        let sheet = impact_for(engine, s, &labels)["files"].as_array().and_then(|f| f.iter().find(|x| x["res"] == bare(res).as_str()).cloned());
        let about = |e: &Event| -> bool {
            match &e.body {
                Body::Touched { resource, action, .. } => resource == res && action != "read",
                Body::ContractChanged { resource, .. } => resource == res,
                Body::ClaimAcquired { claim } => lock_covers(&claim.resource, res),
                Body::ClaimReleased { resource, .. } => resource == res,
                Body::ConflictOpened { conflict } => conflict.resources.iter().any(|r| r == res),
                Body::DecisionRecorded { decision } => decision.scope.iter().any(|r| r == res),
                Body::MemoryStored { memory } => memory.anchors.iter().any(|a| a.resource == res),
                Body::Commit { commit } => commit.files.iter().any(|f| res.ends_with(&format!("/{f}"))),
                _ => false,
            }
        };
        let history: Vec<Value> = evs.iter().filter(|e| about(e)).take(60).map(|e| json!({"seq": e.seq, "ts": e.ts, "text": crate::history::describe(s, e)})).collect();
        let idx = engine.index.read().unwrap();
        let versions: Vec<Value> = idx.files.get(res).map(|m| m.iter().map(|(wt, f)| json!({"worktree": s.worktrees.get(wt).map(|w| w.name.clone()).unwrap_or(wt.clone()), "branch": s.worktrees.get(wt).map(|w| w.branch.clone()), "hash": f.hash, "api": f.contract})).collect()).unwrap_or_default();
        json!({"res": bare(res), "id": res, "sheet": sheet, "history": history, "versions": versions,
            "api": idx.files.get(res).and_then(|m| m.values().next()).map(|f| f.exports.iter().cloned().collect::<Vec<_>>()).unwrap_or_default()})
    })
}

/// The snapshot as a ready HTTP body, reused while the log has not moved (live stats may lag by
/// at most a second). Many tabs and bursts of change signals cost one build at a time: whoever
/// asks while one is made waits for it, and is served by the next one together with all others.
pub fn snapshot_body(engine: &Engine) -> axum::body::Bytes {
    let asked = std::time::Instant::now();
    let mut cache = engine.snap_cache.lock().unwrap();
    let v = engine.version();
    if let Some((cv, at, body)) = cache.as_ref() {
        if *at >= asked || (*cv == v && at.elapsed().as_millis() < 1000) {
            return body.clone();
        }
    }
    let at = std::time::Instant::now();
    let body = axum::body::Bytes::from(json!({"ok": true, "result": snapshot(engine)}).to_string());
    *cache = Some((v, at, body.clone()));
    body
}

// ---------------------------------------------------------------- digest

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
