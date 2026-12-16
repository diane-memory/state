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
//! itself chose to write to the person (`state_tell` to "human").

use crate::engine::{short, Engine};
use crate::model::{now_ms, Body, Event, Ms, Seq, State};
use crate::reactor::{clip, is_operator};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// The tools a session calls to look over the other agents: one that calls them is the human's
/// assistant. Only these two: `state up` gives every Claude Code and Codex session the operator
/// server, so a worker may well call `state_file` or `state_agent` to read, and must not start
/// getting news meant for a person.
pub const SEAT_TOOLS: &[&str] = &["state_attention", "state_watch"];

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
    std::env::var("STATE_FEED_MIN").ok().and_then(|v| v.parse::<f64>().ok()).map(|m| (m * 60_000.0) as Ms).unwrap_or(10 * 60_000)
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

/// What happened in `events`, as lines for a person, most telling first. `me` is the operator's
/// own session: what it did itself it knows.
pub fn summarize(s: &State, events: &[Arc<Event>], me: Option<&str>) -> Vec<(Level, String)> {
    let who = |a: &str| s.agent_label(a);
    let mine = |a: &str| me == Some(a) || is_operator(a);
    let worker = |a: &str| !mine(a) && s.agents.get(a).map(|x| !x.is_subagent()).unwrap_or(true);
    let mut out: Vec<(Level, String)> = Vec::new();
    // who State told about an API change: the notices that name its file, after it
    let told_about = |res: &str, after: Seq| -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for e in events.iter().filter(|e| e.seq >= after) {
            if let Body::Notified { n } = &e.body {
                if n.kind == "contract_changed" && n.refs.first().map(|r| r == res).unwrap_or(false) {
                    let l = who(&n.agent);
                    if !v.contains(&l) {
                        v.push(l);
                    }
                }
            }
        }
        v
    };
    let mut done: Vec<String> = Vec::new();
    let mut ended: Vec<String> = Vec::new();
    let mut started = 0usize;
    let mut commits: BTreeMap<String, usize> = BTreeMap::new();
    // (agent, resource) -> (holder, got it afterwards)
    let mut waits: Vec<((String, String), (Option<String>, bool))> = Vec::new();
    let mut opened: HashMap<String, String> = HashMap::new();
    // problems State saw between agents: (kind, first file)
    let mut problems: Vec<(String, String)> = Vec::new();
    // API changes others use: (author, file, what changed, who State told)
    let mut apis: Vec<(String, String, String, Vec<String>)> = Vec::new();
    let holder_of = |claim: &str| -> Option<String> {
        s.claims.get(claim).map(|c| c.agent.clone()).or_else(|| events.iter().find_map(|e| match &e.body {
            Body::ClaimAcquired { claim: c } if c.id == claim => Some(c.agent.clone()),
            Body::ClaimReleased { id, by, .. } if id == claim && by != "system" => Some(by.clone()),
            _ => None,
        }))
    };
    for e in events {
        match &e.body {
            Body::TaskChanged { id, status: Some(st), by, assignee, note } => {
                let title = s.tasks.get(id).map(|t| t.title.clone()).unwrap_or_else(|| id.clone());
                let a = assignee.clone().or_else(|| s.tasks.get(id).and_then(|t| t.assignee.clone())).unwrap_or_else(|| by.clone());
                if mine(by) {
                    continue;
                }
                match st.as_str() {
                    "done" => done.push(format!("\"{}\" ({})", clip(&title, 60), who(&a))),
                    "blocked" => out.push((Level::Fyi, format!("Task \"{}\" is blocked{}", clip(&title, 80), note.as_deref().filter(|n| !n.is_empty()).map(|n| format!(": {}", clip(n, 100))).unwrap_or_default()))),
                    "cancelled" => out.push((Level::Fyi, format!("{} cancelled task \"{}\"", who(by), clip(&title, 80)))),
                    _ => {}
                }
            }
            Body::AgentSeen { agent, .. } if worker(agent) && s.agents.get(agent).map(|a| a.first_seen >= e.ts - 1000).unwrap_or(false) => started += 1,
            Body::AgentState { agent, status } if status == "ended" && worker(agent) => {
                let l = who(agent);
                if !ended.contains(&l) {
                    ended.push(l);
                }
            }
            Body::Commit { commit } => {
                let a = commit.agent.clone().unwrap_or_else(|| commit.author.clone());
                if !mine(&a) {
                    *commits.entry(a).or_default() += 1;
                }
            }
            Body::ContractChanged { agent, resource, removed, added, .. } => {
                // an API change matters here when someone else depends on it
                let t = told_about(resource, e.seq);
                if !t.is_empty() && agent.as_deref().map(|a| !mine(a)).unwrap_or(true) {
                    apis.push((agent.as_deref().map(who).unwrap_or("someone".into()), short(resource), clip(&crate::reactor::summarize_diff(removed, added), 90), t));
                }
            }
            Body::ClaimBlocked { agent, claim, resource } if !mine(agent) => {
                let k = (who(agent), short(resource));
                if !waits.iter().any(|(x, _)| *x == k) {
                    waits.push((k, (holder_of(claim).map(|h| who(&h)), false)));
                }
            }
            Body::ClaimAcquired { claim } => {
                let k = (who(&claim.agent), short(&claim.resource));
                if let Some((_, w)) = waits.iter_mut().find(|(x, _)| *x == k) {
                    w.1 = true;
                }
            }
            Body::Touched { agent, resource, action, .. } if action != "read" => {
                let k = (who(agent), short(resource));
                if let Some((_, w)) = waits.iter_mut().find(|(x, _)| *x == k) {
                    w.1 = true;
                }
            }
            Body::ConflictOpened { conflict } => {
                opened.insert(conflict.id.clone(), conflict.title.clone());
                problems.push((conflict.kind.clone(), conflict.resources.first().map(|r| short(r)).unwrap_or_default()));
            }
            Body::ConflictResolved { id, by, note } => {
                if is_operator(by) {
                    continue;
                }
                let title = s.conflicts.get(id).map(|c| c.title.clone()).or_else(|| opened.get(id).cloned()).unwrap_or_else(|| id.clone());
                let how = if by == "system" || by == "state" { String::new() } else { format!(" by {}", who(by)) };
                out.push((Level::Fyi, format!("Settled between the agents: {}{how}{}", clip(&title, 110), if note.is_empty() { String::new() } else { format!(" ({})", clip(note, 90)) })));
            }
            Body::DecisionRecorded { decision } if !mine(&decision.by) => out.push((Level::Fyi, format!("{} decided: {}", who(&decision.by), clip(&decision.title, 110)))),
            Body::Wake { agent, phase, text, detail, .. } if phase == "finished" => out.push((Level::Fyi, format!("{} reported after waking up{}: {}", who(agent), if detail.is_empty() { String::new() } else { format!(" ({detail})") }, clip(text, 200)))),
            Body::Wake { agent, phase, detail, .. } if phase == "failed" => out.push((Level::Fyi, format!("Waking {} failed{}", who(agent), if detail.is_empty() { String::new() } else { format!(": {detail}") }))),
            Body::AgentControl { agent, paused, by, reason } if !is_operator(by) => out.push((Level::Fyi, format!("{} {} {}{}", who(by), if *paused { "paused" } else { "resumed" }, who(agent), if reason.is_empty() { String::new() } else { format!(": {}", clip(reason, 90)) }))),
            Body::Note { from, to: Some(to), text } if is_operator(to) && !is_operator(from) => out.push((Level::Message, format!("{} writes to you: {}", who(from), clip(text, 240)))),
            _ => {}
        }
    }
    if !done.is_empty() {
        let n = done.len();
        let more = if n > 4 { format!(" and {} more", n - 4) } else { String::new() };
        done.truncate(4);
        out.insert(0, (Level::Fyi, format!("{n} task{} done: {}{more}", if n == 1 { "" } else { "s" }, done.join(", "))));
    }
    if apis.len() <= 2 {
        for (by, file, diff, t) in &apis {
            out.push((Level::Fyi, format!("{by} changed the public API of {file} ({diff}); State told {} who use{} it", few(t), if t.len() == 1 { "s" } else { "" })));
        }
    } else {
        let mut told: Vec<String> = Vec::new();
        for (_, _, _, t) in &apis {
            for x in t {
                if !told.contains(x) {
                    told.push(x.clone());
                }
            }
        }
        let files: Vec<String> = apis.iter().take(3).map(|(by, f, _, _)| format!("{f} by {by}")).collect();
        out.push((Level::Fyi, format!("{} public API changes ({}{}); State told the {} agents that use them", apis.len(), files.join(", "), if apis.len() > 3 { ", …" } else { "" }, told.len())));
    }
    if !problems.is_empty() {
        let mut kinds: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (k, f) in &problems {
            let v = kinds.entry(problem_kind(k)).or_default();
            if !f.is_empty() && !v.contains(&f.as_str()) {
                v.push(f);
            }
        }
        let parts: Vec<String> = kinds.iter().map(|(k, files)| {
            let n = problems.iter().filter(|(x, _)| problem_kind(x) == *k).count();
            let shown: Vec<&str> = files.iter().take(2).copied().collect();
            format!("{n} {k}{}", if shown.is_empty() { String::new() } else { format!(" ({}{})", shown.join(", "), if files.len() > 2 { ", …" } else { "" }) })
        }).collect();
        out.push((Level::Fyi, format!("State saw {} new problem{} between agents and told those involved: {}", problems.len(), if problems.len() == 1 { "" } else { "s" }, parts.join("; "))));
    }
    let waited: Vec<String> = waits.iter().map(|((a, r), (h, got))| format!("{a} for {r}{}{}", h.as_ref().map(|h| format!(" (held by {h})")).unwrap_or_default(), if *got { ", then got it" } else { ", still waiting" })).collect();
    if !waited.is_empty() {
        let n = waited.len();
        let mut w = waited;
        let more = if n > 3 { format!(" and {} more", n - 3) } else { String::new() };
        w.truncate(3);
        out.push((Level::Fyi, format!("State held back an edit to a locked file {n} time{}: {}{more}", if n == 1 { "" } else { "s" }, w.join("; "))));
    }
    if !ended.is_empty() {
        let n = ended.len();
        let more = if n > 4 { format!(" and {} more", n - 4) } else { String::new() };
        ended.truncate(4);
        out.push((Level::Count, format!("{n} agent{} finished: {}{more}", if n == 1 { "" } else { "s" }, ended.join(", "))));
    }
    let total: usize = commits.values().sum();
    if total > 0 || started > 0 {
        let mut bits = Vec::new();
        if total > 0 {
            bits.push(format!("{total} commit{} by {} agent{}", if total == 1 { "" } else { "s" }, commits.len(), if commits.len() == 1 { "" } else { "s" }));
        }
        if started > 0 {
            bits.push(format!("{started} agent{} started", if started == 1 { "" } else { "s" }));
        }
        out.push((Level::Count, bits.join("; ")));
    }
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    out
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

fn few(names: &[String]) -> String {
    match names.len() {
        0 => "nobody".into(),
        1..=3 => names.join(", "),
        n => format!("{} and {} more", names[..3].join(", "), n - 3),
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
    let lines = engine.read(|s| summarize(s, &events, me));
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
