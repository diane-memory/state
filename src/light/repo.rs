//! What holds for a repository as a whole, whichever folder an agent works in: the command that checks it, and
//! whether a server keeps pushes off its main branch. It outlives the daemon, on this machine.

use super::passed::Check;
use crate::engine::Engine;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

const FILE: &str = "landing.json";

/// What `state land` says of a push that a rule of the server keeps out, in front of the branch.
pub const NO_PUSH: &str = "has a rule against pushes to";

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Repo {
    /// the widest check that State saw pass in any of its folders
    #[serde(default)]
    check: Option<Check>,
    /// the branches that a server takes no pushes to
    #[serde(default)]
    ruled: BTreeSet<String>,
}

pub type Repos = HashMap<String, Repo>;

pub fn load(dir: &Path) -> Repos {
    crate::callers::kept(&dir.join(FILE))
}

fn change(engine: &Engine, repo: &str, what: impl FnOnce(&mut Repo)) {
    let mut live = engine.live.lock().unwrap();
    what(live.repos.entry(repo.to_string()).or_default());
    crate::callers::keep(&engine.dir.join(FILE), &live.repos);
}

fn read<T>(engine: &Engine, repo: &str, what: impl FnOnce(&Repo) -> T) -> Option<T> {
    engine.live.lock().unwrap().repos.get(repo).map(what)
}

/// The server takes no pushes to the branch `of`: whoever is told of a way there would be led around the review.
pub fn ruled(engine: &Engine, repo: &str, of: &str) {
    if !is_ruled(engine, repo, of) {
        change(engine, repo, |r| r.ruled.extend([of.to_string()]));
    }
}

pub fn is_ruled(engine: &Engine, repo: &str, of: &str) -> bool {
    read(engine, repo, |r| r.ruled.contains(of)).unwrap_or(false)
}

/// A check passed somewhere in the repository. (One that names what lies outside of it is somebody's own.)
pub fn passed(engine: &Engine, repo: &str, check: &Check) {
    let outside = |w: &String| w.starts_with(['/', '~']) || w.split('/').any(|p| p == "..");
    let wider = |r: &Repo| r.check.as_ref().is_none_or(|c| c.command != check.command && crate::broken::wider(&c.command, &check.command) == check.command);
    if read(engine, repo, wider).unwrap_or(true) && !crate::shell::commands(&check.run).iter().any(|c| c.words.iter().any(outside) || outside(&c.dir.to_string_lossy().to_string())) {
        change(engine, repo, |r| r.check = Some(check.clone()));
    }
}

/// The check that others passed, if its program is in the worktree `root`, too (`.venv/bin/pytest` may not be).
pub fn check(engine: &Engine, repo: &str, root: &str) -> Option<Check> {
    let check = read(engine, repo, |r| r.check.clone())??;
    let there = |c: &crate::shell::Command| crate::shell::run(&c.words).first().is_none_or(|p| !p.contains('/') || Path::new(root).join(&c.dir).join(p).exists());
    crate::shell::commands(&check.run).iter().all(there).then_some(check)
}

/// A push that did not go through, as git prints it.
#[derive(Clone, Debug, PartialEq)]
pub struct Refusal {
    /// the branch it was to
    pub branch: String,
    /// the server has a rule against it; otherwise the branch had moved
    pub rule: bool,
}

/// ` ! [remote rejected] HEAD -> main (protected branch hook declined)`, ` ! [rejected] HEAD -> main (fetch first)`
pub fn refusals(out: &str) -> Vec<Refusal> {
    let read = |l: &str| {
        let (server, rest) = match l.split_once("[remote rejected]") {
            Some((_, rest)) => (true, rest),
            None => (false, l.split_once("[rejected]")?.1),
        };
        let to = rest.split_once("-> ")?.1;
        let (branch, why) = to.split_once(' ').unwrap_or((to, ""));
        // (somebody else pushed at the same moment, or the server had trouble of its own)
        let passing = ["cannot lock ref", "failed to update ref", "incorrect old value", "reference already exists", "stale info", "nternal", "imeout", "unpacker error", "atomic"].iter().any(|w| why.contains(w));
        // (its trouble says nothing of either)
        let rule = server && !passing;
        (rule || !server || why.contains("lock") || why.contains("old value")).then(|| Refusal { branch: branch.strip_prefix("refs/heads/").unwrap_or(branch).to_string(), rule })
    };
    out.lines().filter_map(read).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_refused_push_says() {
        let of = |t: &str| refusals(t).into_iter().map(|r| (r.branch, r.rule)).collect::<Vec<_>>();
        for (line, branch, rule) in [
            (" ! [rejected]        HEAD -> main (fetch first)", "main", false),
            (" ! [rejected]        HEAD -> main (non-fast-forward)", "main", false),
            (" ! [remote rejected] HEAD -> main (cannot lock ref 'refs/heads/main': is at 1a but expected 2b)", "main", false),
            (" ! [remote rejected] main -> main (protected branch hook declined)", "main", true),
            (" ! [remote rejected] main -> main (push declined due to repository rule violations)", "main", true),
            (" ! [remote rejected] HEAD -> refs/heads/main (pre-receive hook declined)", "main", true),
            (" ! [remote rejected] HEAD -> main (TF402455: Pushes to this branch are not permitted; you must use a pull request to update this branch.)", "main", true),
            (" ! [remote rejected] HEAD -> feat/a (branch is currently checked out)", "feat/a", true),
        ] {
            assert_eq!(of(&format!("To git@x:a/b\n{line}\nerror: failed to push some refs")), [(branch.to_string(), rule)], "{line}");
        }
        assert!(of("Everything up-to-date\n! [remote rejected] main -> main (Internal Server Error)\nmy [rejected] list").is_empty());
    }
}
