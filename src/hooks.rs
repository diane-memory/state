//! Adapter for Claude Code and Codex hooks (both speak the same JSON hook protocol). A raw hook
//! payload becomes: one trace row (telemetry), zero or more coordination events (significant
//! changes only), and a reply that feeds relevant state back into the agent's context.

use crate::briefing::briefing;
use crate::delivery::{deliver, deliver_for, quiet_ms};
use crate::dialects::{antigravity, foreign_default, grok};
use crate::engine::{short, Engine, TraceRow};
use crate::git::{self, GitInfo};
use crate::goals::{goal_from_file, mentioned_resources, plan_items, plan_step, prompt_goal, prompt_lines};
use crate::model::*;
use crate::observe::{held, observe, unsee, Held};
use crate::reactor::{because, clip};
use crate::shell::{commands_in, runs_code, shell_reads, shell_segments, shell_writes};
use crate::words::{line, name};
use serde_json::{json, Value};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

pub fn agent_id(kind: &str, session: &str) -> String {
    // hash the whole id: time-prefixed session ids (UUIDv7) share their first characters; 10 hex
    // digits keep ids unique across many machines sharing one workspace
    format!("{}-{}", crate::families::kept(kind), &crate::index::hash_hex(session.as_bytes())[..10])
}

pub(crate) fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

/// The name a session goes by on this machine. A session the workspace knows on another machine
/// (resumed here, or this machine joined again under a new name) is an agent of its own here,
/// `<session>@<machine>`: an edge speaks only for its machine, so under the other one's name nothing
/// it does would reach the team.
pub fn session_here(engine: &Engine, kind: &str, session: &str) -> String {
    let (root, sub) = session.split_once('/').map(|(r, s)| (r, Some(s))).unwrap_or((session, None));
    let away = engine.edge.as_ref().filter(|_| engine.read(|s| s.agents.get(&agent_id(kind, root)).map(|a| !engine.here(&a.cwd)).unwrap_or(false)));
    match (away, sub) {
        (None, _) => session.to_string(),
        (Some(e), None) => format!("{root}@{e}"),
        (Some(e), Some(s)) => format!("{root}@{e}/{s}"),
    }
}

/// A known session takes a step: it is active. One whose steps record nothing (it runs tests, it
/// thinks) says so every 2 minutes: "last step 12 min ago" must be true, and its task's lease
/// lives on it.
fn sign_of_life(id: &str, status: &str, seen: Ms) -> Vec<Body> {
    if status != "active" {
        vec![Body::AgentState { agent: id.into(), status: "active".into() }]
    } else if seen < now_ms() - 2 * 60_000 {
        vec![Body::Acked { agent: id.into(), ids: vec![] }]
    } else {
        vec![]
    }
}

/// Ensure the agent exists and is current; returns its id and git context.
pub fn ensure_agent(engine: &Engine, kind: &str, session: &str, cwd: &str) -> (String, Option<GitInfo>, Vec<Body>) {
    ensure_agent_as(engine, kind, session, cwd, None, true)
}

/// `role` names a subagent ("Explore", "general-purpose"…): it becomes its own agent, labelled
/// after its parent's place.
/// `may_move`: the call may move a known agent to another worktree. Only the start of a session
/// or of a turn does: an agent that reads or edits files in another worktree (an extra folder it
/// was given) still works where it started.
pub fn ensure_agent_as(engine: &Engine, kind: &str, session: &str, cwd: &str, role: Option<&str>, may_move: bool) -> (String, Option<GitInfo>, Vec<Body>) {
    let id = agent_id(kind, session);
    let info = if cwd.is_empty() { None } else { engine.git_info(cwd) };
    if !may_move {
        let home = engine.read(|st| st.agents.get(&id).and_then(|a| a.worktree.clone().map(|w| (w, a.cwd.clone(), a.status.clone(), a.last_seen))));
        // a home on another machine says nothing about the file here: the call's own folder counts
        if let Some((w, home_cwd, status, seen)) = home.filter(|(w, ..)| engine.here(w)) {
            if info.as_ref().map(|i| i.toplevel != w).unwrap_or(true) {
                let bodies = sign_of_life(&id, &status, seen);
                return (id, engine.git_info(&engine.real(&home_cwd)), bodies);
            }
        }
    }
    let cwd = &engine.ns(cwd);
    let wt = info.as_ref().map(|i| i.toplevel.clone());
    let branch = info.as_ref().map(|i| i.branch.clone());
    let place = wt.as_deref().or(Some(cwd)).and_then(|p| std::path::Path::new(p).file_name()).map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    // (a folder's name is someone's words too, and a role's)
    let mut called = line(kind, 40);
    for part in [(place.as_str(), 90), (role.unwrap_or(""), 32)].into_iter().filter(|(p, _)| !p.is_empty()) {
        called = format!("{called} · {}", name(part.0, part.1));
    }
    let mut bodies = Vec::new();
    if let Some(f) = engine.follower.lock().unwrap().clone() {
        if let Some(i) = info.as_ref() {
            f.note_git(cwd, i);
        }
        if !session.starts_with("mcp") {
            f.local_agents.lock().unwrap().insert((kind.to_string(), cwd.to_string()), id.clone());
        }
    }
    let (known, status, seen) = engine.read(|st| match st.agents.get(&id) {
        Some(a) => (a.cwd == *cwd && a.worktree == wt && a.branch == branch, a.status.clone(), a.last_seen),
        None => (false, String::new(), 0),
    });
    if !known {
        bodies.push(Body::AgentSeen { agent: id.clone(), kind: kind.into(), name: called, session: session.into(), cwd: cwd.into(), repo: info.as_ref().map(|i| i.repo.clone()), worktree: wt, branch });
    } else {
        bodies.extend(sign_of_life(&id, &status, seen));
    }
    (id, info, bodies)
}

/// The tools that change files, whatever their arguments say.
fn is_edit_tool(tool: &str) -> bool {
    matches!(tool, "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "apply_patch" | "write_file" | "edit_file" | "create_file")
}

/// Paths a tool call touched: (path, is_write).
fn tool_paths(tool: &str, input: &Value) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let write_tool = is_edit_tool(tool);
    for key in ["file_path", "notebook_path", "path", "filePath"] {
        if let Some(p) = input.get(key).and_then(|v| v.as_str()) {
            if matches!(tool, "Glob" | "Grep" | "LS") {
                continue; // a search root, not a file
            }
            out.push((p.to_string(), write_tool));
        }
    }
    // Codex apply_patch (input may be a string or {input|patch|command})
    let mut texts: Vec<String> = Vec::new();
    collect_strings(input, &mut texts, 0);
    for t in texts {
        if t.contains("*** Begin Patch") {
            for line in t.lines() {
                for (pfx, w) in [("*** Update File: ", true), ("*** Add File: ", true), ("*** Delete File: ", true), ("*** Move to: ", true)] {
                    if let Some(p) = line.strip_prefix(pfx) {
                        out.push((p.trim().to_string(), w));
                    }
                }
            }
        }
    }
    out
}

fn collect_strings(v: &Value, out: &mut Vec<String>, depth: usize) {
    if depth > 4 {
        return;
    }
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| collect_strings(x, out, depth + 1)),
        Value::Object(o) => o.values().for_each(|x| collect_strings(x, out, depth + 1)),
        _ => {}
    }
}

fn shell_command(input: &Value) -> Option<String> {
    match input.get("command").or_else(|| input.get("cmd")) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(a)) => Some(a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" ")),
        _ => None,
    }
}

/// The worktrees a command goes to by itself: `cd ../shop && git merge x`, `git -C ../shop merge x`.
fn worktrees_entered(engine: &Engine, cmd: &str, cwd: &str) -> Vec<String> {
    let mut out = Vec::new();
    for seg in shell_segments(cmd) {
        let to = if seg[0] == "cd" { seg.get(1) } else { seg.iter().position(|w| w == "-C").and_then(|i| seg.get(i + 1)) };
        let Some(dir) = to.map(|d| std::path::Path::new(cwd).join(d)).filter(|d| d.is_dir()) else { continue };
        out.extend(engine.git_info(&dir.to_string_lossy()).map(|i| i.toplevel));
    }
    out
}

fn tool_failed(resp: &Value) -> Option<String> {
    if resp.is_null() {
        return None;
    }
    let err = resp.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false)
        || resp.get("success").and_then(|v| v.as_bool()) == Some(false)
        || resp.get("interrupted").and_then(|v| v.as_bool()).unwrap_or(false)
        || resp.get("exit_code").or_else(|| resp.get("exitCode")).and_then(|v| v.as_i64()).map(|c| c != 0).unwrap_or(false)
        || resp.get("error").map(|e| !e.is_null()).unwrap_or(false);
    if !err {
        return None;
    }
    let msg = resp.get("error").and_then(|e| e.as_str()).or_else(|| resp.get("stderr").and_then(|e| e.as_str())).unwrap_or("error");
    Some(clip(&crate::secrets::redact(msg.lines().find(|l| !l.trim().is_empty()).unwrap_or("error")), 200))
}

pub fn reply(event: &str, context: &str) -> String {
    if context.is_empty() {
        return String::new();
    }
    json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": context}}).to_string()
}

/// Every agent's hooks end up here. Claude Code and Codex speak the native format; Antigravity
/// and Grok Build (formerly Cursor) are translated in and their answers translated back out.
pub fn handle(engine: &Arc<Engine>, kind: &str, raw: &[u8]) -> String {
    let v = match serde_json::from_slice::<Value>(raw) {
        Ok(v) => v,
        Err(e) => {
            if std::env::var("STATE_DEBUG").is_ok() {
                eprintln!("hook {kind}: unreadable payload ({e}): {}", String::from_utf8_lossy(&raw[..raw.len().min(300)]));
            }
            return foreign_default(kind, "");
        }
    };
    if kind != "claude" && kind != "codex" {
        // record what foreign agents actually send (keys only), for debug.hooks
        let keys: Vec<String> = v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
        let event = v["hookEventName"].as_str().or(v["hook_event_name"].as_str()).unwrap_or("").to_string();
        let mut live = engine.live.lock().unwrap();
        live.shapes.push_back(json!({"kind": format!("{kind} (raw)"), "keys": keys, "ids": {"event": event}}));
        while live.shapes.len() > 40 {
            live.shapes.pop_front();
        }
    }
    match kind {
        "antigravity" => antigravity(engine, &v, raw.len()),
        "grok" | "cursor" => grok(engine, &v, raw.len()),
        _ => handle_native(engine, kind, &v, raw.len()),
    }
}

pub(crate) fn handle_native(engine: &Arc<Engine>, kind: &str, v: &Value, raw_len: usize) -> String {
    {
        let keys: Vec<&String> = v.as_object().map(|o| o.keys().collect()).unwrap_or_default();
        let ids: serde_json::Map<String, Value> = ["session_id", "agent_id", "agent_type", "hook_event_name", "tool_name", "parent_session_id", "subagent_type"].iter().filter_map(|k| v.get(*k).filter(|x| x.is_string()).map(|x| (k.to_string(), json!(clip(x.as_str().unwrap_or(""), 60))))).collect();
        let mut live = engine.live.lock().unwrap();
        live.shapes.push_back(json!({"kind": kind, "keys": keys, "ids": ids}));
        while live.shapes.len() > 40 {
            live.shapes.pop_front();
        }
    }
    let t0 = std::time::Instant::now();
    engine.metrics.hooks.fetch_add(1, Relaxed);
    engine.metrics.raw_bytes.fetch_add(raw_len as u64, Relaxed);
    let event = s(&v, "hook_event_name").to_string();
    // Claude Code reports a tool call that failed as an event of its own
    let failed_call = event == "PostToolUseFailure";
    let hook = if failed_call { "PostToolUse".to_string() } else { event.clone() };
    // a subagent's calls carry its own id: it is an agent of its own, not its parent
    let sub = Some(s(&v, "agent_id")).filter(|x| !x.is_empty());
    let role = Some(s(&v, "agent_type")).filter(|x| !x.is_empty()).or(sub.map(|_| "subagent"));
    let session = match sub {
        Some(a) => format!("{}/{a}", s(&v, "session_id")),
        None => s(&v, "session_id").to_string(),
    };
    let cwd = s(&v, "cwd").to_string();
    let hold = v["hold_news"] == json!(true);
    let tool = s(&v, "tool_name").to_string();
    let input = v.get("tool_input").cloned().unwrap_or(Value::Null);
    let resp = if failed_call { json!({"error": s(&v, "error")}) } else { v.get("tool_response").cloned().unwrap_or(Value::Null) };
    if session.is_empty() || session.starts_with('/') {
        return String::new();
    }
    let session = session_here(engine, kind, &session);
    let (agent, info, mut bodies) = ensure_agent_as(engine, kind, &session, &cwd, role, hook == "SessionStart" || hook == "UserPromptSubmit");
    let idem = v.get("tool_use_id").and_then(|x| x.as_str()).map(|t| format!("{kind}:{session}:{hook}:{t}"));
    {
        let mut live = engine.live.lock().unwrap();
        live.ran.seen(&agent, now_ms());
        // a command its human stopped or refused is over: no word comes of that
        if matches!(hook.as_str(), "UserPromptSubmit" | "SessionEnd") {
            live.ran.close(&agent, now_ms());
        }
    }
    // every hook is a sign of life: it keeps this session's locks (and its family's) leased
    if hook != "SessionEnd" {
        bodies.extend(renewals(engine, &agent, kind, &session));
    }

    // ---- telemetry
    let mut target = String::new();
    let paths = tool_paths(&tool, &input);
    // what this step works on: news about these goes out now, the rest waits for a digest
    let focus: Vec<String> = info
        .as_ref()
        .map(|i| {
            let mut f: Vec<String> = paths.iter().map(|(p, _)| p.clone()).collect();
            if let Some(cmd) = shell_command(&input) {
                f.extend(shell_writes(&cmd));
                f.extend(shell_reads(&cmd));
            }
            f.iter().filter_map(|p| git::rel_path(i, p, &cwd).map(|r| crate::index::file_res(&i.repo, &r))).collect()
        })
        .unwrap_or_default();
    if let Some((p, _)) = paths.first() {
        target = p.clone();
    } else if let Some(c) = shell_command(&input) {
        target = clip(&crate::secrets::redact(&c), 160);
    } else if let Some(p) = input.get("pattern").and_then(|x| x.as_str()) {
        target = clip(&crate::secrets::redact(p), 120);
    } else if hook == "UserPromptSubmit" {
        target = clip(&crate::secrets::redact(s(&v, "prompt")), 160);
    }
    let failure = tool_failed(&resp);
    engine.trace(TraceRow {
        ts: now_ms(),
        agent: agent.clone(),
        hook: hook.clone(),
        tool: tool.clone(),
        target: target.clone(),
        status: if failure.is_some() { "error".into() } else { "ok".into() },
        detail: failure.clone().unwrap_or_default(),
        raw_bytes: raw_len,
    });

    // a subagent of a tool that says nothing when one starts hears what it needs on its first step
    let first_step = sub.is_some() && !hold && matches!(hook.as_str(), "PreToolUse" | "PostToolUse") && bodies.iter().any(|b| matches!(b, Body::AgentSeen { .. })) && !engine.read(|s| s.agents.contains_key(&agent)) && engine.live.lock().unwrap().warned.insert(format!("{agent}\u{1}first"), now_ms()).is_none();
    let mut context = String::new();
    match hook.as_str() {
        "SessionStart" => {
            let met = first_met(engine, &bodies);
            let _ = engine.commit(&agent, None, std::mem::take(&mut bodies));
            if let Some(i) = &info {
                engine.request_scan(&i.toplevel);
            }
            // whoever worked here before may have been killed a moment ago
            crate::callers::bury(engine);
            crate::knowledge::forget(engine, &agent);
            context = briefing(engine, &agent, met.as_ref());
            if let Some(news) = info.as_ref().filter(|_| !hold).and_then(|i| crate::broken::news(engine, &agent, i, None)) {
                context = format!("{context}\n[state] {news}");
            }
        }
        "UserPromptSubmit" => {
            let prompt = s(&v, "prompt");
            if let Some(goal) = prompt_goal(prompt).map(|g| goal_from_file(&g, &engine.real(&cwd))) {
                let resources = info.as_ref().map(|i| mentioned_resources(engine, i, prompt)).unwrap_or_default();
                let goal = clip(&crate::secrets::redact(&goal), 240);
                let words = crate::handover::asked(engine, &agent, &prompt_lines(prompt), &goal);
                bodies.push(Body::Intention { agent: agent.clone(), text: goal, resources, source: "prompt".into(), plan: vec![] });
                bodies.extend(words);
            }
            let _ = engine.commit(&agent, None, std::mem::take(&mut bodies));
            if !hold {
                context = deliver(engine, &agent, 6);
            }
        }
        "PreToolUse" => {
            let _ = engine.commit(&agent, None, std::mem::take(&mut bodies));
            // a call of State's own tools: who makes it (`callers.rs`). Its own answer brings the news
            if tool.starts_with("mcp__state__") {
                if let Some(t) = v.get("tool_use_id").and_then(|x| x.as_str()) {
                    crate::callers::step(engine, &agent, t);
                }
                return String::new();
            }
            // the human's key is not an agent's to use (`localauth`)
            let grab = shell_command(&input).and_then(|c| crate::localauth::reaches_for_key(&c)).or_else(|| paths.iter().any(|(p, _)| p.ends_with("operator.token")).then(|| crate::localauth::reaches_for_key("operator.token").unwrap_or_default()));
            if let Some(why) = grab {
                engine.live.lock().unwrap().record_latency(t0.elapsed().as_micros() as u64);
                return json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": format!("[state] {why}")}}).to_string();
            }
            // a pause from a human or supervisor is enforced, not just announced
            // (a subagent with the session it works for: a lead that delegates edits nothing itself)
            let lead = sub.map(|_| agent_id(kind, session.split('/').next().unwrap_or(&session)));
            let paused = engine.read(|st| [Some(&agent), lead.as_ref()].into_iter().flatten().find_map(|a| st.agents.get(a).and_then(|a| a.paused.clone()).map(|p| (p, a == &agent))));
            // a paused agent's edit tool is refused by its name, even when State cannot tell
            // which file it would change (spec HOOK-6)
            let writes = is_edit_tool(&tool) || paths.iter().any(|(_, w)| *w) || shell_command(&input).is_some();
            if let Some((p, own)) = paused {
                if writes {
                    let who = if own { "You are" } else { "The session you work for is" };
                    let text = format!("[state] {who} paused by {}{}. Do not change anything until you are resumed; report where you are and wait.", if crate::reactor::is_operator(&p.by) { "your human".to_string() } else { name(&p.by, 100) }, because(&p.reason));
                    engine.live.lock().unwrap().record_latency(t0.elapsed().as_micros() as u64);
                    return json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": text}}).to_string();
                }
            }
            if let Some(i) = &info {
                // every file this call would change: the edit tools' paths, and what a shell
                // command visibly writes (redirections, sed -i, mv, rm, tee…)
                let mut targets: Vec<String> = paths.iter().filter(|(_, w)| *w).map(|(p, _)| p.clone()).collect();
                if let Some(cmd) = shell_command(&input) {
                    targets.extend(shell_writes(&cmd));
                }
                let now = engine.now();
                let mut warn = Vec::new();
                for p in &targets {
                    let Some(rel) = git::rel_path(i, p, &cwd) else { continue };
                    let res = crate::index::file_res(&i.repo, &rel);
                    // (refusal, the claim it waits for)
                    let refusal: Option<(String, Option<String>)> = engine.read(|st| {
                        let c = st.blocking_claim_for(&agent, kind, &session, &res, now)?;
                        let why = because(&c.reason);
                        if crate::reactor::is_operator(&c.agent) {
                            return Some((format!("[state] {} is frozen by {}{why}. Do not change it; work around it or ask.", short(&res), st.agent_label(&c.agent)), None));
                        }
                        let holder = st.agent_label(&c.agent);
                        let mins = ((c.expires - now) / 60_000).max(1);
                        let until = if c.lease_ms > 0 { format!("held while it keeps working, and freed {} min after it stops", c.lease_ms / 60_000) } else { format!("for about {mins} more min") };
                        if engine.locks_block.load(Relaxed) {
                            Some((format!("[state] {} is locked by {holder}{why}, {until}. Do not change it now: work on something else (you will be told when it frees); if there is nothing else, wait for it with state_claim and wait_s; or ask {holder} with state_tell.", short(&res)), Some(c.id.clone())))
                        } else {
                            warn.push(format!("{} is locked by {holder}{why}. Editing it will open a problem for both of you.", short(&res)));
                            None
                        }
                    });
                    if let Some((text, claim)) = refusal {
                        if let Some(claim) = claim {
                            let _ = engine.commit(&agent, None, vec![Body::ClaimBlocked { agent: agent.clone(), claim, resource: res.clone() }]);
                        }
                        engine.metrics.refused.fetch_add(1, Relaxed);
                        engine.live.lock().unwrap().record_latency(t0.elapsed().as_micros() as u64);
                        return json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": text}}).to_string();
                    }
                }
                // say it once per agent and file, not on every edit (an answer the agent never shows
                // its model marks nothing: Antigravity and Grok Build would lose the warning)
                if !hold {
                    let mut live = engine.live.lock().unwrap();
                    warn.retain(|w| {
                        let k = format!("{agent}\u{1}{w}");
                        let fresh = live.warned.get(&k).map(|t| now - t > 10 * 60 * 1000).unwrap_or(true);
                        if fresh {
                            live.warned.insert(k, now);
                        }
                        fresh
                    });
                }
                if let Some(note) = shell_command(&input).filter(|_| !hold).and_then(|c| git_work(engine, &c, &cwd)).and_then(|(_, place)| commit_note(engine, &agent, &place)) {
                    warn.push(note);
                }
                if !warn.is_empty() {
                    context = format!("[state] {}", warn.join(" "));
                }
                let command = shell_command(&input);
                if command.is_some() || !targets.is_empty() {
                    let writes = targets.iter().filter_map(|p| git::rel_path(i, p, &cwd)).map(|r| crate::index::file_res(&i.repo, &r)).collect();
                    let places = command.as_deref().map(|c| worktrees_entered(engine, c, &cwd)).unwrap_or_default().into_iter().chain([i.toplevel.clone()]).collect();
                    engine.live.lock().unwrap().ran.begin(&agent, s(&v, "tool_use_id"), places, command, writes, now_ms());
                }
            }
            if context.is_empty() && !hold {
                context = deliver_for(engine, &agent, 4, Some(&focus));
            }
        }
        "PostToolUse" => {
            engine.live.lock().unwrap().ran.end(&agent, s(&v, "tool_use_id"), now_ms());
            let mut seen: Held = vec![];
            let command = shell_command(&input);
            let checked = command.as_ref().and_then(|c| crate::broken::outcome(engine, &agent, c, &cwd, &input, &resp));
            if let Some(o) = &checked {
                // (the scan knows whether anything was changed there)
                engine.live.lock().unwrap().checks.entry(o.at.toplevel.clone()).or_default().push(o.clone());
                engine.request_scan(&o.at.toplevel);
            }
            if let Some(i) = &info {
                // (a call that failed read and wrote no file)
                let named = paths.iter().filter(|_| !failed_call).map(|(p, w)| (p.clone(), *w));
                let read = shell_command(&input).map(|cmd| shell_reads(&cmd)).unwrap_or_default().into_iter().map(|p| (p, false));
                let files: Vec<(String, bool)> = named.chain(read).filter_map(|(p, w)| Some((git::rel_path(i, &p, &cwd)?, w))).collect();
                seen.extend(files.iter().filter(|(_, write)| *write).map(|(rel, _)| held(engine, i, rel)));
                bodies.extend(observe(engine, &agent, i, files));
                if shell_command(&input).is_some() {
                    // shell commands may write anything: let the scanner diff the worktree now
                    engine.request_scan(&i.toplevel);
                } else if tool == "apply_patch" {
                    engine.request_scan(&i.toplevel);
                }
            }
            if failure.is_some() {
                // (a plan that was refused is no plan)
            } else if tool == "TaskCreate" || tool == "TaskUpdate" {
                plan_step(engine, &crate::callers::session_agent(engine, &agent), &tool, &input, &resp);
            } else if let Some(plan) = plan_items(&input) {
                bodies.push(Body::Intention { agent: agent.clone(), text: String::new(), resources: vec![], source: "plan".into(), plan });
            }
            if std::env::var("STATE_DEBUG").is_ok() {
                eprintln!("hook {kind} {hook} {tool} paths={paths:?} info={} bodies={}", info.is_some(), bodies.iter().map(|b| b.kind()).collect::<Vec<_>>().join(","));
            }
            // a subagent handing its result back is done (Claude Code sends no SubagentStop for it)
            if sub.is_some() && tool == "SubagentHandback" {
                bodies.push(Body::AgentState { agent: agent.clone(), status: "ended".into() });
            }
            if let (Err(_), Some(i)) = (engine.commit(&agent, idem, bodies), &info) {
                // (the scan finds the edit once the log takes it)
                unsee(engine, i, seen);
                engine.request_scan(&i.toplevel);
            }
            if !hold {
                context = deliver_for(engine, &agent, 4, Some(&focus));
                let command = command.unwrap_or_default();
                let note = if let Some(place) = failure.as_ref().and_then(|_| code_run(engine, &command, &cwd)) {
                    // tests that fail in a shared folder may fail for what the others have half done
                    unfinished_note(engine, &agent, &place, "failure").map(|n| format!("{n} They may be why this failed."))
                } else {
                    // (an agent whose CLI shows nothing before a call hears it here)
                    git_work(engine, &command, &cwd).filter(|(verb, _)| verb == "status" || verb == "add").and_then(|(_, place)| commit_note(engine, &agent, &place))
                };
                // a command may have moved HEAD to a commit that is broken, or found it broken
                let at = checked.as_ref().map(|o| &o.at).or(info.as_ref()).filter(|_| !command.is_empty());
                let broken = at.and_then(|i| crate::broken::news(engine, &agent, i, checked.as_ref()));
                for note in broken.into_iter().chain(note) {
                    context = format!("{context}{}[state] {note}", if context.is_empty() { "" } else { "\n" });
                }
            }
        }
        "Stop" | "SubagentStop" => {
            engine.live.lock().unwrap().ran.close(&agent, now_ms());
            if hook == "Stop" {
                bodies.extend(decision_nudge(engine, &agent));
                bodies.push(Body::AgentState { agent: agent.clone(), status: "idle".into() });
            } else if sub.is_some() {
                // the subagent finished its job: it will not act again
                bodies.push(Body::AgentState { agent: agent.clone(), status: "ended".into() });
            }
            let _ = engine.commit(&agent, None, bodies);
            let tp = s(&v, "transcript_path");
            if !tp.is_empty() {
                engine.submit_semantic(crate::semantic::Job { agent: agent.clone(), transcript: tp.to_string() });
            }
        }
        "SessionEnd" => {
            engine.live.lock().unwrap().plans.remove(&agent);
            bodies.push(Body::AgentState { agent: agent.clone(), status: "ended".into() });
            let _ = engine.commit(&agent, None, bodies);
        }
        "SubagentStart" => {
            let met = first_met(engine, &bodies);
            let _ = engine.commit(&agent, None, bodies);
            context = crate::handover::for_a_subagent(engine, &agent, met.as_ref());
        }
        // a step with nothing to record (an Antigravity model call): only pick up news
        "Notify" => {
            let _ = engine.commit(&agent, None, bodies);
            if !hold {
                context = deliver_for(engine, &agent, 4, Some(&focus));
            }
        }
        _ => {
            let _ = engine.commit(&agent, None, bodies);
        }
    }
    // cut off from the team: said while it lasts, once per quiet period
    if !hold && (hook == "UserPromptSubmit" || hook == "PostToolUse") {
        if let Some(cut) = engine.cut_off() {
            let (key, now) = (format!("cut off:{agent}"), now_ms());
            let mut live = engine.live.lock().unwrap();
            if live.warned.get(&key).map(|t| now - t > quiet_ms()).unwrap_or(true) {
                live.warned.insert(key, now);
                context = format!("[state] {cut}\n{context}").trim_end().to_string();
            }
        }
    }
    if first_step {
        let brief = crate::handover::for_a_subagent(engine, &agent, None);
        context = [brief, context].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
    }
    // the human's own assistant also hears what happened among the others, to pass on
    if !hold {
        let news = crate::feed::for_hook(engine, &agent, &hook, &tool, &cwd);
        if !news.is_empty() {
            context = if context.is_empty() { news } else { format!("{context}\n\n{news}") };
        }
    } else if crate::feed::opens_seat(&tool) {
        crate::feed::register(engine, &agent, &cwd);
    }
    engine.live.lock().unwrap().record_latency(t0.elapsed().as_micros() as u64);
    reply(&event, &context)
}

/// The git command in a shell line that shows, takes or throws away what is changed in a folder:
/// its verb and that folder (`cd ../shop && git commit`, `git -C ../shop commit`).
fn git_work(engine: &Engine, cmd: &str, cwd: &str) -> Option<(String, String)> {
    for (dir, seg) in commands_in(cmd, cwd) {
        let mut words = seg.iter().skip_while(|w| w.contains('=')).map(|w| w.as_str());
        if words.next() != Some("git") {
            continue;
        }
        let mut at = dir;
        while let Some(w) = words.next() {
            match w {
                "-C" => at = at.join(words.next()?),
                "-c" => drop(words.next()),
                "add" | "commit" | "status" | "stash" | "checkout" | "switch" | "restore" | "reset" | "clean" => return Some((w.into(), engine.git_info(&at.to_string_lossy())?.toplevel)),
                w if w.starts_with('-') => {}
                _ => break,
            }
        }
    }
    None
}

/// The folder where a command runs the project's code or checks it, so that it can fail for what
/// is in it.
fn code_run(engine: &Engine, cmd: &str, cwd: &str) -> Option<String> {
    let (dir, _) = commands_in(cmd, cwd).into_iter().find(|(_, seg)| runs_code(seg).is_some())?;
    Some(engine.git_info(&dir.to_string_lossy())?.toplevel)
}

fn commit_note(engine: &Engine, agent: &str, place: &str) -> Option<String> {
    unfinished_note(engine, agent, place, "commit").map(|n| format!("{n} Commands that take everything (git add -A, commit -a, stash, reset --hard) take these too."))
}

/// Whose unfinished edits are in the folder besides the agent's own, as one line. Each is said once
/// per quiet period for each reason to say it.
fn unfinished_note(engine: &Engine, agent: &str, place: &str, reason: &str) -> Option<String> {
    let now = now_ms();
    let mut all = engine.read(|st| crate::overlap::unfinished_by_others(st, agent, place, now));
    let mut live = engine.live.lock().unwrap();
    all.retain(|(file, who, ..)| {
        let key = format!("{agent}\u{1}{reason}\u{1}{file}\u{1}{who}");
        let fresh = live.warned.get(&key).map(|t| now - t > quiet_ms()).unwrap_or(true);
        if fresh {
            live.warned.insert(key, now);
        }
        fresh
    });
    if all.is_empty() {
        return None;
    }
    let mut list: Vec<String> = all.iter().take(5).map(|(file, who, at, mine)| format!("{} ({who}, {}{})", name(file, 200), crate::overlap::ago(now - at), if *mine { "; you edited it too" } else { "" })).collect();
    if all.len() > 5 {
        list.push(format!("and {} more", all.len() - 5));
    }
    Some(format!("Uncommitted in this folder and not yours: {}.", list.join(", ")))
}

/// Leases of this agent's family that are past half their time: renewed from now. Asked at most
/// once per 30 s per claim from this machine (an edge sees its own renewal only after a round trip).
fn renewals(engine: &Engine, agent: &str, kind: &str, session: &str) -> Vec<Body> {
    let now = engine.now();
    let family = session.split('/').next().unwrap_or(session);
    // a lock someone is waiting for is not renewed: it runs out unless its holder releases it first;
    // nor is one that ran out (`locktable::renews`)
    let waited = |c: &crate::model::Claim| c.waiters.values().any(|t| now - *t < 10 * 60_000);
    let lease = crate::engine::lease_ms();
    let due: Vec<(String, Ms)> = engine.read(|st| {
        let mut due: Vec<(String, Ms)> = st.claims.values().filter(|c| st.in_family(&c.agent, kind, family) && crate::locktable::renews(c.lease_ms, c.expires, now, waited(c))).map(|c| (c.id.clone(), c.lease_ms)).collect();
        // a task is held on a lease too, which runs from the last thing its session did that the
        // log knows of: a step that leaves no other mark there (a test run, a file read again)
        // renews it like a lock
        if due.is_empty() {
            let task = st.tasks.values().find(|t| (t.status == "claimed" || t.status == "blocked") && t.holder().map(|h| st.in_family(h, kind, family)).unwrap_or(false));
            due.extend(task.filter(|_| st.agents.values().filter(|a| st.in_family(&a.id, kind, family)).all(|a| a.last_seen < now - lease / 2)).map(|t| (t.id.clone(), lease)));
        }
        due
    });
    if due.is_empty() {
        return vec![];
    }
    let mut live = engine.live.lock().unwrap();
    live.renewed.retain(|_, t| now - *t < 10 * 60_000);
    due.into_iter()
        .filter(|(id, _)| {
            let fresh = live.renewed.get(id).map(|t| now - t > 30_000).unwrap_or(true);
            if fresh {
                live.renewed.insert(id.clone(), now);
            }
            fresh
        })
        .map(|(id, lease)| Body::ClaimRenewed { id, agent: agent.to_string(), expires: now + lease })
        .collect()
}

/// A tool call is a sign of life as a hook is: agents without hooks have no other.
pub fn alive(engine: &Engine, agent: &str) {
    let me = engine.read(|st| st.agents.get(agent).filter(|a| a.status != "ended").map(|a| (a.kind.clone(), a.session.clone())));
    if let Some((kind, session)) = me {
        let _ = engine.commit(agent, None, renewals(engine, agent, &kind, &session));
    }
}

/// Agents record decisions themselves; this only reminds them. If during the turn that just ended
/// the agent changed a public API and recorded no decision, its next step carries
/// a [check] asking whether there is a choice the others should follow.
fn decision_nudge(engine: &Engine, agent: &str) -> Vec<Body> {
    engine.read(|st| {
        let Some(start) = st.agents.get(agent).and_then(|a| a.intention.as_ref()).map(|i| i.ts) else { return vec![] };
        let changed: Vec<String> = st.contract_changes.keys().filter(|r| st.changes_of(r).any(|c| c.agent.as_deref() == Some(agent) && c.ts >= start && c.stands())).map(|r| short(r)).collect();
        let decided = st.decisions.values().any(|d| d.by == agent && d.created >= start);
        if decided || changed.is_empty() {
            return vec![];
        }
        let text = format!("This turn you changed the public API of {} and recorded no decision. A choice others should follow: state_decide (one line why); something durable you learned about the code: state_remember.", changed.join(", "));
        vec![crate::reactor::notify(agent, "nudge", "warn", text, vec![], format!("nudge:{agent}:{start}"))]
    })
}

/// An agent this step introduces, on an edge: its replica learns of it only when the cloud has
/// answered, and the briefing goes out now.
fn first_met(engine: &Engine, bodies: &[Body]) -> Option<Agent> {
    engine.follower.lock().unwrap().as_ref()?;
    bodies.iter().find_map(|b| match b {
        Body::AgentSeen { agent, kind, name, session, cwd, repo, worktree, branch } => Some(Agent { id: agent.clone(), kind: kind.clone(), name: name.clone(), session: session.clone(), cwd: cwd.clone(), repo: repo.clone(), worktree: worktree.clone(), branch: branch.clone(), ..Default::default() }),
        _ => None,
    })
}
