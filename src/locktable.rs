//! When a held claim keeps a new one out: the check that `claim.acquire` makes against every claim
//! in the table, as a pure function. `verified/guarantees/locktable` proves in Rattle, from a copy
//! of this body, that a table built by claims that pass it never holds two live claims of different
//! sessions on one resource where one is exclusive and the lock binds; `locktable_test.rs` checks
//! the copy and that the model of the table agrees with State's own events and fold. `renews` is
//! the rule for renewing a lease, which the proof needs to see only live leases.

use crate::model::patterns_overlap;

/// Whether a claim someone holds keeps out a new claim on `resource` in `mode`. `same_family`: the
/// holder is the claimant, its parent session or one of its subagents, which share its locks.
/// `binds`: the holder is the human or the supervisor, or either resource is serial (git can't
/// merge it); on other code a lock tells the others who works there and stops nobody.
#[allow(clippy::too_many_arguments)]
pub fn blocks(same_family: bool, held_expires: i64, now: i64, held_resource: &str, resource: &str, held_mode: &str, mode: &str, binds: bool) -> bool {
    !same_family && held_expires > now && patterns_overlap(held_resource, resource) && (held_mode == "exclusive" || mode == "exclusive") && binds
}

/// Whether a lease is renewed at `now` by its session's activity: it is a lease (`lease_ms > 0`),
/// it still lives, it is past half its time, and nobody waits for it. A lease that ran out is not
/// renewed: by now the resource may be someone else's, and the session claims it again through
/// `claim.acquire`, which checks. `now` is the clock, after 1970, so `expires - now` can't overflow.
pub fn renews(lease_ms: i64, expires: i64, now: i64, waited: bool) -> bool {
    lease_ms > 0 && expires > now && expires - now < lease_ms / 2 && !waited
}
