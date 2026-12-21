//! MCP server over stdio. A thin, stateless proxy to the daemon's RPC: it adds the agent's kind
//! and working directory (that is how the daemon knows who is calling) and piggybacks pending
//! notifications on every reply, so agents without hooks still receive changes.

use crate::client;
use serde_json::{json, Value};
use std::io::{BufRead, Write};

fn tools() -> Value {
    let s = |d: &str| json!({"type": "string", "description": d});
    let a = |d: &str| json!({"type": "array", "items": {"type": "string"}, "description": d});
    json!([
        {"name": "state_sync", "description": "What changed in the shared workspace that affects you: other agents' edits to code you depend on, contract changes, conflicts, decisions, directives from humans. Call at the start of a task, before editing shared code, and when you finish.",
         "inputSchema": {"type": "object", "properties": {"since": {"type": "integer", "description": "version from a previous sync, to also list changes since then"}}}},
        {"name": "state_digest", "description": "What was done in a period, per agent, in a few lines: files changed, public API changes, decisions, commits, tasks finished, problems. Answers questions like 'what happened today?' or 'what did codex do in the last hour?'.",
         "inputSchema": {"type": "object", "properties": {"period": {"type": "string", "enum": ["hour", "today", "week"]}, "agent": s("optional agent id to focus on")}}},
        {"name": "state_overview", "description": "Who else is working here, on what, what is claimed, open tasks, conflicts, active decisions and key knowledge.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "state_report", "description": "The state of the whole project for the human you work with: active agents and what they do, where their work meets, open conflicts, claims, tasks, decisions, notes to verify, uncommitted work, recent changes. Use it when the user asks what is going on. To say what you did or are doing, use state_intend.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "state_tell", "description": "Send a message to another agent, or to all of them. It is shown as coming from you. A message to one agent reaches it on its next step; a message to everyone arrives as news at their next pause, so do not use it to report your own progress (state_intend does that). to=\"human\" reaches the person running the agents, through their own assistant: only for a question only they can answer, or something they must know now.",
         "inputSchema": {"type": "object", "properties": {"text": s("the message"), "to": s("agent id or part of its name, e.g. codex or shop-ui; \"human\" for the person; omit for everyone"), "all_matching": {"type": "boolean", "description": "send it to every agent the name matches"}}, "required": ["text"]}},
        {"name": "state_intend", "description": "Announce what you are about to do and which files/resources it will change, so other agents can avoid or adapt.",
         "inputSchema": {"type": "object", "properties": {"text": s("the plan in one sentence"), "resources": a("repo-relative file paths, globs ending in *, or ids like api:/api/login")}, "required": ["text"]}},
        {"name": "state_claim", "description": "Reserve what git cannot merge before changing it: a migration number (migrations/), a lockfile, a generated or binary file, or a shared resource named by an id such as db:test or env:staging. Such a claim keeps others out: it is all-or-nothing, fails if another agent holds an overlapping claim, and others' edits to what you hold are refused. Code files need no lock, since git merges them line by line: a claim on one only tells the others you work there and stops nobody. A claim is a lease that frees itself when you stop working, when you mark your task done, or soon after someone starts waiting for it. Your own subagents share it.",
         "inputSchema": {"type": "object", "properties": {"resources": a("paths or ids; a trailing * claims a prefix"), "mode": {"type": "string", "enum": ["exclusive", "shared"]}, "ttl_s": {"type": "integer", "description": "lease length in seconds (renewed by your activity)"}, "wait_s": {"type": "integer", "description": "if it is held, wait up to this many seconds (max 600) for it to free instead of failing at once; use it when you have nothing else to do"}, "reason": s("why")}, "required": ["resources"]}},
        {"name": "state_release", "description": "Release your claims (all, or the given resources). With others=true and ids or resources, release another agent's claim — only when the user asks you to.",
         "inputSchema": {"type": "object", "properties": {"resources": a("paths or ids; empty = all of yours"), "ids": a("claim ids"), "others": {"type": "boolean"}, "reason": s("why")}}},
        {"name": "state_task", "description": "Shared task list. action=create|claim|update|list|get. Claiming is atomic and fails if the task is taken or its dependencies are not done; it answers the task's full text and every note left on it. Leave a note on a task for whoever takes it next: what you did, found, or left undone. get shows one task, done ones too.",
         "inputSchema": {"type": "object", "properties": {"action": {"type": "string", "enum": ["create", "claim", "update", "list", "get"]}, "id": s("task id"), "title": s(""), "detail": s(""), "deps": a("task ids this depends on"), "resources": a("files it touches"), "assignee": s("agent id"), "status": {"type": "string", "enum": ["open", "claimed", "done", "cancelled", "blocked"]}, "note": s("for whoever takes the task next; added to the notes already there"), "wait_s": {"type": "integer", "description": "with action=list: if nothing can be claimed yet because the tasks left wait on others' tasks, wait up to this many seconds (max 600) for one to become claimable"}}, "required": ["action"]}},
        {"name": "state_decide", "description": "Record an architectural or operational decision with its rationale so every agent (and future sessions) follows it. Use topic+choice to let contradictions be detected; supersedes replaces an older decision.",
         "inputSchema": {"type": "object", "properties": {"title": s("the decision"), "rationale": s("why"), "topic": s("short key, e.g. auth.session"), "choice": s("the chosen option"), "scope": a("files/resources it governs"), "evidence": a("commits, links, ids"), "supersedes": s("decision id")}, "required": ["title", "rationale"]}},
        {"name": "state_remember", "description": "Save a durable fact for other agents and future sessions. Anchor it to the files it describes: it is flagged stale automatically when their contract changes. Duplicates merge.",
         "inputSchema": {"type": "object", "properties": {"title": s("one line"), "body": s("1-3 sentences"), "keywords": a(""), "anchors": a("files the fact is about"), "derived_from": a("decision ids")}, "required": ["title", "body"]}},
        {"name": "state_recall", "description": "Search shared knowledge and decisions. Stale notes are marked; verify them before relying on them.",
         "inputSchema": {"type": "object", "properties": {"query": s("question or keywords")}, "required": ["query"]}},
        {"name": "state_deps", "description": "What a file depends on and what depends on it (imports and HTTP API calls, across worktrees).",
         "inputSchema": {"type": "object", "properties": {"resource": s("path or id")}, "required": ["resource"]}},
        {"name": "state_link", "description": "Declare a dependency the code does not show (e.g. a doc, a schema, a service).",
         "inputSchema": {"type": "object", "properties": {"from": s("dependent"), "to": s("dependency"), "rel": s("default depends_on")}, "required": ["from", "to"]}},
        {"name": "state_resolve", "description": "Close something by id: a conflict (x…) as resolved, a note (m…) as verified/stale/invalid, or a decision (d…) as revoked (the human's assistant only: an agent asks the human with state_tell).",
         "inputSchema": {"type": "object", "properties": {"id": s("conflict, note or decision id"), "note": s("how it was resolved / why"), "status": {"type": "string", "enum": ["active", "stale", "invalid", "archived", "revoked", "superseded"], "description": "a note: active (you checked it: still true), stale, invalid or archived; a decision: revoked or superseded"}}, "required": ["id"]}}
    ])
}

/// Extra tools for a human's assistant ("operator") and for a supervisor agent.
fn operator_tools() -> Value {
    let s = |d: &str| json!({"type": "string", "description": d});
    let a = |d: &str| json!({"type": "array", "items": {"type": "string"}, "description": d});
    json!([
        {"name": "state_attention", "description": "Everything that needs a human or supervisor right now, most urgent first: problems between agents, unread messages, quiet agents holding locks or tasks, notes to re-check, failing agents. Each item lists the exact actions (method + params) that resolve it. What work that stopped left behind is one line per repository; all=true lists it item by item.",
         "inputSchema": {"type": "object", "properties": {"all": {"type": "boolean", "description": "list leftovers of stopped work item by item"}}}},
        {"name": "state_search", "description": "Search what happened, like the Activity page: stories (an event and what followed from it) filtered by words, type, agent and period. E.g. 'what happened with auth today', 'all API changes this week', 'what did codex do in the last hour'.",
         "inputSchema": {"type": "object", "properties": {"query": s("words to look for"), "type": {"type": "string", "enum": ["all", "problems", "api", "decisions", "commits", "messages", "tasks", "files"]}, "agent": s("agent id or part of its name"), "period": {"type": "string", "enum": ["hour", "today", "week"]}}}},
        {"name": "state_branch", "description": "One branch in detail: who works on it, whether it looks safe to merge and why not, its commits, what it is missing from the base, what is not committed.",
         "inputSchema": {"type": "object", "properties": {"branch": s("branch or folder name"), "agent": s("or: the agent working on it")}}},
        {"name": "state_agent", "description": "One agent in detail: what it is doing, who its work affects and is affected by, its files, commits, locks, tasks, what it was told and what it did next, its timeline and stats.",
         "inputSchema": {"type": "object", "properties": {"id": s("agent id or a unique part of its name")}, "required": ["id"]}},
        {"name": "state_file", "description": "One file across all agents and branches: who edits it, who depends on it, its public API, versions per branch, decisions and notes about it, and its history.",
         "inputSchema": {"type": "object", "properties": {"resource": s("repo-relative path or id")}, "required": ["resource"]}},
        {"name": "state_watch", "description": "Wait (up to timeout_s, max 55) until something changes after version `since`, then return what changed and how many items need attention. Use in a loop to supervise without polling.",
         "inputSchema": {"type": "object", "properties": {"since": {"type": "integer"}, "timeout_s": {"type": "integer"}}, "required": ["since"]}},
        {"name": "state_pause", "description": "Pause an agent: it is told to stop, and agents with hooks are blocked from editing until resumed. Give a reason.",
         "inputSchema": {"type": "object", "properties": {"id": s("agent id or unique part of its name"), "reason": s("why")}, "required": ["id", "reason"]}},
        {"name": "state_resume", "description": "Resume a paused agent.",
         "inputSchema": {"type": "object", "properties": {"id": s("agent id or unique part of its name"), "reason": s("optional note")}, "required": ["id"]}},
        {"name": "state_wake", "description": "Start a quiet agent again with a message: resumes its own session if possible, otherwise starts a new session in its worktree with a hand-over. Spends tokens; use only when the user asks or an attention item calls for it.",
         "inputSchema": {"type": "object", "properties": {"id": s("agent id or unique part of its name"), "text": s("what it should do")}, "required": ["id", "text"]}},
        {"name": "state_freeze", "description": "Freeze files so no agent edits them (agents with hooks are blocked) until unlocked. Give a reason.",
         "inputSchema": {"type": "object", "properties": {"resources": a("repo-relative paths or ids; a trailing * freezes a folder"), "reason": s("why"), "ttl_s": {"type": "integer"}}, "required": ["resources", "reason"]}}
    ])
}

/// Render an agent page compactly for a model's context.
fn agent_text(v: &Value) -> String {
    let mut o = Vec::new();
    let st = &v["stats"];
    o.push(format!("{} [{}] on {} — session {} min, active {} min, quiet for {} min{}", v["label"].as_str().unwrap_or(""), v["status"].as_str().unwrap_or(""), v["branch"].as_str().unwrap_or("-"), st["session_ms"].as_i64().unwrap_or(0) / 60000, st["active_ms"].as_i64().unwrap_or(0) / 60000, st["quiet_for_ms"].as_i64().unwrap_or(0) / 60000, if v["paused"].is_null() { "" } else { " — PAUSED" }));
    if let Some(t) = v["intention"]["text"].as_str() {
        o.push(format!("Working on: {t}"));
    }
    if let Some(plan) = v["intention"]["plan"].as_array() {
        for p in plan.iter().take(8) {
            o.push(format!("  [{}] {}", if p["status"] == "completed" { "x" } else if p["status"] == "in_progress" { ">" } else { " " }, p["text"].as_str().unwrap_or("")));
        }
    }
    let list = |title: &str, items: Vec<String>, o: &mut Vec<String>| {
        if !items.is_empty() {
            o.push(format!("{title}:"));
            o.extend(items.into_iter().map(|i| format!("- {i}")));
        }
    };
    let arr = |k: &str| v[k].as_array().cloned().unwrap_or_default();
    list("Waiting for it", arr("waiting").iter().map(|n| n["text"].as_str().unwrap_or("").to_string()).collect(), &mut o);
    list("Needs attention", arr("attention").iter().map(|n| format!("{}: {}", n["kind"].as_str().unwrap_or(""), n["title"].as_str().unwrap_or(""))).collect(), &mut o);
    list("Coupled with", arr("coupled").iter().map(|c| format!("{} {} via {} → {} ({}) — {}", c["direction"].as_str().unwrap_or(""), c["agent"].as_str().unwrap_or(""), c["file"].as_str().unwrap_or(""), c["dependent"].as_str().unwrap_or(""), c["via"].as_str().unwrap_or(""), c["state"].as_str().unwrap_or(""))).collect(), &mut o);
    list("Files changed", arr("files").iter().take(15).map(|f| format!("{}{}", f["file"].as_str().unwrap_or(""), if f["uncommitted"] == json!(true) { " (uncommitted)" } else { "" })).collect(), &mut o);
    list("Commits", arr("commits").iter().take(8).map(|c| c["subject"].as_str().unwrap_or("").to_string()).collect(), &mut o);
    list("Locks", arr("locks").iter().map(|c| format!("{} {} ({})", c["id"].as_str().unwrap_or(""), c["resource"].as_str().unwrap_or(""), c["reason"].as_str().unwrap_or(""))).collect(), &mut o);
    list("Told, and what it did next", arr("told").iter().take(8).map(|t| format!("{} → {}", t["text"].as_str().unwrap_or(""), t["then"]["text"].as_str().unwrap_or(if t["sent"] == json!(true) { "no action yet" } else { "not delivered yet" }))).collect(), &mut o);
    list("Recent", arr("timeline").iter().take(12).map(|e| e["text"].as_str().unwrap_or("").to_string()).collect(), &mut o);
    if let Some(r) = v["wake"]["report"].as_str().filter(|r| !r.is_empty()) {
        o.push(format!("What it said after its last wake-up: {r}"));
    }
    o.push(format!("Open in the dashboard: {}/#agent/{}", crate::rpc::dashboard_url(), v["id"].as_str().unwrap_or("")));
    o.push(format!("Stats: {} commits, {} uncommitted, problems caused {} / received {} / closed itself {}, {} failed of {} tool calls", st["commits"], st["uncommitted"], st["problems_caused"], st["problems_received"], st["self_resolved"], st["failed_calls"], st["calls"]));
    o.join("\n")
}

/// Wait for changes (long-poll) and push what concerns this session as channel events:
/// a worker gets its notifications, an operator what its human has not heard yet (feed.rs).
fn push_loop(out: std::sync::Arc<std::sync::Mutex<std::io::Stdout>>, me: Value, operator: bool) {
    let with = |mut p: Value| {
        for (k, v) in me.as_object().into_iter().flatten() {
            p[k] = v.clone();
        }
        p
    };
    let mut since = client::rpc("state.snapshot", json!({})).ok().and_then(|v| v["version"].as_u64()).unwrap_or(0);
    let emit = |content: String, meta: Value| {
        let msg = json!({"jsonrpc": "2.0", "method": "notifications/claude/channel", "params": {"content": content, "meta": meta}});
        let mut o = out.lock().unwrap();
        let _ = writeln!(o, "{msg}");
        let _ = o.flush();
    };
    loop {
        let r = client::rpc_timeout("state.wait", with(json!({"since": since, "timeout_s": 50})), 60_000);
        let Ok(v) = r else {
            std::thread::sleep(std::time::Duration::from_secs(5));
            continue;
        };
        since = v["version"].as_u64().unwrap_or(since);
        if operator {
            // what an agent wrote to the human at once, the rest folded into one aside every few minutes
            let Ok(f) = client::rpc("feed.take", json!({"cwd": me["cwd"], "mode": "due", "open": false})) else { continue };
            if let Some(t) = f["text"].as_str().filter(|t| !t.is_empty()) {
                emit(t.to_string(), json!({"kind": "feed", "messages": f["messages"], "fyi": f["fyi"]}));
            }
        } else {
            let Ok(list) = client::rpc("notify.list", with(json!({}))) else { continue };
            let items: Vec<Value> = list.as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                continue;
            }
            let ids: Vec<String> = items.iter().filter_map(|n| n["id"].as_str().map(|s| s.to_string())).collect();
            for n in &items {
                let mark = match n["severity"].as_str() { Some("high") => "[act]", Some("warn") => "[check]", _ => "[fyi]" };
                emit(format!("{mark} {}", n["text"].as_str().unwrap_or("")), json!({"severity": n["severity"], "kind": n["kind"]}));
            }
            let _ = client::rpc("notify.ack", with(json!({"ids": ids})));
        }
    }
}

/// The tools of a working agent, and with them those of an operator.
pub(crate) fn offered(operator: bool) -> Value {
    let mut list = tools();
    if let (true, Some(a), Value::Array(b)) = (operator, list.as_array_mut(), operator_tools()) {
        a.extend(b);
    }
    list
}

/// The RPC method of a tool, and its parameters.
fn route(name: &str, mut p: Value) -> (String, Value) {
    match name {
        "state_sync" => ("state.sync".into(), p),
        "state_overview" => ("state.overview".into(), p),
        "state_report" => ("state.report".into(), p),
        "state_digest" => {
            p["format"] = json!("text");
            ("digest".into(), p)
        }
        "state_attention" => {
            p["format"] = json!("text");
            ("attention".into(), p)
        }
        "state_agent" => ("view.agent".into(), p),
        "state_search" => ("events.search".into(), p),
        "state_branch" => ("branch.report".into(), p),
        "state_file" => ("view.file".into(), p),
        "state_watch" => ("state.wait".into(), p),
        "state_pause" => {
            p["paused"] = json!(true);
            ("agent.control".into(), p)
        }
        "state_resume" => {
            p["paused"] = json!(false);
            ("agent.control".into(), p)
        }
        "state_freeze" => ("lock.freeze".into(), p),
        "state_wake" => ("agent.wake".into(), p),
        "state_tell" => ("note.send".into(), p),
        "state_intend" => ("intent.set".into(), p),
        "state_claim" => ("claim.acquire".into(), p),
        "state_release" => ("claim.release".into(), p),
        "state_task" => {
            (format!("task.{}", p["action"].as_str().unwrap_or("list")), p)
        }
        "state_decide" => ("decision.record".into(), p),
        "state_remember" => {
            // the caller's `kind` (filled in for every call) is not the note's (spec M-MEM-3)
            if p.get("note_kind").is_none() {
                p["note_kind"] = json!("fact");
            }
            ("memory.remember".into(), p)
        }
        "state_recall" => {
            // what this agent has read a moment ago comes back as a title
            p["brief"] = json!(true);
            ("memory.recall".into(), p)
        }
        "state_deps" => ("deps.of".into(), p),
        "state_link" => ("edge.add".into(), p),
        "state_resolve" => {
            let id = p["id"].as_str().unwrap_or("");
            if id.starts_with('d') {
                if p.get("status").is_none() {
                    p["status"] = json!("revoked");
                }
                ("decision.status".into(), p)
            } else if id.starts_with('m') {
                if p.get("status").is_none() {
                    p["status"] = json!("active");
                }
                ("memory.status".into(), p)
            } else {
                ("conflict.resolve".into(), p)
            }
        }
        other => (other.to_string(), p),
    }
}

/// A plain list request (no status filter): the agent gets the short text form.
fn args_status_free(p: &Value) -> bool {
    p.get("status").is_none()
}

fn text_of(v: &Value) -> String {
    if let Some(t) = v.get("text").and_then(|t| t.as_str()) {
        return t.to_string();
    }
    serde_json::to_string(v).unwrap_or_default()
}

/// Who is on the other end of an MCP connection.
pub struct Ctx {
    pub kind: String,
    pub cwd: String,
    /// the agent's process, which its hooks name too (`callers.rs`); None over remote MCP
    pub process: Option<String>,
    /// set when the caller is known exactly (remote MCP: from its token)
    pub agent: Option<String>,
    pub operator: bool,
    pub channel: bool,
}

/// One JSON-RPC message in, one response out (None for notifications). Shared by the stdio server
/// and the remote HTTP endpoint; `call` reaches the daemon (over loopback, or in-process).
pub fn handle_message(msg: &Value, ctx: &Ctx, call: &dyn Fn(&str, Value, u64) -> Result<Value, String>) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg["method"].as_str().unwrap_or("");
    let ident = |mut p: Value| -> Value {
        if let Some(a) = &ctx.agent {
            p["agent"] = json!(a);
        }
        p["kind"] = json!(ctx.kind);
        p["cwd"] = json!(ctx.cwd);
        if let Some(pr) = &ctx.process {
            p["process"] = json!(pr);
        }
        // Claude Code names the step the call belongs to, and its hook of that step says whether a
        // subagent makes it (`callers.rs`)
        if let Some(step) = msg["params"]["_meta"]["claudecode/toolUseId"].as_str() {
            p["tool_use"] = json!(step);
        }
        p
    };
    let result: Option<Result<Value, (i64, String)>> = match method {
        "initialize" => Some(Ok(json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": if ctx.channel { json!({"tools": {"listChanged": false}, "experimental": {"claude/channel": {}}}) } else { json!({"tools": {"listChanged": false}}) },
            "serverInfo": {"name": "state", "version": env!("CARGO_PKG_VERSION")},
            "instructions": if ctx.operator { "You oversee a workspace where several AI agents work in parallel, for the person you talk to. When the person you talk to asks about the other agents, call state_attention once: from then on, news about the others comes to you on your own steps, marked \"[state] For your human\". Pass it on as a short aside (one to three lines, in the user's language) in your next message to them, and keep doing what they asked; pass on a message an agent wrote to them as it is. The agents settle things among themselves: only report, do not act on the news unless the user asks. state_report for the big picture, state_attention for what needs action (each item lists the exact actions), state_agent / state_file for detail, state_watch to wait for changes while the user waits on the agents. Intervene only when asked or when an item clearly needs it, always with a reason: state_tell, state_pause/state_resume, state_freeze, state_release (others=true), state_resolve." } else { "Shared state of a multi-agent workspace. Other agents work in parallel on the same repository. Call state_sync at the start of a task and after finishing; state_intend before changing shared code (code needs no lock: pull before you push); state_claim only for what git cannot merge (migrations, lockfiles, generated files, a shared database); state_decide for decisions; state_remember for durable facts (anchored to files)." }
        }))),
        "ping" => Some(Ok(json!({}))),
        "tools/list" => Some(Ok(json!({"tools": offered(ctx.operator)}))),
        "tools/call" => {
            let (text, is_error) = match call_tool(msg["params"]["name"].as_str().unwrap_or(""), &msg["params"]["arguments"], ctx, &ident, call) {
                Ok(text) => (text, false),
                Err(e) => (format!("error: {e}"), true),
            };
            Some(Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error})))
        }
        m if m.starts_with("notifications/") => None,
        _ => Some(Err((-32601, format!("method not found: {method}")))),
    };
    let (Some(id), Some(result)) = (id, result) else { return None };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, m)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": m}}),
    })
}

/// How long a call waits for the daemon, which itself waits a little less for a cloud (edge.rs).
pub const CALL_MS: u64 = 8_000;

/// One tool call: what the agent meant (args.rs), the daemon's answer to it, and the news.
fn call_tool(name: &str, args: &Value, ctx: &Ctx, ident: &dyn Fn(Value) -> Value, call: &dyn Fn(&str, Value, u64) -> Result<Value, String>) -> Result<String, String> {
    let crate::args::Call { tool, mut args, unused, json } = crate::args::read(&offered(ctx.operator), &offered(true), name, args)?;
    // here `agent` is whom the question is about, never who asks it: that is the connection's
    if ["state_digest", "state_search", "state_branch"].contains(&tool.as_str()) {
        args["about"] = args.as_object_mut().and_then(|o| o.remove("agent")).unwrap_or(json!(""));
    }
    let (m, p) = route(&tool, ident(args));
    if m == "decision.status" && !ctx.operator {
        // say so instead of calling a method the agent may not use (spec MCP-6)
        return Err(crate::knowledge::only_the_human(p["id"].as_str().unwrap_or("this")));
    }
    let mut res = call(&m, p.clone(), if m == "state.wait" { 60_000 } else { CALL_MS });
    // state_task list with wait_s: when every task left waits on tasks others are doing,
    // an agent can wait for one to become claimable instead of stopping
    if m == "task.list" {
        let wait = p.get("wait_s").and_then(|v| v.as_u64()).unwrap_or(0).min(600);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(wait);
        let ready = |v: &Value| {
            let ts = v.as_array().cloned().unwrap_or_default();
            let done = |id: &str| ts.iter().any(|t| t["id"] == id && t["status"] == "done");
            let left = ts.iter().any(|t| ["open", "blocked", "claimed"].contains(&t["status"].as_str().unwrap_or("")));
            let can = ts.iter().any(|t| (t["status"] == "open" || t["status"] == "blocked") && t["deps"].as_array().map(|d| d.iter().all(|x| done(x.as_str().unwrap_or("")))).unwrap_or(true));
            can || !left
        };
        while matches!(&res, Ok(v) if !ready(v)) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_secs(3));
            res = call(&m, p.clone(), CALL_MS);
        }
    }
    // state_claim with wait_s: an agent with nothing else to do waits for the lock here,
    // instead of giving up on its task
    if m == "claim.acquire" {
        let wait = p.get("wait_s").and_then(|v| v.as_u64()).unwrap_or(0).min(600);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(wait);
        let mut again = p.clone();
        again["retry"] = json!(true);
        while matches!(&res, Ok(v) if v["granted"] == json!(false)) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_secs(2));
            res = call(&m, again.clone(), CALL_MS);
        }
        if let Ok(v) = res.as_mut() {
            if wait > 0 && v["granted"] == json!(false) {
                v["next"] = json!(format!("Still locked after waiting {wait}s. Tell your human what you could not do and why, or ask the holder with state_tell."));
            }
        }
    }
    let v = res?;
    if json {
        return Ok(v.to_string());
    }
    let mut text = match tool.as_str() {
        "state_agent" => agent_text(&v),
        _ if m == "task.list" && args_status_free(&p) => call("task.text", p.clone(), CALL_MS).ok().and_then(|v| v["text"].as_str().map(|s| s.to_string())).unwrap_or_default(),
        "state_watch" => {
            let lines: Vec<String> = v["changes"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
            format!("version {} — {} change(s), {} item(s) need attention{}", v["version"], v["total"], v["attention"], if lines.is_empty() { String::new() } else { format!("\n{}", lines.join("\n")) })
        }
        _ => text_of(&v),
    };
    if !unused.is_empty() {
        text.push_str(&format!("\n(Not used, because {tool} does not take it: {}.)", crate::words::line(&unused.join(", "), 200)));
    }
    if ctx.operator {
        // the human's assistant hears what happened among the agents, to pass on, once it has
        // looked over them (a worker with the operator server that only reads gets nothing)
        if let Ok(f) = call("feed.take", ident(json!({"mode": "due", "open": crate::feed::opens_seat(&tool)})), CALL_MS) {
            if let Some(t) = f["text"].as_str().filter(|t| !t.is_empty()) {
                text.push_str("\n\n");
                text.push_str(t);
            }
        }
    } else if !["state_sync", "state_overview", "state_report"].contains(&tool.as_str()) {
        // workers get fresh news on every reply
        if let Ok(s) = call("state.sync", ident(json!({})), CALL_MS) {
            let t = s["text"].as_str().unwrap_or("");
            if !t.is_empty() && !t.starts_with("No new changes") {
                text.push_str("\n\n");
                text.push_str(t);
            }
        }
    }
    Ok(text)
}

pub fn serve(kind: &str) {
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    // `operator` = a human's own assistant acting for them; `supervisor` = an autonomous overseer
    let operator = kind == "operator" || kind == "supervisor";
    let kind = if kind == "operator" { "human" } else { kind };
    // the human set this server up to act for them: it carries their key
    if operator {
        client::act_as_human(crate::localauth::load_or_create(&crate::data_dir()));
    }
    // Claude Code "channels": push news into the session instead of waiting for a tool call.
    // Opt-in (STATE_CHANNEL=1) because an unregistered channel drops messages silently.
    let channel = std::env::var("STATE_CHANNEL").map(|v| v == "1").unwrap_or(false);
    let process = crate::process::server_process();
    let ctx = Ctx { kind: kind.to_string(), cwd: cwd.clone(), process: process.clone(), agent: None, operator, channel };
    let ancestors = crate::process::server_ancestors();
    let call = |m: &str, mut p: Value, ms: u64| {
        p["ancestors"] = json!(ancestors);
        client::rpc_timeout(m, p, ms)
    };
    let stdin = std::io::stdin();
    let out = std::sync::Arc::new(std::sync::Mutex::new(std::io::stdout()));
    let mut pusher_started = false;
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(resp) = handle_message(&msg, &ctx, &call) {
            let mut o = out.lock().unwrap();
            let _ = writeln!(o, "{resp}");
            let _ = o.flush();
        }
        if channel && !pusher_started && msg["method"] == "initialize" {
            pusher_started = true;
            let (out, me) = (out.clone(), json!({"kind": kind, "cwd": cwd, "process": process, "ancestors": ancestors}));
            std::thread::spawn(move || push_loop(out, me, operator));
        }
    }
    // the agent closed us: its session is over (agents known only through MCP have no other end)
    if !operator {
        let _ = client::rpc_timeout("mcp.closed", json!({"kind": kind, "cwd": cwd, "process": process}), 1500);
    }
}
