//! Guarantee 2, the lock table, checked on State's own code.
//!
//! `verified/guarantees/locktable` proves in Rattle that `locktable::blocks`, the check that
//! `claim.acquire` makes against each claim it holds, keeps out exactly the claims it should; and,
//! over a model of the table (a list of claims, oldest first), that no two claims of different
//! sessions conflict while both live, from one step to the next: a claim the table admits joins
//! it, time passes, a claim leaves, a lease is renewed by State's rule (which renews only live ones). These tests tie that model to
//! State: the copies are verbatim, and on random runs the model's table and answers are the ones
//! State's own `claim_bodies`, events and fold give, and the invariant holds there.

use crate::access_test::body;
use crate::model::{patterns_overlap, serial, Body, State};
use crate::reactor::is_operator;

const RATTLE: &str = include_str!("../verified/guarantees/locktable/src/lib.rt");
const RUST: &str = include_str!("locktable.rs");
const MODEL: &str = include_str!("locktable_test.rs");

use crate::locktable::blocks;

/// A claim in the table, as the model sees it: its holder's session family, its resource and mode,
/// whether that resource is serial, whether its holder is the human or the supervisor, and when it
/// expires.
#[derive(Clone, Copy)]
pub struct Held<'a> {
    pub family: u64,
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

#[test]
fn rattle_copy_is_verbatim() {
    for name in ["blocks", "renews"] {
        assert_eq!(body(RUST, name, false), body(RATTLE, name, true), "`{name}` differs from State's");
    }
    // the model that the test runs is the model that Rattle proves
    for name in ["keeps_out", "admits"] {
        assert_eq!(body(MODEL, name, false), body(RATTLE, name, true), "`{name}` differs");
    }
    let fields = |t: &str| t[t.find("pub struct Held<'a> {").unwrap()..].split("\n}\n").next().unwrap().to_string();
    assert_eq!(fields(MODEL), fields(RATTLE));
}

/// A claim of the model, owned: who holds it, and what the proof sees of it.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    agent: String,
    family: u64,
    resource: String,
    mode: String,
    expires: i64,
}

impl Row {
    fn held(&self) -> Held<'_> {
        Held { family: self.family, resource: &self.resource, mode: &self.mode, serial: serial(&self.resource), operator: is_operator(&self.agent), expires: self.expires }
    }
}

/// The class of `same_family` that `agent` is in: a known agent's session family and kind, else
/// the agent alone.
fn family(s: &State, agent: &str, names: &mut Vec<String>) -> u64 {
    let key = match s.agents.get(agent) {
        Some(a) => format!("{}|{}", a.family(), a.kind),
        None => format!("={agent}"),
    };
    let i = names.iter().position(|k| *k == key).unwrap_or_else(|| {
        names.push(key);
        names.len() - 1
    });
    i as u64
}

/// The invariant, as `specs.Exclusive` states it: no two claims, the older first, conflict while
/// both live at `now`.
fn exclusive(now: i64, table: &[Row]) -> bool {
    table.iter().enumerate().all(|(i, older)| {
        table[i + 1..].iter().all(|newer| {
            let (o, n) = (older.held(), newer.held());
            let live = now < o.expires && now < n.expires;
            let conflict = o.family != n.family && patterns_overlap(o.resource, n.resource) && (o.mode == "exclusive" || n.mode == "exclusive") && (o.operator || n.serial || o.serial);
            !(live && conflict)
        })
    })
}

fn rows_of(s: &State) -> Vec<(String, String, String, i64)> {
    let mut v: Vec<_> = s.claims.values().map(|c| (c.agent.clone(), c.resource.clone(), c.mode.clone(), c.expires)).collect();
    v.sort();
    v
}

fn rows_of_model(m: &[Row]) -> Vec<(String, String, String, i64)> {
    let mut v: Vec<_> = m.iter().map(|r| (r.agent.clone(), r.resource.clone(), r.mode.clone(), r.expires)).collect();
    v.sort();
    v
}

#[test]
fn the_model_is_states_table_and_the_invariant_holds() {
    let dir = std::env::temp_dir().join(format!("state-locktable-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let engine = crate::engine::Engine::open(&dir).unwrap();
    // two sessions of one kind, a subagent of the first, the same session id under another kind,
    // the human and the supervisor (who are no agents), and an agent State hasn't seen
    let mut agents = Vec::new();
    for (kind, session) in [("claude", "s1"), ("claude", "s1/sub9"), ("claude", "s2"), ("codex", "s1"), ("codex", "s3")] {
        let id = crate::hooks::agent_id(kind, session);
        engine.commit(&id, None, vec![Body::AgentSeen { agent: id.clone(), kind: kind.into(), name: kind.into(), session: session.into(), cwd: "/r".into(), repo: Some("/r".into()), worktree: None, branch: None }]).unwrap();
        agents.push(id);
    }
    agents.extend(["human".to_string(), "supervisor".to_string(), "stranger".to_string()]);
    // serial and code files, patterns over both, and a resource that is no file
    let resources = [
        "file:/r/server/migrations/0001.sql",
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
    let mut names = Vec::new();
    let mut model: Vec<Row> = Vec::new();
    let mut now: i64 = 1_900_000_000_000;
    let (mut granted, mut refused, mut advisory, mut renewed, mut not_revived) = (0, 0, 0, 0, 0);
    for step in 0..4000 {
        now += rand(90_000) as i64;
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
                let fam = engine.read(|s| family(s, &agent, &mut names));
                // the model: every resource against the table as it was
                let before: Vec<Held> = model.iter().map(Row::held).collect();
                let rows: Vec<Row> = rs.iter().map(|r| Row { agent: agent.clone(), family: fam, resource: r.clone(), mode: mode.into(), expires: now + ttl * 1000 }).collect();
                let model_says = rows.iter().all(|r| admits(&before, &r.held(), now));
                // State
                let (mut denied, mut waits) = (Vec::new(), Vec::new());
                engine.commit_if(&agent, |s| crate::rpc::claim_bodies(s, &agent, &rs, mode, ttl, is_operator(&agent), false, "", now, &mut denied, &mut waits)).unwrap();
                assert_eq!(model_says, denied.is_empty(), "step {step}: {agent} on {rs:?} ({mode})");
                if model_says {
                    granted += 1;
                    for r in rows {
                        model.retain(|m| !(m.agent == r.agent && m.resource == r.resource));
                        model.push(r);
                    }
                } else {
                    refused += 1;
                }
            }
            // a release
            6 if !model.is_empty() => {
                let gone = model.remove(rand(model.len() as u64) as usize);
                let id = engine.read(|s| s.claims.values().find(|c| c.agent == gone.agent && c.resource == gone.resource).map(|c| c.id.clone())).unwrap();
                engine.commit(&gone.agent, None, vec![Body::ClaimReleased { id, by: gone.agent.clone(), reason: "done".into(), resource: gone.resource.clone() }]).unwrap();
            }
            // the holder's activity renews a lease, by State's own rule (`locktable::renews`), also
            // when it ran out and the tick hasn't freed it yet: then it must not be renewed
            7 if !model.is_empty() => {
                let i = rand(model.len() as u64) as usize;
                let r = &mut model[i];
                let (id, lease_ms, expires) = engine.read(|s| s.claims.values().find(|c| c.agent == r.agent && c.resource == r.resource).map(|c| (c.id.clone(), c.lease_ms, c.expires))).unwrap();
                if crate::locktable::renews(lease_ms, expires, now, false) {
                    assert!(expires > now, "step {step}: a lease that ran out is renewed");
                    engine.commit(&r.agent, None, vec![Body::ClaimRenewed { id, agent: r.agent.clone(), expires: now + lease_ms }]).unwrap();
                    r.expires = r.expires.max(now + lease_ms);
                    renewed += 1;
                } else if lease_ms > 0 && expires <= now {
                    not_revived += 1;
                }
            }
            // the tick frees what ran out
            _ => {
                engine.tick_at(now);
                model.retain(|m| !(m.expires > 0 && m.expires < now));
            }
        }
        assert_eq!(engine.read(rows_of), rows_of_model(&model), "step {step}: the model is not State's table");
        assert!(exclusive(now, &model), "step {step}: two live claims conflict: {model:?}");
        // on code that git merges, locks tell and stop nobody: such overlaps are allowed
        advisory += model.iter().enumerate().filter(|(i, a)| model[i + 1..].iter().any(|b| a.family != b.family && a.expires > now && b.expires > now && patterns_overlap(&a.resource, &b.resource) && !serial(&a.resource) && !serial(&b.resource) && !is_operator(&a.agent))).count();
    }
    assert!(granted > 1000 && refused > 300 && advisory > 100 && renewed > 50 && not_revived > 20, "granted {granted}, refused {refused}, advisory {advisory}, renewed {renewed}, not revived {not_revived}");
    let _ = std::fs::remove_dir_all(&dir);
}
