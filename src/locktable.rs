//! The lock table's rules, as pure functions State runs: whether a held claim keeps a new one out
//! (`blocks`, `keeps_out`, `admits`, which `claim.acquire` asks), whether a session's activity
//! renews its lease (`renews`), and what a renewal does to a claim in the fold (`renewed`).
//! `verified/guarantees/locktable` proves in Rattle, from a copy of these bodies, that every step
//! State takes with them keeps the table free of two live claims of different sessions on one
//! resource where one is exclusive and the lock binds; `locktable_test.rs` checks that the copy is
//! verbatim and that the invariant holds on State's own table.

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

/// What becomes of a claim's expiry when a renewal asks for `asked` at `now`: a claim that still
/// lives gets the later of the two; one that ran out keeps its expiry, and the tick frees it. Every
/// renewal goes through here in the fold, whoever sent it (this daemon's hooks, or an edge).
pub fn renewed(expires: i64, asked: i64, now: i64) -> i64 {
    if expires > now && asked > expires {
        asked
    } else {
        expires
    }
}

/// A claim in the table, as the check sees it: its holder's session family (`State::family_key`),
/// its resource and mode, whether that resource is serial, whether its holder is the human or the
/// supervisor, and when it expires.
#[derive(Clone, Copy)]
pub struct Held<'a> {
    pub family: &'a str,
    pub resource: &'a str,
    pub mode: &'a str,
    pub serial: bool,
    pub operator: bool,
    pub expires: i64,
}

/// Whether `held` keeps `claim` out at `now`, as `claim.acquire` asks it of each claim it holds.
pub fn keeps_out(held: &Held, claim: &Held, now: i64) -> bool {
    blocks(held.family == claim.family, held.expires, now, held.resource, claim.resource, held.mode, claim.mode, held.operator || claim.serial || held.serial)
}

/// Whether a new claim gets in at `now`: no claim in the table keeps it out.
pub fn admits(table: &[Held], claim: &Held, now: i64) -> bool {
    let mut i = 0;
    while i < table.len() {
        if keeps_out(&table[i], claim, now) {
            return false;
        }
        i += 1;
    }
    true
}
