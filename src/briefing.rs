//! What a session hears when it starts, and what `state_overview` answers: the smallest picture of the
//! shared environment an agent needs.

use crate::delivery::deliver_within;
use crate::engine::{short_to, Engine};
use crate::model::*;
use crate::reactor::{because_to, is_operator};
use crate::replies::{by_cause, plural, rows};
use crate::words::{name, quote_to};
use std::cmp::Reverse;

/// Agents and locks that state_overview lists.
pub const OVERVIEW_ROWS: usize = 16;

const BRIEFING_MAX: usize = 6_000;

/// Session-start briefing: the smallest picture of the shared environment an agent needs.
pub fn briefing(engine: &Engine, agent: &str, met: Option<&Agent>) -> String {
    let (body, alone) = briefing_for(engine, agent, met, 8, BRIEFING_MAX);
    crate::company::briefed(engine, agent, alone);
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
    briefing_for(engine, agent, None, rows, max).0
}

/// The text, and whether it says that nobody else works there.
fn briefing_for(engine: &Engine, agent: &str, met: Option<&Agent>, rows: usize, max: usize) -> (String, bool) {
    let cut_off = engine.cut_off();
    engine.read(|s| {
        let me = s.agents.get(agent).or(met);
        // (while the team is out of reach, who works there is not known)
        let alone = cut_off.is_none() && me.is_some_and(|me| crate::company::others(s, me).next().is_none());
        let waiting = me.and_then(|me| crate::builton::waiting(s, now_ms(), me));
        let mut p = Picture { s, agent, me, alone, idle: waiting.is_none(), rows, now: now_ms(), parts: vec![], elsewhere: vec![] };
        p.who_you_are();
        p.parts.extend(cut_off);
        // what the human decided comes before anything another agent wrote
        let (humans, agents) = p.decisions();
        p.section("Your human decided", humans);
        p.parts.extend(me.filter(|a| !a.is_subagent()).and_then(|me| crate::handover::from_the_last(s, me, p.now)));
        p.others();
        p.finished();
        p.parts.extend(waiting);
        // news may have come before this session did: the state of its own branch is always current
        let mine = me.and_then(|a| s.worktrees.get(a.worktree.as_ref()?));
        p.parts.extend(mine.filter(|w| w.trial.as_ref().is_some_and(|t| !t.files.is_empty())).map(crate::reactor::diverged));
        p.claims();
        p.conflicts();
        p.tasks();
        p.section("Decisions of agents", agents);
        p.notes();
        if !p.elsewhere.is_empty() {
            p.parts.push(format!("Other repositories in this workspace: {} (state_recall finds their decisions and notes).", p.elsewhere.join(", ")));
        }
        // Claude Code moves hook context over 10,000 characters to a file and shows the agent a
        // preview, so the briefing (and the news delivered with it) must stay well under that
        (fit(p.parts.join("\n"), max), alone)
    })
}

/// The share of the room one title or name may take: a long one must not push out the rest.
const SHARE: usize = 160;

/// What one agent (None: the human) is shown of the state.
struct Picture<'a> {
    s: &'a State,
    agent: &'a str,
    me: Option<&'a Agent>,
    /// nobody else works where it does
    alone: bool,
    /// and nothing of others' waits to be merged there
    idle: bool,
    /// how many agents and locks are listed
    rows: usize,
    now: Ms,
    parts: Vec<String>,
    /// what belongs to other repositories, counted
    elsewhere: Vec<String>,
}

impl<'a> Picture<'a> {
    /// A workspace can hold several repositories: an agent gets its own and what is shared, and only a
    /// count of the rest (all of it is the rest to an agent outside any repository). The human gets
    /// everything.
    fn is_here(&self, resources: &[String], agents: &[&String]) -> bool {
        self.me.is_none_or(|me| self.s.concerns(me.repo.as_deref().unwrap_or(""), resources, agents.iter().copied()))
    }

    /// Of `all`, what is here; the rest is counted as so many of `one`.
    fn ours<T>(&mut self, one: &str, all: impl Iterator<Item = &'a T>, here: impl Fn(&Self, &T) -> bool) -> Vec<&'a T> {
        let (ours, rest): (Vec<&T>, Vec<&T>) = all.partition(|x| here(self, x));
        if !rest.is_empty() {
            self.elsewhere.push(plural(rest.len(), one));
        }
        ours
    }

    fn is_other(&self, id: &str) -> bool {
        id != self.agent && !self.s.same_family(id, self.agent)
    }

    /// The files this agent said it will work on.
    fn my_files(&self) -> &'a [String] {
        self.me.and_then(|a| a.intention.as_ref()).map(|i| i.resources.as_slice()).unwrap_or_default()
    }

    fn section(&mut self, title: &str, lines: Vec<String>) {
        if !lines.is_empty() {
            self.parts.push(format!("{title}:\n{}", lines.join("\n")));
        }
    }

    fn who_you_are(&mut self) {
        let name = self.me.filter(|_| !self.s.agents.contains_key(self.agent)).map(|m| m.name.clone()).unwrap_or_else(|| self.s.agent_label(self.agent));
        let how = if self.alone {
            let place = if self.me.is_some_and(|me| me.repo.is_some()) { "in this repository" } else { "here" };
            format!("No other agent works {place} now: {}, and you will hear when that changes. For later sessions leave what the code does not show (MCP server \"state\"): a choice to follow → state_decide (one line why); a durable fact → state_remember. Lock only what other repositories use too (a database, a staging slot) → state_claim.", if self.idle { "nothing to sync or announce" } else { "nobody to announce to" })
        } else {
            "Other agents work in parallel; coordinate through the state_* tools (MCP server \"state\"). Leave what others need: a choice others should follow → state_decide (one line why); a durable fact about the code → state_remember; what you are about to change → state_intend; something git cannot merge (a migration number, a lockfile, a generated file, a shared database) → state_claim first. Code files need no lock: pull before you push. To wait for another's answer or push → state_sync with wait_s, not a sleep.".into()
        };
        self.parts.push(format!("[state] Shared workspace v{} — you are {name} ({}). {how}", self.s.version, self.agent));
    }

    /// The decisions in force, the newest first: the human's, and those of agents.
    fn decisions(&mut self) -> (Vec<String>, Vec<String>) {
        // (one that names files is about those files, whoever wrote it)
        let here = |p: &Self, d: &Decision| if d.scope.is_empty() { p.is_here(&[], &[&d.by]) } else { p.is_here(&d.scope, &[]) };
        let mut all = self.ours("decision", self.s.decisions.values().filter(|d| d.status == "active"), here);
        all.sort_by_key(|d| Reverse(d.created));
        let (humans, agents): (Vec<&Decision>, Vec<&Decision>) = all.into_iter().partition(|d| is_operator(&d.by));
        let line = |d: &Decision| format!("- {} {}", d.id, quote_to(&d.title, SHARE));
        let by = |d: &Decision| format!("{} by {}", line(d), self.s.agent_label(&d.by));
        (rows(humans.into_iter().map(line).collect(), 8), rows(agents.into_iter().map(by).collect(), 6))
    }

    /// Who was here lately and has finished, with what it changed: only for whoever asks for the overview.
    fn finished(&mut self) {
        if self.rows < OVERVIEW_ROWS {
            return;
        }
        let (me, s, since) = (self.me, self.s, self.now - crate::engine::OVERLAP_WINDOW);
        let mut gone: Vec<&Agent> = s.agents.values().filter(|a| a.status == "ended" && a.last_seen >= since && self.is_other(&a.id) && me.is_none_or(|me| crate::company::beside(me, a))).collect();
        gone.sort_by_key(|a| Reverse(a.last_seen));
        let line = |a: &Agent| {
            let files: Vec<&String> = crate::overlap::changed_since(s, &a.id, since).map(|(r, _)| r).collect();
            let on = a.branch.as_ref().map(|b| format!(" on {}", name(b, 100))).unwrap_or_default();
            (!files.is_empty()).then(|| format!("- {}{on}, {}: changed {}", s.agent_label(&a.id), crate::handover::ago(self.now - a.last_seen), crate::reactor::few_files(files)))
        };
        let lines = rows(gone.into_iter().filter_map(line).collect(), 8);
        self.section("Finished in the last 2 hours", lines);
    }

    /// Who else works here. Of many, the few that matter to this agent are named (same folder or branch,
    /// the files it said it will work on) and the rest is counted: a briefing must stay short.
    fn others(&mut self) {
        let (me, s, now) = (self.me, self.s, self.now);
        let (folder, branch) = (me.and_then(|a| a.worktree.as_ref()), me.and_then(|a| a.branch.as_ref()));
        let mut others = self.ours("agent", s.active_agents().filter(|a| self.is_other(&a.id)).collect::<Vec<_>>().into_iter(), |_, a| me.is_none_or(|me| crate::company::beside(me, a)));
        let shares_a_file = |a: &Agent| a.intention.as_ref().is_some_and(|i| i.resources.iter().any(|r| self.my_files().contains(r)));
        let distance = |a: &Agent| match a {
            a if folder.is_some() && a.worktree.as_ref() == folder => 0,
            a if shares_a_file(a) => 1,
            a if branch.is_some() && a.branch.as_ref() == branch => 2,
            _ => 3,
        };
        others.sort_by_cached_key(|a| (distance(a), Reverse(a.last_seen)));
        // (of more than fit, those who share nothing with it only show what is going on)
        let n = others.len();
        let near = others.iter().filter(|a| distance(a) < 3).count();
        let shown = if n > self.rows && self.rows < OVERVIEW_ROWS { near.clamp(3, self.rows) } else { self.rows };
        let line = |a: &Agent| {
            let quiet = if a.last_seen < now - 5 * 60_000 { format!(", last step {}", crate::handover::ago(now - a.last_seen)) } else { String::new() };
            let on = a.branch.as_ref().map(|b| format!(" on {}", name(b, 100))).unwrap_or_default();
            let what = a.intention.as_ref().map(|i| format!(": {}", quote_to(&i.text, 100))).unwrap_or_default();
            format!("- {} [{}{quiet}]{on}{what}", s.agent_label(&a.id), a.status)
        };
        let mut lines: Vec<String> = others.into_iter().take(shown).map(line).collect();
        if n > shown {
            lines.push(format!("- … and {} more agents ({})", n - shown, if self.rows < OVERVIEW_ROWS { "state_overview lists more" } else { "the dashboard lists them all" }));
        }
        if n > 0 && self.rows < OVERVIEW_ROWS {
            lines.push("- (who changed a file and is on it now, what one of them does or did → state_overview with about)".into());
        }
        self.section(&format!("Agents ({n})"), lines);
    }

    /// The locks of others, those on files this agent will work on first.
    fn claims(&mut self) {
        // (what is not a file, a database or a staging slot, is shared by every repository)
        let here = |c: &&Claim| !c.resource.starts_with("file:") || self.is_here(std::slice::from_ref(&c.resource), &[]);
        let line = |c: &Claim| format!("- {} {} by {}{}", short_to(&c.resource, SHARE), c.mode, self.s.agent_label(&c.agent), because_to(&c.reason, SHARE));
        let mut claims: Vec<(bool, String)> = self.s.claims.values().filter(|c| self.is_other(&c.agent)).filter(here).map(|c| (!self.my_files().contains(&c.resource), line(c))).collect();
        claims.sort();
        let n = claims.len();
        let mut lines: Vec<String> = claims.into_iter().take(self.rows).map(|x| x.1).collect();
        if n > self.rows {
            lines.push(format!("- … and {} more (an edit to a locked file is refused with who holds it)", n - self.rows));
        }
        self.section(&format!("Claimed ({n})"), lines);
    }

    fn conflicts(&mut self) {
        let mut open = self.ours("open conflict", self.s.conflicts.values().filter(|c| c.status == "open"), |p, c| p.is_here(&c.resources, &c.agents.iter().collect::<Vec<_>>()));
        open.sort_by_key(|c| (!c.agents.iter().any(|a| a == self.agent), Reverse(c.created)));
        // of the files that several branches changed, one that starts alone needs those of its own
        // folder: the others are finished work, and git shows them at the merge. What git does not
        // show (an API that a branch changed under another, decisions that disagree) is told
        let folder = self.me.and_then(|a| a.worktree.as_ref());
        let mine = |c: &Conflict| c.agents.iter().any(|a| !self.is_other(a) || folder.is_some() && self.s.agents.get(a).is_some_and(|a| a.worktree.as_ref() == folder));
        let all = open.len();
        if self.alone && self.rows < OVERVIEW_ROWS {
            open.retain(|c| c.kind != "overlap" || mine(c));
        }
        let titles: Vec<&str> = open.iter().map(|c| c.title.as_str()).collect();
        let mut causes = rows(by_cause(&titles).into_iter().map(|(at, text)| format!("- {} {text}", open[at[0]].id)).collect(), 5);
        if all > open.len() {
            causes.push(format!("- {} changed on several branches by sessions that are over (state_overview lists them)", plural(all - open.len(), "file")));
        }
        self.section("Open conflicts", causes);
    }

    fn tasks(&mut self) {
        let open = self.s.tasks.values().filter(|t| matches!(t.status.as_str(), "open" | "claimed" | "blocked"));
        let tasks = self.ours("task", open, |p, t| t.assignee.as_deref() == Some(p.agent) || p.is_here(&t.resources, &t.assignee.iter().chain([&t.created_by]).collect::<Vec<_>>()));
        let whose = |t: &Task| t.assignee.as_ref().map(|a| format!(" → {}", self.s.agent_label(a))).unwrap_or_default();
        let lines = tasks.iter().map(|t| format!("- {} [{}] {}{}", t.id, t.status, quote_to(&t.title, SHARE), whose(t))).collect();
        self.section("Tasks", rows(lines, 8));
    }

    fn notes(&mut self) {
        let mut notes = self.ours("note", self.s.memories.values().filter(|m| m.live()), |p, m| {
            let files: Vec<String> = m.anchors.iter().map(|a| a.resource.clone()).collect();
            if files.is_empty() { p.is_here(&[], &m.provenance.iter().collect::<Vec<_>>()) } else { p.is_here(&files, &[]) }
        });
        let worth = |m: &Memory| crate::memory::prior(m, self.now);
        notes.sort_by(|a, b| worth(b).partial_cmp(&worth(a)).unwrap_or(std::cmp::Ordering::Equal));
        let lines = notes.iter().map(|m| format!("- {} {}{}", m.id, quote_to(&m.title, SHARE), if m.status == "stale" { " (STALE: verify)" } else { "" })).collect();
        self.section("Knowledge", rows(lines, 6));
    }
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
