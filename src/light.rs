//! What came in with a merge, and the way onto a branch that moves. Many agents bring their work onto one
//! `main`: each checks the merged state, finds that main has moved meanwhile, and merges and checks again.
//! What they lack is the answer to one question: does what landed since the last check concern my work?
//! `judge.rs` answers it, by names. `state land` (`land.rs`) acts on it: agents told that they may leave
//! out a check do not, but a command that decides that itself is used.
//!
//! Here is what an agent hears of it with its steps: a name that meets when it brought others' work in, and
//! at a refused push that there is `state land`. Git has all of this on the machine where it happens, so nothing
//! of it is recorded or sent. It runs beside the hook, which waits for it a moment (`WAIT`); later than that
//! it goes with the next step.

pub mod judge;
pub mod kinds;
pub mod moves;
pub mod passed;
pub mod repo;
pub mod tell;
#[cfg(test)]
pub(crate) mod tests;

use crate::broken::Outcome;
use crate::engine::Engine;
use crate::git::{base_branch, git, git_busy};
use crate::model::*;
use crate::replies::first;
use crate::words::name;
use judge::{judge, Change, Verdict};
use moves::{Line, Move, What};
use passed::{Check, Known, Passed};
use serde_json::Value;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The kind of these notices.
pub const KIND: &str = "light";

/// How long a step that merged or pushed waits for the answer. (Its hook is given up after 1.5 s. A test's
/// step may take longer on a busy machine.)
const WAIT: Duration = Duration::from_millis(if cfg!(test) { 20_000 } else { 600 });

/// So many checks of a folder are kept.
const KEPT: usize = 8;

/// What State remembers of a folder where commands run.
#[derive(Default)]
pub struct Seat {
    /// how long its reflog was when State last looked
    seen: Option<u64>,
    /// its checks that passed, the last one last
    passed: Vec<Passed>,
    /// the widest check that passed here
    check: Option<Check>,
}

/// `STATE_LIGHT=off` for a machine.
pub fn off() -> bool {
    std::env::var("STATE_LIGHT").is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "off" | "0" | "false" | "no"))
}

/// `git config state.light off` for a project.
pub fn off_here(root: &str) -> bool {
    git(root, &["config", "--type=bool", "--get", "state.light"]).is_some_and(|v| v.trim() == "false")
}

fn seat(engine: &Engine, place: &str) -> Arc<Mutex<Seat>> {
    let mut live = engine.live.lock().unwrap();
    if live.lights.len() > 2000 {
        live.lights.clear();
    }
    live.lights.entry(place.to_string()).or_default().clone()
}

/// A command is about to run in these worktrees: what their reflogs say from here on is new. When it is
/// `state land`, it finds beside the reflog which checks State saw pass: its shell may not reach this
/// daemon (many agents' shells have no network), and their files it does.
pub fn watch(engine: &Engine, places: &[String], command: &str) {
    if engine.remote || off() {
        return;
    }
    for place in places {
        let seat = seat(engine, place);
        // (busy: a look is under way there, and knows where it began)
        let Ok(mut seat) = seat.try_lock() else { continue };
        let root = engine.real(place);
        if seat.seen.is_none() {
            seat.seen = moves::length(&root);
        }
        if moves::lands(command) {
            let others = if seat.check.is_none() { engine.git_info(&root).and_then(|i| repo::check(engine, &i.repo, &root)) } else { None };
            Known { others: others.is_some(), check: seat.check.clone().or(others), passed: seat.passed.clone() }.leave(&root, Known::SEEN);
        }
    }
}

/// A step as the light sees it.
pub struct Step<'a> {
    pub agent: &'a str,
    pub cwd: &'a str,
    pub command: &'a str,
    pub response: &'a Value,
    /// the test or build that it was
    pub checked: Option<&'a Outcome>,
    /// the worktrees it worked in
    pub places: &'a [String],
    /// nobody reads the answer to this step
    pub hold: bool,
}

/// A command has run: if it brought others' work in or a push of it was refused, what that means for the
/// agent is put aside for its next news, at the most `WAIT` from now. Any other command costs a look at
/// the length of a file.
pub fn after(engine: &Arc<Engine>, step: &Step) {
    if engine.remote || off() {
        return;
    }
    let lands = moves::lands(step.command);
    let mut line = None;
    let mut waits = Vec::new();
    for place in step.places {
        let root = engine.real(place);
        let Some(length) = moves::length(&root) else { continue };
        let checked = step.checked.filter(|o| o.at.toplevel == *place);
        let seat = seat(engine, place);
        // (busy: a look is under way there)
        let was = seat.try_lock().ok().map(|s| s.seen.filter(|was| *was != length));
        let moved = was.is_none_or(|was| was.is_some());
        let pushes = lands || step.command.contains("push");
        if !moved && !pushes && checked.is_none() {
            continue;
        }
        // (a commit alone brings nothing in, and most steps that move HEAD are one: nobody waits for that)
        let others = |m: &Move| matches!(m.what, What::Came { .. } | What::ByHand { .. });
        let came = || was.is_none_or(|was| was.is_some_and(|was| moves::since(&root, was.min(length)).is_none_or(|all| all.iter().any(others))));
        let says = pushes || moved && (checked.is_some() || came());
        let line = line.get_or_insert_with(|| Arc::new(moves::line(step.command, step.cwd, |c| crate::broken::check(c).is_some())));
        let printed = if pushes { crate::broken::output(step.response) } else { String::new() };
        let refusals = repo::refusals(&printed);
        let job = Job { engine: engine.clone(), agent: step.agent.into(), root, line: line.clone(), printed, refusals, checked: checked.cloned() };
        let (done, wait) = sync_channel(1);
        let began = std::thread::Builder::new().name("light".into()).spawn(move || {
            let t0 = std::time::Instant::now();
            if let Some((severity, text)) = job.run(&mut seat.lock().unwrap_or_else(|e| e.into_inner())) {
                if std::env::var("STATE_DEBUG").is_ok() {
                    eprintln!("light {} {} ms: [{severity}] {text}", job.agent, t0.elapsed().as_millis());
                }
                let n = Notification { agent: job.agent.clone(), kind: KIND.into(), severity: severity.into(), text, ..Default::default() };
                job.engine.live.lock().unwrap().aside.entry(job.agent.clone()).or_default().push(n);
            }
            let _ = done.send(());
        });
        if began.is_ok() && !step.hold && says {
            waits.push(wait);
        }
    }
    let until = std::time::Instant::now() + WAIT;
    for wait in waits {
        let _ = wait.recv_timeout(until.saturating_duration_since(std::time::Instant::now()));
    }
}

struct Job {
    engine: Arc<Engine>,
    agent: String,
    root: String,
    line: Arc<Line>,
    /// what a step printed that pushes or lands, and which pushes were refused, as git says there
    printed: String,
    refusals: Vec<repo::Refusal>,
    checked: Option<Outcome>,
}

/// What came in: the commit whose history was merged, what it is called (`main`), and whether the branch is
/// on it already.
struct Landed {
    tip: String,
    of: String,
    done: bool,
}

impl Job {
    fn sha(&self, of: &str) -> Option<String> {
        crate::git::commit_of(&self.root, of)
    }

    fn base(&self, a: &str, b: &str) -> Option<String> {
        crate::git::common(&self.root, a, b)
    }

    /// The severity and the line, if there is something to say.
    fn run(&self, seat: &mut Seat) -> Option<(&'static str, String)> {
        let length = moves::length(&self.root)?;
        // (git may have made it shorter)
        let began = seat.seen.replace(length).unwrap_or(length).min(length);
        let came = moves::since(&self.root, began).unwrap_or_default();
        let head = self.sha("HEAD")?;
        let repo = self.engine.git_info(&self.root).map(|i| i.repo).unwrap_or_default();
        if let Some(o) = &self.checked {
            self.remember(o, seat, &came, &head, began, length);
            // (the folder's own is the last word there; for the others the widest of all)
            seat.check.iter().filter(|_| o.ok).for_each(|c| repo::passed(&self.engine, &repo, c));
        }
        if self.line.lands || self.refusals.iter().any(|r| r.rule) {
            self.sees_a_rule(&repo);
        }
        // (`state land` said itself what there was to say; while a conflict is open nobody pushes)
        if self.line.lands || git_busy(&self.root) {
            return None;
        }
        self.brought(seat, &came, &head, &repo)
    }

    /// Notes it when a server refused by a rule what was pushed to the main branch, or what `state land` pushed.
    fn sees_a_rule(&self, repo: &str) {
        let base = base_branch(&self.root);
        let of = base.strip_prefix("origin/").unwrap_or(&base);
        let landing = || self.line.lands && self.printed.contains(&format!("{} {}:", repo::NO_PUSH, name(of, 60)));
        if !of.is_empty() && (self.refusals.iter().any(|r| r.rule && r.branch == of) || landing()) {
            repo::ruled(&self.engine, repo, of);
        }
    }

    fn is_here(&self, p: &moves::Push) -> bool {
        crate::git::on_disk(&p.dir.to_string_lossy(), "").starts_with(&self.root)
    }

    /// What this step means for what others landed.
    fn brought(&self, seat: &Seat, came: &[Move], head: &str, repo: &str) -> Option<(&'static str, String)> {
        let others = came.iter().any(|m| matches!(m.what, What::Came { .. } | What::ByHand { .. }));
        if !others && self.line.pushes.is_empty() && self.refusals.is_empty() || off_here(&self.root) {
            return None;
        }
        let (refused, done) = self.pushed(head, seat.check.clone().or_else(|| repo::check(&self.engine, repo, &self.root)));
        if let Some((of, line)) = refused {
            // (where the server keeps pushes off it, that is no way in)
            return (!repo::is_ruled(&self.engine, repo, &of)).then_some(("high", line));
        }
        let landed = self.landed(came, done)?;
        // what the branch has seen: at its last check, or before this step
        let check = passed::seen(&self.root, &seat.passed, &landed.tip);
        let before = came.iter().find(|m| matches!(m.what, What::Came { .. } | What::ByHand { .. }))?.from.as_str();
        let from = self.base(check.as_deref().unwrap_or(before), &landed.tip)?;
        if from == landed.tip {
            return None;
        }
        let mine_from = self.base(head, &landed.tip)?;
        let mine = Change { from: &mine_from, to: landed.done.then_some(head) };
        // (a branch without work of its own has nothing that could meet)
        if judge::raw(&self.root, mine)?.is_empty() {
            return None;
        }
        let verdict = judge(&self.root, Change { from: &from, to: Some(&landed.tip) }, mine);
        if verdict == Verdict::Unsure(None) {
            return None;
        }
        let commits = tell::commits(&self.root, &from, &landed.tip);
        let why = tell::concern(&self.root, &verdict, &commits, |sha| self.branch(sha, &landed.of))?;
        // (what came before this step was told then)
        let new = self.base(before, &landed.tip).filter(|new| *new != from).map(|new| tell::commits(&self.root, &new, &landed.tip)).unwrap_or(commits);
        // (`git merge main; pytest`: that one failed on the merged state)
        let failed = self.checked.as_ref().is_some_and(|o| !o.ok) && self.line.after.is_empty();
        let run = match (landed.done, failed) {
            (true, _) => "Your push went through: run the check on it now.",
            (_, true) => "That may be why your check just failed.",
            _ => "Run the check on the merged state before you push.",
        };
        Some(("warn", format!("{} brought {}. {why} {run}", name(&landed.of, 60), self.count(&new, &landed.of))))
    }

    /// A check has run: which work passed it.
    fn remember(&self, o: &Outcome, seat: &mut Seat, came: &[Move], head: &str, began: u64, length: u64) {
        if !o.ok {
            seat.passed.clear();
            return;
        }
        let p = passed::passed(&self.root, &o.here, o.ts, &self.line, came, head, began, length);
        // (the same command once more takes the place of the one before)
        seat.passed.retain(|q| p.is_none() || q.command != o.here);
        seat.passed.extend(p);
        let more = seat.passed.len().saturating_sub(KEPT);
        seat.passed.drain(..more);
        if let Some(run) = o.run.clone().filter(|_| seat.check.as_ref().is_none_or(|c| crate::broken::wider(&c.command, &o.here) == o.here)) {
            seat.check = Some(Check { command: o.here.clone(), run });
        }
    }

    /// Whether the step pushed to the branch that all land on: what to say if that was refused because it
    /// had moved, and whether it went through.
    fn pushed(&self, head: &str, check: Option<Check>) -> (Option<(String, String)>, bool) {
        // the last push of the line; one that a script made shows only in what it printed
        let push = self.line.pushes.iter().rfind(|p| self.is_here(p));
        let base = base_branch(&self.root);
        let of = base.strip_prefix("origin/").unwrap_or(&base);
        let refused = self.refusals.iter().any(|r| !r.rule && r.branch == of);
        if push.is_none() && !refused {
            return (None, false);
        }
        let at = push.map_or(base.as_str(), |p| p.at.as_str());
        let Some(tip) = self.sha(at) else { return (None, false) };
        let contains = |a: &str, b: &str| self.base(a, b).as_deref() == Some(b);
        if contains(&tip, head) {
            return (None, true);
        }
        // (a remote that has moved since the last fetch: git says so, and nothing here does)
        let moved = !contains(head, &tip);
        let own = git(&self.root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).unwrap_or_default();
        let to_it = push.is_none_or(|p| p.branch == of || p.branch.is_empty() && at == base);
        if !to_it || own.trim() == of || !moved && !refused {
            return (None, false);
        }
        let new = self.base(head, &tip).filter(|_| moved).map(|from| format!(" by {}", self.count(&tell::commits(&self.root, &from, &tip), of))).unwrap_or_default();
        let remote = if push.map_or(base != of && !self.printed.lines().any(|l| l.trim() == "To ."), |p| !p.at.starts_with("refs/heads/")) { " --push" } else { "" };
        let (which, unknown) = match check {
            Some(c) => (format!(" ({})", crate::reactor::code(&c.run, 120)), ""),
            None => (String::new(), " Add --check 'the command that checks your work': State has seen none pass here yet."),
        };
        (Some((of.to_string(), format!("{} moved{new} meanwhile, so your push was refused. `{} land{remote}` does it in one step: it merges, checks again{which} only if what landed concerns your branch, and moves {0} at once.{unknown}", name(of, 60), program()))), false)
    }

    fn count(&self, commits: &[tell::Commit], of: &str) -> String {
        let mut branches: Vec<String> = Vec::new();
        for (sha, _) in commits.iter().rev() {
            branches.extend(self.branch(sha, of).filter(|b| !branches.contains(b)));
        }
        let from = if branches.is_empty() { String::new() } else { format!(" ({})", first(&branches, 5, ", ")) };
        format!("{}{from}", tell::number(commits))
    }

    /// What the step brought in; None: nothing that is here.
    fn landed(&self, came: &[Move], done: bool) -> Option<Landed> {
        let m = came.iter().rfind(|m| matches!(m.what, What::Came { .. } | What::ByHand { .. }))?;
        let (of, merge) = match &m.what {
            What::Came { of, merge } => (of, *merge),
            What::ByHand { of } => (of, true),
            _ => return None,
        };
        // (a rebase that was solved by hand began with the commit it went to)
        let onto = || came.iter().find(|m| matches!(m.what, What::Came { merge: false, .. })).map(|m| m.to.clone());
        let tip = if merge { self.sha(&format!("{}^2", m.to)).or_else(onto)? } else { m.to.clone() };
        let of = Some(of.clone()).filter(|o| !o.is_empty() && self.sha(o).is_some()).unwrap_or_else(|| base_branch(&self.root));
        Some(Landed { tip, of: of.strip_prefix("origin/").unwrap_or(&of).to_string(), done })
    }

    /// The branch a commit was made on, as State knows it; None: it is not known, or is `of` itself. (One
    /// that State first saw where it was pulled goes by that branch there, and by no agent.)
    fn branch(&self, sha: &str, of: &str) -> Option<String> {
        self.engine.read(|s| s.commits.iter().find(|c| c.sha == sha && c.agent.is_some()).map(|c| c.branch.clone())).filter(|b| !b.is_empty() && b != of && !b.starts_with("HEAD")).map(|b| name(&b, 60))
    }
}

/// This program, as an agent's shell finds it: `state` if that is what the PATH leads to, else where it is.
fn program() -> String {
    let Ok(exe) = std::env::current_exe() else { return "state".into() };
    let found = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("state")).find(|f| f.is_file()));
    let same = found.is_some_and(|f| std::fs::canonicalize(f).ok() == std::fs::canonicalize(&exe).ok());
    // (one that was replaced while it ran: `/…/state (deleted)`)
    let exe = exe.to_string_lossy().trim_end_matches(" (deleted)").to_string();
    if same { "state".into() } else { crate::shell::quoted(&exe) }
}

/// A command that no list names: the lab holds changes against each other with it.
pub const BY_HAND: &str = "light-judge";

/// `state light-judge REPO BASE LANDED MINE_OLD MINE_NEW`, for the lab.
pub fn by_hand(args: &[String]) {
    let [root, base, landed, mine_old, mine_new] = args else { return };
    let v = judge(root, Change { from: base, to: Some(landed) }, Change { from: mine_old, to: Some(mine_new) });
    let out = match v {
        Verdict::Clear => serde_json::json!({"light": "green"}),
        Verdict::Meet(all) => serde_json::json!({"light": "meet", "names": all.iter().map(|m| format!("{:?} {} in {} with {} in {}", m.how, m.path, m.file, m.user, m.user_file)).collect::<Vec<_>>()}),
        Verdict::Unsure(why) => serde_json::json!({"light": "unsure", "why": why.map(|(f, w, _)| format!("{f}: {w}"))}),
    };
    println!("{out}");
}
