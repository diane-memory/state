//! What came in with a merge, and the way onto a branch that moves. Many agents bring their work onto one
//! `main`: each checks the merged state, finds that main has moved meanwhile, and merges and checks again.
//! What they lack is the answer to one question: does what landed since the last check concern my work?
//! `judge.rs` answers it, by names. `state land` (`land.rs`) acts on it: agents told that they may leave
//! out a check do not, but a command that decides that itself is used.
//!
//! Here is what an agent hears of it with its steps: a name that meets when it brought others' work in, and
//! that there is `state land`: at its first commit where others land too, and at a refused push. Git has all of this on the machine where it happens, so nothing
//! of it is recorded or sent. It runs beside the hook, which waits for it a moment (`WAIT`); later than that
//! it goes with the next step.

pub mod judge;
mod kinds;
pub mod moves;
pub mod passed;
pub mod tell;
#[cfg(test)]
pub(crate) mod tests;

use crate::broken::Outcome;
use crate::engine::Engine;
use crate::git::{base_branch, git, git_busy};
use crate::model::*;
use crate::replies::{first, plural};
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

/// Others land where one of them did so long ago at the most, or where so many branches are at work.
const LATELY: Ms = 15 * 60_000;
const OTHERS: usize = 2;
/// An agent that did nothing for so long is not at work.
const AT_WORK: Ms = 3_600_000;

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
            Known { check: seat.check.clone(), passed: seat.passed.clone() }.leave(&root, Known::SEEN);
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
    if moves::lands(step.command) {
        knows_the_way(engine, step.agent);
    }
    let mut line = None;
    let mut waits = Vec::new();
    for place in step.places {
        let root = engine.real(place);
        let Some(length) = moves::length(&root) else { continue };
        let checked = step.checked.filter(|o| o.at.toplevel == *place);
        let seat = seat(engine, place);
        // (busy: a look is under way there)
        let moved = seat.try_lock().map_or(true, |s| s.seen.is_some_and(|was| was != length));
        let pushes = step.command.contains("push");
        if !moved && !pushes && checked.is_none() {
            continue;
        }
        let line = line.get_or_insert_with(|| Arc::new(moves::line(step.command, step.cwd, |c| crate::broken::check(c).is_some())));
        let refused = pushes && step.response.to_string().contains("[rejected]");
        let job = Job { engine: engine.clone(), agent: step.agent.into(), place: place.clone(), root, line: line.clone(), refused, checked: checked.cloned() };
        let (done, wait) = sync_channel(1);
        let began = std::thread::Builder::new().name("light".into()).spawn(move || {
            let t0 = std::time::Instant::now();
            for (severity, text) in job.run(&mut seat.lock().unwrap_or_else(|e| e.into_inner())) {
                if std::env::var("STATE_DEBUG").is_ok() {
                    eprintln!("light {} {} ms: [{severity}] {text}", job.agent, t0.elapsed().as_millis());
                }
                let n = Notification { agent: job.agent.clone(), kind: KIND.into(), severity: severity.into(), text, ..Default::default() };
                job.engine.live.lock().unwrap().aside.entry(job.agent.clone()).or_default().push(n);
            }
            let _ = done.send(());
        });
        if began.is_ok() && !step.hold && (moved || pushes) {
            waits.push(wait);
        }
    }
    let until = std::time::Instant::now() + WAIT;
    for wait in waits {
        let _ = wait.recv_timeout(until.saturating_duration_since(std::time::Instant::now()));
    }
}

/// The agent knows of `state land`: it used it, or was told. Whether it did not before.
fn knows_the_way(engine: &Engine, agent: &str) -> bool {
    engine.live.lock().unwrap().warned.insert(format!("{agent}\u{1}state land"), now_ms()).is_none()
}

struct Job {
    engine: Arc<Engine>,
    agent: String,
    /// the worktree, by its name in the state and as a folder
    place: String,
    root: String,
    line: Arc<Line>,
    /// git said so in what the step printed
    refused: bool,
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
        git(&self.root, &["rev-parse", "--verify", "--quiet", &format!("{of}^{{commit}}")]).map(|s| s.trim().to_string())
    }

    fn base(&self, a: &str, b: &str) -> Option<String> {
        git(&self.root, &["merge-base", a, b]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    /// What there is to say, each with its severity.
    fn run(&self, seat: &mut Seat) -> Vec<(&'static str, String)> {
        let Some(length) = moves::length(&self.root) else { return vec![] };
        // (git may have made it shorter)
        let began = seat.seen.replace(length).unwrap_or(length).min(length);
        let came = moves::since(&self.root, began).unwrap_or_default();
        let Some(head) = self.sha("HEAD") else { return vec![] };
        if let Some(o) = &self.checked {
            self.remember(o, seat, &came, &head, began, length);
        }
        // (`state land` said itself what there was to say; while a conflict is open nobody pushes)
        if self.line.lands || git_busy(&self.root) {
            return vec![];
        }
        let brought = self.brought(seat, &came, &head);
        brought.into_iter().chain(self.first_commit(&came).map(|text| ("info", text))).collect()
    }

    /// At its first commit on a branch of its own an agent hears of `state land`, if others land there too:
    /// else it hears of it at a refused push, when it has merged and checked for nothing. (Alone it needs no
    /// such thing.)
    fn first_commit(&self, came: &[Move]) -> Option<String> {
        if !came.iter().any(|m| m.what == What::Commit) || off_here(&self.root) {
            return None;
        }
        let own = git(&self.root, &["symbolic-ref", "--quiet", "--short", "HEAD"])?.trim().to_string();
        let base = base_branch(&self.root);
        let of = base.strip_prefix("origin/").unwrap_or(&base);
        if of.is_empty() || own == of || !knows_the_way(&self.engine, &self.agent) {
            return None;
        }
        let now = self.engine.now();
        let (first, others) = self.engine.read(|s| {
            // (a daemon that starts anew does not know what it said)
            let first = !s.commits.iter().any(|c| c.agent.as_ref() == Some(&self.agent) && c.branch != of && !came.iter().any(|m| m.to == c.sha));
            let repo = s.agents.get(&self.agent).and_then(|a| a.repo.as_ref());
            let at_work = s.active_agents().filter(|a| a.repo.as_ref() == repo && now - a.last_seen < AT_WORK && self.is_another(s, &a.id, a.worktree.as_ref()));
            let branches: std::collections::BTreeSet<&str> = at_work.filter_map(|a| a.branch.as_deref()).filter(|b| !b.is_empty() && !b.starts_with("HEAD") && *b != of && *b != own).collect();
            (first, branches.len())
        });
        if !first || others < OTHERS && !self.others_landed(&base, of) {
            return None;
        }
        let remote = if base != of { " --push" } else { "" };
        Some(format!("When this is ready for {0}: `{1} land{remote}` merges, checks again only if what landed concerns your branch, and moves {0} in one step.", name(of, 60), program()))
    }

    /// Whether an agent is none of this one's party (`overlap::one_party`): it brings work of its own.
    fn is_another(&self, s: &State, agent: &str, at: Option<&String>) -> bool {
        !crate::overlap::one_party(s, &self.agent, Some(&self.place), agent, at)
    }

    /// Whether another agent's commit became the tip of the main branch lately, here or at the remote.
    fn others_landed(&self, base: &str, of: &str) -> bool {
        let since = now_ms() - LATELY;
        let tips = |b: &str| git(&self.root, &["log", "-g", "-n", "20", "--date=unix", "--format=%gd %H", b, "--"]).unwrap_or_default();
        // (`main@{1766640000} 1a2b…`)
        let late = |l: &str| Some(l.rsplit_once("@{")?.1.split_once("} ")?).filter(|(t, _)| t.parse::<Ms>().is_ok_and(|t| t * 1000 > since)).map(|(_, sha)| sha.to_string());
        let mut all: Vec<String> = tips(base).lines().filter_map(late).collect();
        if base != of {
            all.extend(tips(of).lines().filter_map(late));
        }
        self.engine.read(|s| s.commits.iter().filter(|c| all.contains(&c.sha)).any(|c| c.agent.as_ref().is_some_and(|a| self.is_another(s, a, Some(&c.worktree)))))
    }

    /// What this step means for what others landed.
    fn brought(&self, seat: &Seat, came: &[Move], head: &str) -> Option<(&'static str, String)> {
        let others = came.iter().any(|m| matches!(m.what, What::Came { .. } | What::ByHand { .. }));
        if !others && self.line.pushes.is_empty() && !self.refused || off_here(&self.root) {
            return None;
        }
        let (refused, done) = self.pushed(head, seat.check.as_ref());
        if refused.is_some() {
            knows_the_way(&self.engine, &self.agent);
            return refused.map(|line| ("high", line));
        }
        let landed = self.landed(came, done)?;
        // what the branch has seen: at its last check, or before this step
        let check = passed::seen(&self.root, &seat.passed);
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
    fn pushed(&self, head: &str, check: Option<&Check>) -> (Option<String>, bool) {
        let here = |p: &&moves::Push| crate::git::on_disk(&p.dir.to_string_lossy(), "").starts_with(&self.root);
        // the last push of the line; one that a script made shows only in what it printed
        let push = self.line.pushes.iter().rfind(here);
        if push.is_none() && !self.refused {
            return (None, false);
        }
        let base = base_branch(&self.root);
        let of = base.strip_prefix("origin/").unwrap_or(&base);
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
        if !to_it || own.trim() == of || !moved && !self.refused {
            return (None, false);
        }
        let new = self.base(head, &tip).filter(|_| moved).map(|from| format!(" by {}", self.count(&tell::commits(&self.root, &from, &tip), of))).unwrap_or_default();
        let remote = if push.map_or(base != of, |p| !p.at.starts_with("refs/heads/")) { " --push" } else { "" };
        let (which, unknown) = match check {
            Some(c) => (format!(" ({})", crate::reactor::code(&c.run, 120)), ""),
            None => (String::new(), " (State has not seen your check pass here: add --check 'its command'.)"),
        };
        (Some(format!("{} moved{new} meanwhile, so your push was refused. `{} land{remote}` does it in one step: it merges, checks again{which} only if what landed concerns your branch, and moves {0} at once.{unknown}", name(of, 60), program())), false)
    }

    fn count(&self, commits: &[tell::Commit], of: &str) -> String {
        let mut branches: Vec<String> = Vec::new();
        for (sha, _) in commits.iter().rev() {
            branches.extend(self.branch(sha, of).filter(|b| !branches.contains(b)));
        }
        let from = if branches.is_empty() { String::new() } else { format!(" ({})", first(&branches, 5, ", ")) };
        format!("{}{from}", plural(commits.len().max(1), "commit"))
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
