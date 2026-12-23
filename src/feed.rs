//! Keeping the human posted through their own assistant.
//!
//! A person who started twenty agents from one Codex or Claude Code session does not watch the
//! dashboard: they talk to that session. So that session, the operator, is told what happened
//! among the agents, folded into a few lines, and asked to pass on what the person would want to
//! know as an aside. Each operator seat (one per folder) has its own place in the log, so what
//! went out once does not come again, whichever way it went out: a hook, an MCP reply, a Claude
//! Code channel or `state watch`.
//!
//! The lines say what happened and what State did (told, refused, checked), never what it "saved".
//! State does not judge what the person must deal with: the agents settle things among
//! themselves from what State tells them. The only thing that goes out at once is what an agent
//! itself chose to ask the person (`state_tell` to "human", and not as a report).

use crate::engine::{short, Engine};
use crate::model::{now_ms, Body, Event, Ms, Seq, State};
use crate::reactor::{because, clip, is_operator};
use crate::replies::{first, plural};
use crate::words::quote_to;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// The tools a session calls to look over the other agents: one that calls them is the human's
/// assistant. Only these two: `state up` gives every Claude Code and Codex session the operator
/// server, so a worker may well call `state_file` or `state_agent` to read, and must not start
/// getting news meant for a person.
const SEAT_TOOLS: &[&str] = &["state_attention", "state_watch"];

/// `state_attention`, `mcp__state-operator__state_attention`, `state.state_attention`…: whatever
/// the harness calls the MCP server, the tool's own name ends it.
pub fn opens_seat(tool: &str) -> bool {
    SEAT_TOOLS.iter().any(|t| tool == *t || [b'_', b'.', b'/', b':'].iter().any(|sep| tool.len() > t.len() && tool.ends_with(t) && tool.as_bytes()[tool.len() - t.len() - 1] == *sep))
}

/// Where one operator is in the log.
#[derive(Default, Clone)]
pub struct Seat {
    /// the last event it was told about
    pub seq: Seq,
    /// when it last got news
    pub fyi_at: Ms,
}

/// How long news waits in the middle of the assistant's work, so that it comes as one short aside
/// (`STATE_FEED_MIN`, default 10). What piled up goes out when the person next writes; what an
/// agent wrote to them goes out at once.
pub fn every_ms() -> Ms {
    (crate::settings::number("STATE_FEED_MIN", 10.0) * 60_000.0) as Ms
}

/// One seat per folder: the hooks of a session and the MCP server it started share it.
pub fn seat_key(engine: &Engine, cwd: &str) -> String {
    let real = engine.real(cwd);
    let p = std::fs::canonicalize(&real).map(|p| p.to_string_lossy().to_string()).unwrap_or(real);
    format!("seat:{}", p.trim_end_matches('/'))
}

/// A session that looked over the agents is the human's assistant: from now on it is kept posted.
pub fn register(engine: &Engine, agent: &str, cwd: &str) {
    let key = seat_key(engine, cwd);
    let fresh = !engine.live.lock().unwrap().operators.contains_key(agent);
    if fresh {
        open_seat(engine, &key);
        engine.live.lock().unwrap().operators.insert(agent.to_string(), key);
    }
}

/// A seat starts at the present: what happened before is what `state_report` is for.
fn open_seat(engine: &Engine, key: &str) {
    if engine.live.lock().unwrap().seats.contains_key(key) {
        return;
    }
    let seat = Seat { seq: engine.version(), fyi_at: now_ms() };
    engine.live.lock().unwrap().seats.entry(key.to_string()).or_insert(seat);
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    /// the human just wrote: everything since the last time
    All,
    /// in the middle of work: what an agent wrote to them now, the rest at most once per this many ms
    Due(Ms),
}

#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
pub enum Level {
    /// a number that only rides along with something else ("12 commits")
    Count,
    /// worth an aside
    Fyi,
    /// an agent wrote to the person
    Message,
}

type Line = (Level, String);

/// What happened in `events`, as lines for a person, most telling first. `me` is the operator's
/// own session: what it did itself it knows.
fn summarize(s: &State, events: &[Arc<Event>], me: Option<&str>) -> Vec<Line> {
    let mut told: HashMap<&str, Vec<(Seq, &str)>> = HashMap::new();
    for e in events {
        match &e.body {
            Body::Notified { n } if n.kind == "contract_changed" => told.entry(n.refs.first().map_or("", |r| r)).or_default().push((e.seq, &n.agent)),
            _ => {}
        }
    }
    let mut news = News { s, events, me, told, said: vec![], done: vec![], ended: vec![], started: 0, commits: BTreeMap::new(), waits: vec![], problems: vec![], apis: vec![] };
    for e in events {
        news.read(e);
    }
    let mut out: Vec<Line> = news.tasks_done().into_iter().collect();
    out.append(&mut news.said);
    out.extend(news.api_changes());
    out.extend(news.new_problems());
    out.extend(news.lock_waits());
    out.extend(news.agents_gone());
    out.extend(news.counts());
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// What `summarize` gathers. Some events are a line each (`said`); of the others many make one.
struct News<'a> {
    s: &'a State,
    events: &'a [Arc<Event>],
    me: Option<&'a str>,
    /// file -> the notices that its API changed: when, and to whom
    told: HashMap<&'a str, Vec<(Seq, &'a str)>>,
    said: Vec<Line>,
    done: Vec<String>,
    ended: Vec<String>,
    started: usize,
    commits: BTreeMap<String, usize>,
    waits: Vec<Wait>,
    /// what State saw between agents: (kind, first file)
    problems: Vec<(&'static str, String)>,
    /// API changes others use
    apis: Vec<ApiChange>,
}

/// An agent that was refused a locked file.
struct Wait {
    agent: String,
    file: String,
    holder: Option<String>,
    got_it: bool,
}

struct ApiChange {
    by: String,
    file: String,
    diff: String,
    /// who State told about it
    told: Vec<String>,
}

impl News<'_> {
    fn who(&self, agent: &str) -> String {
        self.s.agent_label(agent)
    }

    fn mine(&self, agent: &str) -> bool {
        self.me == Some(agent) || is_operator(agent)
    }

    fn worker(&self, agent: &str) -> bool {
        !self.mine(agent) && self.s.agents.get(agent).is_none_or(|a| !a.is_subagent())
    }

    fn say(&mut self, line: String) {
        self.said.push((Level::Fyi, line));
    }

    fn read(&mut self, e: &Event) {
        let s = self.s;
        match &e.body {
            Body::TaskChanged { id, status: Some(status), by, assignee, note, .. } if !self.mine(by) => {
                let task = s.tasks.get(id);
                let title = task.map(|t| t.title.as_str()).unwrap_or(id);
                match status.as_str() {
                    "done" => {
                        let doer = assignee.as_deref().or(task.and_then(|t| t.assignee.as_deref())).unwrap_or(by);
                        self.done.push(format!("{} ({})", quote_to(title, 60), self.who(doer)));
                    }
                    "blocked" => {
                        let why = note.as_deref().filter(|n| !n.is_empty()).map(|n| format!(": {}", quote_to(n, 100))).unwrap_or_default();
                        self.say(format!("Task {} is blocked{why}", quote_to(title, 80)));
                    }
                    "cancelled" => self.say(format!("{} cancelled task {}", self.who(by), quote_to(title, 80))),
                    _ => {}
                }
            }
            Body::AgentSeen { agent, .. } if self.worker(agent) && s.agents.get(agent).is_some_and(|a| a.first_seen >= e.ts - 1000) => self.started += 1,
            Body::AgentState { agent, status } if status == "ended" && self.worker(agent) => {
                let who = self.who(agent);
                add(&mut self.ended, who);
            }
            Body::Commit { commit } => {
                let by = commit.agent.as_ref().unwrap_or(&commit.author);
                if !self.mine(by) {
                    *self.commits.entry(by.clone()).or_default() += 1;
                }
            }
            Body::ContractChanged { agent, resource, removed, added, .. } if agent.as_deref().is_none_or(|a| !self.mine(a)) => {
                // an API change matters here when someone else depends on it
                let told = self.told_about(resource, e.seq);
                if !told.is_empty() {
                    let by = agent.as_deref().map(|a| self.who(a)).unwrap_or("someone".into());
                    let diff = clip(&crate::api_diff::summarize_diff(removed, added), 90);
                    self.apis.push(ApiChange { by, file: short(resource), diff, told });
                }
            }
            Body::ClaimBlocked { agent, claim, resource } if !self.mine(agent) => {
                if self.wait(agent, resource).is_none() {
                    let holder = self.holder_of(claim).map(|h| self.who(&h));
                    self.waits.push(Wait { agent: self.who(agent), file: short(resource), holder, got_it: false });
                }
            }
            Body::ClaimAcquired { claim } => self.got(&claim.agent, &claim.resource),
            Body::Touched { agent, resource, action, .. } if action != "read" => self.got(agent, resource),
            Body::ConflictOpened { conflict } => self.problems.push((problem_kind(&conflict.kind), conflict.resources.first().map(|r| short(r)).unwrap_or_default())),
            Body::ConflictResolved { id, by, note } if !is_operator(by) => {
                let title = self.title_of(id);
                let how = if by == "system" || by == "state" { String::new() } else { format!(" by {}", self.who(by)) };
                let why = if note.is_empty() { String::new() } else { format!(" ({})", quote_to(note, 90)) };
                self.say(format!("Settled between the agents: {}{how}{why}", clip(&title, 110)));
            }
            Body::DecisionRecorded { decision } if !self.mine(&decision.by) => self.say(format!("{} decided: {}", self.who(&decision.by), quote_to(&decision.title, 110))),
            Body::Wake { agent, phase, text, detail, .. } if phase == "finished" => {
                let how = if detail.is_empty() { String::new() } else { format!(" ({})", crate::words::line(detail, crate::words::SHORT)) };
                self.say(format!("{} reported after waking up{how}: {}", self.who(agent), quote_to(text, 200)));
            }
            Body::Wake { agent, phase, text, detail, .. } if phase == "failed" => {
                let why = crate::wake::why(detail, text);
                let why = if why.is_empty() { why } else { format!(": {why}") };
                self.say(format!("Waking {} failed{why}", self.who(agent)));
            }
            Body::AgentControl { agent, paused, by, reason } if !is_operator(by) => {
                let did = if *paused { "paused" } else { "resumed" };
                self.say(format!("{} {did} {}{}", self.who(by), self.who(agent), because(reason)));
            }
            Body::Note { from, to: Some(to), text, report: true } if is_operator(to) => self.say(format!("{} reports to you: {}", self.who(from), quote_to(text, 300))),
            Body::Note { from, to: Some(to), text, .. } if is_operator(to) && !is_operator(from) => {
                let line = format!("{} writes to you: {}", self.who(from), quote_to(text, 600));
                self.said.push((Level::Message, line));
            }
            _ => {}
        }
    }

    /// Who State told about a change of `resource`, in the order they were told.
    fn told_about(&self, resource: &str, after: Seq) -> Vec<String> {
        let mut agents: Vec<&str> = Vec::new();
        for (_, agent) in self.told.get(resource).into_iter().flatten().filter(|(seq, _)| *seq >= after) {
            if !agents.contains(agent) {
                agents.push(agent);
            }
        }
        let mut told = Vec::new();
        agents.into_iter().for_each(|a| add(&mut told, self.who(a)));
        told
    }

    fn holder_of(&self, claim: &str) -> Option<String> {
        let held = self.s.claims.get(claim).map(|c| c.agent.clone());
        held.or_else(|| self.events.iter().find_map(|e| match &e.body {
            Body::ClaimAcquired { claim: c } if c.id == claim => Some(c.agent.clone()),
            Body::ClaimReleased { id, by, .. } if id == claim && by != "system" => Some(by.clone()),
            _ => None,
        }))
    }

    /// A problem's title; one the state forgot already may have been opened among these events.
    fn title_of(&self, conflict: &str) -> String {
        let known = self.s.conflicts.get(conflict).map(|c| c.title.clone());
        known.or_else(|| self.events.iter().find_map(|e| match &e.body {
            Body::ConflictOpened { conflict: c } if c.id == conflict => Some(c.title.clone()),
            _ => None,
        })).unwrap_or_else(|| conflict.to_string())
    }

    fn wait(&mut self, agent: &str, resource: &str) -> Option<&mut Wait> {
        if self.waits.is_empty() {
            return None; // (most of the time: a label is not free)
        }
        let (agent, file) = (self.who(agent), short(resource));
        self.waits.iter_mut().find(|w| w.agent == agent && w.file == file)
    }

    fn got(&mut self, agent: &str, resource: &str) {
        if let Some(w) = self.wait(agent, resource) {
            w.got_it = true;
        }
    }

    fn tasks_done(&self) -> Option<Line> {
        (!self.done.is_empty()).then(|| (Level::Fyi, format!("{} done: {}", plural(self.done.len(), "task"), first(&self.done, 4, ", "))))
    }

    fn api_changes(&self) -> Vec<Line> {
        if self.apis.len() <= 2 {
            let line = |c: &ApiChange| format!("{} changed the public API of {} ({}); State told {} who use{} it", c.by, c.file, c.diff, first(&c.told, 3, ", "), if c.told.len() == 1 { "s" } else { "" });
            return self.apis.iter().map(|c| (Level::Fyi, line(c))).collect();
        }
        let told: BTreeSet<&String> = self.apis.iter().flat_map(|c| &c.told).collect();
        let files: Vec<String> = self.apis.iter().take(3).map(|c| format!("{} by {}", c.file, c.by)).collect();
        let more = if self.apis.len() > 3 { ", …" } else { "" };
        vec![(Level::Fyi, format!("{} public API changes ({}{more}); State told the {} agents that use them", self.apis.len(), files.join(", "), told.len()))]
    }

    fn new_problems(&self) -> Option<Line> {
        // kind -> how many, and their files
        let mut kinds: BTreeMap<&str, (usize, Vec<&str>)> = BTreeMap::new();
        for (kind, file) in &self.problems {
            let (n, files) = kinds.entry(kind).or_default();
            *n += 1;
            if !file.is_empty() && !files.contains(&file.as_str()) {
                files.push(file);
            }
        }
        let part = |(kind, (n, files)): (&&str, &(usize, Vec<&str>))| match files.len() {
            0 => format!("{n} {kind}"),
            1 | 2 => format!("{n} {kind} ({})", files.join(", ")),
            _ => format!("{n} {kind} ({}, …)", files[..2].join(", ")),
        };
        let parts: Vec<String> = kinds.iter().map(part).collect();
        (!parts.is_empty()).then(|| (Level::Fyi, format!("State saw {} between agents and told those involved: {}", plural(self.problems.len(), "new problem"), parts.join("; "))))
    }

    fn lock_waits(&self) -> Option<Line> {
        let line = |w: &Wait| {
            let holder = w.holder.as_ref().map(|h| format!(" (held by {h})")).unwrap_or_default();
            format!("{} for {}{holder}{}", w.agent, w.file, if w.got_it { ", then got it" } else { ", still waiting" })
        };
        let waits: Vec<String> = self.waits.iter().map(line).collect();
        (!waits.is_empty()).then(|| (Level::Fyi, format!("State held back an edit to a locked file {}: {}", plural(waits.len(), "time"), first(&waits, 3, "; "))))
    }

    fn agents_gone(&self) -> Option<Line> {
        (!self.ended.is_empty()).then(|| (Level::Count, format!("{} finished: {}", plural(self.ended.len(), "agent"), first(&self.ended, 4, ", "))))
    }

    fn counts(&self) -> Option<Line> {
        let commits: usize = self.commits.values().sum();
        let mut counts = Vec::new();
        if commits > 0 {
            counts.push(format!("{} by {}", plural(commits, "commit"), plural(self.commits.len(), "agent")));
        }
        if self.started > 0 {
            counts.push(format!("{} started", plural(self.started, "agent")));
        }
        (!counts.is_empty()).then(|| (Level::Count, counts.join("; ")))
    }
}

/// Add a name once.
fn add(names: &mut Vec<String>, name: String) {
    if !names.contains(&name) {
        names.push(name);
    }
}

fn problem_kind(k: &str) -> &'static str {
    match k {
        "dependency" => "breaking change(s)",
        "overlap" => "same file changed on several branches",
        "claim_overlap" => "two locks on one file",
        "broken_dependency" => "task(s) waiting on a cancelled task",
        "claim_violation" => "edit(s) to a locked file",
        "contradiction" => "decisions that disagree",
        _ => "other",
    }
}

/// What this seat has not heard yet, if anything is worth saying, and the seat moved past it.
/// `me` is the operator's own agent id, when the seat belongs to a known session. Without `open`,
/// a folder whose session never looked over the agents gets nothing.
pub fn take(engine: &Engine, key: &str, mode: Mode, me: Option<&str>, open: bool) -> Option<Value> {
    if open {
        open_seat(engine, key);
    }
    let now = now_ms();
    let seat = engine.live.lock().unwrap().seats.get(key).cloned()?;
    let due = match mode {
        Mode::All => true,
        Mode::Due(every) => now - seat.fyi_at >= every,
    };
    let events = engine.history_after(seat.seq, 20_000);
    let last = events.last().map(|e| e.seq).unwrap_or(seat.seq);
    // between two rounds of news only what an agent wrote to the person goes out: nothing else is
    // worth reading the events for at each step
    let wrote = |e: &Arc<Event>| matches!(&e.body, Body::Note { to: Some(to), report: false, .. } if is_operator(to));
    let lines = if due || events.iter().any(wrote) { engine.read(|s| summarize(s, &events, me)) } else { vec![] };
    // (an edge whose copy of the state was taken anew, after a long absence)
    let missed = engine.forgotten() > seat.seq;
    let messages: Vec<String> = lines.iter().filter(|(l, _)| *l == Level::Message).map(|(_, t)| t.clone()).collect();
    let notable = lines.iter().any(|(l, _)| *l == Level::Fyi);
    // an agent writing to the person goes out now, and takes the rest with it
    let speak = (due && notable) || !messages.is_empty();
    let fyi: Vec<String> = if speak { lines.iter().filter(|(l, _)| *l != Level::Message).map(|(_, t)| t.clone()).collect() } else { vec![] };
    {
        let mut live = engine.live.lock().unwrap();
        let st = live.seats.entry(key.to_string()).or_default();
        // the log moves on once its news went out; counts alone wait to ride along with news
        // (unless so much happened that the window is full)
        if speak || events.len() >= 20_000 {
            st.seq = last;
        }
        if speak {
            st.fyi_at = now;
        }
    }
    if !speak {
        return None;
    }
    let mins = ((now - seat.fyi_at) / 60_000).max(1);
    let mut text = vec![format!("[state] For your human: what happened among the other agents (last {mins} min). After your answer to them, add an aside of one to three short lines in their language (\"FYI: …\") with what they would want to know; pass on a message an agent wrote to them as it is. Do it even when they asked for a short answer, unless they said not to. Only report: do not act on it unless they ask, and do not repeat what you already told them.")];
    if !messages.is_empty() {
        text.push("Agents wrote to them:".into());
        text.extend(messages.iter().take(6).map(|l| format!("- {l}")));
        if messages.len() > 6 {
            text.push(format!("- … {} more: state_search with type messages", messages.len() - 6));
        }
    }
    if !fyi.is_empty() {
        text.push("What happened:".into());
        text.extend(fyi.iter().take(8).map(|l| format!("- {l}")));
        if fyi.len() > 8 {
            text.push("- … more: state_digest with period hour".into());
        }
    }
    if missed {
        text.push("This machine was away from the team's State server for a while, and what happened first is not in this list: state_digest has it.".into());
    }
    Some(json!({"text": text.join("\n"), "messages": messages.len(), "fyi": fyi.len(), "version": last}))
}

/// The operator's share of a hook: register it when it looks over the agents, then hand it what
/// its human has not heard yet.
pub fn for_hook(engine: &Engine, agent: &str, hook: &str, tool: &str, cwd: &str) -> String {
    if opens_seat(tool) {
        register(engine, agent, cwd);
    }
    if !matches!(hook, "UserPromptSubmit" | "PostToolUse" | "Notify") {
        return String::new();
    }
    let Some(key) = engine.live.lock().unwrap().operators.get(agent).cloned() else { return String::new() };
    let mode = if hook == "UserPromptSubmit" { Mode::All } else { Mode::Due(every_ms()) };
    take(engine, &key, mode, Some(agent), true).and_then(|v| v["text"].as_str().map(str::to_string)).unwrap_or_default()
}
