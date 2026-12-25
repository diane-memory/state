//! The green light. An agent that brings its branch onto `main` checks the merged state, finds that main
//! has moved meanwhile, and merges and checks again. What it lacks is the answer to one question: does
//! what landed since its last check concern its work? When a step merged, pulled or rebased, or a push was
//! refused, State holds what came from the others against what the branch has of its own (`judge.rs`) and
//! says one line: which name meets, or that none does.
//!
//! Git has both sides on the machine where this happens, so nothing of it is recorded or sent. It runs
//! beside the hook, which waits for it a moment (`WAIT`); later than that it goes with the next step.

mod judge;
mod kinds;
mod moves;
mod passed;
#[cfg(test)]
mod tests;

use crate::broken::Outcome;
use crate::engine::Engine;
use crate::git::{git, git_busy, short_sha};
use crate::model::*;
use crate::overlap::ago;
use crate::replies::{first, plural};
use crate::words::{name, quote_to};
use judge::{altered_by, judge, Change, How, Meeting, Verdict};
use moves::{Line, Move, What};
use passed::Passed;
use serde_json::Value;
use std::collections::BTreeSet;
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
    /// others' work came in from here (`main`, `origin/main`), and the branch is not on it yet
    landing: Option<String>,
}

/// `STATE_LIGHT=off` for a machine.
fn off() -> bool {
    std::env::var("STATE_LIGHT").is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "off" | "0" | "false" | "no"))
}

/// `git config state.light off` for a project.
fn off_here(root: &str) -> bool {
    git(root, &["config", "--type=bool", "--get", "state.light"]).is_some_and(|v| v.trim() == "false")
}

fn seat(engine: &Engine, place: &str) -> Arc<Mutex<Seat>> {
    let mut live = engine.live.lock().unwrap();
    if live.lights.len() > 2000 {
        live.lights.clear();
    }
    live.lights.entry(place.to_string()).or_default().clone()
}

/// A command is about to run in these worktrees: what their reflogs say from here on is new.
pub fn watch(engine: &Engine, places: &[String]) {
    if engine.remote || off() {
        return;
    }
    for place in places {
        let seat = seat(engine, place);
        // (busy: a look is under way there, and knows where it began)
        let Ok(mut seat) = seat.try_lock() else { continue };
        if seat.seen.is_none() {
            seat.seen = moves::length(&engine.real(place));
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
    let mut line = None;
    let mut waits = Vec::new();
    for place in step.places {
        let root = engine.real(place);
        let Some(length) = moves::length(&root) else { continue };
        let checked = step.checked.filter(|o| o.at.toplevel == *place);
        let seat = seat(engine, place);
        // (busy: a look is under way there)
        let (moved, landing) = seat.try_lock().map_or((true, true), |s| (s.seen.is_some_and(|was| was != length), s.landing.is_some()));
        let pushes = step.command.contains("push");
        if !moved && !pushes && checked.is_none() {
            continue;
        }
        let line = line.get_or_insert_with(|| Arc::new(moves::line(step.command, step.cwd, |c| crate::broken::check(c).is_some())));
        let refused = pushes && step.response.to_string().contains("[rejected]");
        let job = Job { engine: engine.clone(), agent: step.agent.into(), root, line: line.clone(), refused, checked: checked.cloned() };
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
        if began.is_ok() && !step.hold && (moved || pushes || landing) {
            waits.push(wait);
        }
    }
    let until = std::time::Instant::now() + WAIT;
    for wait in waits {
        let _ = wait.recv_timeout(until.saturating_duration_since(std::time::Instant::now()));
    }
}

/// A commit and the files it changed.
type Commit = (String, BTreeSet<String>);

struct Job {
    engine: Arc<Engine>,
    agent: String,
    root: String,
    line: Arc<Line>,
    /// git said so in what the step printed
    refused: bool,
    checked: Option<Outcome>,
}

/// What came in, or is on the branch that a push goes to.
struct Landed {
    tip: String,
    /// what it is called: `main`
    of: String,
    how: Landing,
}

#[derive(Clone, Copy, PartialEq)]
enum Landing {
    /// it is merged here, and not pushed yet
    Merged,
    /// a push was refused for it
    Refused,
    /// it came there while the branch, which had merged it before, was checked: a push would be refused
    Moved,
    /// the branch is on it already
    Done,
}

impl Job {
    fn sha(&self, of: &str) -> Option<String> {
        git(&self.root, &["rev-parse", "--verify", "--quiet", &format!("{of}^{{commit}}")]).map(|s| s.trim().to_string())
    }

    fn base(&self, a: &str, b: &str) -> Option<String> {
        git(&self.root, &["merge-base", a, b]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    /// The severity and the line, if there is something to say.
    fn run(&self, seat: &mut Seat) -> Option<(&'static str, String)> {
        let length = moves::length(&self.root)?;
        // (git may have made it shorter)
        let began = seat.seen.replace(length).unwrap_or(length).min(length);
        let came = moves::since(&self.root, began);
        let head = self.sha("HEAD")?;
        if let Some(o) = &self.checked {
            if o.ok {
                let p = passed::passed(&self.root, &o.here, o.ts, &self.line, &came, &head, began, length);
                // (the same command once more takes the place of the one before)
                seat.passed.retain(|q| p.is_none() || q.command != o.here);
                seat.passed.extend(p);
                let more = seat.passed.len().saturating_sub(KEPT);
                seat.passed.drain(..more);
            } else {
                seat.passed.clear();
            }
        }
        let others = came.iter().any(|m| matches!(m.what, What::Came { .. } | What::ByHand { .. }));
        let checked = self.checked.as_ref().is_some_and(|o| o.ok) && seat.landing.is_some();
        // (while a conflict is open nobody pushes)
        if !others && !checked && self.line.pushes.is_empty() && !self.refused || git_busy(&self.root) || off_here(&self.root) {
            return None;
        }
        let landed = self.landed(&came, &head, &mut seat.landing)?;
        let check = passed::best(&self.root, &seat.passed);
        // what the branch has seen: at its last check, or before this step
        let first = came.iter().find(|m| matches!(m.what, What::Came { .. } | What::ByHand { .. }));
        let seen = check.map(|p| p.commit.as_str()).or(first.map(|m| m.from.as_str())).unwrap_or(&head);
        let from = self.base(seen, &landed.tip)?;
        if from == landed.tip {
            return None;
        }
        let mine_from = self.base(&head, &landed.tip)?;
        let to = (landed.how != Landing::Merged).then_some(head.as_str());
        let mine = Change { from: &mine_from, to };
        // (a branch without work of its own has nothing that could meet)
        if judge::raw(&self.root, mine)?.is_empty() {
            return None;
        }
        let verdict = judge(&self.root, Change { from: &from, to: Some(&landed.tip) }, mine);
        let by_hand = came.iter().any(|m| matches!(m.what, What::ByHand { .. }));
        if verdict == Verdict::Clear && (by_hand && check.is_none() || landed.how == Landing::Done) || verdict == Verdict::Unsure(None) {
            return None;
        }
        // (what came before this step was told then)
        let new = self.base(first.map(|m| m.from.as_str()).unwrap_or(&head), &landed.tip)?;
        let commits = self.commits(&from, &landed.tip);
        let new = if new == from { commits.clone() } else { self.commits(&new, &landed.tip) };
        Some(self.say(&landed, &commits, &new, verdict, check))
    }

    /// What the step brought or ran into; None: nothing that is here. `landing`: where others' work came
    /// from last, kept from step to step until the branch is there.
    fn landed(&self, came: &[Move], head: &str, landing: &mut Option<String>) -> Option<Landed> {
        let contains = |a: &str, b: &str| self.base(a, b).as_deref() == Some(b);
        let base = || crate::git::base_branch(&self.root);
        let here = |p: &&moves::Push| crate::git::on_disk(&p.dir.to_string_lossy(), "").starts_with(&self.root);
        // the last push of the line; one that a script made shows only in what it printed
        let push = self.line.pushes.iter().rfind(here).map(|p| (p.at.clone(), p.branch.clone()));
        let push = push.or_else(|| self.refused.then(|| (base(), base())));
        let mut done = false;
        if let Some((at, branch)) = push {
            if let Some(tip) = self.sha(&at) {
                if contains(&tip, head) {
                    done = true;
                    *landing = None;
                } else if !contains(head, &tip) {
                    let of = if branch.is_empty() { base() } else { branch };
                    return Some(Landed { tip, of, how: Landing::Refused });
                }
            }
        }
        let m = came.iter().rfind(|m| matches!(m.what, What::Came { .. } | What::ByHand { .. }));
        let named = |of: &str| Some(of).filter(|o| !o.is_empty() && self.sha(o).is_some()).map(String::from).unwrap_or_else(base);
        let short = |of: &str| of.strip_prefix("origin/").unwrap_or(of).to_string();
        if let Some(Move { what: What::Came { of, .. } | What::ByHand { of }, .. }) = m.filter(|_| !done) {
            *landing = Some(named(of));
        }
        if let Some(of) = landing.as_ref().filter(|_| self.checked.as_ref().is_some_and(|o| o.ok)) {
            if let Some(tip) = self.sha(of).filter(|tip| !contains(head, tip) && !contains(tip, head)) {
                return Some(Landed { tip, of: short(of), how: Landing::Moved });
            }
        }
        let m = m?;
        let (of, merge) = match &m.what {
            What::Came { of, merge } => (of.clone(), *merge),
            What::ByHand { of } => (of.clone(), true),
            _ => return None,
        };
        // (a rebase that was solved by hand began with the commit it went to)
        let tip = if merge { self.sha(&format!("{}^2", m.to)).or_else(|| came.iter().find(|m| matches!(m.what, What::Came { merge: false, .. })).map(|m| m.to.clone()))? } else { m.to.clone() };
        Some(Landed { tip, of: short(&named(&of)), how: if done { Landing::Done } else { Landing::Merged } })
    }

    /// The commits between the two, the last one first, each with the files it changed.
    fn commits(&self, from: &str, to: &str) -> Vec<Commit> {
        let out = git(&self.root, &["log", "--no-merges", "--no-renames", "--format=%x1e%H", "--name-only", "-z", "-n", "200", &format!("{from}..{to}")]).unwrap_or_default();
        out.split('\u{1e}').filter_map(|rec| {
            let (sha, files) = rec.split_once('\0').unwrap_or((rec, ""));
            let sha = sha.trim();
            (!sha.is_empty()).then(|| (sha.to_string(), crate::git::names(files.trim_start_matches('\n')).collect()))
        }).collect()
    }

    /// The branch a commit was made on, as State knows it; None: it is not known, or is `of` itself. (One
    /// that State first saw where it was pulled goes by that branch there, and by no agent.)
    fn branch(&self, sha: &str, of: &str) -> Option<String> {
        self.engine.read(|s| s.commits.iter().find(|c| c.sha == sha && c.agent.is_some()).map(|c| c.branch.clone())).filter(|b| !b.is_empty() && b != of && !b.starts_with("HEAD")).map(|b| name(&b, 60))
    }

    /// `commits`: all that was held against the branch; `new`: those of this step.
    fn say(&self, landed: &Landed, commits: &[Commit], new: &[Commit], verdict: Verdict, check: Option<&Passed>) -> (&'static str, String) {
        let of = name(&landed.of, 60);
        let mut branches: Vec<String> = Vec::new();
        for (sha, _) in new.iter().rev() {
            branches.extend(self.branch(sha, &landed.of).filter(|b| !branches.contains(b)));
        }
        let from = if branches.is_empty() { String::new() } else { format!(" ({})", first(&branches, 5, ", ")) };
        let new = format!("{}{from}", plural(new.len().max(1), "commit"));
        let came = match landed.how {
            Landing::Refused => format!("{of} moved by {new}."),
            Landing::Moved => format!("While you checked, {of} moved by {new}."),
            _ => format!("{of} brought {new}."),
        };
        let run = match landed.how {
            Landing::Refused | Landing::Moved => "Merge it, and run the check on the merged state before you push.",
            Landing::Merged => "Run the check on the merged state before you push.",
            Landing::Done => "Your push went through: run the check on it now.",
        };
        match verdict {
            Verdict::Clear => {
                let still = check.map(|p| format!(": your {} of {} still holds", quote_to(&p.command, 80).replace('"', "`"), ago(now_ms() - p.ts))).unwrap_or_default();
                // (who checks between the merge and the push finds that it has moved again)
                let then = match landed.how {
                    Landing::Refused | Landing::Moved => format!("{still}. No second check is needed for them: merge and push in one command, before {of} moves again. If you want to check once more, do it after the push."),
                    _ if still.is_empty() => ".".into(),
                    _ => format!("{still}, so push now, before {of} moves again."),
                };
                ("info", format!("{came} None alters what your branch changed or uses{then}"))
            }
            Verdict::Meet(all) => {
                let shown: Vec<String> = all.iter().take(3).map(|m| self.meets(m, commits, &landed.of)).collect();
                let more = if all.len() > shown.len() { format!(" (And {} more such.)", all.len() - shown.len()) } else { String::new() };
                ("warn", format!("{came} {}{more} {run}", shown.join(" ")))
            }
            Verdict::Unsure(Some((file, what, true))) => ("warn", format!("{came} Among it is {} ({what}), which can matter to any code. {run}", name(&file, 200))),
            Verdict::Unsure(Some((file, what, false))) => ("warn", format!("{came} Your branch changes {} ({what}), which can matter to what came. {run}", name(&file, 200))),
            Verdict::Unsure(None) => ("info", String::new()),
        }
    }

    /// "grouper() came as m02a changed it; your columns() uses it."
    fn meets(&self, m: &Meeting, commits: &[Commit], of: &str) -> String {
        let theirs = if m.how == How::IAltered { &m.user_file } else { &m.file };
        let touched = commits.iter().filter(|(_, files)| files.contains(theirs)).map(|(sha, _)| sha.as_str());
        let sha = altered_by(&self.root, touched, m);
        let who = sha.map(|sha| self.branch(sha, of).unwrap_or_else(|| short_sha(sha).to_string()));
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
