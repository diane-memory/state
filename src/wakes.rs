//! When State starts an agent's CLI. Only the human, a person ("human <name>") or a supervisor may
//! ask for it, and the types say so: a wake-up asked of an agent's machine is its own event,
//! `wake_requested`, carrying a `Request` whose `by` is an `Operator`; and `wake::wake`, which
//! starts a CLI, takes an `Operator`. An `Operator` is made only by `Operator::check`, which asks
//! `reactor::is_operator`, whether State builds one or reads one from a log. In a cloud workspace,
//! the edge of the agent's machine reads the request from the log and asks `starts` whether to
//! start the CLI. `starts`, with `reactor::is_operator` and `push::on`, is proved in Rattle
//! (`verified/guarantees/waking`); `src/wakes_test.rs` checks that the copy there is this one,
//! character for character.

/// The human, a person ("human <name>") or a supervisor: the only ones who may wake an agent.
/// Made only by `check`, also when an event is read.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(transparent)]
pub struct Operator(String);

impl Operator {
    /// `id` as an operator, if it is one.
    pub fn check(id: &str) -> Option<Operator> {
        if crate::reactor::is_operator(id) {
            Some(Operator(id.to_string()))
        } else {
            None
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> serde::Deserialize<'de> for Operator {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let id = String::deserialize(d)?;
        Operator::check(&id).ok_or_else(|| serde::de::Error::custom(format!("{id} may not ask for a wake-up")))
    }
}

/// A wake-up asked of an agent's machine (the event `wake_requested`): by an operator, by type.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Request {
    pub agent: String,
    pub by: Operator,
    pub text: String,
}

/// A wake-up request an edge reads from the cloud's log, as the decision sees it.
#[derive(Clone, Copy)]
pub struct Asked<'a> {
    /// Who the request says asked for it.
    pub by: &'a str,
    /// Who sent the event, as the cloud recorded it from the token used.
    pub actor: &'a str,
    /// Where State has the agent working (its working directory); None if State doesn't know it.
    pub home: Option<&'a str>,
}

/// Whether two names are the same.
pub fn same(a: &str, b: &str) -> bool {
    a == b
}

/// Whether the edge whose paths start with `prefix` starts the agent's CLI for this request.
pub fn starts(w: &Asked, prefix: &str) -> bool {
    // asked by the human or a supervisor, who also sent it
    if !crate::reactor::is_operator(w.by) || !same(w.actor, w.by) {
        return false;
    }
    // for an agent of this machine
    match w.home {
        Some(home) => crate::push::on(prefix, home),
        None => false,
    }
}
