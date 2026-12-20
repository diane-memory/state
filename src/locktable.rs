//! When a held claim keeps a new one out: the check that `claim.acquire` makes against every claim
//! in the table, as a pure function. `verified/guarantees/locktable` proves in Rattle, from a copy
//! of this body, that a table built by claims that pass it never holds two live claims of different
//! sessions on one resource where one is exclusive and the lock binds; `locktable_test.rs` checks
//! the copy and that the model of the table agrees with State's own events and fold.

use crate::model::patterns_overlap;

/// Whether a claim someone holds keeps out a new claim on `resource` in `mode`. `same_family`: the
/// holder is the claimant, its parent session or one of its subagents, which share its locks.
/// `binds`: the holder is the human or the supervisor, or either resource is serial (git can't
/// merge it); on other code a lock tells the others who works there and stops nobody.
#[allow(clippy::too_many_arguments)]
pub fn blocks(same_family: bool, held_expires: i64, now: i64, held_resource: &str, resource: &str, held_mode: &str, mode: &str, binds: bool) -> bool {
    !same_family && held_expires > now && patterns_overlap(held_resource, resource) && (held_mode == "exclusive" || mode == "exclusive") && binds
}
