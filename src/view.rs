//! Read models for the dashboard: one snapshot call with everything a human needs to see the
//! environment at a glance, plus ingestion/storage/compaction metrics.

use crate::engine::{bare, percentile, Engine};
use crate::analyze::FileInfo;
use crate::index::Index;
use crate::model::*;
use crate::sync::RwLock;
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
        "problems": engine.problems(),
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
        let att = crate::attention::queue_in(engine, s, &labels);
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
            "impact": (*crate::impact::impact_for(engine, s, &labels)).clone(),
            "attention_total": att.len(),
            "attention": att.into_iter().take(150).collect::<Vec<_>>(),
        })
    });
    out["traces"] = json!(traces);
    out["metrics"] = metrics;
    out["wakes"] = json!(engine.wakes.lock().unwrap().runs.values().cloned().collect::<Vec<_>>());
    out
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
    let evs: Vec<&Event> = evs.iter().map(|e| &**e).filter(|e| crate::history::event_agent(e).as_deref() == Some(id)).collect();
    engine.survey(|s| {
        let Some(a) = s.agents.get(id) else { return json!({"error": "no such agent"}) };
        let labels = display_labels(s);
        let me = labels.get(id).cloned().unwrap_or(id.to_string());
        let mut attention = crate::attention::items_in(engine, s, &labels);
        attention.retain(|item| item["agents"].as_array().is_some_and(|x| x.iter().any(|v| v == id)));
        let coupled: Vec<Value> = crate::impact::impact_for(engine, s, &labels)["links"].as_array().into_iter().flatten().filter_map(|link| coupling(link, &me)).collect();
        let timeline = evs.iter().filter(|e| !matches!(e.body, Body::Notified { .. } | Body::Acked { .. })).take(60);
        let timeline: Vec<Value> = timeline.map(|e| json!({"seq": e.seq, "ts": e.ts, "kind": e.body.kind(), "text": crate::history::describe(s, e)})).collect();
        // its work
        let dirty: BTreeSet<&str> = a.worktree.as_ref().and_then(|w| s.worktrees.get(w)).into_iter().flat_map(|w| &w.dirty).map(|d| d.path.as_str()).collect();
        let touched = || s.touches.iter().filter_map(|(r, by)| Some((bare(r), by.get(id)?)));
        let mut files: Vec<Value> = touched().filter(|(_, t)| t.last_write > 0).map(|(file, t)| json!({"file": file, "edits": t.writes, "last": t.last_write, "uncommitted": dirty.contains(file.as_str())})).collect();
        files.sort_by_key(|f| std::cmp::Reverse(f["last"].as_i64()));
        let read: Vec<String> = touched().filter(|(_, t)| t.last_read > 0 && t.last_write == 0).map(|(file, _)| file).take(30).collect();
        let commits: Vec<&CommitRec> = s.commits.iter().filter(|c| c.agent.as_deref() == Some(id)).collect();
        // problems: the first agent of one caused it, the others got it
        let caused = s.conflicts.values().filter(|c| c.agents.first().is_some_and(|x| x == id)).count();
        let received = s.conflicts.values().filter(|c| c.agents.iter().skip(1).any(|x| x == id)).count();
        let resolved: Vec<&Conflict> = s.conflicts.values().filter(|c| c.resolved_by.as_deref() == Some(id)).collect();
        let adapt: Vec<Ms> = resolved.iter().filter(|c| c.kind == "dependency").filter_map(|c| Some(c.resolved_at? - c.created)).collect();
        let waiting = s.pending_for(id);
        json!({
            "id": id, "label": me, "kind": a.kind, "status": a.status, "branch": a.branch, "worktree": a.worktree, "paused": a.paused,
            "first_seen": a.first_seen, "last_seen": a.last_seen,
            "intention": a.intention, "last_tool": stats.last_tool, "last_target": bare(&stats.last_target), "last_ts": stats.last_ts,
            "waiting": waiting.iter().map(|n| json!({"text": n.text, "severity": n.severity, "at": n.created})).collect::<Vec<_>>(),
            "attention": attention,
            "coupled": coupled,
            "files": files, "read": read,
            "commits": commits,
            "locks": s.claims.values().filter(|c| c.agent == id).collect::<Vec<_>>(),
            "tasks": s.tasks.values().filter(|t| t.assignee.as_deref() == Some(id) || t.created_by == id).collect::<Vec<_>>(),
            "told": told(s, id, &evs),
            "decisions": s.decisions.values().filter(|d| d.by == id).collect::<Vec<_>>(),
            "notes": s.memories.values().filter(|m| m.provenance.first().is_some_and(|p| p == id)).collect::<Vec<_>>(),
            "timeline": timeline,
            "tool_calls": traces,
            "wake": engine.wakes.lock().unwrap().runs.get(id).cloned(),
            "stats": {
                "session_ms": a.last_seen - a.first_seen,
                "active_ms": active_ms,
                "quiet_for_ms": now - a.last_seen,
                "uncommitted": dirty.len(),
                "commits": commits.len(),
                "problems_caused": caused,
                "problems_received": received,
                "self_resolved": resolved.len(),
                "adapt_ms_avg": (!adapt.is_empty()).then(|| adapt.iter().sum::<Ms>() / adapt.len() as Ms),
                "failed_calls": stats.errors,
                "calls": stats.tool_calls,
                "waiting": waiting.len(),
            },
        })
    })
}

/// A link of the impact map as `me` sees it: whom its work affects, or whose affects it.
fn coupling(link: &Value, me: &str) -> Option<Value> {
    let (direction, other) = if link["a"] == me { ("affects", &link["b"]) } else if link["b"] == me { ("affected by", &link["a"]) } else { return None };
    let state = match link["conflicts"].get(0) {
        Some(c) if c["status"] == "open" => "not adapted yet",
        Some(_) => "adapted",
        None if link["change"].is_null() => "no change yet",
        None => "changed",
    };
    Some(json!({"direction": direction, "agent": other, "file": link["r"], "dependent": link["d"], "via": link["via"], "state": state, "change": link["change"]}))
}

/// What an agent was told lately, and what it did right after. `events`: its own, the latest first.
fn told(s: &State, agent: &str, events: &[&Event]) -> Vec<Value> {
    let acts = |e: &&&Event| matches!(e.body, Body::Touched { .. } | Body::Commit { .. } | Body::Intention { .. } | Body::DecisionRecorded { .. } | Body::MemoryStored { .. } | Body::TaskChanged { .. } | Body::ConflictResolved { .. });
    let mut news: Vec<&Notification> = s.notifications.values().filter(|n| n.agent == agent).collect();
    news.sort_by_key(|n| std::cmp::Reverse(n.created));
    let line = |n: &Notification| {
        let at = id_seq(&n.id).unwrap_or(0);
        let then = events.iter().take_while(|e| e.seq > at).filter(acts).last();
        json!({"text": n.text, "severity": n.severity, "at": n.created, "sent": n.acked, "then": then.map(|e| json!({"text": crate::history::describe(s, e), "ts": e.ts}))})
    };
    news.into_iter().take(30).map(line).collect()
}

// ---------------------------------------------------------------- file page

pub fn file_view(engine: &Engine, res: &str) -> Value {
    let evs = engine.history_before(u64::MAX / 2, 5000);
    engine.survey(|s| {
        let labels = display_labels(s);
        let sheet = crate::impact::impact_for(engine, s, &labels)["files"].as_array().and_then(|f| f.iter().find(|x| x["res"] == bare(res).as_str()).cloned());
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
        // (the index has no order of its own)
        let copies: BTreeMap<&String, &FileInfo> = idx.files.get(res).into_iter().flatten().map(|(wt, f)| (wt, &**f)).collect();
        let version = |(wt, f): (&&String, &&FileInfo)| {
            let w = s.worktrees.get(*wt);
            json!({"worktree": w.map(|w| &w.name).unwrap_or(wt), "branch": w.map(|w| &w.branch), "hash": f.hash, "api": f.contract})
        };
        let versions: Vec<Value> = copies.iter().map(version).collect();
        // the public API as most of the copies have it
        let mut apis: BTreeMap<&BTreeSet<String>, usize> = BTreeMap::new();
        for f in copies.values() {
            *apis.entry(&f.exports).or_default() += 1;
        }
        let api = apis.into_iter().max_by_key(|(_, n)| *n).map(|(api, _)| api);
        json!({"res": bare(res), "id": res, "sheet": sheet, "history": history, "versions": versions, "api": api.into_iter().flatten().collect::<Vec<_>>()})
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
