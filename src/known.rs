//! A failure that is known. When a command of an agent fails, the agent hears at that very step what
//! others know of it: the note that speaks of it (`noted.rs`), or else that it fails for others too,
//! on branches without the agent's change, and what became of it for them. What failed for whom is
//! kept with the worktree (`Worktree::fails`); on a machine in a cloud workspace as fingerprints, so
//! a note is matched, and a name said, only where the command failed.

use crate::broken::{covers, output, print, reached, Outcome, OWN};
use crate::engine::Engine;
use crate::failed::{masked, Failed, Test};
use crate::git::{git, GitInfo};
use crate::housekeeping::DAY;
use crate::model::*;
use crate::overlap::{ago, changed_since};
use crate::reactor::{few, few_files, is_operator};
use crate::words::{name, quote_to};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

/// A run with more failed tests than this says that much is broken, not that one test is known to fail.
const FEW: usize = 5;
/// How many failures a worktree keeps, and how many agents each.
const KEPT: usize = 16;
const MET: usize = 40;
/// How many open failures that several met make a project whose tests fail: there it is no news.
const RED: usize = 5;
/// And so do this many sessions, a fifth of those at work or more, that saw many tests fail in the last hour.
const REDS: usize = 3;
const HOUR: Ms = 3_600_000;
/// Of how many others git is asked whether they have the agent's commits, one step long.
const ASKED: usize = 4;
/// And how long after the step began: its hook is given up after 1.5 s, and all news in the answer is lost
/// with it. What others brought in (`light::WAIT`) and which commit is broken were asked before.
const LATE: std::time::Duration = std::time::Duration::from_millis(if cfg!(test) { 20_000 } else { 900 });

/// What a step says of failures, on its way to the scan that keeps it with the worktree.
#[derive(Clone, Debug)]
pub struct Step {
    by: String,
    ts: Ms,
    /// without who met it
    failed: Vec<Failure>,
    /// the test or build that this was, and whether it passed
    command: String,
    ok: bool,
    /// tests that the output says have passed: file and name
    passed: Vec<(String, String)>,
}

/// What an error is about is not there: whoever runs it sees as much, and no change made it.
fn is_the_machines(error: &str, root: &str) -> bool {
    let ours = |module: &str| {
        let top = module.split(['.', '/']).next().unwrap_or("");
        module.starts_with(['.', '/', '@']) || !top.is_empty() && ["", "src/"].iter().any(|d| std::path::Path::new(root).join(format!("{d}{top}")).exists() || std::path::Path::new(root).join(format!("{d}{top}.py")).exists())
    };
    OWN.iter().any(|o| error.contains(o)) || crate::noted::lacking(error).is_some_and(|m| !ours(m))
}

/// What failed, as it is kept and compared (on a connected machine as fingerprints), each with the
/// test as the output names it.
fn kept(engine: &Engine, root: &str, failed: &Failed, checked: Option<&Outcome>) -> Vec<(Failure, Test)> {
    let as_kept = |t: &str| if t.is_empty() || engine.edge.is_none() { t.to_string() } else { print(t) };
    let error = masked(&failed.error);
    if !failed.sure || failed.tests.len() > FEW || is_the_machines(&failed.error, root) {
        return vec![];
    }
    let one = |t: &Test, error: &str| Failure { file: as_kept(&t.file), test: as_kept(&t.name), error: as_kept(error), ..Default::default() };
    if failed.tests.is_empty() {
        // an error alone: of a test or a build, and one that names something
        let tells = checked.is_some_and(|o| !o.ok) && crate::noted::is_specific(&failed.error);
        return if tells { vec![(one(&Test::default(), &error), Test::default())] } else { vec![] };
    }
    // (of several tests it is not known whose the error is)
    let error = if failed.tests.len() == 1 { error.as_str() } else { "" };
    failed.tests.iter().filter(|t| !t.name.is_empty() || !error.is_empty()).map(|t| (one(t, error), t.clone())).collect()
}

/// Whether two are one failure: the same test, if its errors are not known to differ, or the same
/// error in the same file.
fn same(a: &Failure, b: &Failure) -> bool {
    let agree = |x: &str, y: &str| x.is_empty() || y.is_empty() || x == y;
    match (a.test.is_empty(), b.test.is_empty()) {
        (false, false) => a.test == b.test && agree(&a.file, &b.file) && agree(&a.error, &b.error),
        _ => a.file == b.file && a.error == b.error && !a.error.is_empty(),
    }
}

/// The failures of a project.
fn all<'a>(s: &'a State, repo: &'a str) -> impl Iterator<Item = &'a Failure> {
    s.worktrees.values().filter(move |w| w.repo == repo).flat_map(|w| &w.fails)
}

/// An agent's shell step has ended: remember what failed or passed, and say what is known of it.
/// `told`: whether the commit it is at is said to be broken, asked when there is no note. `unheard`: the model does not see the answer.
/// `began`: when the hook was called.
#[allow(clippy::too_many_arguments)]
pub fn step(engine: &Engine, agent: &str, at: &GitInfo, answer: &Value, failed: &Failed, checked: Option<&Outcome>, told: impl FnOnce() -> bool, unheard: bool, began: Instant) -> Option<String> {
    let now = kept(engine, &at.root, failed, checked);
    // (most steps fail at nothing, and few agents have met anything)
    let open: Vec<String> = engine.read(|s| {
        let mine = |f: &&Failure| f.met.iter().any(|m| m.over.is_none() && s.same_family(&m.by, agent));
        s.worktrees.get(&at.toplevel).into_iter().flat_map(|w| &w.fails).filter(mine).map(|f| f.test.clone()).collect()
    });
    if failed.tests.len() > FEW {
        let session = engine.read(|s| s.family_key(agent));
        engine.live.lock().unwrap().red.entry(at.repo.clone()).or_default().insert(session, now_ms());
    }
    let speaks = failed.sure && !(failed.tests.is_empty() && failed.error.is_empty());
    let note = if speaks { best_note(engine, at, agent, failed) } else { None };
    let as_kept = |t: &str| if t.is_empty() || engine.edge.is_none() { t.to_string() } else { print(t) };
    let passed = if open.iter().all(String::is_empty) { vec![] } else { crate::failed::passed(&output(answer)).filter(|(_, name)| open.contains(&as_kept(name))).map(|(file, name)| (as_kept(file), as_kept(name))).collect() };
    let ran = checked.filter(|o| !o.ok || !open.is_empty());
    if !now.is_empty() || !passed.is_empty() || ran.is_some_and(|o| o.ok) {
        // (of several that failed, the note may speak of one)
        let speaks = |n: &&Noted, t: &Test| engine.read(|s| s.memories.get(&n.id).is_some_and(|m| crate::noted::speaks(m, &Failed { tests: Vec::from_iter((!t.file.is_empty() || !t.name.is_empty()).then(|| t.clone())), error: failed.error.clone(), ..Default::default() }) > 0));
        let failed = now.iter().map(|(f, t)| Failure { note: note.as_ref().filter(|n| speaks(n, t)).map(|n| n.id.clone()).unwrap_or_default(), ..f.clone() }).collect();
        let step = Step { by: agent.into(), ts: now_ms(), failed, command: ran.map(|o| o.command.clone()).unwrap_or_default(), ok: ran.is_some_and(|o| o.ok), passed };
        engine.live.lock().unwrap().fails.entry(at.toplevel.clone()).or_default().push(step);
        engine.request_scan(&at.toplevel);
    }
    if unheard {
        return None;
    }
    let heard = Heard { engine, agent };
    // (by its test and by its error: the next output of it may show only one of them, or first the
    // error and then the test without it)
    let new = |what: &str, f: &Failure| {
        let key = |k: &str| heard_as(what, f, k);
        let keys = [&f.test, &f.error].into_iter().filter(|k| !k.is_empty()).map(|k| heard.first(&key(k)));
        let was = keys.filter(|first| !first).count() > 0;
        match (f.test.is_empty(), f.error.is_empty()) {
            (true, _) => {
                heard.first(&key("?"));
                !was
            }
            (_, true) => !was && !heard.was(&key("?")),
            _ => !was,
        }
    };
    if let Some(n) = note {
        // (its own note, or one it has read: it knows)
        let known = n.own || crate::knowledge::was_shown(engine, agent, &n.id);
        let first = heard.first(&format!("note\u{1}{}", n.id));
        // one note for one failure, however many there are of it
        let fresh = now.iter().filter(|(f, _)| new("noted", f)).count() > 0 || now.is_empty();
        if known || !first || !fresh {
            return None;
        }
        crate::knowledge::shown(engine, agent, &n.id);
        crate::delivery::said_already(engine, agent, &n.id);
        return Some(engine.read(|s| n.told(s, at, agent, failed, &now)));
    }
    if told() {
        return None;
    }
    now.iter().find_map(|(f, t)| {
        // (most who run it again hear nothing new: git is not asked for that)
        let over = || engine.read(|s| all(s, &at.repo).any(|o| same(o, f) && o.met.iter().any(|m| m.over.is_some())));
        if heard.was(&heard_as("others", f, if f.test.is_empty() { &f.error } else { &f.test })) && !over() {
            return None;
        }
        let said = others(engine, at, agent, f, near(engine, at, failed.places.iter().chain((!t.file.is_empty()).then_some(&t.file))), began)?;
        // (that it was cured is news to who heard that it is open, not the other way round)
        let fresh = new(if said.cured { "cured" } else { "others" }, f);
        if said.cured {
            new("others", f);
        }
        let what = match (t.name.is_empty(), t.file.is_empty()) {
            (false, _) => name(t.leaf(), 120),
            (true, false) => format!("{} in {}", quote_to(&failed.error, 120), name(&t.file, 120)),
            (true, true) => quote_to(&failed.error, 160),
        };
        fresh.then(|| format!("{what} {}", said.text))
    })
}

/// A failure, by its test or its error, as `Heard` knows it.
fn heard_as(what: &str, f: &Failure, by: &str) -> String {
    format!("{what}\u{1}{}\u{1}{by}", f.file)
}

/// What an agent has heard of the known failures (kept with its warnings).
struct Heard<'a> {
    engine: &'a Engine,
    agent: &'a str,
}

const HEARD: &str = "known";

impl Heard<'_> {
    fn key(&self, what: &str) -> String {
        format!("{}\u{1}{HEARD}\u{1}{what}", self.agent)
    }

    fn was(&self, what: &str) -> bool {
        self.engine.live.lock().unwrap().warned.contains_key(&self.key(what))
    }

    /// Whether it had not; from now on it has.
    fn first(&self, what: &str) -> bool {
        self.engine.live.lock().unwrap().warned.insert(self.key(what), now_ms()).is_none()
    }
}

/// The agent's context starts anew: what it heard is gone from it.
pub fn forget(engine: &Engine, agent: &str) {
    let its = format!("{agent}\u{1}{HEARD}\u{1}");
    engine.live.lock().unwrap().warned.retain(|k, _| !k.starts_with(&its));
}

// ---------------------------------------------------------------- a note that speaks of it

struct Noted {
    id: String,
    own: bool,
}

/// How much of a note is said with the failure.
const NOTE: usize = 420;

/// The note that speaks of what failed: the one that says it best.
fn best_note(engine: &Engine, at: &GitInfo, agent: &str, failed: &Failed) -> Option<Noted> {
    let now = now_ms();
    let mut words = engine.noted.lock().unwrap();
    engine.read(|s| {
        words.look_over(&s.memories);
        let here = |m: &Memory| {
            let anchored = m.anchors.iter().any(|a| crate::index::parts_of(&a.resource).is_some_and(|(repo, _)| repo == at.repo));
            anchored || m.anchors.is_empty() && m.provenance.iter().any(|by| is_operator(by) || s.agents.get(by).is_some_and(|a| a.repo.as_deref() == Some(&at.repo)))
        };
        let own = |m: &Memory| m.provenance.iter().any(|by| s.same_family(by, agent));
        let notes = words.may_speak(failed).into_iter().filter_map(|id| s.memories.get(id)).filter(|m| m.live() && here(m));
        let speaks = notes.map(|m| (crate::noted::speaks(m, failed), m)).filter(|(how, _)| *how > 0);
        // (of two that are as good, the one that says more)
        let rank = |(how, m): &(u8, &Memory)| (*how, m.status == "active", (crate::memory::prior(m, now) * 20.0) as i64, m.body.len().min(NOTE));
        let (_, m) = speaks.max_by_key(rank)?;
        Some(Noted { id: m.id.clone(), own: own(m) })
    })
}

impl Noted {
    /// "There is a note on this failure of test_x, m1b2 by claude · t06, 3 min ago, 4 others met it: …"
    fn told(&self, s: &State, at: &GitInfo, agent: &str, failed: &Failed, now: &[(Failure, Test)]) -> String {
        let Some(m) = s.memories.get(&self.id) else { return String::new() };
        let of_it: Vec<&Failure> = all(s, &at.repo).filter(|f| f.note == m.id || now.iter().any(|(n, _)| same(n, f))).collect();
        let mut met: BTreeSet<String> = all(s, &at.repo).filter(|f| of_it.iter().any(|o| same(o, f))).flat_map(|f| &f.met).map(|x| s.family_key(&x.by)).collect();
        met.remove(&s.family_key(agent));
        let by = m.provenance.first().map(|a| s.agent_label(a)).unwrap_or_default();
        let others = match met.len() {
            0 | 1 => String::new(),
            n => format!(", {n} others met it"),
        };
        let stale = if m.status == "stale" { " (STALE: verify)" } else { "" };
        let text = if m.body.is_empty() { m.title.clone() } else { format!("{}: {}", m.title.trim_end_matches(['.', ':']), m.body) };
        let rest = if text.chars().count() > NOTE { format!(" (state_recall {} has the rest)", m.id) } else { String::new() };
        let what = failed.tests.iter().find(|t| !t.name.is_empty() && crate::noted::speaks(m, &Failed { tests: vec![(*t).clone()], ..Default::default() }) > 0);
        let what = what.map(|t| format!(" of {}", name(t.leaf(), 120))).unwrap_or_default();
        format!("There is a note on this failure{what}, {} by {by}, {}{others}{stale}: {}{rest}", m.id, ago(now_ms() - m.created), quote_to(&text, NOTE))
    }
}

/// How many sessions met what each note speaks of.
pub fn met_by_note(s: &State) -> BTreeMap<&str, usize> {
    let mut who: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let noted: Vec<(&str, &Failure)> = s.worktrees.values().flat_map(|w| w.fails.iter().map(|f| (w.repo.as_str(), f))).collect();
    for (repo, f) in noted.iter().filter(|(_, f)| !f.note.is_empty()) {
        // (some met it before there was a note)
        let met = noted.iter().filter(|(r, o)| r == repo && same(f, o)).flat_map(|(_, o)| &o.met);
        who.entry(&f.note).or_default().extend(met.map(|m| s.family_key(&m.by)));
    }
    who.into_iter().map(|(note, who)| (note, who.len())).collect()
}

// ---------------------------------------------------------------- others who met it

struct Said {
    text: String,
    cured: bool,
}

/// Someone else who met the failure.
struct Other {
    label: String,
    met: Met,
    /// both changed a file that the failure may come from
    alike: bool,
}

/// What others have to do with a failure of `agent`'s, if theirs cannot come of its change: they are
/// in another folder, at a commit that has none of its commits, and did not change the same file that
/// the test is in, takes from or names.
fn others(engine: &Engine, at: &GitInfo, agent: &str, f: &Failure, near: BTreeSet<String>, began: Instant) -> Option<Said> {
    let now = now_ms();
    let reds = reds(engine, &at.repo);
    let (mut met, mine, touched, red) = engine.read(|s| {
        let mut met: BTreeMap<String, Met> = BTreeMap::new();
        for m in all(s, &at.repo).filter(|o| same(f, o)).flat_map(|o| &o.met).filter(|m| m.ts > now - DAY && !s.same_family(&m.by, agent)) {
            // (a session counts once: what it found out last, since it first met it)
            let known = met.entry(s.family_key(&m.by)).or_insert_with(|| m.clone());
            if m.over.is_some() && known.over.is_none() {
                known.over = m.over.clone();
            }
            known.ts = known.ts.min(m.ts);
        }
        if met.is_empty() {
            return (vec![], vec![], false, false);
        }
        let ours: Vec<&String> = near.iter().filter(|r| changed(s, agent, &at.repo, r)).collect();
        let elsewhere = |m: &Met| s.agents.get(&m.by).is_some_and(|a| a.worktree.as_deref() != Some(&at.toplevel));
        let met: Vec<Other> = met.into_values().filter(elsewhere).map(|m| Other { label: s.agent_label(&m.by), alike: ours.iter().any(|r| changed(s, &m.by, &at.repo, r)), met: m }).collect();
        let mine: Vec<(String, Ms)> = s.commits.iter().filter(|c| c.repo == at.repo && c.agent.as_ref().is_some_and(|a| s.same_family(a, agent))).take(20).map(|c| (c.sha.clone(), c.ts)).collect();
        (met, mine, !ours.is_empty(), is_red(s, &at.repo, reds) || met_by_many(s, &at.repo, 2).len() > RED)
    });
    // (an error that names a file the agent works on is its own until it knows better)
    if red || touched && f.test.is_empty() {
        return None;
    }
    met.retain(|o| !o.alike);
    met.sort_by_key(|o| o.met.ts);
    // who met it before the agent had committed anything cannot have its change; of others git knows,
    // where their commit is here, and where the agent's never left this repository
    let first = mine.iter().map(|(_, ts)| *ts).min().unwrap_or(Ms::MAX);
    let shas: Vec<&str> = mine.iter().map(|(sha, _)| sha.as_str()).collect();
    let kept_here = std::cell::OnceCell::new();
    let kept_here = || *kept_here.get_or_init(|| git(&at.root, &[&["rev-list"], &shas[..], &["--not", "--remotes"]].concat()).is_some_and(|l| shas.iter().all(|sha| l.lines().any(|c| c == *sha))));
    let mut asked = 0;
    met.retain(|o| {
        if o.met.ts < first {
            return true;
        }
        asked += 1;
        let has = |commits: &[&str]| !reached(engine, &at.root, &o.met.commit, commits.iter().copied().collect()).is_empty();
        asked <= ASKED && began.elapsed() < LATE && !o.met.commit.is_empty() && if has(&[&o.met.commit]) { !has(&shas) } else { kept_here() }
    });
    let since = met.first()?.met.ts;
    let names: Vec<String> = met.iter().map(|o| o.label.clone()).collect();
    let branches = if met.len() == 1 { "a branch that has" } else { "branches that have" };
    let mut text = format!("fails for {} too (first {}), on {branches} none of your changes", few(&names), ago(now - since));
    // what it did about it, or that nothing was done
    let cured = met.iter().filter_map(|o| Some((o, o.met.over.as_ref()?))).max_by_key(|(o, v)| (!v.files.is_empty() || v.commit != o.met.commit, v.ts));
    match cured {
        Some((o, over)) => {
            let how = match (over.files.is_empty(), over.commit == o.met.commit || over.commit.is_empty()) {
                (false, _) => format!("after changes to {}", few_files(&over.files)),
                (true, false) => format!("at commit {}", over.commit.get(..7).unwrap_or(&over.commit)),
                (true, true) => "with nothing changed, so it may come and go".into(),
            };
            text += &format!(". It passed again for {} {}, {how}.", o.label, ago(now - over.ts));
        }
        // (two who changed other things, and it still fails: nothing of what this agent did)
        None if met.len() > 1 && !touched => text += ": it probably does not come from them. It is still open.",
        None => text += ". It is still open.",
    }
    Some(Said { text, cured: cured.is_some() })
}

/// The sessions that saw many tests fail in the last hour, by what this machine knows since it started.
pub fn reds(engine: &Engine, repo: &str) -> usize {
    let now = now_ms();
    engine.live.lock().unwrap().red.get(repo).map_or(0, |by| by.values().filter(|t| now - **t < HOUR).count())
}

/// Whether many tests fail here for whoever runs them all, as in a project that is still being built.
pub fn is_red(s: &State, repo: &str, reds: usize) -> bool {
    let now = now_ms();
    let at_work = || s.agents.values().filter(|a| a.repo.as_deref() == Some(repo) && !a.is_subagent() && now - a.last_seen < HOUR).count();
    reds >= REDS && reds * 5 >= at_work()
}

/// Whether a file is part of an agent's work: in a commit of its own, not committed in its folder, or
/// just written. (Who writes a file is less: a merge writes the work of others.)
fn changed(s: &State, agent: &str, repo: &str, resource: &str) -> bool {
    let path = crate::index::path_of(resource);
    let committed = || s.commits.iter().any(|c| c.repo == repo && c.agent.as_deref() == Some(agent) && c.files.iter().any(|f| f == path));
    let dirty = || s.agents.get(agent).and_then(|a| s.worktrees.get(a.worktree.as_ref()?)).is_some_and(|w| w.dirty.iter().any(|d| d.path == path));
    let just_now = || s.touches.get(resource).and_then(|t| t.get(agent)).is_some_and(|t| t.last_write > now_ms() - JUST_NOW);
    dirty() || committed() || just_now()
}

/// How long the scan may take to see an edit.
const JUST_NOW: Ms = 5_000;

/// Whether what failed in a run at a commit (`broken.rs`) fails without that commit too: others met
/// it where that is not in the history. Then the commit is not what is broken.
pub fn elsewhere(engine: &Engine, at: &GitInfo, run: &Run) -> bool {
    let commits: BTreeSet<String> = engine.read(|s| {
        let here = |m: &Met| m.by == run.by && m.commit == run.commit && m.command == run.command;
        let Some(f) = all(s, &at.repo).find(|f| f.met.iter().any(here)) else { return BTreeSet::new() };
        all(s, &at.repo).filter(|o| same(f, o)).flat_map(|f| &f.met).map(|m| m.commit.clone()).filter(|c| !c.is_empty() && *c != run.commit).take(ASKED).collect()
    });
    commits.iter().any(|c| {
        let has = |commit: &str| !reached(engine, &at.root, c, [commit].into()).is_empty();
        has(c) && !has(&run.commit)
    })
}

/// The files a failure may come from: the one the test is in, those it imports, and those that the
/// output names.
fn near<'a>(engine: &Engine, at: &GitInfo, places: impl Iterator<Item = &'a String>) -> BTreeSet<String> {
    let mut near: BTreeSet<String> = places.map(|p| crate::index::file_res(&at.repo, p)).collect();
    let idx = engine.index.read().unwrap();
    let imported: Vec<String> = near.iter().filter_map(|r| idx.get(r, &at.toplevel)).flat_map(|i| &i.imports).map(|p| crate::index::file_res(&at.repo, p)).collect();
    near.extend(imported);
    near
}

// ---------------------------------------------------------------- what the human sees

/// A failure that several sessions met and that is not over for them.
pub struct Open<'a> {
    pub failure: &'a Failure,
    /// who met it, one for each session, the first one first
    pub by: Vec<&'a Met>,
    pub note: &'a str,
}

/// The failures that `n` sessions or more have open, where nobody got it to pass by a change.
pub fn met_by_many<'a>(s: &'a State, repo: &'a str, n: usize) -> Vec<Open<'a>> {
    let since = now_ms() - DAY;
    let mut groups: Vec<Vec<&Failure>> = Vec::new();
    for f in all(s, repo) {
        match groups.iter_mut().find(|g| g.iter().any(|o| same(o, f))) {
            Some(g) => g.push(f),
            None => groups.push(vec![f]),
        }
    }
    let open = groups.into_iter().filter_map(|g| {
        let mut met: Vec<&Met> = g.iter().flat_map(|f| &f.met).filter(|m| m.ts > since).collect();
        met.sort_by_key(|m| m.ts);
        if met.iter().any(|m| m.over.as_ref().is_some_and(|o| !o.files.is_empty() || o.commit != m.commit)) {
            return None;
        }
        let mut seen = BTreeSet::new();
        met.retain(|m| m.over.is_none() && seen.insert(s.family_key(&m.by)));
        // (the one that says most of it)
        let failure = g.iter().copied().max_by_key(|f| (!f.test.is_empty(), !f.file.is_empty(), !f.error.is_empty()))?;
        let note = g.iter().map(|f| f.note.as_str()).find(|n| !n.is_empty()).unwrap_or("");
        (met.len() >= n).then_some(Open { failure, by: met, note })
    });
    open.collect()
}

impl Failure {
    /// What failed, for a line; None where only its fingerprint is here.
    pub fn title(&self) -> Option<String> {
        let sealed = |t: &str| t.starts_with('#');
        if sealed(&self.test) || sealed(&self.file) || sealed(&self.error) {
            return None;
        }
        Some(match (self.test.is_empty(), self.file.is_empty()) {
            (false, false) => name(&format!("{}::{}", self.file, self.test), 160),
            (false, true) => name(&self.test, 160),
            (true, false) => format!("{} in {}", quote_to(&self.error, 120), name(&self.file, 160)),
            (true, true) => quote_to(&self.error, 160),
        })
    }
}

// ---------------------------------------------------------------- kept with the worktree

/// The failures a worktree keeps after a scan that found it at `head`: those it had, and what its
/// agents met since.
pub fn keep(engine: &Engine, at: &GitInfo, had: &[Failure], head: &str) -> Vec<Failure> {
    let steps = engine.live.lock().unwrap().fails.remove(&at.toplevel).unwrap_or_default();
    // (the notes are read here, where nobody waits for it)
    let mut words = engine.noted.lock().unwrap();
    engine.read(|s| words.look_over(&s.memories));
    drop(words);
    let mut fails = had.to_vec();
    for step in steps {
        let mine = |m: &Met| m.by == step.by;
        for f in &step.failed {
            let new = || Met { by: step.by.clone(), ts: step.ts, commit: head.into(), command: step.command.clone(), over: None };
            let Some(known) = fails.iter_mut().find(|o| same(o, f)) else {
                fails.push(Failure { met: vec![new()], ..f.clone() });
                continue;
            };
            for (has, now) in [(&mut known.file, &f.file), (&mut known.test, &f.test), (&mut known.error, &f.error), (&mut known.note, &f.note)] {
                if has.is_empty() {
                    *has = now.clone();
                }
            }
            match known.met.iter_mut().find(|m| mine(m)) {
                Some(m) if m.over.is_some() => *m = new(),
                // (a command that tells when it passes is worth more than a script)
                Some(m) if m.command.is_empty() && !step.command.is_empty() => (m.command, m.commit) = (step.command.clone(), head.into()),
                Some(_) => {}
                None => known.met.push(new()),
            }
            let more = known.met.len().saturating_sub(MET);
            known.met.drain(..more);
        }
        let passes = |f: &Failure, m: &Met| !step.command.is_empty() && (!m.command.is_empty() && covers(&step.command, &m.command) || runs_only(&step.command, &f.file));
        let over = |f: &Failure, m: &Met| step.ok && passes(f, m) || !f.test.is_empty() && step.passed.iter().any(|(file, test)| *test == f.test && (file.is_empty() || f.file.is_empty() || *file == f.file));
        for f in &mut fails {
            let i = f.met.iter().position(|m| mine(m) && m.over.is_none() && m.ts < step.ts).filter(|i| over(f, &f.met[*i]));
            if let Some(m) = i.map(|i| &mut f.met[i]) {
                let of = format!("file:{}/", at.repo);
                let files = engine.read(|s| changed_since(s, &step.by, m.ts).filter(|(r, ts)| *ts <= step.ts && r.starts_with(&of) && changed(s, &step.by, &at.repo, r)).map(|(r, _)| r.clone()).take(6).collect());
                m.over = Some(Over { ts: step.ts, commit: head.into(), files });
            }
        }
    }
    keep_last(&mut fails);
    fails
}

/// Whether a command runs the tests of this file, all of them and no others: what comes before them
/// in one process may be why they pass.
fn runs_only(command: &str, file: &str) -> bool {
    const PART: &[&str] = &["-k", "-t", "--deselect", "--lf", "--last-failed"];
    let words = || command.split(' ').skip(1);
    !file.is_empty() && words().any(|w| w == file) && !words().any(|w| w != file && (w.starts_with('#') || w.contains('/') || w.ends_with(".py")) || w.contains("::") || PART.contains(&w.split('=').next().unwrap_or(w)))
}

fn last(f: &Failure) -> Ms {
    f.met.iter().map(|m| m.over.as_ref().map_or(m.ts, |o| o.ts)).max().unwrap_or(0)
}

fn keep_last(fails: &mut Vec<Failure>) {
    let old = now_ms() - 7 * DAY;
    fails.retain(|f| last(f) > old);
    if fails.len() > KEPT {
        fails.sort_by_key(last);
        fails.drain(..fails.len() - KEPT);
    }
}

/// Take over what a worktree that is gone knew: who met what is known in, or by a note, or by others.
pub fn inherit(fails: &mut Vec<Failure>, theirs: Vec<Failure>) {
    for f in theirs {
        match fails.iter_mut().find(|o| same(o, &f)) {
            Some(known) => {
                let new = f.met.into_iter().filter(|m| !known.met.iter().any(|k| k.by == m.by)).collect::<Vec<_>>();
                known.met.extend(new);
                if known.note.is_empty() {
                    known.note = f.note;
                }
            }
            None => fails.push(f),
        }
    }
    keep_last(fails);
}

/// For the title of an item: `claude · t05, claude · t09 and 3 more`.
pub fn who(s: &State, by: &[&Met]) -> String {
    few(&by.iter().map(|m| s.agent_label(&m.by)).collect::<Vec<_>>())
}
