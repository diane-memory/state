//! Code that builds on what an agent changes, on a branch nobody has merged: the mirror of
//! `groundwork.rs`. Whoever removes a function, or makes it do something else, sees the uses in its own
//! copy; those a neighbour committed next door show only when git has merged the two. The neighbour, if
//! it is still there, hears of the change. The one who makes it is there for sure, and hears once what
//! uses the file elsewhere: as soon as it is about to change it, or else when it did.

use crate::analyze::{exported_name, FileInfo};
use crate::contracts::{asks, route_path, words, Ask};
use crate::engine::{short, Engine, OVERLAP_WINDOW};
use crate::groundwork::{is_open, FRESH, OVER};
use crate::index::{file_res, path_of, Index};
use crate::model::{now_ms, Agent, Body, CommitRec, ContractChange, Ms, Notification, State, Touch, Worktree};
use crate::overlap::{folder, says_it_changes};
use crate::reactor::{agents_on, by_name, few, few_files, live, notify};
use crate::remains::{how_to_see, on};
use crate::words::name;
use std::collections::{BTreeSet, HashMap, HashSet};

pub const KIND: &str = "built_on";
/// So many times in the time that counts as one work an agent hears that something builds on a file it
/// changes: of a change that breaks something it always hears.
const TO_KNOW: usize = 2;

/// What a neighbour's branch has that uses the file.
struct Use<'a> {
    by: &'a str,
    place: &'a Worktree,
    parts: Vec<Part>,
}

/// One file of it.
struct Part {
    file: String,
    /// what it imports that is new on the branch, too: what a test is a test of
    with: BTreeSet<String>,
    /// the names of the changed file it uses and, of these, those that `me` removed or changed
    names: BTreeSet<String>,
    broken: BTreeSet<String>,
    /// of the broken ones, those that `me` has no more under that name
    gone: BTreeSet<String>,
    /// it names none of them: its author read the changed file, and it uses the front of the package
    /// (`import shop`) that imports that
    front: Option<String>,
    /// somebody else did, in the folder it shares with `me`
    not_mine: bool,
}

impl Use<'_> {
    fn files(&self) -> Vec<&String> {
        self.parts.iter().map(|p| &p.file).collect()
    }
    fn all(&self, of: fn(&Part) -> &BTreeSet<String>) -> BTreeSet<&String> {
        self.parts.iter().flat_map(of).collect()
    }
}

/// `me` read the file. It hears what builds on it when it is about to change it.
pub fn read(s: &State, idx: &Index, now: Ms, me: &str, res: &str, out: &mut Vec<Body>) {
    let Some(a) = s.agents.get(me) else { return };
    let claims = || s.claims.values().any(|c| c.agent == me && c.resource == res);
    if says_it_changes(a, res) || claims() {
        return tell(s, idx, now, me, res, out);
    }
    // what its human asked for names something of the file that the other code uses
    let mut uses = uses(s, idx, now, me, res);
    if !uses.is_empty() {
        let asked = asked_for(s, a);
        uses.retain(|u| u.all(|p| &p.names).iter().any(|n| asked.contains(n.as_str())));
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
    uses.retain(|u| !u.all(|p| &p.broken).is_empty() || mine.zip(idx.get(res, &u.place.path)).is_none_or(|(m, t)| t.exports.is_subset(&m.exports)));
    say(s, now, me, res, uses, out);
}

/// The words of what the agent was asked to do, or its lead was.
fn asked_for<'a>(s: &'a State, a: &'a Agent) -> BTreeSet<&'a str> {
    let texts = |a: &'a Agent| a.intention.iter().map(|i| i.text.as_str()).chain(a.asked.last().map(String::as_str));
    std::iter::once(a).chain(s.lead_of(a)).flat_map(texts).flat_map(words).collect()
}

/// What others committed on branches of their own in the last day that uses `res`, and that the copy
/// of `me` does not have.
fn uses<'a>(s: &'a State, idx: &Index, now: Ms, me: &str, res: &str) -> Vec<Use<'a>> {
    let mut out: Vec<Use> = Vec::new();
    let Some(mine) = folder(s, me, res).and_then(|w| s.worktrees.get(w)) else { return out };
    // (this runs with every step, and mostly nothing builds on the file that is another next door: so
    // the index says first which copies have such a file, and only their commits are looked at)
    let ahead = |w: &str| s.worktrees.get(w).is_some_and(|w| w.repo == mine.repo && (w.ahead > 0 || w.unpushed > 0));
    if !s.worktrees.keys().any(|w| *w != mine.path && ahead(w)) {
        return out;
    }
    let changes: Vec<_> = s.changes_of(res).filter(|c| c.worktree.as_ref() == Some(&mine.path) && c.stands()).collect();
    let users: BTreeSet<String> = idx.dependents(res).into_iter().map(|d| d.resource).collect();
    let of_change = changes.iter().filter(|c| !c.removed.is_empty()).flat_map(|c| idx.dependents_of_change(res, &c.removed, &c.added)).map(|d| d.resource);
    let all: BTreeSet<String> = of_change.chain(users.iter().cloned()).filter(|f| f != res).collect();
    let mut elsewhere: HashMap<&str, HashSet<&str>> = HashMap::new();
    for f in &all {
        for w in idx.other_versions(f, &mine.path).filter(|w| ahead(w)) {
            elsewhere.entry(w).or_default().insert(path_of(f));
        }
    }
    let fronts = idx.fronts(res);
    let has_read = |a: &str| s.touches.get(res).and_then(|t| t.get(a)).is_some_and(|t| t.last_read > 0);
    let front_of = |by: &str, f: &FileInfo| fronts.iter().find(|front| idx.takes_front(f, front)).filter(|_| has_read(by)).map(|f| f.to_string());
    if !fronts.is_empty() {
        for c in s.commits.iter().filter(|c| c.worktree != mine.path && c.repo == mine.repo && ahead(&c.worktree)) {
            let Some(by) = c.agent.as_deref().filter(|a| has_read(a)) else { continue };
            let through = |f: &&String| idx.get(&file_res(&c.repo, f), &c.worktree).is_some_and(|i| front_of(by, i).is_some());
            for f in c.files.iter().filter(|f| *f != path_of(res)).filter(through) {
                elsewhere.entry(&c.worktree).or_default().insert(f);
            }
        }
    }
    if elsewhere.is_empty() {
        return out;
    }
    let repo = file_res(&mine.repo, "");
    let there = |c: &&CommitRec| elsewhere.contains_key(c.worktree.as_str()) && !mine.is_on(&c.branch) && c.repo == mine.repo && res.starts_with(&repo);
    let open: Vec<&CommitRec> = s.commits.iter().filter(there).filter(|c| is_open(s, now, c)).collect();
    // (a branch that changed the file itself fits its own version, which is told as an overlap or as
    // `groundwork`: only what its code uses and `me` took away is news)
    let changed_it: BTreeSet<&String> = open.iter().filter(|c| c.files.iter().any(|f| f == path_of(res))).map(|c| &c.worktree).collect();
    let offer = idx.offer(res);
    fn named(l: &String) -> Option<&str> {
        exported_name(l).or(route_path(l))
    }
    let still: BTreeSet<&str> = idx.get(res, &mine.path).into_iter().flat_map(|f| &f.exports).filter_map(named).collect();
    let lost: BTreeSet<&str> = changes.iter().flat_map(|c| &c.removed).filter_map(named).filter(|n| !still.contains(n)).collect();
    // what the changes in the copy of `me` took from the version a neighbour has, and whom it reaches how
    // (what their copy of the file never had, or has no more, their code does not use)
    let taken_from = |place: &Worktree| -> Vec<_> {
        let theirs = idx.get(res, &place.path);
        let gone = |cc: &ContractChange| cc.removed.iter().filter(|l| theirs.is_none_or(|t| t.exports.contains(*l))).cloned().collect::<Vec<String>>();
        changes.iter().map(|cc| (*cc, gone(cc))).filter(|(_, gone)| !gone.is_empty()).map(|(cc, gone)| (cc, idx.dependents_of_change(res, &gone, &cc.added), gone)).collect()
    };
    let mut took: HashMap<&str, Vec<_>> = HashMap::new();
    let mut seen: BTreeSet<(&str, String)> = BTreeSet::new();
    for c in open {
        let (Some(by), Some(place)) = (c.agent.as_deref(), s.worktrees.get(&c.worktree)) else { continue };
        // (merged where it is to go, it is everybody's with the next pull)
        if s.same_family(me, by) || place.ahead == 0 && place.branch != place.base {
            continue;
        }
        for f in c.files.iter().filter(|f| elsewhere[place.path.as_str()].contains(f.as_str())).map(|f| file_res(&c.repo, f)) {
            if !seen.insert((&place.path, f.clone())) {
                continue;
            }
            let Some(theirs) = idx.get(&f, &place.path) else { continue };
            let known = idx.get(&f, &mine.path);
            // (most changes of a file leave its imports alone)
            let all = |f: &FileInfo| f.uses.values().any(|n| n.contains("*"));
            if changes.is_empty() && known.is_some_and(|k| k.uses == theirs.uses && !all(theirs)) {
                continue;
            }
            if changed_here(s, now, mine, &f) {
                continue; // (two changes of one file are an overlap, which is told as such)
            }
            let mut names = idx.taken(res, &offer, theirs);
            let mut broken: BTreeSet<String> = BTreeSet::new();
            let mut not_mine = false;
            for (cc, reaches, gone) in took.entry(&place.path).or_insert_with(|| taken_from(place)) {
                for via in reaches.iter().filter(|d| d.resource == f).map(|d| &d.via) {
                    let asked = |w: &str| crate::api_news::asked_in(idx, res, &f, via, w, asks(gone, &cc.added, &cc.exports), cc, &cc.exports);
                    if known.is_none() || asked(&mine.path).is_empty() {
                        let before = broken.len();
                        broken.extend(asked(&place.path).iter().filter_map(|a| shown(a, &names, theirs.names.is_empty())));
                        not_mine |= broken.len() > before && cc.agent.as_deref().is_some_and(|a| !s.same_family(a, me));
                    }
                }
            }
            if let Some(known) = known {
                let known = idx.taken(res, &offer, known);
                names.retain(|n| !known.contains(n));
            }
            names.extend(broken.iter().cloned());
            // (words of its text that are names of the file, too, say nothing where it has no link to it)
            let front = if broken.is_empty() && !users.contains(&f) { front_of(by, theirs) } else { None };
            if front.is_some() {
                names.clear();
            }
            if names.is_empty() && front.is_none() || broken.is_empty() && (changed_it.contains(&place.path) || front.is_none() && !users.contains(&f)) {
                continue;
            }
            // (new there: the copy of `me` has no such file)
            let new = |i: &&String| c.files.contains(i) && idx.get(&file_res(&c.repo, i), &mine.path).is_none();
            let with = theirs.imports.iter().filter(new).map(|i| file_res(&c.repo, i)).collect();
            let gone = broken.iter().filter(|n| lost.contains(n.as_str())).cloned().collect();
            let part = Part { file: f, with, names, broken, gone, front, not_mine };
            match out.iter_mut().find(|u| u.place.path == place.path) {
                Some(u) => u.parts.push(part),
                None => out.push(Use { by, place, parts: vec![part] }),
            }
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
    if uses.is_empty() {
        return;
    }
    let key = format!("{KIND}:{me}:{res}");
    let mut heard = s.notifications.values().filter(|n| n.agent == me && n.kind == KIND && n.acked);
    let about: Vec<_> = heard.clone().filter(|n| n.refs.first().is_some_and(|r| r == res)).collect();
    // (of code it heard of, a name that was not among those it uses)
    uses.retain(|u| !about.iter().any(|n| u.files().iter().any(|f| n.refs.contains(f)) && u.all(|p| &p.broken).iter().all(|b| n.text.contains(&format!("`{b}`")))));
    let breaks = uses.iter().any(|u| !u.all(|p| &p.broken).is_empty());
    if breaks {
        uses.iter_mut().for_each(|u| u.parts.retain(|p| !p.broken.is_empty()));
        uses.retain(|u| !u.parts.is_empty());
    } else if !about.is_empty() || heard.by_ref().filter(|n| n.severity == "info" && n.created >= now - OVERLAP_WINDOW).count() >= TO_KNOW {
        return;
    }
    let Some(first) = uses.first() else { return };
    let mine = folder(s, me, res).and_then(|w| s.worktrees.get(w));
    let there = live(s, first.by);
    let names: Vec<String> = first.all(if breaks { |p| &p.broken } else { |p| &p.names }).iter().map(|n| format!("`{}`", name(n, 80))).collect();
    let files = first.files();
    let with: Vec<&String> = first.all(|p| &p.with).into_iter().filter(|w| !files.contains(w)).collect();
    let mut text = format!(
        "{}, which {}, committed {}{} {}, not merged into your copy. It uses {}",
        s.agent_label(first.by),
        if !there { "has finished" } else if s.agents.get(first.by).is_some_and(|a| a.status == "active") { "is at work" } else { "has stopped for now" },
        few_files(files.iter().copied()),
        if with.is_empty() { String::new() } else { format!(" (with {}, which {})", few_files(with), if files.len() == 1 { "it imports" } else { "they import" }) },
        on(first.place),
        match first.parts.iter().find_map(|p| p.front.as_ref()).filter(|_| names.is_empty()) {
            Some(front) => format!("{}, which builds on {}", short(front), short(res)),
            None => format!("{} of {}", few(&names), short(res)),
        },
    );
    let what = if first.place.detached() { "commit" } else { "branch" };
    if breaks {
        // (a changed declaration may take all that the old one took: State does not compile the two)
        let (did, comes) = match first.all(|p| &p.gone).len() {
            0 => ("changed", "may not fit"),
            n if n == names.len() => ("removed", "break"),
            _ => ("removed or changed", "break"),
        };
        text += &if first.parts.iter().any(|p| p.not_mine) { format!(", {did} in your copy: merged, the two {comes}.") } else { format!(", which you {did}: merged, the two {comes}.") };
    } else {
        text += ". If you change what that is or does, the two must still fit when they are merged.";
        // (who finds that they do not, and that nobody is there, would only report it)
        if !there {
            text += &format!(" {OVER} So bring that {what} into yours then, and adapt it.");
        }
    }
    match how_to_see(first.place, mine, path_of(files[0]), false) {
        Some(see) => text += &format!(" See it: {see}."),
        None => text += " Its copy is on another machine.",
    }
    if breaks {
        // (whoever has not worked on it for hours is not linked to it any more, and hears of no change)
        let told = || files.iter().any(|f| agents_on(s, f, now - OVERLAP_WINDOW, now).contains_key(first.by));
        let they = if !there { OVER } else if told() { "They will be told." } else { "They are not told of it: tell them with state_tell." };
        text += &format!(" {they} Keep what it uses, bring that {what} into yours and adapt it, or say in your answer that the two must be fitted.");
    }
    if uses.len() > 1 {
        let more: Vec<String> = uses[1..].iter().map(|u| label(u.place)).collect();
        text += &format!(" So does code on {} more branch{}: {}.", more.len(), if more.len() == 1 { "" } else { "es" }, few(&more));
    }
    // (that they will be told is said here, with what they have)
    let at_work: Vec<String> = uses.iter().filter(|u| live(s, u.by)).map(|u| s.agent_label(u.by)).collect();
    let covered = |n: &Notification| n.kind == "impact" && n.agent == me && n.text.split_once(" affects ").and_then(|(_, t)| t.split_once(": they")).is_some_and(|(who, _)| who.split(", ").all(|w| at_work.iter().any(|a| a == w)));
    if breaks {
        out.retain(|b| !matches!(b, Body::Notified { n } if covered(n)));
    }
    let refs = std::iter::once(res.to_string()).chain(uses.iter().flat_map(|u| u.files().into_iter().cloned())).collect::<Vec<_>>();
    out.push(notify(me, KIND, if breaks { "warn" } else { "info" }, text, refs, key));
}

/// A branch by its name, a copy on none by that of its folder.
fn label(w: &Worktree) -> String {
    name(if w.detached() { &w.name } else { &w.branch }, 60)
}

/// How many of the branches that wait are looked at with git, and of how many files each.
const LOOK: usize = 8;
const LOOK_FILES: usize = 200;

/// The branches of the agent's repository with work of the last day that is not merged and that nobody
/// at work here is on: what an agent alone in the repository would take for nothing. As one line.
/// Asks git, so not to be called with the state at hand.
pub fn waiting(engine: &Engine, agent: &str, met: Option<&Agent>) -> Option<String> {
    let mut found = engine.read(|s| s.agents.get(agent).or(met).map(|me| unmerged(s, now_ms(), me)).unwrap_or_default());
    // (squashed or rebased, a branch counts as ahead for ever)
    // (side by side: the start of a session waits for this)
    let look = &found[..found.len().min(LOOK)];
    let gone: Vec<bool> = std::thread::scope(|t| {
        let asked: Vec<_> = look.iter().map(|w| std::thread::Builder::new().spawn_scoped(t, || landed(engine, w))).collect();
        // (one that could not start has not looked)
        asked.into_iter().map(|a| a.is_ok_and(|a| a.join().unwrap_or(false))).collect()
    });
    let mut gone = gone.into_iter();
    found.retain(|_| !gone.next().unwrap_or(false));
    let rows: Vec<String> = found.into_iter().map(|w| w.said).collect();
    (!rows.is_empty()).then(|| format!("Committed in the last day and not merged: {}. You hear of it when it uses what you change.", few(&rows)))
}

struct Waits {
    place: String,
    base: String,
    files: BTreeSet<String>,
    said: String,
}

/// Whether the base has these files as the branch has them.
fn landed(engine: &Engine, w: &Waits) -> bool {
    if engine.remote || w.base.is_empty() || w.files.len() > LOOK_FILES {
        return false;
    }
    // (names with brackets or stars are names)
    let mut args = vec!["--literal-pathspecs", "diff", "--quiet", &w.base, "HEAD", "--"];
    args.extend(w.files.iter().map(String::as_str));
    crate::git::git(&engine.real(&w.place), &args).is_some()
}

fn unmerged(s: &State, now: Ms, me: &Agent) -> Vec<Waits> {
    let mut found: Vec<(&Worktree, &str, BTreeSet<&String>)> = Vec::new();
    let at_work = |w: &Worktree| s.active_agents().any(|a| a.worktree.as_ref() == Some(&w.path));
    for c in s.commits.iter().filter(|c| c.ts >= now - FRESH && Some(&c.repo) == me.repo.as_ref()) {
        // (a commit without an agent may have come with a pull, and is no work of this branch)
        let Some(by) = c.agent.as_deref() else { continue };
        let Some(w) = s.worktrees.get(&c.worktree).filter(|w| w.branch == c.branch && w.ahead > 0) else { continue };
        if Some(&w.path) == me.worktree.as_ref() || me.branch.as_ref().is_some_and(|b| w.is_on(b)) {
            continue;
        }
        match found.iter_mut().find(|(x, ..)| x.path == w.path) {
            Some((.., files)) => files.extend(&c.files),
            None if at_work(w) => {}
            None => found.push((w, by, c.files.iter().collect())),
        }
    }
    let said = |w: &Worktree, by: &str, files: &BTreeSet<&String>| format!("{} ({}: {})", label(w), s.agent_label(by), few(&files.iter().map(|f| name(f, 100)).collect::<Vec<_>>()));
    found.into_iter().map(|(w, by, files)| Waits { place: w.path.clone(), base: w.base.clone(), said: said(w, by, &files), files: files.into_iter().cloned().collect() }).collect()
}
