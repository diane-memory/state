//! What happens at each step of a session. An agent's tool runs a hook when a session starts, when
//! its human writes, before and after each tool call, and at the end; each becomes one row in the
//! traces, the events that matter to others, and an answer: news for the agent's context, or why the
//! call is refused. The story is told by `take_step` and the five steps after it.

use crate::briefing::briefing;
use crate::delivery::{deliver, deliver_for, quiet_ms};
use crate::dialects::{antigravity, foreign_default, grok};
use crate::engine::{short, Engine, TraceRow};
use crate::git::{self, GitInfo};
use crate::goals::{goal_from_file, mentioned_resources, plan_items, plan_step, prompt_goal, prompt_lines};
use crate::model::*;
use crate::observe::{held, observe, unsee, Held};
use crate::params::ps;
use crate::reactor::{because, clip};
use crate::shell::{commands_in, runs_code, shell_reads, shell_segments, shell_writes};
use crate::words::{line, name};
use serde_json::{json, Value};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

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
        let event = v["hookEventName"].as_str().or(v["hook_event_name"].as_str()).unwrap_or("");
        remember_shape(engine, &format!("{kind} (raw)"), &v, json!({"event": event}));
    }
    match kind {
        "antigravity" => antigravity(engine, &v, raw.len()),
        "grok" | "cursor" => grok(engine, &v, raw.len()),
        _ => native(text(&v, "hook_event_name"), take_step(engine, kind, &v, raw.len())),
    }
}

/// What an agent actually sends (field names and small identifiers, no contents), for debug.hooks.
fn remember_shape(engine: &Engine, kind: &str, v: &Value, ids: Value) {
    let keys: Vec<&String> = v.as_object().map(|o| o.keys().collect()).unwrap_or_default();
    let mut live = engine.live.lock().unwrap();
    live.shapes.push_back(json!({"kind": kind, "keys": keys, "ids": ids}));
    while live.shapes.len() > 40 {
        live.shapes.pop_front();
    }
}

/// What State answers to a step: words for the agent's context (often none), or why the tool call
/// is refused.
pub type Answer = Result<String, String>;

/// The answer in the JSON of Claude Code and Codex.
fn native(event: &str, answer: Answer) -> String {
    match answer {
        Err(why) => json!({"hookSpecificOutput": {"hookEventName": event, "permissionDecision": "deny", "permissionDecisionReason": why}}).to_string(),
        Ok(context) if context.is_empty() => String::new(),
        Ok(context) => json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": context}}).to_string(),
    }
}

/// One step of a session, as its hook reports it.
struct Step<'a> {
    engine: &'a Arc<Engine>,
    payload: &'a Value,
    kind: &'a str,
    /// `<session>`, or `<session>/<subagent>`: a subagent is an agent of its own, not its parent
    session: String,
    agent: String,
    is_sub: bool,
    cwd: &'a str,
    /// the worktree the agent works in
    place: Option<GitInfo>,
    /// the event: `SessionStart`, `PreToolUse`…
    hook: &'a str,
    tool: &'a str,
    input: &'a Value,
    /// the shell command, if the tool runs one
    command: Option<String>,
    /// the files the tool call names: (path, whether it writes it)
    paths: Vec<(String, bool)>,
    /// what the tool answered
    response: &'a Value,
    /// why it failed, if it did
    failure: Option<String>,
    /// this answer never reaches the model: news waits instead of being marked delivered
    hold: bool,
}

/// From the payload of a hook to its answer: the step is recorded, and what matters to the agent now
/// comes back.
pub fn take_step(engine: &Arc<Engine>, kind: &str, v: &Value, raw_len: usize) -> Answer {
    let ids: serde_json::Map<String, Value> = ["session_id", "agent_id", "agent_type", "hook_event_name", "tool_name", "parent_session_id", "subagent_type"].iter().filter_map(|k| Some((k.to_string(), json!(clip(v[*k].as_str()?, 60))))).collect();
    remember_shape(engine, kind, v, ids.into());
    let began = std::time::Instant::now();
    engine.metrics.hooks.fetch_add(1, Relaxed);
    engine.metrics.raw_bytes.fetch_add(raw_len as u64, Relaxed);

    let sub = ps(v, "agent_id");
    let session = match sub {
        Some(sub) => format!("{}/{sub}", text(v, "session_id")),
        None => text(v, "session_id").to_string(),
    };
    if session.is_empty() || session.starts_with('/') {
        return Ok(String::new());
    }
    let session = session_here(engine, kind, &session);
    // Claude Code reports a tool call that failed as an event of its own
    let event = text(v, "hook_event_name");
    let failed_call = event == "PostToolUseFailure";
    let hook = if failed_call { "PostToolUse" } else { event };
    let error = json!({"error": text(v, "error")});
    let response = if failed_call { &error } else { &v["tool_response"] };

    let cwd = text(v, "cwd");
    let role = ps(v, "agent_type").or(sub.map(|_| "subagent"));
    let (agent, place, mut bodies) = ensure_agent_as(engine, kind, &session, cwd, role, hook == "SessionStart" || hook == "UserPromptSubmit");
    {
        let mut live = engine.live.lock().unwrap();
        live.ran.seen(&agent, now_ms());
        // a command its human stopped or refused is over: no word comes of that
        if matches!(hook, "UserPromptSubmit" | "SessionEnd") {
            live.ran.close(&agent, now_ms());
        }
    }
    // every hook is a sign of life: it keeps this session's locks (and its family's) leased
    if hook != "SessionEnd" {
        bodies.extend(renewals(engine, &agent, kind, &session));
    }

    let (tool, input) = (text(v, "tool_name"), &v["tool_input"]);
    let step = Step { engine, payload: v, kind, session, agent, is_sub: sub.is_some(), cwd, place, hook, tool, input, command: shell_command(input), paths: tool_paths(tool, input), response, failure: tool_failed(response), hold: v["hold_news"] == true };
    step.trace(raw_len);
    let first = step.is_first(&bodies);

    // a call of State's own tools: who makes it (`callers.rs`). Its own answer brings the news
    if hook == "PreToolUse" && tool.starts_with("mcp__state__") {
        step.record(bodies);
        if let Some(id) = v["tool_use_id"].as_str() {
            crate::callers::step(engine, &step.agent, id);
        }
        return Ok(String::new());
    }
    let answer = match hook {
        "SessionStart" => Ok(step.session_starts(bodies)),
        "UserPromptSubmit" => Ok(step.prompt(bodies)),
        "PreToolUse" => step.before_tool(bodies),
        "PostToolUse" => Ok(step.after_tool(bodies, failed_call)),
        "Stop" | "SubagentStop" => Ok(step.turn_ends(bodies)),
        "SessionEnd" => Ok(step.session_ends(bodies)),
        "SubagentStart" => {
            let met = first_met(engine, &bodies);
            step.record(bodies);
            Ok(crate::handover::for_a_subagent(engine, &step.agent, met.as_ref()))
        }
        // a step with nothing to record (an Antigravity model call): only pick up news
        "Notify" => {
            step.record(bodies);
            Ok(if step.hold { String::new() } else { step.news() })
        }
        _ => {
            step.record(bodies);
            Ok(String::new())
        }
    };
    let answer = answer.map(|context| step.with_the_rest(context, first));
    engine.live.lock().unwrap().record_latency(began.elapsed().as_micros() as u64);
    answer
}

// ---------------------------------------------------------------- the story of a session

impl Step<'_> {
    fn session_starts(&self, bodies: Vec<Body>) -> String {
        let met = first_met(self.engine, &bodies);
        self.record(bodies);
        if let Some(i) = &self.place {
            self.engine.request_scan(&i.toplevel);
        }
        // whoever worked here before may have been killed a moment ago
        crate::callers::bury(self.engine);
        crate::knowledge::forget(self.engine, &self.agent);
        let brief = briefing(self.engine, &self.agent, met.as_ref());
        let broken = self.place.as_ref().filter(|_| !self.hold).and_then(|i| crate::broken::news(self.engine, &self.agent, i, None));
        match broken {
            Some(news) => format!("{brief}\n[state] {news}"),
            None => brief,
        }
    }

    fn prompt(&self, mut bodies: Vec<Body>) -> String {
        let prompt = text(self.payload, "prompt");
        if let Some(goal) = prompt_goal(prompt).map(|g| goal_from_file(&g, &self.engine.real(self.cwd))) {
            let resources = self.place.as_ref().map(|i| mentioned_resources(self.engine, i, prompt)).unwrap_or_default();
            let goal = clip(&crate::secrets::redact(&goal), 240);
            let words = crate::handover::asked(self.engine, &self.agent, &prompt_lines(prompt), &goal);
            bodies.push(Body::Intention { agent: self.agent.clone(), text: goal, resources, source: "prompt".into(), plan: vec![] });
            bodies.extend(words);
        }
        self.record(bodies);
        if self.hold { String::new() } else { deliver(self.engine, &self.agent, 6) }
    }

    fn before_tool(&self, bodies: Vec<Body>) -> Answer {
        self.record(bodies);
        // the human's key is not an agent's to use (`localauth`)
        let key_file = self.paths.iter().any(|(p, _)| p.ends_with("operator.token")).then_some("operator.token");
        if let Some(why) = self.command.as_deref().into_iter().chain(key_file).find_map(crate::localauth::reaches_for_key) {
            return Err(format!("[state] {why}"));
        }
        if let Some(why) = self.paused() {
            return Err(why);
        }
        let mut warn = Vec::new();
        if let Some(i) = &self.place {
            let writes = self.would_write();
            warn = self.locks(&writes)?;
            // (an answer the agent never shows its model marks nothing: Antigravity and Grok Build
            // would lose the warning)
            if !self.hold {
                warn.retain(|w| self.anew(w, 10 * 60_000));
                warn.extend(self.command.as_deref().and_then(|c| git_work(self.engine, c, self.cwd)).and_then(|(_, at)| self.commit_note(&at)));
            }
            if self.command.is_some() || self.paths.iter().any(|(_, write)| *write) {
                let mut places = self.command.as_deref().map(|c| worktrees_entered(self.engine, c, self.cwd)).unwrap_or_default();
                places.push(i.toplevel.clone());
                self.engine.live.lock().unwrap().ran.begin(&self.agent, self.call_id(), places, self.command.clone(), writes, now_ms());
            }
        }
        if !warn.is_empty() {
            return Ok(format!("[state] {}", warn.join(" ")));
        }
        Ok(if self.hold { String::new() } else { self.news() })
    }

    fn after_tool(&self, mut bodies: Vec<Body>, failed_call: bool) -> String {
        let engine = self.engine;
        engine.live.lock().unwrap().ran.end(&self.agent, self.call_id(), now_ms());
        let checked = self.command.as_ref().and_then(|c| crate::broken::outcome(engine, &self.agent, c, self.cwd, self.input, self.response));
        if let Some(o) = &checked {
            // (the scan knows whether anything was changed there)
            engine.live.lock().unwrap().checks.entry(o.at.toplevel.clone()).or_default().push(o.clone());
            engine.request_scan(&o.at.toplevel);
        }
        let mut seen: Held = vec![];
        if let Some(i) = &self.place {
            // (a call that failed read and wrote no file)
            let named = self.paths.iter().filter(|_| !failed_call).cloned();
            let read = self.command.as_deref().map(shell_reads).unwrap_or_default().into_iter().map(|p| (p, false));
            let files: Vec<(String, bool)> = named.chain(read).filter_map(|(p, w)| Some((git::rel_path(i, &p, self.cwd)?, w))).collect();
            seen.extend(files.iter().filter(|(_, write)| *write).map(|(rel, _)| held(engine, i, rel)));
            bodies.extend(observe(engine, &self.agent, i, files));
            // a command may write anything, a patch more than it names: the scan compares the folder
            if self.command.is_some() || self.tool == "apply_patch" {
                engine.request_scan(&i.toplevel);
            }
        }
        if self.failure.is_some() {
            // (a plan that was refused is no plan)
        } else if self.tool == "TaskCreate" || self.tool == "TaskUpdate" {
            plan_step(engine, &crate::callers::session_agent(engine, &self.agent), self.tool, self.input, self.response);
        } else if let Some(plan) = plan_items(self.input) {
            bodies.push(Body::Intention { agent: self.agent.clone(), text: String::new(), resources: vec![], source: "plan".into(), plan });
        }
        // a subagent handing its result back is done (Claude Code sends no SubagentStop for it)
        if self.is_sub && self.tool == "SubagentHandback" {
            bodies.push(self.turns("ended"));
        }
        if std::env::var("STATE_DEBUG").is_ok() {
            eprintln!("hook {} {} {} paths={:?} info={} bodies={}", self.kind, self.hook, self.tool, self.paths, self.place.is_some(), bodies.iter().map(|b| b.kind()).collect::<Vec<_>>().join(","));
        }
        let once = self.payload["tool_use_id"].as_str().map(|id| format!("{}:{}:{}:{id}", self.kind, self.session, self.hook));
        if let (Err(_), Some(i)) = (engine.commit(&self.agent, once, bodies), &self.place) {
            // (the scan finds the edit once the log takes it)
            unsee(engine, i, seen);
            engine.request_scan(&i.toplevel);
        }
        if self.hold { String::new() } else { self.news_after(checked.as_ref()) }
    }

    fn turn_ends(&self, mut bodies: Vec<Body>) -> String {
        self.engine.live.lock().unwrap().ran.close(&self.agent, now_ms());
        if self.hook == "Stop" {
            bodies.extend(decision_nudge(self.engine, &self.agent));
            bodies.push(self.turns("idle"));
        } else if self.is_sub {
            // the subagent finished its job: it will not act again
            bodies.push(self.turns("ended"));
        }
        self.record(bodies);
        let transcript = text(self.payload, "transcript_path");
        if !transcript.is_empty() {
            self.engine.submit_semantic(crate::semantic::Job { agent: self.agent.clone(), transcript: transcript.to_string() });
        }
        String::new()
    }

    fn session_ends(&self, mut bodies: Vec<Body>) -> String {
        self.engine.live.lock().unwrap().plans.remove(&self.agent);
        bodies.push(self.turns("ended"));
        self.record(bodies);
        String::new()
    }
}

// ---------------------------------------------------------------- what the steps are made of

impl Step<'_> {
    /// (a hook that cannot be recorded still gets its answer)
    fn record(&self, bodies: Vec<Body>) {
        let _ = self.engine.commit(&self.agent, None, bodies);
    }

    fn turns(&self, status: &str) -> Body {
        Body::AgentState { agent: self.agent.clone(), status: status.into() }
    }

    fn call_id(&self) -> &str {
        text(self.payload, "tool_use_id")
    }

    /// Whether the agent was not told this in the last `every`; from now on it was.
    fn anew(&self, what: &str, every: Ms) -> bool {
        let (key, now) = (format!("{}\u{1}{what}", self.agent), now_ms());
        let mut live = self.engine.live.lock().unwrap();
        let fresh = live.warned.get(&key).is_none_or(|t| now - t > every);
        if fresh {
            live.warned.insert(key, now);
        }
        fresh
    }

    /// Telemetry: one row in the traces, whatever came of the step.
    fn trace(&self, raw_bytes: usize) {
        let redacted = |t: &str, max: usize| clip(&crate::secrets::redact(t), max);
        let target = if let Some((path, _)) = self.paths.first() {
            path.clone()
        } else if let Some(c) = &self.command {
            redacted(c, 160)
        } else if let Some(p) = self.input["pattern"].as_str() {
            redacted(p, 120)
        } else if self.hook == "UserPromptSubmit" {
            redacted(text(self.payload, "prompt"), 160)
        } else {
            String::new()
        };
        let status = if self.failure.is_some() { "error" } else { "ok" };
        self.engine.trace(TraceRow { ts: now_ms(), agent: self.agent.clone(), hook: self.hook.into(), tool: self.tool.into(), target, status: status.into(), detail: self.failure.clone().unwrap_or_default(), raw_bytes });
    }

    /// The first step of a subagent whose tool says nothing when one starts: it hears now what it
    /// needs. (On an edge its replica learns of the agent only some steps later: said once.)
    fn is_first(&self, bodies: &[Body]) -> bool {
        self.is_sub
            && !self.hold
            && matches!(self.hook, "PreToolUse" | "PostToolUse")
            && bodies.iter().any(|b| matches!(b, Body::AgentSeen { .. }))
            && !self.engine.read(|s| s.agents.contains_key(&self.agent))
            && self.engine.live.lock().unwrap().warned.insert(format!("{}\u{1}first", self.agent), now_ms()).is_none()
    }

    fn resource(&self, path: &str) -> Option<String> {
        let i = self.place.as_ref()?;
        Some(crate::index::file_res(&i.repo, &git::rel_path(i, path, self.cwd)?))
    }

    /// The files this call would change: those the edit tools name, and what a shell command visibly
    /// writes (redirections, sed -i, mv, rm, tee…).
    fn would_write(&self) -> Vec<String> {
        let named = self.paths.iter().filter(|(_, write)| *write).map(|(p, _)| p.clone());
        let by_shell = self.command.as_deref().map(shell_writes).unwrap_or_default();
        named.chain(by_shell).filter_map(|p| self.resource(&p)).collect()
    }

    /// News that goes out with this step: what is urgent, and what is about the files it works on.
    /// The rest waits for a digest.
    fn news(&self) -> String {
        let mut paths: Vec<String> = self.paths.iter().map(|(p, _)| p.clone()).collect();
        if let Some(c) = &self.command {
            paths.extend(shell_writes(c));
            paths.extend(shell_reads(c));
        }
        let focus: Vec<String> = paths.iter().filter_map(|p| self.resource(p)).collect();
        deliver_for(self.engine, &self.agent, 4, Some(&focus))
    }

    /// Why nothing may be changed now: a pause from a human or supervisor is enforced, not just
    /// announced. A subagent pauses with the session it works for: a lead that delegates edits nothing
    /// itself. A paused agent's edit tool is refused by its name, even when State cannot tell which file
    /// it would change (spec HOOK-6).
    fn paused(&self) -> Option<String> {
        if !is_edit_tool(self.tool) && !self.paths.iter().any(|(_, write)| *write) && self.command.is_none() {
            return None;
        }
        let lead = self.is_sub.then(|| agent_id(self.kind, self.session.split('/').next().unwrap_or(&self.session)));
        let paused = |id: &String| self.engine.read(|st| st.agents.get(id)?.paused.clone());
        let (who, p) = match paused(&self.agent) {
            Some(p) => ("You are", p),
            None => ("The session you work for is", lead.as_ref().and_then(paused)?),
        };
        let by = if crate::reactor::is_operator(&p.by) { "your human".to_string() } else { name(&p.by, 100) };
        Some(format!("[state] {who} paused by {by}{}. Do not change anything until you are resumed; report where you are and wait.", because(&p.reason)))
    }

    /// The locks of others on the files this call would change: Err refuses it. With
    /// `STATE_LOCKS=warn` a lock (but never a freeze) is only a warning.
    fn locks(&self, writes: &[String]) -> Result<Vec<String>, String> {
        let engine = self.engine;
        let now = engine.now();
        let block = engine.locks_block.load(Relaxed);
        let mut warn = Vec::new();
        for res in writes {
            // the claim in the way, whether it is a freeze, and what to say of it
            let found = engine.read(|st| {
                let c = st.blocking_claim_for(&self.agent, self.kind, &self.session, res, now)?;
                let (file, holder, why) = (short(res), st.agent_label(&c.agent), because(&c.reason));
                let frozen = crate::reactor::is_operator(&c.agent);
                let text = if frozen {
                    format!("[state] {file} is frozen by {holder}{why}. Do not change it; work around it or ask.")
                } else if block {
                    let until = if c.lease_ms > 0 { format!("held while it keeps working, and freed {} min after it stops", c.lease_ms / 60_000) } else { format!("for about {} more min", ((c.expires - now) / 60_000).max(1)) };
                    format!("[state] {file} is locked by {holder}{why}, {until}. Do not change it now: work on something else (you will be told when it frees); if there is nothing else, wait for it with state_claim and wait_s; or ask {holder} with state_tell.")
                } else {
                    format!("{file} is locked by {holder}{why}. Editing it will open a problem for both of you.")
                };
                Some((c.id.clone(), frozen, text))
            });
            let Some((claim, frozen, text)) = found else { continue };
            if !frozen && !block {
                warn.push(text);
                continue;
            }
            if !frozen {
                self.record(vec![Body::ClaimBlocked { agent: self.agent.clone(), claim, resource: res.clone() }]);
            }
            engine.metrics.refused.fetch_add(1, Relaxed);
            return Err(text);
        }
        Ok(warn)
    }

    /// News after a tool call, and what this very command makes worth knowing.
    fn news_after(&self, checked: Option<&crate::broken::Outcome>) -> String {
        let engine = self.engine;
        let news = self.news();
        let command = self.command.as_deref().unwrap_or("");
        let note = if let Some(at) = self.failure.as_ref().and_then(|_| code_run(engine, command, self.cwd)) {
            // tests that fail in a shared folder may fail for what the others have half done
            self.unfinished_note(&at, "failure").map(|n| format!("{n} They may be why this failed."))
        } else {
            // (an agent whose CLI shows nothing before a call hears it here)
            git_work(engine, command, self.cwd).filter(|(verb, _)| verb == "status" || verb == "add").and_then(|(_, at)| self.commit_note(&at))
        };
        // a command may have moved HEAD to a commit that is broken, or found it broken
        let at = checked.map(|o| &o.at).or(self.place.as_ref()).filter(|_| !command.is_empty());
        let broken = at.and_then(|i| crate::broken::news(engine, &self.agent, i, checked));
        let notes = broken.into_iter().chain(note).map(|n| format!("[state] {n}"));
        Some(news).filter(|n| !n.is_empty()).into_iter().chain(notes).collect::<Vec<_>>().join("\n")
    }

    fn commit_note(&self, place: &str) -> Option<String> {
        self.unfinished_note(place, "commit").map(|n| format!("{n} Commands that take everything (git add -A, commit -a, stash, reset --hard) take these too."))
    }

    /// Whose unfinished edits are in the folder besides the agent's own, as one line. Each is said once
    /// per quiet period for each reason to say it.
    fn unfinished_note(&self, place: &str, reason: &str) -> Option<String> {
        let now = now_ms();
        let mut all = self.engine.read(|st| crate::overlap::unfinished_by_others(st, &self.agent, place, now));
        all.retain(|(file, who, ..)| self.anew(&format!("{reason}\u{1}{file}\u{1}{who}"), quiet_ms()));
        if all.is_empty() {
            return None;
        }
        let mut list: Vec<String> = all.iter().take(5).map(|(file, who, at, mine)| format!("{} ({who}, {}{})", name(file, 200), crate::overlap::ago(now - at), if *mine { "; you edited it too" } else { "" })).collect();
        if all.len() > 5 {
            list.push(format!("and {} more", all.len() - 5));
        }
        Some(format!("Uncommitted in this folder and not yours: {}.", list.join(", ")))
    }

    /// What goes with an answer whatever the step was.
    fn with_the_rest(&self, mut context: String, first: bool) -> String {
        // cut off from the team: said while it lasts, once per quiet period
        if !self.hold && matches!(self.hook, "UserPromptSubmit" | "PostToolUse") {
            if let Some(cut) = self.engine.cut_off().filter(|_| self.anew("cut off", quiet_ms())) {
                context = format!("[state] {cut}\n{context}").trim_end().to_string();
            }
        }
        if first {
            context = paragraphs([crate::handover::for_a_subagent(self.engine, &self.agent, None), context]);
        }
        // the human's own assistant also hears what happened among the others, to pass on
        if !self.hold {
            context = paragraphs([context, crate::feed::for_hook(self.engine, &self.agent, self.hook, self.tool, self.cwd)]);
        } else if crate::feed::opens_seat(self.tool) {
            crate::feed::register(self.engine, &self.agent, self.cwd);
        }
        context
    }
}

fn paragraphs(texts: [String; 2]) -> String {
    texts.into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n")
}

// ---------------------------------------------------------------- what a payload says

/// A text field of a payload, "" when it is not there.
pub fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    ps(v, k).unwrap_or("")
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

// ---------------------------------------------------------------- where a command works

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

// ---------------------------------------------------------------- which agent a session is, and that it is alive

pub fn agent_id(kind: &str, session: &str) -> String {
    // hash the whole id: time-prefixed session ids (UUIDv7) share their first characters; 10 hex
    // digits keep ids unique across many machines sharing one workspace
    format!("{}-{}", crate::families::kept(kind), &crate::index::hash_hex(session.as_bytes())[..10])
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

/// An agent this step introduces, on an edge: its replica learns of it only when the cloud has
/// answered, and the briefing goes out now.
fn first_met(engine: &Engine, bodies: &[Body]) -> Option<Agent> {
    engine.follower.lock().unwrap().as_ref()?;
    bodies.iter().find_map(|b| match b {
        Body::AgentSeen { agent, kind, name, session, cwd, repo, worktree, branch } => Some(Agent { id: agent.clone(), kind: kind.clone(), name: name.clone(), session: session.clone(), cwd: cwd.clone(), repo: repo.clone(), worktree: worktree.clone(), branch: branch.clone(), ..Default::default() }),
        _ => None,
    })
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
