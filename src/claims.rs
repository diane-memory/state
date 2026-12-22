//! Taking and giving back claims: `claim.*`. What keeps whom out is decided in `locktable` (proved);
//! here is what a claim is asked with, what it is refused with, and what follows from it.

use crate::callers::{caller, session_agent};
use crate::engine::{bare, Engine};
use crate::model::*;
use crate::reactor::is_operator;
use crate::rpc::{list, pending_text, ps, res_list, R};
use serde_json::{json, Value};
use std::sync::Arc;

pub fn acquire(engine: &Arc<Engine>, p: &Value) -> R {
    // a lock is the session's, whichever of its subagents takes it: it outlives that one
    let asker = caller(engine, p)?;
    let agent = session_agent(engine, &asker);
    // a claim holds for an operator or a live session (spec LOCK-11): one for an id no session
    // registered would keep the others out of nothing, since the edit check ignores it. A caller
    // met in this call (`kind` and `cwd`) counts: its registration goes in with the claim
    let live = engine.read(|s| s.agents.get(&agent).map(|a| a.status != "ended").unwrap_or(false)) || engine.staged_place(&agent).is_some();
    if !is_operator(&agent) && !live {
        return Err(format!("unknown agent {agent}: no live session registered it, so its claims would hold nothing. Claim as a session State knows: its hooks or MCP server, or `kind` with your working directory as `cwd` (not `agent`)."));
    }
    let resources = res_list(engine, &agent, p, "resources");
    if resources.is_empty() {
        return Err("missing 'resources'".into());
    }
    let mode = ps(p, "mode").unwrap_or("exclusive").to_string();
    if mode != "exclusive" && mode != "shared" {
        return Err("mode must be exclusive|shared".into());
    }
    // an agent's lock is a lease renewed by its own activity; a human's freeze runs its time
    let operator = is_operator(&agent);
    let ttl = p.get("ttl_s").and_then(|v| v.as_i64()).unwrap_or(if operator { 4 * 3600 } else { crate::engine::lease_ms() / 1000 }).clamp(30, 24 * 3600);
    let force = p.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
    let reason = ps(p, "reason").unwrap_or("").to_string();
    // all-or-nothing: check and append under the writer lock
    let mut denied = Vec::new();
    let mut waits = Vec::new();
    let result = engine.commit_if(&agent, |s| bodies(s, &agent, &resources, &mode, ttl, operator, force, &reason, now_ms(), &mut denied, &mut waits))?;
    if !denied.is_empty() {
        // remember who waits: they hear when it frees, and a cycle of waits is reported (once,
        // not on every retry of a waiting claim)
        if p.get("retry").is_none() {
            // (the subagent that asked waits, not its session: it is the one that was promised news)
            for w in &mut waits {
                if let Body::ClaimBlocked { agent, .. } = w {
                    *agent = asker.clone();
                }
            }
            let _ = engine.commit(&asker, None, waits);
        }
        return Ok(json!({"granted": false, "denied": denied, "next": "Work on something else meanwhile: you will be told when it frees. If there is nothing else to do, call state_claim again with wait_s (up to 600) to wait for it. If you cannot proceed without it, ask its holder with state_tell, or tell your human."}));
    }
    let ids: Vec<String> = result.iter().filter_map(|e| if let Body::ClaimAcquired { claim } = &e.body { Some(claim.id.clone()) } else { None }).collect();
    let code: Vec<&String> = resources.iter().filter(|r| !serial(r)).collect();
    let mut out = json!({"granted": true, "claims": ids, "expires_in_s": ttl, "lease": !operator, "notes": pending_text(engine, &agent), "about": crate::knowledge::about(engine, &asker, &resources)});
    if !code.is_empty() && !operator {
        out["advisory"] = json!(code.iter().map(|r| bare(r)).collect::<Vec<_>>());
        out["note"] = json!("These are code files git merges line by line: your claim tells the others you work there, and it does not stop them or you. You do not need a lock to edit code: pull (git pull --rebase) before you push. Locks keep others out only of what git cannot merge, such as migrations, lockfiles and generated files.");
    }
    Ok(out)
}

/// The events of a claim by `agent` on `resources` at `now`, all or nothing: none if a claim that
/// another session holds keeps any of them out (`locktable::blocks`), unless `force`. Each refusal
/// goes to `denied`, and the claim it waits for to `waits`.
#[allow(clippy::too_many_arguments)]
pub fn bodies(s: &State, agent: &str, resources: &[String], mode: &str, ttl: i64, operator: bool, force: bool, reason: &str, now: Ms, denied: &mut Vec<Value>, waits: &mut Vec<Body>) -> Vec<Body> {
    let mut bodies = Vec::new();
    // the table as the check sees it: each claim with its holder's family; the agent's own
    // subagents (and its parent) share its locks; on code git merges, a lock tells the others who
    // works there and stops nobody
    let families = s.claims.families(|a| s.family_key(a));
    let table: Vec<crate::locktable::Held> = families.iter().map(|(c, f)| crate::locktable::held(c, f)).collect();
    let mine = s.family_key(agent);
    for r in resources {
        let claim = crate::locktable::Held { family: &mine, resource: lock_key(r), mode, serial: serial(r), operator, expires: now + ttl * 1000 };
        // the decision is `admits`; who keeps it out is only for the answer
        if !crate::locktable::admits(&table, &claim, now) && !force {
            let blockers = families.iter().zip(&table).filter(|(_, held)| crate::locktable::keeps_out(held, &claim, now)).map(|((c, _), _)| *c);
            for b in blockers {
                let mins = ((b.expires - now) / 60_000).max(1);
                denied.push(json!({"resource": r, "held_by": s.agent_label(&b.agent), "claim": b.id, "mode": b.mode, "reason": b.reason, "expires_in_min": mins, "renewed_while_active": b.lease_ms > 0}));
                waits.push(Body::ClaimBlocked { agent: agent.to_string(), claim: b.id.clone(), resource: r.clone() });
            }
            continue;
        }
        // refresh my own claim on the same resource instead of stacking
        for c in s.claims.values() {
            if c.agent == agent && c.resource == *r {
                bodies.push(Body::ClaimReleased { id: c.id.clone(), by: agent.to_string(), reason: "renewed".into(), resource: c.resource.clone() });
            }
        }
        let lease_ms = if operator { 0 } else { ttl * 1000 };
        bodies.push(Body::ClaimAcquired { claim: Claim { id: String::new(), agent: agent.to_string(), resource: r.clone(), mode: mode.to_string(), reason: reason.to_string(), created: now, expires: now + ttl * 1000, lease_ms, waiters: Default::default() } });
    }
    if !denied.is_empty() {
        return Vec::new();
    }
    bodies
}

pub fn release(engine: &Arc<Engine>, p: &Value) -> R {
    let agent = session_agent(engine, &caller(engine, p)?);
    let ids = list(p, "ids");
    let resources = res_list(engine, &agent, p, "resources");
    let all = ids.is_empty() && resources.is_empty();
    // a human (dashboard) or an operator acting through its own agent may release anyone's claims
    let human = ps(p, "by").is_some() || p.get("others").and_then(|v| v.as_bool()).unwrap_or(false);
    if human && ps(p, "by").is_none() && ps(p, "reason").is_none() {
        return Err("releasing another agent's lock needs a 'reason'".into());
    }
    let bodies: Vec<Body> = engine.read(|s| {
        s.claims
            .values()
            .filter(|c| (human || s.same_family(&c.agent, &agent)) && (all || ids.contains(&c.id) || resources.iter().any(|r| lock_key(r) == lock_key(&c.resource))))
            .filter(|_| !(human && all && ps(p, "by").is_none())) // operators must name what to release
            .map(|c| Body::ClaimReleased { id: c.id.clone(), by: ps(p, "by").unwrap_or(&agent).to_string(), reason: ps(p, "reason").unwrap_or("released").to_string(), resource: c.resource.clone() })
            .collect()
    });
    let n = bodies.len();
    engine.commit(&agent, None, bodies)?;
    Ok(json!({"released": n}))
}
