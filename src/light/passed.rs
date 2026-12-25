//! The checks of a branch that passed, and whether one still speaks for what the branch has now. It does
//! as long as the branch's own work is what was checked, byte for byte: committing it changes nothing, and
//! neither does a merge that git made without anybody's hand.

use super::judge::{blobs, raw, Change};
use super::moves::{Line, Move, What};
use crate::git::{git, names};
use crate::index::fnv64;
use crate::model::Ms;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// A check that ran with more than this uncommitted is not kept.
const MOST: usize = 300;

/// A check: by what it is compared (`Outcome::here`), and as a shell runs it in the root of the worktree.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Check {
    pub command: String,
    pub run: String,
}

/// What `state land` finds beside a worktree's reflog: what the daemon saw there, and what itself did.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Known {
    pub check: Option<Check>,
    /// it passed in other folders of the repository, not in this one
    #[serde(default)]
    pub others: bool,
    pub passed: Vec<Passed>,
}

impl Known {
    /// What the daemon saw.
    pub const SEEN: &str = "state-seen.json";
    /// What `state land` checked itself.
    pub const CHECKED: &str = "state-checked.json";

    fn file(root: &str, which: &str) -> Option<PathBuf> {
        Some(crate::git::git_dir(root)?.join(which))
    }

    pub fn leave(&self, root: &str, which: &str) {
        let text = serde_json::to_vec(self).unwrap_or_default();
        let _ = Known::file(root, which).map(|f| std::fs::write(f, text));
    }

    pub fn read(root: &str, which: &str) -> Known {
        Known::file(root, which).and_then(|f| serde_json::from_slice(&std::fs::read(f).ok()?).ok()).unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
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
    // (what is open now lay there for the check, and is not in the commit)
    let dirty = dirty(root)?;
    let commit = if after[0] == "commit" { Some(&first.to).filter(|_| first.what == What::Commit) } else { Some(&first.from) };
    // (all moves of the step count from its beginning: a commit made right away is what was checked)
    Some(Passed { command, ts, commit: commit?.clone(), dirty, at: began })
}

impl Passed {
    /// This check passed now, on what HEAD has.
    pub fn now(root: &str, command: &str, head: &str) -> Passed {
        Passed { command: command.into(), ts: crate::model::now_ms(), commit: head.into(), dirty: BTreeMap::new(), at: super::moves::length(root).unwrap_or(0) }
    }
}

fn dirty(root: &str) -> Option<BTreeMap<String, Option<u64>>> {
    let out = git(root, &["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all"])?;
    let files: Vec<&str> = out.split('\0').filter(|l| l.len() > 3).map(|l| &l[3..]).collect();
    (files.len() <= MOST).then(|| files.into_iter().map(|f| (f.to_string(), std::fs::read(Path::new(root).join(f)).ok().map(|t| fnv64(&t)))).collect())
}

impl Passed {
    /// If the branch's own work is still what passed: the commit that has what was checked. `main`: where
    /// what others landed is; work that came from elsewhere nobody checked with this.
    pub fn holds(&self, root: &str, main: &str) -> Option<String> {
        let mut own = self.commit.as_str();
        let mut others = false;
        let moves = super::moves::since(root, self.at)?;
        // (the reflog has to lead to where HEAD is)
        let head = git(root, &["rev-parse", "HEAD"])?;
        if head.trim() != moves.last().map_or(self.commit.as_str(), |m| m.to.as_str()) {
            return None;
        }
        // (git shortens it at its beginning: what is at `at` now may have come later)
        if moves.first().is_some_and(|m| m.from != self.commit && m.to != self.commit) {
            return None;
        }
        for m in &moves {
            match m.what {
                // (`git stash` resets to where HEAD is)
                _ if m.from == m.to => {}
                What::Came { .. } if landed(root, m, main) => others = true,
                What::Again if others => {}
                // (also of a merge with conflicts, when it was checked before it was committed)
                What::Commit | What::ByHand { .. } if !others => own = &m.to,
                _ => return None,
            }
        }
        if own == self.commit {
            return self.dirty.keys().all(|f| self.left_out(root, f)).then(|| own.to_string());
        }
        let mut changed = raw(root, Change { from: &self.commit, to: Some(own) })?;
        // (a word in the README after the check is no reason for another)
        changed.retain(|c| super::kinds::kind(&c.0) != super::kinds::Kind::Harmless);
        let ids: BTreeSet<&str> = changed.iter().map(|(_, _, new)| new.as_str()).filter(|i| !i.is_empty()).collect();
        let texts = blobs(root, ids)?;
        let same = |path: &str, id: &str| self.dirty.get(path).is_some_and(|was| *was == texts.get(id).map(|t| fnv64(t.as_bytes())));
        let committed: BTreeSet<&str> = changed.iter().map(|c| c.0.as_str()).collect();
        let all = changed.iter().all(|(path, _, new)| same(path, new)) && self.dirty.keys().filter(|f| !committed.contains(f.as_str())).all(|f| self.left_out(root, f));
        all.then(|| own.to_string())
    }

    /// Of a file that was there for the check and is not committed: whether that changes nothing. (An
    /// output or a note; code that was forgotten is missing in what others get.)
    fn left_out(&self, root: &str, path: &str) -> bool {
        let tracked = || git(root, &["ls-files", "-z", "--", path]).is_none_or(|l| names(&l).next().is_some());
        super::kinds::kind(path) == super::kinds::Kind::Unknown && !tracked() || super::kinds::kind(path) == super::kinds::Kind::Harmless
    }
}

/// Whether all that a merge or a rebase brought in is on the main branch.
fn landed(root: &str, m: &Move, main: &str) -> bool {
    git(root, &["rev-list", "-n1", "--no-merges", &m.to, &format!("^{}", m.from), &format!("^{main}")]).is_some_and(|l| l.trim().is_empty())
}

/// Of the checks that still speak for the branch, tests before others, the last one: up to which commit.
pub fn seen(root: &str, all: &[Passed], main: &str) -> Option<String> {
    let mut all: Vec<&Passed> = all.iter().collect();
    all.sort_by_key(|p| (p.command.contains("test"), p.ts));
    all.iter().rev().find_map(|p| p.holds(root, main))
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
        assert!(p.holds(&r.0, "main").is_none(), "b.py is not committed: nobody else has it");
        r.git(&["add", "b.py"]);
        r.git(&["commit", "-qm", "b"]);
        assert!(p.holds(&r.0, "main").is_some(), "committed as it was");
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
        assert!(p.holds(&r.0, "main").is_some(), "a merge that git made alone");
        r.put("b.py", "def b(): return 2\n");
        r.git(&["commit", "-qam", "more"]);
        assert!(p.holds(&r.0, "main").is_none(), "a commit after it");
        let p = r.check();
        // a reflog that somebody shortened says nothing
        let log = Path::new(&r.0).join(".git/logs/HEAD");
        let whole = std::fs::read(&log).unwrap();
        std::fs::write(&log, "").unwrap();
        assert!(p.holds(&r.0, "main").is_none());
        std::fs::write(&log, whole).unwrap();
        assert!(p.holds(&r.0, "main").is_some());
        r.put("b.py", "def b(): return 3\n");
        r.git(&["commit", "-qam", "more"]);
        assert!(p.holds(&r.0, "main").is_none());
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
        let of = |text: &str| passed(&r.0, "pytest", 1, &moves::line(text, &r.0, is_check), &moves::since(&r.0, began).unwrap(), &r.head(), began, moves::length(&r.0).unwrap());
        assert_eq!(of("pytest && git add . && git commit -qm b").unwrap().commit, r.head());
        assert!(of("pytest && git add . && git commit -qm b").unwrap().holds(&r.0, "main").is_some());
        assert!(of("git merge main; pytest; git commit -qam b").is_none(), "it cannot be told what it ran on");
        assert_eq!(of("git commit -qam b; pytest").unwrap().commit, r.head());
        // a file that lay there and was not added: who gets the commit does not have what passed
        r.put("c.py", "def c(): return 1\n");
        assert!(of("pytest && git commit -qam b").unwrap().holds(&r.0, "main").is_none());
    }

    #[test]
    fn a_reflog_that_was_shortened_and_grew_again_says_nothing() {
        let r = Repo::new("passed-shortened");
        for i in 0..6 {
            r.git(&["commit", "-q", "--allow-empty", "-m", &format!("before {i}")]);
        }
        r.git(&["checkout", "-qb", "b"]);
        let p = r.check();
        r.put("b.py", "def b(\n");
        r.git(&["add", "."]);
        r.git(&["commit", "-qm", "broken"]);
        // git drops what is old, and main comes in until the reflog is longer than it was
        r.git(&["reflog", "expire", "--expire=all", "HEAD"]);
        while moves::length(&r.0).unwrap() <= p.at + 200 {
            let on = git(&r.0, &["-c", "user.name=t", "-c", "user.email=t@t", "commit-tree", "-p", "main", "-m", "on", "main^{tree}"]).unwrap();
            r.git(&["update-ref", "refs/heads/main", on.trim()]);
            r.git(&["merge", "-q", "--no-edit", "main"]);
        }
        assert!(p.holds(&r.0, "main").is_none());
    }
}
