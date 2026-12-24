//! Guarantee 3, who hears of a change to a file's public API, checked on State's own code.
//!
//! `verified/guarantees/routing` proves the two decisions of the reactor's routing: who is offered
//! the news through the changed file itself, and when a linked agent is told; and that which link
//! the reactor picks as an agent's strongest never changes whether it is told. These tests check
//! the copy, and run the whole routing (the reactor, the fold, `agents_on`) against the exact
//! statement on random workspaces.

use crate::access_test::body;
use crate::model::{claim_covers, patterns_overlap, Body, Claim, Edge, FileVer};
use crate::routing::{offered_for_the_file, tells};
use std::collections::{BTreeMap, BTreeSet};

const RATTLE: &str = include_str!("../verified/guarantees/routing/src/lib.rt");
const RUST: &str = include_str!("routing.rs");

#[test]
fn rattle_copy_is_verbatim() {
    for name in ["offered_for_the_file", "tells", "holds", "plans", "link", "reaches"] {
        assert_eq!(body(RUST, name, false), body(RATTLE, name, true), "`{name}` differs");
    }
    let fields = |t: &str| t[t.find("pub struct Claimed<'a> {").unwrap()..].split("\n}\n").next().unwrap().to_string();
    assert_eq!(fields(RUST), fields(RATTLE));
}

/// `link` and `reaches` are the statement's, on every input over small sets: a live claim beats an
/// edit since `since`, which beats a read since then, which beats a plan of an active session; an
/// agent is reached through any dependent that links it, or through the file itself where it is
/// offered the news.
#[test]
fn link_and_reaches_are_the_statement() {
    use crate::routing::{link, reaches};
    let since = 100;
    for claimed in [false, true] {
        for w in [i64::MIN, 99, 100, 101] {
            for r in [i64::MIN, 99, 100, 101] {
                for active in [false, true] {
                    for planned in [false, true] {
                        let want = if claimed {
                            "claims"
                        } else if w >= since {
                            "edits"
                        } else if r >= since {
                            "read"
                        } else if active && planned {
                            "plans to change"
                        } else {
                            ""
                        };
                        assert_eq!(link(claimed, w, r, since, active, planned), want);
                    }
                }
            }
        }
    }
    let hows = ["", "claims", "edits", "read", "plans to change"];
    for a in hows {
        for b in hows {
            for file in hows {
                for same in [false, true] {
                    let deps = [a, b];
                    let want = deps.iter().any(|d| !d.is_empty()) || (!file.is_empty() && !(same && file == "edits"));
                    assert_eq!(reaches(&deps, file, same), want, "{deps:?} {file} {same}");
                }
            }
        }
    }
}

/// `link_does_not_matter`, on every input: for a link the reactor offers, `tells` is the same
/// whatever the link.
#[test]
fn the_link_never_decides_who_is_told() {
    let hows = ["edits", "claims", "plans to change", "read"];
    for author in [None, Some("a"), Some("b")] {
        for bits in 0..16u8 {
            let (already, live, same_copy, dep_is_res) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
            let told = author != Some("b") && !already && live;
            for how in hows {
                if dep_is_res && !offered_for_the_file(how, same_copy) {
                    continue;
                }
                assert_eq!(tells(author, "b", already, live, same_copy, dep_is_res, how), told, "{author:?} {bits} {how}");
            }
        }
    }
}

/// What one agent does around a changed file, as the statement reads it.
#[derive(Default, Clone)]
struct Work {
    read: BTreeSet<String>,
    wrote: BTreeSet<String>,
    claims: Vec<String>,
    plan: Vec<String>,
    /// all it ever planned: one step may name a file, and the next another
    planned: BTreeSet<String>,
    ended: bool,
    /// a changed file this agent read in its own copy, and the exports that copy has
    copy: Option<(String, Vec<String>)>,
}

/// The statement: an agent hears of a change to `res` by `author` exactly when it isn't in the
/// author's session family (the author or its subagents) or is `apart` from the author in it (a teammate
/// and its lead, two teammates), is a live session (or the human or the
/// supervisor), what is new in the change since it was told asks something, its copy of
/// `res` doesn't already have the new version, and it is linked to the change: it reads, edits,
/// claims or plans to change a file that depends on `res`, or edits, claims or plans to change `res`.
/// (A read of `res` is a link only in the very copy where it changed, and an edit of it there is
/// none; the changes here come from no copy in particular, and `a_change_reaches_who_…` and
/// the proof of `offered_for_the_file` cover that case.)
#[allow(clippy::too_many_arguments)]
fn should_hear(a: &str, w: &Work, s: &crate::model::State, author: &str, res: &str, deps: &[String], exports: &[String], asks: bool) -> bool {
    let apart = s.apart(a, author);
    let works = |d: &str| w.wrote.contains(d) || w.claims.iter().any(|c| claim_covers(c, d));
    let plans = |d: &str| w.plan.iter().any(|p| patterns_overlap(p, d));
    let linked = deps.iter().any(|d| w.read.contains(d) || works(d) || plans(d)) || works(res) || plans(res);
    let has_it = w.copy.as_ref().map(|(r, e)| r == res && e == exports).unwrap_or(false);
    (s.family_key(a) != s.family_key(author) || apart) && !w.ended && asks && linked && !has_it
}

#[test]
fn state_tells_exactly_whom_the_statement_says() {
    let dir = crate::scratch::dir("routing");
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rand = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let (mut told_total, mut checked, mut told_late) = (0usize, 0usize, 0usize);
    for round in 0..120 {
        // a workspace of its own each round: every agent there, the human included, may be linked
        // to the change through a claim or a plan on a pattern
        let engine = crate::engine::Engine::open(&dir.join(round.to_string())).unwrap();
        let mut work: BTreeMap<String, Work> = BTreeMap::new();
        let mut everyone: Vec<String> = vec!["human".into()];
        // fresh agents every round, half of them with a copy of their own, and two subagents and two
        // teammates of the first session
        let mut agents: Vec<String> = Vec::new();
        for k in 0..11 {
            let session = if k < 7 { format!("r{round}-s{k}") } else { format!("r{round}-s0/sub{k}") };
            let id = crate::sessions::agent_id("claude", &session);
            let worktree = (k % 2 == 0).then(|| format!("/w/{round}-{k}"));
            engine.commit(&id, None, vec![Body::AgentSeen { agent: id.clone(), kind: "claude".into(), name: "claude".into(), session, cwd: "/r".into(), repo: Some("/r".into()), worktree, branch: None, teammate: k > 8 }]).unwrap();
            agents.push(id);
        }
        let worktree_of = |a: &str| engine.read(|s| s.agents.get(a).and_then(|x| x.worktree.clone()));
        let res = format!("file:/r/c{round}.ts");
        let deps: Vec<String> = (0..3).map(|j| format!("file:/r/d{round}-{j}.ts")).collect();
        for (j, d) in deps.iter().enumerate() {
            let edge = Edge { from: d.clone(), rel: if j == 2 { "uses".into() } else { "depends_on".into() }, to: res.clone(), by: String::new() };
            engine.commit("human", None, vec![Body::EdgeSet { edge, removed: false }]).unwrap();
        }
        let other = format!("file:/r/u{round}.ts");
        let pool = [res.clone(), deps[0].clone(), deps[1].clone(), deps[2].clone(), other.clone(), "file:/r/*".to_string(), format!("file:/r/d{round}-*")];
        let old: Vec<String> = vec!["export function f(a)".into()];
        let new: Vec<String> = vec!["export function f(a, b)".into()];
        everyone.extend(agents.iter().cloned());
        let act = |a: &String, w: &mut Work, rand: &mut dyn FnMut(u64) -> u64| {
            for _ in 0..rand(4) {
                let r = pool[rand(5) as usize].clone();
                match rand(6) {
                    0 | 1 if a != "human" => {
                        let write = rand(2) == 0;
                        // a read of the changed file from one's own copy records which version it is
                        let file = (r == res && !write).then(|| worktree_of(a)).flatten().map(|_| {
                            let exports = if rand(2) == 0 { new.clone() } else { old.clone() };
                            w.copy = Some((res.clone(), exports.clone()));
                            FileVer { hash: format!("h{}", rand(1000)), contract: Some(exports.join(";")), exports }
                        });
                        engine.commit(a, None, vec![Body::Touched { agent: a.clone(), resource: r.clone(), action: if write { "edit".into() } else { "read".into() }, worktree: if file.is_some() { worktree_of(a) } else { None }, file, via: String::new() }]).unwrap();
                        if write { w.wrote.insert(r) } else { w.read.insert(r) };
                    }
                    2 | 3 => {
                        let r = pool[rand(pool.len() as u64) as usize].clone();
                        let claim = Claim { id: String::new(), agent: a.clone(), resource: r.clone(), mode: "exclusive".into(), reason: String::new(), created: 0, expires: i64::MAX / 2, lease_ms: 0, waiters: Default::default(), asker: None };
                        // written as is, past `claim.acquire`: the table takes it only if no claim
                        // it holds keeps it out
                        let ev = engine.commit(a, None, vec![Body::ClaimAcquired { claim }]).unwrap();
                        let id = ev.first_id("claim").unwrap();
                        if engine.read(|s| s.claims.contains_key(&id)) {
                            w.claims.push(r);
                        }
                    }
                    4 if a != "human" => {
                        let resources = vec![pool[rand(pool.len() as u64) as usize].clone()];
                        engine.commit(a, None, vec![Body::Intention { agent: a.clone(), text: "work on the shop's login flow and its callers".into(), resources: resources.clone(), source: "tool".into(), plan: vec![] }]).unwrap();
                        w.planned.extend(resources.iter().cloned());
                        w.plan = resources;
                    }
                    _ => {}
                }
            }
        };
        for a in agents.iter().chain(["human".to_string()].iter()) {
            let mut w = work.get(a).cloned().unwrap_or_default();
            act(a, &mut w, &mut rand);
            work.insert(a.clone(), w);
        }
        for a in &agents {
            if rand(5) == 0 {
                engine.commit(a, None, vec![Body::AgentState { agent: a.clone(), status: "ended".into() }]).unwrap();
                work.get_mut(a).unwrap().ended = true;
                // its subagents end with it (HOOK-4)
                if *a == agents[0] {
                    agents[7..].iter().for_each(|sub| work.get_mut(sub).unwrap().ended = true);
                }
            }
        }
        // the author: often the first session, whose subagents then are its family
        let author = if rand(3) == 0 { agents[0].clone() } else { agents[rand(agents.len() as u64) as usize].clone() };
        let another = |a: &str| engine.read(|s| !s.same_party(a, &author));
        // the change, then more work, then a follow-up by the same author that adds an export: nobody
        // is told. Then one that breaks another: everyone linked is.
        let more: Vec<String> = vec![new[0].clone(), "export function g(a)".into()];
        let last: Vec<String> = vec!["export function f(a, b, c)".into(), more[1].clone()];
        let mut heard: BTreeSet<String> = BTreeSet::new();
        for pass in 0..3 {
            let (from, to) = [(&old, &new), (&new, &more), (&more, &last)][pass];
            let gone = |x: &Vec<String>, y: &Vec<String>| x.iter().filter(|l| !y.contains(l)).cloned().collect::<Vec<_>>();
            let done = engine.commit(&author, None, vec![Body::ContractChanged { agent: Some(author.clone()), resource: res.clone(), worktree: None, removed: gone(from, to), added: gone(to, from), contract: Some(to.join(";")), exports: to.clone() }]).unwrap();
            let now_told: BTreeSet<String> = engine.read(|s| s.contract_changes.get(&res).map(|c| c.notified.clone()).unwrap_or_default());
            // (the follow-up asks something only of who has not heard of the change it is a part of)
            let asks = |a: &String| pass != 1 || !heard.contains(a) && work[a].copy.as_ref().is_none_or(|(_, e)| *e != new);
            let expected: BTreeSet<String> = everyone.iter().filter(|a| engine.read(|s| should_hear(a, &work[*a], s, &author, &res, &deps, to, asks(a)))).cloned().collect();
            // (news still waiting is brought up to date, which tells nobody twice)
            let fresh: BTreeSet<String> = done.events.iter().filter_map(|e| match &e.body { Body::Notified { n } if n.kind == "contract_changed" => Some(n.agent.clone()), _ => None }).filter(|a| pass != 1 || !heard.contains(a)).collect();
            assert_eq!(fresh, expected, "round {round}, pass {pass}: told {fresh:?}, the statement says {expected:?}");
            told_total += fresh.len();
            checked += everyone.len();
            heard = now_told;
            if pass == 0 {
                // more work after the change: who reads, edits or plans to change the changed file or
                // a file that depends on it hears of it then, the late path (`late_arrival`)
                let mut touched = BTreeSet::new();
                for a in &everyone {
                    if rand(3) == 0 {
                        let mut w = work[a].clone();
                        act(a, &mut w, &mut rand);
                        let fresh = |old: &BTreeSet<String>, new: &BTreeSet<String>| new.difference(old).any(|r| *r == res || deps.contains(r));
                        let planned = w.planned.iter().any(|r| *r == res || deps.contains(r));
                        if planned || fresh(&work[a].read, &w.read) || fresh(&work[a].wrote, &w.wrote) {
                            touched.insert(a.clone());
                        }
                        work.insert(a.clone(), w);
                    }
                }
                let now_told: BTreeSet<String> = engine.read(|s| s.contract_changes.get(&res).map(|c| c.notified.clone()).unwrap_or_default());
                let late: BTreeSet<String> = now_told.difference(&heard).cloned().collect();
                assert!(late.is_subset(&touched) && late.iter().all(|a| another(a)), "round {round}: told late {late:?}, touched {touched:?}");
                told_late += late.len();
                heard = now_told;
            }
        }
    }
    assert!(told_total > 300 && checked > 1500 && told_late > 10, "told {told_total} of {checked} at the change, {told_late} later");
}

/// A change to a file reaches whoever plans to change it, claims it, edits it in another copy or read
/// it in the same one; it doesn't reach whoever edits it in the very copy where it changed or only
/// read it in another, nor the author's own subagents.
#[test]
fn a_change_reaches_who_claims_or_edits_the_file_and_not_the_authors_family() {
    let dir = crate::scratch::dir("routing-file-links");
    let engine = crate::engine::Engine::open(&dir).unwrap();
    let res = "file:/r/server/auth.ts".to_string();
    let id = |kind: &str, session: &str, worktree: &str| {
        let a = crate::sessions::agent_id(kind, session);
        engine.commit(&a, None, vec![Body::AgentSeen { agent: a.clone(), kind: kind.into(), name: kind.into(), session: session.into(), cwd: "/r".into(), repo: Some("/r".into()), worktree: Some(worktree.into()), branch: None, teammate: false }]).unwrap();
        a
    };
    let author = id("claude", "s1", "/w/a");
    let sub = id("claude", "s1/sub7", "/w/a");
    let claimer = id("claude", "s2", "/w/b");
    let editor = id("codex", "s3", "/w/c");
    let here = id("claude", "s4", "/w/a");
    let reader = id("claude", "s5", "/w/e");
    let beside = id("claude", "s6", "/w/a");
    let planner = id("claude", "s7", "/w/f");
    let touch = |a: &str, action: &str| engine.commit(a, None, vec![Body::Touched { agent: a.into(), resource: res.clone(), action: action.into(), worktree: None, file: None, via: String::new() }]).unwrap();
    touch(&sub, "read");
    touch(&editor, "edit");
    touch(&here, "edit");
    touch(&reader, "read");
    touch(&beside, "read");
    touch(&planner, "read");
    engine.commit(&planner, None, vec![Body::Intention { agent: planner.clone(), text: "add a field".into(), resources: vec![res.clone()], source: "declared".into(), plan: vec![] }]).unwrap();
    let claim = Claim { id: String::new(), agent: claimer.clone(), resource: res.clone(), mode: "exclusive".into(), reason: String::new(), created: 0, expires: i64::MAX / 2, lease_ms: 0, waiters: Default::default(), asker: None };
    engine.commit(&claimer, None, vec![Body::ClaimAcquired { claim }]).unwrap();
    let new = vec!["export function login(user, otp)".to_string()];
    engine.commit(&author, None, vec![Body::ContractChanged { agent: Some(author.clone()), resource: res.clone(), worktree: Some("/w/a".into()), removed: vec!["export function login(user)".into()], added: new.clone(), contract: Some(new.join(";")), exports: new }]).unwrap();
    let told: BTreeSet<String> = engine.read(|s| s.contract_changes[&res].notified.clone());
    let texts: Vec<String> = engine.read(|s| s.notifications.values().filter(|n| n.kind == "contract_changed").map(|n| format!("{}: {}", n.agent, n.text)).collect());
    assert_eq!(told, [claimer.clone(), editor.clone(), beside.clone(), planner.clone()].into_iter().collect::<BTreeSet<_>>(), "{texts:#?}");
    for (who, says) in [(&claimer, "You claimed this file"), (&editor, "You edit this file too")] {
        assert!(texts.iter().any(|t| t.starts_with(who.as_str()) && t.contains(says)), "{who}: {texts:#?}");
    }
}

/// `tells` compares session families as strings: `State::family_key` is equal for two agents
/// exactly when `State::same_family` says they are one family.
#[test]
fn family_keys_are_equal_exactly_for_one_family() {
    let mut s = crate::model::State::default();
    let mut ids = vec!["human".to_string(), "supervisor".to_string(), "stranger".to_string()];
    for (kind, session) in [("claude", "s1"), ("claude", "s1/a"), ("claude", "s1/b"), ("codex", "s1"), ("codex", "s1/a"), ("claude", "s2"), ("", "s1"), ("", "x"), ("claude", "")] {
        let id = format!("{kind}-{session}");
        s.agents.insert(id.clone(), crate::model::Agent { id: id.clone(), kind: kind.into(), session: session.into(), ..Default::default() });
        ids.push(id);
    }
    // kinds and sessions holding a NUL or a 1, which once made two families share a key (finding 22)
    for (kind, session) in [("claude", "x\0y"), ("claude\0x", "y"), ("\u{1}claude", "s1"), ("claude\u{1}", "s1"), ("cl-aude", "s1"), ("claude", "s1\0")] {
        let id = format!("{kind}-{session}");
        s.agents.insert(id.clone(), crate::model::Agent { id: id.clone(), kind: kind.into(), session: session.into(), ..Default::default() });
        ids.push(id);
    }
    // an unknown agent named like a known one's family or key
    ids.push("s1".into());
    ids.push("\0s1".into());
    ids.push("claude\0s1".into());
    ids.push("\u{1}claude\0s1".into());
    // one family exactly when both are known with the same kind and top-level session (protocol
    // ID-4), or both are the same unknown agent
    let one = |a: &str, b: &str| match (s.agents.get(a), s.agents.get(b)) {
        (Some(x), Some(y)) => x.kind == y.kind && x.family() == y.family(),
        (None, None) => a == b,
        _ => false,
    };
    for a in &ids {
        for b in &ids {
            assert_eq!(s.family_key(a) == s.family_key(b), one(a, b), "{a:?} {b:?}");
            assert_eq!(s.same_family(a, b), one(a, b), "{a:?} {b:?}");
            // and an agent not in the log yet, known by its kind and session (`in_family`)
            if let Some(y) = s.agents.get(b) {
                assert_eq!(s.in_family(a, &y.kind, y.family()), s.agents.contains_key(a.as_str()) && one(a, b), "{a:?} {b:?}");
            }
        }
    }
}

const FAMILIES_RATTLE: &str = include_str!("../verified/guarantees/families/src/lib.rt");
const FAMILIES_RUST: &str = include_str!("families.rs");

#[test]
fn rattle_copy_of_the_family_keys_is_verbatim() {
    for name in ["id_byte", "kept", "known", "stranger"] {
        assert_eq!(crate::access_test::body(FAMILIES_RUST, name, false), crate::access_test::body(FAMILIES_RATTLE, name, true), "`{name}` differs from State's");
    }
    // and `State::family_key` and `same_family` are those keys
    let model = include_str!("model.rs");
    assert!(model.contains("        Some(a) => crate::families::known(&a.kind, a.family()),\n        None => crate::families::stranger(agent),"));
    assert!(model.contains("        a == b || self.family_key(a) == self.family_key(b)"));
}

/// An agent's id keeps the same part of its kind as before `families::kept`, on every kind: ids
/// State gave its agents stay theirs.
#[test]
fn an_id_keeps_what_it_kept() {
    let old = |kind: &str| -> String { kind.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(20).collect() };
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let pieces = ["claude", "codex", "_", "-", " ", "\0", "\u{1}", "é", "日本", "K", "ſ", "abcdefghijklmnopqrstuvwxyz", "0123456789", "Z", "\u{10ffff}"];
    for _ in 0..20_000 {
        let mut kind = String::new();
        for _ in 0..(seed % 6) {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            kind.push_str(pieces[(seed % pieces.len() as u64) as usize]);
        }
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        assert_eq!(crate::families::kept(&kind), old(&kind), "{kind:?}");
    }
    for c in (0..=0x10ffffu32).filter_map(char::from_u32) {
        let kind = format!("a{c}b");
        assert_eq!(crate::families::kept(&kind), old(&kind), "{c:?}");
    }
}

/// Finding 22: a kind or a session holding a NUL let an agent take another family's key, and with
/// it a migration that family held. Now it is a family of its own.
#[test]
fn a_nul_in_a_kind_makes_no_one_family() {
    let dir = crate::scratch::dir("family-nul");
    let engine = crate::engine::Engine::open(&dir).unwrap();
    let mut ids = Vec::new();
    for (kind, session) in [("claude", "x\0y"), ("claude\0x", "y")] {
        let a = crate::sessions::agent_id(kind, session);
        engine.commit(&a, None, vec![Body::AgentSeen { agent: a.clone(), kind: kind.into(), name: "claude".into(), session: session.into(), cwd: "/r".into(), repo: Some("/r".into()), worktree: None, branch: None, teammate: false }]).unwrap();
        ids.push(a);
    }
    assert!(!engine.read(|s| s.same_family(&ids[0], &ids[1])));
    let migration = "file:/r/server/migrations/0001.sql".to_string();
    let now = crate::model::now_ms();
    let mut denied = Vec::new();
    for a in &ids {
        let mut d = Vec::new();
        let wanted = crate::claims::Wanted { agent: a, asker: None, resources: std::slice::from_ref(&migration), mode: "exclusive", ttl: 300, force: false, reason: "", now };
        engine.commit_if(a, |s| crate::claims::claim_bodies(s, &wanted).unwrap_or_else(|by| { d = by; vec![] })).unwrap();
        denied.push(!d.is_empty());
    }
    assert_eq!(denied, [false, true], "the second family is kept out of the first's migration");
    assert_eq!(engine.read(|s| s.claims.len()), 1);
}

/// One rule for what links an agent to a change. A read or an edit counts for two hours; a claim
/// while it lives (not once its lease ran out, though the tick hasn't freed it yet); a stated plan until it is replaced or its session goes quiet (idle).
#[test]
fn a_claim_that_ran_out_or_a_quiet_plan_links_no_one() {
    let dir = crate::scratch::dir("routing-time-rule");
    let engine = crate::engine::Engine::open(&dir).unwrap();
    let res = "file:/r/server/auth.ts".to_string();
    let dep = "file:/r/web/login.tsx".to_string();
    engine.commit("human", None, vec![Body::EdgeSet { edge: Edge { from: dep.clone(), rel: "depends_on".into(), to: res.clone(), by: "human".into() }, removed: false }]).unwrap();
    let id = |session: &str| {
        let a = crate::sessions::agent_id("claude", session);
        engine.commit(&a, None, vec![Body::AgentSeen { agent: a.clone(), kind: "claude".into(), name: "claude".into(), session: session.into(), cwd: "/r".into(), repo: Some("/r".into()), worktree: None, branch: None, teammate: false }]).unwrap();
        a
    };
    let (author, ran_out, holds, quiet, planning) = (id("s1"), id("s2"), id("s3"), id("s4"), id("s5"));
    let now = crate::model::now_ms();
    for (a, r, expires) in [(&ran_out, &res, now - 1_000), (&ran_out, &dep, now - 1_000), (&holds, &dep, now + 600_000)] {
        let claim = Claim { id: String::new(), agent: a.clone(), resource: r.clone(), mode: "exclusive".into(), reason: String::new(), created: now - 900_000, expires, lease_ms: 900_000, waiters: Default::default(), asker: None };
        engine.commit(a, None, vec![Body::ClaimAcquired { claim }]).unwrap();
    }
    for a in [&quiet, &planning] {
        engine.commit(a, None, vec![Body::Intention { agent: a.clone(), text: "rework the login flow".into(), resources: vec![dep.clone()], source: "tool".into(), plan: vec![] }]).unwrap();
    }
    engine.commit("system", None, vec![Body::AgentState { agent: quiet.clone(), status: "idle".into() }]).unwrap();
    let new = vec!["export function login(user, otp)".to_string()];
    engine.commit(&author, None, vec![Body::ContractChanged { agent: Some(author.clone()), resource: res.clone(), worktree: None, removed: vec!["export function login(user)".into()], added: new.clone(), contract: Some(new.join(";")), exports: new }]).unwrap();
    let told: BTreeSet<String> = engine.read(|s| s.contract_changes[&res].notified.clone());
    assert_eq!(told, [holds.clone(), planning.clone()].into_iter().collect::<BTreeSet<_>>(), "ran out {ran_out}, quiet {quiet}");
}

