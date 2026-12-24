//! Taking and giving back claims: `claim.*`. What keeps whom out is decided in `locktable` (proved);
//! here is what a claim is asked with, what it is refused with, and what follows from it.

use crate::callers::{caller, session_agent};
use crate::engine::{bare, Engine};
use crate::identities::edge_of;
use crate::locktable::{admits, held, keeps_out, Held};
use crate::model::*;
use crate::params::{list, ps, res_list, R};
use crate::reactor::{because, is_operator, live};
use crate::rpc::pending_text;
use serde_json::{json, Value};
use std::sync::Arc;

pub fn acquire(engine: &Arc<Engine>, p: &Value) -> R {
    // a lock is the session's, whichever of its subagents takes it: it outlives that one
    let asker = caller(engine, p)?;
    let agent = session_agent(engine, &asker);
    // a claim holds for an operator or a live session (spec LOCK-11): one for an id no session
    // registered would keep the others out of nothing, since the edit check ignores it. A caller
    // met in this call (`kind` and `cwd`) counts: its registration goes in with the claim
    let live = engine.read(|s| s.session_open(&agent)) || engine.staged_place(&agent).is_some();
    if !is_operator(&agent) && !live {
        return Err(format!("unknown agent {agent}: no live session registered it, so its claims would hold nothing. Claim as a session State knows: its hooks or MCP server, or `kind` with your working directory as `cwd` (not `agent`)."));
    }
    let resources = res_list(engine, &agent, p, "resources");
    if resources.is_empty() {
        return Err("missing 'resources'".into());
    }
    if let Some(r) = resources.iter().find(|r| r.starts_with("file:") && r.trim_end_matches('*').contains('*')) {
        return Err(format!("{} would hold nothing: a claim takes a * only at the end. Name the folder (src/), or the files one by one.", crate::words::quote_to(&bare(r), 120)));
    }
    crate::sessions::works_on(engine, &agent, &list(p, "resources"), &resources);
    let mode = ps(p, "mode").unwrap_or("exclusive");
    if mode != "exclusive" && mode != "shared" {
        return Err("mode must be exclusive|shared".into());
    }
    // an agent's lock is a lease renewed by its own activity; a human's freeze runs its time
    let operator = is_operator(&agent);
    let ttl = p["ttl_s"].as_i64().unwrap_or(if operator { 4 * 3600 } else { crate::engine::lease_ms() / 1000 }).clamp(30, 24 * 3600);
    let wanted = Wanted { agent: &agent, asker: Some(asker.as_str()).filter(|a| *a != agent), resources: &resources, mode, ttl, force: p["force"] == true, reason: ps(p, "reason").unwrap_or(""), now: now_ms() };
    // all-or-nothing: check and append under the writer lock
    let mut kept_out = Vec::new();
    let result = engine.commit_if(&agent, |s| claim_bodies(s, &wanted).unwrap_or_else(|by| {
        kept_out = by;
        vec![]
    }))?;
    if !kept_out.is_empty() {
        // remember who waits: they hear when it frees, and a cycle of waits is reported (once,
        // not on every retry of a waiting claim)
        if p.get("retry").is_none() {
            // (the subagent that asked waits, not its session: it is the one that was promised news)
            let waits = kept_out.iter().map(|k| Body::ClaimBlocked { agent: asker.clone(), claim: k.claim.clone(), resource: k.resource.clone() }).collect();
            let _ = engine.commit(&asker, None, waits);
            if live {
                kept_out.iter_mut().for_each(|k| k.says["renewed_while_active"] = json!(false));
            }
        }
        let denied: Vec<Value> = kept_out.into_iter().map(|k| k.says).collect();
        return Ok(json!({"granted": false, "denied": denied, "next": "Work on something else meanwhile: you will be told when it frees. If there is nothing else to do, call state_claim again with wait_s (up to 600) to wait for it. If you cannot proceed without it, ask its holder with state_tell, or tell your human."}));
    }
    let first_ends = result.iter().filter_map(|e| if let Body::ClaimAcquired { claim } = &e.body { Some(claim.expires) } else { None }).min();
    let waited = first_ends.is_some_and(|t| t < wanted.now + ttl * 1000);
    let ttl = first_ends.map_or(ttl, |t| (t - wanted.now) / 1000);
    let ids: Vec<String> = result.iter().filter_map(|e| if let Body::ClaimAcquired { claim } = &e.body { Some(claim.id.clone()) } else { None }).collect();
    let code: Vec<&String> = resources.iter().filter(|r| !serial(r)).collect();
    let mut out = json!({"granted": true, "claims": ids, "expires_in_s": ttl, "lease": !operator, "resources": resources.iter().map(|r| bare(r)).collect::<Vec<_>>(), "notes": pending_text(engine, &agent), "about": crate::knowledge::about(engine, &asker, &resources)});
    if waited {
        out["waited_for"] = json!(true);
    }
    if !code.is_empty() && !operator {
        out["advisory"] = json!(code.iter().map(|r| bare(r)).collect::<Vec<_>>());
        out["note"] = json!("These are code files git merges line by line: your claim tells the others you work there, and it does not stop them or you. You do not need a lock to edit code: pull (git pull --rebase) before you push. Locks keep others out only of what git cannot merge, such as migrations, lockfiles and generated files.");
    }
    no_such(engine, &agent, p, &resources, &mut out);
    Ok(out)
}

/// Says which of the claimed names nothing goes by, as far as this machine can see.
pub fn no_such(engine: &Engine, agent: &str, p: &Value, claimed: &[String], out: &mut Value) {
    let names = crate::params::no_such(engine, agent, ps(p, "cwd").unwrap_or(""), claimed);
    if !names.is_empty() {
        out["no_such"] = json!(names);
    }
}

/// Whether somebody waits for the claim: whoever was refused it, while its session lasts. It was
/// told that it will hear when the claim is free, and to do something else until then.
pub fn waited_for(s: &State, c: &Claim) -> bool {
    waiting(s, c).next().is_some()
}

/// Those who wait for it, each with when it was refused last.
pub fn waiting<'a>(s: &'a State, c: &'a Claim) -> impl Iterator<Item = (&'a String, Ms)> {
    c.waiters.iter().filter(|(w, _)| live(s, w) && !s.same_family(w, &c.agent)).map(|(w, at)| (w, *at))
}

/// A claim as it is asked for.
pub struct Wanted<'a> {
    pub agent: &'a str,
    /// the subagent of `agent` that asks, if one does
    pub asker: Option<&'a str>,
    pub resources: &'a [String],
    /// exclusive or shared
    pub mode: &'a str,
    /// seconds
    pub ttl: i64,
    /// whoever holds it (a human's freeze)
    pub force: bool,
    pub reason: &'a str,
    pub now: Ms,
}

/// A claim of another session that is in the way.
pub struct KeptOut {
    pub claim: String,
    pub resource: String,
    /// for the answer
    says: Value,
}

/// The events of a claim, all or nothing: none if a claim that another session holds keeps any of
/// it out (`locktable::blocks`), unless `force`.
pub fn claim_bodies(s: &State, w: &Wanted) -> Result<Vec<Body>, Vec<KeptOut>> {
    let (mut bodies, mut kept_out) = (Vec::new(), Vec::new());
    let operator = is_operator(w.agent);
    let expires = w.now + w.ttl * 1000;
    // the table as the check sees it: each claim with its holder's family; the agent's own
    // subagents (and its parent) share its locks; on code git merges, a lock tells the others who
    // works there and stops nobody
    let families = s.claims.families(|a| s.family_key(a));
    let table: Vec<Held> = families.iter().map(|(c, f)| held(c, f)).collect();
    let mine = s.family_key(w.agent);
    for r in w.resources {
        let claim = Held { family: &mine, resource: lock_key(r), mode: w.mode, serial: serial(r), operator, expires };
        // the decision is `admits`; who keeps it out is only for the answer
        if !admits(&table, &claim, w.now) && !w.force {
            for ((b, _), _) in families.iter().zip(&table).filter(|(_, held)| keeps_out(held, &claim, w.now)) {
                let mins = b.minutes_left(w.now);
                let says = json!({"resource": r, "held_by": s.agent_label(&b.agent), "claim": b.id, "mode": b.mode, "reason": b.reason, "expires_in_min": mins, "renewed_while_active": b.lease_ms > 0 && !waited_for(s, b)});
                kept_out.push(KeptOut { claim: b.id.clone(), resource: r.clone(), says });
            }
            continue;
        }
        let lease_ms = if operator { 0 } else { w.ttl * 1000 };
        let mut claim = Claim { id: String::new(), agent: w.agent.to_string(), resource: r.clone(), mode: w.mode.to_string(), reason: w.reason.to_string(), created: w.now, expires, lease_ms, waiters: Default::default(), asker: w.asker.map(str::to_string) };
        // refresh my own claim on the same resource instead of stacking
        for c in s.claims.values().filter(|c| c.agent == w.agent && c.resource == *r) {
            // (what two of a session asked for is the session's, and goes with the task of neither)
            claim.asker.take_if(|a| c.asker.as_ref() != Some(a));
            // (who waits for it goes on waiting, and it is no renewal: it ends when it would have)
            if waited_for(s, c) {
                claim.waiters.extend(c.waiters.clone());
                if c.lease_ms > 0 && c.expires > w.now {
                    claim.expires = claim.expires.min(c.expires);
                }
            }
            bodies.push(Body::ClaimReleased { id: c.id.clone(), by: w.agent.to_string(), reason: "renewed".into(), resource: c.resource.clone() });
        }
        bodies.push(Body::ClaimAcquired { claim });
    }
    if kept_out.is_empty() { Ok(bodies) } else { Err(kept_out) }
}

pub fn release(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = session_agent(engine, &caller(engine, p)?);
    let ids = list(p, "ids");
    let mut resources = res_list(engine, &agent, p, "resources");
    if crate::reactor::is_operator(&agent) {
        // as they were frozen (rpc.rs)
        let cwd = ps(p, "cwd").unwrap_or("");
        resources.extend(list(p, "resources").iter().filter_map(|r| crate::rpc::the_humans(engine, cwd, r).ok()));
    }
    let all = ids.is_empty() && resources.is_empty();
    // a human (dashboard, their assistant) or a supervisor may release anyone's claims, an agent some
    // of the others' (`lifts`)
    let by = ps(p, "by");
    let others = by.is_some() || p["others"] == true;
    if others && by.is_none() && ps(p, "reason").is_none() {
        return Err("releasing another agent's lock needs a 'reason'".into());
    }
    // (a name that was no folder yet when it was claimed may be one now)
    let plain = |r: &str| lock_key(r).trim_end_matches("/*").trim_end_matches('/').to_string();
    let named = |c: &Claim| ids.contains(&c.id) || resources.iter().any(|r| plain(r) == plain(&c.resource));
    if others && by.is_none() && !is_operator(&agent) {
        engine.read(|s| s.claims.values().filter(|c| named(c)).try_for_each(|c| lifts(engine, s, &agent, p, c)))?;
    }
    let let_go = |s: &State, c: &Claim| match (others, all) {
        // others' must be named; who names nothing means its own (a server says of each call of the
        // human's assistant that it is `by` them)
        (_, true) => p["others"] != true && (by == Some(c.agent.as_str()) || s.same_family(&c.agent, &agent)),
        (true, false) => named(c),
        (false, false) => s.same_family(&c.agent, &agent) && named(c),
    };
    let bodies: Vec<Body> = engine.read(|s| {
        s.claims.values().filter(|c| let_go(s, c)).map(|c| Body::ClaimReleased { id: c.id.clone(), by: by.unwrap_or(&agent).to_string(), reason: ps(p, "reason").unwrap_or("released").to_string(), resource: c.resource.clone() }).collect()
    });
    let n = bodies.len();
    // named, and not the caller's: it hears whose they are
    let whose = |s: &State| s.claims.values().filter(|c| named(c)).map(|c| s.agent_label(&c.agent)).collect::<std::collections::BTreeSet<_>>();
    let held_by = if n == 0 { engine.read(whose) } else { Default::default() };
    engine.commit(&agent, None, bodies)?;
    let mut out = json!({"released": n});
    if !held_by.is_empty() {
        out["held_by"] = json!(held_by);
    }
    Ok(out)
}

/// Whether an agent may give back `c`, which is another's (spec LOCK-12): not what the human or a
/// supervisor holds, which only they lift; and at a server only what an agent of its own machine
/// holds. An agent is who speaks as one, whatever token the call came with: a connected machine sends
/// its agents' calls with its own token, which may be an operator's.
fn lifts(engine: &Engine, s: &State, agent: &str, p: &Value, c: &Claim) -> Result<(), String> {
    if s.same_family(&c.agent, agent) {
        return Ok(());
    }
    let what = format!("Nothing released: {} is locked by {}{} for {} min more", bare(&c.resource), s.agent_label(&c.agent), because(&c.reason), c.minutes_left(now_ms()));
    if is_operator(&c.agent) {
        return Err(format!("{what}, and only the human or their supervisor lifts that. Ask your human (state_tell to=human), or wait for it: state_claim with wait_s."));
    }
    let machine = |cwd: &str| edge_of(cwd).map(str::to_string);
    let home = |a: &str| s.agents.get(a).and_then(|a| machine(&a.cwd));
    // (a connected machine says in `cwd` that the call is from there)
    let here = ps(p, "cwd").and_then(machine).or_else(|| home(agent));
    if engine.remote && (here.is_none() || here != home(&c.agent)) {
        return Err(format!("{what}, on another machine, and only the human lifts that from here. Ask its holder (state_tell) or your human, or wait for it: state_claim with wait_s."));
    }
    Ok(())
}
