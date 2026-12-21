//! The internal API: one method table shared by HTTP (`POST /v1/rpc`), the MCP server and the CLI.
//! Writes go through `Engine::commit`, so atomicity (claims, task claiming) comes from the single
//! writer: checks and the append happen under one lock via `commit_if`.

pub use crate::callers::caller;
use crate::engine::{short, Engine};
use crate::hooks;
use crate::index::{file_res, Dependent};
use crate::memory;
use crate::model::*;
use crate::reactor::{because, clip};
use crate::words::{line, quote, quote_to};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

type R = Result<Value, String>;

fn ps<'a>(p: &'a Value, k: &str) -> Option<&'a str> {
    p.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}
fn req<'a>(p: &'a Value, k: &str) -> Result<&'a str, String> {
    ps(p, k).ok_or_else(|| format!("missing '{k}'"))
}
fn list(p: &Value, k: &str) -> Vec<String> {
    match p.get(k) {
        Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect(),
        Some(Value::String(s)) if !s.is_empty() => s.split(',').map(|x| x.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        _ => vec![],
    }
}

/// The agent a view is asked about: `about` when it is given (MCP: there `agent` is the caller),
/// `""` for all of them, else `agent`.
fn about(p: &Value) -> Option<&str> {
    ps(p, if p.get("about").is_some() { "about" } else { "agent" })
}

/// Turn a user-facing resource reference into a resource id. Paths are resolved against the
/// caller's worktree; ids (`file:`, `api:`, `doc:` …) pass through; `*` suffix keeps globs.
pub fn resolve_res(engine: &Engine, agent: &str, r: &str) -> String {
    if r.contains(':') && !r.starts_with('/') && !r.contains(":\\") {
        return r.to_string();
    }
    let (repo, wt) = engine.read(|s| s.agents.get(agent).map(|a| (a.repo.clone(), a.worktree.clone()))).or_else(|| engine.staged_place(agent)).unwrap_or((None, None));
    let Some(repo) = repo else {
        // a human or supervisor has no worktree: find the file among the known repositories
        let rel = r.trim_start_matches("./").trim_end_matches('*');
        let suffix = format!("/{rel}");
        let idx = engine.index.read().unwrap();
        let hit = idx.files.keys().find(|k| k.starts_with("file:") && k.ends_with(&suffix) && k[5..].split_once('/').map(|x| x.1 == rel).unwrap_or(false)).cloned();
        drop(idx);
        let hit = hit.or_else(|| engine.read(|s| s.touches.keys().chain(s.files.keys()).find(|k| k.ends_with(&suffix)).cloned()));
        return match hit {
            Some(h) if r.ends_with('*') => format!("{h}*"),
            Some(h) => h,
            None => engine.read(|s| s.agents.values().find_map(|a| a.repo.clone())).map(|repo| file_res(&repo, r.trim_start_matches("./"))).unwrap_or_else(|| format!("file:{r}")),
        };
    };
    let mut rel = r.to_string();
    if let Some(wt) = &wt {
        if let Some(x) = r.strip_prefix(&format!("{wt}/")) {
            rel = x.to_string();
        }
    }
    file_res(&repo, rel.trim_start_matches("./"))
}

fn res_list(engine: &Engine, agent: &str, p: &Value, k: &str) -> Vec<String> {
    list(p, k).iter().map(|r| resolve_res(engine, agent, r)).collect()
}

/// The paths and ids a call names are shown to everyone they concern, as names and not as
/// someone's words: what could not be one is refused.
fn names_only(method: &str, p: &Value) -> Result<(), String> {
    const MAX: usize = 1_000;
    let edge: &[&str] = if method.starts_with("edge.") { &["from", "to"] } else { &[] };
    for r in ["resources", "anchors", "scope"].iter().chain(edge).flat_map(|k| list(p, k)) {
        if r.chars().count() > MAX || r.contains(|c: char| c.is_control() || c == '"' || c == '\u{2028}' || c == '\u{2029}') {
            return Err(format!("{} is not a path or an id: one line without quotes, at most {MAX} characters", quote_to(&r, 60)));
        }
    }
    Ok(())
}

/// Operations that must not be acknowledged before the log holds them.
const DURABLE: &[&str] = &[
    "claim.acquire", "claim.release", "task.create", "task.claim", "task.update", "decision.record", "decision.status", "memory.remember", "memory.status",
    "agent.control", "lock.freeze", "note.send", "conflict.resolve", "conflict.open", "edge.add", "edge.remove", "attention.snooze",
];

/// On an edge these are decided by the cloud (claims, tasks, interventions, shared knowledge);
/// everything else is answered from the local replica, and hook facts flow through the outbox.
const FORWARD: &[&str] = &[
    "intent.set", "claim.acquire", "claim.release", "task.create", "task.claim", "task.update", "decision.record", "decision.status", "memory.remember", "memory.status",
    "edge.add", "edge.remove", "conflict.resolve", "conflict.open", "note.send", "state.report", "agent.control", "agent.wake", "attention.snooze", "lock.freeze",
];

fn forward(engine: &Engine, f: &crate::edge::Follower, method: &str, p: &Value) -> R {
    let mut q = if p.is_object() { p.clone() } else { json!({}) };
    if let Some(cwd) = ps(p, "cwd") {
        q["cwd"] = json!(engine.ns(cwd));
    }
    let kind = ps(p, "kind").unwrap_or("agent");
    if kind != "human" && kind != "supervisor" && ps(p, "agent").is_none() && ps(p, "by").is_none() {
        q["agent"] = json!(caller(engine, p)?);
    }
    // a process number means something on this machine only
    if let Some(o) = q.as_object_mut() {
        o.remove("process");
    }
    f.rpc(method, q)
}

pub fn call(engine: &Arc<Engine>, method: &str, p: &Value) -> R {
    let mut clean = p.clone();
    crate::secrets::redact_json(&mut clean);
    let p = &clean;
    if FORWARD.contains(&method) {
        let f = engine.follower.lock().unwrap().clone();
        if let Some(f) = f {
            // the cloud decides; the registration goes ahead so the cloud knows the agent
            return forward(engine, &f, method, p);
        }
    }
    let r = engine.with_staged_callers(|| call_inner(engine, method, p))?;
    if DURABLE.contains(&method) && !engine.wait_durable(engine.version(), 3_000) {
        return Err("decided, but storage did not confirm it in time — treat it as not done and retry".into());
    }
    Ok(r)
}

fn call_inner(engine: &Arc<Engine>, method: &str, p: &Value) -> R {
    engine.metrics.rpc.fetch_add(1, Relaxed);
    names_only(method, p)?;
    match method {
        "state.snapshot" => Ok(crate::view::snapshot(engine)),
        // the raw log, for edge replicas
        "log.snapshot" => {
            engine.wait_durable(engine.version(), 3_000);
            Ok(engine.read(|s| json!({"state": s, "version": s.version, "boot": engine.started})))
        }
        // `state up`: index every worktree of the repository here and show what State sees
        "debug.hooks" => Ok(json!(engine.live.lock().unwrap().shapes.iter().cloned().collect::<Vec<_>>())),
        "repo.scan" => {
            let cwd = req(p, "cwd")?;
            let info = engine.git_info(cwd).ok_or("not a git repository")?;
            let list = std::process::Command::new("git").arg("-C").arg(&info.root).args(["worktree", "list", "--porcelain"]).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
            let mut paths: Vec<String> = list.lines().filter_map(|l| l.strip_prefix("worktree ")).map(|s| s.to_string()).collect();
            if paths.is_empty() {
                paths.push(info.root.clone());
            }
            let mut wts = Vec::new();
            for path in paths {
                if let Some(i) = engine.git_info(&path) {
                    let bodies = crate::git::index_worktree(engine, &i);
                    if !bodies.is_empty() {
                        let _ = engine.commit("git", None, bodies);
                    }
                    // on the dashboard's Branches page before any agent comes
                    engine.request_scan(&i.toplevel);
                    wts.push(json!({"branch": i.branch, "path": i.toplevel}));
                }
            }
            let idx = engine.index.read().unwrap();
            let prefix = format!("file:{}/", info.repo);
            let files: Vec<&String> = idx.files.keys().filter(|r| r.starts_with(&prefix)).collect();
            let (mut links, mut examples, mut imports) = (0usize, Vec::new(), Vec::new());
            for r in &files {
                for d in idx.dependencies(r) {
                    links += 1;
                    if let Some(api) = d.via.strip_prefix("calls ") {
                        if examples.len() < 3 && d.resource.starts_with("file:") {
                            examples.push(json!([short(r), api, short(&d.resource)]));
                        }
                    } else if imports.len() < 3 && d.resource.starts_with("file:") {
                        imports.push(json!([short(r), "imports", short(&d.resource)]));
                    }
                }
            }
            // HTTP calls across files say the most; imports fill in when there are none
            examples.extend(imports.into_iter().take(3usize.saturating_sub(examples.len())));
            Ok(json!({"project": crate::git::project_name(&info.repo), "worktrees": wts, "files": files.len(), "links": links, "examples": examples}))
        }
        "log.after" => {
            let since = p.get("since").and_then(|v| v.as_u64()).unwrap_or(0);
            let limit = p.get("limit").and_then(|v| v.as_u64()).unwrap_or(2000).min(10_000) as usize;
            // what the caller just did is in the answer: a remote log confirms it within milliseconds.
            // Then only what the log holds: a replica must never get ahead of what survives a restart
            engine.wait_durable(engine.version(), 3_000);
            let durable = engine.durable_seq();
            let evs = engine.history_after(since, limit);
            Ok(json!({
                "events": evs.iter().filter(|e| e.seq <= durable).map(|e| serde_json::to_value(&**e).unwrap_or_default()).collect::<Vec<_>>(),
                "version": durable,
                "boot": engine.started,
            }))
        }
        // blocking long-poll for in-process callers (remote MCP); HTTP clients get the async one
        "state.wait" => {
            let since = p.get("since").and_then(|v| v.as_u64()).unwrap_or(0);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(p.get("timeout_s").and_then(|v| v.as_u64()).unwrap_or(25).min(55));
            // only what the log holds counts as a change (spec LOG-10)
            while engine.durable_seq() <= since && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            let c = changes(engine, &json!({"agent": p.get("agent"), "kind": p.get("kind"), "cwd": p.get("cwd"), "process": p.get("process"), "since": since}))?;
            Ok(json!({"version": engine.durable_seq(), "changes": c["changes"], "total": c["total"], "attention": crate::view::attention(engine).len()}))
        }
        "state.graph" => {
            let idx = engine.index.read().unwrap();
            Ok(engine.read(|s| crate::view::graph(&idx, s)))
        }
        "state.overview" => overview(engine, p),
        "state.changes" => changes(engine, p),
        "state.sync" => sync(engine, p),
        "events" => events(engine, p),
        "metrics" => Ok(crate::view::metrics(engine)),
        // what an operator seat has not heard yet (feed.rs): `mode` "all" when its human just
        // wrote, otherwise what an agent wrote to them now and the rest once per `every_min`
        "feed.take" => {
            let key = match ps(p, "seat") {
                Some(k) => k.to_string(),
                None => crate::feed::seat_key(engine, ps(p, "cwd").ok_or("missing 'cwd' (or 'seat')")?),
            };
            let mode = match ps(p, "mode") {
                Some("all") => crate::feed::Mode::All,
                _ => crate::feed::Mode::Due(p.get("every_min").and_then(|v| v.as_f64()).map(|m| (m * 60_000.0) as Ms).unwrap_or_else(crate::feed::every_ms)),
            };
            // `open: false` (the MCP server, for its replies): only a seat that is already open
            let open = p.get("open").and_then(|v| v.as_bool()).unwrap_or(true);
            Ok(crate::feed::take(engine, &key, mode, None, open).unwrap_or_else(|| json!({"text": "", "messages": 0, "fyi": 0, "version": engine.durable_seq()})))
        }
        "state.value" => Ok(crate::view::value(engine, p.get("days").and_then(|v| v.as_f64()).unwrap_or(7.0))),
        "agent.whoami" => Ok(json!({"agent": caller(engine, p)?})),
        "agents.list" => Ok(engine.read(|s| json!(s.agents.values().collect::<Vec<_>>()))),
        "intent.set" => {
            let agent = caller(engine, p)?;
            let text = req(p, "text")?.to_string();
            let resources = res_list(engine, &agent, p, "resources");
            engine.commit(&agent, None, vec![Body::Intention { agent: agent.clone(), text, resources, source: "declared".into(), plan: vec![] }])?;
            Ok(json!({"ok": true, "notes": pending_text(engine, &agent)}))
        }
        "claim.acquire" => claim_acquire(engine, p),
        "claim.release" => claim_release(engine, p),
        "task.create" => {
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
                note: None,
            };
            let c = engine.commit(&agent, ps(p, "idem").map(|s| s.to_string()), vec![Body::TaskCreated { task }])?;
            Ok(json!({"id": c.first_id("task"), "duplicate": c.duplicate}))
        }
        "task.claim" => task_claim(engine, p),
        "task.text" => {
            let me = caller(engine, p).unwrap_or_default();
            let text = task_text(engine, &me);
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
        "task.update" => {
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
        "task.list" => Ok(engine.read(|s| {
            let st = ps(p, "status");
            json!(s.tasks.values().filter(|t| st.map(|x| t.status == x).unwrap_or(true)).collect::<Vec<_>>())
        })),
        "decision.record" => decision_record(engine, p),
        "decision.status" => {
            let agent = caller(engine, p)?;
            let id = req(p, "id")?.to_string();
            let status = req(p, "status")?.to_string();
            if !["active", "superseded", "revoked", "rejected"].contains(&status.as_str()) {
                return Err("status must be active|superseded|revoked|rejected".into());
            }
            if !engine.read(|s| s.decisions.contains_key(&id)) {
                return Err(format!("no decision {id}"));
            }
            engine.commit(&agent, None, vec![Body::DecisionStatus { id, status, by: Some(agent.clone()) }])?;
            Ok(json!({"ok": true}))
        }
        "decision.list" => Ok(engine.read(|s| {
            let all = p.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
            json!(s.decisions.values().rev().filter(|d| all || d.status == "active").collect::<Vec<_>>())
        })),
        "memory.remember" => remember(engine, p),
        // an MCP server's stdin closed: end the agent that exists only through that server
        "mcp.closed" => Ok(json!({"ended": crate::callers::closed(engine, p)?})),
        "memory.recall" => recall(engine, p),
        "memory.status" => {
            let agent = caller(engine, p)?;
            let id = req(p, "id")?.to_string();
            let status = req(p, "status")?.to_string();
            if !["active", "stale", "invalid", "archived"].contains(&status.as_str()) {
                return Err("status must be active|stale|invalid|archived (active restores an archived note)".into());
            }
            // verifying a note re-anchors it to the current contract of its resources
            let anchors = if status == "active" {
                let m = engine.read(|s| s.memories.get(&id).cloned()).ok_or(format!("no memory {id}"))?;
                Some(m.anchors.iter().map(|a| anchor_now(engine, &agent, &a.resource)).collect())
            } else {
                None
            };
            engine.commit(&agent, None, vec![Body::MemoryStatus { id, status, reason: ps(p, "reason").unwrap_or("manual").to_string(), anchors }])?;
            Ok(json!({"ok": true}))
        }
        "edge.add" | "edge.remove" => {
            let agent = caller(engine, p)?;
            let edge = Edge {
                from: resolve_res(engine, &agent, req(p, "from")?),
                rel: ps(p, "rel").unwrap_or("depends_on").to_string(),
                to: resolve_res(engine, &agent, req(p, "to")?),
                by: agent.clone(),
            };
            engine.commit(&agent, None, vec![Body::EdgeSet { edge, removed: method == "edge.remove" }])?;
            Ok(json!({"ok": true}))
        }
        "deps.of" => {
            let agent = caller(engine, p).unwrap_or_default();
            let res = resolve_res(engine, &agent, req(p, "resource")?);
            let idx = engine.index.read().unwrap();
            let fmt = |v: BTreeSet<Dependent>| v.into_iter().map(|d| json!({"resource": d.resource, "via": d.via})).collect::<Vec<_>>();
            Ok(json!({"resource": res, "depends_on": fmt(idx.dependencies(&res)), "dependents": fmt(idx.dependents(&res))}))
        }
        "notify.list" => {
            let agent = caller(engine, p)?;
            Ok(engine.read(|s| json!(s.pending_for(&agent))))
        }
        "notify.ack" => {
            let agent = caller(engine, p)?;
            let mut ids = list(p, "ids");
            if ids.is_empty() {
                ids = engine.read(|s| s.pending_for(&agent).iter().map(|n| n.id.clone()).collect());
            }
            engine.commit(&agent, None, vec![Body::Acked { agent: agent.clone(), ids: ids.clone() }])?;
            Ok(json!({"acked": ids.len()}))
        }
        "conflict.resolve" => {
            let agent = caller(engine, p)?;
            let id = req(p, "id")?.to_string();
            let open = engine.read(|s| s.conflicts.get(&id).map(|c| c.status == "open"));
            match open {
                None => return Err(format!("no conflict {id}")),
                Some(false) => return Ok(json!({"ok": true, "already": true})),
                _ => {}
            }
            engine.commit(&agent, None, vec![Body::ConflictResolved { id, by: agent.clone(), note: ps(p, "note").unwrap_or("").to_string() }])?;
            Ok(json!({"ok": true}))
        }
        "conflict.open" => {
            let agent = caller(engine, p)?;
            let refs = list(p, "refs");
            let kind = ps(p, "conflict_kind").or_else(|| ps(p, "kind")).unwrap_or("issue").to_string();
            let key = format!("manual:{kind}:{}", refs.join(","));
            if let Some(c) = engine.read(|s| s.open_conflict_by_key(&key).map(|c| c.id.clone())) {
                return Ok(json!({"id": c, "duplicate": true}));
            }
            let mut agents = vec![agent.clone()];
            agents.extend(list(p, "agents"));
            let c = Conflict {
                id: String::new(),
                key,
                kind,
                severity: ps(p, "severity").unwrap_or("warn").to_string(),
                title: req(p, "title")?.to_string(),
                detail: ps(p, "detail").unwrap_or("").to_string(),
                agents,
                resources: res_list(engine, &agent, p, "resources"),
                refs,
                status: "open".into(),
                created: now_ms(),
                resolved_by: None,
                resolution: None,
                resolved_at: None,
                check: None,
            };
            let ev = engine.commit(&agent, None, vec![Body::ConflictOpened { conflict: c }])?;
            let id = ev.events.iter().find_map(|e| if let Body::ConflictOpened { conflict } = &e.body { Some(conflict.id.clone()) } else { None });
            Ok(json!({"id": id}))
        }
        "note.send" => {
            // from a human in the dashboard or an operator, or from an agent (as itself)
            let (from, actor) = match ps(p, "from") {
                Some(f) => (f.to_string(), f.to_string()),
                None => {
                    let who = operator(engine, p)?;
                    // an agent speaks as itself: State cannot tell whether its human asked for
                    // the message, so only operators and the dashboard speak for the human
                    let (from, actor) = if who == "supervisor" {
                        ("the supervisor".to_string(), who)
                    } else if ps(p, "by").is_some() {
                        (format!("the human ({})", who.trim_start_matches("human ")), who)
                    } else {
                        let me = caller(engine, p)?;
                        if crate::reactor::is_operator(&me) { (format!("the human ({})", who.trim_start_matches("human ")), who) } else { (engine.read(|s| s.agent_label(&me)), me) }
                    };
                    (from, actor)
                }
            };
            let text = req(p, "text")?.to_string();
            // refused, not cut: the sender can still say it in another way
            let long = text.chars().count();
            if long > crate::words::MESSAGE {
                return Err(format!("the message has {long} characters and at most {} are delivered: send the point of it, and put the rest in a file or in a task's detail and name it", crate::words::MESSAGE));
            }
            let targets: Vec<Option<String>> = match ps(p, "to") {
                None | Some("all") | Some("everyone") => vec![None],
                // a question only the person can answer: it reaches them through their assistant
                // and the dashboard (feed.rs), never as an agent's notification
                Some(t) if ["human", "the human", "user", "the user", "operator"].contains(&t.to_lowercase().as_str()) => vec![Some("human".to_string())],
                Some(t) => {
                    let found = resolve_agents(engine, t);
                    if found.is_empty() {
                        return Err(format!("no active agent matches '{t}'"));
                    }
                    if found.len() > 1 && !p.get("all_matching").and_then(|v| v.as_bool()).unwrap_or(false) {
                        let names: Vec<String> = engine.read(|s| found.iter().map(|a| format!("{a} ({})", s.agent_label(a))).collect());
                        return Err(format!("'{t}' matches several agents: {}. Use an exact id, or all_matching=true", names.join(", ")));
                    }
                    found.into_iter().map(Some).collect()
                }
            };
            let n = targets.len();
            let bodies = targets.into_iter().map(|to| Body::Note { from: from.clone(), to, text: text.clone() }).collect();
            engine.commit(&actor, None, bodies)?;
            Ok(json!({"ok": true, "text": format!("Sent to {}.", if n == 1 && ps(p, "to").is_some() { ps(p, "to").unwrap().to_string() } else { "every active agent".into() })}))
        }
        "events.search" => {
            // the Activity page as text: stories that match a query, a type, an agent and a period
            let period = ps(p, "period").unwrap_or("today");
            let since = now_ms() - match period { "hour" => 3600_000, "week" => 7 * 86_400_000, _ => 86_400_000 };
            let kinds: Option<Vec<&str>> = match ps(p, "type").unwrap_or("all") {
                "problems" => Some(vec!["conflict_opened", "conflict_resolved", "conflict_joined"]),
                "api" => Some(vec!["contract_changed"]),
                "decisions" | "knowledge" => Some(vec!["decision_recorded", "decision_status", "memory_stored", "memory_status"]),
                "commits" => Some(vec!["commit"]),
                "messages" => Some(vec!["note", "notified", "wake", "agent_control"]),
                "tasks" | "work" => Some(vec!["task_created", "task_changed", "claim_acquired", "claim_released"]),
                "files" => Some(vec!["touched"]),
                _ => None,
            };
            let agent = about(p).and_then(|a| resolve_agents(engine, a).into_iter().next().or_else(|| engine.read(|s| s.agents.contains_key(a).then(|| a.to_string()))));
            let q = ps(p, "query").unwrap_or("").to_lowercase();
            let evs = engine.history_before(u64::MAX / 2, 20_000);
            let lines = engine.read(|s| {
                // group into stories: an event and everything that followed from it
                let mut stories: Vec<(Seq, Ms, String, Vec<String>, bool)> = Vec::new();
                let mut at: std::collections::HashMap<Seq, usize> = Default::default();
                for e in evs.iter().rev().filter(|e| e.ts >= since && !matches!(e.body, Body::Acked { .. } | Body::Snoozed { .. } | Body::WorktreeState { .. })) {
                    let text = describe(s, e);
                    let hit = kinds.as_ref().map(|k| k.contains(&e.body.kind())).unwrap_or(true)
                        && agent.as_ref().map(|a| event_agent(e).as_deref() == Some(a.as_str())).unwrap_or(true)
                        && (q.is_empty() || text.to_lowercase().contains(&q));
                    let root = e.cause.unwrap_or(e.seq);
                    match at.get(&root) {
                        Some(&i) => {
                            stories[i].3.push(text);
                            stories[i].4 |= hit;
                        }
                        None => {
                            at.insert(root, stories.len());
                            stories.push((root, e.ts, text, vec![], hit));
                        }
                    }
                }
                stories.into_iter().rev().filter(|x| x.4).take(40).map(|(_, ts, head, kids, _)| {
                    let hhmm = { let secs = ts / 1000; format!("{:02}:{:02} UTC", (secs / 3600) % 24, (secs / 60) % 60) };
                    if kids.is_empty() { format!("- {hhmm} {head}") } else { format!("- {hhmm} {head}\n    → {}", kids.iter().take(4).cloned().collect::<Vec<_>>().join("\n    → ")) }
                }).collect::<Vec<_>>()
            });
            let url = format!("{}/#activity", dashboard_url());
            Ok(json!({"text": if lines.is_empty() { "Nothing matches.".to_string() } else { format!("{} matching stor{} (newest first):\n{}\nOpen in the dashboard: {url}", lines.len(), if lines.len() == 1 { "y" } else { "ies" }, lines.join("\n")) }}))
        }
        "branch.report" => {
            // one branch, for an operator: verdict, commits ahead/behind, what is not committed
            let wt = match (ps(p, "branch"), about(p)) {
                (Some(b), _) => engine.read(|s| s.worktrees.values().find(|w| w.branch == b || w.name == b || w.path == b).map(|w| w.path.clone())),
                (None, Some(a)) => resolve_agents(engine, a).into_iter().next().and_then(|id| engine.read(|s| s.agents.get(&id).and_then(|x| x.worktree.clone()))),
                _ => None,
            }
            .ok_or("name a branch (or an agent) that state knows")?;
            let log = if engine.remote {
                // no git here: what the edge reported is enough for the verdict
                let w = engine.read(|s| s.worktrees.get(&wt).cloned()).ok_or("unknown worktree")?;
                json!({"worktree": w, "base": w.base, "ahead": [], "behind": []})
            } else {
                call(engine, "branch.log", &json!({"worktree": wt}))?
            };
            let w = &log["worktree"];
            let open: Vec<String> = engine.read(|s| s.conflicts.values().filter(|c| c.status == "open" && w["agent"].as_str().map(|a| c.agents.iter().any(|x| x == a)).unwrap_or(false)).map(|c| c.title.clone()).collect());
            let dirty: Vec<String> = w["dirty"].as_array().map(|d| d.iter().filter_map(|x| x["path"].as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
            let behind = w["behind"].as_u64().unwrap_or(0);
            let mut why = Vec::new();
            if !dirty.is_empty() { why.push(format!("{} uncommitted file(s): {}", dirty.len(), dirty.join(", "))); }
            let trial = w["trial"]["files"].as_array().map(|f| f.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>());
            let base = log["base"].as_str().unwrap_or("base");
            match &trial {
                Some(f) if !f.is_empty() => why.push(format!("collides with {base} on {}", f.join(", "))),
                // tried, and git can merge it: being behind is no reason to wait
                Some(_) => {}
                None if behind > 0 => why.push(format!("{behind} commit(s) behind {base}")),
                None => {}
            }
            why.extend(open.iter().map(|t| format!("open problem: {t}")));
            let commits = |k: &str| log[k].as_array().map(|a| a.iter().map(|c| format!("  {} {}", &c["sha"].as_str().unwrap_or("")[..7.min(c["sha"].as_str().unwrap_or("").len())], c["subject"].as_str().unwrap_or(""))).collect::<Vec<_>>().join("\n")).unwrap_or_default();
            let agent = w["agent"].as_str().map(|a| engine.read(|s| s.agent_label(a))).unwrap_or("nobody".into());
            let text = format!(
                "Branch {} (folder {}, agent {}) — {}\n{} commit(s) ahead of {}, {} behind.{}{}{}\nOpen in the dashboard: {}/#branch/{}",
                w["branch"].as_str().unwrap_or(""), w["name"].as_str().unwrap_or(""), agent,
                if why.is_empty() { "looks safe to merge".to_string() } else { format!("check before merging: {}", why.join("; ")) },
                w["ahead"], log["base"].as_str().unwrap_or("base"), behind,
                if log["ahead"].as_array().map(|a| !a.is_empty()).unwrap_or(false) { format!("\nIts commits:\n{}", commits("ahead")) } else { String::new() },
                if log["behind"].as_array().map(|a| !a.is_empty()).unwrap_or(false) { format!("\nMissing from it:\n{}", commits("behind")) } else { String::new() },
                if dirty.is_empty() { String::new() } else { format!("\nNot committed: {}", dirty.join(", ")) },
                dashboard_url(), urlenc(&wt)
            );
            Ok(json!({"text": text}))
        }
        "digest" => {
            let mut q = p.clone();
            q["agent"] = json!(about(p));
            if let Some(a) = about(p) {
                if let Some(id) = resolve_agents(engine, a).into_iter().next().or_else(|| engine.read(|s| s.agents.contains_key(a).then(|| a.to_string()))) {
                    q["agent"] = json!(id);
                }
            }
            let d = crate::view::digest(engine, &q);
            if ps(p, "format") == Some("text") {
                Ok(json!({"text": d["text"]}))
            } else {
                Ok(d)
            }
        }
        // never run git on a cloud server: the paths come from edges
        "branch.diff" | "branch.log" if engine.remote => Err("this needs the machine the branch is on (ask its edge, or use state_branch)".into()),
        "branch.log" => {
            let wt = req(p, "worktree")?.to_string();
            let w = engine.read(|s| s.worktrees.get(&wt).cloned()).ok_or("unknown worktree")?;
            let base = if w.base.is_empty() { "HEAD".to_string() } else { w.base.clone() };
            let run = |args: &[&str]| crate::git::command(&wt).args(args).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
            let parse = |out: String| -> Vec<Value> {
                out.split('\u{1e}').filter(|r| !r.trim().is_empty()).filter_map(|rec| {
                    let mut lines = rec.lines();
                    let f: Vec<&str> = lines.next()?.split('\u{1f}').collect();
                    if f.len() < 4 { return None; }
                    let files: Vec<&str> = lines.map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
                    Some(json!({"sha": f[0], "author": f[1], "ts": f[2].parse::<i64>().unwrap_or(0) * 1000, "subject": f[3], "files": files}))
                }).collect()
            };
            let fmt = "--format=%x1e%H%x1f%an%x1f%at%x1f%s";
            let ahead = parse(run(&["log", &format!("{base}..HEAD"), fmt, "--name-only", "-n", "100"]));
            let upstream = parse(run(&["log", &format!("HEAD..{base}"), fmt, "--name-only", "-n", "30"]));
            let shared = parse(run(&["log", &base, fmt, "-n", "5"]));
            Ok(json!({"worktree": w, "base": base, "ahead": ahead, "behind": upstream, "base_recent": shared}))
        }
        "state.report" => {
            if ps(p, "format") == Some("json") {
                let mut snap = crate::view::snapshot(engine);
                if let Some(o) = snap.as_object_mut() {
                    o.remove("traces");
                }
                Ok(snap)
            } else {
                Ok(json!({"text": report(engine)}))
            }
        }
        "attention" => {
            // `all`: what work that stopped left behind item by item, not one line per repository
            let items = if p["all"] == json!(true) { crate::view::attention_items(engine) } else { crate::view::attention(engine) };
            if ps(p, "format") == Some("text") {
                let lines: Vec<String> = items.iter().map(|i| {
                    let acts: Vec<String> = i["actions"].as_array().map(|a| a.iter().map(|x| format!("{} → {} {}", x["label"].as_str().unwrap_or(""), x["method"].as_str().unwrap_or(""), x["params"])).collect()).unwrap_or_default();
                    format!("- [{}] {}: {}{}{}", i["severity"].as_str().unwrap_or(""), i["kind"].as_str().unwrap_or(""), i["title"].as_str().unwrap_or(""), i["detail"].as_str().filter(|d| !d.is_empty()).map(|d| format!(" — {d}")).unwrap_or_default(), if acts.is_empty() { String::new() } else { format!("\n    actions: {}", acts.join("; ")) })
                }).collect();
                Ok(json!({"text": if lines.is_empty() { "Nothing needs attention.".to_string() } else { format!("{} item(s) need attention:\n{}\nOpen in the dashboard: {}/#home", lines.len(), lines.join("\n"), dashboard_url()) }, "count": items.len()}))
            } else {
                Ok(json!({"items": items}))
            }
        }
        "view.agent" => {
            let id = match ps(p, "id") {
                Some(i) => resolve_agents(engine, i).into_iter().next().or_else(|| engine.read(|s| s.agents.contains_key(i).then(|| i.to_string()))).ok_or(format!("no agent matches '{i}'"))?,
                None => return Err("missing 'id'".into()),
            };
            Ok(crate::view::agent_view(engine, &id))
        }
        "view.file" => {
            let agent = caller(engine, p).unwrap_or_default();
            let res = resolve_res(engine, &agent, req(p, "resource")?);
            Ok(crate::view::file_view(engine, &res))
        }
        "traces" => {
            let live = engine.live.lock().unwrap();
            let agent = ps(p, "agent");
            Ok(json!(live.traces.iter().filter(|t| agent.map(|a| t.agent == a).unwrap_or(true)).take(300).collect::<Vec<_>>()))
        }
        "agent.control" => {
            let by = operator(engine, p)?;
            let id = req(p, "id")?;
            let target = pause_targets(engine, p, id);
            let target = match target.len() {
                1 => target[0].clone(),
                0 => return Err(format!("no active agent matches '{id}'")),
                _ => return Err(format!("'{id}' matches several agents: {}; use an exact id", target.join(", "))),
            };
            let paused = p.get("paused").and_then(|v| v.as_bool()).unwrap_or(true);
            engine.commit(&by, None, vec![Body::AgentControl { agent: target.clone(), paused, by: by.clone(), reason: ps(p, "reason").unwrap_or("").to_string() }])?;
            Ok(json!({"ok": true, "text": format!("{} {}.", engine.read(|s| s.agent_label(&target)), if paused { "is paused (enforced on its next edit where hooks run)" } else { "is resumed" })}))
        }
        "agent.wake" => {
            let by = operator(engine, p)?;
            let by = crate::wakes::Operator::check(&by).ok_or(format!("{by} may not wake an agent: only the human, a person (\"human <name>\") or a supervisor may"))?;
            let id = req(p, "id")?;
            let target = pause_targets(engine, p, id);
            let target = match target.len() {
                1 => target[0].clone(),
                0 => engine.read(|s| (p.get("targets").is_none() && s.agents.contains_key(id)).then(|| id.to_string())).ok_or(format!("no agent matches '{id}'"))?,
                _ => return Err(format!("'{id}' matches several agents: {}; use an exact id", target.join(", "))),
            };
            if engine.remote {
                // the agent's machine does the waking: its edge picks this up from the log
                let text = ps(p, "text").unwrap_or("Continue where you left off.").to_string();
                engine.commit(by.as_str(), None, vec![Body::WakeRequested(crate::wakes::Request { agent: target.clone(), by: by.clone(), text })])?;
                return Ok(json!({"ok": true, "text": "Asked the agent's machine to wake it up."}));
            }
            if tokio::runtime::Handle::try_current().is_err() {
                return Err("waking needs the daemon".into());
            }
            crate::wake::wake(engine, &target, ps(p, "text").unwrap_or(""), &by)
        }
        "attention.snooze" => {
            let by = operator(engine, p)?;
            let hours = p.get("hours").and_then(|v| v.as_f64()).unwrap_or(4.0).clamp(0.1, 24.0 * 14.0);
            engine.commit(&by, None, vec![Body::Snoozed { id: req(p, "id")?.to_string(), until: now_ms() + (hours * 3600_000.0) as Ms, by: by.clone() }])?;
            Ok(json!({"ok": true}))
        }
        "branch.diff" => {
            // what a worktree holds that is not committed: stat, untracked files and the patch
            let wt = match ps(p, "worktree") {
                Some(w) => w.to_string(),
                None => {
                    let id = req(p, "agent")?;
                    engine.read(|s| s.agents.get(id).and_then(|a| a.worktree.clone())).ok_or("that agent has no worktree")?
                }
            };
            if !engine.read(|s| s.worktrees.contains_key(&wt)) {
                return Err("unknown worktree".into());
            }
            let run = |args: &[&str]| crate::git::command(&wt).args(args).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
            let mut patch = run(&["diff", "HEAD", "--no-color"]);
            let truncated = patch.len() > 120_000;
            if truncated {
                let cut = (0..=120_000).rev().find(|i| patch.is_char_boundary(*i)).unwrap_or(0);
                patch.truncate(cut);
            }
            let untracked: Vec<String> = run(&["ls-files", "--others", "--exclude-standard"]).lines().map(|l| l.to_string()).collect();
            let w = engine.read(|s| s.worktrees.get(&wt).cloned());
            Ok(json!({"worktree": wt, "branch": w.as_ref().map(|w| w.branch.clone()), "name": w.as_ref().map(|w| w.name.clone()), "agent": w.and_then(|w| w.agent), "stat": run(&["diff", "HEAD", "--stat", "--no-color"]), "patch": patch, "truncated": truncated, "untracked": untracked}))
        }
        "lock.freeze" => {
            // a human (or supervisor) lock: agents with hooks are blocked from editing it
            let by = operator(engine, p)?;
            let mut q = p.clone();
            q["agent"] = json!(by);
            q["mode"] = json!("exclusive");
            q["force"] = json!(true);
            if let Some(a) = ps(p, "as") {
                // resolve paths against an agent's worktree when given
                let me = resolve_agents(engine, a).into_iter().next().unwrap_or_default();
                q["resources"] = json!(res_list(engine, &me, p, "resources"));
            }
            claim_acquire(engine, &q)
        }
        "hook" => {
            let kind = req(p, "kind")?.to_string();
            let payload = p.get("payload").cloned().unwrap_or(Value::Null);
            let out = hooks::handle(engine, &kind, payload.to_string().as_bytes());
            Ok(json!({"reply": out}))
        }
        _ => Err(format!("unknown method {method}")),
    }
}

/// Active agents matching an id or a piece of their name ("codex", "shop-ui").
/// The agents a pause or wake acts on: in the cloud, exactly those `Cloud::authorize` checked
/// (`targets`); else those `id` matches now.
fn pause_targets(engine: &Engine, p: &Value, id: &str) -> Vec<String> {
    match p.get("targets").and_then(|t| t.as_array()) {
        Some(checked) => checked.iter().filter_map(|a| a.as_str().map(str::to_string)).filter(|a| engine.read(|s| s.agents.contains_key(a))).collect(),
        None => resolve_agents(engine, id),
    }
}

pub(crate) fn resolve_agents(engine: &Engine, q: &str) -> Vec<String> {
    let q = q.to_lowercase();
    engine.read(|s| {
        if s.agents.contains_key(&q) {
            return vec![q.clone()];
        }
        let exact: Vec<String> = s.active_agents().filter(|a| s.agent_label(&a.id).to_lowercase() == q).map(|a| a.id.clone()).collect();
        if !exact.is_empty() {
            return exact;
        }
        s.active_agents().filter(|a| s.agent_label(&a.id).to_lowercase().contains(&q)).map(|a| a.id.clone()).collect()
    })
}

/// The whole project as text, for a human asking through their own agent.
fn report(engine: &Arc<Engine>) -> String {
    let snap = crate::view::snapshot(engine);
    let mut out = Vec::new();
    let v = snap["version"].as_u64().unwrap_or(0);
    out.push(format!("Workspace v{v}"));
    let agents: Vec<&Value> = snap["agents"].as_array().map(|a| a.iter().filter(|x| x["status"] != "ended").collect()).unwrap_or_default();
    let label = |id: &Value| snap["labels"][id.as_str().unwrap_or("")].as_str().unwrap_or("?").to_string();
    out.push(format!("\nAgents ({}):", agents.len()));
    // with many agents, the busiest first and the rest counted: the report must fit a context
    let mut agents = agents;
    agents.sort_by_key(|a| (a["status"] != "active", std::cmp::Reverse(a["editing"].as_array().map(|e| e.len()).unwrap_or(0))));
    let hidden = agents.len().saturating_sub(25);
    agents.truncate(25);
    for a in &agents {
        let intent = a["intention"]["text"].as_str().map(|t| quote_to(t, 120)).unwrap_or("no stated intention".into());
        let plan = a["intention"]["plan"].as_array().map(|p| {
            let done = p.iter().filter(|x| x["status"] == "completed").count();
            let now = p.iter().find(|x| x["status"] == "in_progress").and_then(|x| x["text"].as_str()).unwrap_or("");
            if p.is_empty() { String::new() } else { format!(" | plan {done}/{}{}", p.len(), if now.is_empty() { String::new() } else { format!(", now: {now}") }) }
        }).unwrap_or_default();
        let editing: Vec<String> = a["editing"].as_array().map(|e| e.iter().take(5).filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
        out.push(format!("- {} [{}] on {}: {}{}{}", label(&a["id"]), a["status"].as_str().unwrap_or(""), a["branch"].as_str().unwrap_or("-"), intent, plan, if editing.is_empty() { String::new() } else { format!(" | editing {}", editing.join(", ")) }));
    }
    if hidden > 0 {
        out.push(format!("- … and {hidden} more (the dashboard lists them all)"));
    }
    let links = snap["impact"]["links"].as_array().cloned().unwrap_or_default();
    if !links.is_empty() {
        out.push("\nWhere work meets:".into());
        let mut seen = BTreeSet::new();
        let total = links.len();
        for l in links {
            if seen.len() >= 20 {
                out.push(format!("- … and {} more", total - seen.len()));
                break;
            }
            let line = if l["same"] == json!(true) {
                format!("- {} {} {}; {} {} it", l["a"].as_str().unwrap_or(""), l["how_a"].as_str().unwrap_or(""), l["r"].as_str().unwrap_or(""), l["b"].as_str().unwrap_or(""), if l["via"] == "read" { "has read" } else { "also edits" })
            } else {
                format!("- {} {} {}; {} {} {} which {}", l["a"].as_str().unwrap_or(""), l["how_a"].as_str().unwrap_or(""), l["r"].as_str().unwrap_or(""), l["b"].as_str().unwrap_or(""), l["how_b"].as_str().unwrap_or(""), l["d"].as_str().unwrap_or(""), l["via"].as_str().unwrap_or(""))
            };
            let chg = l["change"]["diff"].as_str().map(|d| format!(" (contract changed: {d})")).unwrap_or_default();
            if seen.insert(line.clone()) {
                out.push(format!("{line}{chg}"));
            }
        }
    }
    let section = |title: &str, key: &str, f: &dyn Fn(&Value) -> Option<String>| -> Vec<String> {
        let items: Vec<String> = snap[key].as_array().map(|a| a.iter().filter_map(f).collect()).unwrap_or_default();
        if items.is_empty() { vec![] } else { std::iter::once(format!("\n{title} ({}):", items.len())).chain(items.into_iter().take(12)).collect() }
    };
    out.extend(section("Open conflicts", "conflicts", &|c| (c["status"] == "open").then(|| format!("- {} {} — {}", c["id"].as_str().unwrap_or(""), c["title"].as_str().unwrap_or(""), c["detail"].as_str().unwrap_or("")))));
    out.extend(section("Claims", "claims", &|c| Some(format!("- {} {} by {} ({})", c["id"].as_str()?, short(c["resource"].as_str()?), label(&c["agent"]), c["reason"].as_str().unwrap_or("")))));
    out.extend(section("Open tasks", "tasks", &|t| ["open", "claimed", "blocked"].contains(&t["status"].as_str()?).then(|| format!("- {} [{}] {}{}", t["id"].as_str().unwrap_or(""), t["status"].as_str().unwrap_or(""), t["title"].as_str().unwrap_or(""), t["assignee"].as_str().map(|a| format!(" → {}", label(&json!(a)))).unwrap_or_default()))));
    out.extend(section("Active decisions", "decisions", &|d| (d["status"] == "active").then(|| format!("- {} {}", d["id"].as_str().unwrap_or(""), d["title"].as_str().unwrap_or("")))));
    out.extend(section("Notes to verify", "memories", &|m| (m["status"] == "stale").then(|| format!("- {} {} ({})", m["id"].as_str().unwrap_or(""), m["title"].as_str().unwrap_or(""), m["status_reason"].as_str().unwrap_or("")))));
    out.extend(section("Uncommitted work", "worktrees", &|w| {
        let n = w["dirty"].as_array()?.len();
        (n > 0).then(|| format!("- {} ({}): {n} file(s)", w["name"].as_str().unwrap_or(""), w["branch"].as_str().unwrap_or("")))
    }));
    if let Ok(evs) = events(engine, &json!({"limit": 60})) {
        let lines: Vec<String> = evs.as_array().map(|a| a.iter().filter(|e| !["notified", "worktree_state", "agent_state", "touched"].contains(&e["kind"].as_str().unwrap_or(""))).take(10).map(|e| format!("- {}", e["text"].as_str().unwrap_or(""))).collect()).unwrap_or_default();
        if !lines.is_empty() {
            out.push("\nRecent:".into());
            out.extend(lines);
        }
    }
    out.push(format!("\nDashboard: {}", dashboard_url()));
    out.join("\n")
}

/// Where the dashboard lives, for links in answers to operators.
pub fn dashboard_url() -> String {
    std::env::var("STATE_PUBLIC_URL").unwrap_or_else(|_| format!("http://{}", std::env::var("STATE_ADDR").unwrap_or_else(|_| "127.0.0.1:7777".into())))
}

pub fn urlenc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Who is intervening: the dashboard sends `by` ("human"), an assistant sends its kind+cwd and
/// acts on the human's behalf. Every intervention is logged with this actor.
fn operator(engine: &Engine, p: &Value) -> Result<String, String> {
    if let Some(b) = ps(p, "by") {
        return Ok(b.to_string());
    }
    let me = caller(engine, p)?;
    if crate::reactor::is_operator(&me) {
        Ok(me)
    } else {
        Ok(format!("human via {}", engine.read(|s| s.agent_label(&me))))
    }
}

fn anchor_now(engine: &Engine, agent: &str, res: &str) -> Anchor {
    // a caller met in this call is registered with its step: its worktree is in the staged events
    let wt = engine.read(|s| s.agents.get(agent).map(|a| a.worktree.clone())).or_else(|| engine.staged_place(agent).map(|(_, wt)| wt)).flatten();
    // the note must record the contract it was written against, so index the worktree first
    if let Some(info) = wt.as_deref().and_then(|w| engine.git_info(w)) {
        let missed = crate::git::index_worktree(engine, &info);
        if !missed.is_empty() {
            let _ = engine.commit("git", None, missed);
        }
    }
    let idx = engine.index.read().unwrap();
    let f = wt.as_deref().and_then(|w| idx.get(res, w)).or_else(|| idx.files.get(res).and_then(|m| m.values().next()).map(|v| &**v));
    Anchor { resource: res.to_string(), contract: f.and_then(|f| f.contract.clone()), hash: f.map(|f| f.hash.clone()) }
}

fn claim_acquire(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    // a claim holds for an operator or a live session (spec LOCK-11): one for an id no session
    // registered would keep the others out of nothing, since the edit check ignores it. A caller
    // met in this call (`kind` and `cwd`) counts: its registration goes in with the claim
    let live = engine.read(|s| s.agents.get(&agent).map(|a| a.status != "ended").unwrap_or(false)) || engine.staged_place(&agent).is_some();
    if !crate::reactor::is_operator(&agent) && !live {
        return Err(format!("unknown agent {agent}: no live session registered it, so its claims would hold nothing. Claim as a session State knows: its hooks or MCP server, or `kind` with your working directory as `cwd` (not `agent`)."));
    }
    let resources = res_list(engine, &agent, p, "resources");
    if resources.is_empty() {
        return Err("missing 'resources'".into());
    }
    let mode = ps(p, "mode").unwrap_or("exclusive").to_string();
    if mode != "exclusive" && mode != "shared" {
        return Err("mode must be exclusive|shared".into());
    }
    // an agent's lock is a lease renewed by its own activity; a human's freeze runs its time
    let operator = crate::reactor::is_operator(&agent);
    let ttl = p.get("ttl_s").and_then(|v| v.as_i64()).unwrap_or(if operator { 4 * 3600 } else { crate::engine::lease_ms() / 1000 }).clamp(30, 24 * 3600);
    let force = p.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
    let reason = ps(p, "reason").unwrap_or("").to_string();
    // all-or-nothing: check and append under the writer lock
    let mut denied = Vec::new();
    let mut waits = Vec::new();
    let result = engine.commit_if(&agent, |s| claim_bodies(s, &agent, &resources, &mode, ttl, operator, force, &reason, now_ms(), &mut denied, &mut waits))?;
    if !denied.is_empty() {
        // remember who waits: they hear when it frees, and a cycle of waits is reported (once,
        // not on every retry of a waiting claim)
        if p.get("retry").is_none() {
            let _ = engine.commit(&agent, None, waits);
        }
        return Ok(json!({"granted": false, "denied": denied, "next": "Work on something else meanwhile: you will be told when it frees. If there is nothing else to do, call state_claim again with wait_s (up to 600) to wait for it. If you cannot proceed without it, ask its holder with state_tell, or tell your human."}));
    }
    let ids: Vec<String> = result.iter().filter_map(|e| if let Body::ClaimAcquired { claim } = &e.body { Some(claim.id.clone()) } else { None }).collect();
    let code: Vec<&String> = resources.iter().filter(|r| !crate::model::serial(r)).collect();
    let mut out = json!({"granted": true, "claims": ids, "expires_in_s": ttl, "lease": !operator, "notes": pending_text(engine, &agent)});
    if !code.is_empty() && !operator {
        out["advisory"] = json!(code.iter().map(|r| crate::engine::short(r)).collect::<Vec<_>>());
        out["note"] = json!("These are code files git merges line by line: your claim tells the others you work there, and it does not stop them or you. You do not need a lock to edit code: pull (git pull --rebase) before you push. Locks keep others out only of what git cannot merge, such as migrations, lockfiles and generated files.");
    }
    Ok(out)
}

/// The events of a claim by `agent` on `resources` at `now`, all or nothing: none if a claim that
/// another session holds keeps any of them out (`locktable::blocks`), unless `force`. Each refusal
/// goes to `denied`, and the claim it waits for to `waits`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn claim_bodies(s: &State, agent: &str, resources: &[String], mode: &str, ttl: i64, operator: bool, force: bool, reason: &str, now: Ms, denied: &mut Vec<Value>, waits: &mut Vec<Body>) -> Vec<Body> {
    let mut bodies = Vec::new();
    // the table as the check sees it: each claim with its holder's family; the agent's own
    // subagents (and its parent) share its locks; on code git merges, a lock tells the others who
    // works there and stops nobody
    let families = s.claims.families(|a| s.family_key(a));
    let table: Vec<crate::locktable::Held> = families.iter().map(|(c, f)| crate::locktable::held(c, f)).collect();
    let mine = s.family_key(agent);
    for r in resources {
        let claim = crate::locktable::Held { family: &mine, resource: r, mode, serial: crate::model::serial(r), operator, expires: now + ttl * 1000 };
        // the decision is `admits`; who keeps it out is only for the answer
        if !crate::locktable::admits(&table, &claim, now) && !force {
            let blockers = families.iter().zip(&table).filter(|(_, held)| crate::locktable::keeps_out(held, &claim, now)).map(|((c, _), _)| *c);
            for b in blockers {
                let mins = ((b.expires - now) / 60_000).max(1);
                denied.push(json!({"resource": r, "held_by": s.agent_label(&b.agent), "claim": b.id, "mode": b.mode, "reason": b.reason, "expires_in_min": mins, "renewed_while_active": b.lease_ms > 0}));
                waits.push(Body::ClaimBlocked { agent: agent.to_string(), claim: b.id.clone(), resource: r.clone() });
            }
            continue;
        }
        // refresh my own claim on the same resource instead of stacking
        for c in s.claims.values() {
            if c.agent == agent && c.resource == *r {
                bodies.push(Body::ClaimReleased { id: c.id.clone(), by: agent.to_string(), reason: "renewed".into(), resource: c.resource.clone() });
            }
        }
        let lease_ms = if operator { 0 } else { ttl * 1000 };
        bodies.push(Body::ClaimAcquired { claim: Claim { id: String::new(), agent: agent.to_string(), resource: r.clone(), mode: mode.to_string(), reason: reason.to_string(), created: now, expires: now + ttl * 1000, lease_ms, waiters: Default::default() } });
    }
    if !denied.is_empty() {
        return Vec::new();
    }
    bodies
}

fn claim_release(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let ids = list(p, "ids");
    let resources = res_list(engine, &agent, p, "resources");
    let all = ids.is_empty() && resources.is_empty();
    // a human (dashboard) or an operator acting through its own agent may release anyone's claims
    let human = ps(p, "by").is_some() || p.get("others").and_then(|v| v.as_bool()).unwrap_or(false);
    if human && ps(p, "by").is_none() && ps(p, "reason").is_none() {
        return Err("releasing another agent's lock needs a 'reason'".into());
    }
    let bodies: Vec<Body> = engine.read(|s| {
        s.claims
            .values()
            .filter(|c| (human || s.same_family(&c.agent, &agent)) && (all || ids.contains(&c.id) || resources.contains(&c.resource)))
            .filter(|_| !(human && all && ps(p, "by").is_none())) // operators must name what to release
            .map(|c| Body::ClaimReleased { id: c.id.clone(), by: ps(p, "by").unwrap_or(&agent).to_string(), reason: ps(p, "reason").unwrap_or("released").to_string(), resource: c.resource.clone() })
            .collect()
    });
    let n = bodies.len();
    engine.commit(&agent, None, bodies)?;
    Ok(json!({"released": n}))
}

fn task_claim(engine: &Arc<Engine>, p: &Value) -> R {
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
    let (title, detail) = engine.read(|s| s.tasks.get(&id).map(|t| (t.title.clone(), t.detail.clone())).unwrap_or_default());
    Ok(json!({"claimed": true, "id": id, "title": title, "detail": detail}))
}

/// The task list as an agent needs it: what it can take now, what waits on what, who has what;
/// one line each, done tasks counted. (The JSON list stays for the dashboard and scripts.)
pub fn task_text(engine: &Engine, agent: &str) -> String {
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
                    if u.is_empty() { can.push(format!("- {} {}", t.id, quote(&t.title))) } else { waits.push(format!("- {} {} (after {})", t.id, quote(&t.title), u.join(", "))) }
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

/// Why an agent may not change a decision: the same answer whichever way it tried.
pub fn only_the_human(id: &str) -> String {
    format!("{id} is a decision: only the human changes decisions. Ask them with state_tell (to: \"human\"), saying which decision and why.")
}

fn decision_record(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let supersedes = ps(p, "supersedes").map(|s| s.to_string());
    let old = match &supersedes {
        Some(x) => Some(engine.read(|s| s.decisions.get(x).map(|d| (d.status.clone(), d.by.clone()))).ok_or_else(|| format!("no decision {x}"))?),
        None => None,
    };
    if let (Some(x), Some((_, by))) = (&supersedes, &old) {
        if crate::reactor::is_operator(by) && !crate::reactor::is_operator(&agent) {
            return Err(only_the_human(x).replace("is a decision", "is your human's decision"));
        }
    }
    let title = req(p, "title")?.to_string();
    let topic = ps(p, "topic").map(|s| s.trim().to_lowercase());
    let choice = ps(p, "choice").map(|s| s.to_string());
    let scope = res_list(engine, &agent, p, "scope");
    // the same decision recorded twice (e.g. by the slow path and by the agent) is one decision;
    // with another topic, choice or scope it says something the first one does not
    let standing = engine.read(|s| {
        let says = |d: &Decision| {
            memory::same(&d.title, &title)
                && (topic.is_none() || d.topic == topic)
                && choice.as_ref().map(|c| d.choice.as_ref().is_some_and(|o| memory::same(o, c))).unwrap_or(true)
                && scope.iter().all(|r| d.scope.contains(r))
        };
        s.decisions.values().find(|d| d.status == "active" && Some(&d.id) != supersedes.as_ref() && says(d)).map(|d| d.id.clone())
    });
    if let Some(id) = standing {
        // the winner of a disagreement, recorded before: it stands, and the other one goes
        if let (Some(x), Some((status, _))) = (&supersedes, &old) {
            if status == "active" {
                engine.commit(&agent, None, vec![Body::DecisionStatus { id: x.clone(), status: "superseded".into(), by: Some(id.clone()) }])?;
            }
            return Ok(json!({"id": id, "duplicate": true, "superseded": x}));
        }
        return Ok(json!({"id": id, "duplicate": true}));
    }
    let d = Decision {
        id: String::new(),
        title,
        rationale: ps(p, "rationale").unwrap_or("").to_string(),
        topic,
        choice,
        scope,
        evidence: list(p, "evidence"),
        status: "active".into(),
        supersedes,
        by: agent.clone(),
        created: now_ms(),
        history: vec![],
    };
    let c = engine.commit(&agent, None, vec![Body::DecisionRecorded { decision: d }])?;
    let id = c.first_id("decision");
    let conflicts: Vec<String> = c.events.iter().filter_map(|e| if let Body::ConflictOpened { conflict } = &e.body { Some(format!("{} {}", conflict.id, conflict.title)) } else { None }).collect();
    Ok(json!({"id": id, "conflicts": conflicts}))
}

fn remember(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let title = clip(req(p, "title")?, 120);
    let body = clip(ps(p, "body").unwrap_or(""), 1200);
    let anchors: Vec<Anchor> = res_list(engine, &agent, p, "anchors").iter().map(|r| anchor_now(engine, &agent, r)).collect();
    let dup = engine.read(|s| memory::find_duplicate(s.memories.values().filter(|m| m.live()), &title, &body).map(|m| m.id.clone()));
    if let Some(id) = dup {
        engine.commit(&agent, None, vec![Body::MemoryConfirmed { id: id.clone(), agent: agent.clone(), anchors }])?;
        return Ok(json!({"id": id, "merged": true}));
    }
    let m = Memory {
        id: String::new(),
        fingerprint: memory::fingerprint(&title, &body),
        title,
        body,
        keywords: list(p, "keywords"),
        // `kind` here is deprecated (spec M-MEM-2): it also names the caller's kind
        kind: ps(p, "note_kind").or_else(|| ps(p, "kind")).unwrap_or("fact").to_string(),
        anchors,
        derived_from: list(p, "derived_from"),
        status: "active".into(),
        status_reason: None,
        provenance: vec![agent.clone()],
        confirmations: 0,
        importance: p.get("importance").and_then(|v| v.as_u64()).unwrap_or(3).min(5) as u8,
        created: now_ms(),
        updated: now_ms(),
    };
    let c = engine.commit(&agent, None, vec![Body::MemoryStored { memory: m }])?;
    Ok(json!({"id": c.first_id("memory"), "merged": false}))
}

fn recall(engine: &Arc<Engine>, p: &Value) -> R {
    let q = ps(p, "query").unwrap_or("");
    let limit = p.get("limit").and_then(|v| v.as_u64()).unwrap_or(8) as usize;
    let include_invalid = p.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
    Ok(engine.read(|s| {
        let pool: Vec<&Memory> = s.memories.values().filter(|m| include_invalid || m.live()).collect();
        let hits = memory::search(&pool, q, limit, now_ms());
        let decisions: Vec<&Decision> = {
            let dq: BTreeSet<String> = memory::tokens(q).into_iter().collect();
            s.decisions.values().filter(|d| d.status == "active" && memory::tokens(&format!("{} {}", d.title, d.rationale)).iter().any(|t| dq.contains(t))).take(5).collect()
        };
        json!({
            "memories": hits.iter().map(|h| json!({"id": h.memory.id, "title": h.memory.title, "body": h.memory.body, "status": h.memory.status, "why_stale": h.memory.status_reason, "score": (h.score * 100.0).round() / 100.0, "by": h.memory.provenance, "anchors": h.memory.anchors.iter().map(|a| short(&a.resource)).collect::<Vec<_>>()})).collect::<Vec<_>>(),
            "decisions": decisions.iter().map(|d| json!({"id": d.id, "title": d.title, "rationale": d.rationale})).collect::<Vec<_>>(),
        })
    }))
}

fn pending_text(engine: &Engine, agent: &str) -> Vec<String> {
    engine.read(|s| s.pending_for(agent).iter().take(5).map(|n| format!("[{}] {}", n.id, line(&n.text, 2 * crate::words::MESSAGE))).collect())
}

/// Compact picture for an agent: who else is here and doing what, what is claimed, open work.
fn overview(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p).unwrap_or_default();
    // reading must not consume anyone's messages
    Ok(json!({"text": hooks::briefing_sized(engine, &agent, 30, 16_000), "version": engine.durable_seq()}))
}

/// Is this event relevant to `agent`? Significant kinds only; raw traces never appear here.
fn relevant(s: &State, ev: &Event, agent: &str) -> bool {
    let r = match &ev.body {
        Body::Notified { n } => n.agent == agent,
        Body::Acked { .. } | Body::AgentState { .. } | Body::WorktreeState { .. } | Body::MemoryConfirmed { .. } => false,
        Body::Touched { agent: a, action, .. } => a != agent && action != "read",
        Body::AgentSeen { agent: a, .. } | Body::Intention { agent: a, .. } => a != agent,
        Body::ClaimAcquired { claim } => claim.agent != agent,
        Body::Note { to, .. } => to.as_deref().map(|t| t == agent).unwrap_or(true),
        Body::ConflictOpened { conflict } => conflict.agents.iter().any(|a| a == agent),
        _ => ev.actor != agent || matches!(ev.body, Body::ContractChanged { .. }),
    };
    r && !s.agents.is_empty()
}

pub fn describe(s: &State, ev: &Event) -> String {
    let who = |a: &str| s.agent_label(a);
    let task = |id: &str| s.tasks.get(id).map(|t| quote(&t.title)).unwrap_or_else(|| id.to_string());
    let conflict = |id: &str| quote(s.conflicts.get(id).map(|c| c.title.as_str()).unwrap_or(id));
    let note = |id: &str| quote(s.memories.get(id).map(|m| m.title.as_str()).unwrap_or(id));
    match &ev.body {
        Body::AgentSeen { agent, branch, .. } => format!("{} started{}", who(agent), branch.as_ref().map(|b| format!(" on branch {b}")).unwrap_or_default()),
        Body::AgentState { agent, status } => match status.as_str() {
            "idle" => format!("{} went quiet", who(agent)),
            "ended" => format!("{}'s session ended", who(agent)),
            _ => format!("{} is back", who(agent)),
        },
        Body::Intention { agent, text, plan, .. } => {
            if text.is_empty() {
                let cur = plan.iter().find(|p| p.status == "in_progress").map(|p| p.text.clone()).unwrap_or_default();
                let done = plan.iter().filter(|p| p.status == "completed").count();
                format!("{} updated its plan ({done}/{} done){}", who(agent), plan.len(), if cur.is_empty() { String::new() } else { format!(", now: {}", quote_to(&cur, 80)) })
            } else {
                format!("{} is working on: {}", who(agent), quote_to(text, 140))
            }
        }
        Body::Touched { agent, resource, action, .. } => format!("{} {} {}", who(agent), match action.as_str() { "read" => "read", "delete" => "deleted", _ => "edited" }, short(resource)),
        Body::ContractChanged { agent, resource, removed, added, .. } => format!("{} changed the public API of {}: {}", agent.as_deref().map(who).unwrap_or("someone".into()), short(resource), crate::reactor::summarize_diff(removed, added)),
        Body::ClaimAcquired { claim } => format!("{} locked {}{}", who(&claim.agent), short(&claim.resource), because(&claim.reason)),
        Body::ClaimRenewed { agent, .. } => format!("{} is still working: its lock stays", who(agent)),
        Body::ClaimBlocked { agent, resource, .. } => format!("{} waits for {}", who(agent), short(resource)),
        Body::ClaimReleased { by, reason, resource, .. } => format!("{} unlocked {}{}", if by == "system" { "Timer".to_string() } else { who(by) }, if resource.is_empty() { "a file".to_string() } else { short(resource) }, because(reason)),
        Body::TaskCreated { task: t } => format!("{} added task {}{}", who(&t.created_by), quote(&t.title), t.assignee.as_ref().map(|a| format!(" for {}", who(a))).unwrap_or_default()),
        Body::TaskChanged { id, status, assignee, by, .. } => match status.as_deref() {
            Some("claimed") => format!("{} took task {}", who(assignee.as_deref().unwrap_or(by)), task(id)),
            Some("done") => format!("{} finished task {}", who(by), task(id)),
            Some("cancelled") => format!("{} cancelled task {}", who(by), task(id)),
            Some("open") => format!("Task {} is open again", task(id)),
            Some(st) => format!("Task {} is {st}", task(id)),
            None => format!("{} updated task {}", who(by), task(id)),
        },
        Body::DecisionRecorded { decision } => format!("{} decided: {}", who(&decision.by), quote(&decision.title)),
        Body::DecisionStatus { id, status, by } => format!("Decision {} was {status}{}", quote(s.decisions.get(id).map(|d| d.title.as_str()).unwrap_or(id)), by.as_ref().map(|b| format!(" by {}", who(b))).unwrap_or_default()),
        Body::MemoryStored { memory } => format!("{} noted: {}", memory.provenance.first().map(|a| who(a)).unwrap_or_default(), quote(&memory.title)),
        Body::MemoryConfirmed { id, agent, .. } => format!("{} confirmed the note {}", who(agent), note(id)),
        Body::MemoryStatus { id, status, reason, .. } => {
            let (t, reason) = (note(id), line(reason, crate::words::SHORT));
            match status.as_str() {
                "stale" => format!("Note {t} may be outdated: {reason}"),
                "invalid" => format!("Note {t} is no longer true: {reason}"),
                _ => format!("Note {t} was confirmed"),
            }
        }
        Body::EdgeSet { edge, removed } => format!("{} {} {}{}", short(&edge.from), if *removed { "no longer depends on" } else { "depends on" }, short(&edge.to), if edge.by.is_empty() { String::new() } else { format!(" (said {})", who(&edge.by)) }),
        Body::WorktreeState { wt } => format!("{} ({}): {} uncommitted file(s)", wt.name, wt.branch, wt.dirty.len()),
        Body::Commit { commit } => format!("{} committed on {}: {}", commit.agent.as_deref().map(who).unwrap_or(commit.author.clone()), commit.branch, quote(&commit.subject)),
        Body::ConflictOpened { conflict } => format!("Problem: {}", line(&conflict.title, crate::words::SHORT)),
        Body::ConflictJoined { id, agent } => format!("{} joined the problem {}", who(agent), conflict(id)),
        Body::AgentOwner { agent, owner_name, .. } => format!("{} runs on {owner_name}'s machine", who(agent)),
        Body::ConflictChecked { id, agent, verdict, evidence } => format!("{} checked {}: {}", who(agent), conflict(id), match verdict.as_str() { "ok" => format!("matches ({evidence})"), "missing" => format!("not yet ({evidence})"), _ => "needs a manual check".into() }),
        Body::ConflictResolved { id, by, note } => format!("{} closed {}{}", who(by), conflict(id), if note.is_empty() { String::new() } else { format!(": {}", quote_to(note, 100)) }),
        Body::Notified { n } => format!("Told {}: {}", who(&n.agent), line(&n.text, 2 * crate::words::MESSAGE)),
        Body::Acked { agent, ids } => format!("{} received {} message(s)", who(agent), ids.len()),
        Body::Note { from, to, text } => format!("{} → {}: {}", line(from, 120), to.as_deref().map(who).unwrap_or("everyone".into()), quote_to(text, crate::words::MESSAGE)),
        Body::AgentControl { agent, paused, by, reason } => format!("{} {} {}{}", who(by), if *paused { "paused" } else { "resumed" }, who(agent), because(reason)),
        Body::WakeRequested(r) => format!("{} asked {}'s machine to wake it: {}", who(r.by.as_str()), who(&r.agent), quote_to(&r.text, 100)),
        Body::Wake { agent, by, text, phase, detail } => match phase.as_str() {
            "started" => format!("{} woke {}: {}", who(by), who(agent), quote_to(text, 100)),
            "requested" => format!("{} asked {}'s machine to wake it: {}", who(by), who(agent), quote_to(text, 100)),
            "finished" => format!("{} reported after waking up ({detail}): {}", who(agent), quote(text)),
            _ => format!("Waking {} failed{}", who(agent), if detail.is_empty() { String::new() } else { format!(" ({detail})") }),
        },
        Body::Snoozed { id, until, by } => format!("{} put off \"{}\" until {}", who(by), id, until),
    }
}

fn changes(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p).unwrap_or_default();
    // operators see everything significant, not one agent's slice
    let agent = if crate::reactor::is_operator(&agent) { String::new() } else { agent };
    let since = p.get("since").and_then(|v| v.as_u64()).unwrap_or(0);
    let evs = engine.history_after(since, 2000);
    Ok(engine.read(|s| {
        let lines: Vec<String> = evs
            .iter()
            .filter(|e| if agent.is_empty() { !matches!(&e.body, Body::Acked { .. } | Body::WorktreeState { .. } | Body::MemoryConfirmed { .. }) && !matches!(&e.body, Body::Touched { action, .. } if action == "read") } else { relevant(s, e, &agent) })
            .map(|e| format!("v{} {}", e.seq, describe(s, e)))
            .collect();
        let n = lines.len();
        let lines: Vec<String> = lines.into_iter().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect();
        json!({"version": s.version, "since": since, "changes": lines, "total": n})
    }))
}

/// The one call an agent needs: deliver pending notifications and summarize what changed since
/// it last looked. Token-cheap: plain lines.
fn sync(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let since = p.get("since").and_then(|v| v.as_u64());
    let notes = hooks::deliver(engine, &agent, 10);
    let mut text = Vec::new();
    if !notes.is_empty() {
        text.push(notes);
    }
    if let Some(since) = since {
        let c = changes(engine, &json!({"agent": agent, "since": since}))?;
        let lines: Vec<String> = c["changes"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
        if !lines.is_empty() {
            text.push(format!("Since v{since}:\n{}", lines.join("\n")));
        }
    }
    if text.is_empty() {
        text.push("No new changes affecting you.".into());
    }
    Ok(json!({"version": engine.durable_seq(), "agent": agent, "text": text.join("\n")}))
}

fn events(engine: &Arc<Engine>, p: &Value) -> R {
    let before = p.get("before").and_then(|v| v.as_u64()).unwrap_or(u64::MAX / 2);
    let limit = p.get("limit").and_then(|v| v.as_u64()).unwrap_or(100).min(5000) as usize;
    let since = p.get("since_ms").and_then(|v| v.as_i64()).unwrap_or(0);
    let hide: Vec<&str> = vec!["acked", "snoozed", "claim_renewed"];
    let evs = engine.history_before(before, limit * 2);
    Ok(engine.read(|s| {
        json!(evs
            .iter()
            .filter(|e| !hide.contains(&e.body.kind()) && e.ts >= since)
            .take(limit)
            .map(|e| {
                let agent = event_agent(e);
                let repo = agent.as_ref().and_then(|a| s.agents.get(a)).and_then(|a| a.repo.clone()).or_else(|| event_repo(e));
                json!({"seq": e.seq, "ts": e.ts, "actor": e.actor, "kind": e.body.kind(), "text": describe(s, e), "agent": agent, "repo": repo, "cause": e.cause})
            })
            .collect::<Vec<_>>())
    }))
}

/// The repository an event is about, from the first file it names ("file:<repo>/<path>") or its
/// own "repo" field (commits).
fn event_repo(e: &Event) -> Option<String> {
    fn find(v: &Value) -> Option<String> {
        match v {
            Value::String(t) => t.strip_prefix("file:").and_then(|x| x.split_once('/')).map(|(r, _)| r.to_string()),
            Value::Array(l) => l.iter().find_map(find),
            Value::Object(m) => m.get("repo").and_then(|r| r.as_str()).filter(|r| !r.is_empty()).map(str::to_string).or_else(|| m.values().find_map(find)),
            _ => None,
        }
    }
    find(&serde_json::to_value(&e.body).ok()?)
}

pub fn event_agent(e: &Event) -> Option<String> {
    match &e.body {
        Body::AgentSeen { agent, .. } | Body::AgentState { agent, .. } | Body::Intention { agent, .. } | Body::Touched { agent, .. } | Body::MemoryConfirmed { agent, .. } => Some(agent.clone()),
        Body::ContractChanged { agent, .. } => agent.clone(),
        Body::ClaimAcquired { claim } => Some(claim.agent.clone()),
        Body::TaskCreated { task } => Some(task.created_by.clone()),
        Body::TaskChanged { by, .. } => Some(by.clone()),
        Body::DecisionRecorded { decision } => Some(decision.by.clone()),
        Body::MemoryStored { memory } => memory.provenance.first().cloned(),
        Body::Notified { n } => Some(n.agent.clone()),
        Body::Commit { commit } => commit.agent.clone(),
        Body::AgentControl { agent, .. } | Body::ConflictJoined { agent, .. } | Body::Wake { agent, .. } => Some(agent.clone()),
        Body::WakeRequested(r) => Some(r.agent.clone()),
        Body::ClaimReleased { by, .. } if by != "system" => Some(by.clone()),
        Body::ConflictResolved { by, .. } => Some(by.clone()),
        Body::ConflictChecked { agent, .. } => Some(agent.clone()),
        Body::AgentOwner { agent, .. } => Some(agent.clone()),
        _ => None,
    }
}
