//! Who hears of a change to a file's public API: the two decisions inside the reactor's
//! `ContractChanged` routing, as pure functions. `verified/guarantees/routing` proves their
//! contracts in Rattle from a copy of these bodies, and that which of an agent's links is picked as
//! the strongest never changes whether it is told; `routing_test.rs` checks the copy and tests the
//! routing as a whole against its exact statement.

/// Whether an agent whose current work involves the changed file itself, as `how`, is offered the
/// news: one who read it or plans to change it. One who edits or claims it is not.
pub fn offered_for_the_file(how: &str) -> bool {
    how == "read" || how == "plans to change"
}

/// Whether `recipient`, linked to a change by `author` through a file it works on as `how`
/// (`dep_is_res`: the changed file itself), is told: not the author, not told of this change yet,
/// a live session, and not one that edits the changed file in the very copy where it changed.
#[allow(clippy::too_many_arguments)]
pub fn tells(author: Option<&str>, recipient: &str, already: bool, live: bool, same_copy: bool, dep_is_res: bool, how: &str) -> bool {
    let theirs = match author {
        Some(author) => author == recipient,
        None => false,
    };
    !theirs && !already && live && !(same_copy && dep_is_res && how == "edits")
}
