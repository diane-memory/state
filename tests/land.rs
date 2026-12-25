//! `state land` with real git and real processes: no daemon runs here.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[path = "../src/scratch.rs"]
mod scratch;

/// One repository whose `main` nobody has checked out, and a worktree for each of `who`.
struct Shop(PathBuf);

impl Shop {
    fn new(name: &str, who: &[&str]) -> Shop {
        let s = Shop(std::fs::canonicalize(scratch::dir(&format!("land-{name}"))).unwrap());
        std::fs::create_dir_all(s.0.join("repo")).unwrap();
        s.put("repo", "shop.py", "def grouper(items, n):\n    return items\n\n\ndef total(items):\n    return sum(items)\n");
        s.put("repo", "more.py", "def other():\n    return 1\n");
        s.sh("repo", "git init -q -b main && git add . && git commit -qm init && git checkout -q --detach");
        for w in who {
            s.sh("repo", &format!("git worktree add -q ../{w} -b {w} main"));
        }
        s
    }

    fn dir(&self, w: &str) -> PathBuf {
        self.0.join(w)
    }

    fn put(&self, w: &str, file: &str, text: &str) {
        std::fs::write(self.dir(w).join(file), text).unwrap();
    }

    fn env(&self, c: &mut Command, w: &str) {
        c.current_dir(self.dir(w)).env_clear().env("PATH", "/usr/bin:/bin").env("HOME", &self.0);
        c.envs([("GIT_AUTHOR_NAME", w), ("GIT_AUTHOR_EMAIL", "t@t"), ("GIT_COMMITTER_NAME", w), ("GIT_COMMITTER_EMAIL", "t@t")]);
    }

    fn sh(&self, w: &str, line: &str) -> String {
        let mut c = Command::new("bash");
        self.env(c.args(["-c", line]), w);
        let out = c.output().unwrap();
        assert!(out.status.success(), "{line}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(&self, w: &str, file: &str, text: &str) {
        self.put(w, file, text);
        self.sh(w, &format!("git add -A && git commit -qm '{w}: {file}'"));
    }

    fn land(&self, w: &str, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_state"));
        self.env(c.arg("land").args(args), w);
        c.stdin(Stdio::null());
        c
    }

    /// Whether it landed, and what it said.
    fn lands(&self, w: &str, args: &[&str]) -> (bool, String) {
        said(self.land(w, args).output().unwrap())
    }

    fn main(&self) -> String {
        self.sh("repo", "git rev-parse main")
    }
}

fn said(o: Output) -> (bool, String) {
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)).trim().to_string())
}

const RUNS: &str = "echo ran >> ../runs; test ! -e fail";

fn runs(s: &Shop) -> usize {
    std::fs::read_to_string(s.0.join("runs")).unwrap_or_default().lines().count()
}

#[test]
fn twenty_branches_land_at_once() {
    let who: Vec<String> = (0..20).map(|i| format!("w{i}")).collect();
    let s = Shop::new("twenty", &who.iter().map(String::as_str).collect::<Vec<_>>());
    for (i, w) in who.iter().enumerate() {
        // every fifth uses what the first one changes
        let text = if i > 0 && i % 5 == 0 { format!("from shop import grouper\n\n\ndef use{i}(a):\n    return grouper(a, 1)\n") } else { format!("def new{i}(a):\n    return a\n") };
        s.commit(w, &format!("f{i}.py"), &text);
    }
    s.commit("w0", "shop.py", "def grouper(items, n, strict):\n    return items\n\n\ndef total(items):\n    return sum(items)\n");
    let running: Vec<_> = who.iter().map(|w| s.land(w, &["--check", RUNS]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()).collect();
    for (w, p) in who.iter().zip(running) {
        let (ok, text) = said(p.wait_with_output().unwrap());
        assert!(ok && text.contains("Landed: main is now "), "{w}: {text}");
    }
    // nothing is lost, and each state of main has the one before it
    for (i, w) in who.iter().enumerate() {
        assert_eq!(s.sh("repo", &format!("git cat-file -t main:f{i}.py")), "blob");
        s.sh("repo", &format!("git merge-base --is-ancestor {w} main"));
    }
    let states = s.sh("repo", "git reflog show --format=%H main");
    let states: Vec<&str> = states.lines().collect();
    assert_eq!(states.len(), 21, "one move each: {states:?}");
    for two in states.windows(2) {
        s.sh("repo", &format!("git merge-base --is-ancestor {} {}", two[1], two[0]));
    }
    // nobody had seen any of them pass: each was checked once, and again only who uses what w0 changed
    assert!((20..=28).contains(&runs(&s)), "{} checks", runs(&s));
}

#[test]
fn what_landed_decides_whether_it_is_checked_again() {
    let s = Shop::new("light", &["ana", "ben", "cleo"]);
    s.commit("ben", "report.py", "from shop import grouper\n\n\ndef columns(a):\n    return grouper(a, 3)\n");
    // while ben's check runs, others land
    s.commit("ana", "more.py", "def other():\n    return 2\n");
    let state = env!("CARGO_BIN_EXE_state");
    let (ok, text) = s.lands("ben", &["--check", &format!("{RUNS} && if [ ! -e ../once ]; then touch ../once; cd ../ana && {state} land --check true; fi")]);
    assert!(ok && text.contains("State did not see this work of yours pass the check.") && text.ends_with("1 commit landed on main since your check. None of it alters what your branch changed or uses, so it was not checked again."), "{text}");
    assert_eq!(runs(&s), 1);
    // and one that concerns the next
    s.commit("cleo", "sheet.py", "from shop import grouper\n\n\ndef rows(a):\n    return grouper(a, 5)\n");
    s.commit("ana", "shop.py", "def grouper(items, n, strict):\n    return items\n\n\ndef total(items):\n    return sum(items)\n");
    std::fs::remove_file(s.0.join("once")).unwrap();
    let (ok, text) = s.lands("cleo", &["--check", &format!("{RUNS} && if [ ! -e ../once ]; then touch ../once; cd ../ana && {state} land --check true; fi")]);
    assert!(ok && text.contains("\"ana: shop.py\") changed grouper(); your rows() uses it.") && text.ends_with("The check passed on the merged state."), "{text}");
    assert_eq!(runs(&s), 3);
    assert_eq!(s.lands("cleo", &[]), (false, "main has all of this branch already: there is nothing to land.".into()));
}

#[test]
fn a_conflict_is_left_open_and_owes_a_check() {
    let s = Shop::new("conflict", &["ana", "ben"]);
    s.commit("ana", "more.py", "def other():\n    return 2\n");
    s.commit("ben", "more.py", "def other():\n    return 3\n");
    assert!(s.lands("ana", &["--check", "true"]).0);
    let main = s.main();
    let (ok, text) = s.lands("ben", &["--check", RUNS]);
    assert!(!ok && text.contains("conflicts in more.py. The merge is open in this folder"), "{text}");
    assert!(s.lands("ben", &[]).1.starts_with("A merge or a rebase is open here."));
    s.commit("ben", "more.py", "def other():\n    return 5\n");
    assert_eq!((s.main(), runs(&s)), (main, 0));
    let (ok, text) = s.lands("ben", &[]);
    assert!(!ok && text.contains("a conflict was solved by hand") && text.contains("Which command does that here? Run this again with --check") && text.contains("Nothing was moved"), "{text}");
    s.sh("ben", &format!("git config state.check '{RUNS}'"));
    let (ok, text) = s.lands("ben", &[]);
    assert!(ok && text.contains("(from git config state.check)"), "{text}");
    assert_eq!(runs(&s), 1);
}

#[test]
fn a_check_that_fails_moves_nothing_and_is_owed() {
    let s = Shop::new("fails", &["ben"]);
    s.commit("ben", "report.py", "def report(a):\n    return a\n");
    let main = s.main();
    let (ok, text) = s.lands("ben", &["--check", "for i in $(seq 3000); do echo line $i; done; echo 'E: 1 failed' >&2; exit 3"]);
    assert!(!ok && text.contains("Nothing was moved. Your branch has the merge: repair it, commit") && text.ends_with("line 3000\nE: 1 failed") && !text.contains("line 1000\n"), "{text}");
    // without a check that anybody knows it would land; it owes one
    let (ok, text) = s.lands("ben", &[]);
    assert!(!ok && text.contains("it failed here before"), "{text}");
    assert_eq!(s.main(), main);
    s.commit("ben", "report.py", "def report(a):\n    return [a]\n");
    let (ok, text) = s.lands("ben", &["--check", RUNS]);
    assert!(ok, "{text}");
    s.commit("ben", "report.py", "def report(a):\n    return [a, a]\n");
    let (ok, text) = s.lands("ben", &[]);
    assert!(ok && text.ends_with("Nothing else had landed since your branch began."), "{text}");
}

/// Who dies while it holds the lock, or while its check runs, is in nobody's way.
#[test]
fn a_killed_process_leaves_no_lock() {
    let s = Shop::new("killed", &["ana", "ben"]);
    s.commit("ana", "a.py", "def a():\n    return 1\n");
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    // (a hook of git's holds the merge up, and so the lock)
    s.sh("repo", "git commit -q --allow-empty -m on && git push -q . HEAD:main");
    let hook = s.dir("repo").join(".git/hooks/pre-merge-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\n[ -e ../held ] && exit 0\ntouch ../held\nexec sleep 5\n").unwrap();
    s.sh("repo", "chmod +x .git/hooks/pre-merge-commit");
    let mut held = s.land("ana", &["--check", "true"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    wait(|| s.0.join("held").exists());
    let mut waits = s.land("ben", &["--check", "true"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert!(waits.try_wait().unwrap().is_none(), "one at a time");
    held.kill().unwrap();
    held.wait().unwrap();
    let (ok, text) = said(waits.wait_with_output().unwrap());
    assert!(ok, "{text}");
    s.sh("repo", "git merge-base --is-ancestor ben main");
}

fn wait(what: impl Fn() -> bool) {
    let t = Instant::now();
    while !what() {
        assert!(t.elapsed() < Duration::from_secs(60), "it did not happen");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_target_that_is_checked_out_somewhere_is_not_moved_under_anybodys_feet() {
    let s = Shop::new("checked-out", &["ben"]);
    s.sh("repo", "git checkout -q main");
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    let main = s.main();
    let (ok, text) = s.lands("ben", &["--check", "true"]);
    assert!(!ok && text.contains(&format!("main is checked out in {}", s.dir("repo").display())) && text.contains("checkout --detach") && text.contains("--update-folder"), "{text}");
    s.put("repo", "more.py", "def other():\n    return 9\n");
    let (ok, text) = s.lands("ben", &["--check", "true", "--update-folder"]);
    assert!(!ok && text.contains("with changes that are not committed"), "{text}");
    assert_eq!(s.main(), main);
    s.sh("repo", "git checkout -q more.py");
    let (ok, text) = s.lands("ben", &["--check", "true", "--update-folder"]);
    assert!(ok, "{text}");
    assert_eq!((s.main() == main, s.sh("repo", "git status --porcelain"), Path::new(&s.dir("repo").join("b.py")).exists()), (false, String::new(), true));
}

#[test]
fn what_is_not_ready_is_refused() {
    let s = Shop::new("not-ready", &["ben"]);
    let no = |args: &[&str], why: &str| {
        let (ok, text) = s.lands("ben", args);
        assert!(!ok && text.contains(why), "{args:?}: {text}");
    };
    no(&[], "there is nothing to land");
    s.put("ben", "more.py", "x = 1\n");
    no(&[], "Not committed yet: more.py. Commit your work first");
    s.sh("ben", "git commit -qam x");
    no(&["--into", "ben"], "This folder is on ben itself");
    no(&["--into", "dev"], "There is no branch dev here");
    s.sh("ben", "git checkout -q --detach");
    no(&[], "No branch is checked out here");
}

/// Two machines and a remote: whoever comes second fetches, looks at what came, and goes round again.
#[test]
fn two_clones_land_on_a_remote() {
    let s = Shop::new("remote", &[]);
    s.sh("repo", "git clone -q --bare . ../origin.git && git clone -q ../origin.git ../ana && git clone -q ../origin.git ../ben");
    for w in ["ana", "ben"] {
        s.sh(w, &format!("git checkout -q -b {w}"));
        s.commit(w, &format!("{w}.py"), &format!("def {w}():\n    return 1\n"));
    }
    let (ok, text) = s.lands("ana", &["--check", RUNS, "--push"]);
    assert!(ok && text.contains(", also at origin. "), "{text}");
    // ben's clone knows nothing of that yet
    let running: Vec<_> = ["ben"].iter().map(|w| s.land(w, &["--check", RUNS, "--push"]).output().unwrap()).collect();
    assert!(running.into_iter().all(|o| said(o).0));
    for w in ["ana", "ben"] {
        s.sh("origin.git", &format!("git cat-file -e main:{w}.py"));
    }
    assert_eq!(s.sh("ben", "git rev-parse main"), s.sh("origin.git", "git rev-parse main"));
    // without --push the way is not to land on a main that is behind
    s.commit("ana", "two.py", "def two():\n    return 1\n");
    s.sh("ana", "git fetch -q");
    let (ok, text) = s.lands("ana", &["--check", RUNS]);
    assert!(!ok && text.contains("To land there: add --push"), "{text}");
    assert!(s.lands("ana", &["--check", RUNS, "--push"]).0);
    assert_eq!(s.sh("ana", "git rev-parse main"), s.sh("origin.git", "git rev-parse main"));
}

impl Shop {
    /// A hook of git's.
    fn hook(&self, at: &str, text: &str) {
        let at = self.dir(at);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, format!("#!/bin/sh\n{text}\n")).unwrap();
        self.sh("repo", &format!("chmod +x '{}'", at.display()));
    }
}

/// `branch.NAME.mergeOptions` can say `--squash` or `--no-commit`: git reports a merge, and HEAD has none.
#[test]
fn main_never_loses_what_landed_whatever_git_is_told_of_merges() {
    for option in ["--squash", "--no-commit", "--ff-only"] {
        let s = Shop::new(&format!("options{option}"), &["ana", "ben"]);
        s.commit("ana", "a.py", "def a():\n    return 1\n");
        s.commit("ben", "b.py", "def b():\n    return 1\n");
        s.passes("ben", RUNS);
        assert!(s.lands("ana", &[]).0);
        s.sh("repo", &format!("git config branch.ben.mergeOptions {option}"));
        let (ok, text) = s.lands("ben", &[]);
        assert!(ok, "{option}: {text}");
        s.sh("repo", "git merge-base --is-ancestor ana main && git merge-base --is-ancestor ben main");
    }
}

#[test]
fn a_merge_that_is_not_there_moves_nothing() {
    let s = Shop::new("undone", &["ana", "ben"]);
    s.commit("ana", "a.py", "def a():\n    return 1\n");
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    assert!(s.lands("ana", &[]).0);
    s.hook("repo/.git/hooks/post-merge", "git reset -q --hard HEAD^");
    let (ok, text) = s.lands("ben", &[]);
    assert!(!ok && text.contains("is not in your branch, although git merged it. Nothing was moved."), "{text}");
    s.sh("repo", "git merge-base --is-ancestor ana main");
}

/// A push takes its time, and `git commit` knows of no lock.
#[test]
fn a_commit_made_on_main_here_during_the_push_is_not_lost() {
    let s = Shop::new("push-meanwhile", &[]);
    s.sh("repo", "git clone -q --bare . ../origin.git && git clone -q ../origin.git ../ana");
    s.sh("ana", "git checkout -q -b ana");
    s.commit("ana", "a.py", "def a():\n    return 1\n");
    s.hook("ana/.git/hooks/pre-push", "git update-ref refs/heads/main $(git commit-tree -p main -m mine main^{tree})");
    let (ok, text) = s.lands("ana", &["--push"]);
    assert!(!ok && text.starts_with("origin has your work on main now, but main here"), "{text}");
    assert_eq!(s.sh("ana", "git log -1 --format=%s main"), "mine");
    s.sh("origin.git", "git cat-file -e main:a.py");
}

/// A push to two addresses goes through at one and fails at the other.
#[test]
fn a_push_that_went_through_by_half_is_not_called_nothing() {
    let s = Shop::new("push-half", &[]);
    s.sh("repo", "git clone -q --bare . ../origin.git && git clone -q --bare . ../second.git && git clone -q ../origin.git ../ana");
    s.hook("second.git/hooks/pre-receive", "echo no; exit 1");
    s.sh("ana", "git remote set-url --add --push origin ../origin.git && git remote set-url --add --push origin ../second.git && git checkout -q -b ana");
    s.commit("ana", "a.py", "def a():\n    return 1\n");
    let (ok, text) = s.lands("ana", &["--push"]);
    assert!(!ok && !text.contains("Nothing was moved") && text.contains("But origin has your work on main now"), "{text}");
    s.sh("origin.git", "git cat-file -e main:a.py");
}

/// What a command said, that has to end by itself.
fn ends(mut c: Command) -> Output {
    let mut p = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let t = Instant::now();
    while p.try_wait().unwrap().is_none() {
        if t.elapsed() > Duration::from_secs(45) {
            p.kill().unwrap();
            panic!("it does not end");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    p.wait_with_output().unwrap()
}

/// A push that is refused although nothing came is refused the next time, too.
#[test]
fn a_push_that_cannot_go_through_is_given_up() {
    let s = Shop::new("push-stuck", &[]);
    s.sh("repo", "git clone -q --bare . ../origin.git && git clone -q ../origin.git ../ana");
    s.sh("ana", "git checkout -q -b ana");
    s.commit("ana", "a.py", "def a():\n    return 1\n");
    std::fs::write(s.dir("origin.git").join("refs/heads/main.lock"), "").unwrap();
    let t = Instant::now();
    let (ok, text) = said(ends(s.land("ana", &["--push"])));
    assert!(!ok && text.contains("cannot lock ref"), "{text}");
    assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
}

/// `git fetch origin main` takes a tag of that name, and a clone of one branch keeps no other.
#[test]
fn the_remotes_branch_is_fetched_whatever_else_is_there() {
    let s = Shop::new("fetched", &[]);
    s.sh("repo", "git branch dev main && git clone -q --bare . ../origin.git && git -C ../origin.git tag main main");
    s.sh("repo", "git clone -q ../origin.git ../ana && git clone -q --single-branch -b dev ../origin.git ../ben && git clone -q ../origin.git ../cleo");
    s.sh("cleo", "git commit -q --allow-empty -m cleo && git push -q origin HEAD:refs/heads/main");
    for w in ["ana", "ben"] {
        s.sh(w, &format!("git checkout -q -b {w}"));
        s.commit(w, &format!("{w}.py"), &format!("def {w}():\n    return 1\n"));
        let (ok, text) = said(ends(s.land(w, &["--check", RUNS, "--push", "--into", "main"])));
        assert!(ok, "{w}: {text}");
        s.sh("origin.git", &format!("git cat-file -e refs/heads/main:{w}.py"));
    }
}

/// Two agents in one folder, or a check that goes to another branch: that branch's work is not this one's.
#[test]
fn a_folder_that_went_to_another_branch_lands_nothing() {
    let s = Shop::new("switched", &["ben", "other"]);
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    s.commit("other", "wip.py", "def wip():\n    return 1\n");
    s.sh("other", "git checkout -q --detach");
    let main = s.main();
    let (ok, text) = s.lands("ben", &["--check", "git checkout -q other"]);
    assert!(!ok && text.contains("another branch"), "{text}");
    assert_eq!(s.main(), main);
}

/// Git may keep no reflog, and it is the daemon's checks that need one, not the one that just ran.
#[test]
fn a_check_that_passed_counts_without_a_reflog() {
    let s = Shop::new("no-reflog", &[]);
    s.sh("repo", "git config core.logAllRefUpdates false && git worktree add -q ../ben -b ben main && git worktree add -q ../ana -b ana main");
    s.commit("ana", "a.py", "def a():\n    return 1\n");
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    let state = env!("CARGO_BIN_EXE_state");
    let (ok, text) = s.lands("ben", &["--check", &format!("{RUNS}; [ $(wc -l < ../runs) -lt 5 ] || exit 1; [ -e ../once ] || {{ touch ../once; cd ../ana && {state} land --check true; }}")]);
    assert!(ok && text.contains("None of it alters what your branch"), "{text}");
    assert_eq!(runs(&s), 1);
}

#[test]
fn a_pipe_does_not_hide_that_the_check_failed() {
    let s = Shop::new("pipe", &["ben"]);
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    let main = s.main();
    let (ok, text) = s.lands("ben", &["--check", "(echo '1 failed'; exit 1) | tail -5"]);
    assert!(!ok && text.contains("The check fails") && text.ends_with("1 failed"), "{text}");
    assert_eq!(s.main(), main);
    assert!(s.lands("ben", &["--check", "echo '1 passed' | tail -5"]).0);
}

/// The check would pass with it, and whoever gets main does not have it.
#[test]
fn a_file_that_was_forgotten_stops_the_check() {
    let s = Shop::new("forgotten", &["ben"]);
    s.commit("ben", "b.py", "import helper\n");
    s.put("ben", "helper.py", "x = 1\n");
    s.put("ben", "notes.txt", "to do\n");
    let main = s.main();
    let (ok, text) = s.lands("ben", &["--check", "test -e helper.py"]);
    assert!(!ok && text.contains("helper.py") && !text.contains("notes.txt") && text.contains("not in git"), "{text}");
    assert_eq!(s.main(), main);
    s.sh("ben", "git add helper.py && git commit -qm helper");
    assert!(s.lands("ben", &["--check", "test -e helper.py"]).0);
}

#[test]
fn a_check_that_changed_files_does_not_count() {
    let s = Shop::new("changes", &["ben"]);
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    let main = s.main();
    for _ in 0..2 {
        let (ok, text) = s.lands("ben", &["--check", "echo 'y = 1' >> more.py"]);
        assert!(!ok && text.contains("Not committed yet: more.py"), "{text}");
        s.sh("ben", "git checkout -q .");
    }
    assert_eq!(s.main(), main);
}

impl Shop {
    /// `check` passes on this branch and is remembered, and nothing lands: git does not let main move.
    fn passes(&self, w: &str, check: &str) {
        self.hook("repo/.git/hooks/reference-transaction", "[ \"$1\" = prepared ] && grep -q ' refs/heads/main$' && exit 1\nexit 0");
        let (ok, text) = self.lands(w, &["--check", check]);
        assert!(!ok && text.contains("main did not move"), "{text}");
        std::fs::remove_file(self.dir("repo/.git/hooks/reference-transaction")).unwrap();
    }
}

/// `cargo clippy` passes where `cargo clippy -- -D warnings` fails.
#[test]
fn a_check_without_an_option_of_the_chosen_one_does_not_count_for_it() {
    let s = Shop::new("narrower", &["ben"]);
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    s.sh("repo", "mkdir ../bin && printf '#!/bin/sh\\necho ran >> ../runs\\ncase \"$*\" in *warnings*) exit 1;; esac\\n' > ../bin/cargo && chmod +x ../bin/cargo");
    let cargo = s.dir("bin/cargo").display().to_string();
    s.passes("ben", &format!("{cargo} clippy"));
    let (ok, text) = s.lands("ben", &["--check", &format!("{cargo} clippy -- -D warnings")]);
    assert!(!ok && text.contains("The check fails"), "{text}");
    let (ok, text) = s.lands("ben", &["--check", &format!("RUN_SLOW=1 {cargo} clippy")]);
    assert!(ok && runs(&s) == 3, "{text}");
}

/// `npm test` is another check in each folder of a project.
#[test]
fn a_check_counts_for_the_folder_it_ran_in() {
    let s = Shop::new("folders", &["ben"]);
    s.sh("ben", "mkdir api web");
    s.commit("ben", "api/check.py", "print('ok')\n");
    s.commit("ben", "web/check.py", "raise SystemExit('web is broken')\n");
    s.passes("ben/api", "python3 check.py");
    let (ok, text) = s.lands("ben/web", &["--check", "python3 check.py"]);
    assert!(!ok && text.contains("web is broken"), "{text}");
    let (ok, text) = s.lands("ben/api", &["--check", "python3 check.py"]);
    assert!(ok, "{text}");
}

/// What passed is this branch, not what somebody else has on theirs.
#[test]
fn a_branch_that_did_not_land_and_was_merged_has_to_be_checked() {
    let s = Shop::new("others", &["ana", "ben"]);
    s.commit("ben", "b.py", "from shop import grouper\n\n\ndef columns(a):\n    return grouper(a, 3)\n");
    s.commit("ana", "shop.py", "def grouper(items, n, strict):\n    return items\n");
    s.passes("ben", RUNS);
    s.sh("ben", "git merge -q --no-edit ana");
    let (ok, text) = s.lands("ben", &["--check", RUNS]);
    assert!(ok && text.contains("The check passed on the merged state."), "{text}");
    assert_eq!(runs(&s), 2);
}

#[test]
fn main_in_two_folders_or_by_another_name_is_not_moved_under_them() {
    let s = Shop::new("two-folders", &["ben"]);
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    s.sh("repo", "git checkout -q main && git symbolic-ref refs/heads/master refs/heads/main");
    let (ok, text) = s.lands("ben", &["--into", "master"]);
    assert!(!ok && text.contains("main is checked out in"), "{text}");
    s.sh("repo", "git worktree add -q -f ../second main");
    let (ok, text) = s.lands("ben", &["--update-folder"]);
    assert!(!ok && text.contains("second"), "{text}");
    for w in ["repo", "second"] {
        assert_eq!(s.sh(w, "git status --porcelain"), "", "{w}");
    }
    s.sh("second", "git checkout -q --detach");
    assert!(s.lands("ben", &["--update-folder", "--into", "master"]).0);
    assert_eq!(s.sh("repo", "git status --porcelain && ls b.py"), "b.py");
}

/// Git tells the commands of an alias and of a hook which repository they are in, and that would go for
/// every folder that is looked at.
#[test]
fn it_works_as_an_alias_of_git() {
    let s = Shop::new("alias", &["ben"]);
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    s.sh("repo", &format!("git checkout -q main && git config alias.land '!{} land --update-folder'", env!("CARGO_BIN_EXE_state")));
    s.sh("ben", "git land");
    assert_eq!(s.sh("repo", "git status --porcelain && ls b.py"), "b.py");
}

#[test]
fn a_commit_that_was_made_anew_still_owes_its_check() {
    let s = Shop::new("amended", &["ben"]);
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    assert!(!s.lands("ben", &["--check", "false"]).0);
    s.sh("ben", "git commit -q --amend -m again");
    let (ok, text) = s.lands("ben", &[]);
    assert!(!ok && text.contains("it failed here before"), "{text}");
    // a new branch of that name owes nothing
    s.sh("ben", "git checkout -q --detach && git branch -D ben && git checkout -q -b ben");
    let (ok, text) = s.lands("ben", &[]);
    assert!(ok, "{text}");
}

#[test]
fn who_waits_for_another_landing_says_so() {
    let s = Shop::new("waits", &["ana", "ben"]);
    s.commit("ana", "a.py", "def a():\n    return 1\n");
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    s.passes("ana", RUNS);
    s.passes("ben", RUNS);
    s.sh("repo", "git commit -q --allow-empty -m on && git push -q . HEAD:main");
    s.hook("repo/.git/hooks/pre-merge-commit", "[ -e ../held ] && exit 0\ntouch ../held\nexec sleep 6");
    let mut held = s.land("ana", &[]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    wait(|| s.0.join("held").exists());
    let (ok, text) = s.lands("ben", &[]);
    assert!(ok && text.starts_with("Another branch is landing on main"), "{text}");
    held.wait().unwrap();
}

#[test]
fn a_submodule_that_moved_concerns_everybody_and_is_not_to_be_committed_back() {
    let s = Shop::new("submodule", &["ana", "ben"]);
    s.sh("repo", "git config --global protocol.file.allow always && git init -q -b main ../lib && cd ../lib && echo 1 > l && git add . && git commit -qm 1 && echo 2 > l && git commit -qam 2 && git checkout -q HEAD~1");
    s.sh("ana", "git submodule add -q ../lib lib && git commit -qm lib");
    assert!(s.lands("ana", &[]).0);
    s.sh("ben", "git merge -q main && git submodule update -q --init");
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    s.sh("ana", "git -C lib fetch -q origin main && git -C lib checkout -q FETCH_HEAD && git commit -qam newer");
    assert!(s.lands("ana", &[]).0);
    let (ok, text) = s.lands("ben", &["--check", "test $(cat lib/l) = 2"]);
    assert!(!ok && text.contains("git submodule update"), "{text}");
    s.sh("ben", "git submodule update -q");
    let (ok, text) = s.lands("ben", &["--check", "test $(cat lib/l) = 2"]);
    assert!(ok && text.contains("The check passed on the merged state."), "{text}");
}

/// A check that makes commits, or somebody who goes on working in the folder.
#[test]
fn a_branch_that_moves_during_each_check_is_given_up() {
    let s = Shop::new("restless", &["ben"]);
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    let main = s.main();
    let (ok, text) = said(ends(s.land("ben", &["--check", &format!("{RUNS}; [ $(wc -l < ../runs) -lt 9 ] || exit 1; git commit -q --allow-empty -m more")])));
    assert!(!ok && text.contains("got new commits during the check"), "{text}");
    assert_eq!((s.main(), runs(&s)), (main, 3));
}

/// `git push . HEAD:main` by an agent that does not use `state land`, in the moment of the merge.
#[test]
fn a_commit_that_comes_onto_main_during_the_merge_is_merged_too() {
    let s = Shop::new("between", &["ana", "ben", "cleo"]);
    s.commit("ana", "a.py", "def a():\n    return 1\n");
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    s.passes("ben", RUNS);
    assert!(s.lands("ana", &[]).0);
    s.sh("cleo", "git reset -q --hard main");
    s.commit("cleo", "c.py", "def c():\n    return 1\n");
    s.hook("repo/.git/hooks/pre-merge-commit", "git push -q . cleo:main");
    let (ok, text) = s.lands("ben", &[]);
    assert!(ok && text.contains("2 commits landed on main since your check."), "{text}");
    s.sh("repo", "for w in ana ben cleo; do git merge-base --is-ancestor $w main || exit 1; done");
}

#[test]
fn where_the_judgement_is_switched_off_whatever_landed_is_checked() {
    let s = Shop::new("off", &["ana", "ben"]);
    s.commit("ana", "a.py", "def a():\n    return 1\n");
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    s.passes("ben", RUNS);
    assert!(s.lands("ana", &[]).0);
    s.sh("repo", "git config state.light off");
    let (ok, text) = s.lands("ben", &["--check", RUNS]);
    assert!(ok && text.contains("The check passed on the merged state."), "{text}");
    assert_eq!(runs(&s), 2);
}

#[test]
fn a_main_that_went_apart_from_the_remotes_is_nobodys_to_push() {
    let s = Shop::new("apart", &[]);
    s.sh("repo", "git clone -q --bare . ../origin.git && git clone -q ../origin.git ../ana && git clone -q ../origin.git ../ben");
    s.sh("ben", "git commit -q --allow-empty -m theirs && git push -q");
    s.sh("ana", "git commit -q --allow-empty -m mine && git checkout -q -b ana");
    s.commit("ana", "a.py", "def a():\n    return 1\n");
    let (ok, text) = s.lands("ana", &["--push"]);
    assert!(!ok && text.contains("main here and at origin have gone apart"), "{text}");
    assert_eq!(s.sh("origin.git", "git log -1 --format=%s main"), "theirs");
}

/// What somebody committed on main here and did not push stays here: `--push` publishes the branch and nothing else.
#[test]
fn what_was_not_pushed_from_main_here_is_not_published() {
    for began_from_it in [false, true] {
        let s = Shop::new("unpushed", &[]);
        s.sh("repo", "git clone -q --bare . ../origin.git && git clone -q ../origin.git ../clone");
        let mine = "echo 1 > mine.txt && git add mine.txt && git commit -qm 'not to be seen yet'";
        let (first, then) = if began_from_it { (mine, "true") } else { ("true", mine) };
        s.sh("clone", &format!("{first} && git worktree add -q ../ana -b ana main && {then} && git checkout -q --detach"));
        s.commit("ana", "a.py", "def a():\n    return 1\n");
        let (main, there) = (s.sh("clone", "git rev-parse main"), s.sh("origin.git", "git rev-parse main"));
        let head = s.sh("ana", "git rev-parse HEAD");
        let (ok, text) = s.lands("ana", &["--check", RUNS, "--push"]);
        assert!(!ok && text.starts_with("main here has 1 commit that origin has not and that your branch did not make: ") && text.contains("(\"not to be seen yet\")") && text.contains("git push origin main"), "{text}");
        let now = [s.sh("clone", "git rev-parse main"), s.sh("origin.git", "git rev-parse main"), s.sh("ana", "git rev-parse HEAD")];
        assert_eq!(now, [main, there, head], "nothing was moved, nor merged");
        assert_eq!(runs(&s), 0);
        // once its author pushed it, it lands
        s.sh("clone", "git push -q origin main");
        let (ok, text) = s.lands("ana", &["--check", RUNS, "--push"]);
        assert!(ok, "{text}");
        assert_eq!(s.sh("clone", "git rev-parse main"), s.sh("origin.git", "git rev-parse main"));
    }
}

/// What the branch itself brought onto main here, without `--push`, is its own.
#[test]
fn what_landed_here_first_is_pushed_later() {
    let s = Shop::new("push-later", &[]);
    s.sh("repo", "git clone -q --bare . ../origin.git && git clone -q ../origin.git ../clone");
    s.sh("clone", "git worktree add -q ../ana -b ana main && git worktree add -q ../ben -b ben main && git checkout -q --detach");
    for n in ["one", "two"] {
        s.commit("ana", &format!("{n}.py"), &format!("def {n}():\n    return 1\n"));
        assert!(s.lands("ana", &["--check", RUNS]).0);
    }
    let (ok, text) = s.lands("ana", &["--check", RUNS, "--push"]);
    assert!(ok && text.contains(", also at origin. "), "{text}");
    assert_eq!(s.sh("ana", "git rev-parse main"), s.sh("origin.git", "git rev-parse main"));
    // but what another branch brought there is that one's
    s.commit("ben", "b.py", "def b():\n    return 1\n");
    assert!(s.lands("ben", &["--check", RUNS]).0);
    s.commit("ana", "three.py", "def three():\n    return 1\n");
    let (ok, text) = s.lands("ana", &["--check", RUNS, "--push"]);
    assert!(!ok && text.contains("that your branch did not make: ") && text.contains("ben: b.py"), "{text}");
}

/// No check is known: what nobody has moved under is landed as it is, and else the check is asked for.
#[test]
fn without_a_check_only_what_nothing_landed_under_lands() {
    let s = Shop::new("no-check", &["ana", "ben"]);
    for w in ["ana", "ben"] {
        s.commit(w, &format!("{w}.py"), &format!("def {w}():\n    return 1\n"));
    }
    let (ok, text) = s.lands("ana", &[]);
    assert!(ok && text.ends_with("Nothing else had landed since your branch began."), "{text}");
    let main = s.main();
    let (ok, text) = s.lands("ben", &[]);
    assert!(!ok && text.starts_with("1 commit landed on main since your branch began.\nSo the merged state has to be checked first. Which command does that here? Run this again with --check \"…\", or name it once for everybody here: git config state.check \"…\"."), "{text}");
    assert_eq!(s.main(), main);
    s.sh("ana", &format!("git config state.check '{RUNS}'"));
    let (ok, text) = s.lands("ben", &[]);
    assert!(ok && text.contains("(from git config state.check)"), "{text}");
}
