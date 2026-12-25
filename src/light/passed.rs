//! The checks of a branch that passed, and whether one still speaks for what the branch has now. It does
//! as long as the branch's own work is what was checked, byte for byte: committing it changes nothing, and
//! neither does a merge that git made without anybody's hand.

use super::judge::{blobs, raw, Change};
use super::moves::{Line, Move, What};
use crate::broken::covers;
use crate::git::{git, names};
use crate::index::fnv64;
use crate::model::Ms;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// A check that ran with more than this uncommitted is not kept.
const MOST: usize = 300;

#[derive(Clone, Debug, PartialEq)]
pub struct Passed {
    pub command: String,
    pub ts: Ms,
    /// the commit it ran at
    pub commit: String,
    /// what was not committed then: path and hash of the text; None: deleted
    dirty: BTreeMap<String, Option<u64>>,
    /// how long the reflog was, from when on moves are held against it
    at: u64,
}

/// What a check that passed in this step says something about. `came`: HEAD's moves in the step; `length`:
/// of the reflog after it, and `began` before it. None: it cannot be told.
pub fn passed(root: &str, command: &str, ts: Ms, line: &Line, came: &[Move], head: &str, began: u64, length: u64) -> Option<Passed> {
    let command = command.to_string();
    // (a line may work in other folders, too)
    let here = |all: &[(PathBuf, String)]| all.iter().filter(|(d, _)| crate::git::on_disk(&d.to_string_lossy(), "").starts_with(root)).map(|(_, v)| v.clone()).collect::<Vec<_>>();
    let (before, after) = (here(&line.before), here(&line.after));
    if came.is_empty() || after.is_empty() {
        return Some(Passed { command, ts, commit: head.to_string(), dirty: dirty(root)?, at: length });
    }
    // `check && git commit … && git merge main`: it ran on what the commit has
    if !before.is_empty() {
        return None;
    }
    let first = came.first()?;
    let commit = if after[0] == "commit" { Some(&first.to).filter(|_| first.what == What::Commit) } else { Some(&first.from) };
    // (all moves of the step count from its beginning: a commit made right away is what was checked)
    Some(Passed { command, ts, commit: commit?.clone(), dirty: BTreeMap::new(), at: began })
}

fn dirty(root: &str) -> Option<BTreeMap<String, Option<u64>>> {
    let out = git(root, &["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all"])?;
    let files: Vec<&str> = out.split('\0').filter(|l| l.len() > 3).map(|l| &l[3..]).collect();
    (files.len() <= MOST).then(|| files.into_iter().map(|f| (f.to_string(), std::fs::read(Path::new(root).join(f)).ok().map(|t| fnv64(&t)))).collect())
}

impl Passed {
    /// Whether the branch's own work is still what passed.
    pub fn holds(&self, root: &str) -> bool {
        let mut own = self.commit.as_str();
        let mut others = false;
        let moves = super::moves::since(root, self.at);
        for m in &moves {
            match m.what {
                // (`git stash` resets to where HEAD is)
                _ if m.from == m.to => {}
                What::Came { .. } => others = true,
                What::Again if others => {}
                What::Commit if !others => own = &m.to,
                _ => return false,
            }
        }
        if own == self.commit {
            return self.dirty.keys().all(|f| self.left_out(root, f));
        }
        let Some(changed) = raw(root, Change { from: &self.commit, to: Some(own) }) else { return false };
        let ids: BTreeSet<&str> = changed.iter().map(|(_, _, new)| new.as_str()).filter(|i| !i.is_empty()).collect();
        let Some(texts) = blobs(root, ids) else { return false };
        let same = |path: &str, id: &str| self.dirty.get(path).is_some_and(|was| *was == texts.get(id).map(|t| fnv64(t.as_bytes())));
        let committed: BTreeSet<&str> = changed.iter().map(|c| c.0.as_str()).collect();
        changed.iter().all(|(path, _, new)| same(path, new)) && self.dirty.keys().filter(|f| !committed.contains(f.as_str())).all(|f| self.left_out(root, f))
    }

    /// Of a file that was there for the check and is not committed: whether that changes nothing. (An
    /// output or a note; code that was forgotten is missing in what others get.)
    fn left_out(&self, root: &str, path: &str) -> bool {
        let tracked = || git(root, &["ls-files", "-z", "--", path]).is_none_or(|l| names(&l).next().is_some());
        super::kinds::kind(path) == super::kinds::Kind::Unknown && !tracked() || super::kinds::kind(path) == super::kinds::Kind::Harmless
    }
}

/// Of the checks that still hold the one to name: tests before other checks, the widest of them, the last.
pub fn best<'a>(root: &str, all: &'a [Passed]) -> Option<&'a Passed> {
    let holding: Vec<&Passed> = all.iter().filter(|p| p.holds(root)).collect();
    let weight = |p: &Passed| (p.command.contains("test"), holding.iter().filter(|o| covers(&p.command, &o.command)).count(), p.ts);
    holding.iter().copied().max_by_key(|p| weight(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::light::moves;

    struct Repo(String);

    impl Repo {
        fn new(name: &str) -> Repo {
            let d = crate::scratch::dir(name);
            let r = Repo(std::fs::canonicalize(d).unwrap().to_string_lossy().to_string());
            r.git(&["init", "-q", "-b", "main"]);
            r.put("a.py", "def a(): return 1\n");
            r.git(&["add", "."]);
            r.git(&["commit", "-qm", "init"]);
            r
        }
        fn git(&self, args: &[&str]) {
            let all = [&["-c", "user.name=t", "-c", "user.email=t@t"], args].concat();
            assert!(git(&self.0, &all).is_some(), "{args:?}");
        }
        fn put(&self, f: &str, text: &str) {
            std::fs::write(Path::new(&self.0).join(f), text).unwrap();
        }
        fn head(&self) -> String {
            git(&self.0, &["rev-parse", "HEAD"]).unwrap().trim().to_string()
        }
        /// A check that ran by itself, now.
        fn check(&self) -> Passed {
            let at = moves::length(&self.0).unwrap();
            passed(&self.0, "pytest", 1, &Line::default(), &[], &self.head(), at, at).unwrap()
        }
    }

    #[test]
    fn a_check_holds_until_the_branchs_own_work_changes() {
        let r = Repo::new("passed");
        r.git(&["checkout", "-qb", "b"]);
        r.put("b.py", "def b(): return 1\n");
        r.put("out.log", "3 passed\n");
        let p = r.check();
        assert!(!p.holds(&r.0), "b.py is not committed: nobody else has it");
        r.git(&["add", "b.py"]);
        r.git(&["commit", "-qm", "b"]);
        assert!(p.holds(&r.0), "committed as it was");
        // others' work comes in, twice
        for f in ["c.py", "d.py"] {
            r.git(&["checkout", "-q", "main"]);
            r.put(f, "def x(): return 1\n");
            r.git(&["add", f]);
            r.git(&["commit", "-qm", f]);
            r.git(&["checkout", "-q", "b"]);
        }
        let p = r.check();
        r.git(&["merge", "-q", "--no-edit", "main"]);
        assert!(p.holds(&r.0), "a merge that git made alone");
        r.put("b.py", "def b(): return 2\n");
        r.git(&["commit", "-qam", "more"]);
        assert!(!p.holds(&r.0), "a commit after it");
        let p = r.check();
        r.put("b.py", "def b(): return 3\n");
        r.git(&["commit", "-qam", "more"]);
        assert!(!p.holds(&r.0));
    }

    #[test]
    fn a_check_in_the_middle_of_a_line_says_what_was_committed_after_it() {
        let r = Repo::new("passed-line");
        r.git(&["checkout", "-qb", "b"]);
        let began = moves::length(&r.0).unwrap();
        r.put("b.py", "def b(): return 1\n");
        r.git(&["add", "."]);
        r.git(&["commit", "-qm", "b"]);
        let is_check = |c: &crate::shell::Command| c.program() == "pytest";
        let of = |text: &str| passed(&r.0, "pytest", 1, &moves::line(text, &r.0, is_check), &moves::since(&r.0, began), &r.head(), began, moves::length(&r.0).unwrap());
        assert_eq!(of("pytest && git add . && git commit -qm b").unwrap().commit, r.head());
        assert!(of("pytest && git add . && git commit -qm b").unwrap().holds(&r.0));
        assert!(of("git merge main; pytest; git commit -qam b").is_none(), "it cannot be told what it ran on");
        assert_eq!(of("git commit -qam b; pytest").unwrap().commit, r.head());
    }
}
