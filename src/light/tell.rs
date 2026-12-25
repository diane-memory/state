//! What two changes have to do with each other, in words: for an agent's news (`light.rs`) and for whoever
//! lands (`land.rs`).

use super::judge::{altered_by, How, Meeting, Verdict};
use crate::git::{git, short_sha};
use crate::replies::plural;
use crate::words::name;
use std::collections::BTreeSet;

/// A commit and the files it changed.
pub type Commit = (String, BTreeSet<String>);

/// So many commits are looked at one by one, the last ones.
const MOST: usize = 200;

/// "3 commits"
pub fn number(commits: &[Commit]) -> String {
    format!("{}{}", plural(commits.len().max(1), "commit"), if commits.len() < MOST { "" } else { " or more" })
}

/// The commits between the two, the last one first.
pub fn commits(root: &str, from: &str, to: &str) -> Vec<Commit> {
    let out = git(root, &["log", "--no-merges", "--no-renames", "--format=%x1e%H", "--name-only", "-z", "-n", &MOST.to_string(), &format!("{from}..{to}")]).unwrap_or_default();
    out.split('\u{1e}').filter_map(|rec| {
        let (sha, files) = rec.split_once('\0').unwrap_or((rec, ""));
        let sha = sha.trim();
        (!sha.is_empty()).then(|| (sha.to_string(), crate::git::names(files.trim_start_matches('\n')).collect()))
    }).collect()
}

/// Why the two have to be checked together; None: nothing says so. `commits`: what landed; `who`: what a
/// commit goes by, if there is a better name than its id.
pub fn concern(root: &str, verdict: &Verdict, commits: &[Commit], who: impl Fn(&str) -> Option<String>) -> Option<String> {
    Some(match verdict {
        Verdict::Clear => return None,
        Verdict::Meet(all) => {
            let shown: Vec<String> = all.iter().take(3).map(|m| meets(root, m, commits, &who)).collect();
            let more = if all.len() > shown.len() { format!(" (And {} more such.)", all.len() - shown.len()) } else { String::new() };
            format!("{}{more}", shown.join(" "))
        }
        Verdict::Unsure(Some((file, what, true))) => format!("Among it is {} ({what}), which can matter to any code.", name(file, 200)),
        Verdict::Unsure(Some((file, what, false))) => format!("Your branch changes {} ({what}), which can matter to what came.", name(file, 200)),
        Verdict::Unsure(None) => "State cannot tell what it has to do with your branch: it is too much, or data, or a language that State does not read.".into(),
    })
}

/// "cart changed grouper(); your columns() uses it."
fn meets(root: &str, m: &Meeting, commits: &[Commit], who: impl Fn(&str) -> Option<String>) -> String {
    let theirs = if m.how == How::IAltered { &m.user_file } else { &m.file };
    let touched = commits.iter().filter(|(_, files)| files.contains(theirs)).map(|(sha, _)| sha.as_str());
    let who = altered_by(root, touched, m, commits.len() < MOST).map(|sha| who(sha).unwrap_or_else(|| short_sha(sha).to_string()));
    let (what, user) = (name(&m.what, 100), if m.user.is_empty() { name(&m.user_file, 200) } else { name(&m.user, 100) });
    let by = |verb: &str| who.as_ref().map(|w| format!("{w} {verb}"));
    match m.how {
        How::TheyAltered if m.gone => format!("{} {what}; your {user} uses it.", by("removed").unwrap_or("It no longer has".into())),
        How::TheyAltered => format!("{} {what}; your {user} uses it.", by("changed").unwrap_or("It changes".into())),
        How::IAltered => format!("{user}{} uses {what}, which you {}.", who.map(|w| format!(" of {w}")).unwrap_or_default(), if m.gone { "removed" } else { "changed" }),
        How::Both => format!("{} {what}, and so did you.", by("changed").unwrap_or("It changes".into())),
        How::BothNew => format!("{} {what} in {}, and so did you.", by("added").unwrap_or("It adds".into()), name(&m.file, 200)),
    }
}
