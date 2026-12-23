//! The scan loop on real repositories: quiet when nothing changes, prompt when something does.

use crate::engine::Engine;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git").arg("-C").arg(dir).args(["-c", "user.email=t@t", "-c", "user.name=t"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A repository with one commit, and an engine with a session in it.
fn repo(name: &str) -> (PathBuf, Arc<Engine>) {
    let (dir, engine) = empty(name);
    session(&engine, "s1", &dir);
    (dir, engine)
}

/// The same with nobody in it yet.
fn empty(name: &str) -> (PathBuf, Arc<Engine>) {
    let tmp = crate::scratch::dir(&format!("watch-{name}"));
    std::fs::create_dir_all(tmp.join("shop/src")).unwrap();
    let dir = std::fs::canonicalize(tmp.join("shop")).unwrap();
    std::fs::write(dir.join("src/a.ts"), "export const a = 1;\n").unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "init"]);
    let engine = Engine::open(&tmp.join("data")).unwrap();
    (dir, engine)
}

fn session(engine: &Arc<Engine>, id: &str, dir: &Path) {
    crate::hooks::handle(engine, "claude", json!({"hook_event_name": "SessionStart", "session_id": id, "cwd": dir}).to_string().as_bytes());
}

/// The daemon's scan loop, for as long as the value lives.
fn scanner(engine: &Arc<Engine>) -> tokio::runtime::Runtime {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    *engine.scan_tx.lock().unwrap() = Some(tx);
    rt.spawn(crate::watch::run(engine.clone(), rx));
    rt
}

/// Wait for it. (A minute is for ever here: on a busy machine a scan may take seconds.)
fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed() < Duration::from_secs(60), "waited too long for: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The scan loop by hand: a round for what came in, and the changes that were reported. (With the
/// loop running, a slow round finds what no notification told of.)
struct ByHand(crate::watch::Scanner, tokio::sync::mpsc::Receiver<crate::watch::Seen>);

impl ByHand {
    fn new(engine: &Arc<Engine>) -> ByHand {
        let (tx, rx) = tokio::sync::mpsc::channel(4096);
        ByHand(crate::watch::Scanner::new(engine.clone(), tx), rx)
    }

    fn round(&mut self) -> Vec<PathBuf> {
        let (mut news, mut changed) = (Default::default(), vec![]);
        while let Ok(s) = self.1.try_recv() {
            if let crate::watch::Seen::Changed(p) = &s {
                changed.push(p.clone());
            }
            self.0.take(s, &mut news);
        }
        self.0.round(news);
        changed
    }

    /// Writes to this file are reported.
    fn hears(&mut self, file: &Path) {
        until("a notification of a write", || {
            std::fs::write(file, "export const a = 3;\n").unwrap();
            self.round().iter().any(|p| p == file)
        });
    }
}

fn dirty(engine: &Engine, dir: &Path) -> Vec<String> {
    engine.read(|s| s.worktrees.get(dir.to_str().unwrap()).map(|w| w.dirty.iter().map(|d| d.path.clone()).collect()).unwrap_or_default())
}

#[test]
fn a_scan_does_not_start_the_next_one() {
    let (dir, engine) = repo("idle");
    let _rt = scanner(&engine);
    let scans = || engine.metrics.git_scans.load(Relaxed);
    until("the first scan", || scans() > 0);
    // the slow round may fall in, or two where this machine has no watcher left to give
    until("the repository to be left alone", || {
        let before = scans();
        std::thread::sleep(Duration::from_secs(4));
        scans() - before <= 3
    });
    std::fs::write(dir.join("src/a.ts"), "export const a = 2;\n").unwrap();
    until("the write is seen", || dirty(&engine, &dir) == ["src/a.ts"]);
}

/// The system gives this user's programs 128 watchers in all, and editors and agents may hold them.
fn blind(engine: &Engine) -> bool {
    let none = !engine.metrics.watch_problem.lock().unwrap().is_empty();
    if none {
        eprintln!("no file watcher to be had here: not checked");
    }
    none
}

/// The daemon's inotify watches on this repository, by folder.
#[cfg(target_os = "linux")]
fn watches() -> usize {
    let of = |f: std::fs::DirEntry| std::fs::read_to_string(f.path()).unwrap_or_default().lines().filter(|l| l.starts_with("inotify")).count();
    std::fs::read_dir("/proc/self/fdinfo").unwrap().flatten().map(of).max().unwrap_or(0)
}

#[test]
#[cfg(target_os = "linux")]
fn ignored_folders_take_no_watches_and_new_ones_are_seen() {
    let (dir, engine) = repo("folders");
    std::fs::write(dir.join(".gitignore"), "out/\n").unwrap();
    for i in 0..300 {
        std::fs::create_dir_all(dir.join(format!("out/p{i}"))).unwrap();
        std::fs::create_dir_all(dir.join(format!("node_modules/p{i}"))).unwrap();
    }
    git(&dir, &["add", ".gitignore"]);
    git(&dir, &["commit", "-qm", "ignore"]);
    let mut scanner = ByHand::new(&engine);
    scanner.round();
    if blind(&engine) {
        return;
    }
    let n = watches();
    assert!(n < 200, "{n} watches for a repository of two folders");
    // a folder that appears later, with what is in it, and one below it
    std::fs::create_dir_all(dir.join("lib/deep")).unwrap();
    scanner.hears(&dir.join("lib/deep/b.ts"));
    assert!(dirty(&engine, &dir).contains(&"lib/deep/b.ts".to_string()));
}

#[test]
fn a_folder_that_holds_only_ignored_files_is_watched_and_an_ignored_one_is_not() {
    let (dir, _engine) = empty("which");
    std::fs::write(dir.join(".gitignore"), "*.log\ndist/\n").unwrap();
    for f in ["logs/x.log", "pkg/dist/deep/x.js", "dist/x.js", "node_modules/m/x.js"] {
        std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
        std::fs::write(dir.join(f), "x").unwrap();
    }
    let mut watched: Vec<String> = crate::watch::folders(&dir, &[dir.clone()].into()).iter().map(|p| p.strip_prefix(&dir).unwrap().display().to_string()).collect();
    watched.sort();
    assert_eq!(watched, ["", "logs", "pkg", "src"]);
}

#[test]
fn a_folder_that_moves_away_takes_those_below_it_off_the_count() {
    let (dir, engine) = repo("moved");
    let mut scanner = crate::watch::Scanner::new(engine, tokio::sync::mpsc::channel(16).0);
    scanner.folders.extend(["lib", "lib/a", "lib/a/b", "lib2"].map(|f| dir.join(f)));
    scanner.take(crate::watch::Seen::Gone(dir.join("lib")), &mut Default::default());
    assert_eq!(scanner.folders.into_iter().collect::<Vec<_>>(), [dir.join("lib2")]);
}

/// Two sessions commit to one file on two branches: an overlap, open while both are around.
fn two_branches(name: &str) -> (PathBuf, Arc<Engine>, tokio::runtime::Runtime, [PathBuf; 2]) {
    let (dir, engine) = empty(name);
    let rt = scanner(&engine);
    let trees = ["x", "y"].map(|b| {
        git(&dir, &["worktree", "add", "-q", &format!("../{b}"), "-b", b]);
        let tree = dir.parent().unwrap().join(b);
        session(&engine, b, &tree);
        tree
    });
    for t in &trees {
        let id = t.file_name().unwrap().to_str().unwrap();
        std::fs::write(t.join("src/a.ts"), format!("export const a = '{id}';\n")).unwrap();
        let step = json!({"hook_event_name": "PostToolUse", "session_id": id, "cwd": t, "tool_name": "Edit", "tool_use_id": id, "tool_input": {"file_path": t.join("src/a.ts")}});
        crate::hooks::handle(&engine, "claude", step.to_string().as_bytes());
        git(t, &["commit", "-qam", id]);
        until("the commit is seen", || engine.read(|s| s.worktrees.get(t.to_str().unwrap()).is_some_and(|w| w.ahead == 1)));
    }
    until("the overlap", || overlap(&engine));
    (dir, engine, rt, trees)
}

fn overlap(engine: &Engine) -> bool {
    engine.read(|s| s.conflicts.values().any(|c| c.kind == "overlap" && c.status == "open"))
}

#[test]
fn a_removed_worktree_leaves_with_its_problems() {
    let (dir, engine, _rt, trees) = two_branches("removed");
    for t in &trees {
        let id = t.file_name().unwrap().to_str().unwrap();
        crate::hooks::handle(&engine, "claude", json!({"hook_event_name": "SessionEnd", "session_id": id, "cwd": t}).to_string().as_bytes());
        git(&dir, &["worktree", "remove", "--force", t.to_str().unwrap()]);
        git(&dir, &["branch", "-qD", id]);
    }
    until("both rows leave", || engine.read(|s| s.worktrees.len() == 1));
    let res = engine.read(|s| s.touches.keys().next().cloned()).unwrap();
    assert!(engine.read(|s| s.files.values().all(|by| by.keys().all(|w| Path::new(w) == dir))));
    until("only the main checkout's copy is indexed", || engine.index.read().unwrap().files[&res].len() == 1);
    engine.tick_at(crate::model::now_ms() + 60_000);
    assert!(!overlap(&engine));
    // a new worktree in the same place starts afresh
    git(&dir, &["worktree", "add", "-q", trees[0].to_str().unwrap(), "-b", "again"]);
    session(&engine, "again", &trees[0]);
    until("the new one is listed", || engine.read(|s| s.worktrees.get(trees[0].to_str().unwrap()).is_some_and(|w| w.branch == "again" && w.ahead == 0)));
    until("its copy is indexed", || engine.index.read().unwrap().files[&res].len() == 2);
}

#[test]
fn a_worktree_made_where_another_was_is_watched() {
    let (dir, engine) = repo("again");
    let tree = dir.parent().unwrap().join("x");
    let add = |branch: &str| git(&dir, &["worktree", "add", "-q", tree.to_str().unwrap(), "-b", branch]);
    add("first");
    let mut scanner = ByHand::new(&engine);
    scanner.round();
    if blind(&engine) {
        return;
    }
    scanner.hears(&tree.join("src/a.ts"));
    // at once: there is no look around in between
    git(&dir, &["worktree", "remove", "--force", tree.to_str().unwrap()]);
    add("second");
    // (another file: writes to the first may still be reported)
    scanner.hears(&tree.join("src/b.ts"));
    assert_eq!(engine.read(|s| s.worktrees[tree.to_str().unwrap()].branch.clone()), "second");
}

#[test]
fn a_breaking_change_asks_nothing_of_a_removed_copy() {
    let (dir, engine) = repo("dependent");
    let _rt = scanner(&engine);
    let tree = dir.parent().unwrap().join("x");
    git(&dir, &["worktree", "add", "-q", tree.to_str().unwrap(), "-b", "x"]);
    session(&engine, "x", &tree);
    let edit = |id: &str, at: &Path, file: &str, text: &str| {
        std::fs::write(at.join(file), text).unwrap();
        let step = json!({"hook_event_name": "PostToolUse", "session_id": id, "cwd": at, "tool_name": "Write", "tool_use_id": file, "tool_input": {"file_path": at.join(file)}});
        crate::hooks::handle(&engine, "claude", step.to_string().as_bytes());
    };
    let open = || engine.read(|s| s.conflicts.values().filter(|c| c.kind == "dependency" && c.status == "open").count());
    let listed = || engine.read(|s| s.worktrees.contains_key(tree.to_str().unwrap()));
    edit("x", &tree, "src/b.ts", "import { a } from './a';\nexport const b = a + 1;\n");
    edit("s1", &dir, "src/a.ts", "export const first = 1;\n");
    until("both are listed", || listed() && dirty(&engine, &dir) == ["src/a.ts"]);
    let later = || engine.tick_at(crate::model::now_ms() + 60_000);
    until("a problem with the dependent copy", || {
        later();
        open() == 1
    });
    git(&dir, &["worktree", "remove", "--force", tree.to_str().unwrap()]);
    until("it leaves", || !listed());
    later();
    assert_eq!(open(), 0);
}

#[test]
fn a_worktree_that_may_come_back_stays_for_a_day() {
    let (_dir, engine, rt, trees) = two_branches("unmounted");
    rt.shutdown_background();
    // its folder is not there, but git still lists it: a disk that is not mounted looks the same
    std::fs::remove_dir_all(&trees[0]).unwrap();
    let path = trees[0].to_str().unwrap().to_string();
    let (listed, repos) = engine.read(|s| (s.worktrees.keys().cloned().collect(), s.worktrees.values().map(|w| w.repo.clone()).collect()));
    let gone = |now| crate::watch::gone(&engine, &listed, &repos, now).into_iter().map(|w| w.path).collect::<Vec<_>>();
    let now = crate::model::now_ms();
    assert!(gone(now).is_empty());
    assert_eq!(gone(now + 25 * 3600_000), [path]);
}

#[test]
fn an_edge_speaks_only_of_its_own_worktrees() {
    let tmp = crate::scratch::dir("watch-edge");
    let engine = Engine::open_edge(&tmp, "lap").unwrap();
    let row = |path: &str| crate::model::Body::WorktreeState { wt: crate::model::Worktree { path: path.into(), repo: "shop~1".into(), ahead: 1, updated: crate::model::now_ms(), ..Default::default() } };
    engine.commit("git", None, vec![row("lap:/nowhere/a"), row("desk:/nowhere/a"), row("lap:/nowhere/b")]).unwrap();
    let gone = crate::watch::gone(&engine, &["lap:/nowhere/b".to_string()].into(), &["shop~1".to_string()].into(), crate::model::now_ms());
    assert_eq!(gone.iter().map(|w| (w.path.as_str(), w.gone, w.ahead)).collect::<Vec<_>>(), [("lap:/nowhere/a", true, 0)]);
}

#[test]
fn what_cannot_be_watched_is_said_and_still_looked_at() {
    let (dir, engine) = repo("limit");
    let problem = || engine.metrics.watch_problem.lock().unwrap().clone();
    let mut scanner = crate::watch::Scanner::new(engine.clone(), tokio::sync::mpsc::channel(16).0);
    let have = scanner.budget;
    // (a tree is one watch on a Mac)
    scanner.budget = if cfg!(target_os = "linux") { 1 } else { 0 };
    scanner.round(Default::default());
    assert!(!problem().is_empty());
    if cfg!(target_os = "linux") {
        assert!(problem().contains("sudo sysctl fs.inotify."), "{}", problem());
    }
    std::fs::write(dir.join("src/a.ts"), "export const a = 2;\n").unwrap();
    std::thread::sleep(Duration::from_millis(2100));
    scanner.round(Default::default());
    assert_eq!(dirty(&engine, &dir), ["src/a.ts"]);
    // room again: the next try takes the rest, and the word is taken back
    if scanner.watcher.is_some() {
        scanner.budget = have;
        scanner.known.values_mut().for_each(|k| k.retry = Instant::now());
        scanner.round(Default::default());
        assert_eq!(problem(), "");
    }
}

#[test]
fn a_worktree_that_git_is_still_making_is_left_alone() {
    let (dir, engine) = repo("making");
    let tree = dir.parent().unwrap().join("x");
    git(&dir, &["worktree", "add", "-q", tree.to_str().unwrap(), "-b", "x"]);
    // as it is in the middle of `git worktree add`
    let own = dir.join(".git/worktrees/x");
    let head = std::fs::read(own.join("HEAD")).unwrap();
    std::fs::write(own.join("HEAD"), "0".repeat(40)).unwrap();
    std::fs::write(own.join("locked"), "initializing").unwrap();
    std::fs::rename(own.join("index"), own.join("index.lock")).unwrap();
    let mut scanner = crate::watch::Scanner::new(engine.clone(), tokio::sync::mpsc::channel(16).0);
    scanner.round(Default::default());
    std::fs::write(own.join("HEAD"), head).unwrap();
    std::fs::rename(own.join("index.lock"), own.join("index")).unwrap();
    std::fs::remove_file(own.join("locked")).unwrap();
    session(&engine, "x", &tree);
    std::thread::sleep(Duration::from_millis(10_100));
    scanner.round(Default::default());
    let projects: std::collections::BTreeSet<String> = engine.read(|s| s.worktrees.values().map(|w| w.repo.clone()).collect());
    assert_eq!((engine.read(|s| s.worktrees.len()), projects.len()), (2, 1), "two worktrees of one project: {projects:?}");
    let res = format!("file:{}/src/a.ts", projects.first().unwrap());
    assert_eq!(engine.index.read().unwrap().files[&res].len(), 2, "both copies are indexed");
}

#[test]
fn an_edit_made_while_the_worktree_is_first_read_counts() {
    let (dir, engine) = repo("late");
    // git looked before the edit: here because it is told not to look
    git(&dir, &["update-index", "--assume-unchanged", "src/a.ts"]);
    std::fs::write(dir.join("src/a.ts"), "export const b = 1;\n").unwrap();
    std::fs::File::options().write(true).open(dir.join("src/a.ts")).unwrap().set_modified(std::time::SystemTime::now() + Duration::from_secs(60)).unwrap();
    let step = json!({"hook_event_name": "PostToolUse", "session_id": "s1", "cwd": dir, "tool_name": "Edit", "tool_use_id": "e", "tool_input": {"file_path": dir.join("src/a.ts")}});
    crate::hooks::handle(&engine, "claude", step.to_string().as_bytes());
    until("the edit and the changed API", || engine.read(|s| s.touches.iter().any(|(res, _)| s.changes_of(res).next().is_some())));
}

/// An API change that could not be recorded (the log was locked) is recorded by the next scan,
/// whether a scan or the hook of the edit saw it first.
#[test]
fn a_change_the_log_could_not_take_is_found_again() {
    let (dir, engine) = repo("locked-log");
    let mut w = crate::scan::open_worktree(&engine, engine.git_info(dir.to_str().unwrap()).unwrap());
    crate::scan::scan_one(&engine, &mut w);
    let other = rusqlite::Connection::open(dir.parent().unwrap().join("data/state.db")).unwrap();
    let res = crate::index::file_res(&w.info.repo, "src/a.ts");
    let changes = || engine.history_after(0, 1000).iter().filter(|e| matches!(&e.body, crate::model::Body::ContractChanged { resource, .. } if *resource == res)).count();
    let hook = || crate::hooks::handle(&engine, "claude", json!({"hook_event_name": "PostToolUse", "session_id": "s1", "cwd": dir, "tool_name": "Write", "tool_use_id": "t1", "tool_input": {"file_path": dir.join("src/a.ts")}, "tool_response": {}}).to_string().as_bytes());
    for by_hook in [true, false] {
        let before = changes();
        std::fs::write(dir.join("src/a.ts"), format!("export const b{by_hook} = 1;\n")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        if by_hook { drop(hook()) } else { crate::scan::scan_one(&engine, &mut w) }
        other.execute_batch("ROLLBACK").unwrap();
        assert_eq!(changes(), before);
        crate::scan::scan_one(&engine, &mut w);
        assert!(changes() > before, "by the hook: {by_hook}");
    }
}

/// A bug in State costs the step it hits, not all that happens in the worktree after it.
#[test]
fn a_bug_does_not_stop_the_scan_of_a_worktree() {
    let (dir, engine) = repo("scan-bug");
    let mut w = crate::scan::open_worktree(&engine, engine.git_info(dir.to_str().unwrap()).unwrap());
    crate::scan::scan_one(&engine, &mut w);
    std::fs::write(dir.join("src/a.ts"), "export const b = 1;\n").unwrap();
    crate::engine::BREAK.with(|b| b.set(Some("apply")));
    for _ in 0..3 {
        crate::scan::scan_one(&engine, &mut w);
    }
    crate::engine::BREAK.with(|b| b.set(None));
    assert_eq!(engine.metrics.failed_steps.load(Relaxed), 1);
    assert_eq!(dirty(&engine, &dir), ["src/a.ts"]);
}

/// `origin/HEAD` still names `origin/master` in a clone made before the server renamed it, and a fetch with `--prune` took
/// that away: the branch work goes into is the one that is there.
#[test]
fn the_base_is_a_branch_that_exists() {
    let (dir, _engine) = repo("renamed-base");
    git(&dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&dir, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/master"]);
    let base = crate::git::base_branch(&dir.to_string_lossy());
    assert!(crate::git::git(&dir.to_string_lossy(), &["rev-parse", "--verify", "--quiet", &base]).is_some(), "there is no {base:?} here");
}
