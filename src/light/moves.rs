//! What git did in a folder: what its reflog says of merges, pulls and rebases, however they were asked
//! for, and what a command line says of a push, which leaves no word there when it is refused.

use crate::git::git_dir;
use crate::shell::{base, commands_in, run};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// One line of a worktree's reflog.
#[derive(Clone, Debug, PartialEq)]
pub struct Move {
    pub from: String,
    pub to: String,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// a commit made here
    Commit,
    /// others' work came in: what it was called (`main`; empty: not said). `merge`: as a merge commit,
    /// whose second parent it is; otherwise HEAD went to it.
    Came { of: String, merge: bool },
    /// the steps of a rebase that put the branch's own commits on top again
    Again,
    /// the same with conflicts that somebody solved by hand
    ByHand { of: String },
    /// HEAD went somewhere else
    Else,
}

fn log(root: &str) -> Option<PathBuf> {
    Some(git_dir(root)?.join("logs/HEAD"))
}

/// How long the reflog is: another length says that HEAD moved.
pub fn length(root: &str) -> Option<u64> {
    Some(std::fs::metadata(log(root)?).ok()?.len())
}

/// The moves since the reflog was `at` bytes long, the first one first. None: it does not tell (it was
/// shortened, or they are as many as in a rebase of a thousand commits).
pub fn since(root: &str, at: u64) -> Option<Vec<Move>> {
    let read = || -> Option<String> {
        let mut f = std::fs::File::open(log(root)?).ok()?;
        // (git may have shortened it)
        let len = f.metadata().ok()?.len();
        if len < at || len - at > 256 * 1024 {
            return None;
        }
        f.seek(SeekFrom::Start(at)).ok()?;
        let mut text = Vec::new();
        f.read_to_end(&mut text).ok()?;
        Some(String::from_utf8_lossy(&text).into_owned())
    };
    Some(read()?.lines().filter_map(parse).collect())
}

/// The commits that were made on a branch, as its own reflog has them: no others that it began with, or that
/// came in by a merge.
pub fn made_on(root: &str, branch: &str) -> std::collections::HashSet<String> {
    let log = crate::git::git(root, &["log", "-g", "--format=%H%x09%gs", &format!("refs/heads/{branch}"), "--"]).unwrap_or_default();
    let made = |l: &str| l.split_once('\t').filter(|(_, said)| matches!(what(said), What::Commit | What::ByHand { .. } | What::Again | What::Came { merge: true, .. })).map(|(sha, _)| sha.to_string());
    log.lines().filter_map(made).collect()
}

fn parse(line: &str) -> Option<Move> {
    let (head, said) = line.split_once('\t').unwrap_or((line, ""));
    let mut ids = head.split(' ');
    let (from, to) = (ids.next()?.to_string(), ids.next()?.to_string());
    Some(Move { from, to, what: what(said) })
}

/// `pull --rebase origin main (start): checkout 1a2b…`, `merge main: Merge made by the 'ort' strategy.`
fn what(said: &str) -> What {
    let (verb, rest) = said.split_once(": ").unwrap_or((said, ""));
    let mut words = verb.split(' ');
    let first = words.next().unwrap_or("");
    let named = |t: &str| t.split('\'').nth(1).unwrap_or("").to_string();
    match first {
        "commit" if verb.contains("(merge)") => What::ByHand { of: if rest.starts_with("Merge ") { named(rest) } else { String::new() } },
        "commit" | "revert" | "cherry-pick" | "am" => What::Commit,
        "merge" | "pull" if rest.starts_with("Fast-forward") || rest.starts_with("Merge made by") => {
            let of = if first == "merge" { words.next().unwrap_or("").to_string() } else { String::new() };
            What::Came { of, merge: rest.starts_with("Merge") }
        }
        "rebase" | "pull" if verb.ends_with("(start)") => {
            let to = rest.strip_prefix("checkout ").unwrap_or("");
            // (a commit's id is no name)
            let id = to.len() >= 40 && to.bytes().all(|b| b.is_ascii_hexdigit());
            What::Came { of: if id || first == "pull" { String::new() } else { to.to_string() }, merge: false }
        }
        "rebase" | "pull" if verb.contains("(continue)") => What::ByHand { of: String::new() },
        "rebase" | "pull" if ["(pick)", "(finish)", "(reword)"].iter().any(|w| verb.contains(w)) => What::Again,
        _ => What::Else,
    }
}

/// Where a command pushes to: a branch of this repository (`git push . HEAD:main`) or of a remote.
#[derive(Clone, Debug, PartialEq)]
pub struct Push {
    pub dir: PathBuf,
    /// the name others know it by
    pub branch: String,
    /// the ref that says here where it is
    pub at: String,
}

/// The verbs that move HEAD, or bring something in.
const MOVES: &[&str] = &["commit", "merge", "pull", "rebase", "cherry-pick", "revert", "am"];

/// A step's git commands as they stand in its line.
#[derive(Debug, Default)]
pub struct Line {
    pub pushes: Vec<Push>,
    /// the verbs that move HEAD: those in front of the check (all, when there is none) and those after
    /// the check, each with the folder it works in
    pub before: Vec<(PathBuf, String)>,
    pub after: Vec<(PathBuf, String)>,
    /// `state land` is in it
    pub lands: bool,
}

/// `is_check`: whether a command tests or builds the code.
pub fn line(text: &str, cwd: &str, is_check: impl Fn(&crate::shell::Command) -> bool) -> Line {
    let mut out = Line::default();
    let mut checked = false;
    for (dir, c) in commands_in(text, cwd) {
        if is_check(&c) {
            checked = true;
            continue;
        }
        if is_land(&c.words) {
            out.lands = true;
            continue;
        }
        let Some((dir, verb, args)) = verb(&dir, run(&c.words)) else { continue };
        if verb == "push" {
            out.pushes.extend(push(dir, &args));
        } else if MOVES.contains(&verb) {
            if checked { &mut out.after } else { &mut out.before }.push((dir, verb.to_string()));
        }
    }
    out
}

/// `state land`, also by its path.
fn is_land(words: &[String]) -> bool {
    matches!(run(words), [program, verb, ..] if base(program) == "state" && verb == "land")
}

/// Whether a command line runs `state land`.
pub fn lands(text: &str) -> bool {
    text.contains("land") && commands_in(text, "/").iter().any(|(_, c)| is_land(&c.words))
}

/// The folder, the verb and the arguments of a git command.
fn verb<'a>(dir: &Path, words: &'a [String]) -> Option<(PathBuf, &'a str, Vec<&'a str>)> {
    let mut words = words.iter().map(String::as_str);
    if base(words.next()?) != "git" {
        return None;
    }
    let mut dir = dir.to_path_buf();
    while let Some(w) = words.next() {
        match w {
            "-C" => dir.push(words.next()?),
            "-c" | "--git-dir" | "--work-tree" => drop(words.next()),
            w if w.starts_with('-') => {}
            w => return Some((dir, w, words.collect())),
        }
    }
    None
}

fn push(dir: PathBuf, args: &[&str]) -> Option<Push> {
    let mut named = Vec::new();
    let mut args = args.iter();
    while let Some(a) = args.next() {
        match *a {
            "-o" | "--push-option" | "--repo" | "--receive-pack" | "--exec" => drop(args.next()),
            "--tags" | "--delete" | "-d" | "--mirror" | "--all" | "--dry-run" | "-n" => return None,
            a if a.starts_with('-') => {}
            a => named.push(a),
        }
    }
    let remote = named.first().copied().unwrap_or("");
    // (`HEAD:main`, `+a:b`, `main`; of several the first)
    let to = named.get(1).map(|r| r.trim_start_matches('+')).map(|r| r.rsplit(':').next().unwrap_or(r)).unwrap_or("");
    let branch = to.strip_prefix("refs/heads/").unwrap_or(to);
    if [remote, branch].iter().any(|w| w.contains(['$', '*', '`'])) {
        return None;
    }
    let at = match (remote, branch) {
        (_, "" | "HEAD") => "@{push}".to_string(),
        (".", b) => format!("refs/heads/{b}"),
        // (a path or an address: nothing here says where it is)
        (r, _) if r.contains(['/', ':']) => return None,
        (r, b) => format!("refs/remotes/{r}/{b}"),
    };
    Some(Push { dir, branch: if branch == "HEAD" { "" } else { branch }.to_string(), at })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reflog_says_what_came_in() {
        let came = |of: &str, merge: bool| What::Came { of: of.into(), merge };
        for (said, is) in [
            ("merge main: Merge made by the 'ort' strategy.", came("main", true)),
            ("merge origin/main: Fast-forward", came("origin/main", false)),
            ("pull origin main: Merge made by the 'recursive' strategy.", came("", true)),
            ("pull: Fast-forward", came("", false)),
            ("rebase (start): checkout main", came("main", false)),
            ("pull --rebase (start): checkout 4aeb433aeb433aeb433aeb433aeb433aeb433aeb", came("", false)),
            ("rebase (pick): Add clip()", What::Again),
            ("rebase (finish): returning to refs/heads/a", What::Again),
            ("rebase (continue): Add clip()", What::ByHand { of: "".into() }),
            ("commit (merge): Merge branch 'main' into a", What::ByHand { of: "main".into() }),
            ("commit: merge the lists", What::Commit),
            ("commit (amend): x", What::Commit),
            ("checkout: moving from a to b", What::Else),
            ("reset: moving to HEAD~1", What::Else),
        ] {
            assert_eq!(what(said), is, "{said}");
        }
    }

    #[test]
    fn a_line_says_where_it_pushes() {
        let of = |t: &str| line(t, "/w", |_| false).pushes.into_iter().map(|p| (p.dir.to_string_lossy().to_string(), p.branch, p.at)).collect::<Vec<_>>();
        let one = |d: &str, b: &str, a: &str| vec![(d.to_string(), b.to_string(), a.to_string())];
        assert_eq!(of("git push . HEAD:main 2>&1 | tail -3"), one("/w", "main", "refs/heads/main"));
        assert_eq!(of("for i in 1 2 3; do git merge main && pytest -q && git push . HEAD:main && break; done"), one("/w", "main", "refs/heads/main"));
        assert_eq!(of("cd ../b && if git -C sub push -q origin +a:refs/heads/main; then echo ok; fi"), one("/w/../b/sub", "main", "refs/remotes/origin/main"));
        assert_eq!(of("git push"), one("/w", "", "@{push}"));
        assert_eq!(of("git push -u origin HEAD"), one("/w", "", "@{push}"));
        for t in ["git push origin $B", "git push --tags", "git push git@x.com:a/b main", "git log --grep push", "echo git push"] {
            assert!(of(t).is_empty(), "{t}: {:?}", of(t));
        }
    }

    #[test]
    fn a_line_says_what_ran_before_and_after_its_check() {
        let of = |t: &str| -> [String; 2] {
            let l = line(t, "/w", |c| c.program() == "pytest");
            [l.before, l.after].map(|all| all.into_iter().map(|(_, v)| v).collect::<Vec<_>>().join(" "))
        };
        assert_eq!(of("git merge main; pytest -q; git push . HEAD:main"), ["merge", ""]);
        assert_eq!(of("pytest -q && git commit -qam x && git merge main && git push . HEAD:main"), ["", "commit merge"]);
    }
}
