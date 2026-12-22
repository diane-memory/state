//! What a session hears when it starts, and what `state_overview` answers: the smallest picture of the
//! shared environment an agent needs.

use crate::delivery::deliver_within;
use crate::engine::Engine;
use crate::model::*;
use crate::reactor::because_to;
use crate::words::{name, quote_to};

/// Agents and locks that state_overview lists.
pub const OVERVIEW_ROWS: usize = 16;

const BRIEFING_MAX: usize = 6_000;

/// Session-start briefing: the smallest picture of the shared environment an agent needs.
pub fn briefing(engine: &Engine, agent: &str, met: Option<&Agent>) -> String {
    let body = briefing_for(engine, agent, met, 8, BRIEFING_MAX);
    let pending = deliver_within(engine, agent, 5, 3_500, None);
    if pending.is_empty() {
        body
    } else {
        format!("{body}\n{pending}")
    }
}

/// The briefing without delivering anything (safe for anyone to read).
#[cfg(test)]
pub fn briefing_text(engine: &Engine, agent: &str) -> String {
    briefing_sized(engine, agent, 8, BRIEFING_MAX)
}

/// The briefing with room for `rows` agents and locks, cut to `max` bytes (state_overview asks
/// for more than the session-start briefing gets).
pub fn briefing_sized(engine: &Engine, agent: &str, rows: usize, max: usize) -> String {
    briefing_for(engine, agent, None, rows, max)
}

fn briefing_for(engine: &Engine, agent: &str, met: Option<&Agent>, rows: usize, max: usize) -> String {
    let now = now_ms();
    let cut_off = engine.cut_off();
    engine.read(|st| {
        let me = st.agents.get(agent).or(met);
        let repo = me.and_then(|a| a.repo.clone());
        // a workspace can hold several repositories: the agent gets its own and what is shared,
        // and only a count of the rest (all of it is the rest to an agent outside any repository).
        // The human gets everything.
        let here = |resources: &[String], agents: &[&String]| me.is_none() || st.concerns(repo.as_deref().unwrap_or(""), resources, agents.iter().copied());
        let mut elsewhere: Vec<String> = Vec::new();
        let mut left_out = |n: usize, one: &str| {
            if n > 0 {
                elsewhere.push(format!("{n} {one}{}", if n == 1 { "" } else { "s" }));
            }
        };
        let alone = !st.active_agents().any(|a| a.id != agent && !st.same_family(&a.id, agent));
        let company = if alone { "No other agent works now; those that come later find what you leave through the state_* tools" } else { "Other agents work in parallel; coordinate through the state_* tools" };
        let mut out = vec![format!("[state] Shared workspace v{} — you are {} ({agent}). {company} (MCP server \"state\"). Leave what others need: a choice others should follow → state_decide (one line why); a durable fact about the code → state_remember; what you are about to change → state_intend; something git cannot merge (a migration number, a lockfile, a generated file, a shared database) → state_claim first. Code files need no lock: pull before you push.", st.version, met.filter(|_| !st.agents.contains_key(agent)).map(|m| m.name.clone()).unwrap_or_else(|| st.agent_label(agent)))];
        out.extend(cut_off);
        // (each line gives its share of the room: one long title or name must not push out the rest)
        const SHARE: usize = 160;
        // a decision or a note that names files is about those files, whoever wrote it
        let (mut decisions, other): (Vec<&Decision>, Vec<&Decision>) = st.decisions.values().filter(|d| d.status == "active").partition(|d| if d.scope.is_empty() { here(&[], &[&d.by]) } else { here(&d.scope, &[]) });
        left_out(other.len(), "decision");
        decisions.sort_by_key(|d| std::cmp::Reverse(d.created));
        // what the human decided comes before anything another agent wrote
        let (theirs, decisions): (Vec<&Decision>, Vec<&Decision>) = decisions.into_iter().partition(|d| crate::reactor::is_operator(&d.by));
        if !theirs.is_empty() {
            let lines = crate::replies::rows(theirs.iter().map(|d| format!("- {} {}", d.id, quote_to(&d.title, SHARE))).collect(), 8);
            out.push(format!("Your human decided:\n{}", lines.join("\n")));
        }
        if let Some(last) = me.filter(|a| !a.is_subagent()).and_then(|me| crate::handover::from_the_last(st, me, now)) {
            out.push(last);
        }
        // with many agents the briefing names the few that matter to this one (same folder or
        // branch, the files it said it will work on) and counts the rest: it must stay short
        let mine: Vec<String> = me.and_then(|a| a.intention.as_ref()).map(|i| i.resources.clone()).unwrap_or_default();
        let (wt, branch) = (me.and_then(|a| a.worktree.clone()), me.and_then(|a| a.branch.clone()));
        let (others, other): (Vec<&Agent>, Vec<&Agent>) = st.active_agents().filter(|a| a.id != agent && !st.same_family(&a.id, agent)).partition(|a| me.is_none() || a.repo == repo);
        left_out(other.len(), "agent");
        let mut others: Vec<(u8, Ms, String)> = others
            .into_iter()
            .map(|a| {
                let near = a.intention.as_ref().map(|i| i.resources.iter().any(|r| mine.contains(r))).unwrap_or(false);
                let rank = if wt.is_some() && a.worktree == wt { 0 } else if near { 1 } else if branch.is_some() && a.branch == branch { 2 } else { 3 };
                let what = a.intention.as_ref().map(|i| format!(": {}", quote_to(&i.text, 100))).unwrap_or_default();
                let quiet = if a.last_seen < now - 5 * 60_000 { format!(", last step {}", crate::handover::ago(now - a.last_seen)) } else { String::new() };
                (rank, a.last_seen, format!("- {} [{}{}]{}{}", st.agent_label(&a.id), a.status, quiet, a.branch.as_ref().map(|b| format!(" on {}", name(b, 100))).unwrap_or_default(), what))
            })
            .collect();
        others.sort_by_key(|(rank, seen, _)| (*rank, std::cmp::Reverse(*seen)));
        if !others.is_empty() {
            // (of more than fit, those who share nothing with it only show what is going on)
            let n = others.len();
            let near = others.iter().filter(|x| x.0 < 3).count();
            let shown = if n > rows && rows < OVERVIEW_ROWS { near.clamp(3, rows) } else { rows };
            let mut lines: Vec<String> = others.into_iter().take(shown).map(|x| x.2).collect();
            if n > shown {
                lines.push(format!("- … and {} more agents ({})", n - shown, if rows < OVERVIEW_ROWS { "state_overview lists more" } else { "the dashboard lists them all" }));
            }
            out.push(format!("Agents ({n}):\n{}", lines.join("\n")));
        }
        // news may have come before this session did: the state of its own branch is always current
        if let Some(w) = wt.as_ref().and_then(|w| st.worktrees.get(w)).filter(|w| w.trial.as_ref().map(|t| !t.files.is_empty()).unwrap_or(false)) {
            out.push(crate::reactor::diverged(w));
        }
        let mut claims: Vec<(bool, String)> = st.claims.values().filter(|c| c.agent != agent && !st.same_family(&c.agent, agent))
            // what is not a file (a database, a staging slot) is shared by every repository
            .filter(|c| !c.resource.starts_with("file:") || here(std::slice::from_ref(&c.resource), &[]))
            .map(|c| (!mine.contains(&c.resource), format!("- {} {} by {}{}", crate::engine::short_to(&c.resource, SHARE), c.mode, st.agent_label(&c.agent), because_to(&c.reason, SHARE)))).collect();
        claims.sort();
        if !claims.is_empty() {
            let n = claims.len();
            let mut lines: Vec<String> = claims.into_iter().take(rows).map(|x| x.1).collect();
            if n > rows {
                lines.push(format!("- … and {} more (an edit to a locked file is refused with who holds it)", n - rows));
            }
            out.push(format!("Claimed ({n}):\n{}", lines.join("\n")));
        }
        let (mut open, other): (Vec<&Conflict>, Vec<&Conflict>) = st.conflicts.values().filter(|c| c.status == "open").partition(|c| here(&c.resources, &c.agents.iter().collect::<Vec<_>>()));
        left_out(other.len(), "open conflict");
        open.sort_by_key(|c| (!c.agents.iter().any(|a| a == agent), std::cmp::Reverse(c.created)));
        let titles: Vec<&str> = open.iter().map(|c| c.title.as_str()).collect();
        let causes: Vec<String> = crate::replies::by_cause(&titles).into_iter().map(|(at, text)| format!("- {} {text}", open[at[0]].id)).collect();
        if !causes.is_empty() {
            out.push(format!("Open conflicts:\n{}", crate::replies::rows(causes, 5).join("\n")));
        }
        let (tasks, other): (Vec<&Task>, Vec<&Task>) = st.tasks.values().filter(|t| t.status == "open" || t.status == "claimed" || t.status == "blocked").partition(|t| t.assignee.as_deref() == Some(agent) || here(&t.resources, &t.assignee.iter().chain([&t.created_by]).collect::<Vec<_>>()));
        left_out(other.len(), "task");
        let tasks = crate::replies::rows(tasks.iter().map(|t| format!("- {} [{}] {}{}", t.id, t.status, quote_to(&t.title, SHARE), t.assignee.as_ref().map(|a| format!(" → {}", st.agent_label(a))).unwrap_or_default())).collect(), 8);
        if !tasks.is_empty() {
            out.push(format!("Tasks:\n{}", tasks.join("\n")));
        }
        let ds = crate::replies::rows(decisions.iter().map(|d| format!("- {} {} by {}", d.id, quote_to(&d.title, SHARE), st.agent_label(&d.by))).collect(), 6);
        if !ds.is_empty() {
            out.push(format!("Decisions of agents:\n{}", ds.join("\n")));
        }
        let (mut mems, other): (Vec<&Memory>, Vec<&Memory>) = st.memories.values().filter(|m| m.live()).partition(|m| {
            let files: Vec<String> = m.anchors.iter().map(|a| a.resource.clone()).collect();
            if files.is_empty() { here(&[], &m.provenance.iter().collect::<Vec<_>>()) } else { here(&files, &[]) }
        });
        left_out(other.len(), "note");
        mems.sort_by(|a, b| crate::memory::prior(b, now).partial_cmp(&crate::memory::prior(a, now)).unwrap_or(std::cmp::Ordering::Equal));
        let ms = crate::replies::rows(mems.iter().map(|m| format!("- {} {}{}", m.id, quote_to(&m.title, SHARE), if m.status == "stale" { " (STALE: verify)" } else { "" })).collect(), 6);
        if !ms.is_empty() {
            out.push(format!("Knowledge:\n{}", ms.join("\n")));
        }
        if !elsewhere.is_empty() {
            out.push(format!("Other repositories in this workspace: {} (state_recall finds their decisions and notes).", elsewhere.join(", ")));
        }
        // Claude Code moves hook context over 10,000 characters to a file and shows the agent a
        // preview, so the briefing (and the news delivered with it) must stay well under that
        fit(out.join("\n"), max)
    })
}

/// Cut text to at most `max` bytes at a line boundary, saying where the rest is.
fn fit(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = text[..end].rfind('\n').unwrap_or(0);
    format!("{}\n… (cut to fit; state_overview has the rest)", &text[..cut])
}

#[cfg(test)]
mod fit_tests {
    #[test]
    fn a_briefing_is_cut_between_characters() {
        let text = "Перенести корзину на новую схему\n- задача 日本 🚀\n".repeat(6);
        for max in 0..text.len() + 2 {
            let cut = super::fit(text.clone(), max);
            assert!(cut == text || text.starts_with(cut.split("\n… (cut").next().unwrap()), "{max}");
        }
    }
}
