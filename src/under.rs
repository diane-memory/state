//! Files that git replaced under a session: another session (or a person) in the same folder merged,
//! pulled or checked out something, and what this one read or builds on is another version now.
//! Whoever made the change was reported where it was made; here the news is that it has arrived.

use crate::api_diff::summarize_diff;
use crate::engine::{short, OVERLAP_WINDOW};
use crate::model::*;
use crate::reactor::{agents_on, notify};
use std::collections::BTreeMap;

/// A file with another API than before the move.
pub struct Replaced {
    pub resource: String,
    pub removed: Vec<String>,
    pub added: Vec<String>,
    /// the files that built on it
    pub users: Vec<String>,
}

/// One note for each other session at work in the folder `place` that is linked to such a file. `by`
/// is who moved it, if that is known, and `verb` the git command.
pub fn news(s: &State, place: &str, by: Option<&str>, verb: &str, files: &[Replaced]) -> Vec<Body> {
    let now = now_ms();
    // agent -> (it has to act, what changed and its link to it, the files)
    let mut told: BTreeMap<String, (bool, Vec<String>, Vec<String>)> = BTreeMap::new();
    for f in files {
        // the strongest link of each agent: a file it edits before one it only read
        let mut links: BTreeMap<String, (bool, String)> = BTreeMap::new();
        for (dep, own) in std::iter::once((&f.resource, true)).chain(f.users.iter().map(|u| (u, false))) {
            for (a, how) in agents_on(s, dep, now - OVERLAP_WINDOW, now) {
                let here = s.agents.get(&a).map(|x| x.worktree.as_deref() == Some(place)).unwrap_or(false);
                if !here || by.map(|b| s.same_family(b, &a)).unwrap_or(false) {
                    continue;
                }
                let link = match (own, how) {
                    (true, "read") => (true, "you read the version before it, re-read it".to_string()),
                    (true, _) => (true, "you work on this file".to_string()),
                    (false, "read") => (false, format!("{}, which you read, uses it", short(dep))),
                    (false, _) => (true, format!("your {} uses it, update it to match", short(dep))),
                };
                if links.get(&a).map(|(act, _)| !act && link.0).unwrap_or(true) {
                    links.insert(a, link);
                }
            }
        }
        for (a, (act, link)) in links {
            let t = told.entry(a).or_default();
            t.0 |= act;
            t.1.push(format!("{}: {} ({link})", short(&f.resource), crate::reactor::clip(&summarize_diff(&f.removed, &f.added), 200)));
            t.2.push(f.resource.clone());
        }
    }
    let who = by.map(|b| s.agent_label(b)).unwrap_or("Someone".into());
    told.into_iter()
        .map(|(a, (act, lines, refs))| {
            let more = if lines.len() > 3 { format!("; and {} more files you are linked to", lines.len() - 3) } else { String::new() };
            let text = format!("{who} ran git {verb} in the folder you share, and files changed under you. {}{more}.", lines.iter().take(3).cloned().collect::<Vec<_>>().join("; "));
            let key = format!("replaced:{place}:{}", refs.join(" "));
            notify(&a, "replaced", if act { "high" } else { "warn" }, text, refs, key)
        })
        .collect()
}
