//! A change to a file's public API as a record that adds up: every edit an author makes to one file
//! in one copy extends the same record, which says what that author changed since the file was as
//! others know it, and when each line of it came. What of a record is news to an agent depends on
//! the agent's own copy (`ContractChange::news`). Functions of their arguments only: `State::apply`
//! folds with them, and a replay must give the same state. How a record goes on (`folded`) and what
//! an agent is told of one export (`told`), with what they call, are proved in Rattle
//! (`verified/guarantees/changes`); `src/changes_test.rs` checks that the copy there is this one.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// An author who comes back to a file after this long starts another change.
pub const CHANGE_WINDOW: i64 = 2 * 3600_000;
/// How many lines of versions in between a change keeps, next to those of the last edit.
const MAX_UNDONE: usize = 200;

/// What one author changed in the public API of a file, in one copy of it. `removed` and `added`
/// are the difference between the version before the first edit and the last one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContractChange {
    pub agent: Option<String>,
    pub worktree: Option<String>,
    pub ts: i64,
    pub seq: u64,
    pub removed: Vec<String>,
    pub added: Vec<String>,
    pub contract: Option<String>,
    pub exports: Vec<String>,
    /// who was told of the change
    pub notified: BTreeSet<String>,
    /// the event the change began with: its name, for the keys of the news about it
    #[serde(default)]
    pub first: u64,
    /// the branch it was made on
    #[serde(default)]
    pub branch: String,
    /// the event each line of `removed` and `added` came with
    #[serde(default)]
    pub since: BTreeMap<String, u64>,
    /// what an earlier edit of the change did and a later one took back or changed again
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub undone: BTreeMap<String, Undone>,
    /// the last event of the change each agent was told of
    #[serde(default)]
    pub told: BTreeMap<String, u64>,
    /// the last event of the change in the news each agent has seen
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub heard: BTreeMap<String, u64>,
}

/// A line that a change took out and that is back, or that it brought and that is gone again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Undone {
    /// the event that did it, and the one that took it back
    pub from: u64,
    pub to: u64,
    pub back: bool,
}

/// Which export a line of an API is about: the line without how it is declared and what follows
/// its name. `export async function pay(card)` → `function pay`.
pub fn subject(line: &str) -> &str {
    let mut l = line.trim();
    loop {
        let before = l;
        for word in ["export ", "default ", "declare ", "abstract ", "async ", "pub "] {
            l = l.strip_prefix(word).unwrap_or(l);
        }
        if let Some((_, rest)) = l.strip_prefix("pub(").and_then(|r| r.split_once(") ")) {
            l = rest;
        }
        if l == before {
            break;
        }
    }
    // a method after its owner: `func (s *Store) Get(…)`, `impl Store: pub fn get(…)`
    let owner = l.find(": ").filter(|i| l[..*i].rsplit("::").next().is_some_and(|o| o.starts_with("impl ") || o.starts_with("trait ")));
    let from = if l.starts_with("func (") { l.find(')').map(|i| i + 1).unwrap_or(0) } else { owner.map(|i| i + 2).unwrap_or(0) };
    let end = l[from..].find(['(', '{', '<', '=', ':']).map(|i| from + i).unwrap_or(l.len());
    l[..end].trim()
}

/// One edit of a file's API, as the log has it.
pub struct Edit<'a> {
    pub agent: &'a Option<String>,
    pub worktree: &'a Option<String>,
    pub branch: &'a str,
    pub ts: i64,
    pub seq: u64,
    pub removed: &'a [String],
    pub added: &'a [String],
    pub contract: &'a Option<String>,
    pub exports: &'a [String],
}

/// A line of a file's API, and the export it is about (`subject`).
#[derive(Clone, Copy)]
pub struct Line<'a> {
    pub text: &'a str,
    pub about: &'a str,
}

fn lines(lines: &[String]) -> Vec<Line<'_>> {
    lines.iter().map(|l| Line { text: l, about: subject(l) }).collect()
}

/// The texts of `lines`, to look one up.
pub fn texts<'a>(lines: &[Line<'a>]) -> BTreeSet<&'a str> {
    let mut all = BTreeSet::new();
    for l in lines {
        all.insert(l.text);
    }
    all
}

/// Whether `line` is one of `lines`.
pub fn is_in(lines: &[String], line: &str) -> bool {
    for l in lines {
        if l.as_str() == line {
            return true;
        }
    }
    false
}

/// What a change has taken out of a file's API and what it has put in, after one more edit of its
/// author, which took out `gone`, put in `new` and left the file with `exports` (None: the log does
/// not say). It is the difference between the file before the first edit and after this one. Where
/// others changed the file in between, no line that is there counts as taken out, none that is not
/// as put in, and what the author did to an export whose new line someone else took out is theirs.
pub fn folded<'a>(removed: &[Line<'a>], added: &[Line<'a>], gone: &[Line<'a>], new: &[Line<'a>], exports: Option<&[String]>) -> (Vec<&'a str>, Vec<&'a str>) {
    let (was_removed, was_added) = (texts(removed), texts(added));
    let (taken, mut back, mut lost, mut theirs) = (texts(gone), texts(new), texts(gone), BTreeSet::new());
    if let Some(exports) = exports {
        for l in removed {
            if !back.contains(l.text) && is_in(exports, l.text) {
                back.insert(l.text);
            }
        }
        for l in added {
            if !taken.contains(l.text) && !is_in(exports, l.text) {
                lost.insert(l.text);
                theirs.insert(l.about);
            }
        }
    }
    (side(removed, &back, &theirs, gone, &was_added), side(added, &lost, &BTreeSet::new(), new, &was_removed))
}

/// One side of a change after an edit, each line once: the lines of `was` that are not `over` and
/// not about an export that is `theirs`, then those of the edit that do not undo the other side.
pub fn side<'a>(was: &[Line<'a>], over: &BTreeSet<&'a str>, theirs: &BTreeSet<&'a str>, edit: &[Line<'a>], other: &BTreeSet<&'a str>) -> Vec<&'a str> {
    let (mut out, mut have) = (Vec::new(), BTreeSet::new());
    for l in was {
        if !over.contains(l.text) && !theirs.contains(l.about) && have.insert(l.text) {
            out.push(l.text);
        }
    }
    for l in edit {
        if !other.contains(l.text) && have.insert(l.text) {
            out.push(l.text);
        }
    }
    out
}

/// Those of `lines` that `copy` has, or with `has` false those it has not.
pub fn those<'a>(lines: &[&'a str], copy: &BTreeSet<String>, has: bool) -> Vec<&'a str> {
    let mut out = Vec::new();
    for l in lines {
        if copy.contains(*l) == has {
            out.push(*l);
        }
    }
    out
}

/// What an agent is told of one export of a change that took out the lines `gone` and put in `new`,
/// as (removed, added). `now`: the changed copy today; `mine`: the agent's own; `past`, `heard`: the
/// lines its copy has moved on from, and those it heard of while they lasted; `has`, `there`:
/// whether its copy, and the changed one, have the export at all.
pub fn told<'a>(gone: &[&'a str], new: &[&'a str], now: Option<&BTreeSet<String>>, mine: Option<&BTreeSet<String>>, past: &BTreeSet<String>, heard: &BTreeSet<String>, has: bool, there: bool) -> (Vec<&'a str>, Vec<&'a str>) {
    if let Some(now) = now {
        // taken back there, or changed again by someone else
        if !those(new, now, false).is_empty() || !those(gone, now, true).is_empty() {
            return (Vec::new(), Vec::new());
        }
    }
    let Some(mine) = mine else {
        return (gone.to_vec(), new.to_vec());
    };
    // the copy had the new version, and has a later one
    if !those(new, past, true).is_empty() && those(&those(new, past, false), mine, false).is_empty() {
        return (Vec::new(), Vec::new());
    }
    let lacks = those(new, mine, false);
    let mut lost = those(gone, if has { mine } else { heard }, true);
    if has && lost.is_empty() {
        // it has another version of the export: the new one, or one the change did not touch
        if (new.is_empty() && there) || (!new.is_empty() && lacks.is_empty()) {
            return (Vec::new(), Vec::new());
        }
        lost = gone.to_vec();
    }
    (lost, lacks)
}

impl ContractChange {
    /// Whether `e` goes on with this change: the same author in the same copy, not hours later,
    /// and not on another branch checked out there meanwhile (unless the edits came along).
    fn goes_on(&self, e: &Edit) -> bool {
        if self.agent != *e.agent || self.worktree != *e.worktree || self.ts < e.ts - CHANGE_WINDOW {
            return false;
        }
        let base = |l: &String| e.removed.contains(l) || e.exports.contains(l) && !e.added.contains(l);
        self.branch.is_empty() || e.branch.is_empty() || self.branch == e.branch || self.added.iter().all(base) && !self.removed.iter().any(base)
    }

    fn after(prev: Option<ContractChange>, e: &Edit) -> ContractChange {
        let p = prev.unwrap_or_else(|| ContractChange { first: e.seq, ..Default::default() });
        // (no contract: the file has no API; one without its lines is from a log that does not say)
        let exports = (e.contract.is_none() || !e.exports.is_empty()).then_some(e.exports);
        let (removed, added) = folded(&lines(&p.removed), &lines(&p.added), &lines(e.removed), &lines(e.added), exports);
        let own = |lines: Vec<&str>| lines.into_iter().map(String::from).collect::<Vec<String>>();
        let (removed, added) = (own(removed), own(added));
        let was: BTreeSet<&String> = p.removed.iter().chain(&p.added).collect();
        let came = |l: &String| p.since.get(l).copied().unwrap_or(if was.contains(l) { p.seq } else { e.seq });
        let since: BTreeMap<String, u64> = removed.iter().chain(&added).map(|l| (l.clone(), came(l))).collect();
        let mut undone = p.undone;
        undone.retain(|l, _| !since.contains_key(l));
        // (a file written anew again and again leaves a version of every line each time)
        if undone.len() > MAX_UNDONE {
            let mut ends: Vec<u64> = undone.values().map(|u| u.to).collect();
            ends.sort_unstable();
            let old = ends[ends.len() - MAX_UNDONE];
            undone.retain(|_, u| u.to > old);
        }
        for (lines, by, back) in [(&p.removed, e.added, true), (&p.added, e.removed, false)] {
            let by: BTreeSet<&String> = by.iter().collect();
            undone.extend(lines.iter().filter(|l| by.contains(l)).map(|l| (l.clone(), Undone { from: p.since.get(l).copied().unwrap_or(p.seq), to: e.seq, back })));
        }
        ContractChange {
            agent: e.agent.clone(),
            worktree: e.worktree.clone(),
            ts: e.ts,
            seq: e.seq,
            contract: e.contract.clone(),
            exports: e.exports.to_vec(),
            notified: p.notified,
            first: p.first,
            branch: if e.branch.is_empty() { p.branch } else { e.branch.to_string() },
            told: p.told,
            heard: p.heard,
            removed,
            added,
            since,
            undone,
        }
    }

    /// What a version of the changed copy with the exports `now` takes back of the change, as the
    /// (removed, added) of an edit that would do it: exports that are as they were before it.
    pub fn undone_by(&self, now: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
        let back = |what: &str| {
            let mut was = self.removed.iter().filter(|l| subject(l) == what).peekable();
            if was.peek().is_some() { was.any(|l| now.contains(l)) } else { !now.iter().any(|l| subject(l) == what) }
        };
        let removed = self.added.iter().filter(|l| !now.contains(*l) && back(subject(l))).cloned().collect();
        let added = self.removed.iter().filter(|l| now.contains(*l)).cloned().collect();
        (removed, added)
    }

    /// Whether anything is left of the change (its author may have taken it all back).
    pub fn stands(&self) -> bool {
        !self.removed.is_empty() || !self.added.is_empty()
    }

    /// The change as (removed, added) when the changed copy has the exports `now`, for an agent
    /// that may have built on any version it was told of: the lines that are not there any more,
    /// and what is there in their place, whoever made it.
    pub fn as_it_is(&self, now: &BTreeSet<String>, agent: &str) -> (Vec<String>, Vec<String>) {
        let told = self.told_up_to(agent).unwrap_or(0);
        // of the versions in between, the last it was told of
        let mut last: BTreeMap<&str, (&String, u64)> = BTreeMap::new();
        for (l, u) in self.undone.iter().filter(|(l, u)| u.from <= told && !now.contains(*l)) {
            let at = last.entry(subject(l)).or_insert((l, u.to));
            if u.to > at.1 {
                *at = (l, u.to);
            }
        }
        let gone = self.removed.iter().chain(&self.added).filter(|l| !now.contains(*l) && !last.contains_key(subject(l))).chain(last.values().map(|(l, _)| *l));
        let about: BTreeSet<&str> = self.removed.iter().chain(&self.added).chain(self.undone.keys()).map(|l| subject(l)).collect();
        (gone.cloned().collect(), now.iter().filter(|l| about.contains(subject(l)) && !self.removed.contains(l)).cloned().collect())
    }

    /// The exports that the last edit brought back to where they were before the change: their
    /// lines, and the event each had come with.
    pub fn taken_back(&self) -> Vec<(u64, String)> {
        let left: BTreeSet<&str> = self.removed.iter().chain(&self.added).map(|l| subject(l)).collect();
        self.undone.iter().filter(|(l, u)| u.to == self.seq && !left.contains(subject(l))).map(|(l, u)| (u.from, l.clone())).collect()
    }

    /// The coalescing key of the news about this change: newer news of it replaces what the agent
    /// has not seen yet, and news of another change to the same file does not.
    pub fn key(&self, resource: &str) -> String {
        format!("file:{resource}#{}", self.first)
    }

    /// The event up to which `agent` knows the change; None if it was never told of it.
    pub fn told_up_to(&self, agent: &str) -> Option<u64> {
        // (a state of an older build says who was told, not of what)
        self.told.get(agent).copied().or_else(|| self.notified.contains(agent).then_some(0))
    }

    /// The event up to which `agent` has seen news of the change; None if it saw none.
    pub fn heard_up_to(&self, agent: &str) -> Option<u64> {
        self.heard.get(agent).copied().or_else(|| (self.notified.contains(agent) && !self.told.contains_key(agent)).then_some(0))
    }

    /// What of the change is news, as (removed, added), export by export:
    /// - to an agent whose own copy of the file has the exports `mine` (None: it works in the
    ///   changed copy, or its copy is not known) and has moved on from the lines `past` (see
    ///   `past`): not what that copy has or had already, and nothing that it never had counts as
    ///   removed;
    /// - `now`, the exports of the changed copy today, if known: not what was taken back there or
    ///   changed again by someone else since;
    /// - after the event `after`: only exports that changed since then.
    /// What the change had made of an export for a while counts as removed for whoever has that
    /// version, or (in the changed copy) had heard of it: its code may use it.
    pub fn news(&self, mine: Option<&BTreeSet<String>>, past: &BTreeSet<String>, now: Option<&BTreeSet<String>>, after: Option<u64>) -> (Vec<String>, Vec<String>) {
        let mut by: BTreeMap<&str, (Vec<&String>, Vec<&String>)> = BTreeMap::new();
        for l in &self.removed {
            by.entry(subject(l)).or_default().0.push(l);
        }
        for l in &self.added {
            by.entry(subject(l)).or_default().1.push(l);
        }
        let when = |l: &String| self.since.get(l).copied().or_else(|| self.undone.get(l).map(|u| u.to)).unwrap_or(0);
        // (a copy without the export at all: code written ahead for what it heard of)
        let lacks = |what: &str| mine.is_none_or(|m| !m.iter().any(|l| subject(l) == what));
        let heard = |l: &String| after.is_some_and(|t| self.undone.get(l).is_some_and(|u| !u.back && u.from <= t && t < u.to));
        // (one that is there today did not go: someone else put it back)
        let known = |l: &String, u: &Undone| !u.back && !now.is_some_and(|n| n.contains(l)) && (mine.is_some_and(|m| m.contains(l)) || heard(l) && lacks(subject(l)));
        let mut between: BTreeMap<&str, Vec<&String>> = BTreeMap::new();
        for (l, _) in self.undone.iter().filter(|(l, u)| known(l, u)) {
            between.entry(subject(l)).or_default().push(l);
        }
        for (what, lines) in between {
            let (gone, new) = by.entry(what).or_default();
            if gone.is_empty() && new.is_empty() {
                new.extend(self.undone.iter().filter(|(l, u)| u.back && subject(l) == what).map(|(l, _)| l));
            }
            gone.retain(|l| mine.is_some_and(|m| m.contains(*l)));
            gone.extend(lines);
        }
        // which of the exports a copy has at all
        let having = |copy: Option<&BTreeSet<String>>| -> BTreeSet<&str> {
            let mut out = BTreeSet::new();
            for what in copy.into_iter().flatten().map(|l| subject(l)) {
                if let Some((what, _)) = by.get_key_value(what) {
                    out.insert(*what);
                }
                if out.len() == by.len() {
                    break;
                }
            }
            out
        };
        let (has, there) = (having(mine), having(now));
        let heard_of: BTreeSet<String> = self.undone.keys().filter(|l| heard(l)).cloned().collect();
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        for (what, (gone, new)) in by {
            if after.is_some_and(|t| !gone.iter().chain(&new).any(|l| when(l) > t)) {
                continue;
            }
            let (gone, new): (Vec<&str>, Vec<&str>) = (gone.iter().map(|l| l.as_str()).collect(), new.iter().map(|l| l.as_str()).collect());
            let (gone, new) = told(&gone, &new, now, mine, past, &heard_of, has.contains(what), there.contains(what));
            removed.extend(gone.into_iter().map(String::from));
            added.extend(new.into_iter().map(String::from));
        }
        (removed, added)
    }
}

/// The lines that a copy with the exports `mine` has moved on from: it has what one of the changes
/// `all` put in their place, or a later version of that.
pub fn past<'a>(mine: &BTreeSet<String>, all: impl Iterator<Item = &'a ContractChange> + Clone) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    loop {
        let before = out.len();
        for c in all.clone() {
            for l in c.removed.iter().filter(|l| !mine.contains(*l)) {
                let mut next = c.added.iter().filter(|a| subject(a) == subject(l)).peekable();
                if next.peek().is_some() && next.all(|a| mine.contains(a) || out.contains(a)) {
                    out.insert(l.clone());
                }
            }
        }
        if out.len() == before {
            return out;
        }
    }
}

/// The changes to one file after the edit `e`: the one it belongs to, and the others that are not
/// older than the window and still stand.
pub fn record(mut all: Vec<ContractChange>, e: &Edit) -> (ContractChange, Vec<ContractChange>) {
    let prev = all.iter().position(|c| c.goes_on(e)).map(|i| all.remove(i));
    all.retain(|c| c.ts >= e.ts - CHANGE_WINDOW && (c.stands() || !c.undone.is_empty()));
    for c in all.iter_mut().filter(|c| c.worktree.is_some()) {
        c.exports.clear(); // its copy's exports are in `State::files`
    }
    (ContractChange::after(prev, e), all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: &[&str]) -> Vec<String> {
        x.iter().map(|s| s.to_string()).collect()
    }

    fn set(x: &[&str]) -> BTreeSet<String> {
        x.iter().map(|s| s.to_string()).collect()
    }

    /// The edits of one author, each given as the exports after it.
    fn edits(author: &str, versions: &[&[&str]]) -> ContractChange {
        let mut all = Vec::new();
        for (i, w) in versions.windows(2).enumerate() {
            let (old, new) = (v(w[0]), v(w[1]));
            let removed: Vec<String> = old.iter().filter(|l| !new.contains(l)).cloned().collect();
            let added: Vec<String> = new.iter().filter(|l| !old.contains(l)).cloned().collect();
            let e = Edit { agent: &Some(author.into()), worktree: &Some("/w".into()), branch: "b", ts: i as i64, seq: i as u64 + 1, removed: &removed, added: &added, contract: &None, exports: &new };
            let (c, rest) = record(all, &e);
            assert!(rest.is_empty());
            all = vec![c];
        }
        all.remove(0)
    }

    #[test]
    fn a_line_names_its_export() {
        for (line, name) in [
            ("export async function pay(card, amount)", "function pay"),
            ("export default function App()", "function App"),
            ("export interface User { name: string }", "interface User"),
            ("export class Order.total: number", "class Order.total"),
            ("pub(crate) fn login(a: &str) -> bool", "fn login"),
            ("pub struct Metrics.failed: AtomicU64", "struct Metrics.failed"),
            ("func (s *Store) Get(id string) error", "func (s *Store) Get"),
            ("impl Store: pub fn get(&self, id: &str) -> Row", "impl Store: pub fn get"),
            ("route GET /api/users", "route GET /api/users"),
            ("def sales(query)", "def sales"),
        ] {
            assert_eq!(subject(line), name);
        }
    }

    #[test]
    fn follow_up_edits_add_up_and_cancel_out() {
        // a break stays in the record whatever the author does next in the file
        let c = edits("a", &[&["f(a)", "g()"], &["f(a, b)", "g()"], &["f(a, b)", "g()", "h()"], &["f(a, b, c)", "g()", "h(x)"]]);
        assert_eq!((c.removed, c.added), (v(&["f(a)"]), v(&["h(x)", "f(a, b, c)"]).into_iter().rev().collect()));
        // a function written in several steps was only added
        let c = edits("a", &[&["f(a)"], &["f(a)", "h()"], &["f(a)", "h(x)"]]);
        assert_eq!((c.removed.clone(), c.added.clone(), c.first, c.since["h(x)"]), (vec![], v(&["h(x)"]), 1, 2));
        // taken back: nothing is left, and what it was is known
        let c = edits("a", &[&["f(a)"], &["f(a, b)"], &["f(a)"]]);
        assert!(!c.stands());
        assert_eq!(c.taken_back(), [(1, "f(a)".to_string()), (1, "f(a, b)".to_string())]);
    }

    #[test]
    fn what_someone_else_changed_since_is_not_this_authors() {
        let a = edits("a", &[&["f(a)"], &["f(a, b)"]]);
        // another author made it f(a, b, c); then `a` adds g
        let e = Edit { agent: &Some("a".into()), worktree: &Some("/w".into()), branch: "b", ts: 9, seq: 9, removed: &[], added: &v(&["g()"]), contract: &None, exports: &v(&["f(a, b, c)", "g()"]) };
        let (c, _) = record(vec![a], &e);
        assert_eq!((c.removed, c.added, c.undone.len()), (vec![], v(&["g()"]), 0));
    }

    #[test]
    fn a_file_without_an_api_has_nothing_that_was_added() {
        // `a` made it f(a, b), someone else f(a, b, c), and `a` then deletes the file
        let a = edits("a", &[&["f(a)"], &["f(a, b)"]]);
        let (who, wt) = (Some("a".to_string()), Some("/w".to_string()));
        let e = Edit { agent: &who, worktree: &wt, branch: "b", ts: 9, seq: 9, removed: &v(&["f(a, b, c)"]), added: &[], contract: &None, exports: &[] };
        let c = record(vec![a.clone()], &e).0;
        assert_eq!((&c.removed, &c.added), (&v(&["f(a, b, c)"]), &vec![]));
        // whoever has the first version hears that the export is gone
        assert_eq!(c.news(Some(&set(&["f(a)"])), &set(&[]), Some(&set(&[])), None), (v(&["f(a, b, c)"]), vec![]));
        // a log that does not say what the file has: the change stays as it was
        let c = record(vec![a], &Edit { contract: &Some("c".into()), removed: &[], added: &v(&["g()"]), ..e }).0;
        assert_eq!((c.removed, c.added), (v(&["f(a)"]), v(&["f(a, b)", "g()"])));
    }

    #[test]
    fn a_change_ends_with_the_window_and_with_another_branch() {
        let a = edits("a", &[&["f(a)"], &["f(a, b)"]]);
        let mk = |branch: &str, ts: i64, exports: &[&str]| {
            let (who, wt, added, exports) = (Some("a".to_string()), Some("/w".to_string()), v(&["g()"]), v(exports));
            record(vec![a.clone()], &Edit { agent: &who, worktree: &wt, branch, ts, seq: 9, removed: &[], added: &added, contract: &None, exports: &exports })
        };
        assert_eq!(mk("b", 5, &["f(a, b)", "g()"]).0.first, 1);
        assert_eq!(mk("other", 5, &["f(a, b)", "g()"]).0.first, 1, "the edit came along to the new branch");
        let (c, rest) = mk("other", 5, &["f(a)", "g()"]);
        assert_eq!((c.first, rest.len()), (9, 1), "the change on the first branch is a record of its own");
        let (c, rest) = mk("b", CHANGE_WINDOW + 5, &["f(a, b)", "g()"]);
        assert_eq!((c.first, rest.len()), (9, 0));
    }

    #[test]
    fn news_is_what_the_copy_lacks() {
        let c = edits("a", &[&["f(a)", "g()"], &["f(a, b)", "h()"]]);
        let all = (v(&["f(a)", "g()"]), v(&["f(a, b)", "h()"]));
        assert_eq!(c.news(Some(&set(&["f(a)", "g()"])), &set(&[]), None, None), all);
        // the reader added something of its own: nobody removed it
        assert_eq!(c.news(Some(&set(&["f(a)", "g()", "mine()"])), &set(&[]), None, None), all);
        // it never had g: that was not removed for it
        assert_eq!(c.news(Some(&set(&["f(a)"])), &set(&[]), None, None).0, v(&["f(a)"]));
        // it has the change
        assert_eq!(c.news(Some(&set(&["f(a, b)", "h()", "k()"])), &set(&[]), None, None), (vec![], vec![]));
        // it has another version of f: the author's own change is what happened
        assert_eq!(c.news(Some(&set(&["f(x)", "h()"])), &set(&[]), None, None), (v(&["f(a)"]), v(&["f(a, b)"])));
        // it has no such file
        assert_eq!(c.news(Some(&set(&[])), &set(&[]), None, None), (vec![], v(&["f(a, b)", "h()"])));
        // taken back in the changed copy, or changed again by someone else there
        assert_eq!(c.news(None, &set(&[]), Some(&set(&["f(a)", "g()", "h()"])), None), (vec![], v(&["h()"])));
        assert_eq!(c.news(None, &set(&[]), Some(&set(&["f(z)", "h()"])), None), (v(&["g()"]), v(&["h()"])));
        // only what came after the event the reader knows
        let c = edits("a", &[&["f(a)"], &["f(a, b)"], &["f(a, b)", "h()"], &["f(a, b, c)", "h()"]]);
        assert_eq!(c.news(None, &set(&[]), None, Some(2)), (v(&["f(a, b)"]), v(&["f(a, b, c)"])));
        assert_eq!(c.news(None, &set(&[]), None, Some(3)), (vec![], vec![]));
    }

    #[test]
    fn a_version_in_between_is_what_goes_for_who_knows_it() {
        // added, changed, then removed again
        let versions: [&[&str]; 4] = [&["f(a)"], &["f(a)", "h(x)"], &["f(a)", "h(x, y)"], &["f(a)"]];
        let c = edits("a", &versions[..3]);
        assert_eq!(c.news(None, &set(&[]), None, Some(1)), (v(&["h(x)"]), v(&["h(x, y)"])));
        assert_eq!(c.news(Some(&set(versions[1])), &set(&[]), None, None), (v(&["h(x)"]), v(&["h(x, y)"])));
        assert_eq!(c.news(None, &set(&[]), None, None), (vec![], v(&["h(x, y)"])), "to who never heard of it, it is only new");
        let c = edits("a", &versions);
        assert_eq!(c.news(None, &set(&[]), None, Some(1)), (v(&["h(x)"]), vec![]));
        assert_eq!(c.news(None, &set(&[]), None, Some(2)), (v(&["h(x, y)"]), vec![]));
        assert_eq!(c.news(None, &set(&[]), None, None), (vec![], vec![]));
        // a break taken back, for a copy that had pulled it
        let c = edits("a", &[&["f(a)"], &["f(a, b)"], &["f(a)"]]);
        assert_eq!(c.news(Some(&set(&["f(a, b)"])), &set(&[]), Some(&set(&["f(a)"])), None), (v(&["f(a, b)"]), v(&["f(a)"])));
        assert_eq!(c.news(Some(&set(&["f(a)"])), &set(&[]), Some(&set(&["f(a)"])), Some(1)), (vec![], vec![]));
    }

    #[test]
    fn a_version_in_between_that_is_back_hides_nothing() {
        // `a` tried f(x) beside f(a), then dropped both; someone else put f(x) back
        let c = edits("a", &[&["f(a)"], &["f(a)", "f(x)"], &["g()"]]);
        let (mine, now) = (set(&["f(a)", "f(x)"]), set(&["f(x)", "g()"]));
        assert_eq!(c.news(Some(&mine), &set(&[]), Some(&now), None), (v(&["f(a)"]), v(&["g()"])));
    }

    #[test]
    fn a_copy_with_a_later_version_has_the_earlier_one() {
        let (a, b, c) = (edits("a", &[&["f(a)"], &["f(a, b)"]]), edits("b", &[&["f(a, b)"], &["f(a, b, c)"]]), edits("c", &[&["f(a, b, c)"], &["f()"]]));
        let all = [a.clone(), b.clone(), c.clone()];
        let news = |change: &ContractChange, mine: &[&str]| {
            let mine = set(mine);
            change.news(Some(&mine), &past(&mine, all.iter()), None, None)
        };
        for change in &all {
            assert_eq!(news(change, &["f()"]), (vec![], vec![]));
        }
        assert_eq!(news(&a, &["f(a, b, c)"]), (vec![], vec![]));
        assert_eq!(news(&c, &["f(a, b, c)"]), (v(&["f(a, b, c)"]), v(&["f()"])));
        assert_eq!(news(&a, &["f(a)"]), (v(&["f(a)"]), v(&["f(a, b)"])));
    }

    #[test]
    fn a_dropped_overload_the_reader_dropped_too_is_no_news() {
        let c = edits("a", &[&["f(a: string)", "f(a: number)"], &["f(a: number)"]]);
        assert_eq!(c.news(Some(&set(&["f(a: number)"])), &set(&[]), Some(&set(&["f(a: number)"])), None), (vec![], vec![]));
        assert_eq!(c.news(Some(&set(&["f(a: string)", "f(a: number)"])), &set(&[]), None, None), (v(&["f(a: string)"]), vec![]));
    }
}
