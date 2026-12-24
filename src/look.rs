//! What an agent sees when it looks at one thing of the shared state by itself: a file, an agent, a branch,
//! or what was said with some words. State picks the news it brings; this is for what the agent wants
//! to know, and State cannot guess. A few lines, never the log, and only of the agent's own project.

use crate::engine::{short, Engine, OVERLAP_WINDOW};
use crate::git::short_sha;
use crate::groundwork::taken;
use crate::handover::ago;
use crate::index::{path_of, same_repo};
use crate::model::{now_ms, Agent, Ms, State};
use crate::overlap::{agent_branch, carries, folder, unsettled};
use crate::reactor::changers_on;
use crate::remains::how_to_see;
use crate::replies::first;
use crate::rpc::spoken;
use crate::words::{name, quote_to};
use std::cmp::Reverse;

const ROWS: usize = 6;
const WORDS: usize = 140;

pub fn look(engine: &Engine, me: &str, about: &str) -> String {
    let about = about.trim();
    let files = files_called(engine, me, about);
    let found = match &files[..] {
        [one] => Some(file(engine, me, one)),
        [] => None,
        several => Some(format!("Several files are called that: {}. Ask for one by its path.", first(&several.iter().map(|f| path_of(f)).collect::<Vec<_>>(), ROWS, ", "))),
    };
    found.or_else(|| agents(engine, me, about)).unwrap_or_else(|| words(engine, me, about))
}

/// Who asks, if what it may see is one project: the human sees all of them, and so does an agent on no
/// machine that has not named a file yet.
fn asker<'a>(s: &'a State, me: &str) -> Option<&'a Agent> {
    s.agents.get(me).filter(|a| a.repo.is_some() || !a.cwd.is_empty())
}

fn here(s: &State, me: &str, res: &str) -> bool {
    asker(s, me).is_none_or(|a| a.repo.as_deref().is_some_and(|r| same_repo(res, &format!("file:{r}/"))))
}

/// The files of the agent's project that go by this name: a path, its last part, or that without the ending.
fn files_called(engine: &Engine, me: &str, about: &str) -> Vec<String> {
    if about.is_empty() || about.contains(char::is_whitespace) {
        return vec![];
    }
    let exact = crate::params::resolve_res(engine, me, about);
    let mut all: Vec<String> = engine.index.read().unwrap().files.keys().cloned().collect();
    engine.read(|s| {
        all.extend(s.touches.keys().filter(|r| r.starts_with("file:")).cloned());
        all.retain(|r| here(s, me, r));
    });
    all.sort();
    all.dedup();
    if all.contains(&exact) {
        return vec![exact];
    }
    let tail = format!("/{}", about.trim_start_matches("./"));
    let whole: Vec<String> = all.iter().filter(|r| r.ends_with(&tail)).cloned().collect();
    if !whole.is_empty() {
        return whole;
    }
    all.retain(|r| r.rsplit('/').next().and_then(|n| n.split_once('.')).is_some_and(|(stem, _)| stem == about));
    all
}

fn file(engine: &Engine, me: &str, res: &str) -> String {
    let idx = engine.index.read().unwrap();
    engine.read(|s| {
        let now = now_ms();
        let mut out = vec![format!("{}:", path_of(res))];
        let mine = folder(s, me, res);
        let mut by: Vec<(&String, Ms)> = s.touches.get(res).into_iter().flatten().filter(|(_, t)| t.writes > 0).map(|(a, t)| (a, t.last_write)).collect();
        by.sort_by_key(|(_, t)| Reverse(*t));
        for (a, at) in by.iter().take(ROWS) {
            out.push(format!("- {}", change(s, &idx, now, me, mine, a, *at, res)));
        }
        if by.is_empty() {
            out.push("- no agent changed it that State knows of.".into());
        }
        let on: Vec<String> = changers_on(s, res, now - OVERLAP_WINDOW, now).into_iter().filter(|(a, _)| a != me && s.session_open(a)).map(|(a, how)| format!("{} ({how})", s.agent_label(&a))).collect();
        let frozen = s.claims.values().find(|c| crate::reactor::is_operator(&c.agent) && c.expires > now && crate::model::lock_covers(&c.resource, res));
        out.extend(frozen.map(|c| format!("Your human froze it{}.", if c.reason.is_empty() { String::new() } else { format!(": {}", quote_to(&c.reason, WORDS)) })));
        if !on.is_empty() {
            out.push(format!("On it now: {}.", first(&on, ROWS, ", ")));
        } else if frozen.is_none() {
            out.push("Nobody else is on it now.".into());
        }
        // (first those somebody works on: of a file that many use, they are what the asker is after)
        let list = |d: std::collections::BTreeSet<crate::index::Dependent>| {
            let quiet = |r: &String| !s.touches.get(r).is_some_and(|by| by.values().any(|t| t.last_write >= now - OVERLAP_WINDOW)) && !taken(s, r, now);
            let mut all: Vec<(bool, String)> = d.into_iter().map(|d| (quiet(&d.resource), short(&d.resource).to_string())).collect();
            all.sort();
            all.dedup();
            first(&all.into_iter().map(|(_, f)| f).collect::<Vec<_>>(), ROWS, ", ")
        };
        for (what, which) in [("Built on it", idx.dependents(res)), ("It builds on", idx.dependencies(res))] {
            if !which.is_empty() {
                out.push(format!("{what}: {}.", list(which)));
            }
        }
        let decided = s.decisions.values().filter(|d| d.status == "active" && d.scope.iter().any(|r| r == res)).map(|d| format!("- decision {} {}", d.id, quote_to(&d.title, WORDS)));
        let noted = s.memories.values().filter(|m| m.status == "active" && m.anchors.iter().any(|a| a.resource == res)).map(|m| format!("- note {} {}", m.id, quote_to(&m.title, WORDS)));
        out.extend(decided.chain(noted).take(ROWS));
        out.join("\n")
    })
}

/// One agent's last change of the file, and where that is now, as seen from the asker's copy.
#[allow(clippy::too_many_arguments)]
fn change(s: &State, idx: &crate::index::Index, now: Ms, me: &str, mine: Option<&String>, a: &str, at: Ms, res: &str) -> String {
    let who = if a == me { "you".to_string() } else { s.agent_label(a) };
    let gone = if s.session_over(a) { ", has finished" } else { "" };
    let theirs = folder(s, a, res).and_then(|w| s.worktrees.get(w));
    let on = theirs.map(|w| format!(" on {}", name(&w.branch, 100))).unwrap_or_default();
    let version = |w: &str| idx.get(res, w).map(|f| &f.hash);
    let same = theirs.zip(mine).is_some_and(|(w, m)| w.path == *m || version(&w.path).is_some() && version(&w.path) == version(m));
    let uncommitted = unsettled(s, a, res, now);
    let state = if uncommitted { ", not committed" } else if carries(s, a, res, now, false) { ", committed and not merged" } else { "" };
    let yours = if same { "; your copy has it".to_string() } else {
        let show = theirs.and_then(|w| how_to_see(w, mine.and_then(|m| s.worktrees.get(m)), path_of(res), uncommitted));
        show.map(|c| format!("; see it: {c}")).unwrap_or_default()
    };
    format!("changed by {who}{on}, {}{gone}{state}{yours}", ago(now - at))
}

fn agents(engine: &Engine, me: &str, about: &str) -> Option<String> {
    let q = spoken(about);
    engine.read(|s| {
        let now = now_ms();
        let branch = |a: &Agent| agent_branch(s, &a.id).unwrap_or_default();
        let near = |a: &&Agent| asker(s, me).is_none_or(|m| crate::company::beside(m, a));
        let fits = |a: &&Agent| a.id == q || branch(a).to_lowercase() == q || spoken(&s.agent_label(&a.id)) == q;
        let part = |a: &&Agent| q.len() > 2 && (branch(a).to_lowercase().contains(&q) || s.agent_label(&a.id).to_lowercase().contains(&q));
        let all = || s.agents.values().filter(near);
        let mut found: Vec<&Agent> = all().filter(fits).collect();
        if found.is_empty() {
            found = all().filter(part).collect();
        }
        found.sort_by_key(|a| (a.status == "ended", Reverse(a.last_seen)));
        let of = |a: &Agent| {
            let on = Some(branch(a)).filter(|b| !b.is_empty()).map(|b| format!(" on {}", name(&b, 100))).unwrap_or_default();
            let status = if a.status == "ended" { format!("finished {}", ago(now - a.last_seen)) } else { format!("{}, last step {}", a.status, ago(now - a.last_seen)) };
            let mut out = vec![format!("{}{on}: {status}.", if a.id == me { "You".into() } else { s.agent_label(&a.id) })];
            if let Some(i) = a.intention.as_ref().filter(|i| !i.text.is_empty()) {
                out.push(format!("- {} on {}", if a.status == "ended" { "worked" } else { "works" }, quote_to(&i.text, WORDS)));
            }
            let mut files: Vec<(Ms, &String)> = s.touches.iter().filter_map(|(r, by)| by.get(&a.id).filter(|t| t.writes > 0).map(|t| (t.last_write, r))).collect();
            files.sort_by_key(|(t, _)| Reverse(*t));
            if !files.is_empty() {
                out.push(format!("- changed {}", first(&files.into_iter().map(|(_, r)| short(r)).collect::<Vec<_>>(), ROWS, ", ")));
            }
            out.extend(s.commits.iter().filter(|c| c.agent.as_ref() == Some(&a.id)).take(3).map(|c| format!("- committed {} {}, {}", short_sha(&c.sha), quote_to(&c.subject, WORDS), ago(now - c.ts))));
            let held: Vec<String> = s.claims.values().filter(|c| c.agent == a.id).map(|c| short(&c.resource).to_string()).collect();
            if !held.is_empty() {
                out.push(format!("- holds {}", first(&held, ROWS, ", ")));
            }
            out.join("\n")
        };
        let more = found.len().saturating_sub(4);
        let mut out: Vec<String> = found.into_iter().take(4).map(of).collect();
        if more > 0 {
            out.push(format!("… and {more} more agents by that name."));
        }
        (!out.is_empty()).then(|| out.join("\n"))
    })
}

/// Decisions, notes, tasks, commits and changes of an API in which all the words stand, the newest first.
fn words(engine: &Engine, me: &str, about: &str) -> String {
    let words: Vec<String> = about.to_lowercase().split_whitespace().map(str::to_string).collect();
    engine.read(|s| {
        let now = now_ms();
        let repo = asker(s, me).map(|a| a.repo.clone().unwrap_or_default());
        let mine = |res: &[String], by: &String| repo.as_ref().is_none_or(|r| s.concerns(r, res, [by]));
        let has = |parts: &[&str]| { let t = parts.join(" ").to_lowercase(); words.iter().all(|w| t.contains(w)) };
        let mut hits: Vec<(Ms, String)> = vec![];
        for d in s.decisions.values().filter(|d| d.status == "active" && has(&[&d.title, &d.rationale]) && mine(&d.scope, &d.by)) {
            hits.push((d.created, format!("decision {} {}", d.id, quote_to(&d.title, WORDS))));
        }
        for m in s.memories.values().filter(|m| m.status == "active" && has(&[&m.title, &m.body, &m.keywords.join(" ")])) {
            let at: Vec<String> = m.anchors.iter().map(|a| a.resource.clone()).collect();
            if m.provenance.first().is_none_or(|by| mine(&at, by)) {
                hits.push((m.updated, format!("note {} {}", m.id, quote_to(&m.title, WORDS))));
            }
        }
        for t in s.tasks.values().filter(|t| has(&[&t.title, &t.detail]) && mine(&t.resources, &t.created_by)) {
            hits.push((t.updated, format!("task {} [{}] {}", t.id, t.status, quote_to(&t.title, WORDS))));
        }
        for c in s.commits.iter().filter(|c| has(&[&c.subject, &c.files.join(" ")]) && repo.as_ref().is_none_or(|r| *r == c.repo)) {
            let by = c.agent.as_ref().map(|a| s.agent_label(a)).unwrap_or_else(|| name(&c.author, 60));
            hits.push((c.ts, format!("commit {} {} by {by} on {}", short_sha(&c.sha), quote_to(&c.subject, WORDS), name(&c.branch, 100))));
        }
        for (r, cc) in s.contract_changes.keys().filter(|r| here(s, me, r)).flat_map(|r| s.changes_of(r).map(move |cc| (r, cc))) {
            for l in cc.added.iter().map(|l| ("offers", l)).chain(cc.removed.iter().map(|l| ("lost", l))).filter(|(_, l)| has(&[l])) {
                hits.push((cc.ts, format!("{} {} {}", short(r), l.0, crate::reactor::code(l.1, WORDS))));
            }
        }
        hits.sort_by_key(|(t, _)| Reverse(*t));
        let n = hits.len();
        if n == 0 {
            return format!("Nothing here goes by {}: no file, agent or branch, and no decision, note, task, commit or API change with these words.", quote_to(about, 80));
        }
        let mut out: Vec<String> = hits.into_iter().take(10).map(|(t, l)| format!("- {l}, {}", ago(now - t))).collect();
        if n > 10 {
            out.push(format!("… and {} older", n - 10));
        }
        out.join("\n")
    })
}
