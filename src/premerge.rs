//! In the background: would the work in each worktree still merge into its base? `trial` does the
//! merge, in memory.

use crate::engine::Engine;
use crate::git::{git, git_busy};
use crate::model::*;
use std::path::Path;
use std::sync::Arc;

/// One worktree's last trial merge: what it was tried on, and what came out.
#[derive(Clone, Default)]
pub struct TrialRun {
    commits: String,
    edits: u64,
    at: Ms,
    took: Ms,
    pub branch: String,
    /// files that collide; None = it could not be tried
    pub files: Option<Vec<String>>,
}

#[cfg(test)]
impl TrialRun {
    pub fn forget_when(&mut self) {
        self.at = 0;
    }
}

/// Tries to merge every worktree with work in it into its base, when either side moved since the
/// last try. It writes nothing to the repository (see `trial`). A branch that starts to collide is
/// told so the same minute, while it is one file and its agent still has the change in mind.
/// New commits are tried at once; edits at most once a minute, and less often where a try is slow.
pub fn try_merges(engine: &Engine) {
    let wts = engine.read(|s| s.worktrees.values().filter(|w| !w.base.is_empty() && w.base != w.branch).map(|w| (w.path.clone(), w.branch.clone(), w.base.clone(), w.dirty.iter().map(|d| d.path.clone()).collect::<Vec<_>>())).collect::<Vec<_>>());
    for (path, branch, base, dirty) in wts {
        let root = engine.real(&path);
        if !Path::new(&root).is_dir() {
            continue;
        }
        let Some(commits) = git(&root, &["rev-parse", "--verify", &format!("{base}^{{commit}}")]).zip(git(&root, &["rev-parse", "--verify", "HEAD"])).map(|(b, h)| format!("{} {}", b.trim(), h.trim())) else { continue };
        let edits = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for f in &dirty {
                let m = std::fs::symlink_metadata(Path::new(&root).join(f)).ok();
                (f, m.as_ref().map(|m| m.len()), m.and_then(|m| m.modified().ok())).hash(&mut h);
            }
            h.finish()
        };
        let last = engine.trials.lock().unwrap().get(&path).cloned().unwrap_or_default();
        let wait = if last.commits != commits || last.branch != branch { last.took * 20 } else if last.edits != edits { (last.took * 50).max(60_000) } else { continue };
        let now = now_ms();
        if now - last.at < wait || git_busy(&root) {
            continue;
        }
        let (b, h) = commits.split_once(' ').unwrap_or_default();
        let files = crate::trial::collisions(Path::new(&root), b, h, &dirty).ok();
        let changed = files != last.files || branch != last.branch;
        engine.trials.lock().unwrap().insert(path.clone(), TrialRun { commits, edits, at: now, took: now_ms() - now, branch, files });
        if changed {
            engine.request_scan(&path);
        }
    }
}

pub async fn run_trials(engine: Arc<Engine>) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let e = engine.clone();
        let _ = tokio::task::spawn_blocking(move || try_merges(&e)).await;
    }
}
