//! Code that builds on what an agent changes, on a branch nobody has merged: the mirror of
//! `groundwork.rs`. Whoever removes a function, or makes it do something else, sees the uses in its own
//! copy; those a neighbour committed next door show only when git has merged the two. The neighbour, if
//! it is still there, hears of the change. The one who makes it is there for sure, and hears once what
//! uses the file elsewhere: as soon as it is about to change it, or else when it did.

use crate::contracts::{asks, words, Ask};
use crate::engine::{short, OVERLAP_WINDOW};
use crate::groundwork::{open, FRESH, OVER};
use crate::index::{file_res, path_of, Index};
use crate::model::{Agent, Body, CommitRec, Ms, Notification, State, Touch, Worktree};
use crate::overlap::{folder, says_it_changes};
use crate::reactor::{by_name, few, few_files, live, notify};
use crate::remains::how_to_see;
use crate::words::name;
use std::collections::BTreeSet;

pub const KIND: &str = "built_on";
/// So many times in the time that counts as one work an agent hears that something builds on a file it
/// changes: of a change that breaks something it always hears.
const TO_KNOW: usize = 2;

/// What a neighbour's branch has that uses the file.
struct Use<'a> {
    by: &'a str,
    place: &'a Worktree,
    files: Vec<String>,
    /// what these files import that is new on the branch, too: what a test is a test of
    with: BTreeSet<String>,
    /// the names of the file it uses and, of these, those that `me` removed or changed
    names: BTreeSet<String>,
    broken: BTreeSet<String>,
}

/// `me` read the file. It hears what builds on it when it is about to change it.
pub fn read(s: &State, idx: &Index, now: Ms, me: &str, res: &str, out: &mut Vec<Body>) {
    let Some(a) = s.agents.get(me) else { return };
    let claims = || s.claims.values().any(|c| c.agent == me && c.resource == res);
    if says_it_changes(a, res) || claims() {
        return tell(s, idx, now, me, res, out);
    }
    // what its human asked for names something of the file that the other code uses
    let asked = asked_for(s, a);
    if !asked.is_empty() {
        let mut uses = uses(s, idx, now, me, res);
        uses.retain(|u| u.names.iter().any(|n| asked.contains(n.as_str())));
        say(s, now, me, res, uses, out);
    }
}

/// `me` changes the file, or said that it will.
pub fn tell(s: &State, idx: &Index, now: Ms, me: &str, res: &str, out: &mut Vec<Body>) {
    if by_name(res) && live(s, me) {
        say(s, now, me, res, uses(s, idx, now, me, res), out);
    }
}

/// `me` changed the file: what uses a name that it removed or changed or, if what the file offers is as it
/// was as far as its declarations show, what uses any.
pub fn edited(s: &State, idx: &Index, now: Ms, me: &str, res: &str, out: &mut Vec<Body>) {
    let mine = folder(s, me, res).and_then(|w| idx.get(res, w));
    let mut uses = uses(s, idx, now, me, res);
    uses.retain(|u| !u.broken.is_empty() || mine.zip(idx.get(res, &u.place.path)).is_none_or(|(m, t)| t.exports.is_subset(&m.exports)));
    say(s, now, me, res, uses, out);
}

/// The words of what the agent was asked to do, or its lead was.
fn asked_for<'a>(s: &'a State, a: &'a Agent) -> BTreeSet<&'a str> {
    let lead = s.agents.get(&crate::sessions::agent_id(&a.kind, a.family()));
    let texts = |a: &'a Agent| a.intention.iter().map(|i| i.text.as_str()).chain(a.asked.last().map(String::as_str));
    std::iter::once(a).chain(lead).flat_map(texts).flat_map(words).collect()
}

/// What others committed on branches of their own in the last day that uses `res`, and that the copy
/// of `me` does not have.
fn uses<'a>(s: &'a State, idx: &Index, now: Ms, me: &str, res: &str) -> Vec<Use<'a>> {
    let mut out: Vec<Use> = Vec::new();
    let Some(mine) = folder(s, me, res).and_then(|w| s.worktrees.get(w)) else { return out };
    let there = |c: &&CommitRec| c.worktree != mine.path && c.branch != mine.branch && res.starts_with(&file_res(&c.repo, ""));
    let open: Vec<&CommitRec> = open(s, now).filter(there).collect();
    if open.is_empty() {
        return out;
    }
    // (a branch that changed the file itself fits its own version, which is told as an overlap or as
    // `groundwork`: only what its code uses and `me` took away is news)
    let changed_it: BTreeSet<&String> = open.iter().filter(|c| c.files.iter().any(|f| f == path_of(res))).map(|c| &c.worktree).collect();
    let users: BTreeSet<String> = idx.dependents(res).into_iter().map(|d| d.resource).collect();
    let changes: Vec<_> = s.changes_of(res).filter(|c| c.worktree.as_ref() == Some(&mine.path) && c.stands()).collect();
    let mut seen: BTreeSet<(&str, String)> = BTreeSet::new();
    for c in open {
        let (Some(by), Some(place)) = (c.agent.as_deref(), s.worktrees.get(&c.worktree)) else { continue };
        // (merged where it is to go, it is everybody's with the next pull)
        if s.same_family(me, by) || place.ahead == 0 && place.branch != place.base {
            continue;
        }
        for f in c.files.iter().map(|f| file_res(&c.repo, f)).filter(|f| f != res) {
            if !seen.insert((&place.path, f.clone())) || changed_here(s, now, mine, &f) {
                continue; // (two changes of one file are an overlap, which is told as such)
            }
            let Some(theirs) = idx.get(&f, &place.path) else { continue };
            let known = idx.get(&f, &mine.path);
            let mut names = idx.taken(res, theirs);
            let mut broken: BTreeSet<String> = BTreeSet::new();
            for cc in &changes {
                // (what their copy of the file never had, or has no more, their code does not use)
                let has = |l: &String| idx.get(res, &place.path).is_none_or(|t| t.exports.contains(l));
                let gone: Vec<String> = cc.removed.iter().filter(|l| has(l)).cloned().collect();
                for via in idx.dependents_of_change(res, &gone, &cc.added).into_iter().filter(|d| !gone.is_empty() && d.resource == f).map(|d| d.via) {
                    let asked = |w: &str| crate::api_news::asked_in(idx, res, &f, &via, w, asks(&gone, &cc.added, &cc.exports), &cc.exports);
                    if known.is_none() || asked(&mine.path).is_empty() {
                        broken.extend(asked(&place.path).iter().filter_map(|a| shown(a, &names, theirs.names.is_empty())));
                    }
                }
            }
            if let Some(known) = known {
                let known = idx.taken(res, known);
                names.retain(|n| !known.contains(n));
            }
            names.extend(broken.iter().cloned());
            if names.is_empty() || changed_it.contains(&place.path) && broken.is_empty() || !users.contains(&f) && broken.is_empty() {
                continue;
            }
            let at = out.iter().position(|u| u.place.path == place.path).unwrap_or_else(|| {
                out.push(Use { by, place, files: vec![], with: BTreeSet::new(), names: BTreeSet::new(), broken: BTreeSet::new() });
                out.len() - 1
            });
            // (new there: the copy of `me` has no such file)
            let new = |i: &&String| c.files.contains(i) && idx.get(&file_res(&c.repo, i), &mine.path).is_none();
            out[at].with.extend(theirs.imports.iter().filter(new).map(|i| file_res(&c.repo, i)));
            out[at].files.push(f);
            out[at].names.append(&mut names);
            out[at].broken.append(&mut broken);
        }
    }
    out
}

/// The name that a change asks something of, as its news shows it. Of a file whose text is on another
/// machine (`far`) only the names it imports are known: a change of anything else may be nothing to it.
fn shown(a: &Ask, taken: &BTreeSet<String>, far: bool) -> Option<String> {
    let bare = |n: &str| n.trim_start_matches("impl ").trim_end_matches(['(', '{', '.']).to_string();
    let users: Vec<String> = a.users.iter().map(|u| bare(u)).collect();
    match users.iter().find(|u| taken.contains(*u)) {
        Some(n) => Some(n.clone()),
        None if far => None,
        None => users.into_iter().next().or_else(|| Some("default".into()).filter(|d| taken.contains(d))),
    }
}

/// Somebody changed the file in this copy: what it uses there now says nothing of what it used.
fn changed_here(s: &State, now: Ms, mine: &Worktree, f: &str) -> bool {
    let rel = path_of(f);
    let wrote = |t: &Touch| t.last_write >= now - FRESH && t.worktree.as_ref() == Some(&mine.path);
    let committed = |c: &CommitRec| c.agent.is_some() && c.worktree == mine.path && c.files.iter().any(|x| x == rel);
    mine.dirty.iter().any(|d| d.path == rel) || s.touches.get(f).is_some_and(|t| t.values().any(wrote)) || s.commits.iter().any(committed)
}

/// One line for one file, however many branches use it, and only what `me` was not told.
fn say(s: &State, now: Ms, me: &str, res: &str, mut uses: Vec<Use>, out: &mut Vec<Body>) {
    let key = format!("{KIND}:{me}:{res}");
    let mut heard = s.notifications.values().filter(|n| n.agent == me && n.kind == KIND && n.acked);
    let about: Vec<_> = heard.clone().filter(|n| n.refs.first().is_some_and(|r| r == res)).collect();
    // (of code it heard of, a name that was not among those it uses)
    uses.retain(|u| !about.iter().any(|n| u.files.iter().any(|f| n.refs.contains(f)) && u.broken.iter().all(|b| n.text.contains(&format!("`{b}`")))));
    let breaks = uses.iter().any(|u| !u.broken.is_empty());
    if breaks {
        uses.retain(|u| !u.broken.is_empty());
    } else if !about.is_empty() || heard.by_ref().filter(|n| n.severity == "info" && n.created >= now - OVERLAP_WINDOW).count() >= TO_KNOW {
        return;
    }
    let Some(first) = uses.first() else { return };
    let mine = folder(s, me, res).and_then(|w| s.worktrees.get(w));
    let there = live(s, first.by);
    let names: Vec<String> = if breaks { &first.broken } else { &first.names }.iter().map(|n| format!("`{}`", name(n, 80))).collect();
    let with: Vec<&String> = first.with.iter().filter(|w| !first.files.contains(w)).collect();
    let mut text = format!(
        "{}, which {}, committed {}{} on {}, not merged into your copy. It uses {} of {}",
        s.agent_label(first.by),
        if there { "is at work" } else { "has finished" },
        few_files(&first.files),
        if with.is_empty() { String::new() } else { format!(" (with {}, which {})", few_files(with), if first.files.len() == 1 { "it imports" } else { "they import" }) },
        name(&first.place.branch, 100),
        few(&names),
        short(res),
    );
    text += if breaks { ", which you removed or changed: merged, the two break." } else { ". If you change what that is or does, the two must still fit when they are merged." };
    match how_to_see(first.place, mine, path_of(&first.files[0]), false) {
        Some(see) => text += &format!(" See it: {see}."),
        None => text += " Its copy is on another machine.",
    }
    if breaks {
        text += &format!(" {} Keep what it uses, bring that branch into yours and adapt it, or say in your answer that the two must be fitted.", if there { "They will be told." } else { OVER });
    }
    if uses.len() > 1 {
        let more: Vec<String> = uses[1..].iter().map(|u| name(&u.place.branch, 60)).collect();
        text += &format!(" So does code on {} more branch{}: {}.", more.len(), if more.len() == 1 { "" } else { "es" }, few(&more));
    }
    // (that they will be told is said here, with what they have)
    let at_work: Vec<String> = uses.iter().filter(|u| live(s, u.by)).map(|u| s.agent_label(u.by)).collect();
    let covered = |n: &Notification| n.kind == "impact" && n.agent == me && n.text.split_once(" affects ").and_then(|(_, t)| t.split_once(": they")).is_some_and(|(who, _)| who.split(", ").all(|w| at_work.iter().any(|a| a == w)));
    if breaks {
        out.retain(|b| !matches!(b, Body::Notified { n } if covered(n)));
    }
    let refs = std::iter::once(res.to_string()).chain(uses.iter().flat_map(|u| u.files.iter().cloned())).collect::<Vec<_>>();
    out.push(notify(me, KIND, if breaks { "warn" } else { "info" }, text, refs, key));
}

/// The branches of `repo` with work of the last day that is not merged and that nobody at work here is
/// on: what an agent alone in the repository would take for nothing. As one line.
pub fn waiting(s: &State, now: Ms, me: &Agent) -> Option<String> {
    let mut found: Vec<(&Worktree, &str, BTreeSet<&String>)> = Vec::new();
    let at_work = |w: &Worktree| s.active_agents().any(|a| a.worktree.as_ref() == Some(&w.path));
    for c in s.commits.iter().filter(|c| c.ts >= now - FRESH && Some(&c.repo) == me.repo.as_ref()) {
        // (a commit without an agent may have come with a pull, and is no work of this branch)
        let Some(by) = c.agent.as_deref() else { continue };
        let Some(w) = s.worktrees.get(&c.worktree).filter(|w| w.branch == c.branch && w.ahead > 0) else { continue };
        if Some(&w.path) == me.worktree.as_ref() || me.branch.as_ref() == Some(&w.branch) {
            continue;
        }
        match found.iter_mut().find(|(x, ..)| x.path == w.path) {
            Some((.., files)) => files.extend(&c.files),
            None if at_work(w) => {}
            None => found.push((w, by, c.files.iter().collect())),
        }
    }
    let rows: Vec<String> = found.iter().map(|(w, by, files)| {
        let files: Vec<String> = files.iter().map(|f| name(f, 100)).collect();
        format!("{} ({}: {})", name(&w.branch, 60), s.agent_label(by), few(&files))
    }).collect();
    (!rows.is_empty()).then(|| format!("Committed in the last day and not merged: {}. You hear of it when it uses what you change.", few(&rows)))
}
