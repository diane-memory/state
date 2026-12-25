//! Whose work a change on disk is. Hooks say when a session's tool call starts and ends, a file and
//! a commit say when they were made: what was made while one session's command ran, in the folder it
//! runs in, is that session's work. In memory only: it matters for the seconds between the change
//! and the scan that finds it.

use crate::model::Ms;
use std::collections::{HashMap, VecDeque};

/// A tool call that can change files.
struct Step {
    agent: String,
    id: String,
    /// the worktree it ran in, and those it goes to by itself
    places: Vec<String>,
    /// the shell command; None for an edit tool, which writes the files it names and no others
    command: Option<String>,
    /// resources it names as written
    writes: Vec<String>,
    from: Ms,
    to: Option<Ms>,
}

#[derive(Default)]
pub struct Steps {
    steps: VecDeque<Step>,
    /// agent -> its first hook, by this machine's clock (which also dates the files)
    seen: HashMap<String, Ms>,
}

#[derive(Debug, PartialEq)]
pub enum Who {
    One(String),
    /// several sessions had a command running that may have done it
    Several(Vec<String>),
    /// no command ran: a person, a background process, or an agent without hooks
    Unknown,
}

/// Files are dated by a clock that ticks every few milliseconds.
const TICK: Ms = 10;
/// A step whose end was never reported (its session died) counts for so long.
const LONGEST: Ms = 3_600_000;

impl Steps {
    pub fn seen(&mut self, agent: &str, now: Ms) {
        if !self.seen.contains_key(agent) {
            self.seen.insert(agent.to_string(), now);
        }
    }

    pub fn first_seen(&self, agent: &str) -> Option<Ms> {
        self.seen.get(agent).copied()
    }

    pub fn begin(&mut self, agent: &str, id: &str, places: Vec<String>, command: Option<String>, writes: Vec<String>, now: Ms) {
        // no word comes of a command that failed: the session's next step shows that it is over
        self.close(agent, now);
        self.steps.push_back(Step { agent: agent.into(), id: id.into(), places, command, writes, from: now, to: None });
        while self.steps.len() > 1000 {
            self.steps.pop_front();
        }
    }

    pub fn end(&mut self, agent: &str, id: &str, now: Ms) {
        if let Some(s) = self.steps.iter_mut().rev().find(|s| s.agent == agent && s.id == id) {
            s.to = Some(now);
        }
    }

    /// The session does nothing now: its turn ended, or a new step begins.
    pub fn close(&mut self, agent: &str, now: Ms) {
        self.steps.iter_mut().filter(|s| s.agent == agent && s.to.is_none()).for_each(|s| s.to = Some(now));
    }

    /// Who changed this file, last changed at `at`.
    pub fn wrote(&self, place: &str, res: &str, at: Ms) -> Who {
        self.best(place, at, at, |s| match &s.command {
            // an edit tool writes at once: one that is not over waits for its human's yes
            None => if !s.writes.iter().any(|w| w == res) { 0 } else if s.to.is_some() { 3 } else { 1 },
            Some(_) if s.writes.iter().any(|w| w == res) => 3,
            Some(c) => 2 * !only_looks(c) as u8,
        })
    }

    /// Who made this commit: git dates it to the second and says by which of its commands ("commit",
    /// "cherry-pick", "pull").
    pub fn committed(&self, place: &str, subject: &str, verb: &str, second: Ms) -> Who {
        self.best(place, second, second + 999, |s| match &s.command {
            Some(c) if only_looks(c) => 0,
            Some(c) if c.contains("git") && c.contains(verb) => 2 + (!subject.is_empty() && c.contains(subject)) as u8,
            // (`state land` merges by itself)
            Some(c) if verb == "merge" && crate::light::moves::lands(c) => 2,
            Some(_) => 1,
            None => 0,
        })
    }

    /// The sessions whose steps fit best (0 = it cannot be this one) among those that ran then.
    fn best(&self, place: &str, from: Ms, to: Ms, fits: impl Fn(&Step) -> u8) -> Who {
        let ran = self.steps.iter().filter(|s| s.places.iter().any(|p| p == place) && s.from - TICK <= to && s.to.unwrap_or(s.from + LONGEST) >= from);
        let ranked: Vec<(u8, &str)> = ran.map(|s| (fits(s), s.agent.as_str())).filter(|(f, _)| *f > 0).collect();
        let top = ranked.iter().map(|(f, _)| *f).max().unwrap_or(0);
        let mut who: Vec<String> = ranked.into_iter().filter(|(f, _)| *f == top).map(|(_, a)| a.to_string()).collect();
        who.sort();
        who.dedup();
        match who.len() {
            0 => Who::Unknown,
            1 => Who::One(who.remove(0)),
            _ => Who::Several(who),
        }
    }
}

/// Commands that read, wait or test: agents run them all the time beside each other's work, and a
/// file that changes meanwhile is not their doing. (The files a command names, `npm test > log`, are
/// asked for by name.)
fn only_looks(command: &str) -> bool {
    const LOOK: &[&str] = &["cat", "head", "tail", "less", "ls", "tree", "grep", "rg", "wc", "sort", "uniq", "cut", "diff", "cmp", "stat", "file", "jq", "echo", "printf", "pwd", "cd", "sleep", "true", "test", "[", "date", "which", "ps", "pytest", "vitest", "jest", "for", "done", "fi", "}"];
    let segments = crate::shell::commands(command);
    // (`for f in *.ts; do sed s/a/b/ $f.in > $f; done`: what it writes has no name here)
    let writes_what_it_goes_through = segments.iter().any(|c| c.program() == "for") && segments.iter().any(|c| c.blind);
    !segments.is_empty()
        && !writes_what_it_goes_through
        && segments.iter().map(|c| &c.words).all(|s| {
            // what is run, without the words before it: `env CI=1 timeout 60 npx vitest`, `npm run test`
            let before = |w: &&str| matches!(*w, "env" | "time" | "timeout" | "npx" | "uv" | "poetry" | "run") || w.starts_with(|c: char| c.is_ascii_digit());
            let words: Vec<&str> = crate::shell::run(s).iter().map(|w| w.as_str()).filter(|w| !w.contains('=')).skip_while(before).filter(|w| *w != "run").collect();
            let arg = words.get(1).copied().unwrap_or("");
            match words.first().map(|w| crate::shell::base(w)) {
                None => true,
                Some("git") => matches!(arg, "status" | "log" | "diff" | "show" | "fetch" | "push" | "rev-parse" | "ls-files" | "blame" | "add"),
                Some("find") => !s.iter().any(|w| w == "-delete" || w.starts_with("-exec")),
                Some("sed") => crate::shell::sed_in_place(&words[1..]).is_none(),
                Some("node") => arg == "--test",
                Some("tsc") => words.contains(&"--noEmit"),
                Some("python" | "python3") => arg == "-m" && matches!(words.get(2), Some(&"pytest" | &"unittest")),
                Some("npm" | "pnpm" | "yarn" | "bun" | "go" | "cargo" | "make" | "deno") => arg.starts_with("test"),
                Some(c) => LOOK.contains(&c),
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(a: &str) -> Who {
        Who::One(a.into())
    }

    #[test]
    fn a_change_belongs_to_the_command_that_ran_when_it_was_made() {
        let mut s = Steps::default();
        s.begin("ana", "1", vec!["/w".into()], Some("python3 fix.py".into()), vec![], 1000);
        assert_eq!(s.wrote("/w", "f", 1500), one("ana"), "it still runs");
        s.end("ana", "1", 2000);
        assert_eq!(s.wrote("/w", "f", 1500), one("ana"));
        assert_eq!(s.wrote("/w", "f", 2500), Who::Unknown, "after it");
        assert_eq!(s.wrote("/w", "f", 500), Who::Unknown, "before it");
        assert_eq!(s.wrote("/other", "f", 1500), Who::Unknown, "elsewhere");
        // a test run beside it is no suspect, a second script is, one that names the file did it
        s.begin("ben", "2", vec!["/w".into()], Some("cd web && npm test 2>&1 | tail -5".into()), vec![], 1100);
        assert_eq!(s.wrote("/w", "f", 1500), one("ana"));
        s.begin("cleo", "3", vec!["/w".into()], Some("node gen.js".into()), vec![], 1200);
        assert_eq!(s.wrote("/w", "f", 1500), Who::Several(vec!["ana".into(), "cleo".into()]));
        s.begin("dan", "4", vec!["/w".into()], Some("sed -i s/a/b/ f".into()), vec!["f".into()], 1300);
        assert_eq!(s.wrote("/w", "f", 1500), one("dan"));
        // an edit tool writes only what it names
        s.begin("eva", "5", vec!["/v".into()], None, vec!["f".into()], 1000);
        assert_eq!((s.wrote("/v", "f", 1500), s.wrote("/v", "g", 1500)), (one("eva"), Who::Unknown));
    }

    #[test]
    fn a_merge_is_the_landings_not_the_builds_beside_it() {
        let mut s = Steps::default();
        s.begin("ana", "1", vec!["/w".into()], Some("node gen.js".into()), vec![], 1000);
        s.begin("ben", "2", vec!["/w".into()], Some("timeout 300 state land".into()), vec![], 1000);
        assert_eq!(s.committed("/w", "", "merge", 2000), one("ben"));
        assert_eq!(s.committed("/w", "", "commit", 2000), Who::Several(vec!["ana".into(), "ben".into()]));
    }

    #[test]
    fn an_edit_that_waits_for_a_yes_has_written_nothing() {
        let mut s = Steps::default();
        s.begin("ben", "1", vec!["/w".into()], None, vec!["f".into()], 1000);
        assert_eq!(s.wrote("/w", "f", 1500), one("ben"), "nobody else ran");
        s.begin("ana", "2", vec!["/w".into()], Some("python3 fix.py".into()), vec![], 1200);
        assert_eq!(s.wrote("/w", "f", 1500), one("ana"));
    }

    #[test]
    fn reading_and_testing_is_no_suspect() {
        for c in ["env CI=1 npm test", "npm run test:unit | tail", "timeout 60 npx vitest run", "python3 -m pytest -q", "npx tsc --noEmit", "git add -A && git status", "uv run pytest", "echo a; ls", "npm test > test.log 2>&1", "cat a > b", "if grep -q x a; then echo yes; fi"] {
            assert!(only_looks(c), "{c}");
        }
        for c in ["env X=1 python3 fix.py", "npm run build", "npx tsc", "npx prettier --write .", "python3 -m black .", "git stash", "sed -Ei s/a/b/ f", "for f in a b; do sh gen.sh $f; done", "timeout 5 sh gen.sh"] {
            assert!(!only_looks(c), "{c}");
        }
    }

    #[test]
    fn a_step_without_an_end_is_over_when_the_next_begins() {
        let mut s = Steps::default();
        s.begin("ana", "1", vec!["/w".into()], Some("make".into()), vec![], 1000);
        s.begin("ana", "2", vec!["/w".into()], Some("cat log".into()), vec![], 2000);
        assert_eq!((s.wrote("/w", "f", 1500), s.wrote("/w", "f", 2500)), (one("ana"), Who::Unknown));
        // steps run side by side: the end that comes after all counts
        s.end("ana", "1", 3000);
        assert_eq!(s.wrote("/w", "f", 2500), one("ana"));
    }

    #[test]
    fn a_commit_belongs_to_the_command_that_says_it() {
        let mut s = Steps::default();
        s.begin("ana", "1", vec!["/w".into()], Some("git add -A && git commit -m 'Money in cents'".into()), vec![], 10_200);
        s.end("ana", "1", 10_300);
        s.begin("ben", "2", vec!["/w".into()], Some("git commit -qam 'Rename user'".into()), vec![], 10_400);
        s.end("ben", "2", 10_500);
        s.begin("cleo", "3", vec!["/w".into()], Some("node build.js".into()), vec![], 9_000);
        assert_eq!(s.committed("/w", "Rename user", "commit", 10_000), one("ben"));
        assert_eq!(s.committed("/w", "Money in cents", "commit", 10_000), one("ana"));
        assert_eq!(s.committed("/w", "from a file", "commit", 10_000), Who::Several(vec!["ana".into(), "ben".into()]));
        s.begin("dan", "4", vec!["/w".into()], Some("git log --grep commit".into()), vec![], 12_000);
        assert_eq!(s.committed("/w", "Release", "commit", 12_000), one("cleo"), "a script commits, whoever reads about commits");
    }
}
