//! Who may do what with a token: the decision inside `Cloud::authorize`, as pure functions of the
//! facts that it reads. No JSON, no engine, no locks: `cloud.rs` gathers the facts, calls `decide`
//! and applies its answer.
//!
//! `verified/guarantees/isolation` proves the theorems of `decide` in Rattle, from a copy of these
//! bodies; `access_test.rs` checks that the copy is verbatim and tests the theorems here.

/// Interventions need an operator (or admin) token.
pub const OPERATOR_ONLY: &[&str] = &["agent.control", "agent.wake", "lock.freeze", "attention.snooze", "decision.status", "token.create", "token.list", "token.revoke", "hook", "mcp.closed"];

/// Why a call is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// An agent token asked for a method that needs an operator.
    NeedsOperator,
    /// An agent token tried to act as the human or the supervisor.
    Reserved,
    /// The agent lives on a machine whose token is another one.
    OtherMachine,
    /// The agent belongs to another token.
    OtherToken,
    /// An operator tried to pause or wake someone else's agent: the target at this index.
    NotYours(usize),
    /// Only an admin makes admin tokens.
    AdminOnly,
    /// A token whose role is none of agent, operator and admin.
    UnknownRole,
}

/// What `decide` allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Refused(Refusal),
    /// An agent token, speaking as its agent. `bind`: no token had used that agent, so from now on
    /// it belongs to this one.
    Agent { bind: bool },
    /// An operator or an admin token.
    Operator,
}

/// Whether only operator and admin tokens may call `method`.
pub fn operator_only(method: &str) -> bool {
    OPERATOR_ONLY.contains(&method)
}

/// Whether a call must be checked against the owners of the agents it targets: in a shared
/// workspace an operator stops or wakes only their own agents; an admin, anyone's.
pub fn checks_owners(role: &str, method: &str) -> bool {
    role == "operator" && (method == "agent.control" || method == "agent.wake")
}

/// Whether an agent whose person is `theirs` is someone else's, for a token whose person is `mine`.
pub fn foreign(theirs: Option<&str>, mine: Option<&str>) -> bool {
    match (theirs, mine) {
        (Some(theirs), Some(mine)) => theirs != mine,
        (Some(_), None) => true,
        _ => false,
    }
}

/// The first of `owners`, the people of the agents that a call targets, that is someone else's.
pub fn first_foreign(owners: &[Option<&str>], mine: Option<&str>) -> Option<usize> {
    let mut i = 0;
    while i < owners.len() {
        if foreign(owners[i], mine) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// May the token `token` speak for an agent? An agent on an edge (`edge`, from its working
/// directory) belongs to that edge's token; any other agent belongs to the first token that used
/// it (`bound_to`). `Ok(true)`: none has, so it becomes this token's.
pub fn speaks_for(token: &str, edge: Option<&str>, bound_to: Option<&str>) -> Result<bool, Refusal> {
    if let Some(edge) = edge {
        return if edge == token { Ok(false) } else { Err(Refusal::OtherMachine) };
    }
    match bound_to {
        None => Ok(true),
        Some(owner) => {
            if owner == token {
                Ok(false)
            } else {
                Err(Refusal::OtherToken)
            }
        }
    }
}

/// The decision of `Cloud::authorize`, for a token with `role` and name `token` calling `method`.
/// For an agent token: whether the call's kind and the agent it speaks as are reserved for the
/// human or the supervisor, that agent's edge and the token it is bound to. For an operator's
/// pause or wake: the person behind the token (`mine`) and those of the targets. `admin_token`:
/// the call asks for a token with the role admin.
#[allow(clippy::too_many_arguments)]
pub fn decide(role: &str, token: &str, method: &str, kind_reserved: bool, agent_reserved: bool, edge: Option<&str>, bound_to: Option<&str>, mine: Option<&str>, target_owners: &[Option<&str>], admin_token: bool) -> Access {
    if role == "agent" {
        if operator_only(method) {
            return Access::Refused(Refusal::NeedsOperator);
        }
        if kind_reserved || agent_reserved {
            return Access::Refused(Refusal::Reserved);
        }
        return match speaks_for(token, edge, bound_to) {
            Ok(bind) => Access::Agent { bind },
            Err(refusal) => Access::Refused(refusal),
        };
    }
    if role != "operator" && role != "admin" {
        return Access::Refused(Refusal::UnknownRole);
    }
    if checks_owners(role, method) {
        if let Some(i) = first_foreign(target_owners, mine) {
            return Access::Refused(Refusal::NotYours(i));
        }
    }
    if method == "token.create" && role != "admin" && admin_token {
        return Access::Refused(Refusal::AdminOnly);
    }
    Access::Operator
}
