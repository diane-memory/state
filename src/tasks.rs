//! Who may change a task: a claimed task is held by one agent at a time, and a task is done at
//! most once. `backlog`'s `task.update` gathers what State knows about the task and the caller into an
//! `Asked` and asks `allows`, in the same step that records the change, so two agents can't both
//! get one through. `task.claim` takes only a task nobody holds. These functions are proved in Rattle
//! (`verified/guarantees/tasks`); `src/tasks_test.rs` checks that the copy there is this one,
//! character for character.

/// A change to a task, as the decision sees it.
#[derive(Clone, Copy)]
pub struct Asked<'a> {
    /// The task's status now.
    pub status: &'a str,
    /// An agent holds it: it is claimed or blocked, and assigned.
    pub held: bool,
    /// The caller is that agent, or of its session family.
    pub mine: bool,
    /// The caller created the task, or is of its creator's session family.
    pub created: bool,
    /// The caller is the human or the supervisor.
    pub operator: bool,
    /// Every task it depends on is done.
    pub ready: bool,
    /// The status asked for, if it changes.
    pub to: Option<&'a str>,
    /// The change names who holds the task (someone, or nobody).
    pub names_holder: bool,
    /// Someone holds the task after the change.
    pub held_after: bool,
}

/// Whether two words are the same.
pub fn same(a: &str, b: &str) -> bool {
    a == b
}

/// Whether the change may be recorded.
pub fn allows(a: &Asked) -> bool {
    let changes = match a.to {
        Some(_) => true,
        None => a.names_holder,
    };
    // a done task stays done: it is done once, by whoever did it
    if same(a.status, "done") {
        return !changes;
    }
    // a task an agent holds changes hands, or ends, only by that agent, the one who created the
    // task, the human or the supervisor; anyone may add a note
    if a.held && !a.mine && !a.created && !a.operator && changes {
        return false;
    }
    match a.to {
        // a claimed task is held by someone, once the work it waits on is done
        Some(to) => {
            if same(to, "claimed") {
                return a.held_after && (a.ready || a.operator);
            }
            true
        }
        None => true,
    }
}
