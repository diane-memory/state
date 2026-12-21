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
    let tmp = std::env::temp_dir().join(format!("state-watch-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("shop/src")).unwrap();
    let dir = std::fs::canonicalize(tmp.join("shop")).unwrap();
    std::fs::write(dir.join("src/a.ts"), "export const a = 1;\n").unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "init"]);
    let engine = Engine::open(&tmp.join("data")).unwrap();
    session(&engine, "s1", &dir);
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

fn within(secs: u64, what: &str, ok: impl Fn() -> bool) {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed() < Duration::from_secs(secs), "not within {secs} s: {what}");
        std::thread::sleep(Duration::from_millis(50));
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
    within(10, "the first scan", || scans() > 0);
    std::thread::sleep(Duration::from_secs(1));
    let before = scans();
    std::thread::sleep(Duration::from_secs(4));
    // the slow round may fall in, or two where this machine has no watcher left to give
    assert!(scans() - before <= 3, "{} scans in 4 s of an idle repository", scans() - before);
    std::fs::write(dir.join("src/a.ts"), "export const a = 2;\n").unwrap();
    within(5, "the write is seen", || dirty(&engine, &dir) == ["src/a.ts"]);
}

/// The daemon's inotify watches on this repository, by folder; None where the system gave none.
#[cfg(target_os = "linux")]
fn watches(engine: &Engine) -> Option<usize> {
    engine.metrics.watch_problem.lock().unwrap().is_empty().then(|| {
        let of = |f: std::fs::DirEntry| std::fs::read_to_string(f.path()).unwrap_or_default().lines().filter(|l| l.starts_with("inotify")).count();
        std::fs::read_dir("/proc/self/fdinfo").unwrap().flatten().map(of).max().unwrap_or(0)
    })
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
    let _rt = scanner(&engine);
    within(10, "the first scan", || engine.metrics.git_scans.load(Relaxed) > 0);
    let Some(n) = watches(&engine) else { return eprintln!("no inotify to be had here: not checked") };
    assert!(n < 200, "{n} watches for a repository of two folders");
    // a folder that appears later, with what is in it, and one below it
    std::fs::create_dir_all(dir.join("lib/deep")).unwrap();
    std::thread::sleep(Duration::from_millis(1000));
    std::fs::write(dir.join("lib/deep/b.ts"), "export const b = 1;\n").unwrap();
    // sooner than the slow round would find it
    within(3, "a file in a new folder", || dirty(&engine, &dir).contains(&"lib/deep/b.ts".to_string()));
}

#[test]
fn what_cannot_be_watched_is_said_and_still_looked_at() {
    let (dir, engine) = repo("limit");
    let problem = || engine.metrics.watch_problem.lock().unwrap().clone();
    let mut scanner = crate::watch::Scanner::new(engine.clone(), tokio::sync::mpsc::channel(16).0);
    let have = scanner.budget;
    scanner.budget = 1;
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
