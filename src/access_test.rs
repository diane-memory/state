//! Guarantee 1, access isolation, checked on State's own code.
//!
//! `verified/guarantees/isolation` proves in Rattle that `access::decide`, the decision inside
//! `Cloud::authorize`, never lets an agent token call an operator's method, act as the human or
//! the supervisor, or speak for an agent bound to another token; never lets an operator pause or
//! wake someone else's agent; and never lets anyone but an admin make an admin token. These tests
//! tie that proof to the code State runs: the Rattle copy has the same bodies, the theorems hold
//! on every input over small domains, and `authorize` decides as it did before the decision was
//! pulled out of it.

use crate::access::{decide, foreign, operator_only, Access, Refusal, OPERATOR_ONLY};
use crate::accounts::TokenInfo;
use crate::model::Body;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;

const RATTLE: &str = include_str!("../verified/guarantees/isolation/src/lib.rt");
const RUST: &str = include_str!("access.rs");

/// The text of the item that starts with `head`: one line for a `const`, else up to the line
/// that closes it.
pub fn item<'a>(text: &'a str, head: &str) -> &'a str {
    let start = text.find(head).unwrap_or_else(|| panic!("no `{head}`"));
    let rest = &text[start..];
    let end = if head.starts_with("pub const") { rest.find('\n').unwrap() + 1 } else { rest.find("\n}\n").unwrap_or_else(|| panic!("no end to `{head}`")) + 3 };
    &rest[..end]
}

/// The body of the function `name`. In Rust it opens at the end of the signature; in Rattle the
/// contract sits between the two, and the body opens on a line of its own.
pub fn body<'a>(text: &'a str, name: &str, rattle: bool) -> &'a str {
    let f = item(text, &format!("pub fn {name}("));
    let opener = if rattle { "\n{\n" } else { " {\n" };
    let open = f.find(opener).unwrap_or_else(|| panic!("no body for `{name}`"));
    &f[open + opener.len()..]
}

#[test]
fn rattle_copy_is_verbatim() {
    for name in ["operator_only", "checks_owners", "foreign", "first_foreign", "speaks_for", "decide"] {
        assert_eq!(body(RUST, name, false), body(RATTLE, name, true), "`{name}` differs");
    }
    assert_eq!(item(RUST, "pub const OPERATOR_ONLY"), item(RATTLE, "pub const OPERATOR_ONLY"));
    // the enums, without their derives
    for e in ["pub enum Refusal", "pub enum Access"] {
        assert_eq!(item(RUST, e), item(RATTLE, e), "`{e}` differs");
    }
}

const ROLES: [&str; 4] = ["agent", "operator", "admin", "guest"];
const TOKENS: [&str; 2] = ["mac-a", "mac-b"];

fn methods() -> Vec<&'static str> {
    let mut m = OPERATOR_ONLY.to_vec();
    m.extend(["note.send", "claim.acquire", "agent.controls", "", "token"]);
    m
}

fn options<'a>(xs: &[&'a str]) -> Vec<Option<&'a str>> {
    std::iter::once(None).chain(xs.iter().map(|x| Some(*x))).collect()
}

/// Every list of owners up to two long over `None`, `u1` and `u2`.
fn owner_lists() -> Vec<Vec<Option<&'static str>>> {
    let one = options(&["u1", "u2"]);
    let mut out = vec![vec![]];
    for a in &one {
        out.push(vec![*a]);
        for b in &one {
            out.push(vec![*a, *b]);
        }
    }
    out
}

/// The theorems of `verified/guarantees/isolation`, on every input over small domains.
#[test]
fn theorems_hold_exhaustively() {
    let mut cases = 0u64;
    let edges = options(&TOKENS);
    let mines = options(&["u1", "u2"]);
    let lists = owner_lists();
    for role in ROLES {
        for token in TOKENS {
            for method in methods() {
                for (kind_reserved, agent_reserved) in [(false, false), (true, false), (false, true), (true, true)] {
                    for &edge in &edges {
                        for &bound_to in &edges {
                            for &mine in &mines {
                                for owners in &lists {
                                    for admin_token in [false, true] {
                                        let v = decide(role, token, method, kind_reserved, agent_reserved, edge, bound_to, mine, owners, admin_token);
                                        let refused = matches!(v, Access::Refused(_));
                                        if role == "agent" {
                                            // 1. an agent token never gets an operator's method or an operator's powers
                                            assert!(!matches!(v, Access::Operator));
                                            if operator_only(method) {
                                                assert_eq!(v, Access::Refused(Refusal::NeedsOperator));
                                            }
                                            if let Access::Agent { bind } = v {
                                                // 2. never the human or the supervisor
                                                assert!(!kind_reserved && !agent_reserved);
                                                // 3. only an agent that is this token's, or no token's yet
                                                match edge {
                                                    Some(e) => assert_eq!(e, token),
                                                    None => assert!(bound_to.is_none() || bound_to == Some(token)),
                                                }
                                                assert_eq!(bind, edge.is_none() && bound_to.is_none());
                                            }
                                        } else {
                                            assert!(!matches!(v, Access::Agent { .. }));
                                        }
                                        // 4. an operator never pauses or wakes someone else's agent
                                        if role == "operator" && (method == "agent.control" || method == "agent.wake") && !refused {
                                            for o in owners {
                                                if let Some(t) = o {
                                                    assert_eq!(mine, Some(*t));
                                                }
                                            }
                                        }
                                        // 7. a role that is none of agent, operator and admin gets nothing
                                        if matches!(v, Access::Operator) {
                                            assert!(role == "operator" || role == "admin", "{role} operates");
                                        }
                                        // 5. only an admin makes an admin token
                                        if method == "token.create" && role != "admin" && admin_token {
                                            assert!(refused);
                                        }
                                        // 6. and a refusal always has its reason
                                        if let Access::Refused(r) = v {
                                            let holds = match r {
                                                Refusal::NeedsOperator => role == "agent" && operator_only(method),
                                                Refusal::Reserved => role == "agent" && (kind_reserved || agent_reserved),
                                                Refusal::OtherMachine => role == "agent" && edge.is_some() && edge != Some(token),
                                                Refusal::OtherToken => role == "agent" && edge.is_none() && bound_to.is_some() && bound_to != Some(token),
                                                Refusal::NotYours(i) => role == "operator" && foreign(owners[i], mine),
                                                Refusal::AdminOnly => method == "token.create" && role != "admin" && admin_token,
                                                Refusal::UnknownRole => !["agent", "operator", "admin"].contains(&role),
                                            };
                                            assert!(holds, "{r:?} for {role} {method}");
                                        }
                                        cases += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(cases, 336_960);
}

/// `reserved` is what `decide` is told, so the identities it lets through are never the ones
/// State treats as the human or the supervisor (`reactor::is_operator`), on every string of up
/// to six characters over letters, spaces and case that matter.
#[test]
fn what_is_not_reserved_is_no_operator() {
    let alphabet = ['h', 'H', 'u', 'm', 'a', 'n', 's', 'p', 'e', 'r', 'v', 'i', 'o', ' ', '-'];
    let mut layer = vec![String::new()];
    for _ in 0..4 {
        let mut next = Vec::new();
        for s in &layer {
            for c in alphabet {
                next.push(format!("{s}{c}"));
            }
        }
        for s in &next {
            for id in [s.clone(), format!("human{s}"), format!("supervisor{s}"), format!(" {s}")] {
                if crate::reactor::is_operator(&id) {
                    assert!(crate::identities::reserved(&id), "{id:?}");
                }
            }
        }
        layer = next;
    }
}

// ---- `authorize` decides as before ------------------------------------------------------------

/// `edge_of` and `authorize` from before `access.rs`, with the bindings in `owners`.
fn edge_of(cwd: &str) -> Option<&str> {
    cwd.split_once(":/").map(|(e, _)| e).filter(|e| !e.is_empty() && !e.contains('/'))
}

const OLD_OPERATOR_ONLY: &[&str] = &["agent.control", "agent.wake", "lock.freeze", "attention.snooze", "decision.status", "token.create", "token.list", "token.revoke", "hook", "mcp.closed"];

fn old_bind_agent(owners: &Mutex<HashMap<(String, String), String>>, e: &crate::engine::Engine, ws: &str, token_name: &str, agent: &str) -> Result<(), String> {
    use crate::identities::reserved;
    if reserved(agent) {
        return Err("an agent token cannot act as the human or the supervisor".into());
    }
    let cwd = e.read(|s| s.agents.get(agent).map(|a| a.cwd.clone()));
    if let Some(edge) = cwd.as_deref().and_then(edge_of) {
        return if edge == token_name { Ok(()) } else { Err(format!("{agent} belongs to another machine")) };
    }
    let mut owners = owners.lock().unwrap();
    let owner = owners.entry((ws.to_string(), agent.to_string())).or_insert_with(|| token_name.to_string());
    if owner == token_name {
        Ok(())
    } else {
        Err(format!("{agent} belongs to another token"))
    }
}

fn old_authorize(owners: &Mutex<HashMap<(String, String), String>>, e: &crate::engine::Engine, ws: &str, info: &TokenInfo, method: &str, params: &mut Value) -> Result<(), String> {
    use crate::identities::reserved;
    if !params.is_object() {
        *params = json!({});
    }
    let p = params.as_object_mut().unwrap();
    if info.role == "agent" {
        if OLD_OPERATOR_ONLY.contains(&method) {
            return Err("this needs an operator token".into());
        }
        p.remove("by");
        p.remove("from");
        p.remove("force");
        p.remove("others");
        let kind = p.get("kind").and_then(|v| v.as_str()).unwrap_or("agent").to_string();
        if reserved(&kind) {
            return Err("an agent token cannot act as the human or the supervisor".into());
        }
        let agent = match p.get("agent").and_then(|v| v.as_str()) {
            Some(a) => a.to_string(),
            None => format!("{}-{}", crate::model::slug_kind(&kind), crate::model::slug_kind(&info.name)),
        };
        old_bind_agent(owners, e, ws, &info.name, &agent)?;
        if method == "note.send" {
            p.insert("from".into(), json!(e.read(|s| s.agent_label(&agent))));
        }
        p.insert("agent".into(), json!(agent));
        return Ok(());
    }
    if info.role == "operator" && (method == "agent.control" || method == "agent.wake") {
        let id = p.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let mut targets = crate::rpc::resolve_agents(e, id);
        targets.push(id.to_string());
        let foreign = e.read(|s| {
            targets.iter().find_map(|a| {
                let ag = s.agents.get(a)?;
                match (&ag.owner, &info.owner) {
                    (Some(theirs), Some(mine)) if theirs != mine => Some(s.agent_label(a)),
                    (Some(_), None) => Some(s.agent_label(a)),
                    _ => None,
                }
            })
        });
        if let Some(who) = foreign {
            return Err(format!("{who} is someone else's agent: only its owner or an admin can pause or wake it. Send it a note instead (note.send)."));
        }
    }
    if method == "token.create" && info.role != "admin" && p.get("role").and_then(|v| v.as_str()) == Some("admin") {
        return Err("only an admin can make admin tokens".into());
    }
    let by = p.get("by").and_then(|v| v.as_str()).unwrap_or("");
    let kind = p.get("kind").and_then(|v| v.as_str()).unwrap_or("human");
    if p.get("agent").is_none() && (by.is_empty() || by == "human") && kind == "human" {
        p.insert("by".into(), json!(format!("human via {}", info.name)));
    }
    Ok(())
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[(self.next() % xs.len() as u64) as usize]
    }

    fn coin(&mut self) -> bool {
        self.next() % 2 == 0
    }
}

/// Random calls from every kind of token, in a workspace with agents on edges, agents owned by
/// two people and agents nobody owns: the new `authorize` answers each as the old one did, with
/// the same parameters afterwards (but for the checked `targets` that a pause carries) and the
/// same bindings.
#[test]
fn authorize_decides_as_before() {
    let tmp = crate::scratch::dir("access");
    let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
    let (ws, _) = c.accounts.lock().unwrap().create_workspace("team").unwrap();
    let e = c.engine(&ws).unwrap();
    let seen = |agent: &str, kind: &str, cwd: &str| Body::AgentSeen { agent: agent.into(), kind: kind.into(), name: agent.into(), session: format!("s-{agent}"), cwd: cwd.into(), repo: None, worktree: None, branch: None, teammate: false };
    let agents = [("claude-1", "claude", "mac-a:/repo"), ("codex-2", "codex", "mac-b:/repo"), ("claude-3", "claude", "/tmp/x"), ("codex-4", "codex", ":/odd"), ("claude-5", "claude", "a/b:/c")];
    for (a, k, cwd) in agents {
        e.commit(a, None, vec![seen(a, k, cwd)]).unwrap();
    }
    for (a, owner) in [("claude-1", "u-artem"), ("codex-2", "u-dana"), ("claude-3", "u-dana")] {
        e.commit("system", None, vec![Body::AgentOwner { agent: a.into(), owner: owner.into(), owner_name: owner.into() }]).unwrap();
    }
    let token = |name: &str, role: &str, owner: Option<&str>| TokenInfo { workspace: ws.clone(), name: name.into(), role: role.into(), owner: owner.map(str::to_string), owner_name: owner.map(str::to_string) };
    let tokens = [
        token("mac-a", "agent", None),
        token("mac-b", "agent", None),
        token("ci", "agent", Some("u-artem")),
        token("artem", "operator", Some("u-artem")),
        token("dana", "operator", Some("u-dana")),
        token("anon", "operator", None),
        token("boss", "admin", Some("u-boss")),
    ];
    let mut methods = methods();
    methods.retain(|m| !m.is_empty());
    let names = ["claude-1", "codex-2", "claude-3", "codex-4", "claude-5", "new-agent", "human", "Human via x", " supervisor", "the human", "claude-mac-a", "codex-ci"];
    let kinds = ["claude", "codex", "human", "Supervisor", "agent", " the supervisor", "humanoid"];
    let ids = ["claude-1", "codex-2", "claude-3", "codex-4", "nobody", "claude", ""];
    let old_owners = Mutex::new(HashMap::new());
    let mut rng = Rng(0xacce_55ed_1234_5678);
    let (mut allowed, mut refused) = (0, 0);
    for step in 0..6_000 {
        let info = rng.pick(&tokens).clone();
        let method = *rng.pick(&methods);
        let mut p = json!({});
        if rng.coin() {
            p["agent"] = json!(rng.pick(&names));
        }
        if rng.coin() {
            p["kind"] = json!(rng.pick(&kinds));
        }
        if rng.coin() {
            p["id"] = json!(rng.pick(&ids));
        }
        for key in ["by", "from", "force", "others"] {
            if rng.next() % 4 == 0 {
                p[key] = json!(if key == "by" { *rng.pick(&["human", "x", ""]) } else { "x" });
            }
        }
        if rng.coin() {
            p["role"] = json!(rng.pick(&["admin", "agent", "operator"]));
        }
        let params = if rng.next() % 50 == 0 { json!("not an object") } else { p };
        let (mut a, mut b) = (params.clone(), params.clone());
        let old = old_authorize(&old_owners, &e, &ws, &info, method, &mut a);
        let new = c.authorize(&e, &ws, &info, method, &mut b);
        // on purpose: that a call which names nobody is the human's stands in it now, where the
        // operator's token was seen; and the person a call names is the one behind the token (AUTH-C6)
        if info.role != "agent" {
            let me = json!(format!("human via {}", info.name));
            let person = ["human", "Human via x", "the human"].iter().any(|n| a["agent"] == *n);
            if a["agent"].is_null() && a["kind"] == "humanoid" && !crate::callers::KIND_IS_ITS_OWN.contains(&method) {
                a["kind"] = json!("human");
            }
            let own = (person || a["agent"].is_null()) && a["kind"].as_str().is_none_or(|k| k == "human");
            if a["by"] == "human" || a["by"] == "x" && method != "agent.wake" || own && a["by"].as_str().unwrap_or("").is_empty() {
                a["by"] = me.clone();
            }
            if person && a["agent"] != "human" {
                a["agent"] = me;
            }
            crate::callers::by_the_human(method, &mut a);
        }
        assert_eq!(old, new, "step {step}: {} ({}) {method} {params}", info.name, info.role);
        if new.is_ok() {
            // a pause or wake carries the agents that were checked
            if info.role != "agent" && (method == "agent.control" || method == "agent.wake") {
                let id = b["id"].as_str().unwrap_or("").to_string();
                let mut checked = crate::rpc::resolve_agents(&e, &id);
                checked.dedup();
                checked.retain(|x| e.read(|s| s.agents.contains_key(x)));
                assert_eq!(b["targets"], json!(checked), "step {step}");
                b.as_object_mut().unwrap().remove("targets");
            }
            // on purpose (spec M-NOTE-2): an agent's note is no longer signed by the gate; the
            // method signs it with the agent's label and the agent as the step's actor
            if let (true, Some(o)) = (info.role == "agent" && method == "note.send", a.as_object_mut()) {
                o.remove("from");
            }
            // on purpose (spec AUTH-C5): `from` is dropped only from a note; elsewhere it is a
            // resource (edge.add) and stays
            if let (true, Some(o), Some(f)) = (info.role == "agent" && method != "note.send", a.as_object_mut(), params.get("from")) {
                o.insert("from".into(), f.clone());
            }
            assert_eq!(a, b, "step {step}: {} {method} {params}", info.name);
            allowed += 1;
        } else {
            refused += 1;
        }
    }
    assert!(allowed > 500 && refused > 500, "{allowed} allowed, {refused} refused");
}

/// A pause acts on exactly the agents `authorize` checked. An agent that appears
/// between the check and the pause, and matches the same name, is not paused unchecked.
#[test]
fn a_pause_acts_on_the_agents_that_were_checked() {
    let tmp = crate::scratch::dir("access-pause-targets");
    let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
    let (ws, _) = c.accounts.lock().unwrap().create_workspace("team").unwrap();
    let e = c.engine(&ws).unwrap();
    let artem = TokenInfo { workspace: ws.clone(), name: "artem".into(), role: "operator".into(), owner: Some("u-artem".into()), owner_name: Some("artem".into()) };
    for method in ["agent.control", "agent.wake"] {
        let id = format!("claude-{method}");
        let mut p = json!({"id": id, "paused": true, "text": "go"});
        assert!(c.authorize(&e, &ws, &artem, method, &mut p).is_ok());
        // between the check and the pause, someone else's agent of that name appears
        e.commit(&id, None, vec![Body::AgentSeen { agent: id.clone(), kind: "claude".into(), name: "claude".into(), session: format!("s-{method}"), cwd: "mac-d:/repo".into(), repo: None, worktree: None, branch: None, teammate: false }]).unwrap();
        e.commit("system", None, vec![Body::AgentOwner { agent: id.clone(), owner: "u-dana".into(), owner_name: "dana".into() }]).unwrap();
        let r = crate::rpc::call(&e, method, &p);
        assert!(r.is_err(), "{method} acted on an agent nobody checked: {r:?}");
        assert!(e.read(|s| s.agents[&id].paused.is_none()), "{method}");
    }
}

/// An agent with no machine belongs to the first token that used it, also after the server
/// restarts: the binding is stored next to the tokens.
#[test]
fn an_agent_stays_its_tokens_across_a_restart() {
    let tmp = crate::scratch::dir("access-bindings");
    let token = |ws: &str, name: &str| TokenInfo { workspace: ws.into(), name: name.into(), role: "agent".into(), owner: None, owner_name: None };
    let ws = {
        let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
        let (ws, _) = c.accounts.lock().unwrap().create_workspace("team").unwrap();
        let e = c.engine(&ws).unwrap();
        assert!(c.authorize(&e, &ws, &token(&ws, "ci"), "state.sync", &mut json!({"agent": "claude-remote"})).is_ok());
        assert!(c.bind_agent(&e, &ws, "ci", "codex-remote").is_ok());
        assert!(c.authorize(&e, &ws, &token(&ws, "laptop"), "state.sync", &mut json!({"agent": "claude-remote"})).is_err());
        ws
    };
    let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
    let e = c.engine(&ws).unwrap();
    for agent in ["claude-remote", "codex-remote"] {
        let r = c.authorize(&e, &ws, &token(&ws, "laptop"), "state.sync", &mut json!({"agent": agent}));
        assert!(r.is_err(), "after a restart another token speaks for {agent}");
        assert!(c.authorize(&e, &ws, &token(&ws, "ci"), "state.sync", &mut json!({"agent": agent})).is_ok());
    }
}

/// A binding to a token that was revoked is released, so a rotated machine's new
/// token speaks for the old one's agents, also after a restart; while the old token works it
/// keeps every other token out. A new token never takes a revoked token's name, so it can't
/// inherit its agents by name.
#[test]
fn a_revoked_tokens_agents_are_free_again() {
    let tmp = crate::scratch::dir("access-revoke");
    let check = |c: &crate::cloud::Cloud, t: &str| c.accounts.lock().unwrap().check(t).unwrap();
    let (ws, b) = {
        let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
        let (ws, _) = c.accounts.lock().unwrap().create_workspace("team").unwrap();
        let e = c.engine(&ws).unwrap();
        let a = c.accounts.lock().unwrap().create_token(&ws, "laptop", "agent").unwrap();
        let b = c.accounts.lock().unwrap().create_token(&ws, "ci", "agent").unwrap();
        let (ia, ib) = (check(&c, &a), check(&c, &b));
        assert!(c.authorize(&e, &ws, &ia, "state.sync", &mut json!({"agent": "claude-remote"})).is_ok());
        assert!(c.bind_agent(&e, &ws, "laptop", "codex-remote").is_ok());
        // the old token, still working, keeps the other out
        assert!(c.authorize(&e, &ws, &ib, "state.sync", &mut json!({"agent": "claude-remote"})).is_err());
        assert!(c.bind_agent(&e, &ws, "ci", "codex-remote").is_err());
        assert_eq!(c.accounts.lock().unwrap().revoke_token(&ws, "laptop").unwrap(), 1);
        // revoked: the other token takes the first agent now, in this run
        assert!(c.authorize(&e, &ws, &ib, "state.sync", &mut json!({"agent": "claude-remote"})).is_ok());
        // a new token can't take the revoked one's name
        let again = c.accounts.lock().unwrap().create_token(&ws, "laptop", "agent").unwrap();
        assert_eq!(check(&c, &again).name, "laptop-2");
        (ws, b)
    };
    // after a restart the second agent, still stored as the revoked token's, is free too
    let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
    let e = c.engine(&ws).unwrap();
    let ib = check(&c, &b);
    assert!(c.authorize(&e, &ws, &ib, "state.sync", &mut json!({"agent": "codex-remote"})).is_ok());
    assert!(c.authorize(&e, &ws, &ib, "state.sync", &mut json!({"agent": "claude-remote"})).is_ok());
    // and it is ci's now, across another restart
    drop(c);
    let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
    let e = c.engine(&ws).unwrap();
    let other = c.accounts.lock().unwrap().create_token(&ws, "desk", "agent").unwrap();
    let io = check(&c, &other);
    for agent in ["claude-remote", "codex-remote"] {
        assert!(c.authorize(&e, &ws, &io, "state.sync", &mut json!({"agent": agent})).is_err(), "{agent} left ci");
    }
}

/// A session family (a session and its subagents, which share locks, tasks and notices) belongs
/// to the first token that used it: another token can't join it by naming its session
/// `<their session>/x`, before or after a restart, and a revoked token's families are free again.
#[test]
fn a_session_family_belongs_to_one_token() {
    let tmp = crate::scratch::dir("access-family");
    let ws = {
        let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
        let (ws, _) = c.accounts.lock().unwrap().create_workspace("team").unwrap();
        assert!(c.bind_family(&ws, "alice", "claude", "s-alice").is_ok());
        assert!(c.bind_family(&ws, "alice", "claude", "s-alice/sub-1").is_ok(), "the owner's own subagent");
        assert!(c.bind_family(&ws, "bob", "claude", "s-alice/x").is_err(), "another token joins the family");
        assert!(c.bind_family(&ws, "bob", "claude", "s-alice").is_err());
        // bob's family named first: alice can't join it either
        assert!(c.bind_family(&ws, "bob", "claude", "s-bob/x").is_ok());
        assert!(c.bind_family(&ws, "alice", "claude", "s-bob").is_err());
        // a family is per kind, as State groups it
        assert!(c.bind_family(&ws, "bob", "codex", "s-alice").is_ok());
        ws
    };
    let c = crate::cloud::Cloud::open(tmp.clone()).unwrap();
    assert!(c.bind_family(&ws, "bob", "claude", "s-alice/y").is_err(), "after a restart");
    assert!(c.bind_family(&ws, "alice", "claude", "s-alice/sub-2").is_ok());
}

/// An agent token that names an empty agent still speaks as an agent of its own: not as the human,
/// and not as whoever works in the folder it names.
#[test]
fn an_empty_agent_is_nobody_else() {
    let c = crate::cloud::Cloud::open(crate::scratch::dir("access-empty")).unwrap();
    let (ws, _) = c.accounts.lock().unwrap().create_workspace("team").unwrap();
    let e = c.engine(&ws).unwrap();
    e.commit("claude-1", None, vec![Body::AgentSeen { agent: "claude-1".into(), kind: "claude".into(), name: "claude".into(), session: "s-1".into(), cwd: "laptop:/repo".into(), repo: None, worktree: None, branch: None, teammate: false }]).unwrap();
    let ci = TokenInfo { workspace: ws.clone(), name: "ci".into(), role: "agent".into(), owner: None, owner_name: None };
    let mut spoke = vec![];
    for mut p in [json!({"agent": ""}), json!({"agent": "", "kind": "claude", "cwd": "laptop:/repo"})] {
        if c.authorize(&e, &ws, &ci, "note.send", &mut p).is_ok() {
            spoke.push(crate::callers::caller(&e, &p).unwrap());
        }
    }
    assert!(!spoke.iter().any(|a| a == "human" || a == "claude-1"), "an agent token speaks as {spoke:?}");
}

/// A hook that comes to the cloud names a folder on the machine it came from: the server does not
/// look for it on its own disk.
#[test]
fn a_cloud_server_reads_none_of_its_own_files_for_a_hook() {
    let c = crate::cloud::Cloud::open(crate::scratch::dir("access-disk")).unwrap();
    let (ws, _) = c.accounts.lock().unwrap().create_workspace("team").unwrap();
    let e = c.engine(&ws).unwrap();
    let on_the_server = crate::scratch::dir("access-disk-files");
    std::fs::write(on_the_server.join("NOTES.md"), "# only for the server's owner\n").unwrap();
    crate::hooks::handle(&e, "claude", json!({"hook_event_name": "UserPromptSubmit", "session_id": "s", "cwd": on_the_server, "prompt": "do NOTES.md"}).to_string().as_bytes());
    let goal = e.read(|s| s.agents.values().find_map(|a| a.intention.as_ref().map(|i| i.text.clone()))).unwrap();
    assert!(!goal.contains("only for the server"), "{goal}");
}

/// What an operator does is recorded as done through their token, whatever name the call gives.
#[test]
fn an_operator_signs_with_their_own_token() {
    let c = crate::cloud::Cloud::open(crate::scratch::dir("access-sign")).unwrap();
    let (ws, _) = c.accounts.lock().unwrap().create_workspace("team").unwrap();
    let e = c.engine(&ws).unwrap();
    let bob = TokenInfo { workspace: ws.clone(), name: "bob".into(), role: "operator".into(), owner: None, owner_name: None };
    let mut p = json!({"by": "human via alice", "id": "d1", "status": "revoked"});
    let r = c.authorize(&e, &ws, &bob, "decision.status", &mut p);
    assert!(r.is_err() || p["by"] == "human via bob", "bob's token signs as {}", p["by"]);
    for mut p in [json!({"text": "x", "from": "human via alice"}), json!({"text": "x", "agent": "the human (alice)"}), json!({"text": "x", "from": "human"}), json!({"text": "x"})] {
        c.authorize(&e, &ws, &bob, "note.send", &mut p).unwrap();
        crate::rpc::call(&e, "note.send", &p).unwrap();
        let sent = e.history_after(0, 1_000).into_iter().filter_map(|ev| if let Body::Note { from, .. } = &ev.body { Some((ev.actor.clone(), from.clone())) } else { None }).next_back();
        assert_eq!(sent, Some(("human via bob".into(), "the human (via bob)".into())), "{p}");
    }
    // in any spelling, and by a bare name or a kind too; and what they write is a person's word
    let reader = "claude-reader".to_string();
    e.commit(&reader, None, vec![Body::AgentSeen { agent: reader.clone(), kind: "claude".into(), name: "claude".into(), session: "s-r".into(), cwd: "/r".into(), repo: None, worktree: None, branch: None, teammate: false }]).unwrap();
    for (i, mut p) in [json!({"by": "Human via alice"}), json!({"by": "alice"}), json!({"agent": "HUMAN via alice"}), json!({"from": "The human (via alice)"}), json!({"kind": "the human (via alice)"}), json!({"by": "human\u{a0}via alice"})].into_iter().enumerate() {
        let (given, text) = (p.to_string(), format!("word {i}"));
        p["text"] = json!(text);
        c.authorize(&e, &ws, &bob, "note.send", &mut p).unwrap();
        crate::rpc::call(&e, "note.send", &p).unwrap();
        let told = e.read(|s| s.pending_for(&reader).iter().find(|n| n.text.contains(&text)).map(|n| n.text.clone())).unwrap_or_default();
        let actor = e.history_after(0, 1_000).into_iter().filter(|ev| matches!(ev.body, Body::Note { .. })).next_back().unwrap().actor.clone();
        assert!(actor == "human via bob" && told.starts_with("Your human writes"), "{given}: {actor}: {told}");
    }
    // the supervisor an operator runs keeps its name, and so does an agent they speak as
    for (given, by) in [(json!({"by": "supervisor"}), json!("supervisor")), (json!({"agent": "claude-1"}), Value::Null)] {
        let mut p = given;
        c.authorize(&e, &ws, &bob, "task.create", &mut p).unwrap();
        assert_eq!(p["by"], by);
    }
}
