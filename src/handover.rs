//! What the last session in a folder leaves to the next one, and what a subagent needs to start.
//! Facts State already has (who worked here, on what, how far it got), in a few lines: a session
//! that is told to "go on" otherwise starts from nothing, or does over what is half done.

use crate::engine::{short_to, Engine};
use crate::model::*;
use crate::words::{name, quote_to};

/// A session that ended longer ago says little about what to do next, unless it left work behind.
const RECENT: Ms = 24 * 3_600_000;
const OLD: Ms = 7 * 24 * 3_600_000;

/// A goal shorter than this may be no more than "continue the work in this repository".
const SAYS_LITTLE: usize = 50;

/// How much of a human's prompt is kept beyond the goal.
const WORDS: usize = 700;

/// The human's own words, when the one-line goal does not hold them all: the job is often one line
/// and what matters about it is in the next three. Kept on this machine only: a workspace shared
/// through the cloud gets the goal and nothing more.
pub fn asked(engine: &Engine, agent: &str, lines: &[&str], goal: &str) -> Option<Body> {
    let text = lines.join("\n");
    if engine.remote || engine.follower.lock().unwrap().is_some() || text.chars().count() < 30 || goal.contains(text.as_str()) {
        return None;
    }
    let text = crate::reactor::clip(&crate::secrets::redact(&text), WORDS);
    Some(Body::Asked { agent: agent.to_string(), text })
}

pub fn ago(ms: Ms) -> String {
    match ms / 60_000 {
        ..=0 => "just now".into(),
        m if m < 120 => format!("{m} min ago"),
        m if m < 48 * 60 => format!("{} h ago", m / 60),
        m => format!("{} days ago", m / (24 * 60)),
    }
}

/// `a, b, c and 4 more`
fn some(list: &[String], n: usize) -> String {
    let more = if list.len() > n { format!(" and {} more", list.len() - n) } else { String::new() };
    format!("{}{more}", list[..list.len().min(n)].join(", "))
}

/// The last session in `me`'s folder that is over, and what it left: its human's words, its plan,
/// its task, its files not committed. At most about 3 KB, usually a few hundred
/// bytes. None when there was none lately, or nothing is left of it.
pub fn from_the_last(st: &State, me: &Agent, now: Ms) -> Option<String> {
    let same_place = |a: &Agent| if me.worktree.is_some() { a.worktree == me.worktree } else { a.cwd == me.cwd };
    // (a session that goes on after a pause or a compaction knows what it was doing)
    let began = me.intention.as_ref().map(|i| i.ts).unwrap_or(0);
    let mut before: Vec<&Agent> = st.agents.values().filter(|a| a.id != me.id && !a.is_subagent() && a.status == "ended" && same_place(a) && a.last_seen > began.max(now - OLD) && a.intention.is_some()).collect();
    before.sort_by_key(|a| std::cmp::Reverse((a.last_seen, a.first_seen)));
    // one that only looked around is not the one to follow (a lead may leave the edits to its subagents)
    let worked = |a: &&&Agent| {
        let its = |id: &str| st.same_family(id, &a.id);
        st.agents.values().any(|x| x.writes > 0 && its(&x.id)) || a.intention.as_ref().map(|i| !i.plan.is_empty()).unwrap_or(false) || st.tasks.values().any(|t| t.left_by.as_deref().map(its).unwrap_or(false)) || st.commits.iter().any(|c| c.agent.as_deref().map(its).unwrap_or(false))
    };
    let last = *before.iter().find(worked).or(before.first())?;
    let theirs = |id: &str| st.same_family(id, &last.id);
    let mut left = Vec::new();
    let mut plan = String::new();
    if let Some(i) = &last.intention {
        let todo: Vec<String> = i.plan.iter().filter(|p| p.status != "completed").map(|p| quote_to(&p.text, 100)).collect();
        if !todo.is_empty() {
            plan = format!("- its plan: {} of {} steps done, left: {}", i.plan.len() - todo.len(), i.plan.len(), some(&todo, 5));
        }
    }
    for t in st.tasks.values().filter(|t| (t.status == "open" || t.status == "blocked") && t.left_by.as_deref().map(theirs).unwrap_or(false)).take(2) {
        let detail = if t.detail.is_empty() { String::new() } else { format!(": {}", quote_to(&t.detail, 200)) };
        let note = t.notes.iter().rev().find(|n| !n.is_states()).map(|n| format!(" Last note: {}", quote_to(&n.text, 300))).unwrap_or_default();
        left.push(format!("- task {} {} is {} again{detail}.{note}", t.id, quote_to(&t.title, 160), t.status));
    }
    // uncommitted files: all of them when nobody else works in the folder, else the ones it edited
    if let Some(w) = me.worktree.as_ref().and_then(|w| st.worktrees.get(w)) {
        let shared = st.active_agents().any(|a| a.id != me.id && !st.same_family(&a.id, &me.id) && same_place(a));
        let edited = |path: &str| st.touches.get(&crate::index::file_res(&w.repo, path)).map(|t| t.iter().any(|(a, t)| t.last_write > 0 && theirs(a))).unwrap_or(false);
        let files: Vec<String> = w.dirty.iter().filter(|d| !shared || edited(&d.path)).map(|d| name(&d.path, 160)).collect();
        if !files.is_empty() {
            left.push(format!("- not committed: {}", some(&files, 8)));
        }
    }
    if left.is_empty() && plan.is_empty() && last.last_seen < now - RECENT {
        return None;
    }
    let mut out = vec![format!("Before you, {} worked in this folder; it ended {}.", st.agent_label(&last.id), ago(now - last.last_seen))];
    let goal = last.intention.as_ref().map(|i| i.text.clone()).unwrap_or_default();
    if !goal.is_empty() {
        out.push(format!("- it was on: {}", quote_to(&goal, 240)));
    }
    // (the first is the job, the later ones are changes to it)
    let words = |a: &Agent| a.asked.iter().enumerate().map(|(i, t)| quote_to(t, if i == 0 { WORDS } else { 200 })).collect::<Vec<_>>().join(", then: ");
    if !last.asked.is_empty() {
        out.push(format!("- its human asked: {}", words(last)));
    } else if let Some(a) = before.iter().find(|a| a.last_seen <= last.last_seen && !a.asked.is_empty()) {
        // told only to "go on", it went on with what an earlier session was asked: without those
        // words the third session undoes what the human wanted as a mistake
        out.push(format!("- the human asked this of {} {}, and has said nothing different here since: {}", st.agent_label(&a.id), ago(now - a.last_seen), words(a)));
    } else if last.intention.as_ref().is_some_and(|i| i.source == "prompt" && i.text.chars().count() < SAYS_LITTLE) {
        // the same where the job was one line, which the goal holds alone. ("Continue the work in this
        // repository" says nothing; whether a prompt does is not for State to tell, but it is short)
        let earlier = before.iter().filter(|a| a.last_seen <= last.last_seen && a.last_seen >= now - RECENT && worked(a)).filter_map(|a| Some((a, &a.intention.as_ref()?.text)));
        out.extend(earlier.into_iter().find(|(_, job)| job.chars().count() >= SAYS_LITTLE).map(|(a, job)| format!("- before it, {} was on ({}): {}", st.agent_label(&a.id), ago(now - a.last_seen), quote_to(job, 240))));
    }
    if !plan.is_empty() {
        out.push(plan);
    }
    out.extend(left);
    let commits: Vec<&CommitRec> = st.commits.iter().filter(|c| c.agent.as_deref().map(theirs).unwrap_or(false)).collect();
    if let Some(c) = commits.iter().max_by_key(|c| c.ts).filter(|c| !c.subject.is_empty()) {
        out.push(format!("- it made {} commit{}, the last: {}", commits.len(), if commits.len() == 1 { "" } else { "s" }, quote_to(&c.subject, 120)));
    }
    Some(out.join("\n"))
}

/// What a subagent hears when it starts: its lead knows the task, but often not what the others
/// decided or hold. Short, since a session may start many.
pub fn for_a_subagent(engine: &Engine, id: &str, met: Option<&Agent>) -> String {
    const ROWS: usize = 5;
    let (text, alone) = engine.read(|st| {
        let Some(me) = st.agents.get(id).or(met) else { return (String::new(), false) };
        let here = |resources: &[String], agents: &[&String]| st.concerns(me.repo.as_deref().unwrap_or(""), resources, agents.iter().copied());
        let mut parts = Vec::new();
        let mut section = |title: &str, lines: Vec<String>| {
            if !lines.is_empty() {
                let more = if lines.len() > ROWS { format!("\n- … and {} more (state_overview)", lines.len() - ROWS) } else { String::new() };
                parts.push(format!("{title}:\n{}{more}", lines[..lines.len().min(ROWS)].join("\n")));
            }
        };
        let mut decisions: Vec<&Decision> = st.decisions.values().filter(|d| d.status == "active" && if d.scope.is_empty() { here(&[], &[&d.by]) } else { here(&d.scope, &[]) }).collect();
        decisions.sort_by_key(|d| (!crate::reactor::is_operator(&d.by), std::cmp::Reverse(d.created)));
        section("Decisions in force", decisions.iter().map(|d| format!("- {} {} by {}", d.id, quote_to(&d.title, 160), if crate::reactor::is_operator(&d.by) { "your human".to_string() } else { st.agent_label(&d.by) })).collect());
        let mut others: Vec<&Agent> = st.active_agents().filter(|a| a.status == "active" && !a.is_subagent() && !st.same_family(&a.id, id) && a.repo == me.repo).collect();
        others.sort_by_key(|a| (a.worktree != me.worktree, std::cmp::Reverse(a.last_seen)));
        section("Other sessions at work", others.iter().map(|a| format!("- {}{}{}", st.agent_label(&a.id), if a.worktree.is_some() && a.worktree == me.worktree { " in this same folder" } else { "" }, a.intention.as_ref().filter(|i| !i.text.is_empty()).map(|i| format!(": {}", quote_to(&i.text, 100))).unwrap_or_default())).collect());
        section("Locked by others", st.claims.values().filter(|c| !st.same_family(&c.agent, id) && (!c.resource.starts_with("file:") || here(std::slice::from_ref(&c.resource), &[]))).map(|c| format!("- {} by {}", short_to(&c.resource, 160), st.agent_label(&c.agent))).collect());
        if parts.is_empty() {
            return (String::new(), others.is_empty());
        }
        (format!("[state] You are {}. Several agents share this project through the state_* tools.\n{}", if st.agents.contains_key(id) { st.agent_label(id) } else { me.name.clone() }, parts.join("\n")), others.is_empty())
    });
    // (its lead may wait for it all the while others come)
    crate::company::briefed(engine, id, alone);
    text
}
