//! What came in with a merge, and the way onto a branch that moves. Many agents bring their work onto one
//! `main`: each checks the merged state, finds that main has moved meanwhile, and merges and checks again.
//! What they lack is the answer to one question: does what landed since the last check concern my work?
//! `judge.rs` answers it, by names. `state land` (`land.rs`) acts on it: agents told that they may leave
//! out a check do not, but a command that decides that itself is used.
//!
//! Here is what an agent hears of it with its steps: a name that meets when it brought others' work in, and
//! that there is `state land`: at a refused push, and before that with a commit where agents were seen to land. Git has all of this on the machine where it happens, so nothing
//! of it is recorded or sent. It runs beside the hook, which waits for it a moment (`WAIT`); later than that
//! it goes with the next step.

pub mod judge;
mod kinds;
pub mod moves;
pub mod passed;
pub mod tell;
pub mod ways;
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
    /// when the last command began here
    began: Option<Ms>,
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
        seat.began = Some(now_ms());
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
    let lands = moves::lands(step.command);
    if lands {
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
        let pushes = lands || step.command.contains("push");
        if !moved && !pushes && checked.is_none() {
            continue;
        }
        let line = line.get_or_insert_with(|| Arc::new(moves::line(step.command, step.cwd, |c| crate::broken::check(c).is_some())));
        let printed = if pushes { crate::broken::output(step.response) } else { String::new() };
        let refusals = ways::refusals(&printed);
        let job = Job { engine: engine.clone(), agent: step.agent.into(), place: place.clone(), root, line: line.clone(), printed, refusals, checked: checked.cloned() };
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
    /// what a step printed that pushes or lands, and which pushes were refused, as git says there
    printed: String,
    refusals: Vec<ways::Refusal>,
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
        let repo = self.engine.git_info(&self.root).map(|i| i.repo).unwrap_or_default();
        let tries = self.line.lands || !self.line.pushes.is_empty() || !self.refusals.is_empty();
        // (most commits are made where no agent was seen to land)
        let base = if tries || ways::any(&self.engine, &repo) { base_branch(&self.root) } else { String::new() };
        let of = base.strip_prefix("origin/").unwrap_or(&base);
        if !of.is_empty() && tries {
            // (a tool that announces no call: within the last minute)
            self.sees_the_way(&repo, of, &head, seat.began.unwrap_or(now_ms() - 60_000));
        }
        // (`state land` said itself what there was to say; while a conflict is open nobody pushes)
        if self.line.lands || git_busy(&self.root) {
            return vec![];
        }
        let brought = self.brought(seat, &came, &head, &repo);
        brought.into_iter().chain(self.at_a_commit(&came, &repo, of).map(|text| ("info", text))).collect()
    }

    /// Where agents bring work onto the main branch themselves (`ways.rs`) and others do so now, an agent hears of
    /// `state land` with a commit on a branch of its own, once: else it hears of it at a refused push, when it has
    /// merged and checked for nothing.
    fn at_a_commit(&self, came: &[Move], repo: &str, of: &str) -> Option<String> {
        if !came.iter().any(|m| m.what == What::Commit) || of.is_empty() {
            return None;
        }
        let seen = ways::by_agents(&self.engine, repo, of);
        let last = seen.last()?;
        let own = git(&self.root, &["symbolic-ref", "--quiet", "--short", "HEAD"])?.trim().to_string();
        if own == of || off_here(&self.root) {
            return None;
        }
        let now = self.engine.now();
        let others = self.engine.read(|s| {
            let landed = seen.iter().any(|m| m.ts > now_ms() - LATELY && self.is_another(s, &m.by, s.agents.get(&m.by).and_then(|a| a.worktree.as_ref())));
            let at_work = s.active_agents().filter(|a| a.repo.as_deref() == Some(repo) && now - a.last_seen < AT_WORK && self.is_another(s, &a.id, a.worktree.as_ref()));
            let branches: std::collections::BTreeSet<&str> = at_work.filter_map(|a| a.branch.as_deref()).filter(|b| !b.is_empty() && !b.starts_with("HEAD") && *b != of && *b != own).collect();
            landed || branches.len() >= OTHERS
        });
        if !others || !knows_the_way(&self.engine, &self.agent) {
            return None;
        }
        let remote = if last.remote { " --push" } else { "" };
        Some(format!("When this is ready for {0}: `{1} land{remote}` merges, checks again only if what landed concerns your branch, and moves {0} in one step.", name(of, 60), program()))
    }

    /// Whether an agent is none of this one's party (`overlap::one_party`): it brings work of its own.
    fn is_another(&self, s: &State, agent: &str, at: Option<&String>) -> bool {
        !crate::overlap::one_party(s, &self.agent, Some(&self.place), agent, at)
    }

    /// Whether a ref moved in this step (since `began`), to what this branch has, and git calls that `how`
    /// (`push`); None: however it was done.
    fn moved_now(&self, at: &str, head: &str, began: Ms, how: Option<&str>) -> bool {
        let last = git(&self.root, &["log", "-g", "-1", "--date=unix", "--format=%gd%x09%gs", at, "--"]).unwrap_or_default();
        // (`main@{1766640000}\tpush`, to the second)
        let read = || last.trim_end().split_once('\t').and_then(|(when, what)| Some((when.rsplit_once("@{")?.1.trim_end_matches('}').parse::<Ms>().ok()?, what)));
        read().is_some_and(|(ts, what)| ts * 1000 + 999 >= began && how.is_none_or(|h| h == what)) && self.base(at, head).as_deref() == Some(head)
    }

    /// Notes how work reaches the main branch `of`, when this step tried to bring some there.
    fn sees_the_way(&self, repo: &str, of: &str, head: &str, began: Ms) {
        let lands = self.line.lands && self.printed.contains(&format!("{} {}:", ways::NO_PUSH, name(of, 60)));
        if lands || self.refusals.iter().any(|r| r.rule && r.branch == of) {
            return ways::ruled(&self.engine, repo, of);
        }
        let (local, origin) = (format!("refs/heads/{of}"), format!("refs/remotes/origin/{of}"));
        let pushed = |p: &moves::Push| {
            let at = git(&self.root, &["rev-parse", "--symbolic-full-name", &p.at])?.trim().to_string();
            let remote = at != local;
            let is_it = !remote || at.starts_with("refs/remotes/") && at.splitn(4, '/').nth(3) == Some(of);
            (is_it && self.moved_now(&at, head, began, Some(if remote { "update by push" } else { "push" }))).then_some(remote)
        };
        let by_push = || self.line.pushes.iter().filter(|p| self.is_here(p)).find_map(pushed);
        let by_landing = || if self.moved_now(&origin, head, began, Some("update by push")) { Some(true) } else { self.moved_now(&local, head, began, None).then_some(false) };
        if let Some(remote) = if self.line.lands { by_landing() } else { by_push() } {
            ways::moved(&self.engine, repo, of, &self.agent, remote);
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
        let (refused, done) = self.pushed(head, seat.check.as_ref());
        if let Some((of, line)) = refused {
            // (where the server keeps pushes off it, that is no way in)
            return (!ways::is_ruled(&self.engine, repo, &of)).then(|| {
                knows_the_way(&self.engine, &self.agent);
                ("high", line)
            });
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
    fn pushed(&self, head: &str, check: Option<&Check>) -> (Option<(String, String)>, bool) {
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
        let remote = if push.map_or(base != of, |p| !p.at.starts_with("refs/heads/")) { " --push" } else { "" };
        let (which, unknown) = match check {
            Some(c) => (format!(" ({})", crate::reactor::code(&c.run, 120)), ""),
            None => (String::new(), " (State has not seen your check pass here: add --check 'its command'.)"),
        };
        (Some((of.to_string(), format!("{} moved{new} meanwhile, so your push was refused. `{} land{remote}` does it in one step: it merges, checks again{which} only if what landed concerns your branch, and moves {0} at once.{unknown}", name(of, 60), program()))), false)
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
