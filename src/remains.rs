//! What a finished session left in a file: its change is still only in its own copy, and nobody is
//! there to ask. Whoever is about to change the same file hears of it once, with where it lies, or
//! would do the work again and leave the two to collide in a merge. Whether the author still works
//! does not matter to the change; whether it was merged does.

use crate::api_news::git_show;
use crate::engine::short;
use crate::index::path_of;
use crate::model::{Body, Ms, State, Worktree};
use crate::overlap::{carries, changed_since, committed, folder, one_folder, says_it_changes, unsettled};
use crate::reactor::{live, notify};
use crate::shell::safe;
use crate::words::name;

/// How long the trace of a finished session counts: a branch nobody came back to for longer is
/// history, and told of in the attention list.
const FRESH: Ms = 24 * 3600 * 1000;

/// `me` plans to change `res` or just did: the changes of finished sessions to it that are in no
/// copy but their own.
pub fn left_in(s: &State, now: Ms, me: &str, res: &str, out: &mut Vec<Body>) {
    let left: Vec<&String> = s.touches.get(res).into_iter().flatten().filter(|(o, t)| t.last_write >= now - FRESH && !live(s, o) && lies(s, now, me, o, res)).map(|(o, _)| o).collect();
    for o in left {
        tell(s, now, me, o, res, out);
    }
}

/// The session of `o` is over: those who said that they will change what it leaves changed, and do
/// not know yet that it did.
pub fn on_leaving(s: &State, now: Ms, o: &str, out: &mut Vec<Body>) {
    for (res, _) in changed_since(s, o, now - FRESH) {
        let knows = |a: &str| s.open_conflict_by_key(&format!("overlap:{res}")).is_some_and(|c| c.agents.iter().any(|x| x == a));
        let plans = s.agents.values().filter(|a| a.status != "ended" && a.id != o && says_it_changes(a, res));
        for me in plans.filter(|a| !knows(&a.id) && lies(s, now, &a.id, o, res)) {
            tell(s, now, &me.id, o, res, out);
        }
    }
}

/// The change of `o` to the file is still open, in another copy than the one `me` works in, and not
/// what `me` has already.
fn lies(s: &State, now: Ms, me: &str, o: &str, res: &str) -> bool {
    let version = |a: &str| s.files.get(res)?.get(folder(s, a, res)?).map(|f| &f.hash);
    let same_text = version(me).is_some() && version(me) == version(o);
    let there = folder(s, o, res).and_then(|w| s.worktrees.get(w)).is_some_and(|w| unsettled(s, o, res, now) || committed(s, &w.path, path_of(res)) > 0 || !knows_the_commits(s, w));
    there && !s.same_family(me, o) && !one_folder(s, me, o, res) && !same_text && carries(s, o, res, now, false)
}

/// Whether State has seen every commit that the copy is ahead by. Then a file that none of them names
/// was not committed there: the edit was taken back. (Those made before State first looked into the
/// folder it was not told of.)
fn knows_the_commits(s: &State, w: &Worktree) -> bool {
    s.commits.iter().filter(|c| c.worktree == w.path).count() >= w.ahead.max(w.unpushed) as usize
}

fn tell(s: &State, now: Ms, me: &str, o: &str, res: &str, out: &mut Vec<Body>) {
    let key = format!("left:{me}:{o}:{res}");
    if s.notifications.values().any(|n| n.key == key) {
        return;
    }
    let Some(theirs) = folder(s, o, res).and_then(|w| s.worktrees.get(w)) else { return };
    let mine = folder(s, me, res).and_then(|w| s.worktrees.get(w));
    let uncommitted = unsettled(s, o, res, now);
    let open = if uncommitted { "not committed".into() } else { format!("on {} and not merged", name(&theirs.branch, 100)) };
    let text = format!("{} changed {} and has finished. That change is {open}{}", s.agent_label(o), short(res), where_it_lies(theirs, mine, path_of(res), uncommitted));
    out.push(notify(me, "left", "warn", text, vec![res.to_string()], key));
}

/// Where the copy is, and the command that shows the change, as an agent on that machine can run it.
fn where_it_lies(w: &Worktree, mine: Option<&Worktree>, rel: &str, uncommitted: bool) -> String {
    let (machine, dir) = place(&w.path);
    if mine.is_some_and(|m| place(&m.path).0 != machine) {
        return format!("; its copy is on {}. Build on it if you can get it, or say in your answer that the two must be merged.", name(machine, 100));
    }
    let see = how_to_see(w, mine, rel, uncommitted).map(|c| format!(" See it: {c}.")).unwrap_or_default();
    format!("; its copy is {}.{see} Build on it, or the two may collide when they are merged.", name(dir, 300))
}

/// The command that shows the file as the copy `w` has it (its change, when `uncommitted`), for whoever
/// works in `mine`; None: the copy is on another machine, or a name in it is not safe in a shell.
pub(crate) fn how_to_see(w: &Worktree, mine: Option<&Worktree>, rel: &str, uncommitted: bool) -> Option<String> {
    let (machine, dir) = place(&w.path);
    if !uncommitted && !w.detached() && mine.is_some_and(|m| m.one_store(w)) {
        return Some(git_show(&w.branch, rel));
    }
    if mine.is_some_and(|m| place(&m.path).0 != machine) {
        return None;
    }
    let what = if uncommitted { format!("diff HEAD -- {}", safe(rel)?) } else { format!("show {}", safe(&format!("HEAD:{rel}"))?) };
    Some(format!("`git -C {} {what}`", safe(dir)?))
}

/// Where a commit in the copy `w` is, in words.
pub(crate) fn on(w: &Worktree) -> String {
    if w.detached() { format!("in {} (on no branch)", name(&w.name, 100)) } else { format!("on {}", name(&w.branch, 100)) }
}

/// The machine a path is on, "" in a workspace of one, and the path as it is there.
fn place(path: &str) -> (&str, &str) {
    path.split_once(":/").map_or(("", path), |(m, p)| (m, &path[path.len() - p.len() - 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_is_for_the_machine_the_reader_is_on() {
        let copy = |path: &str, store: &str| -> Worktree { serde_json::from_value(serde_json::json!({"path": path, "repo": "r", "name": "n", "branch": "ana/fix", "head": "h", "subject": "", "dirty": [], "updated": 0, "store": store})).unwrap() };
        let (here, there) = (copy("laptop:/w/b", "1"), copy("laptop:/w/a b", "2"));
        let said = where_it_lies(&there, Some(&here), "src/x.js", true);
        assert!(said.contains("`git -C '/w/a b' diff HEAD -- src/x.js`"), "{said}");
        assert!(where_it_lies(&there, Some(&here), "src/x.js", false).contains("`git -C '/w/a b' show HEAD:src/x.js`"));
        let far = where_it_lies(&copy("desk:/w/c", "3"), Some(&here), "src/x.js", true);
        assert!(far.contains("on desk") && !far.contains("git -C"), "{far}");
        // a name that a shell would read as more than a name gives no command
        assert!(!where_it_lies(&copy("/w/`id`", "4"), Some(&copy("/w/b", "1")), "src/x.js", true).contains("git -C"));
    }
}
