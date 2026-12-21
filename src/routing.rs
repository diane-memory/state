//! Who hears of a change to a file's public API, as pure functions the reactor runs: how an
//! agent's current work links it to a file (`holds`, `plans`, `link`, which `reactor::agents_on`
//! asks for every agent on a file), whether its links reach the change (`reaches`), and whether it
//! is told (`offered_for_the_file`, `tells`). `verified/guarantees/routing` proves their contracts
//! in Rattle from a copy of these bodies, and that which of an agent's links is picked as the
//! strongest never changes whether it is told; `routing_test.rs` checks the copy and tests the
//! routing as a whole against its exact statement.

use crate::model::{claim_covers, patterns_overlap};

/// Whether an agent whose current work involves the changed file itself, as `how`, is offered the
/// news: every link (a read, a plan, a claim, an edit) except an edit in the very copy where the
/// file changed (`same_copy`), whose editor has the new version in front of it.
pub fn offered_for_the_file(how: &str, same_copy: bool) -> bool {
    !(same_copy && how == "edits")
}

/// Whether `recipient`, linked to a change by `author` through a file it works on as `how`
/// (`dep_is_res`: the changed file itself), is told: not the author's, not told of this change yet,
/// a live session, and not one that edits the changed file in the very copy where it changed.
/// `author` and `recipient` are session families (`State::family_key`): a session and its
/// subagents are one author.
#[allow(clippy::too_many_arguments)]
pub fn tells(author: Option<&str>, recipient: &str, already: bool, live: bool, same_copy: bool, dep_is_res: bool, how: &str) -> bool {
    let theirs = match author {
        Some(author) => author == recipient,
        None => false,
    };
    !theirs && !already && live && !(same_copy && dep_is_res && how == "edits")
}

/// A claim in the lock table, as the routing sees it: who holds it, what it covers, and until when.
#[derive(Clone, Copy)]
pub struct Claimed<'a> {
    pub holder: &'a str,
    pub resource: &'a str,
    pub expires: i64,
}

/// Whether one of the `claims` in the table is `agent`'s, lives at `now` and covers `res`.
pub fn holds(claims: &[Claimed], agent: &str, res: &str, now: i64) -> bool {
    let mut i = 0;
    while i < claims.len() {
        if claims[i].holder == agent && claims[i].expires > now && claim_covers(claims[i].resource, res) {
            return true;
        }
        i += 1;
    }
    false
}

/// Whether one of the files an agent said it is about to change (`plan`) overlaps `res`.
pub fn plans(plan: &[&str], res: &str) -> bool {
    let mut i = 0;
    while i < plan.len() {
        if patterns_overlap(plan[i], res) {
            return true;
        }
        i += 1;
    }
    false
}

/// How an agent's current work links it to a file, the strongest link first: a live claim on it
/// (`claimed`), an edit or a read of it since `since`, a stated plan to change it while its session
/// is active; "" for none.
pub fn link(claimed: bool, last_write: i64, last_read: i64, since: i64, active: bool, planned: bool) -> &'static str {
    if claimed {
        "claims"
    } else if last_write >= since {
        "edits"
    } else if last_read >= since {
        "read"
    } else if active && planned {
        "plans to change"
    } else {
        ""
    }
}

/// Whether an agent is linked to a change of a file: some file that depends on it links the agent
/// (`dep_links`, one per dependent, "" for none), or the file itself does (`file_link`) and the
/// agent is offered the news through it.
#[allow(clippy::comparison_to_empty)]
pub fn reaches(dep_links: &[&str], file_link: &str, same_copy: bool) -> bool {
    let mut i = 0;
    while i < dep_links.len() {
        if dep_links[i] != "" {
            return true;
        }
        i += 1;
    }
    file_link != "" && offered_for_the_file(file_link, same_copy)
}
