//! Deadlocks: the sessions stuck in a cycle of waits with a new one are told, and nobody else.
//! `verified/guarantees/deadlocks` proves `deadlock::told` against the rule; these tests check the
//! copy, compare `told` with plain reachability on random waits, and run the reactor on a cycle of
//! three with a bystander.

use crate::access_test::body;
use crate::deadlock::{told, Wait};
use crate::engine::Engine;
use crate::model::*;
use std::collections::{BTreeMap, BTreeSet};

const RATTLE: &str = include_str!("../verified/guarantees/deadlocks/src/lib.rt");
const RUST: &str = include_str!("deadlock.rs");

#[test]
fn rattle_copy_is_verbatim() {
    for name in ["same", "ends_at", "marks", "waits_on", "told"] {
        assert_eq!(body(RUST, name, false), body(RATTLE, name, true), "`{name}` differs");
    }
    let fields = |t: &str| t[t.find("pub struct Wait<'a> {").unwrap()..].split("\n}\n").next().unwrap().to_string();
    assert_eq!(fields(RUST), fields(RATTLE));
}

/// Whether `from` waits for `to` through any chain of waits, however long: a plain search.
fn reach(waits: &[(String, String)], from: &str, to: &str) -> bool {
    let mut seen = BTreeSet::from([from.to_string()]);
    let mut todo = vec![from.to_string()];
    while let Some(n) = todo.pop() {
        if n == to {
            return true;
        }
        for (w, h) in waits {
            if *w == n && seen.insert(h.clone()) {
                todo.push(h.clone());
            }
        }
    }
    false
}

/// The reactor's search before `deadlock::told`: one path from the holder to the blocked session.
fn old_path(waits: &[(String, String)], blocked: &str, holder: &str) -> BTreeSet<String> {
    let mut next: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (w, h) in waits {
        next.entry(w).or_default().insert(h);
    }
    let mut stack = vec![(holder.to_string(), vec![holder.to_string()])];
    let mut seen = BTreeSet::new();
    while let Some((n, path)) = stack.pop() {
        if n == blocked {
            return path.into_iter().collect();
        }
        if !seen.insert(n.clone()) {
            continue;
        }
        for m in next.get(n.as_str()).into_iter().flatten() {
            let mut p = path.clone();
            p.push(m.to_string());
            stack.push((m.to_string(), p));
        }
    }
    BTreeSet::new()
}

/// 20,000 random sets of waits among up to seven families, and a new wait (usually among them): `told` is
/// true exactly of the families that the holder waits for and that wait for the blocked one, by a
/// search with no bound on the chain; and it includes the one path the old search reported.
#[test]
fn told_are_exactly_those_in_a_cycle_with_the_new_wait() {
    let mut seed: u64 = 0xdead_10c4;
    let mut r = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let (mut cycles, mut more_than_the_path) = (0, 0);
    for _ in 0..20_000 {
        let n = 2 + r(6);
        let fams: Vec<String> = (0..n).map(|i| format!("f{i}")).collect();
        let (blocked, holder) = (r(n), r(n - 1));
        let holder = if holder >= blocked { holder + 1 } else { holder };
        // the new wait is usually among those gathered, but not always (a session State no longer
        // counts as live): the cycle it closes is the same
        let mut set: BTreeSet<(String, String)> = BTreeSet::new();
        if r(4) != 0 {
            set.insert((fams[blocked].clone(), fams[holder].clone()));
        }
        for _ in 0..r(2 * n + 1) {
            let (a, b) = (r(n), r(n));
            if a != b {
                set.insert((fams[a].clone(), fams[b].clone()));
            }
        }
        let pairs: Vec<(String, String)> = set.into_iter().collect();
        let waits: Vec<Wait> = pairs.iter().map(|(w, h)| Wait { waiter: w, holder: h }).collect();
        let (b, h) = (&fams[blocked], &fams[holder]);
        let got: BTreeSet<String> = fams.iter().filter(|f| told(&waits, b, h, f)).cloned().collect();
        let want: BTreeSet<String> = fams.iter().filter(|f| reach(&pairs, h, f) && reach(&pairs, f, b)).cloned().collect();
        assert_eq!(got, want, "waits {pairs:?}, {b} now waits for {h}");
        let old = old_path(&pairs, b, h);
        assert!(old.is_subset(&got), "the old path {old:?} isn't in {got:?}");
        cycles += !got.is_empty() as usize;
        more_than_the_path += (got.len() > old.len()) as usize;
    }
    assert!(cycles > 3_000 && more_than_the_path > 100, "{cycles} cycles, {more_than_the_path} with more than one path");
}

/// Three sessions wait for each other's locks in a cycle, and a fourth waits for one of them: the
/// three are told, once, and the fourth isn't.
#[test]
fn a_cycle_of_three_is_told_and_a_bystander_is_not() {
    let dir = std::env::temp_dir().join(format!("state-deadlock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let e = Engine::open(&dir).unwrap();
    let agents = ["claude-a", "claude-b", "claude-c", "claude-d"];
    for (i, id) in agents.iter().enumerate() {
        e.commit(id, None, vec![Body::AgentSeen { agent: id.to_string(), kind: "claude".into(), name: id.to_string(), session: format!("s{i}"), cwd: "/r".into(), repo: None, worktree: None, branch: None }]).unwrap();
        let claim = Claim { id: format!("c{i}"), agent: id.to_string(), resource: format!("db:{i}"), mode: "exclusive".into(), reason: String::new(), created: 0, expires: i64::MAX / 2, lease_ms: 0, waiters: Default::default() };
        e.commit(id, None, vec![Body::ClaimAcquired { claim }]).unwrap();
    }
    let wait = |who: &str, claim: usize| e.commit(who, None, vec![Body::ClaimBlocked { agent: who.into(), claim: format!("c{claim}"), resource: format!("db:{claim}") }]).unwrap();
    let told = || e.read(|s| s.notifications.values().filter(|n| n.kind == "deadlock").map(|n| n.agent.clone()).collect::<Vec<_>>());
    wait("claude-d", 0); // d waits for a
    wait("claude-a", 1); // a waits for b
    wait("claude-b", 2); // b waits for c
    assert!(told().is_empty(), "{:?}", told());
    wait("claude-c", 0); // c waits for a: a, b and c are stuck
    let mut t = told();
    t.sort();
    assert_eq!(t, ["claude-a", "claude-b", "claude-c"]);
    wait("claude-c", 0); // c asks again: nobody is told twice
    assert_eq!(told().len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}
