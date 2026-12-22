//! Work that was done for a task and never arrived: a commit of somebody who held the task, in a
//! copy of the repository nobody looks into any more. Their note may name the commit; where it lies
//! and how to get it, only State knows, and whoever takes the task next would do it all over again.

use crate::engine::Engine;
use crate::git::git;
use crate::model::{CommitRec, Ms, State, Worktree};
use crate::words::{name, quote_to};
use std::collections::BTreeSet;

/// The scan may find a commit a little after the note that speaks of it.
const SLACK: Ms = 2 * 60_000;
/// How many of the last commits are read to see whether one arrived, and how many are told of.
const LOOK_BACK: &str = "500";
const MOST: usize = 4;

/// One line for each earlier holder of `task` with commits that are not on the branch it works
/// towards. Asks git in their copy: for the answer to a call, not for a hook. Only on the machine
/// the copy is on.
pub fn for_task(engine: &Engine, me: &str, task: &str) -> Vec<String> {
    if engine.remote {
        return vec![];
    }
    let (mine, found) = engine.read(|s| (s.agents.get(me).and_then(|a| s.worktrees.get(a.worktree.as_ref()?)).cloned(), candidates(s, me, task)));
    let mut said = Vec::new();
    for (who, w, mut commits) in found.into_iter().filter(|(_, w, _)| mine.as_ref().is_none_or(|m| m.path != w.path)) {
        // their copy may not know what was pushed since; the reader's own may be newer
        if let Some(m) = &mine {
            drop_those_in(&mut commits, m, &["HEAD", towards(m)]);
        }
        drop_those_in(&mut commits, &w, &[towards(&w)]);
        commits.retain(|c| git(&w.path, &["cat-file", "-e", &format!("{}^{{commit}}", c.sha)]).is_some());
        let one_store = mine.as_ref().is_some_and(|m| m.store == w.store && !w.store.is_empty());
        said.extend((!commits.is_empty()).then(|| told(&who, &w, &commits, one_store)).flatten());
    }
    said
}

/// The branch a copy pushes to or, when it has none, the one it is merged into.
fn towards(w: &Worktree) -> &str {
    if w.upstream.is_empty() { &w.base } else { &w.upstream }
}

/// Who held the task before, and what each committed until its last note on it: (label, their copy,
/// the commits, the oldest first).
fn candidates(s: &State, me: &str, task: &str) -> Vec<(String, Worktree, Vec<CommitRec>)> {
    let Some(t) = s.tasks.get(task) else { return vec![] };
    let wrote = t.notes.iter().filter(|n| !n.is_states()).map(|n| n.by.as_str());
    let before: BTreeSet<&str> = wrote.chain(t.left_by.as_deref()).filter(|a| !s.same_family(a, me)).collect();
    let mut out = Vec::new();
    for a in before {
        let until = t.notes.iter().rev().find(|n| n.by == a).map_or(t.updated, |n| n.ts) + SLACK;
        // (git keeps whole seconds)
        let its = |c: &&CommitRec| c.agent.as_deref().is_some_and(|x| s.same_family(x, a)) && c.ts + 1_000 > t.created && c.ts < until;
        let mut by_copy: Vec<(&Worktree, Vec<CommitRec>)> = Vec::new();
        // (the newest is in front; commits of one second keep their order)
        for c in s.commits.iter().rev().filter(its) {
            let Some(w) = s.worktrees.get(&c.worktree) else { continue };
            match by_copy.iter_mut().find(|(x, _)| x.path == w.path) {
                Some((_, list)) => list.push(c.clone()),
                None => by_copy.push((w, vec![c.clone()])),
            }
        }
        out.extend(by_copy.into_iter().map(|(w, mut list)| {
            list.sort_by_key(|c| c.ts);
            // (one commit made again, as `--amend` or a rebase does: the last one counts)
            let subjects: Vec<String> = list.iter().map(|c| c.subject.clone()).collect();
            let mut i = 0;
            list.retain(|c| (i += 1, !subjects[i..].contains(&c.subject)).1);
            (s.agent_label(a), w.clone(), list)
        }));
    }
    out
}

/// Forget the commits that are on one of `branches`, as copy `w` knows them. A commit made again by
/// a rebase has another id and the same subject.
fn drop_those_in(commits: &mut Vec<CommitRec>, w: &Worktree, branches: &[&str]) {
    let branches = branches.iter().filter(|b| !b.is_empty());
    let there: String = branches.filter_map(|b| git(&w.path, &["log", "-n", LOOK_BACK, "--format=%H %s", b])).collect();
    let there: Vec<(&str, &str)> = there.lines().filter_map(|l| l.split_once(' ')).collect();
    commits.retain(|c| !there.iter().any(|(sha, subject)| *sha == c.sha || *subject == c.subject));
}

fn told(who: &str, w: &Worktree, commits: &[CommitRec], one_store: bool) -> Option<String> {
    let last = &commits[commits.len().saturating_sub(MOST)..];
    let list: Vec<String> = last.iter().map(|c| format!("{} {} ({})", short(&c.sha), quote_to(&c.subject, 100), crate::replies::plural(c.files.len(), "file"))).collect();
    let shas = last.iter().map(|c| short(&c.sha)).collect::<Vec<_>>().join(" ");
    let pick = format!("git cherry-pick {shas}");
    let get = if one_store { pick } else { format!("git fetch {} {} && {pick}", shell(&w.path)?, last.last()?.sha) };
    let on = if towards(w).is_empty() { "yours".into() } else { name(towards(w), 100) };
    Some(format!("{who} committed work that is not on {on}: {}. It is still in {}; to take it over: `{get}`", list.join(", "), name(&w.path, 300)))
}

fn short(sha: &str) -> &str {
    sha.get(..9).unwrap_or(sha)
}

/// A path as a shell takes it; None for one that cannot be shown as it is.
fn shell(path: &str) -> Option<String> {
    if path.chars().any(|c| c.is_control() || c == '\'' || c == '`') {
        return None;
    }
    let plain = path.chars().all(|c| c.is_alphanumeric() || "/._-@+:".contains(c));
    Some(if plain { path.to_string() } else { format!("'{path}'") })
}
