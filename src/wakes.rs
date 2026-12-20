//! When an edge starts an agent's CLI. In a cloud workspace, the human or a supervisor asks for a
//! wake-up through the cloud (`agent.wake`, which only an operator's token may call), and the
//! cloud records a `wake` event in phase `requested`; the edge of the agent's machine reads it and
//! starts the CLI. `edge` gathers what it knows about each such event into an `Asked` and asks
//! `starts`. These functions, with `reactor::is_operator` and `push::on`, are proved in Rattle
//! (`verified/guarantees/waking`); `src/wakes_test.rs` checks that the copy there is this one,
//! character for character.

/// A wake-up an edge reads from the cloud's log, as the decision sees it.
#[derive(Clone, Copy)]
pub struct Asked<'a> {
    /// The event's phase.
    pub phase: &'a str,
    /// Who the event says asked for it.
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

/// Whether the edge whose paths start with `prefix` starts the agent's CLI for this event.
pub fn starts(w: &Asked, prefix: &str) -> bool {
    // only the request starts a CLI; the other phases report how a wake-up went
    if !same(w.phase, "requested") {
        return false;
    }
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
