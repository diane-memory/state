//! The lock table's rules, as pure functions State runs: whether a held claim keeps a new one out
//! (`blocks`, `keeps_out`, `admits`, which `claim.acquire` asks), whether a session's activity
//! renews its lease (`renews`), and what a renewal does to a claim in the fold (`renewed`).
//! `verified/guarantees/locktable` proves in Rattle, from a copy of these bodies, that every step
//! State takes with them keeps the table free of two live claims of different sessions on one
//! resource where one is exclusive and the lock binds, and that a table read from a snapshot is
//! taken only when those steps could have built it (`loads`); `locktable_test.rs` checks that the
//! copy is verbatim and that the invariant holds on State's own table.

use crate::model::{patterns_overlap, Claim};
use std::collections::BTreeMap;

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

/// Whether a claim joins the table at `now`, as the fold asks it of every claim: the human's or the
/// supervisor's always does (their freeze is set over what is there, on purpose), anyone else's
/// when `admits` lets it in.
pub fn takes(table: &[Held], claim: &Held, now: i64) -> bool {
    claim.operator || admits(table, claim, now)
}

/// Whether a table read from a snapshot, its claims in the order they joined, is one the fold's
/// steps could have built by `now`: each claim is the human's or the supervisor's, or no claim
/// before it keeps it out, as `takes` asks. State takes a snapshot's table only when this says so.
pub fn loads(table: &[Held], now: i64) -> bool {
    let mut i = 0;
    while i < table.len() {
        if !table[i].operator {
            let mut j = 0;
            while j < i {
                if keeps_out(&table[j], &table[i], now) {
                    return false;
                }
                j += 1;
            }
        }
        i += 1;
    }
    true
}

/// State's lock table: its claims, by id. Anyone reads it (it derefs to the map); it changes only
/// through the five steps below, each made by a proved function, so no other code can put a claim
/// in, change one, or take one out. Snapshots store it as the map; a map read back waits outside
/// the table until `load` checks it.
#[derive(Clone, Debug, Default)]
pub struct LockTable {
    claims: BTreeMap<String, Claim>,
    unchecked: BTreeMap<String, Claim>,
}

impl serde::Serialize for LockTable {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.claims, s)
    }
}

impl<'de> serde::Deserialize<'de> for LockTable {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(LockTable { claims: BTreeMap::new(), unchecked: serde::Deserialize::deserialize(d)? })
    }
}

impl std::ops::Deref for LockTable {
    type Target = BTreeMap<String, Claim>;
    fn deref(&self) -> &Self::Target {
        &self.claims
    }
}

/// A claim of the table, as the check sees it, with its holder's session family. The check
/// compares a migration by its number (`model::lock_key`).
pub fn held<'a>(c: &'a Claim, family: &'a str) -> Held<'a> {
    Held { family, resource: crate::model::lock_key(&c.resource), mode: &c.mode, serial: crate::model::serial(&c.resource), operator: crate::reactor::is_operator(&c.agent), expires: c.expires }
}

impl LockTable {
    /// The claims with their holders' session families (`family`, which is `State::family_key`),
    /// for building the table as the check sees it (`held`).
    pub fn families(&self, family: impl Fn(&str) -> String) -> Vec<(&Claim, String)> {
        self.claims.values().map(|c| (c, family(&c.agent))).collect()
    }

    /// A claim joins at `now` if `takes` lets it, against the table as it is: says whether it did.
    /// The fold asks this of every `ClaimAcquired`, whoever wrote it.
    pub fn acquire(&mut self, claim: Claim, now: i64, family: impl Fn(&str) -> String) -> bool {
        let ok = {
            let fams = self.families(&family);
            let table: Vec<Held> = fams.iter().map(|(c, f)| held(c, f)).collect();
            let mine = family(&claim.agent);
            takes(&table, &held(&claim, &mine), now)
        };
        if ok {
            self.claims.insert(claim.id.clone(), claim);
        }
        ok
    }

    /// A table read from a snapshot joins if `loads` says the steps above could have built it: its
    /// claims in the order they joined (the log position in their ids, `id_seq`), with their
    /// holders' families now, at `now`. Says whether it did; if not, the table stays empty and the
    /// caller rebuilds the state from the log, through the steps.
    pub fn load(&mut self, now: i64, family: impl Fn(&str) -> String) -> bool {
        let read = std::mem::take(&mut self.unchecked);
        if read.is_empty() {
            return true;
        }
        let ok = {
            let mut order: Vec<&Claim> = read.values().collect();
            order.sort_by_key(|c| (crate::model::id_seq(&c.id), c.id.clone()));
            let fams: Vec<String> = order.iter().map(|c| family(&c.agent)).collect();
            let table: Vec<Held> = order.iter().zip(&fams).map(|(c, f)| held(c, f)).collect();
            loads(&table, now)
        };
        if ok {
            self.claims = read;
        }
        ok
    }

    /// A claim leaves: released, or freed by the tick.
    pub fn release(&mut self, id: &str) -> Option<Claim> {
        self.claims.remove(id)
    }

    /// A renewal asks for `asked` at `now`: the expiry becomes what `renewed` says.
    pub fn renew(&mut self, id: &str, asked: i64, now: i64) {
        if let Some(c) = self.claims.get_mut(id) {
            c.expires = renewed(c.expires, asked, now);
        }
    }

    /// `agent` waits for the claim since `ts`: told when it frees. The check doesn't read waiters.
    pub fn wait(&mut self, id: &str, agent: &str, ts: i64) {
        if let Some(c) = self.claims.get_mut(id) {
            c.waiters.insert(agent.to_string(), ts);
        }
    }
}
