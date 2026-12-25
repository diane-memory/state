//! What happens at each step of a session. An agent's tool runs a hook when a session starts, when
//! its human writes, before and after each tool call, and at the end; each becomes one row in the
//! traces, the events that matter to others, and an answer: news for the agent's context, or why the
//! call is refused. The story is told by `take_step` and the five steps after it.

use crate::briefing::briefing;
use crate::delivery::{deliver, deliver_for, deliver_with_work, quiet_ms, Work};
use crate::dialects::{antigravity, grok};
use crate::engine::{short, Engine, TraceRow};
use crate::git::GitInfo;
use crate::goals::{goal_from_file, mentioned_resources, plan_items, plan_step, prompt_goal, prompt_lines};
use crate::model::*;
use crate::observe::{held, observe, unsee, Held};
use crate::params::ps;
use crate::reactor::{because, clip};
use crate::shell::{self, commands_in, runs_code, Reach};
use crate::sessions::{agent_id, ensure_agent_as, first_met, renewals, session_here};
use crate::words::name;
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
            return crate::fallback::answer(kind, "").into();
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
    began: std::time::Instant,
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
    let step = Step { engine, payload: v, kind, session, agent, is_sub: sub.is_some(), cwd, place, hook, tool, input, command: shell_command(input), paths: tool_paths(tool, input), response, failure: tool_failed(response), hold: v["hold_news"] == true, began };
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
        let broken = self.place.as_ref().filter(|_| !self.hold).and_then(|i| crate::broken::news(self.engine, &self.agent, i, None, false));
        match broken.or_else(|| self.unseen()) {
            Some(news) => format!("{brief}\n[state] {news}"),
            None => brief,
        }
    }

    fn prompt(&self, mut bodies: Vec<Body>) -> String {
        let prompt = text(self.payload, "prompt");
        if let Some(goal) = prompt_goal(prompt).map(|g| if self.engine.remote { g } else { goal_from_file(&g, &self.engine.real(self.cwd)) }) {
            let resources = self.place.as_ref().map(|i| mentioned_resources(self.engine, i, self.cwd, prompt)).unwrap_or_default();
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
        let writes = self.would_write();
        // (what another workspace of this machine keeps is asked for there, and not recorded here)
        let (writes, elsewhere): (Vec<_>, Vec<_>) = writes.into_iter().partition(|(keeper, ..)| Arc::ptr_eq(keeper, self.engine));
        let resource = |i: &GitInfo, rel: &str| crate::index::file_res(&i.repo, rel);
        let resources: Vec<String> = writes.iter().map(|(_, i, rel)| resource(i, rel)).collect();
        let mut warn = self.locks(self.engine, &resources)?;
        for (keeper, i, rel) in &elsewhere {
            warn.extend(self.locks(keeper, &[resource(i, rel)])?);
        }
        // (an answer the agent never shows its model marks nothing: Antigravity and Grok Build
        // would lose the warning)
        if !self.hold {
            warn.retain(|w| self.anew(w, 10 * 60_000));
            warn.extend(self.command.as_deref().and_then(|c| git_work(self.engine, c, self.cwd)).and_then(|(_, at)| self.commit_note(&at)));
        }
        if self.command.is_some() || self.paths.iter().any(|(_, write)| *write) {
            let places = self.places(&writes);
            if let Some(c) = &self.command {
                crate::light::watch(self.engine, &places, c);
            }
            self.engine.live.lock().unwrap().ran.begin(&self.agent, self.call_id(), places, self.command.clone(), resources, now_ms());
        }
        let warn = if warn.is_empty() { String::new() } else { format!("[state] {}", warn.join(" ")) };
        // (after a warning, news waits for the end of the call; a commit is there by then)
        if self.hold || !warn.is_empty() && !self.commits() {
            return Ok(warn);
        }
        Ok([warn, self.news()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n"))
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
        // (a call that failed read and wrote no file, a search without a match showed none)
        let nothing = failed_call || self.tool == "Grep" && self.response["content"] == "";
        let named = self.paths.iter().filter(|_| !nothing).cloned();
        let read = self.command.as_deref().map(shell::reads).unwrap_or_default().into_iter().map(|p| (p, false));
        let mut files: Vec<(GitInfo, Vec<(String, bool)>)> = vec![];
        for (path, write) in named.chain(read) {
            let Some((i, rel)) = self.file(&path).filter(|(i, _)| write || self.follows(i)) else { continue };
            match files.iter_mut().find(|(at, _)| at.toplevel == i.toplevel) {
                Some((_, there)) => there.push((rel, write)),
                None => files.push((i, vec![(rel, write)])),
            }
        }
        let mut seen: Vec<(GitInfo, Held)> = vec![];
        for (i, files) in files {
            seen.push((i.clone(), files.iter().filter(|(_, write)| *write).map(|(rel, _)| held(engine, &i, rel)).collect()));
            bodies.extend(observe(engine, &self.agent, &i, files));
        }
        // a command may write anything, a patch more than it names: the scan compares the folder
        if self.command.is_some() || self.tool == "apply_patch" {
            let places = self.places(&self.would_write());
            places.iter().for_each(|at| engine.request_scan(at));
            if let Some(command) = &self.command {
                let step = crate::light::Step { agent: &self.agent, cwd: self.cwd, command, response: self.response, checked: checked.as_ref(), places: &places, hold: self.hold };
                crate::light::after(engine, &step);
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
            crate::company::briefed(engine, &self.agent, false);
            bodies.push(self.turns("ended"));
        }
        if std::env::var("STATE_DEBUG").is_ok() {
            eprintln!("hook {} {} {} paths={:?} info={} bodies={}", self.kind, self.hook, self.tool, self.paths, self.place.is_some(), bodies.iter().map(|b| b.kind()).collect::<Vec<_>>().join(","));
        }
        let once = self.payload["tool_use_id"].as_str().map(|id| format!("{}:{}:{}:{id}", self.kind, self.session, self.hook));
        if engine.commit(&self.agent, once, bodies).is_err() {
            // (the scan finds the edit once the log takes it)
            for (i, seen) in seen {
                unsee(engine, &i, seen);
                engine.request_scan(&i.toplevel);
            }
        }
        if self.hold {
            self.known(checked.as_ref(), || false);
            return String::new();
        }
        self.news_after(checked.as_ref())
    }

    fn turn_ends(&self, mut bodies: Vec<Body>) -> String {
        self.engine.live.lock().unwrap().ran.close(&self.agent, now_ms());
        if self.hook == "Stop" {
            bodies.extend(decision_nudge(self.engine, &self.agent));
            bodies.push(self.turns("idle"));
        } else if self.is_sub {
            // the subagent finished its job: it will not act again
            bodies.push(self.turns("ended"));
            crate::company::briefed(self.engine, &self.agent, false);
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
        crate::company::briefed(self.engine, &self.agent, false);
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
            // (a daemon runs for weeks, and nothing is kept quiet for a day)
            if live.warned.len() > 10_000 {
                live.warned.retain(|_, t| now - *t < crate::housekeeping::DAY);
            }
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

    /// A file the call names, by the repository it lies in; None when another workspace keeps that one.
    fn file(&self, path: &str) -> Option<(GitInfo, String)> {
        let (keeper, i, rel) = self.engine.locate(self.place.as_ref(), path, self.cwd)?;
        (Arc::ptr_eq(&keeper, self.engine) && !rel.is_empty()).then_some((i, rel))
    }

    /// Whether what the session reads there is worth a record: its own project, or one State knows. (To
    /// look something up in another checkout is no reason to read all of it.)
    fn follows(&self, i: &GitInfo) -> bool {
        self.place.as_ref().is_some_and(|home| home.repo == i.repo) || self.engine.index.read().unwrap().scanned.contains(&i.toplevel)
    }

    /// The worktrees this call works in: the session's own, those its command goes to, and those of
    /// the files it writes.
    fn places(&self, writes: &[(Arc<Engine>, GitInfo, String)]) -> Vec<String> {
        let mut places = self.command.as_deref().map(|c| worktrees_entered(self.engine, c, self.cwd)).unwrap_or_default();
        places.extend(self.place.iter().chain(writes.iter().filter(|(keeper, ..)| Arc::ptr_eq(keeper, self.engine)).map(|(_, i, _)| i)).map(|i| i.toplevel.clone()));
        places.sort();
        places.dedup();
        places
    }

    /// What a session has to know whose hooks go straight to a server, with no State beside it. (The
    /// name of its folder says too little: `app` is a folder of one project and the name of another.)
    fn unseen(&self) -> Option<String> {
        if !self.engine.remote || self.place.is_some() || self.hold || crate::identities::edge_of(self.cwd).is_some() {
            return None;
        }
        Some("Your hooks go straight to the team's server, which sees neither this folder nor its git. What you change is not recorded: say it with state_intend. It cannot tell which repository of the workspace this is, so nothing keeps you from a file that is frozen or locked: look at state_overview before you change one.".into())
    }

    /// The files this call would change: those the edit tools name, and what a shell command visibly
    /// writes (redirections, sed -i, mv, rm, tee…).
    fn would_write(&self) -> Vec<(Arc<Engine>, GitInfo, String)> {
        let named = self.paths.iter().filter(|(_, write)| *write).map(|(p, _)| (p.clone(), Reach::File));
        let here = if self.engine.remote { "" } else { self.cwd };
        let by_shell = self.command.as_deref().map(|c| shell::changes(c, here)).unwrap_or_default();
        let mut out = vec![];
        for (path, reach) in named.chain(by_shell) {
            let Some((keeper, i, rel)) = self.engine.locate(self.place.as_ref(), &path, self.cwd) else { continue };
            if reach != Reach::File || rel.contains(['*', '?']) {
                out.extend(held_in(&keeper, &i, &rel, reach).into_iter().map(|rel| (keeper.clone(), i.clone(), rel)));
            }
            if !rel.is_empty() {
                out.push((keeper, i, rel));
            }
        }
        out
    }

    /// The files this agent changed within the time two changes count as one work.
    fn changed_lately(&self) -> Vec<String> {
        let since = now_ms() - crate::engine::OVERLAP_WINDOW;
        self.engine.read(|s| crate::overlap::changed_since(s, &self.agent, since).map(|(r, _)| r.clone()).collect())
    }

    /// Those of them that are not committed.
    fn not_committed(&self) -> Vec<String> {
        let (now, mut files) = (now_ms(), self.changed_lately());
        self.engine.read(|s| files.retain(|r| crate::overlap::unsettled(s, &self.agent, r, now)));
        files
    }

    /// News that goes out with this step: what is urgent, and what is about the files it works on.
    /// The rest waits for a digest.
    fn news(&self) -> String {
        let mut paths: Vec<String> = self.paths.iter().map(|(p, _)| p.clone()).collect();
        if let Some(c) = &self.command {
            paths.extend(shell::writes(c));
            paths.extend(shell::reads(c));
        }
        let mut focus: Vec<String> = paths.iter().filter_map(|p| self.file(p)).map(|(i, rel)| crate::index::file_res(&i.repo, &rel)).collect();
        // A commit is a step on all it changed, and an agent that turns to State looks up from its
        // work: often the last of either before it ends, so what waits about its files goes along.
        let commits = self.commits();
        if commits || self.tool.starts_with("mcp__state__") {
            focus.extend(self.changed_lately());
        }
        if commits {
            return deliver_with_work(self.engine, &self.agent, 4, &focus, Work::Commits);
        }
        // whoever runs the tests may commit next, in one go: what is broken goes with these
        if self.command.as_deref().and_then(|c| code_run(self.engine, c, self.cwd)).is_some() {
            return deliver_with_work(self.engine, &self.agent, 4, &focus, Work::Tries(&self.not_committed()));
        }
        deliver_for(self.engine, &self.agent, 4, Some(&focus))
    }

    /// Whether the command commits, or makes ready to, or lands what was committed: often the last thing an
    /// agent does.
    fn commits(&self) -> bool {
        self.command.as_deref().is_some_and(|c| git_verbs(c, self.cwd).iter().any(|(verb, _)| verb == "add" || verb == "commit") || crate::light::moves::lands(c))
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
    /// `STATE_LOCKS=warn` a lock (but never a freeze) is only a warning. `engine`: who keeps the files.
    fn locks(&self, engine: &Arc<Engine>, writes: &[String]) -> Result<Vec<String>, String> {
        let here = Arc::ptr_eq(engine, self.engine);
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
                } else if block && !here {
                    format!("[state] {file} is locked by {holder}{why}, in another workspace of this machine. Do not change it now: work on something else, and try again later.")
                } else if block {
                    // (the session waits for it from here on, so it is not renewed)
                    let min = c.minutes_left(now);
                    format!("[state] {file} is locked by {holder}{why}, for about {min} more min. Do not change it now: work on something else (you will be told when it frees); if there is nothing else, wait for it with state_claim and wait_s; or ask {holder} with state_tell.")
                } else {
                    let then = if here { " Editing it will open a problem for both of you." } else { "" };
                    format!("{file} is locked by {holder}{why}.{then}")
                };
                Some((c.id.clone(), frozen, text))
            });
            let Some((claim, frozen, text)) = found else { continue };
            if !frozen && !block {
                warn.push(text);
                continue;
            }
            if !frozen && here {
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
        let command = self.command.as_deref().unwrap_or("");
        // a command may have moved HEAD to a commit that is broken, or found it broken
        let at = checked.map(|o| &o.at).or(self.place.as_ref()).filter(|_| !command.is_empty());
        let broken = std::cell::OnceCell::new();
        let ask = |noted| broken.get_or_init(|| at.and_then(|i| crate::broken::news(engine, &self.agent, i, checked, noted)));
        // (a failure is one line: the note that speaks of it, or else the commit, or else who met it)
        let known = self.known(checked, || ask(false).is_some());
        let broken = ask(known.is_some()).clone();
        let news = self.news();
        let note = if let Some(at) = self.failure.as_ref().and_then(|_| code_run(engine, command, self.cwd)) {
            // tests that fail in a shared folder may fail for what the others have half done
            self.unfinished_note(&at, "failure").map(|n| format!("{n} They may be why this failed."))
        } else {
            // (an agent whose CLI shows nothing before a call hears it here)
            git_work(engine, command, self.cwd).filter(|(verb, _)| verb == "status" || verb == "add").and_then(|(_, at)| self.commit_note(&at))
        };
        let notes = known.into_iter().chain(broken).chain(note).map(|n| format!("[state] {n}"));
        Some(news).filter(|n| !n.is_empty()).into_iter().chain(notes).collect::<Vec<_>>().join("\n")
    }

    /// What others know of what this command shows to have failed.
    fn known(&self, checked: Option<&crate::broken::Outcome>, broken: impl FnOnce() -> bool) -> Option<String> {
        let (at, command) = (self.place.as_ref()?, self.command.as_deref()?);
        let failed = crate::failed::of(command, self.cwd, self.response, &at.root)?;
        crate::known::step(self.engine, &self.agent, at, self.response, &failed, checked, broken, self.hold, self.began)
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
    // (`mcp__filesystem__write_file`)
    let tool = tool.rsplit("__").next().unwrap_or(tool);
    matches!(tool, "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "apply_patch" | "write_file" | "edit_file" | "create_file")
}

/// The files a tool call names: (path, whether it writes it).
fn tool_paths(tool: &str, input: &Value) -> Vec<(String, bool)> {
    if matches!(tool, "Glob" | "Grep" | "LS") {
        // (`path` is where the search begins; when that is one file, and its lines are shown, it was read)
        let shown = input["path"].as_str().filter(|p| input["output_mode"] == "content" && crate::analyze::is_code(p));
        return shown.map(|p| (p.to_string(), false)).into_iter().collect();
    }
    let named: Vec<&str> = ["file_path", "notebook_path", "path", "filePath"].iter().filter_map(|k| input[*k].as_str()).collect();
    if !named.is_empty() {
        // (a tool of an MCP server may write somewhere else: a file on this disk it names in full)
        let writes = |p: &str| is_edit_tool(tool) && (!tool.starts_with("mcp__") || p.starts_with('/'));
        return named.into_iter().map(|p| (p.to_string(), writes(p))).collect();
    }
    // Codex's apply_patch: the input is the patch, or holds it (as `input`, `patch` or `command`)
    const CHANGES: &[&str] = &["*** Update File: ", "*** Add File: ", "*** Delete File: ", "*** Move to: "];
    let mut texts = Vec::new();
    collect_texts(input, &mut texts, 0);
    let patches = texts.into_iter().filter(|t| t.contains("*** Begin Patch"));
    patches.flat_map(str::lines).filter_map(|l| CHANGES.iter().find_map(|c| l.strip_prefix(c))).map(|p| (p.trim().to_string(), true)).collect()
}

fn collect_texts<'a>(v: &'a Value, out: &mut Vec<&'a str>, depth: usize) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) if depth < 4 => a.iter().for_each(|x| collect_texts(x, out, depth + 1)),
        Value::Object(o) if depth < 4 => o.values().for_each(|x| collect_texts(x, out, depth + 1)),
        _ => {}
    }
}

fn shell_command(input: &Value) -> Option<String> {
    match input.get("command").or_else(|| input.get("cmd")) {
        Some(Value::String(s)) => Some(s.clone()),
        // (`["bash", "-lc", "cd web && ls"]`: each is one word)
        Some(Value::Array(a)) => Some(a.iter().filter_map(|x| x.as_str()).map(shell::quoted).collect::<Vec<_>>().join(" ")),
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

/// The files somebody holds that a command changes without naming them: `rm -r server`,
/// `rm server/*.ts`.
fn held_in(engine: &Engine, i: &GitInfo, rel: &str, reach: Reach) -> Vec<String> {
    // (a whole checkout that is removed takes nothing of the project with it)
    if rel.is_empty() && reach != Reach::Edits {
        return vec![];
    }
    let files = crate::index::file_res(&i.repo, "");
    engine.read(|s| {
        let edited = |r: &str| s.worktrees.get(&i.toplevel).is_some_and(|w| w.dirty.iter().any(|f| f.path.starts_with(r)));
        let held = s.claims.values().filter_map(|c| c.resource.strip_prefix(&files)).map(|r| r.trim_end_matches('*'));
        held.filter(|r| shell::covers(rel, r, reach != Reach::File) && (reach != Reach::Edits || edited(r))).map(String::from).collect()
    })
}

/// The worktrees a command goes to by itself: `cd ../shop && git merge x`, `git -C ../shop merge x`.
fn worktrees_entered(engine: &Engine, cmd: &str, cwd: &str) -> Vec<String> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    for (dir, c) in commands_in(cmd, cwd) {
        dirs.extend(c.words.iter().position(|w| w == "-C").and_then(|i| c.words.get(i + 1)).map(|to| dir.join(to)));
        dirs.push(dir);
    }
    dirs.sort();
    dirs.dedup();
    let elsewhere = dirs.iter().filter(|d| d.as_path() != std::path::Path::new(cwd) && d.is_dir());
    elsewhere.filter_map(|d| engine.place(&d.to_string_lossy())).map(|i| i.toplevel).collect()
}

/// The git command in a shell line that shows, takes or throws away what is changed in a folder:
/// its verb and that folder (`cd ../shop && git commit`, `git -C ../shop commit`).
fn git_work(engine: &Engine, cmd: &str, cwd: &str) -> Option<(String, String)> {
    let (verb, at) = git_verbs(cmd, cwd).into_iter().next()?;
    Some((verb, engine.git_info(&at.to_string_lossy())?.toplevel))
}

/// All such commands of the line, each with the folder it is called in.
fn git_verbs(cmd: &str, cwd: &str) -> Vec<(String, std::path::PathBuf)> {
    let mut out = vec![];
    for (dir, c) in commands_in(cmd, cwd) {
        let mut words = shell::run(&c.words).iter().map(|w| w.as_str());
        if words.next() != Some("git") {
            continue;
        }
        let mut at = dir;
        while let Some(w) = words.next() {
            match w {
                "-C" => at.extend(words.next()),
                "-c" => drop(words.next()),
                "add" | "commit" | "status" | "stash" | "checkout" | "switch" | "restore" | "reset" | "clean" => {
                    out.push((w.into(), at));
                    break;
                }
                w if w.starts_with('-') => {}
                _ => break,
            }
        }
    }
    out
}

/// The folder where a command runs the project's code or checks it, so that it can fail for what
/// is in it.
fn code_run(engine: &Engine, cmd: &str, cwd: &str) -> Option<String> {
    let (dir, _) = commands_in(cmd, cwd).into_iter().find(|(_, c)| runs_code(&c.words).is_some())?;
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
        // (one that works alone was told at its start what to leave for those that come later)
        let alone = || st.agents.get(agent).is_some_and(|me| crate::company::others(st, me).next().is_none());
        if decided || changed.is_empty() || alone() {
            return vec![];
        }
        let text = format!("This turn you changed the public API of {} and recorded no decision. A choice others should follow: state_decide (one line why); something durable you learned about the code: state_remember.", changed.join(", "));
        vec![crate::reactor::notify(agent, "nudge", "warn", text, vec![], format!("nudge:{agent}:{start}"))]
    })
}
