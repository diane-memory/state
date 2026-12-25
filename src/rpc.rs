//! The internal API: one method table shared by HTTP (`POST /v1/rpc`), the MCP server and the CLI.
//! Writes go through `Engine::commit`, so atomicity (claims, task claiming) comes from the single
//! writer: checks and the append happen under one lock via `commit_if`.

pub use crate::callers::caller;
use crate::backlog;
use crate::branches;
use crate::claims;
use crate::engine::Engine;
use crate::history;
use crate::hooks;
use crate::index::{file_res, Dependent};
use crate::knowledge;
use crate::model::*;
use crate::params::{a_word, about, from_here, list, names_only, one_of, projects_at_work, projects_with, ps, req, res_known, res_list, res_names, resolve_res, whole, R};
use crate::reactor::is_operator;
use crate::replies::{arr, first, str};
use crate::view;
use crate::words::{line, quote, quote_to, MESSAGE};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Operations that must not be acknowledged before the log holds them.
const DURABLE: &[&str] = &[
    "claim.acquire", "claim.release", "task.create", "task.claim", "task.update", "decision.record", "decision.status", "memory.remember", "memory.status",
    "agent.control", "lock.freeze", "note.send", "conflict.resolve", "conflict.open", "edge.add", "edge.remove", "attention.snooze",
    "recall.open", "recall.close",
];

/// On an edge these are decided by the cloud (claims, tasks, interventions, shared knowledge);
/// everything else is answered from the local replica, and hook facts flow through the outbox.
pub const FORWARD: &[&str] = &[
    "intent.set", "claim.acquire", "claim.release", "task.create", "task.claim", "task.update", "decision.record", "decision.status", "memory.remember", "memory.status",
    "edge.add", "edge.remove", "conflict.resolve", "conflict.open", "note.send", "state.report", "agent.control", "agent.wake", "attention.snooze", "lock.freeze",
    "recall.open", "recall.close",
];

/// On an edge the cloud is asked these: its log goes back to the start, and it has the code of every
/// machine. An edge has what came since it took its copy of the state, and the files on its own disk.
/// (The dashboard's timelines, asked for at every change, are answered here: `Engine::history_before`
/// fetches what is missing once.)
const ASK: &[&str] = &["state.changes", "events.search", "digest", "state.value", "deps.of", "view.file", "recall.show", "recall.list"];

/// The answer of the cloud or, when that is silent, what is known here, which then says so.
fn ask(engine: &Arc<Engine>, f: &crate::edge::Follower, method: &str, p: &Value) -> R {
    let mut q = if p.is_object() { p.clone() } else { json!({}) };
    // (a call that goes on names its caller as `agent`, where these two may have whom it is about)
    if matches!(method, "digest" | "events.search") && p.get("about").is_none() {
        q["about"] = p["agent"].clone();
    }
    for k in ["resource", "about"] {
        if let Some(r) = ps(p, k) {
            q[k] = json!(in_full(engine, r));
        }
    }
    let human = ps(p, "kind").is_some_and(is_operator);
    if human && method != "state.changes" {
        // (these say the same to everybody, and a machine that joined with an agent's token may not
        // speak for its human)
        if let Some(r) = ps(p, "resource") {
            q["resource"] = json!(res_known(engine, "human", ps(p, "cwd").unwrap_or(""), vec![r.trim().to_string()])[0]);
        }
        ["kind", "by"].iter().for_each(|k| drop(q.as_object_mut().and_then(|o| o.remove(*k))));
    }
    let of_a_caller = method == "state.changes" || !human && (matches!(method, "deps.of" | "view.file" | "state.overview") || q["about"] == "");
    let said = if of_a_caller {
        addressed(engine, f, method, &q).and_then(|q| f.ask(method, q))
    } else {
        ["cwd", "process", "ancestors", "tool_use"].iter().for_each(|k| drop(q.as_object_mut().and_then(|o| o.remove(*k))));
        f.ask(method, q)
    };
    if let Err(e) = &said {
        if method.starts_with("recall.") && !crate::edge::silent(e) {
            return Err(no_recalls(e.clone()));
        }
    }
    let why = match said {
        Ok(mut out) => {
            // (what State itself says to the agents, it says to those here)
            if method == "state.value" {
                out["cost"]["context_share_pct"] = json!(crate::digest::context_share(engine));
            }
            return Ok(out);
        }
        Err(e) => e,
    };
    // (nor may it ask what is news to them: that is told from the log, which it may read)
    if method == "state.changes" && !crate::edge::silent(&why) {
        engine.history_before(u64::MAX / 2, engine.version().saturating_sub(p["since"].as_u64().unwrap_or(0)) as usize);
    }
    let mut out = engine.with_staged_callers(|| call_inner(engine, method, p))?;
    if crate::edge::silent(&why) {
        let less = "The team's State server does not answer now, so this is only what this machine knows: its own files, and what happened since it last took a copy of the team's state.";
        match out["text"].as_str() {
            Some(t) => out["text"] = json!(format!("{t}\n({less})")),
            None if out.is_object() => out["only_here"] = json!(less),
            None => {}
        }
    }
    Ok(out)
}

/// What a server that is older than recalls says to one, in words that help.
fn no_recalls(e: String) -> String {
    if !e.starts_with("unknown method") {
        return e;
    }
    "The team's State server is older than recalls, so it cannot make or show one. It has to be updated first; everything else goes on as before".into()
}

/// A file named by its path in full, as a resource id; any other name as it is.
fn in_full(engine: &Engine, r: &str) -> String {
    if !r.starts_with('/') {
        return r.to_string();
    }
    // (as every name in a list is: `params::list`)
    let r = r.trim_end();
    // (one that is in no repository here comes back with all of it after a name that is a guess)
    res_names(engine, "", "", &[r.to_string()]).pop().filter(|id| !id.ends_with(r)).unwrap_or_else(|| r.to_string())
}

/// One file or id a call asks about, as a resource id.
fn the_one(engine: &Engine, agent: &str, r: &str) -> String {
    resolve_res(engine, agent, &in_full(engine, r))
}

fn forward(engine: &Engine, f: &crate::edge::Follower, method: &str, p: &Value) -> R {
    f.decide(method, addressed(engine, f, method, p)?)
}

/// What an agent was shown, and that it was told it works alone, is remembered where its hooks run:
/// they know when its context starts anew, and tell it when others come. So the part of the cloud's
/// answer that rests on it is made here.
fn said_here(engine: &Engine, p: &Value, out: &mut Value) {
    if out["about"].is_null() && out["alone"] != true {
        return;
    }
    let Ok(me) = caller(engine, p) else { return };
    if out["alone"] == true {
        crate::company::says_alone(engine, &me);
    }
    // (what was decided a moment ago is not in the copy here yet)
    let about = out["about"].take();
    let newer = about.as_array().into_iter().flatten().filter_map(|l| l.as_str()).filter(|l| {
        let id = l.split(' ').nth(1).unwrap_or("").trim_end_matches(':');
        let new = (l.starts_with("decision ") || l.starts_with("note ")) && engine.read(|s| !s.decisions.contains_key(id) && !s.memories.contains_key(id));
        if new {
            knowledge::shown(engine, &me, id);
        }
        new
    });
    let mut about: Vec<String> = newer.map(str::to_string).collect();
    // (a task names its files in the answer)
    let files = if p["resources"].is_null() { list(out, "resources") } else { res_list(engine, &me, p, "resources") };
    about.extend(about_it(engine, &me, &files, ps(p, "text").unwrap_or("")));
    out["about"] = json!(about);
}

/// What an agent that says where it works has to know of that.
fn about_it(engine: &Engine, agent: &str, resources: &[String], text: &str) -> Vec<String> {
    let mut about = knowledge::about(engine, agent, resources);
    about.extend(engine.read(|s| crate::broken::also_on_it(s, agent, text)));
    about
}

/// A call of an agent here as the cloud can read it.
fn addressed(engine: &Engine, f: &crate::edge::Follower, method: &str, p: &Value) -> R {
    let mut q = if p.is_object() { p.clone() } else { json!({}) };
    if let Some(cwd) = ps(p, "cwd") {
        q["cwd"] = json!(engine.ns(cwd));
    }
    // a path in full means something on this machine only
    for k in ["from", "to"].into_iter().filter(|_| method.starts_with("edge.")) {
        if let Some(r) = ps(p, k) {
            q[k] = json!(in_full(engine, r));
        }
    }
    let kind = ps(p, "kind").unwrap_or("agent");
    if kind != "human" && kind != "supervisor" && ps(p, "agent").is_none() && ps(p, "by").is_none() {
        q["agent"] = json!(caller(engine, p)?);
    }
    // so do its folders: what a path names is found out here, and the cloud gets its id. (Not what it
    // may name: of a path from outside every project the cloud says whose it is, or refuses to guess)
    let me = ps(p, "as").and_then(|a| resolve_agents(engine, a).into_iter().next()).or_else(|| caller(engine, p).ok()).unwrap_or_default();
    // (which project the human stands in, and where a path leads, only this machine can see)
    let cwd = ps(p, "cwd").unwrap_or("");
    let the_humans = matches!(method, "lock.freeze" | "claim.release") && ps(&q, "agent").is_none_or(is_operator) && ps(p, "as").is_none();
    for k in ["resources", "anchors", "scope"].into_iter().filter(|k| !p[*k].is_null()) {
        let names = list(p, k);
        q[k] = json!(if the_humans && k == "resources" {
            names.into_iter().map(|r| whole(engine, "human", cwd, from_here(engine, cwd, &r).unwrap_or(r))).collect()
        } else {
            res_known(engine, &me, cwd, names)
        });
    }
    // whose locks an agent may give back depends on the machine it calls from (`claims::release`)
    if method == "claim.release" && ps(p, "cwd").is_none() {
        q["cwd"] = json!(engine.ns("/"));
    }
    // process numbers and steps mean something on this machine only
    if let Some(o) = q.as_object_mut() {
        for k in ["process", "ancestors", "tool_use"] {
            o.remove(k);
        }
    }
    // an agent the cloud has not heard of yet: its registration goes first
    if let Some(a) = ps(&q, "agent") {
        if !engine.read(|s| s.session_open(a)) {
            f.settle(Duration::from_secs(2));
        }
    }
    Ok(q)
}

pub fn call(engine: &Arc<Engine>, method: &str, p: &Value) -> R {
    let mut clean = p.clone();
    // (what a hook reports is redacted where it is read, as when it comes over HTTP)
    if method != "hook" {
        crate::secrets::redact_json(&mut clean);
    }
    let p = &clean;
    if FORWARD.contains(&method) {
        let f = engine.follower.lock().unwrap().clone();
        if let Some(f) = f.as_ref().filter(|_| method.starts_with("recall.")) {
            return forward(engine, f, method, &crate::recall::named_here(engine, p)).map_err(no_recalls);
        }
        if let Some(f) = f {
            // the cloud decides
            let held = engine.read(|s| s.tasks.get(ps(p, "id")?)?.left_by.clone());
            let mut out = forward(engine, &f, method, p)?;
            let me = || caller(engine, p).unwrap_or_default();
            if out["granted"] == true {
                let me = me();
                claims::no_such(engine, &me, p, &res_list(engine, &me, p, "resources"), &mut out);
            }
            // and has no copy to look into for what an earlier holder left
            if method == "task.claim" && out["claimed"] == true {
                backlog::not_arrived(engine, &me(), ps(p, "id").unwrap_or_default(), held.as_deref(), &mut out);
            }
            said_here(engine, p, &mut out);
            return Ok(out);
        }
    }
    if ASK.contains(&method) || method == "state.overview" && ps(p, "about").is_some_and(|a| !a.trim().is_empty()) {
        let f = engine.follower.lock().unwrap().clone();
        if let Some(f) = f {
            if method.starts_with("recall.") {
                return ask(engine, &f, method, &crate::recall::named_here(engine, p));
            }
            return ask(engine, &f, method, p);
        }
    }
    // the same call again (its first answer never arrived, or is still being worked on): the first
    // answer, done once
    let slot = ps(p, "call_id").filter(|_| FORWARD.contains(&method)).map(|k| {
        let (now, answered) = (now_ms(), &mut engine.live.lock().unwrap().answered);
        answered.retain(|_, (at, _)| now - *at < 10 * 60_000);
        answered.entry(format!("{method} {k}")).or_insert_with(|| (now, Default::default())).1.clone()
    });
    let mut first = slot.as_ref().map(|s| s.lock().unwrap());
    let r = match first.as_deref().cloned().flatten() {
        Some(r) => r,
        None => engine.with_staged_callers(|| call_inner(engine, method, p))?,
    };
    if let Some(f) = first.as_deref_mut() {
        *f = Some(r.clone());
    }
    drop(first);
    if DURABLE.contains(&method) && !engine.wait_durable(engine.version(), 3_000) {
        return Err("decided, but storage did not confirm it in time — treat it as not done and retry".into());
    }
    Ok(r)
}

fn call_inner(engine: &Arc<Engine>, method: &str, p: &Value) -> R {
    engine.metrics.rpc.fetch_add(1, Relaxed);
    names_only(method, p)?;
    match method {
        // the workspace as one agent, or the human, sees it
        "state.overview" => overview(engine, p),
        "state.sync" => sync(engine, p),
        "state.changes" => history::changes(engine, p),
        "state.wait" => wait(engine, p),
        "state.report" => report(engine, p),
        "state.snapshot" => Ok(view::snapshot(engine)),
        "state.graph" => Ok(engine.survey(|s| view::graph(&engine.index, s))),
        "state.value" => Ok(crate::digest::value(engine, p["days"].as_f64().unwrap_or(7.0))),
        "attention" => attention(engine, p),
        "attention.snooze" => snooze(engine, p),
        "digest" => digest(engine, p),
        "feed.take" => feed(engine, p),
        "view.agent" => agent_page(engine, p),
        "view.file" => Ok(view::file_view(engine, &the_one(engine, &caller(engine, p).unwrap_or_default(), req(p, "resource")?))),
        "events" => history::events(engine, p),
        "events.search" => history::search(engine, p),
        "traces" => traces(engine, p),
        "metrics" => Ok(view::metrics(engine)),
        "debug.hooks" => Ok(json!(engine.live.lock().unwrap().shapes.iter().cloned().collect::<Vec<_>>())),

        // the raw log, for edge replicas
        "log.snapshot" => {
            engine.wait_durable(engine.version(), 3_000);
            Ok(engine.survey(|s| json!({"state": s, "version": s.version, "boot": engine.started, "now": now_ms()})))
        }
        "log.after" => log_after(engine, p),

        // what agents share
        "intent.set" => intend(engine, p),
        "claim.acquire" => claims::acquire(engine, p),
        "claim.release" => claims::release(engine, p),
        "lock.freeze" => freeze(engine, p),
        "task.create" => backlog::create(engine, p),
        "task.claim" => backlog::claim(engine, p),
        "task.update" => backlog::update(engine, p),
        "task.get" => backlog::get(engine, p),
        "task.list" => backlog::json_list(engine, p),
        "task.text" => backlog::text(engine, p),
        "task.ready" => backlog::ready(engine, p),
        "decision.record" => knowledge::decide(engine, p),
        "decision.status" => knowledge::set_decision_status(engine, p),
        "decision.list" => Ok(engine.read(|s| {
            let all = p["all"] == true;
            json!(s.decisions.values().rev().filter(|d| all || d.status == "active").collect::<Vec<_>>())
        })),
        "memory.remember" => knowledge::remember(engine, p),
        "memory.recall" => knowledge::recall(engine, p),
        "memory.status" => knowledge::set_note_status(engine, p),
        "edge.add" | "edge.remove" => link(engine, p, method == "edge.remove"),
        "deps.of" => deps(engine, p),
        "recall.show" => crate::recall::show(engine, p),
        "recall.list" => crate::recall::list(engine, p),
        "recall.open" => crate::recall::open(engine, p),
        "recall.close" => crate::recall::close(engine, p),
        "conflict.open" => open_problem(engine, p),
        "conflict.resolve" => close_problem(engine, p),
        "note.send" => tell(engine, p),
        "notify.list" => {
            let agent = caller(engine, p)?;
            Ok(engine.read(|s| json!(s.pending_for(&agent))))
        }
        "notify.ack" => ack(engine, p),

        // agents and who runs them
        "agent.whoami" => Ok(json!({"agent": caller(engine, p)?})),
        "agents.list" => Ok(engine.survey(|s| json!(s.agents.values().collect::<Vec<_>>()))),
        "agent.control" => pause(engine, p),
        "agent.wake" => {
            let by = operator(engine, p)?;
            let by = crate::wakes::Operator::check(&by).ok_or(format!("{by} may not wake an agent: only the human, a person (\"human <name>\") or a supervisor may"))?;
            let id = req(p, "id")?;
            let target = match one_target(engine, p, id)? {
                Some(one) => one,
                // (one that ended can be woken too, by its id)
                None => engine.read(|s| (p.get("targets").is_none() && s.agents.contains_key(id)).then(|| id.to_string())).ok_or(format!("no agent matches '{id}'"))?,
            };
            if engine.remote {
                // the agent's machine does the waking: its edge picks this up from the log
                let (agent, text) = engine.read(|s| crate::wake::aim(s, &target, ps(p, "text").unwrap_or("Continue where you left off.")))?;
                let target = agent.id;
                engine.commit(by.as_str(), None, vec![Body::WakeRequested(crate::wakes::Request { agent: target.clone(), by: by.clone(), text })])?;
                return Ok(json!({"ok": true, "text": asked_to_wake(engine, &target)}));
            }
            if tokio::runtime::Handle::try_current().is_err() {
                return Err("waking needs the daemon".into());
            }
            crate::wake::wake(engine, &target, ps(p, "text").unwrap_or(""), &by)
        }
        // an MCP server's stdin closed: end the agent that exists only through that server
        "mcp.closed" => Ok(json!({"ended": crate::callers::closed(engine, p)?})),
        "hook" => {
            let payload = p.get("payload").cloned().unwrap_or(Value::Null);
            Ok(json!({"reply": hooks::handle(engine, req(p, "kind")?, payload.to_string().as_bytes())}))
        }

        // repositories and branches
        "repo.scan" => branches::scan(engine, p),
        "branch.report" => branches::report(engine, p),
        // never run git on a cloud server: the paths come from edges
        "branch.diff" | "branch.log" if engine.remote => Err("this needs the machine the branch is on (ask its edge, or use state_branch)".into()),
        "branch.log" => branches::log(engine, req(p, "worktree")?),
        "branch.diff" => branches::diff(engine, p),
        _ => Err(format!("unknown method {method}")),
    }
}

fn log_after(engine: &Engine, p: &Value) -> R {
    let since = p["since"].as_u64().unwrap_or(0);
    let limit = p["limit"].as_u64().unwrap_or(2000).min(10_000) as usize;
    // what the caller just did is in the answer: a remote log confirms it within milliseconds.
    // Then only what the log holds: a replica must never get ahead of what survives a restart
    engine.wait_durable(engine.version(), 3_000);
    let durable = engine.durable_seq();
    let evs = engine.history_after(since, limit);
    Ok(json!({
        "events": evs.iter().filter(|e| e.seq <= durable).map(|e| serde_json::to_value(&**e).unwrap_or_default()).collect::<Vec<_>>(),
        "version": durable,
        "boot": engine.started,
        "now": now_ms(),
    }))
}

/// Blocks until something changed, for in-process callers (remote MCP); HTTP clients get the async one.
fn wait(engine: &Arc<Engine>, p: &Value) -> R {
    let since = p["since"].as_u64().unwrap_or(0);
    let until = Instant::now() + Duration::from_secs(p["timeout_s"].as_u64().unwrap_or(25).min(55));
    // only what the log holds counts as a change (spec LOG-10)
    while engine.durable_seq() <= since && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
    let c = history::changes(engine, p)?;
    Ok(json!({"version": engine.durable_seq(), "changes": c["changes"], "total": c["total"], "attention": crate::attention::queue(engine).len()}))
}

/// What an operator seat has not heard yet (feed.rs): `mode` "all" when its human just wrote,
/// otherwise what an agent wrote to them now and the rest once per `every_min`.
fn feed(engine: &Engine, p: &Value) -> R {
    let key = match ps(p, "seat") {
        Some(k) => k.to_string(),
        None => crate::feed::seat_key(engine, ps(p, "cwd").ok_or("missing 'cwd' (or 'seat')")?),
    };
    let mode = match ps(p, "mode") {
        Some("all") => crate::feed::Mode::All,
        _ => crate::feed::Mode::Due(p["every_min"].as_f64().map(|m| (m * 60_000.0) as Ms).unwrap_or_else(crate::feed::every_ms)),
    };
    // `open: false` (the MCP server, for its replies): only a seat that is already open
    let open = p["open"].as_bool().unwrap_or(true);
    Ok(crate::feed::take(engine, &key, mode, None, open).unwrap_or_else(|| json!({"text": "", "messages": 0, "fyi": 0, "version": engine.durable_seq()})))
}

fn intend(engine: &Engine, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let text = req(p, "text")?.to_string();
    let resources = res_list(engine, &agent, p, "resources");
    crate::sessions::works_on(engine, &agent, &list(p, "resources"), &resources);
    let about = about_it(engine, &agent, &resources, &text);
    engine.commit(&agent, None, vec![Body::Intention { agent: agent.clone(), text, resources: resources.clone(), source: "declared".into(), plan: vec![] }])?;
    let alone = crate::company::says_alone(engine, &agent);
    Ok(json!({"ok": true, "notes": pending_text(engine, &agent), "about": about, "alone": alone}))
}

/// What a file depends on and what depends on it: what the code shows, and what somebody declared
/// (state_link).
fn deps(engine: &Engine, p: &Value) -> R {
    let agent = caller(engine, p).unwrap_or_default();
    let res = the_one(engine, &agent, req(p, "resource")?);
    let (mut uses, mut used) = (Vec::new(), Vec::new());
    engine.read(|s| {
        for e in &s.edges {
            let declared = |other: &str| json!({"resource": other, "via": e.rel, "by": s.agent_label(&e.by)});
            if e.from == res {
                uses.push(declared(&e.to));
            }
            if e.to == res {
                used.push(declared(&e.from));
            }
        }
    });
    let idx = engine.index.read().unwrap();
    let seen = |found: BTreeSet<Dependent>, declared: Vec<Value>| -> Value { found.into_iter().map(|d| json!({"resource": d.resource, "via": d.via})).chain(declared).collect() };
    Ok(json!({"resource": res, "depends_on": seen(idx.dependencies(&res), uses), "dependents": seen(idx.dependents(&res), used)}))
}

fn ack(engine: &Engine, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let mut ids = list(p, "ids");
    if ids.is_empty() {
        ids = engine.read(|s| s.pending_for(&agent).iter().map(|n| n.id.clone()).collect());
    }
    engine.commit(&agent, None, vec![Body::Acked { agent: agent.clone(), ids: ids.clone() }])?;
    Ok(json!({"acked": ids.len()}))
}

fn close_problem(engine: &Engine, p: &Value) -> R {
    let agent = caller(engine, p)?;
    let id = req(p, "id")?.to_string();
    if let Some(seq) = id.strip_prefix('q').and_then(|n| n.parse::<Seq>().ok()) {
        return heard(engine, &agent, seq);
    }
    let open = engine.read(|s| s.conflicts.get(&id).map(|c| c.status == "open")).ok_or(format!("no conflict {id}"))?;
    if !open {
        return Ok(json!({"ok": true, "already": true}));
    }
    engine.commit(&agent, None, vec![Body::ConflictResolved { id, by: agent.clone(), note: ps(p, "note").unwrap_or("").to_string() }])?;
    Ok(json!({"ok": true}))
}

/// The human is done with what an agent wrote to them, up to this message. (Who has read a report has
/// answered no question.)
fn heard(engine: &Engine, by: &str, message: Seq) -> R {
    if !by.starts_with("human") {
        return Err("it was written to the human, and only they say that it is settled".into());
    }
    let ids: Vec<String> = engine.read(|s| {
        let Some(this) = s.questions.get(&message) else { return vec![] };
        s.questions.range(..=message).filter(|(_, q)| q.agent == this.agent && (q.report || !this.report)).map(|(seq, _)| format!("q{seq}")).collect()
    });
    if ids.is_empty() {
        return Ok(json!({"ok": true, "already": true}));
    }
    engine.commit(by, None, vec![Body::Acked { agent: by.to_string(), ids }])?;
    Ok(json!({"ok": true}))
}

fn open_problem(engine: &Engine, p: &Value) -> R {
    let agent = caller(engine, p)?;
    one_of(p, "severity", &["info", "warn", "high"])?;
    let refs = list(p, "refs");
    let kind = a_word(ps(p, "conflict_kind").or_else(|| ps(p, "kind")).unwrap_or("issue"), "conflict_kind")?;
    let key = format!("manual:{kind}:{}", refs.join(","));
    let mut agents = vec![agent.clone()];
    agents.extend(list(p, "agents"));
    let c = Conflict {
        id: String::new(),
        key,
        kind,
        severity: ps(p, "severity").unwrap_or("warn").to_string(),
        // (a problem's text is State's everywhere else, so here it says whose words it holds)
        title: quote(req(p, "title")?),
        detail: ps(p, "detail").map(|d| quote_to(d, MESSAGE)).unwrap_or_default(),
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
    // looked up and opened in one step: two agents that report one problem at once open one
    let mut dup = None;
    let ev = engine.commit_if(&agent, |s| {
        dup = s.open_conflict_by_key(&c.key).map(|c| c.id.clone());
        if dup.is_some() { vec![] } else { vec![Body::ConflictOpened { conflict: c }] }
    })?;
    if let Some(id) = dup {
        return Ok(json!({"id": id, "duplicate": true}));
    }
    let id = ev.iter().find_map(|e| if let Body::ConflictOpened { conflict } = &e.body { Some(conflict.id.clone()) } else { None });
    Ok(json!({"id": id}))
}

/// A message to an agent, to several, to everyone or to the person running them.
fn tell(engine: &Engine, p: &Value) -> R {
    let (from, actor) = speaker(engine, p)?;
    let text = req(p, "text")?.to_string();
    // refused, not cut: the sender can still say it in another way
    let long = text.chars().count();
    if long > MESSAGE {
        return Err(format!("the message has {long} characters and at most {MESSAGE} are delivered: send the point of it, and put the rest in a file or in a task's detail and name it"));
    }
    let to = recipients(engine, p, &actor)?;
    let sent_to = engine.read(|s| match &to[..] {
        [None] => "every session at work".to_string(),
        [Some(one)] => match s.agents.get(one).filter(|a| a.status == "ended") {
            // who takes over does not read another's messages
            Some(a) => format!("{}, whose session ended {} min ago: it reads this only if it is resumed.{} What whoever continues must know belongs in a note on the task (state_task action=update) or in state_remember", s.agent_label(one), (now_ms() - a.last_seen).max(0) / 60_000, free_now(s, one)),
            None => s.agent_label(one),
        },
        several => format!("{} agents: {}", several.len(), several.iter().flatten().map(|a| s.agent_label(a)).collect::<Vec<_>>().join(", ")),
    });
    // one agent, asked by another: the sender may have nothing to do until it answers
    let answers = !is_operator(&actor) && matches!(&to[..], [Some(one)] if !is_operator(one) && engine.read(|s| s.session_open(one)));
    // (a session between two turns hears it when somebody starts the next one: State starts none, but for a
    // channel. And one in a long call, or without hooks, is only not seen for a while)
    let idle = matches!(&to[..], [Some(one)] if engine.read(|s| s.agents.get(one).is_some_and(|a| a.status == "idle")));
    // only the sender knows whether it needs an answer, and what is not said to be a report is a
    // question. (So is what asks something, whatever it is called: a question must not be missed)
    let to_human = to.first().is_some_and(|t| t.as_deref() == Some("human")) && !is_operator(&actor);
    let asks = text.contains(['?', '？', '؟']);
    let report = to_human && p["report"] == true && !asks;
    let bodies = to.into_iter().map(|to| Body::Note { from: from.clone(), to, text: text.clone(), report }).collect();
    engine.commit(&actor, None, bodies)?;
    if to_human {
        return Ok(json!({"ok": true, "text": match (report, p["report"] == true) {
            (true, _) => "Sent to the human, as a report: they read it when they look.",
            (_, true) => "Sent to the human. It asks them something, so it waits for their answer and not among the reports.",
            _ => "Sent to the human: it waits for their answer. (What needs none is sent with report=true.)",
        }}));
    }
    let turn = if idle { format!(" It is idle: its turn is over, or State has seen no step of it for {} min. It reads this with its next step, which the message brings about only if it runs with a channel: if this cannot wait, tell your human, or reach it with a tool that wakes it.", crate::housekeeping::IDLE_AFTER / 60_000) } else { String::new() };
    let wait = if answers { " If you can only wait for its answer or its push: state_sync with wait_s=300 returns when it is there (a sleep does not)." } else { "" };
    Ok(json!({"ok": true, "text": format!("Sent to {sent_to}.{turn}{wait}")}))
}

/// What an agent that is gone changed last and nobody at work is on: who waits for it to change that
/// again would wait in vain.
fn free_now(s: &State, gone: &str) -> String {
    let now = now_ms();
    let mut last: Vec<(&String, Ms)> = crate::overlap::changed_since(s, gone, now - crate::engine::OVERLAP_WINDOW).filter(|(r, _)| !crate::groundwork::taken(s, r, now)).collect();
    if last.is_empty() {
        return String::new();
    }
    last.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
    format!(" Nobody is on {} now: if it is yours to change, change it yourself.", crate::reactor::few_files(last.into_iter().map(|(r, _)| r)))
}

/// Whose words a message is shown as, and who the log says sent it. An agent speaks as itself:
/// State cannot tell whether its human asked for the message, so only operators and the dashboard
/// speak for the human.
fn speaker(engine: &Engine, p: &Value) -> Result<(String, String), String> {
    if let Some(f) = ps(p, "from") {
        return Ok((f.to_string(), f.to_string()));
    }
    let who = operator(engine, p)?;
    if who == "supervisor" {
        return Ok(("the supervisor".into(), who));
    }
    if ps(p, "by").is_none() {
        let me = caller(engine, p)?;
        if !is_operator(&me) {
            return Ok((engine.read(|s| s.agent_label(&me)), me));
        }
    }
    let from = format!("the human ({})", who.trim_start_matches("human "));
    // (`by` may be a bare name: whose words these are is read off the actor)
    Ok((from, if is_operator(&who) { who } else { format!("human via {who}") }))
}

/// Whom a message of `from` is for; None: everyone.
fn recipients(engine: &Engine, p: &Value, from: &str) -> Result<Vec<Option<String>>, String> {
    let to = match ps(p, "to") {
        None | Some("all" | "everyone") => return Ok(vec![None]),
        Some(to) => to,
    };
    // a question only the person can answer: it reaches them through their assistant and the
    // dashboard (feed.rs), never as an agent's notification
    if ["human", "the human", "user", "the user", "operator"].contains(&to.to_lowercase().as_str()) {
        return Ok(vec![Some("human".into())]);
    }
    // a name that fits an agent fits its subagents, and mostly the agent is meant: a subagent gets what
    // is sent to its id, or by a name that fits no session (but the one that writes to its own)
    let mut found = resolve_agents(engine, to);
    let sessions: Vec<String> = engine.read(|s| found.iter().filter(|a| s.agents.get(*a).is_some_and(|a| !a.is_subagent())).cloned().collect());
    if sessions.iter().any(|a| a != from) {
        found = sessions;
    }
    if found.is_empty() {
        // it left: the message waits for it, and the sender hears what that means
        let session = engine.read(|s| ended(s, to, &|a| !a.is_subagent()));
        found.push(session.map_or_else(|| one_agent(engine, to), Ok)?);
    }
    if found.len() > 1 && p["all_matching"] != true {
        let names: Vec<String> = engine.read(|s| found.iter().map(|a| format!("{a} ({})", s.agent_label(a))).collect());
        return Err(format!("'{to}' matches several agents: {}. Use an exact id, or all_matching=true", names.join(", ")));
    }
    Ok(found.into_iter().map(Some).collect())
}

fn digest(engine: &Engine, p: &Value) -> R {
    let mut q = p.clone();
    q["agent"] = json!(about(p).map(|a| one_agent(engine, a)).transpose()?);
    // an agent that asks for all of them means its project (the human sees every repository)
    if p.get("about") == Some(&json!("")) {
        let me = caller(engine, p)?;
        q["repo"] = json!(engine.read(|s| s.agents.get(&me).and_then(|a| a.repo.clone())));
    }
    let d = crate::digest::digest(engine, &q);
    Ok(if ps(p, "format") == Some("text") { json!({"text": d["text"]}) } else { d })
}

fn attention(engine: &Engine, p: &Value) -> R {
    // `all`: what work that stopped left behind item by item, not one line per repository
    let all = p["all"] == true;
    let items = if all { crate::attention::all_items(engine) } else { crate::attention::queue(engine) };
    if ps(p, "format") == Some("text") {
        return Ok(json!({"text": crate::replies::attention(&items, all, &dashboard_url(engine, p)), "count": items.len()}));
    }
    Ok(json!({"items": items}))
}

fn agent_page(engine: &Engine, p: &Value) -> R {
    let id = one_agent(engine, req(p, "id")?)?;
    let mut page = view::agent_view(engine, &id);
    page["url"] = json!(format!("{}/#agent/{id}", dashboard_url(engine, p)));
    Ok(page)
}

fn traces(engine: &Engine, p: &Value) -> R {
    let live = engine.live.lock().unwrap();
    let agent = ps(p, "agent");
    Ok(json!(live.traces.iter().filter(|t| agent.is_none_or(|a| t.agent == a)).take(300).collect::<Vec<_>>()))
}

/// Pause an agent or let it go on.
fn pause(engine: &Engine, p: &Value) -> R {
    let by = operator(engine, p)?;
    let id = req(p, "id")?;
    let target = one_target(engine, p, id)?.ok_or(format!("no active agent matches '{id}'"))?;
    let paused = p["paused"].as_bool().unwrap_or(true);
    engine.commit(&by, None, vec![Body::AgentControl { agent: target.clone(), paused, by: by.clone(), reason: ps(p, "reason").unwrap_or("").to_string() }])?;
    let now = if paused { "is paused (enforced on its next edit where hooks run)" } else { "is resumed" };
    Ok(json!({"ok": true, "text": format!("{} {now}.", engine.read(|s| s.agent_label(&target)))}))
}

/// The agent a pause or a wake acts on. In the cloud it is among those `Cloud::authorize` checked
/// (`targets`); else among those `id` matches now.
fn one_target(engine: &Engine, p: &Value, id: &str) -> Result<Option<String>, String> {
    let mut found = match p["targets"].as_array() {
        Some(checked) => engine.read(|s| checked.iter().filter_map(|a| a.as_str().map(str::to_string)).filter(|a| s.agents.contains_key(a)).collect()),
        None => resolve_agents(engine, id),
    };
    if found.len() > 1 {
        return Err(format!("'{id}' matches several agents: {}; use an exact id", found.join(", ")));
    }
    Ok(found.pop())
}

/// What becomes of a request to wake an agent on another machine: that machine's edge reads it
/// from the log, if it is there.
fn asked_to_wake(engine: &Engine, agent: &str) -> String {
    let machine = engine.read(|s| s.agents.get(agent).and_then(|a| crate::identities::edge_of(&a.cwd).map(str::to_string)));
    // an edge that listens asks for news at least every 25 s
    let heard = machine.as_ref().and_then(|m| engine.live.lock().unwrap().edges.get(m).copied()).unwrap_or(0);
    let away = (now_ms() - heard.max(engine.started)) / 60_000;
    match machine {
        Some(m) if away >= 1 => format!("{m} is not connected (nothing heard from it for {away} min{}): the agent wakes up if the machine comes back within {} min. After that, ask again.", if heard == 0 { " or more" } else { "" }, crate::edge::WAKE_WITHIN / 60_000),
        _ => "Asked the agent's machine to wake it up.".into(),
    }
}

fn snooze(engine: &Engine, p: &Value) -> R {
    let by = operator(engine, p)?;
    let hours = p["hours"].as_f64().unwrap_or(4.0).clamp(0.1, 24.0 * 14.0);
    engine.commit(&by, None, vec![Body::Snoozed { id: req(p, "id")?.to_string(), until: now_ms() + (hours * 3600_000.0) as Ms, by: by.clone() }])?;
    Ok(json!({"ok": true}))
}

/// A human (or supervisor) lock: agents with hooks are blocked from editing it. It is held as
/// "human", whichever assistant asked: any session of the human's may release it.
fn freeze(engine: &Arc<Engine>, p: &Value) -> R {
    let mut q = p.clone();
    q["via"] = Value::Null;
    let by = operator(engine, &q)?;
    q["agent"] = json!(by);
    q["mode"] = json!("exclusive");
    q["force"] = json!(true);
    if let Some(me) = ps(p, "as").and_then(|a| resolve_agents(engine, a).into_iter().next()) {
        // resolve paths against an agent's worktree when given
        q["resources"] = json!(res_list(engine, &me, p, "resources"));
    } else {
        let cwd = ps(p, "cwd").unwrap_or("");
        q["resources"] = json!(list(p, "resources").iter().map(|r| the_humans(engine, cwd, r)).collect::<Result<Vec<_>, _>>()?);
    }
    claims::acquire(engine, &q)
}

/// What a path means that the human freezes or lets go, who stands in `cwd`.
pub(crate) fn the_humans(engine: &Engine, cwd: &str, r: &str) -> Result<String, String> {
    let res = from_here(engine, cwd, r).map_or_else(|| in_its_project(engine, r), Ok)?;
    Ok(whole(engine, "human", cwd, res))
}

/// A path to freeze, from somebody who stands in no project: the project that has it. One that
/// several could mean is asked about: a freeze in the wrong project leaves the right one open.
fn in_its_project(engine: &Engine, r: &str) -> Result<String, String> {
    if r.starts_with('/') {
        return Err(format!("{} is in no project State can see, so nothing was frozen", crate::words::name(r, 200)));
    }
    if r.contains(':') {
        return Ok(r.to_string());
    }
    let rel = r.trim_start_matches("./").trim_end_matches('/');
    let path = rel.trim_end_matches('*');
    let is_it = |p: &str| if rel.ends_with('*') { p.starts_with(path) } else { p.strip_prefix(path).is_some_and(|x| x.is_empty() || x.starts_with('/')) };
    let mut could = projects_with(engine, is_it);
    if could.is_empty() {
        could = projects_with(engine, |_| true);
        could.extend(projects_at_work(engine));
    }
    match could.iter().collect::<Vec<_>>()[..] {
        [] => Ok(r.to_string()),
        [one] => Ok(file_res(one, rel) + if r.ends_with('/') { "/" } else { "" }),
        ref several => {
            let names: Vec<String> = several.iter().map(|repo| file_res(repo, rel)).collect();
            Err(format!("{} could be in several projects, so nothing was frozen: name it as {}", crate::words::name(r, 200), first(&names, 4, " or ")))
        }
    }
}

fn link(engine: &Engine, p: &Value, removed: bool) -> R {
    let agent = caller(engine, p)?;
    let from = the_one(engine, &agent, req(p, "from")?);
    let rel = ps(p, "rel").unwrap_or("depends_on");
    // (one that was recorded before links were single words can still be taken out)
    let rel = if removed { rel.to_string() } else { a_word(rel, "rel")? };
    let to = the_one(engine, &agent, req(p, "to")?);
    engine.commit(&agent, None, vec![Body::EdgeSet { edge: Edge { from, rel, to, by: agent.clone() }, removed }])?;
    Ok(json!({"ok": true}))
}

/// A label as it is typed: a folder with a space in its name stands in quotes in it (`words::name`),
/// and who asks for it may leave them out.
pub(crate) fn spoken(label: &str) -> String {
    label.replace(['"', '\''], "").to_lowercase()
}

/// The branch an agent works on, "" when that is not known.
fn branch(s: &State, a: &crate::model::Agent) -> String {
    crate::overlap::agent_branch(s, &a.id).unwrap_or_default()
}

/// Active agents matching an id or a piece of their name ("codex", "shop-ui"), or the branch they work
/// on: a team that split its work by branches knows each other by these.
pub(crate) fn resolve_agents(engine: &Engine, q: &str) -> Vec<String> {
    let q = q.to_lowercase();
    engine.read(|s| {
        if s.agents.contains_key(&q) {
            return vec![q.clone()];
        }
        let q = spoken(&q);
        let exact: Vec<String> = s.active_agents().filter(|a| spoken(&s.agent_label(&a.id)) == q).map(|a| a.id.clone()).collect();
        let on = |what: &dyn Fn(&str) -> bool| -> Vec<String> { s.active_agents().filter(|a| what(&branch(s, a).to_lowercase())).map(|a| a.id.clone()).collect() };
        let some = |found: Vec<String>| (!found.is_empty()).then_some(found);
        let named = || s.active_agents().filter(|a| spoken(&s.agent_label(&a.id)).contains(&q)).map(|a| a.id.clone()).collect();
        some(exact).or_else(|| some(on(&|b| b == q))).or_else(|| some(named())).unwrap_or_else(|| on(&|b| b.contains(&q)))
    })
}

/// The agent that a question is about: by id, by the name of one at work, or of one that ended.
pub(crate) fn one_agent(engine: &Engine, q: &str) -> Result<String, String> {
    resolve_agents(engine, q).into_iter().next().or_else(|| engine.read(|s| ended(s, q, &|_| true))).ok_or_else(|| format!("no agent matches '{q}'. Working now: {}", working(engine)))
}

/// The agent seen last that `q` fits, of those that `may` be meant, also one that ended.
fn ended(s: &State, q: &str, may: &dyn Fn(&crate::model::Agent) -> bool) -> Option<String> {
    let fits = |a: &crate::model::Agent| a.id == q || spoken(&s.agent_label(&a.id)).contains(&spoken(q)) || branch(s, a).to_lowercase().contains(&spoken(q));
    s.agents.values().filter(|a| may(a) && fits(a)).max_by_key(|a| a.last_seen).map(|a| a.id.clone())
}

/// The names an agent can be called by, for an answer to a name that fits none.
fn working(engine: &Engine) -> String {
    let with_branch = |s: &State, a: &crate::model::Agent| {
        let (label, on) = (s.agent_label(&a.id), branch(s, a));
        if on.is_empty() || label.contains(&on) { label } else { format!("{label} on {}", crate::words::name(&on, 60)) }
    };
    let names: Vec<String> = engine.read(|s| s.active_agents().map(|a| with_branch(s, a)).collect());
    if names.is_empty() { "nobody".into() } else { crate::replies::some(&names, 12) }
}

/// The whole project, for a human asking through their own agent.
fn report(engine: &Arc<Engine>, p: &Value) -> R {
    let mut snap = view::snapshot(engine);
    if ps(p, "format") == Some("json") {
        snap.as_object_mut().map(|o| o.remove("traces"));
        return Ok(snap);
    }
    let quiet = ["notified", "worktree_state", "agent_state", "touched"];
    let events = history::events(engine, &json!({"limit": 60})).unwrap_or_default();
    let recent = events.as_array().into_iter().flatten().filter(|e| !quiet.contains(&str(e, "kind"))).take(10).map(|e| str(e, "text").to_string()).collect();
    Ok(json!({"text": crate::replies::report(&snap, recent, &dashboard_url(engine, p))}))
}

/// Where the dashboard lives, for links in answers to operators. A server has one for each workspace,
/// and knows the address it is reached by from the request (`cloud_api.rs`).
pub fn dashboard_url(engine: &Engine, p: &Value) -> String {
    let at = ps(p, "dashboard").filter(|_| engine.remote);
    at.map(str::to_string).unwrap_or_else(own_url)
}

/// The methods whose answers link to the dashboard.
pub const LINKS: &[&str] = &["attention", "view.agent", "events.search", "branch.report", "state.report"];

fn own_url() -> String {
    std::env::var("STATE_PUBLIC_URL").unwrap_or_else(|_| format!("http://{}", std::env::var("STATE_ADDR").unwrap_or_else(|_| "127.0.0.1:7777".into())))
}

/// Who is intervening: the dashboard sends `by` ("human"), an assistant sends its kind+cwd and
/// acts on the human's behalf. Every intervention is logged with this actor.
pub(crate) fn operator(engine: &Engine, p: &Value) -> Result<String, String> {
    if let Some(b) = ps(p, "by") {
        return Ok(b.to_string());
    }
    let me = caller(engine, p)?;
    if let Some(via) = ps(p, "via").filter(|_| me == "human") {
        // their own assistant (mcp.rs): several sessions may have the human's key, so say which
        Ok(format!("human via {}", line(via, 80)))
    } else if is_operator(&me) {
        Ok(me)
    } else {
        Ok(format!("human via {}", engine.read(|s| s.agent_label(&me))))
    }
}

pub(crate) fn pending_text(engine: &Engine, agent: &str) -> Vec<String> {
    engine.read(|s| s.pending_for(agent).iter().take(5).map(|n| format!("[{}] {}", n.id, line(&n.text, 2 * MESSAGE))).collect())
}

/// Compact picture for an agent: who else is here and doing what, what is claimed, open work.
fn overview(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p).unwrap_or_default();
    crate::sessions::alive(engine, &agent);
    if let Some(about) = ps(p, "about").filter(|a| !a.trim().is_empty()) {
        return Ok(json!({"text": crate::look::look(engine, &agent, about), "version": engine.durable_seq()}));
    }
    // reading must not consume anyone's messages
    let text = crate::briefing::briefing_sized(engine, &agent, crate::briefing::OVERVIEW_ROWS, 16_000);
    // the first line tells a new session how to work with State; whoever asks has read it
    let rest = text.split_once('\n').map(|x| x.1).unwrap_or("Nobody else is working here, and nothing is claimed, planned or decided yet.");
    crate::company::says_alone(engine, &agent);
    let me = if agent.is_empty() { String::new() } else { format!("You are {} ({agent}).\n", engine.read(|s| s.agent_label(&agent))) };
    Ok(json!({"text": format!("{me}{rest}"), "version": engine.durable_seq()}))
}

/// The one call an agent needs: deliver pending notifications and summarize what changed since
/// it last looked. Token-cheap: plain lines.
fn sync(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = caller(engine, p)?;
    crate::sessions::alive(engine, &agent);
    let since = p["since"].as_u64();
    // `resources`: news that goes with another answer. An agent with hooks gets what a step on these
    // files brings, the rest comes as its digest; one without hooks has no other step to get it on
    let hooked = engine.read(|s| s.agents.get(&agent).is_some_and(|a| a.has_hooks()));
    let step = p.get("resources").filter(|_| hooked).map(|_| res_list(engine, &agent, p, "resources"));
    let notes = crate::delivery::deliver_for(engine, &agent, if step.is_some() { 4 } else { 10 }, step.as_deref());
    let mut text: Vec<String> = engine.cut_off().map(|c| format!("[state] {c}")).into_iter().collect();
    if !notes.is_empty() {
        text.push(notes);
    }
    if let Some(new) = knowledge::news(engine, &agent) {
        text.push(new);
    }
    if let Some(since) = since {
        let c = call(engine, "state.changes", &json!({"agent": agent, "since": since}))?;
        let lines: Vec<&str> = arr(&c, "changes").iter().filter_map(|l| l.as_str()).collect();
        if !lines.is_empty() {
            text.push(format!("Since v{since}:\n{}", lines.join("\n")));
        }
        text.extend(ps(&c, "only_here").map(str::to_string));
    }
    if text.is_empty() {
        let alone = crate::company::says_alone(engine, &agent);
        text.push(if alone { "No new changes affecting you: no other agent works here now." } else { "No new changes affecting you." }.into());
    }
    Ok(json!({"version": engine.durable_seq(), "agent": agent, "text": text.join("\n")}))
}
