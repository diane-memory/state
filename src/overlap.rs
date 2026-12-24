//! Several agents changing one file: where each one's copy is, whether its change is still open, and
//! what that means to the others. In one folder there is one copy, which holds everyone's edits;
//! copies of one branch are pulled together; branches are merged. Pure functions of the state.

use crate::engine::short;
use crate::index::{file_res, path_of};
use crate::model::*;
use crate::words::{name, quote_to};
use std::collections::{BTreeMap, BTreeSet};

/// The folder (worktree) where `agent` works on `resource`.
pub fn folder<'a>(s: &'a State, agent: &str, resource: &str) -> Option<&'a String> {
    let touched = s.touches.get(resource).and_then(|t| t.get(agent)).and_then(|t| t.worktree.as_ref());
    touched.or_else(|| s.agents.get(agent).and_then(|a| a.worktree.as_ref()))
}

/// Two sessions in one folder edit one copy of the file: nothing to merge, nothing to pull.
pub fn one_folder(s: &State, a: &str, b: &str, resource: &str) -> bool {
    folder(s, a, resource).is_some() && folder(s, a, resource) == folder(s, b, resource)
}

/// Whether two agents are one party to a change `a` made in the folder `at`: a session and its
/// subagents share a task and, unless a subagent was given a worktree of its own, the copy they
/// work in. Members in different folders (`b` works in `bt`) can break each other's work as any
/// two sessions can, and so can the members of an agent team in one folder (`State::apart`).
pub fn one_party(s: &State, a: &str, at: Option<&String>, b: &str, bt: Option<&String>) -> bool {
    a == b || s.same_party(a, b) && (at.is_none() || bt.is_none() || at == bt)
}

/// The files `agent` changed since `since`, each with the time of its last change.
pub fn changed_since<'a>(s: &'a State, agent: &'a str, since: Ms) -> impl Iterator<Item = (&'a String, Ms)> {
    s.touches.iter().filter_map(move |(r, by)| by.get(agent).filter(|t| t.last_write >= since).map(|t| (r, t.last_write)))
}

/// Whether the agent said that it will change the file (state_intend). A prompt that names it is no
/// plan yet.
pub fn says_it_changes(a: &Agent, resource: &str) -> bool {
    a.intention.as_ref().is_some_and(|i| i.source == "declared" && i.resources.iter().any(|r| patterns_overlap(r, resource)))
}

/// How long after an edit the scan of its folder may still not have seen it.
const SCAN_LAG: Ms = 30_000;

/// The folder where `agent` worked on `resource` was removed: the state does not list it, though a
/// scan had the time to find it since the last edit there.
pub fn folder_gone(s: &State, agent: &str, resource: &str, now: Ms) -> bool {
    let edited = s.touches.get(resource).and_then(|t| t.get(agent)).map(|t| t.last_write.max(t.last_read)).unwrap_or(0);
    folder(s, agent, resource).is_some_and(|w| !s.worktrees.contains_key(w)) && now - edited >= SCAN_LAG
}

/// When the file was last committed in the folder `place`: an edit made there before is in that
/// commit (git dates it to the second), whoever changes the file next. 0: not that State knows.
pub fn committed(s: &State, place: &str, path: &str) -> Ms {
    s.commits.iter().filter(|c| c.worktree == place && c.files.iter().any(|f| f == path)).map(|c| c.ts + 1000).max().unwrap_or(0)
}

/// Whether the agent's change to the file is in its folder and not committed there. An edit newer
/// than what the last scan found counts: the scan comes after the hook that reported the edit.
pub fn unsettled(s: &State, agent: &str, resource: &str, now: Ms) -> bool {
    let Some(w) = folder(s, agent, resource).and_then(|w| s.worktrees.get(w)) else { return !folder_gone(s, agent, resource, now) };
    let rel = path_of(resource);
    let edited = s.touches.get(resource).and_then(|t| t.get(agent)).map(|t| t.last_write).unwrap_or(0);
    (w.dirty.iter().any(|d| d.path == rel) || edited >= w.updated && now - edited < SCAN_LAG) && edited >= committed(s, &w.path, rel)
}

/// Whether an agent's copy still holds a change to this file that the others do not have yet: the
/// file is changed in its folder, or committed and not merged or, where all are on `one_branch`,
/// not pushed. A change already pushed or merged is everyone's on their next pull, not a second copy
/// to reconcile.
pub fn carries(s: &State, agent: &str, resource: &str, now: Ms, one_branch: bool) -> bool {
    let away = |w: &Worktree| w.unpushed > 0 || w.ahead > 0 && !(one_branch && !w.upstream.is_empty());
    unsettled(s, agent, resource, now) || folder(s, agent, resource).and_then(|w| s.worktrees.get(w)).is_some_and(away)
}

/// Whether an open overlap still stands: two folders carry a change to the file, or two sessions
/// at work in one folder have it changed and not committed.
pub fn overlap_stands(s: &State, c: &Conflict, now: Ms) -> bool {
    let Some(res) = c.resources.first() else { return true };
    let one_branch = c.agents.first().is_some_and(|a| same_branch(s, a, &c.agents));
    let mut carrying = BTreeSet::new();
    let mut editing: BTreeMap<&String, usize> = BTreeMap::new();
    for a in c.agents.iter().filter_map(|a| s.agents.get(a)) {
        let Some(w) = folder(s, &a.id, res) else { continue };
        if carries(s, &a.id, res, now, one_branch) {
            carrying.insert(w);
        }
        if a.status == "active" && a.last_seen > now - 15 * 60_000 && unsettled(s, &a.id, res, now) {
            *editing.entry(w).or_default() += 1;
        }
    }
    carrying.len() > 1 || editing.values().any(|n| *n > 1)
}

pub fn agent_branch(s: &State, a: &str) -> Option<String> {
    let a = s.agents.get(a)?;
    // (before the first scan of its folder: the branch the session said it is on)
    a.worktree.as_ref().and_then(|w| s.worktrees.get(w)).map(|w| w.branch.clone()).or_else(|| a.branch.clone()).filter(|b| !b.is_empty())
}

/// Whether `to` and every one of `others` work on copies of the same branch. (Two that are on none have
/// nothing in common by that.)
pub fn same_branch<S: AsRef<str>>(s: &State, to: &str, others: &[S]) -> bool {
    let mine = agent_branch(s, to).filter(|b| !on_no_branch(b));
    mine.is_some() && others.iter().all(|o| agent_branch(s, o.as_ref()) == mine)
}

/// What the agent says it is doing: its task, or the work it announced (state_intend).
fn purpose(s: &State, agent: &str) -> String {
    if let Some(t) = s.tasks.values().find(|t| t.status == "claimed" && t.assignee.as_deref() == Some(agent)) {
        return format!(" (on {} {})", t.id, quote_to(&t.title, 80));
    }
    // (not once its human asked for something else)
    let said = s.agents.get(agent).and_then(|a| a.intention.as_ref()).and_then(|i| i.said().filter(|(t, _)| *t == i.text));
    said.map(|(t, _)| format!(" (doing {})", quote_to(t, 80))).unwrap_or_default()
}

/// What to tell `to` about `others` who also changed a file, and how much it matters. In one folder
/// there is one copy, which holds everyone's edits. Copies of one branch (everyone pushes to main)
/// rebase onto each other: pull often, nothing to negotiate. Only branches may have to be merged.
pub fn overlap_news<S: AsRef<str>>(s: &State, to: &str, others: &[S], resource: &str) -> (&'static str, String) {
    let (here, away): (Vec<&str>, Vec<&str>) = others.iter().map(|o| o.as_ref()).partition(|o| one_folder(s, to, o, resource));
    // (what one of them is doing says more than its name; of several, the names are enough)
    let names = |who: &[&str]| match who {
        [one] => format!("{}{}", s.agent_label(one), purpose(s, one)),
        _ => some(&who.iter().map(|o| s.agent_label(o)).collect()),
    };
    let file = short(resource);
    let mut said = Vec::new();
    let mut severity = "info";
    if !here.is_empty() {
        severity = "warn";
        said.push(format!("{} also changed {file} in this same folder, not committed yet: you share that one file. Keep their edits when you write it, and mind them when you commit it.", names(&here)));
    }
    if !away.is_empty() && same_branch(s, to, &away) {
        said.push(format!("{} also changed {file} in their copy of {}, not pushed yet. Pull (git pull --rebase) before you push; only changes to the same lines conflict.", names(&away), name(&agent_branch(s, to).unwrap_or_default(), 100)));
    } else if !away.is_empty() {
        severity = "warn";
        said.push(format!("{} also changed {file} on another branch: changes to the same lines conflict in the merge.", names(&away)));
    }
    (severity, said.join(" "))
}

/// The file this news is about, who else changes it, and whether its API: what `copies_line` says of
/// it. Only of a file that `agent` works on and others change in copies of their own, so something
/// for the merge or the next pull. (In one folder an edit can take another's away, and a break in
/// what the agent's code uses is about that code: both are said in full.)
pub fn apart<'a>(s: &'a State, agent: &str, n: &'a Notification) -> Option<(&'a String, Vec<&'a String>, bool)> {
    let res = n.refs.first()?;
    let others: Vec<&String> = match n.kind.as_str() {
        "overlap" => s.open_conflict_by_key(n.key.strip_prefix("c:")?)?.agents.iter().filter(|a| *a != agent).collect(),
        "contract_changed" if n.refs.get(1) == Some(res) => s.changes_of(res).find(|c| c.key(res) == n.key)?.agent.iter().collect(),
        _ => return None,
    };
    let elsewhere = !others.is_empty() && others.iter().all(|o| !one_folder(s, agent, o, res));
    elsewhere.then_some((res, others, n.kind == "contract_changed"))
}

/// "A", "A, B", "A and 4 more": whom to ask first; State knows the rest.
fn some(who: &BTreeSet<String>) -> String {
    let first: Vec<&str> = who.iter().map(String::as_str).take(if who.len() > 2 { 1 } else { 2 }).collect();
    if who.len() > 2 { format!("{} and {} more", first[0], who.len() - 1) } else { first.join(", ") }
}

/// Such news as one line: the files, and who else changes them. `pull`: the others' copies are of
/// the agent's own branch.
pub fn copies_line(s: &State, agent: &str, pull: bool, news: &[&Notification]) -> String {
    let mut files: BTreeMap<&String, (BTreeSet<String>, bool)> = BTreeMap::new();
    for (res, others, api) in news.iter().filter_map(|n| apart(s, agent, n)) {
        let f = files.entry(res).or_default();
        f.0.extend(others.iter().map(|o| s.agent_label(o)));
        f.1 |= api;
    }
    let said: Vec<String> = files.into_iter().map(|(res, (who, api))| format!("{} ({}{})", short(res), some(&who), if api { "; its API too" } else { "" })).collect();
    let files = crate::replies::first(&said, 10, ", ");
    match pull {
        true => format!("Also changed in others' copies of {}, not pushed yet: {files}. Pull (git pull --rebase) before you push; only changes to the same lines conflict.", agent_branch(s, agent).map(|b| name(&b, 100)).unwrap_or("your branch".into())),
        false => format!("Also changed on other branches: {files}. Changes to the same lines conflict in the merge."),
    }
}

/// "40 s ago", "12 min ago", "3 h ago".
pub fn ago(ms: Ms) -> String {
    match ms / 1000 {
        s if s < 120 => format!("{} s ago", s.max(0)),
        s if s < 7200 => format!("{} min ago", s / 60),
        s => format!("{} h ago", s / 3600),
    }
}

/// Exports that others added to this file in the folder `place`, not committed there yet, and that
/// an edit by `by` just took out: (who added them, the exports, when). Two agents that write a file
/// from the same reading lose the first one's work this way, and only the log still knows of it.
pub fn taken_out(s: &State, by: &str, resource: &str, place: &str, removed: &[String], exports: &[String]) -> Vec<(String, Vec<String>, Ms)> {
    use crate::changes::subject;
    let still: BTreeSet<&str> = exports.iter().map(|l| subject(l)).collect();
    let path = path_of(resource);
    let committed = committed(s, place, path);
    let mut out = Vec::new();
    for cc in s.changes_of(resource).filter(|c| c.worktree.as_deref() == Some(place) && c.ts >= committed) {
        let Some(who) = cc.agent.as_ref().filter(|a| *a != by) else { continue };
        let lost: Vec<String> = cc.added.iter().filter(|l| removed.contains(l) && !still.contains(subject(l))).map(|l| subject(l).to_string()).collect();
        if !lost.is_empty() {
            out.push((who.clone(), lost, cc.ts));
        }
    }
    // a file that is new here came with its exports, which no change of an API records. They are
    // not `by`'s if this was its first edit, and whose they are is certain when only one other made any
    let new = s.worktrees.get(place).is_some_and(|w| w.dirty.iter().any(|d| d.path == path && (d.status == "??" || d.status.starts_with('A'))));
    let touches = s.touches.get(resource).into_iter().flatten().filter(|(_, t)| t.writes > 0 && t.worktree.as_deref() == Some(place));
    let (mine, others): (Vec<_>, Vec<_>) = touches.partition(|(a, _)| *a == by);
    if let ([(who, t)], true) = (others.as_slice(), new && mine.iter().all(|(_, t)| t.writes == 1)) {
        let lost: Vec<String> = removed.iter().map(|l| subject(l)).filter(|x| !still.contains(x) && !out.iter().any(|(_, told, _)| told.iter().any(|y| y == x))).map(str::to_string).collect();
        if !lost.is_empty() {
            out.push(((*who).clone(), lost, t.last_write));
        }
    }
    out
}

/// The files changed and not committed in the folder `place` that others than `agent`'s own party
/// edited there, the latest edit first: (file, who made it, when, whether `agent` edited it too).
pub fn unfinished_by_others(s: &State, agent: &str, place: &str, now: Ms) -> Vec<(String, String, Ms, bool)> {
    let Some(w) = s.worktrees.get(place) else { return vec![] };
    // what git says is changed, and the edits of the last seconds, which the scan has not seen yet
    let files = file_res(&w.repo, "");
    let mut paths: BTreeSet<&str> = w.dirty.iter().map(|d| d.path.as_str()).collect();
    let recent = |t: &Touch| t.last_write >= w.updated && now - t.last_write < SCAN_LAG && t.worktree.as_deref() == Some(place);
    paths.extend(s.touches.range(files.clone()..).take_while(|(r, _)| r.starts_with(&files)).filter(|(_, ts)| ts.values().any(recent)).map(|(r, _)| &r[files.len()..]));
    let mut out = Vec::new();
    for path in paths {
        let Some(touched) = s.touches.get(&format!("{files}{path}")) else { continue };
        let since = committed(s, place, path).max(now - 24 * 3_600_000);
        let open: Vec<(&String, Ms)> = touched.iter().filter(|(_, t)| t.worktree.as_deref() == Some(place) && t.last_write >= since).map(|(a, t)| (a, t.last_write)).collect();
        let mine = open.iter().any(|(a, _)| s.same_party(a, agent));
        if let Some((who, at)) = open.into_iter().filter(|(a, _)| !s.same_party(a, agent)).max_by_key(|(_, at)| *at) {
            out.push((path.to_string(), format!("{}{}", s.agent_label(who), if s.session_open(who) { "" } else { ", session ended" }), at, mine));
        }
    }
    out.sort_by_key(|x| std::cmp::Reverse(x.2));
    out
}
