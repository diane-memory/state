//! What an agent builds on, done next door. It read a file in its own copy and changes another one
//! that depends on it; a neighbour has committed a new version of the first on a branch that is not
//! merged. Nothing the neighbour's file offers need have another shape for this to matter: a function
//! that was empty is written now, or does something else. So the agent hears once that there is a
//! newer version, whose, and how to look at it, and not what it is to make of it.

use crate::engine::{short, OVERLAP_WINDOW};
use crate::index::{file_res, path_of, Index};
use crate::model::{Body, CommitRec, Ms, Notification, State};
use crate::overlap::{folder, says_it_changes};
use crate::reactor::{changers_on, few_files, live, notify};
use crate::remains::{how_to_see, on};
use crate::words::name;
use std::collections::{BTreeMap, BTreeSet};

/// How long a commit nobody has merged counts as what a neighbour does now.
pub const FRESH: Ms = 24 * 3600 * 1000;
const KIND: &str = "groundwork";
pub const FINISHED: &str = "finished";

/// A commit was made: those who build on a file in it.
pub fn committed(s: &State, idx: &Index, now: Ms, c: &CommitRec, out: &mut Vec<Body>) {
    let readers = |f: &String| s.touches.get(&file_res(&c.repo, f)).into_iter().flatten().filter(|(_, t)| t.last_read > 0).map(|(a, _)| a.clone()).collect::<Vec<_>>();
    let who: BTreeSet<String> = c.files.iter().flat_map(readers).collect();
    for me in who {
        tell(s, idx, now, &me, &[c], None, out);
    }
}

/// `me` read or changed `res`: it may come to build now on what others committed before.
pub fn touched(s: &State, idx: &Index, now: Ms, me: &str, res: &str, out: &mut Vec<Body>) {
    let Some(t) = s.touches.get(res).and_then(|t| t.get(me)) else { return };
    if t.last_write >= t.last_read && t.writes == 1 {
        arrives(s, idx, now, me, out);
    } else if t.last_read > t.last_write {
        let there: Vec<&CommitRec> = open(s, now).filter(|c| c.files.iter().any(|f| f == path_of(res))).collect();
        tell(s, idx, now, me, &there, Some(path_of(res)), out);
    }
}

/// `me` has something new it changes, or said that it will.
pub fn arrives(s: &State, idx: &Index, now: Ms, me: &str, out: &mut Vec<Body>) {
    let there: Vec<&CommitRec> = open(s, now).collect();
    tell(s, idx, now, me, &there, None, out);
}

/// The session of `o` is over: those who build on what it committed hear that it is done and that nobody
/// is there any more to change it. (In the log it stands for all to see, but no agent reads the log.)
pub fn on_leaving(s: &State, idx: &Index, now: Ms, o: &str, out: &mut Vec<Body>) {
    let mut left: BTreeMap<String, (Vec<String>, OnTop, String)> = BTreeMap::new();
    for c in open(s, now).filter(|c| c.agent.as_deref() == Some(o)) {
        for res in c.files.iter().map(|f| file_res(&c.repo, f)) {
            let readers = s.touches.get(&res).into_iter().flatten().filter(|(me, _)| live(s, me) && !s.same_family(me, o) && behind(s, idx, now, me, c, &res));
            for me in readers.map(|(me, _)| me.clone()).collect::<Vec<_>>() {
                let Some(mine) = on_top(s, idx, now, &me, &res) else { continue };
                let (files, ..) = left.entry(me).or_insert_with(|| (vec![], mine, c.branch.clone()));
                if !files.contains(&res) {
                    files.push(res.clone());
                }
            }
        }
    }
    for (me, (files, mine, branch)) in left {
        // what still waits for it says so in the same line
        if let Some(n) = s.pending_for(&me).into_iter().find(|n| n.kind == KIND && n.refs.iter().any(|r| files.contains(r))) {
            out.push(Body::Notified { n: Notification { id: String::new(), text: format!("{} {OVER}", n.text), ..n.clone() } });
            continue;
        }
        let free: Vec<&String> = files.iter().filter(|r| !taken(s, r, now)).collect();
        let free = if free.is_empty() { String::new() } else { format!(" Nobody is on {} now.", few_files(free)) };
        let text = format!("{} has finished: {} stays as it is on {}, and your {} builds on it{}.{free}", s.agent_label(o), few_files(&files), name(&branch, 100), short(&mine.file), mine.by_way());
        out.push(notify(&me, FINISHED, "info", text, files.into_iter().chain([mine.file]).collect(), format!("{FINISHED}:{me}:{o}")));
    }
}

pub const OVER: &str = "Its session is over: nobody will change it there.";

/// Somebody at work changes the file, holds it or plans to change it.
pub fn taken(s: &State, res: &str, now: Ms) -> bool {
    !changers_on(s, res, now - OVERLAP_WINDOW, now).is_empty()
}

/// The commits of agents that are on their branches only.
fn open(s: &State, now: Ms) -> impl Iterator<Item = &CommitRec> {
    s.commits.iter().filter(move |c| is_open(s, now, c))
}

pub fn is_open(s: &State, now: Ms, c: &CommitRec) -> bool {
    c.agent.is_some() && c.ts >= now - FRESH && s.worktrees.get(&c.worktree).is_some_and(|w| w.branch == c.branch && (w.ahead > 0 || w.unpushed > 0))
}

/// One line for each neighbour with commits in `there` (newest first) that `me` builds on; of `only`
/// this path, if given.
fn tell(s: &State, idx: &Index, now: Ms, me: &str, there: &[&CommitRec], only: Option<&str>, out: &mut Vec<Body>) {
    if !live(s, me) {
        return;
    }
    // the neighbour's copy -> its files, and what of mine builds on the first
    let mut found: BTreeMap<(&str, &str), (Vec<String>, OnTop)> = BTreeMap::new();
    for c in there {
        let Some(by) = c.agent.as_deref().filter(|by| !s.same_family(me, by)) else { continue };
        for f in c.files.iter().filter(|f| only.is_none_or(|o| o == *f)) {
            let res = file_res(&c.repo, f);
            if !behind(s, idx, now, me, c, &res) || told(s, me, &res) {
                continue;
            }
            let Some(mine) = on_top(s, idx, now, me, &res) else { continue };
            let (files, _) = found.entry((&c.worktree, by)).or_insert_with(|| (vec![], mine));
            if !files.contains(&res) {
                files.push(res);
            }
        }
    }
    for ((place, by), (files, mine)) in found {
        let Some(theirs) = s.worktrees.get(place) else { continue };
        let my_copy = folder(s, me, &files[0]).and_then(|w| s.worktrees.get(w));
        let (them, it, how) = if files.len() > 1 { ("them", "older versions", "See them this way") } else { ("it", "an older version", "See it") };
        let see = how_to_see(theirs, my_copy, path_of(&files[0]), false).map(|c| format!(" {how}: {c}.")).unwrap_or_default();
        let text = format!("{} committed {} {}, not merged into your copy, where you read {it}. Your {} builds on {them}{}.{see}", s.agent_label(by), few_files(&files), on(theirs), short(&mine.file), mine.by_way());
        let key = format!("{KIND}:{me}:{place}:{}", files[0]);
        let text = if live(s, by) { text } else { format!("{text} {OVER}") };
        // (it goes with a step on any of these files, its own too)
        out.push(notify(me, KIND, "info", text, files.into_iter().chain([mine.file]).collect(), key));
    }
}

/// `me` read the file in a copy on another branch that has another version, and left it as it is (two
/// changes of one file are an overlap, which is told as such).
fn behind(s: &State, idx: &Index, now: Ms, me: &str, c: &CommitRec, res: &str) -> bool {
    let Some(t) = s.touches.get(res).and_then(|t| t.get(me)) else { return false };
    let Some(mine) = folder(s, me, res).filter(|w| **w != c.worktree) else { return false };
    let version = |w: &str| idx.get(res, w).map(|f| &f.hash);
    let same = version(mine).is_some() && version(mine) == version(&c.worktree);
    t.last_read > 0 && t.last_write < now - OVERLAP_WINDOW && !same && s.worktrees.get(mine).is_some_and(|w| !w.is_on(&c.branch))
}

/// A file that builds on another, and the front of the package it does so through, if it does not name
/// that other one itself.
struct OnTop {
    file: String,
    front: Option<String>,
}

impl OnTop {
    fn by_way(&self) -> String {
        self.front.as_ref().map(|f| format!(" by way of {}", short(f))).unwrap_or_default()
    }
}

/// What `me` changes that builds on the file. By way of a front (`import shop`, and `shop/__init__.py`
/// imports the file) only what it wrote, and it read the file for that (`behind`): the front leads to
/// most of the package.
fn on_top(s: &State, idx: &Index, now: Ms, me: &str, res: &str) -> Option<OnTop> {
    let direct = idx.dependents(res).into_iter().map(|d| d.resource).find(|d| changes(s, now, me, d));
    if let Some(file) = direct {
        return Some(OnTop { file, front: None });
    }
    let takes = |f: &str, front: &str| folder(s, me, f).and_then(|w| idx.get(f, w)).is_some_and(|i| idx.takes_front(i, front));
    idx.fronts(res).into_iter().find_map(|front| {
        let file = idx.importers(front).find(|f| *f != res && wrote(s, now, me, f) && takes(f, front))?;
        Some(OnTop { file: file.clone(), front: Some(front.clone()) })
    })
}

/// `me` changed the file of late, or said that it will.
fn changes(s: &State, now: Ms, me: &str, res: &str) -> bool {
    wrote(s, now, me, res) || s.agents.get(me).is_some_and(|a| says_it_changes(a, res))
}

fn wrote(s: &State, now: Ms, me: &str, res: &str) -> bool {
    s.touches.get(res).and_then(|t| t.get(me)).is_some_and(|t| t.last_write >= now - OVERLAP_WINDOW)
}

/// It heard already that the file is newer elsewhere, or what it offers now: one heads-up is enough to
/// know that, however many branches change it.
fn told(s: &State, me: &str, res: &str) -> bool {
    let by_file = |n: &Notification| n.refs.first().is_some_and(|r| r == res) || n.kind == KIND && n.refs.iter().any(|r| r == res);
    s.notifications.values().any(|n| n.agent == me && (n.kind == KIND || n.kind == "contract_changed") && by_file(n))
}
