//! What a machine's edge may push into a cloud workspace: facts about its own agents and
//! worktrees, never about another machine's, and no interventions. `intake::push` gathers what
//! State knows about each event into a `Pushed` and asks `admits`. These functions are proved in
//! Rattle (`verified/guarantees/pushing`); `src/push_test.rs` checks that the copy there is this
//! one, character for character.

/// An event an edge pushes, as the cloud sees it.
#[derive(Clone, Copy)]
pub struct Pushed<'a> {
    /// The event's kind, as `Body::kind` names it.
    pub kind: &'a str,
    /// For a wake: its phase.
    pub phase: &'a str,
    /// The agent the event speaks for, if any.
    pub agent: Option<&'a str>,
    /// Where State has that agent working (its working directory); None if State doesn't know it.
    pub home: Option<&'a str>,
    /// The agent was introduced by an earlier event of the same push.
    pub fresh: bool,
    /// The working directory an `agent_seen` gives.
    pub cwd: &'a str,
    /// The worktree the event names, if any.
    pub worktree: Option<&'a str>,
    /// An `agent_seen`'s id names the human or the supervisor.
    pub reserved: bool,
    /// A `claim_renewed`'s claim belongs to the agent's session family.
    pub own_claim: bool,
    /// A `conflict_checked`'s conflict has the agent as its dependent.
    pub dependent: bool,
}

/// Whether `path` is on the machine whose paths start with `prefix` ("<edge>:").
pub fn on(prefix: &str, path: &str) -> bool {
    path.starts_with(prefix)
}

/// Whether an edge whose paths start with `prefix` may describe the worktree `wt` of the
/// repository `repo` (its index, through `manifest` and `files`): the worktree is on this machine
/// and the repository is named.
pub fn describes(prefix: &str, wt: &str, repo: &str) -> bool {
    on(prefix, wt) && !repo.is_empty()
}

/// Whether the event's agent speaks from this machine: this push introduced it, or State knows it
/// working there.
pub fn speaks(p: &Pushed, prefix: &str) -> bool {
    match p.agent {
        None => false,
        Some(_) => {
            p.fresh
                || match p.home {
                    Some(home) => on(prefix, home),
                    None => false,
                }
        }
    }
}

/// Whether a wake's phase is the request itself, which only people and the supervisor make.
pub fn requested(phase: &str) -> bool {
    phase == "requested"
}

/// Whether an edge whose paths start with `prefix` may push the event.
pub fn admits(p: &Pushed, prefix: &str) -> bool {
    let k = p.kind;
    // a worktree the event names is on this machine, whatever the kind
    let worktree_ok = match p.worktree {
        Some(w) => on(prefix, w),
        None => true,
    };
    let worktree_here = match p.worktree {
        Some(w) => on(prefix, w),
        None => false,
    };
    if k == "agent_seen" {
        let taken = match p.home {
            Some(home) => !on(prefix, home),
            None => false,
        };
        return on(prefix, p.cwd) && worktree_ok && !taken && !p.reserved;
    }
    if k == "agent_state" || k == "intention" || k == "acked" || k == "claim_blocked" {
        return speaks(p, prefix) && worktree_ok;
    }
    if k == "wake" {
        // a wake someone asked for is an intervention; the edge only reports how it went
        if requested(p.phase) {
            return false;
        }
        return speaks(p, prefix) && worktree_ok;
    }
    if k == "touched" {
        return speaks(p, prefix) && worktree_here;
    }
    if k == "contract_changed" || k == "worktree_state" || k == "commit" {
        let agent_ok = match p.agent {
            Some(_) => speaks(p, prefix),
            None => true,
        };
        return agent_ok && worktree_here;
    }
    if k == "claim_renewed" {
        return speaks(p, prefix) && p.own_claim && worktree_ok;
    }
    if k == "conflict_checked" {
        return speaks(p, prefix) && p.dependent && worktree_ok;
    }
    false
}
