//! `state land`: a branch comes onto the branch that all work goes to, in one step. Many agents that merge,
//! check and push by themselves race: while one checks the merged state, another lands, and the check
//! has to run again. Here the branch moves within the moment that it takes to merge, unless something that
//! landed concerns this branch (`light/judge.rs`): then the check runs first, in the caller's shell, and
//! only what lands meanwhile is looked at after it.
//!
//! It needs git and this program, no daemon. What a daemon saw (which check there is, and which work passed it)
//! lies beside the worktree's reflog when an agent calls this (`light::watch`). Where that is missing, the
//! check runs once more than it had to.

use crate::git::{base_branch, git, git_busy, short_sha};
use crate::index::hash_hex;
use crate::light::judge::{judge, Change, Verdict};
use crate::light::passed::{Check, Known, Passed};
use crate::light::{off, off_here, tell};
use crate::model::Ms;
use crate::replies::plural;
use crate::usage::fail;
use crate::words::{name, quote_to};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// So much of what a failed check printed is shown.
const SHOWN: u64 = 3_500;

/// How often others may come in between (a push does not know of the lock, a remote neither).
const ROUNDS: usize = 1_000;

/// How often the target is moved in vain while it stays where it is. (Another push may have it for a moment.)
const IN_VAIN: u32 = 6;

/// After this long whoever waits for another landing says so, and after that long it stops waiting.
const PATIENCE: Duration = Duration::from_secs(3);
const AT_MOST: Duration = Duration::from_secs(10 * 60);

pub fn run(args: &[String]) {
    let given = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let has = |k: &str| args.iter().any(|a| a == k);
    // (an alias or a hook of git's says which repository it is in, and that would go for each folder looked at)
    for of_git in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_PREFIX"] {
        std::env::remove_var(of_git);
    }
    match land(".", given("--check"), given("--into"), has("--push"), has("--update-folder")) {
        Ok(done) => println!("{done}"),
        Err(why) => fail(why),
    }
}

/// A branch on its way.
struct Landing {
    /// the worktree's folder
    root: String,
    branch: String,
    /// the branch it goes to: `main`, and the remote that is pushed to
    target: String,
    remote: Option<String>,
    /// where all worktrees of the repository look: the lock, and who owes a check
    common: PathBuf,
    /// what checks it, and in which words that is said
    check: Option<(Check, String)>,
    /// checks that State saw pass here, or that ran here
    passed: Vec<Passed>,
    update_folder: bool,
    light: bool,
    /// the check ran in this call
    ran: bool,
    /// the commit that passed it, and the branch as it is since: that commit, or it with merges made here
    stands: Option<(String, String)>,
    /// how often the branch got commits while its check ran
    moved: u32,
}

/// What keeps the target where it is.
enum Need {
    /// the check, and why
    Check(String),
    /// nothing: what to say of the landing
    Nothing(String),
}

/// (Its output is for whoever called: an `Err` is why it stopped.)
pub fn land(dir: &str, check: Option<String>, into: Option<String>, push: bool, update_folder: bool) -> Result<String, String> {
    let Some(root) = git(dir, &["rev-parse", "--show-toplevel"]).map(|r| r.trim_end_matches('\n').to_string()) else { return Err("There is no git repository with files here.".into()) };
    let line = |args: &[&str]| git(&root, args).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if git_busy(&root) {
        return Err("A merge or a rebase is open here. Finish it and commit, then land.".into());
    }
    let Some(branch) = line(&["symbolic-ref", "--quiet", "HEAD"]).and_then(|b| b.strip_prefix("refs/heads/").map(String::from)) else { return Err("No branch is checked out here. Make one for your work: git switch -c NAME".into()) };
    let base = base_branch(&root);
    let target = into.unwrap_or_else(|| base.strip_prefix("origin/").unwrap_or(&base).to_string());
    // (`master` may be there as another name of `main`: it is that which moves, and is checked out)
    let target = line(&["symbolic-ref", "--quiet", &format!("refs/heads/{target}")]).and_then(|t| t.strip_prefix("refs/heads/").map(String::from)).unwrap_or(target);
    if target.is_empty() {
        return Err("Which branch is the main one? Name it: --into BRANCH".into());
    }
    if target == branch {
        return Err(format!("This folder is on {} itself. Your work goes onto it from a branch of its own: git switch -c NAME", name(&target, 60)));
    }
    let common = line(&["rev-parse", "--git-common-dir"]).map(|c| Path::new(&root).join(c)).ok_or("git does not say where the repository is")?.join("state-land");
    std::fs::create_dir_all(&common).map_err(|e| format!("cannot write to {}: {e}", common.display()))?;
    let remote = push.then(|| line(&["config", &format!("branch.{target}.remote")]).filter(|r| r != ".").unwrap_or("origin".into()));
    let seen = Known::read(&root, Known::SEEN);
    let own = Known::read(&root, Known::CHECKED);
    let named = |run: String, how: &str| (Check { command: crate::broken::as_check(&run), run }, how.to_string());
    // (one that is given is meant for the folder it is given in: `npm test` is another in each)
    let below = git(dir, &["rev-parse", "--show-prefix"]).map(|p| p.trim_end_matches(['\n', '/']).to_string()).filter(|p| !p.is_empty()).map(|p| format!("cd {} && ", crate::shell::quoted(&p))).unwrap_or_default();
    let check = check.filter(|c| !c.trim().is_empty()).map(|c| named(format!("{below}{c}"), "as you gave it"))
        .or_else(|| line(&["config", "state.check"]).map(|c| named(c, "from git config state.check")))
        .or_else(|| seen.check.clone().map(|c| (c, "the one State saw pass here".to_string())));
    let light = !off() && !off_here(&root);
    let mut passed = [seen.passed, own.passed].concat();
    passed.sort_by_key(|p| p.ts);
    let mut l = Landing { root, branch, target, remote, common, check, passed, update_folder, light, ran: false, stands: None, moved: 0 };
    l.go()
}

impl Landing {
    fn sha(&self, of: &str) -> Option<String> {
        git(&self.root, &["rev-parse", "--verify", "--quiet", &format!("{of}^{{commit}}")]).map(|s| s.trim().to_string())
    }

    fn base(&self, a: &str, b: &str) -> Option<String> {
        git(&self.root, &["merge-base", a, b]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    fn contains(&self, a: &str, b: &str) -> bool {
        self.base(a, b).as_deref() == Some(b)
    }

    /// A git command that changes something: what it said, if it failed.
    fn change(&self, dir: &str, args: &[&str]) -> Result<(), String> {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).env("GIT_TERMINAL_PROMPT", "0").env("GIT_EDITOR", "true").stdin(Stdio::null()).output().map_err(|e| format!("git does not run: {e}"))?;
        let said = [&out.stdout[..], &out.stderr[..]].concat();
        if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&said).trim().to_string()) }
    }

    fn go(&mut self) -> Result<String, String> {
        self.nothing_open()?;
        let mut merged = String::new();
        let (mut was, mut in_vain) = (String::new(), 0);
        for _ in 0..ROUNDS {
            self.still_there()?;
            if let Some(remote) = &self.remote {
                self.fetch(remote)?;
            }
            let lock = Lock::take(&self.common.join(format!("{}.lock", hash_hex(self.target.as_bytes()))), &self.target)?;
            let tip = self.tip()?;
            self.free_to_move()?;
            let own = format!("refs/heads/{}", self.branch);
            let head = self.sha(&own).ok_or("this branch has no commit yet")?;
            if self.contains(&tip, &head) {
                return Err(format!("{} has all of this branch already: there is nothing to land.{merged}", self.target));
            }
            let before = head;
            if !self.contains(&before, &tip) {
                self.merge(&tip)?;
                merged = " (Your branch has the merge.)".into();
            }
            let head = self.sha(&own).ok_or("the branch is gone")?;
            // (only the merge that was made just now may have come on top)
            self.stands = self.stands.take().filter(|(_, at)| *at == before && (head == before || self.sha(&format!("{head}^1")).as_ref() == Some(at))).map(|(passed, _)| (passed, head.clone()));
            // (whatever git was told, by its configuration or by a hook: main only ever goes forward)
            if !self.contains(&head, &tip) {
                return Err(format!("{} ({}) is not in your branch, although git merged it. Nothing was moved. Look at git status and git log, commit the merge, and run this again.", self.target, short_sha(&tip)));
            }
            match self.need(&head, &tip) {
                Need::Nothing(why) => match self.moves(&head, &tip)? {
                    None => return Ok(format!("Landed: {} is now {}{}. {why}", self.target, short_sha(&head), self.remote.as_ref().map(|r| format!(", also at {r}")).unwrap_or_default())),
                    Some(said) => {
                        drop(lock);
                        in_vain = if was == tip { in_vain + 1 } else { 0 };
                        if in_vain == IN_VAIN {
                            return Err(format!("{} does not move, although nobody else moved it: {}\nNothing was moved.", self.target, quote_to(&said, 1_000)));
                        }
                        std::thread::sleep(Duration::from_millis(100 * u64::from(in_vain)));
                        was = tip;
                    }
                },
                Need::Check(why) => {
                    drop(lock);
                    self.checks(&head, &why)?;
                }
            }
        }
        Err(format!("Others landed on {} each time in between. Nothing was moved: try again.", self.target))
    }

    /// Whether the folder is on the branch still: another agent in it, or the check, may have gone to
    /// another one, whose work nobody asked to land.
    fn still_there(&self) -> Result<(), String> {
        let on = git(&self.root, &["symbolic-ref", "--quiet", "HEAD"]).unwrap_or_default();
        if on.trim() == format!("refs/heads/{}", self.branch) { Ok(()) } else { Err(format!("This folder went to another branch meanwhile. Nothing was moved. Your work is on {}.", name(&self.branch, 100))) }
    }

    fn fetch(&self, remote: &str) -> Result<(), String> {
        // (the branch and no tag of its name, to where it is looked up here: a clone may keep one branch only)
        let it = format!("+refs/heads/{0}:refs/remotes/{remote}/{0}", self.target);
        self.change(&self.root, &["fetch", "-q", "--refmap=", remote, &it]).map_err(|e| format!("git fetch {remote} {}: {e}", self.target))
    }

    /// The files that are open: changed and not committed, or (`new`) not in git at all.
    fn open(&self, new: bool) -> Result<Vec<String>, String> {
        let untracked = if new { "--untracked-files=all" } else { "--untracked-files=no" };
        let open = git(&self.root, &["status", "--porcelain=v1", "-z", "--no-renames", untracked]).ok_or("git status does not answer")?;
        Ok(open.split('\0').filter(|l| l.len() > 3 && l.starts_with("??") == new).map(|l| l[3..].to_string()).collect())
    }

    fn nothing_open(&self) -> Result<(), String> {
        let files = self.open(false)?;
        let shown = |all: &[String]| crate::replies::first(&all.iter().map(|f| name(f, 200)).collect::<Vec<_>>(), 5, ", ");
        // (after a merge a submodule is where it was, and committing that takes the others' newer one back)
        let module = |f: &String| git(&self.root, &["ls-files", "-s", "--", f]).is_some_and(|l| l.starts_with("160000"));
        if !files.is_empty() && files.iter().all(module) {
            return Err(format!("The submodule {} is not at the commit that your branch has. Bring it there: git submodule update. (Or commit it, if it was you who moved it.)", shown(&files)));
        }
        if files.is_empty() { Ok(()) } else { Err(format!("Not committed yet: {}. Commit your work first, or put it away (git stash).", shown(&files))) }
    }

    /// Code that lies in the folder and is not in git: the check would pass with it, and nobody else has it.
    /// (An output or a note is none: `Passed` goes by the same rule.)
    fn nothing_forgotten(&self) -> Result<(), String> {
        use crate::light::kinds::{kind, Kind};
        let files: Vec<String> = self.open(true)?.iter().filter(|f| matches!(kind(f), Kind::Code(_) | Kind::Everywhere(_))).map(|f| name(f, 200)).collect();
        if files.is_empty() { Ok(()) } else { Err(format!("The check would run with files that are not in git, and others would not get them: {}. Nothing was moved. Commit them, remove them, or name them in .gitignore.", crate::replies::first(&files, 5, ", "))) }
    }

    /// Where the target is. With a remote it is where that has it; what is on the one here and was never pushed
    /// nobody asked to publish.
    fn tip(&self) -> Result<String, String> {
        let (target, here) = (&self.target, self.sha(&format!("refs/heads/{}", self.target)));
        let there = |remote: &str| self.sha(&format!("refs/remotes/{remote}/{target}"));
        let Some(remote) = &self.remote else {
            let Some(here) = here else {
                return Err(if there("origin").is_some() { format!("There is no branch {target} here, only at origin. To land there: add --push") } else { format!("There is no branch {target} here.") });
            };
            if let Some(there) = there("origin").filter(|there| !self.contains(&here, there)) {
                return Err(format!("{target} here lacks what {target} at origin has ({}). To land there: add --push", short_sha(&there)));
            }
            return Ok(here);
        };
        match (here, there(remote)) {
            (_, None) => Err(format!("{remote} has no branch {target}.")),
            (Some(here), Some(there)) if self.contains(&here, &there) => {
                self.nothing_unpushed(remote, &here, &there)?;
                Ok(there)
            }
            (Some(here), Some(there)) if !self.contains(&there, &here) => Err(format!("{target} here and at {remote} have gone apart ({} and {}). Bring them together first.", short_sha(&here), short_sha(&there))),
            (_, Some(there)) => Ok(there),
        }
    }

    /// Whether all that the target has here and not at the remote was made on this branch (and landed without
    /// `--push`). A push would publish the rest with it, also where the branch began from it.
    fn nothing_unpushed(&self, remote: &str, here: &str, there: &str) -> Result<(), String> {
        let own = crate::light::moves::made_on(&self.root, &self.branch);
        let of = format!("refs/heads/{}", self.branch);
        let list = |more: &[&str]| git(&self.root, &[&["rev-list", here, &format!("^{there}")], more].concat()).ok_or(format!("git does not say what {} here has and {remote} has not", self.target));
        let left_out = list(&[&format!("^{of}")])?;
        let theirs: Vec<String> = list(&[])?.lines().filter(|c| !own.contains(*c) || left_out.lines().any(|l| l == *c)).map(String::from).collect();
        if theirs.is_empty() {
            return Ok(());
        }
        let subject = |sha: &String| git(&self.root, &["log", "-1", "--format=%s", sha]).map(|s| format!("{} ({})", short_sha(sha), quote_to(s.trim(), 60))).unwrap_or_else(|| short_sha(sha).to_string());
        let (target, shown) = (&self.target, crate::replies::first(&theirs.iter().take(6).map(subject).collect::<Vec<_>>(), 5, ", "));
        let them = if theirs.len() == 1 { "it" } else { "them" };
        Err(format!("{target} here has {} that {remote} has not and that your branch did not make: {shown}. --push would publish {them}, too. Nothing was moved. That is for whoever made {them} to decide: push {them} (git push {remote} {target}), or move {them} to a branch of their own. Then run this again.", plural(theirs.len(), "commit")))
    }

    /// The folders where the target is checked out: one at the most, unless somebody forced git.
    fn folders(&self) -> Vec<String> {
        let all = git(&self.root, &["worktree", "list", "--porcelain"]).unwrap_or_default();
        let is = |w: &&str| w.lines().any(|l| l.strip_prefix("branch refs/heads/") == Some(&self.target)) && !w.lines().any(|l| l == "bare" || l.starts_with("prunable"));
        all.split("\n\n").filter(is).filter_map(|w| w.lines().next()?.strip_prefix("worktree ").map(String::from)).collect()
    }

    /// Moving a branch that is checked out leaves its folder with files of the commit before, which look
    /// like somebody's changes there and are committed as such.
    fn free_to_move(&self) -> Result<(), String> {
        let folders = self.folders();
        let Some(folder) = folders.first() else { return Ok(()) };
        let (shown, target) = (name(folder, 300), &self.target);
        if folders.len() > 1 {
            return Err(format!("{target} is checked out in several folders: {}. Nothing was moved. Only one of them could be brought along: free it in the others (git checkout --detach there).", folders.iter().map(|f| name(f, 300)).collect::<Vec<_>>().join(", ")));
        }
        if !self.update_folder {
            return Err(format!("{target} is checked out in {shown}, and moving it would change that folder's work under whoever uses it. Nothing was moved. Either free it there (git -C {shown} checkout --detach), or, if nobody works in it, run this again with --update-folder: it brings that folder along."));
        }
        let open = git(folder, &["status", "--porcelain", "--untracked-files=no"]).ok_or(format!("git status does not answer in {shown}"))?;
        if open.trim().is_empty() && !git_busy(folder) { Ok(()) } else { Err(format!("{target} is checked out in {shown}, with changes that are not committed. Nothing was moved.")) }
    }

    fn merge(&self, tip: &str) -> Result<(), String> {
        let target = &self.target;
        let message = format!("Merge branch '{target}' into {}", self.branch);
        // (`branch.NAME.mergeOptions` may ask for a merge that is none)
        let Err(said) = self.change(&self.root, &["merge", "--no-edit", "--commit", "--no-squash", "--no-ff", "-m", &message, tip]) else { return Ok(()) };
        let open = git(&self.root, &["diff", "--name-only", "--diff-filter=U", "-z"]).unwrap_or_default();
        let files: Vec<String> = crate::git::names(&open).map(|f| name(&f, 200)).collect();
        if files.is_empty() {
            return Err(format!("git could not merge {target} ({}): {}", short_sha(tip), quote_to(&said, 600)));
        }
        // (whoever puts two changes together by hand made something that nobody has checked)
        self.owe(true);
        Err(format!("Merging {target} ({}) into your branch conflicts in {}. The merge is open in this folder: solve it, commit, and run this again.", short_sha(tip), files.join(", ")))
    }

    // ---------------------------------------------------------------- whether it has to be checked

    fn need(&self, head: &str, tip: &str) -> Need {
        let owed = self.owed();
        // the last pass that speaks for this branch's work, by the check that counts (or a wider one)
        let counts = |p: &&Passed| self.check.as_ref().is_none_or(|(c, _)| crate::broken::speaks_for(&p.command, &c.command)) && owed.is_none_or(|since| p.ts > since);
        let ran = self.stands.as_ref().map(|(passed, _)| passed.clone());
        let pass = ran.or_else(|| self.passed.iter().rev().filter(counts).find_map(|p| p.holds(&self.root, tip)));
        if owed.is_some() && pass.is_none() {
            return Need::Check("Your branch has to pass the check first: it failed here before, or a conflict was solved by hand.".into());
        }
        if pass.is_none() && self.check.is_some() {
            return Need::Check("State did not see this work of yours pass the check.".into());
        }
        // what the branch had when it passed; without a check that anybody knows, when it began
        let had = pass.clone().or_else(|| self.began(tip));
        let Some(from) = had.and_then(|had| self.base(&had, tip)) else { return Need::Check(format!("What {} and your branch have in common cannot be told.", self.target)) };
        let since = if pass.is_some() { "since your check" } else { "since your branch began" };
        let unseen = if pass.is_some() { "" } else { " State knows of no check here (--check, or git config state.check)." };
        if from == tip && self.ran {
            return Need::Nothing("The check passed on the merged state.".into());
        }
        if from == tip {
            return Need::Nothing(format!("Nothing else had landed {since}.{unseen}"));
        }
        let commits = tell::commits(&self.root, &from, tip);
        let came = format!("{} landed on {} {since}.", tell::number(&commits), self.target);
        if !self.light {
            return Need::Check(came);
        }
        let verdict = judge(&self.root, Change { from: &from, to: Some(tip) }, Change { from: tip, to: Some(head) });
        let subject = |sha: &str| git(&self.root, &["log", "-1", "--format=%s", sha]).map(|s| format!("{} ({})", short_sha(sha), quote_to(s.trim(), 60)));
        match tell::concern(&self.root, &verdict, &commits, subject) {
            Some(why) => Need::Check(format!("{came} {why}")),
            None => {
                debug_assert!(verdict == Verdict::Clear);
                Need::Nothing(format!("{came} None of it alters what your branch changed or uses, so it was not checked again.{unseen}"))
            }
        }
    }

    /// The commit of the target that the branch began from, before it merged it (again).
    fn began(&self, tip: &str) -> Option<String> {
        let own = git(&self.root, &["rev-list", "--first-parent", "HEAD", &format!("^{tip}")])?;
        self.base(&format!("{}^", own.lines().last()?), tip)
    }

    fn checks(&mut self, head: &str, why: &str) -> Result<(), String> {
        let Some((check, how)) = self.check.clone() else {
            return Err(format!("{why}\nSo the merged state has to be checked, and State knows no check for it. Nothing was moved; your branch has the merge. Name the check: --check CMD, or once for all: git config state.check CMD"));
        };
        self.nothing_open()?;
        self.nothing_forgotten()?;
        println!("{why}\nChecking your branch merged with {}: {} ({how})", self.target, check.run);
        let _ = std::io::stdout().flush();
        let mut out = Output::new(&self.common)?;
        // (`pytest | tail -5` fails when pytest does)
        let (shell, options): (&str, &[&str]) = if Path::new("/bin/bash").exists() { ("/bin/bash", &["-o", "pipefail", "-c"]) } else { ("/bin/sh", &["-c"]) };
        let to = |f: &File| f.try_clone().map(Stdio::from).map_err(|e| e.to_string());
        let done = std::process::Command::new(shell).args(options).arg(&check.run).current_dir(&self.root).stdin(Stdio::null()).stdout(to(&out.0)?).stderr(to(&out.0)?).status().map_err(|e| format!("{shell} does not run: {e}"))?;
        if !done.success() {
            self.owe(true);
            return Err(format!("The check fails on your branch merged with {}. Nothing was moved. Your branch has the merge: repair it, commit, and run this again. The end of the check:\n{}", self.target, out.end()));
        }
        self.still_there()?;
        // (it passed on what lies here now, and that is not what would land)
        self.nothing_open().map_err(|e| format!("The check passed, but files were changed meanwhile, so it does not count. {e}"))?;
        // (it may have been committed to meanwhile: then this speaks for what was there)
        self.owe(false);
        self.ran = true;
        // (without a reflog nothing else tells it)
        self.stands = Some((head.to_string(), head.to_string()));
        self.moved += u32::from(self.sha("HEAD").as_deref() != Some(head));
        if self.moved == 3 {
            return Err(format!("Your branch got new commits during the check, {} times now. Nothing was moved. Run this again when nothing commits to it, the check neither.", self.moved));
        }
        self.passed.push(Passed::now(&self.root, &check.command, head));
        Known { check: None, passed: self.passed.iter().rev().take(1).cloned().collect() }.leave(&self.root, Known::CHECKED);
        Ok(())
    }

    /// When this branch was last left with something that has to pass the check before it lands.
    fn owed(&self) -> Option<Ms> {
        let (commit, at) = std::fs::read_to_string(self.debt()).ok()?.split_once(' ').map(|(c, at)| (c.to_string(), at.trim().parse().ok()))?;
        // (a new branch of the same name owes nothing, one whose commit was amended or rebased does)
        let was_here = || git(&self.root, &["log", "-g", "--format=%H", &format!("refs/heads/{}", self.branch), "--"]).is_some_and(|l| l.lines().any(|l| l == commit));
        at.filter(|_| self.sha(&commit).is_some_and(|c| self.contains("HEAD", &c)) || was_here())
    }

    fn debt(&self) -> PathBuf {
        self.common.join(format!("{}.owes", hash_hex(self.branch.as_bytes())))
    }

    fn owe(&self, yes: bool) {
        let _ = match self.sha("HEAD").filter(|_| yes) {
            Some(head) => std::fs::write(self.debt(), format!("{head} {}", crate::model::now_ms())),
            None => std::fs::remove_file(self.debt()),
        };
    }

    // ---------------------------------------------------------------- the move

    /// Moves the target to the merged state. Some: it seems that somebody else moved it meanwhile, and what
    /// git said.
    fn moves(&self, head: &str, tip: &str) -> Result<Option<String>, String> {
        let (target, local) = (&self.target, format!("refs/heads/{}", self.target));
        if let Some(remote) = &self.remote {
            if let Err(said) = self.change(&self.root, &["push", "-q", remote, &format!("{head}:{local}")]) {
                let rule = crate::light::ways::refusals(&said).iter().any(|r| r.rule);
                let moved = said.contains("[rejected]") || said.contains("fetch first") || said.contains("cannot lock ref");
                if moved && !rule {
                    return Ok(Some(said));
                }
                // (it may have gone through at one of several addresses, or broken off after it was done)
                let there = self.fetch(remote).ok().and_then(|_| self.sha(&format!("refs/remotes/{remote}/{target}"))).is_some_and(|there| self.contains(&there, head));
                let state = if there { format!("But {remote} has your work on {target} now. {target} here was not moved.") } else { "Nothing was moved.".into() };
                if rule {
                    let state = if there { state } else { "Nothing was moved, and another push would be refused as well. Your branch has the merge: bring it in the way this project does, such as a pull request.".into() };
                    return Err(format!("{remote} {} {target}: {}\n{state}", crate::light::ways::NO_PUSH, quote_to(&said, 1_000)));
                }
                return Err(format!("git push {remote} {target}: {}\n{state}", quote_to(&said, 1_000)));
            }
        }
        let had = self.sha(&local);
        // (a commit that somebody made on it here during the push: git knows of no lock)
        if let (Some(remote), Some(had)) = (&self.remote, had.as_ref().filter(|had| !self.contains(head, had))) {
            return Err(format!("{remote} has your work on {target} now, but {target} here has a commit that came meanwhile ({}). It was left as it is: bring the two together (git pull).", short_sha(had)));
        }
        let done = match (self.folders().first(), &had) {
            // (somebody has just checked it out, and was not asked)
            (Some(folder), _) if !self.update_folder => Err(format!("{} has it checked out now", name(folder, 300))),
            // (git moves the branch and the files in one go, and stops at a file somebody has just changed)
            (Some(folder), _) => self.change(folder, &["merge", "-q", "--ff-only", head]),
            // (only from where it was: a push does not know of the lock)
            (None, Some(had)) if self.remote.is_some() || had == tip => self.change(&self.root, &["update-ref", "-m", &format!("land: {}", self.branch), &local, head, had]),
            (None, None) => Ok(()),
            _ => return Ok(Some(format!("{target} moved"))),
        };
        match (done, &self.remote) {
            (Ok(()), _) => Ok(None),
            (Err(said), Some(remote)) => Err(format!("{remote} has your work on {target} now, but {target} here did not follow: {}", quote_to(&said, 600))),
            (Err(said), None) if self.sha(&local).as_deref() == Some(tip) => Err(format!("{target} did not move: {}", quote_to(&said, 600))),
            (Err(said), None) => Ok(Some(said)),
        }
    }
}

/// The lock of a target: whoever merges and moves it holds it. The system gives it back when its holder
/// ends, however that is.
struct Lock(#[allow(dead_code)] File);

impl Lock {
    /// Waits its turn, says so when that takes a while (`PATIENCE`), and gives up when it takes `AT_MOST`: the
    /// other may wait for a remote or for a question that nobody answers.
    fn take(at: &Path, target: &str) -> Result<Lock, String> {
        Lock::wait(at, PATIENCE, AT_MOST, || {
            println!("Another branch is landing on {}. Waiting for it.", name(target, 60));
            let _ = std::io::stdout().flush();
        })
    }

    fn wait(at: &Path, patience: Duration, at_most: Duration, say: impl Fn()) -> Result<Lock, String> {
        let open = std::fs::OpenOptions::new().create(true).append(true).open(at);
        let f = open.map_err(|e| format!("cannot write to {}: {e}", at.display()))?;
        let (done, turn) = std::sync::mpsc::channel();
        // (the system gives turns to those who wait in it; whoever looks now and then may never get one)
        std::thread::spawn(move || drop(done.send(locked(&f).map(|_| f))));
        let turn = turn.recv_timeout(patience).or_else(|_| {
            say();
            turn.recv_timeout(at_most)
        });
        let shown = at.display();
        match turn {
            Ok(Ok(f)) => Ok(Lock(f)),
            Ok(Err(e)) => Err(format!("cannot lock {shown}: {e}")),
            Err(_) => Err(format!("Another landing has held the lock for {} minutes ({shown}). It may wait for a remote or a password. Nothing was moved. End that process (fuser {shown} names it), and run this again.", at_most.as_secs() / 60)),
        }
    }
}

#[cfg(unix)]
fn locked(f: &File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const EXCLUSIVE: i32 = 2;
    // SAFETY: `flock` takes two numbers, and the file is open as long as `f` lives.
    while unsafe { flock(f.as_raw_fd(), EXCLUSIVE) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn locked(_: &File) -> std::io::Result<()> {
    Ok(())
}

/// What a check prints: kept in a file without a name, however long it is.
struct Output(File);

impl Output {
    fn new(dir: &Path) -> Result<Output, String> {
        let at = dir.join(format!("check-{}", std::process::id()));
        let f = std::fs::OpenOptions::new().create(true).truncate(true).read(true).write(true).open(&at).map_err(|e| format!("cannot write to {}: {e}", at.display()))?;
        let _ = std::fs::remove_file(&at);
        Ok(Output(f))
    }

    fn end(&mut self) -> String {
        let mut text = Vec::new();
        let len = self.0.metadata().map(|m| m.len()).unwrap_or(0);
        let _ = self.0.seek(SeekFrom::Start(len.saturating_sub(SHOWN))).and_then(|_| self.0.read_to_end(&mut text));
        String::from_utf8_lossy(&text).trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_that_is_not_given_back_is_not_waited_for_for_ever() {
        let at = crate::scratch::dir("land-lock").join("main.lock");
        let ms = Duration::from_millis;
        let said = std::cell::Cell::new(0);
        let wait = || Lock::wait(&at, ms(30), ms(100), || said.set(said.get() + 1));
        let held = wait().unwrap();
        assert!(wait().err().is_some_and(|e| e.contains("Another landing has held the lock")));
        assert_eq!(said.get(), 1);
        drop(held);
        assert!(Lock::wait(&at, ms(20_000), ms(1), || panic!("it is free")).is_ok());
    }
}
