//! Who is told of a deadlock. When a session is refused a lock, the reactor gathers the recent waits
//! between session families (each waits for a lock another holds) and asks `told` of each family
//! in them: told are exactly those stuck in a cycle with the new wait, the session that waits and
//! the one it waits for among them. These functions are proved in Rattle
//! (`verified/guarantees/deadlocks`); `src/deadlock_test.rs` checks that the copy there is this
//! one, character for character.

/// One session family waiting for a lock another holds.
#[derive(Clone, Copy)]
pub struct Wait<'a> {
    /// The family that waits.
    pub waiter: &'a str,
    /// The family whose lock it waits for.
    pub holder: &'a str,
}

/// Whether two names are the same.
pub fn same(a: &str, b: &str) -> bool {
    a == b
}

/// Whether one of the waits `marked` says of ends at `family`: its holder is `family`.
pub fn ends_at(waits: &[Wait], marked: &[bool], family: &str) -> bool {
    let mut j = 0;
    while j < waits.len() {
        if marked[j] && same(waits[j].holder, family) {
            return true;
        }
        j += 1;
    }
    false
}

/// The waits that a chain of at most `steps` waits starting at `from` can end with: `marks[i]`
/// says it of `waits[i]`. Each round lengthens the chains by one wait.
pub fn marks(waits: &[Wait], from: &str, steps: usize) -> Vec<bool> {
    let mut marked: Vec<bool> = Vec::new();
    let mut k = 0;
    while k < waits.len() {
        marked.push(false);
        k += 1;
    }
    let mut round = 0;
    while round < steps {
        let mut next: Vec<bool> = Vec::new();
        let mut i = 0;
        while i < waits.len() {
            next.push(same(waits[i].waiter, from) || ends_at(waits, &marked, waits[i].waiter));
            i += 1;
        }
        marked = next;
        round += 1;
    }
    marked
}

/// Whether `from` waits for `to`, through a chain of at most `steps` waits: none if they are the
/// same family.
pub fn waits_on(waits: &[Wait], from: &str, to: &str, steps: usize) -> bool {
    same(from, to) || ends_at(waits, &marks(waits, from, steps), to)
}

/// Whether `who` is told of the deadlock that `blocked`'s new wait for `holder` closes: `holder`
/// waits for `who`, and `who` waits for `blocked`, so all three are in one cycle of waits.
pub fn told(waits: &[Wait], blocked: &str, holder: &str, who: &str) -> bool {
    waits_on(waits, holder, who, waits.len()) && waits_on(waits, who, blocked, waits.len())
}
