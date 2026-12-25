//! How work reaches the main branch of a repository, as far as this machine saw it: `state land` is named only where
//! agents themselves were seen to move that very branch. Where work goes there by pull requests, or a server
//! keeps pushes off it, an agent that took up the advice would go around the review.

use crate::engine::Engine;
use crate::model::{now_ms, Ms};
use std::collections::HashMap;

/// How long that an agent moved the branch says how it is done there.
const HOLDS: Ms = 24 * 3_600_000;
/// So many moves are kept.
const KEPT: usize = 20;

const FILE: &str = "ways.json";

/// What `state land` says of a push that a rule of the server keeps out, in front of the branch.
pub const NO_PUSH: &str = "has a rule against pushes to";

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Moved {
    pub by: String,
    pub ts: Ms,
    /// it was the remote's branch, not the one here
    pub remote: bool,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Way {
    /// agents that moved the branch by a push or `state land` of their own, the last one last
    pub(super) moved: Vec<Moved>,
    /// a server refused a push to it by a rule
    #[serde(default)]
    ruled: bool,
}

/// By repository and branch.
pub type Ways = HashMap<String, Way>;

pub fn load(dir: &std::path::Path) -> Ways {
    crate::callers::kept(&dir.join(FILE))
}

fn key(repo: &str, of: &str) -> String {
    format!("{repo}:{of}")
}

fn change(engine: &Engine, repo: &str, of: &str, what: impl FnOnce(&mut Way)) {
    let mut live = engine.live.lock().unwrap();
    what(live.ways.entry(key(repo, of)).or_default());
    crate::callers::keep(&engine.dir.join(FILE), &live.ways);
}

/// `by` moved the branch.
pub fn moved(engine: &Engine, repo: &str, of: &str, by: &str, remote: bool) {
    change(engine, repo, of, |w| {
        w.moved.push(Moved { by: by.into(), ts: now_ms(), remote });
        let more = w.moved.len().saturating_sub(KEPT);
        w.moved.drain(..more);
    });
}

/// The server takes no pushes to the branch.
pub fn ruled(engine: &Engine, repo: &str, of: &str) {
    if !is_ruled(engine, repo, of) {
        change(engine, repo, of, |w| w.ruled = true);
    }
}

pub fn is_ruled(engine: &Engine, repo: &str, of: &str) -> bool {
    engine.live.lock().unwrap().ways.get(&key(repo, of)).is_some_and(|w| w.ruled)
}

/// Whether anything is known of the repository.
pub fn any(engine: &Engine, repo: &str) -> bool {
    engine.live.lock().unwrap().ways.keys().any(|k| k.strip_prefix(repo).is_some_and(|k| k.starts_with(':')))
}

/// The agents that moved the branch themselves in the last day; none where a server keeps pushes off it.
pub fn by_agents(engine: &Engine, repo: &str, of: &str) -> Vec<Moved> {
    let since = now_ms() - HOLDS;
    let live = engine.live.lock().unwrap();
    live.ways.get(&key(repo, of)).filter(|w| !w.ruled).map(|w| w.moved.iter().filter(|m| m.ts > since).cloned().collect()).unwrap_or_default()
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
