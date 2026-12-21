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

/// A repository with one commit, and an engine that knows a session in it.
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
    rt.spawn(crate::git::run_scanner(engine.clone(), rx));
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
