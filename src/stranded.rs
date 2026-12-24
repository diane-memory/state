//! Work that was done for a task and never arrived: what somebody who held the task committed, or
//! only wrote, in a copy of the repository nobody looks into any more. Their note may speak of it;
//! where it lies and how to get it, only State knows, and whoever takes the task next would do it
//! all over again.

use crate::engine::Engine;
use crate::git::{git, short_sha};
use crate::model::{CommitRec, Ms, State, Task, Worktree};
use crate::words::{name, quote_to};
use std::collections::{BTreeMap, BTreeSet};

/// The scan may find a commit or a file a little after the note that speaks of it.
const SLACK: Ms = 2 * 60_000;
/// How many of the last commits are read to see whether one arrived, and how many are told of.
const LOOK_BACK: &str = "500";
const MOST: usize = 4;

/// What one earlier holder has in one copy, the oldest commit first.
struct Left {
    who: String,
    copy: Worktree,
    commits: Vec<CommitRec>,
    files: Vec<String>,
}

/// One line for each earlier holder of `task` with work that did not arrive; `last` held it until
/// now. Asks git in their copy: for the answer to a call, not for a hook. Of a copy on another machine
/// it says what the log has, and where that is. (A server leaves it to the reader's machine, if there
/// is one: that one can look into its own copies.)
pub fn for_task(engine: &Engine, me: &str, task: &str, last: Option<&str>) -> Vec<String> {
    if engine.remote && engine.read(|s| s.agents.get(me).is_none_or(|a| crate::identities::edge_of(&a.cwd).is_some())) {
        return vec![];
    }
    let (mut mine, mut found) = engine.read(|s| (s.agents.get(me).and_then(|a| s.worktrees.get(a.worktree.as_ref()?)).cloned(), s.tasks.get(task).map(|t| left_for(s, me, t, last)).unwrap_or_default()));
    // (git and the reader know the copies on this machine by their paths on the disk)
    for w in mine.iter_mut().chain(found.iter_mut().map(|l| &mut l.copy)) {
        w.path = engine.real(&w.path);
    }
    let mut said = Vec::new();
    for mut left in found.into_iter().filter(|l| mine.as_ref().is_none_or(|m| m.path != l.copy.path)) {
        // (`real` left the machine's name on a path that is not on this one)
        let away = crate::identities::edge_of(&left.copy.path).map(str::to_string);
        // their copy may not know what was pushed since; the reader's own may be newer
        if let Some(m) = &mine {
            drop_those_in(&mut left.commits, m, &["HEAD", towards(m)]);
        }
        if away.is_some() || engine.remote {
            drop_the_pushed(&mut left.commits, &left.copy);
        } else {
            drop_those_in(&mut left.commits, &left.copy, &[towards(&left.copy)]);
            left.commits.retain(|c| git(&left.copy.path, &["cat-file", "-e", &format!("{}^{{commit}}", c.sha)]).is_some());
        }
        let one_store = mine.as_ref().is_some_and(|m| m.one_store(&left.copy));
        said.extend(told(&left, one_store, away.as_deref()));
    }
    said
}

/// The branch a copy pushes to or, when it has none, the one it is merged into.
fn towards(w: &Worktree) -> &str {
    if w.upstream.is_empty() { &w.base } else { &w.upstream }
}

/// Those who held the task before, and what each committed, or wrote and did not commit, from the
/// day the task was made until its last note on it.
fn left_for(s: &State, me: &str, t: &Task, last: Option<&str>) -> Vec<Left> {
    let wrote = t.notes.iter().filter(|n| !n.is_states()).map(|n| n.by.as_str());
    let before: BTreeSet<&str> = wrote.chain(last).chain(t.left_by.as_deref()).filter(|a| !s.same_family(a, me)).collect();
    let mut out = Vec::new();
    for a in before {
        let until = t.notes.iter().rev().find(|n| n.by == a).map_or(t.updated, |n| n.ts) + SLACK;
        // (git keeps whole seconds)
        let then = |ts: Ms| ts + 1_000 > t.created && ts < until;
        let theirs = |x: &str| s.same_family(x, a);
        let mut copies: BTreeMap<&str, (Vec<CommitRec>, Vec<String>)> = BTreeMap::new();
        // (the newest is in front; commits of one second keep their order)
        for c in s.commits.iter().rev().filter(|c| c.agent.as_deref().is_some_and(theirs) && then(c.ts)) {
            copies.entry(&c.worktree).or_default().0.push(c.clone());
        }
        for w in s.worktrees.values() {
            for f in &w.dirty {
                let by = s.touches.get(&crate::index::file_res(&w.repo, &f.path));
                if by.is_some_and(|by| by.iter().any(|(x, t)| theirs(x) && t.worktree.as_ref() == Some(&w.path) && then(t.last_write))) {
                    copies.entry(&w.path).or_default().1.push(f.path.clone());
                }
            }
        }
        for (path, (mut commits, files)) in copies {
            let Some(w) = s.worktrees.get(path) else { continue };
            commits.sort_by_key(|c| c.ts);
            // (one commit made again, as `--amend` or a rebase does: the last one counts)
            let subjects: Vec<String> = commits.iter().map(|c| c.subject.clone()).collect();
            let mut i = 0;
            commits.retain(|c| (i += 1, !subjects[i..].contains(&c.subject)).1);
            out.push(Left { who: s.agent_label(a), copy: w.clone(), commits, files });
        }
    }
    out
}

/// Forget the commits that are on one of `branches`, as copy `w` knows them. A commit made again by
/// a rebase has another id and the same subject.
fn drop_those_in(commits: &mut Vec<CommitRec>, w: &Worktree, branches: &[&str]) {
    if commits.is_empty() {
        return;
    }
    let branches = branches.iter().filter(|b| !b.is_empty());
    let there: String = branches.filter_map(|b| git(&w.path, &["log", "-n", LOOK_BACK, "--format=%H %s", b])).collect();
    let there: Vec<(&str, &str)> = there.lines().filter_map(|l| l.split_once(' ')).collect();
    commits.retain(|c| !there.iter().any(|(sha, subject)| *sha == c.sha || *subject == c.subject));
}

/// The same as that copy's machine last counted them: of its branch, only the last ones are missing
/// where the branch goes.
fn drop_the_pushed(commits: &mut Vec<CommitRec>, w: &Worktree) {
    if towards(w).is_empty() {
        return;
    }
    let missing = if w.upstream.is_empty() { w.ahead } else { w.unpushed } as usize;
    let mut there = commits.iter().filter(|c| c.branch == w.branch).count().saturating_sub(missing);
    commits.retain(|c| {
        let gone = c.branch == w.branch && there > 0;
        there -= gone as usize;
        !gone
    });
}

fn told(left: &Left, one_store: bool, away: Option<&str>) -> Option<String> {
    let (w, commits) = (&left.copy, &left.commits[left.commits.len().saturating_sub(MOST)..]);
    let mut what = Vec::new();
    let mut how = String::new();
    if let Some(newest) = commits.last() {
        let list: Vec<String> = commits.iter().map(|c| format!("{} {} ({})", short_sha(&c.sha), quote_to(&c.subject, 100), crate::replies::plural(c.files.len(), "file"))).collect();
        let on = if towards(w).is_empty() { "your branch".into() } else { name(towards(w), 100) };
        what.push(format!("committed and not on {on}: {}", list.join(", ")));
        let pick = format!("git cherry-pick {}", commits.iter().map(|c| short_sha(&c.sha)).collect::<Vec<_>>().join(" "));
        let command = if away.is_some() { None } else if one_store { Some(pick) } else { crate::shell::safe(&w.path).map(|p| format!("git fetch {p} {} && {pick}", newest.sha)) };
        how = command.map(|c| format!(". To take the commits over: `{c}`")).unwrap_or_default();
    }
    if !left.files.is_empty() {
        what.push(format!("not committed: {}", crate::replies::some(&left.files.iter().map(|f| name(f, 200)).collect::<Vec<_>>(), 8)));
    }
    if let Some(machine) = away {
        how = format!(". That folder is on the machine {}: what is in it can be had here once it is committed and pushed there", name(machine, 100));
    }
    (!what.is_empty()).then(|| format!("{} left work in {} that nobody else has; {}{how}", left.who, name(&w.path, 300), what.join("; ")))
}
