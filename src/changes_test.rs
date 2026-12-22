//! What State says was changed adds up. `changes::folded` and `told`, with what they call, are proved
//! in Rattle (`verified/guarantees/changes`); these tests check that the proved copy is this one, and
//! the promises themselves on random edits, through `changes::record` and `ContractChange::news`.

use crate::access_test::{body, item};
use crate::changes::*;
use std::collections::BTreeSet;

const RATTLE: &str = include_str!("../verified/guarantees/changes/src/lib.rt");
const RUST: &str = include_str!("changes.rs");

#[test]
fn rattle_copy_is_verbatim() {
    let head = |text: &'static str, name: &str| item(text, &format!("pub fn {name}(")).lines().next().unwrap().trim_end_matches(" {");
    for name in ["texts<'a>", "is_in", "folded<'a>", "side<'a>", "those<'a>", "told<'a>"] {
        assert_eq!(body(RUST, name, false), body(RATTLE, name, true), "`{name}` differs");
        assert_eq!(head(RUST, name), head(RATTLE, name));
    }
    assert_eq!(RATTLE.matches("\npub fn ").count(), 6);
    assert_eq!(item(RUST, "pub struct Line<'a>"), item(RATTLE, "pub struct Line<'a>"));
}

type Lines = BTreeSet<String>;

struct Rand(u64);

impl Rand {
    fn n(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % n as u64) as usize
    }

    fn line(&mut self) -> String {
        format!("export function {}({})", ["f", "g", "h"][self.n(3)], ["", "a", "a, b", "x: T"][self.n(4)])
    }

    fn api(&mut self) -> Lines {
        (0..self.n(6)).map(|_| self.line()).collect()
    }

    /// The file after an edit: a line or two put in or taken out, in place of others about the same
    /// export or beside them; all of it gone; or something else altogether.
    fn edited(&mut self, was: &Lines) -> Lines {
        let mut now = was.clone();
        match self.n(12) {
            0 => now.clear(),
            1 => now = self.api(),
            _ => {
                for _ in 0..1 + self.n(2) {
                    let l = self.line();
                    if self.n(3) > 0 {
                        now.retain(|x| subject(x) != subject(&l));
                    }
                    if self.n(3) > 0 {
                        now.insert(l);
                    } else {
                        now.remove(&l);
                    }
                }
            }
        }
        now
    }
}

fn minus(a: &Lines, b: &Lines) -> Vec<String> {
    a.difference(b).cloned().collect()
}

/// `lines` as a set: none is in it twice.
fn set(lines: &[String]) -> Lines {
    let all: Lines = lines.iter().cloned().collect();
    assert_eq!(all.len(), lines.len(), "a line twice in {lines:?}");
    all
}

/// The change after an edit of its author that took out `gone`, put in `new` and left the file as
/// `now`; an old log (`says` is false) has the contract and not the lines.
fn go_on(c: Option<ContractChange>, seq: u64, gone: &[String], new: &[String], now: &Lines, says: bool) -> ContractChange {
    let (who, copy) = (Some("ann".to_string()), Some("/w".to_string()));
    let contract = (!now.is_empty()).then(|| format!("{}", now.len()));
    let exports: Vec<String> = if says { now.iter().cloned().collect() } else { vec![] };
    let e = Edit { agent: &who, worktree: &copy, branch: "b", ts: seq as i64, seq, removed: gone, added: new, contract: &contract, exports: &exports };
    let (c, others) = record(c.into_iter().collect(), &e);
    assert!(others.is_empty());
    // what was tried in between is not what is so now
    assert!(!c.removed.iter().chain(&c.added).any(|l| c.undone.contains_key(l)));
    c
}

/// Nobody else touches the file: the record is the difference between the file before the first edit
/// and after the last, whatever was tried in between.
#[test]
fn a_record_is_what_changed_since_the_first_edit() {
    let mut r = Rand(11);
    let (mut back, mut told) = (0, 0);
    for _ in 0..4_000 {
        let first = r.api();
        let (mut was, mut c) = (first.clone(), None);
        for seq in 1..=1 + r.n(8) as u64 {
            let now = r.edited(&was);
            let says = r.n(6) > 0;
            let next = go_on(c, seq, &minus(&was, &now), &minus(&now, &was), &now, says);
            assert_eq!(set(&next.removed), set(&minus(&first, &now)), "taken out since {first:?}, now {now:?}");
            assert_eq!(set(&next.added), set(&minus(&now, &first)), "put in since {first:?}, now {now:?}");
            back += usize::from(!next.stands() && seq > 1);
            told += next.removed.len();
            (was, c) = (now, Some(next));
        }
    }
    assert!(back > 500 && told > 5_000, "{back} {told}");
}

/// Others change the file between the edits, and an edit may be reported in part: still no line in
/// the file is called removed and none that is not in it added, each was taken out or put in by the
/// author, and what the author did is left out only for the reasons the statement names.
#[test]
fn a_record_says_nothing_false_when_others_change_the_file_too() {
    let mut r = Rand(12);
    let (mut others, mut overtaken_, mut forgot) = (0, 0, 0);
    for _ in 0..6_000 {
        let (mut file, mut c) = (r.api(), None::<ContractChange>);
        // the lines the author took out (put in) that no version it left since has (each has)
        let (mut out, mut into) = (Lines::new(), Lines::new());
        for seq in 1..=2 + r.n(8) as u64 {
            if r.n(2) == 0 {
                file = r.edited(&file);
                others += 1;
            }
            let now = r.edited(&file);
            let (mut gone, mut new) = (minus(&file, &now), minus(&now, &file));
            if r.n(6) == 0 {
                gone.retain(|_| r.n(2) == 0);
                new.retain(|_| r.n(2) == 0);
            }
            let (was_removed, was_added) = c.as_ref().map(|c| (set(&c.removed), set(&c.added))).unwrap_or_default();
            let next = go_on(c, seq, &gone, &new, &now, true);
            let (removed, added) = (set(&next.removed), set(&next.added));
            assert!(removed.is_disjoint(&now), "{removed:?} removed, in the file: {now:?}");
            assert!(added.is_subset(&now), "{added:?} added, not in the file: {now:?}");
            out = out.iter().chain(&gone).filter(|l| !now.contains(*l)).cloned().collect();
            into = into.iter().chain(&new).filter(|l| now.contains(*l)).cloned().collect();
            assert!(removed.is_subset(&out) && added.is_subset(&into));
            // someone else took out what the change had put in about the same export
            let overtaken = |l: &String| was_added.iter().any(|a| subject(a) == subject(l) && !gone.contains(a) && !now.contains(a));
            for l in was_removed.iter().filter(|l| !removed.contains(*l)) {
                assert!(now.contains(l) || overtaken(l), "{l} is forgotten");
                overtaken_ += usize::from(!now.contains(l));
            }
            for l in gone.iter().filter(|l| !removed.contains(*l)) {
                assert!(was_added.contains(l), "{l} was taken out and is not told");
                forgot += 1;
            }
            for l in removed.iter().filter(|l| !gone.contains(l)) {
                assert!(was_removed.contains(l) && !overtaken(l), "{l} is someone else's now");
            }
            for l in was_added.iter().chain(&new).filter(|l| !added.contains(*l)) {
                assert!(!now.contains(l) || was_removed.contains(l), "{l} was put in and is not told");
            }
            (file, c) = (now, Some(next));
        }
    }
    assert!(others > 5_000 && overtaken_ > 200 && forgot > 1_000, "{others} {overtaken_} {forgot}");
}

/// The rule of `folded` as the proof has it, for any lists at all: lines twice, on both sides, or an
/// edit that says the file has what it took out.
#[test]
fn one_step_is_the_rule_whatever_the_lists_are() {
    let mut r = Rand(13);
    let pick = |r: &mut Rand| -> Vec<String> { (0..r.n(5)).map(|_| r.line()).collect() };
    for _ in 0..30_000 {
        let lists: [Vec<String>; 5] = std::array::from_fn(|_| pick(&mut r));
        let abouts: Vec<Vec<&str>> = lists.iter().map(|ls| ls.iter().map(|_| ["1", "2", "3"][r.n(3)]).collect()).collect();
        let [removed, added, gone, new]: [Vec<Line>; 4] = std::array::from_fn(|i| lists[i].iter().zip(&abouts[i]).map(|(text, about)| Line { text, about }).collect());
        let exports = (r.n(4) > 0).then_some(lists[4].as_slice());
        let (out, brought) = folded(&removed, &added, &gone, &new, exports);
        let has = |i: usize, l: &str| lists[i].iter().any(|x| x == l);
        let theirs = |about: &str| exports.is_some() && added.iter().any(|a| a.about == about && !has(2, a.text) && !has(4, a.text));
        let there = |l: &str, unknown: bool| exports.map_or(unknown, |_| has(4, l));
        let want: Lines = removed.iter().filter(|l| !has(3, l.text) && !there(l.text, false) && !theirs(l.about)).chain(gone.iter().filter(|l| !has(1, l.text))).map(|l| l.text.to_string()).collect();
        assert_eq!(set(&out.iter().map(|l| l.to_string()).collect::<Vec<_>>()), want);
        let want: Lines = added.iter().filter(|l| !has(2, l.text) && there(l.text, true)).chain(new.iter().filter(|l| !has(0, l.text))).map(|l| l.text.to_string()).collect();
        assert_eq!(set(&brought.iter().map(|l| l.to_string()).collect::<Vec<_>>()), want);
    }
}

/// The rule of `told` as the proof has it, for any lines and copies.
#[test]
fn what_is_told_of_one_export_is_the_rule_whatever_the_copies_are() {
    let mut r = Rand(15);
    let pick = |r: &mut Rand| -> Vec<String> { (0..r.n(4)).map(|_| r.line()).collect() };
    let mut told_ = 0;
    for _ in 0..60_000 {
        let (gone, new) = (pick(&mut r), pick(&mut r));
        let copy = |r: &mut Rand, some: &[String]| -> Lines {
            let mut c: Lines = pick(r).into_iter().collect();
            c.extend(some.iter().filter(|_| r.n(2) == 0).cloned());
            c
        };
        let now = (r.n(3) > 0).then(|| if r.n(4) == 0 { copy(&mut r, &[]) } else { new.iter().filter(|l| !gone.contains(l)).cloned().collect() });
        let mine = (r.n(4) > 0).then(|| copy(&mut r, &gone));
        let (past, heard) = (copy(&mut r, &new), copy(&mut r, &gone));
        let (has, there) = (r.n(2) == 0, r.n(2) == 0);
        fn strs(ls: &[String]) -> Vec<&str> {
            ls.iter().map(|l| l.as_str()).collect()
        }
        let (out, brought) = told(&strs(&gone), &strs(&new), now.as_ref(), mine.as_ref(), &past, &heard, has, there);
        let stands = now.as_ref().is_none_or(|n| new.iter().all(|l| n.contains(l)) && !gone.iter().any(|l| n.contains(l)));
        let ahead = mine.as_ref().is_some_and(|m| new.iter().any(|l| past.contains(l)) && new.iter().all(|l| past.contains(l) || m.contains(l)));
        let has_new = |m: &Lines| new.iter().all(|l| m.contains(l)) && (!new.is_empty() || there);
        let loses = |l: &String| match &mine {
            None => true,
            Some(m) if has => m.contains(l) || !gone.iter().any(|g| m.contains(g)) && !has_new(m),
            Some(_) => heard.contains(l),
        };
        let want = |ls: &[String], rule: &dyn Fn(&String) -> bool| -> Lines { ls.iter().filter(|l| stands && !ahead && rule(l)).cloned().collect() };
        let got = |ls: Vec<&str>| -> Lines { ls.into_iter().map(String::from).collect() };
        assert_eq!(got(out), want(&gone, &loses), "-{gone:?} +{new:?}, today {now:?}, own {mine:?}");
        let brought = got(brought);
        assert_eq!(brought, want(&new, &|l| !mine.as_ref().is_some_and(|m| m.contains(l))), "-{gone:?} +{new:?}, today {now:?}, own {mine:?}");
        told_ += usize::from(!brought.is_empty());
    }
    assert!(told_ > 5_000, "{told_}");
}

/// What one agent is told of a change: nothing that is not so in the changed copy today, nothing
/// its own copy has already, and of the old lines those it has or, for an export it has in another
/// form or heard of, the ones that went; and all of what it has and lost.
#[test]
fn what_an_agent_is_told_is_so() {
    let mut r = Rand(14);
    let (mut told_, mut another, mut heard_) = (0, 0, 0);
    for _ in 0..20_000 {
        let (mut file, mut c, mut versions) = (r.api(), None, vec![]);
        for seq in 1..=1 + r.n(5) as u64 {
            versions.push(file.clone());
            if r.n(4) == 0 {
                file = r.edited(&file);
            }
            let now = r.edited(&file);
            c = Some(go_on(c, seq, &minus(&file, &now), &minus(&now, &file), &now, true));
            file = now;
        }
        let c = c.unwrap();
        // the changed copy today, and the agent's own: a version of the file, or one edited since
        let now = if r.n(2) == 0 { file.clone() } else { r.edited(&file) };
        let mine = versions[r.n(versions.len())].clone();
        let mine = if r.n(2) == 0 { mine } else { r.edited(&mine) };
        let after = (r.n(2) == 0).then(|| r.n(versions.len() + 1) as u64);
        let gone_by = past(&mine, std::iter::once(&c));
        let (removed, added) = c.news(Some(&mine), &gone_by, Some(&now), after);
        assert!(removed.iter().all(|l| !now.contains(l)) && added.iter().all(|l| now.contains(l)), "-{removed:?} +{added:?}, today {now:?}");
        assert!(added.iter().all(|l| !mine.contains(l)), "+{added:?} for {mine:?}");
        for l in &removed {
            let has = mine.iter().any(|x| subject(x) == subject(l));
            let heard = after.is_some_and(|t| c.undone.get(l).is_some_and(|u| !u.back && u.from <= t && t < u.to));
            assert!(mine.contains(l) || has || heard, "-{l} for {mine:?}");
            told_ += usize::from(mine.contains(l));
            another += usize::from(!mine.contains(l) && has);
            heard_ += usize::from(!has);
        }
        // what it has and the change took out, if the change stands and it has not moved on
        let (removed, _) = c.news(Some(&mine), &Lines::new(), Some(&file), None);
        for l in c.removed.iter().filter(|l| mine.contains(*l)) {
            assert!(removed.contains(l), "{l} went, and an agent that has it does not hear of it");
        }
        // an agent in the changed copy, that never heard of the change: the record itself
        let (removed, added) = c.news(None, &Lines::new(), None, None);
        assert_eq!((set(&removed), set(&added)), (set(&c.removed), set(&c.added)));
    }
    assert!(told_ > 3_000 && another > 1_000 && heard_ > 100, "{told_} {another} {heard_}");
}
