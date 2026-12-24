//! Guarantee 2, the lock table, checked on State's own code.
//!
//! `verified/guarantees/locktable` proves in Rattle, from a copy of `src/locktable.rs`, that every
//! step State takes on its claims keeps the table free of a conflict between two live claims: a
//! claim joins only if `admits` lets it (which `claim.acquire` asks), a renewal changes only a live
//! claim (`renewed`, in the fold), and a claim that leaves or time that passes never adds one.
//! These tests check that the copy is verbatim, and run State through random steps: after every
//! one, State's own table, oldest claim first, satisfies the invariant as Rattle states it, and
//! State grants a claim exactly when the statement of the check says it should.

use crate::access_test::body;
use crate::model::{lock_key, patterns_overlap, serial, Body, State};
use crate::reactor::is_operator;

const RATTLE: &str = include_str!("../verified/guarantees/locktable/src/lib.rt");
const RUST: &str = include_str!("locktable.rs");

#[test]
fn rattle_copy_is_verbatim() {
    for name in ["blocks", "renews", "renewed", "keeps_out", "admits", "takes", "loads"] {
        assert_eq!(body(RUST, name, false), body(RATTLE, name, true), "`{name}` differs from State's");
    }
    let fields = |t: &str| t[t.find("pub struct Held<'a> {").unwrap()..].split("\n}\n").next().unwrap().to_string();
    assert_eq!(fields(RUST), fields(RATTLE));
}

/// The table is a type whose map no other module can reach: it derefs to it for reading, and the
/// only methods that change it are the five steps the proof covers (`acquire` through `takes`,
/// `release`, `renew` through `renewed`, `wait`, which touches only who waits, and `load`, which
/// takes a table read from a snapshot through `loads`). A table read back holds nothing until then.
#[test]
fn the_table_changes_only_through_its_steps() {
    let start = RUST.find("pub struct LockTable {").unwrap();
    let def = &RUST[start..RUST[start..].find("\n}\n").unwrap() + start];
    assert!(def.contains("\n    claims: BTreeMap<String, Claim>,") && !def.contains("pub claims") && !def.contains("pub unchecked"), "{def}");
    assert!(RUST.contains("Ok(LockTable { claims: BTreeMap::new(), unchecked: serde::Deserialize::deserialize(d)? })"));
    assert!(RUST.contains("            loads(&table, now)\n        };\n        if ok {\n            self.claims = read;"));
    assert!(!RUST.contains("DerefMut") && !RUST.contains("BorrowMut") && !RUST.contains("AsMut"));
    let mut steps: Vec<&str> = RUST.match_indices("(&mut self").filter(|(i, m)| matches!(RUST.as_bytes()[i + m.len()], b',' | b')')).map(|(i, _)| RUST[..i].rsplit("pub fn ").next().unwrap()).collect();
    steps.sort();
    assert_eq!(steps, ["acquire", "load", "release", "renew", "wait"]);
    assert!(RUST.contains("        if ok {\n            self.claims.insert(claim.id.clone(), claim);") && RUST.contains("takes(&table, &held(&claim, &mine), now)"));
    assert!(RUST.contains("c.expires = renewed(c.expires, asked, now);"));
}

/// A claim of State's table, as the invariant sees it, oldest first (by when it was made, then
/// by id, which grows with the log).
fn table(s: &State) -> Vec<&crate::model::Claim> {
    let mut v: Vec<_> = s.claims.values().collect();
    v.sort_by_key(|c| (c.created, c.id.len(), c.id.clone()));
    v
}

/// The invariant, as `specs.Exclusive` states it, on State's table: no two claims, the older
/// first, of agents that are not of one family, conflict while both live at `now`, unless the
/// newer is the human's or the supervisor's (a freeze, set over what is there on purpose).
/// Families are compared by `State::same_family`, not by the key the check uses.
fn exclusive(s: &State, now: i64) -> bool {
    let t = table(s);
    t.iter().enumerate().all(|(i, o)| {
        t[i + 1..].iter().all(|n| {
            let live = now < o.expires && now < n.expires;
            let conflict = !s.same_family(&o.agent, &n.agent) && patterns_overlap(lock_key(&o.resource), lock_key(&n.resource)) && (o.mode == "exclusive" || n.mode == "exclusive") && (is_operator(&o.agent) || serial(&n.resource) || serial(&o.resource)) && !is_operator(&n.agent);
            !(live && conflict)
        })
    })
}

/// What the statement of the check says of a new claim: no live claim of another family on an
/// overlapping resource, with one of the two exclusive, binds against it.
fn statement_admits(s: &State, agent: &str, resource: &str, mode: &str, now: i64) -> bool {
    !s.claims.values().any(|c| !s.same_family(&c.agent, agent) && c.expires > now && patterns_overlap(lock_key(&c.resource), lock_key(resource)) && (c.mode == "exclusive" || mode == "exclusive") && (is_operator(&c.agent) || serial(resource) || serial(&c.resource)))
}

#[test]
fn states_table_keeps_the_invariant() {
    let dir = crate::scratch::dir("locktable");
    let engine = crate::engine::Engine::open(&dir).unwrap();
    // two sessions of one kind, a subagent of the first, the same session id under another kind,
    // the human and the supervisor (who are no agents), and an agent State hasn't seen
    let mut agents = Vec::new();
    for (kind, session) in [("claude", "s1"), ("claude", "s1/sub9"), ("claude", "s2"), ("codex", "s1"), ("codex", "s3")] {
        let id = crate::sessions::agent_id(kind, session);
        engine.commit(&id, None, vec![Body::AgentSeen { agent: id.clone(), kind: kind.into(), name: kind.into(), session: session.into(), cwd: "/r".into(), repo: Some("/r".into()), worktree: None, branch: None, teammate: false }]).unwrap();
        agents.push(id);
    }
    agents.extend(["human".to_string(), "supervisor".to_string(), "stranger".to_string()]);
    // serial and code files, patterns over both, and a resource that is no file
    let resources = [
        "file:/r/server/migrations/0001.sql",
        "file:/r/server/migrations/0001_users.sql",
        "file:/r/server/migrations/0001",
        "file:/r/server/migrations/*",
        "file:/r/web/package-lock.json",
        "file:/r/server/auth.ts",
        "file:/r/server/*",
        "file:/r/*",
        "db:test",
    ];
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut rand = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut now: i64 = 1_900_000_000_000;
    let (mut granted, mut refused, mut advisory, mut renewed, mut not_revived) = (0, 0, 0, 0, 0);
    let (mut frozen_over, mut written_in, mut turned_away, mut loaded) = (0, 0, 0, 0);
    // (all of them take 10 s in a debug build; CI tests a release build)
    let steps = if cfg!(debug_assertions) { 800 } else { 4000 };
    for step in 0..steps {
        now += rand(90_000) as i64;
        crate::model::TEST_NOW.with(|c| c.set(Some(now)));
        match rand(10) {
            // a claim, on one or two resources, through State's own check and events
            0..=5 => {
                let agent = agents[rand(agents.len() as u64) as usize].clone();
                let mut rs = vec![resources[rand(resources.len() as u64) as usize].to_string()];
                if rand(3) == 0 {
                    rs.push(resources[rand(resources.len() as u64) as usize].to_string());
                    rs.dedup();
                }
                let mode = if rand(3) == 0 { "shared" } else { "exclusive" };
                let ttl = [30, 60, 300][rand(3) as usize];
                let says = engine.read(|s| rs.iter().all(|r| statement_admits(s, &agent, r, mode, now)));
                // the human and the supervisor sometimes freeze, with `force`: they get the lock
                let force = is_operator(&agent) && rand(2) == 0;
                let mut denied = Vec::new();
                let wanted = crate::claims::Wanted { agent: &agent, asker: None, resources: &rs, mode, ttl, force, reason: "", now };
                engine.commit_if(&agent, |s| crate::claims::claim_bodies(s, &wanted).unwrap_or_else(|by| { denied = by; vec![] })).unwrap();
                assert_eq!(says || force, denied.is_empty(), "step {step}: {agent} on {rs:?} ({mode})");
                if force && !says {
                    frozen_over += 1;
                }
                if says || force {
                    granted += 1;
                    let held = engine.read(|s| rs.iter().all(|r| s.claims.values().any(|c| c.agent == agent && c.resource == *r && c.expires == now + ttl * 1000)));
                    assert!(held, "step {step}: granted, but not in the table");
                } else {
                    refused += 1;
                }
            }
            // a claim written as is, past `claim.acquire` (as a bug, an old build or a forged event
            // would): the table takes it exactly when the check would, or it is an operator's
            _ if rand(4) == 0 => {
                let agent = agents[rand(agents.len() as u64) as usize].clone();
                let resource = resources[rand(resources.len() as u64) as usize].to_string();
                let mode = if rand(3) == 0 { "shared" } else { "exclusive" };
                let says = engine.read(|s| statement_admits(s, &agent, &resource, mode, now)) || is_operator(&agent);
                let claim = crate::model::Claim { id: String::new(), agent: agent.clone(), resource, mode: mode.into(), reason: String::new(), created: now, expires: now + 60_000, lease_ms: 60_000, waiters: Default::default(), asker: None };
                let id = engine.commit(&agent, None, vec![Body::ClaimAcquired { claim }]).unwrap().first_id("claim").unwrap();
                assert_eq!(engine.read(|s| s.claims.contains_key(&id)), says, "step {step}: a claim written as is");
                if says { written_in += 1 } else { turned_away += 1 }
            }
            // a release
            6 => {
                if let Some((id, agent, resource)) = engine.read(|s| {
                    let t = table(s);
                    (!t.is_empty()).then(|| t[rand(t.len() as u64) as usize]).map(|c| (c.id.clone(), c.agent.clone(), c.resource.clone()))
                }) {
                    engine.commit(&agent, None, vec![Body::ClaimReleased { id, by: agent.clone(), reason: "done".into(), resource }]).unwrap();
                }
            }
            // a renewal of any lease, also one that ran out and the tick hasn't freed yet: by
            // State's rule on activity, or sent as is (as an edge's would arrive); the fold
            // extends only a live claim
            7 => {
                if let Some((id, agent, lease_ms, expires)) = engine.read(|s| {
                    let t = table(s);
                    (!t.is_empty()).then(|| t[rand(t.len() as u64) as usize]).map(|c| (c.id.clone(), c.agent.clone(), c.lease_ms, c.expires))
                }) {
                    let by_rule = rand(2) == 0;
                    if !by_rule || crate::locktable::renews(lease_ms, expires, now, false) {
                        let asked = now + lease_ms.max(30_000);
                        engine.commit(&agent, None, vec![Body::ClaimRenewed { id: id.clone(), agent: agent.clone(), expires: asked }]).unwrap();
                        let after = engine.read(|s| s.claims.get(&id).map(|c| c.expires)).unwrap();
                        if expires > now {
                            assert_eq!(after, expires.max(asked), "step {step}: a live lease is renewed");
                            renewed += 1;
                        } else {
                            assert_eq!(after, expires, "step {step}: a lease that ran out is renewed");
                            not_revived += 1;
                        }
                    }
                }
            }
            // the tick frees what ran out
            _ => engine.tick_at(now),
        }
        assert!(engine.read(|s| exclusive(s, now)), "step {step}: two live claims conflict");
        // the table State built, written to a snapshot and read back, is taken as it was
        if step % 10 == 0 {
            let (back, held) = engine.read(|s| (serde_json::from_value::<State>(serde_json::to_value(s).unwrap()).unwrap().loaded(now), s.claims.clone()));
            let back = back.unwrap_or_else(|| panic!("step {step}: State's own table, read back from a snapshot, was not taken"));
            assert_eq!(serde_json::to_value(&back.claims).unwrap(), serde_json::to_value(&held).unwrap(), "step {step}");
            loaded += 1;
        }
        // on code that git merges, locks tell and stop nobody: such overlaps are allowed
        advisory += engine.read(|s| {
            let t = table(s);
            t.iter().enumerate().filter(|(i, a)| t[i + 1..].iter().any(|b| !s.same_family(&a.agent, &b.agent) && a.expires > now && b.expires > now && patterns_overlap(lock_key(&a.resource), lock_key(&b.resource)) && !serial(&a.resource) && !serial(&b.resource) && !is_operator(&a.agent))).count()
        });
    }
    crate::model::TEST_NOW.with(|c| c.set(None));
    assert!(granted > steps / 4 && refused > steps / 14 && advisory > steps / 40 && renewed > steps / 80 && not_revived > steps / 200, "granted {granted}, refused {refused}, advisory {advisory}, renewed {renewed}, not revived {not_revived}");
    assert!(frozen_over > steps / 200 && written_in > steps / 40 && turned_away > steps / 80 && loaded == steps / 10, "frozen over {frozen_over}, written in {written_in}, turned away {turned_away}, loaded {loaded}");
}

/// A snapshot whose lock table State's steps could not have built is not taken: two sessions on
/// one migration, or a claim that joined over the human's freeze. State then folds its log from
/// the start, through the steps; the table it builds is taken from a snapshot as it is.
#[test]
fn a_table_the_steps_could_not_build_is_not_taken() {
    let dir = crate::scratch::dir("loads");
    let now: i64 = 1_900_000_000_000;
    crate::model::TEST_NOW.with(|c| c.set(Some(now)));
    let engine = crate::engine::Engine::open(&dir).unwrap();
    let (a, b) = (crate::sessions::agent_id("claude", "s1"), crate::sessions::agent_id("claude", "s2"));
    for (id, session) in [(&a, "s1"), (&b, "s2")] {
        engine.commit(id, None, vec![Body::AgentSeen { agent: id.clone(), kind: "claude".into(), name: "claude".into(), session: session.into(), cwd: "/r".into(), repo: Some("/r".into()), worktree: None, branch: None, teammate: false }]).unwrap();
    }
    let migration = "file:/r/server/migrations/0001.sql";
    let claim = |id: &str, agent: &str| crate::model::Claim { id: id.into(), agent: agent.into(), resource: migration.into(), mode: "exclusive".into(), reason: String::new(), created: now, expires: now + 60_000, lease_ms: 0, waiters: Default::default(), asker: None };
    let first = engine.commit(&a, None, vec![Body::ClaimAcquired { claim: claim("", &a) }]).unwrap().first_id("claim").unwrap();
    engine.snapshot_now();
    let snap = engine.read(|s| serde_json::to_value(s).unwrap());
    let read = |v: &serde_json::Value| serde_json::from_value::<State>(v.clone()).unwrap().loaded(now);
    assert_eq!(read(&snap).map(|s| s.claims.keys().cloned().collect::<Vec<_>>()), Some(vec![first.clone()]), "the table State built");
    // nothing is in the table until it is checked
    assert!(serde_json::from_value::<State>(snap.clone()).unwrap().claims.is_empty());
    // the second session on the same migration, after the first: no step takes it
    let mut two = snap.clone();
    two["claims"]["czz"] = serde_json::to_value(claim("czz", &b)).unwrap();
    assert!(read(&two).is_none(), "two sessions on one migration");
    // the human's freeze over it, later (`c10` is the log's 36th event, after the claim, though
    // it sorts first as text): taken; the first session's claim after the freeze: not
    assert!(first.len() == 2 && first.as_str() > "c10", "{first}");
    let mut frozen = snap.clone();
    frozen["claims"]["c10"] = serde_json::to_value(claim("c10", "human")).unwrap();
    assert!(read(&frozen).is_some(), "a freeze over a claim");
    let mut under = snap.clone();
    under["claims"]["c0"] = serde_json::to_value(claim("c0", "human")).unwrap();
    assert!(read(&under).is_none(), "a claim that joined over a freeze");
    // one that ran out before the other joined does not stand in its way
    let mut gone = snap.clone();
    gone["claims"]["c0"] = serde_json::to_value(crate::model::Claim { expires: now - 1, ..claim("c0", &b) }).unwrap();
    assert!(read(&gone).is_some(), "a claim that ran out");
    // the log: the forged table over State's latest snapshot; reopened, State folds the log instead
    let version = engine.version();
    drop(engine);
    let conn = rusqlite::Connection::open(dir.join("state.db")).unwrap();
    conn.execute("INSERT OR REPLACE INTO snapshots(seq, ts, data) VALUES(?1, ?2, ?3)", rusqlite::params![version as i64, now, serde_json::to_vec(&two).unwrap()]).unwrap();
    drop(conn);
    let again = crate::engine::Engine::open(&dir).unwrap();
    assert_eq!(again.read(|s| s.claims.keys().cloned().collect::<Vec<_>>()), vec![first], "the log, folded from its start");
    crate::model::TEST_NOW.with(|c| c.set(None));
}

/// Every place State reads a state from a snapshot (the store on start, an edge from the cloud)
/// takes it through `State::loaded`.
#[test]
fn every_snapshot_read_is_checked() {
    let mut reads = 0;
    for f in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == "rs")) {
        let text = std::fs::read_to_string(f.path()).unwrap();
        for line in text.lines().filter(|l| l.contains("::<State>(") && !l.trim_start().starts_with("//")) {
            reads += 1;
            let checked = line.contains(".loaded(") || text[text.find(line).unwrap()..].lines().take(5).any(|l| l.contains(".loaded("));
            assert!(checked || f.path().ends_with("locktable_test.rs"), "{}: {line}", f.path().display());
        }
    }
    assert!(reads >= 4, "{reads}");
}
