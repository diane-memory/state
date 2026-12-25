//! A piece of code that is called back. Somebody finds that a function others already build on is
//! wrong; State finds whose work has it in it, tells exactly those, and goes on telling whoever begins
//! to use or copy it later, until the recall is closed.
//!
//! A recall is bound to the code, not to a path: to the prints of the function (`syntax/functions.rs`).
//! Where the function was changed, or the change was pulled, it is over by itself; a copy under another
//! name in another file is still the same code. What a recall says of an agent is said of its own work: what
//! its copy has and the commit it began from had not, in files it wrote. What was there before is nobody's, and is
//! listed for the human.
//!
//! Two ways lead to an agent. When the recall is made, the whole index is looked over (`survey`),
//! outside the locks that a hook waits for. After that the machine that has a file says with each edit
//! what of recalled code it began to use or copy (`begins`, `Body::Touched::recalled`), and the reactor
//! makes the notice (`met`).

use crate::analyze::FileInfo;
use crate::engine::{short, Engine};
use crate::index::functions::Version;
use crate::index::{parts_of, path_of, Index};
use crate::model::*;
use crate::overlap::one_party;
use crate::reactor::{is_operator, live, notify, said};
use crate::syntax::functions::{last_name, likeness, Func, ALIKE, MIN_COPY, SCHEME};
use crate::words::{name, quote, quote_to};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

mod calls;
mod state;
#[cfg(test)]
mod tests;

pub use state::{Closed, Part, Print, Recall, KIND};

pub use calls::{close, list, named_here, open, show};

/// So many recalls are open at a time, and so many of one session: each edit is held against all.
const MOST_OPEN: usize = 100;
const MOST_OF_ONE: usize = 10;

/// The longest reason: it goes to everyone concerned, as a quotation.
const WHY: usize = 600;

/// How often what nobody's edit said is looked for: a file that a script wrote, a copy indexed late.
const LOOK_AGAIN: Ms = 5 * 60_000;

impl Part {
    /// The text in this place was the recalled one, or like it: `self` says that it is like it now.
    fn was(&self, o: &Part) -> bool {
        self.how == "alike" && o.how != "uses" && (&self.worktree, &self.file, &self.name) == (&o.worktree, &o.file, &o.name)
    }

    /// The same as `o` was in a file that this one took the place of.
    fn moved_from(&self, o: &Part) -> bool {
        let same = self.how == o.how || self.how == "copy" && o.how == "has";
        same && (&self.name, &self.of) == (&o.name, &o.of)
    }

    /// The same place in any worktree.
    fn place(&self) -> (&str, &str, &str, &str) {
        (&self.file, &self.name, &self.how, &self.of)
    }

    /// `tryAgain in src/util.ts is a copy of it`.
    fn says(&self) -> String {
        let file = short(&self.file);
        let what = if self.name.is_empty() { file.clone() } else { format!("{} in {file}", name(&self.name, 100)) };
        match self.how.as_str() {
            "has" => format!("{file} has it"),
            "copy" => format!("{what} is a copy of it"),
            "alike" => format!("{what} is a changed copy of it"),
            _ if !self.of.is_empty() => format!("{what} uses its copy {}", name(&self.of, 100)),
            _ => format!("{what} uses it"),
        }
    }
}

fn hex(h: u64) -> String {
    format!("{h:016x}")
}

impl Recall {
    fn of(resource: &str, f: &Func) -> Recall {
        let print = Print { scheme: SCHEME, tokens: f.tokens, exact: hex(f.exact), shape: hex(f.shape), sketch: f.sketch.to_vec() };
        Recall { resource: resource.into(), name: f.name.clone(), line: f.line, print, ..Default::default() }
    }

    /// The same without whom it was told, which may be long: this is copied with every edit.
    fn untold(&self) -> Recall {
        let Recall { id, resource, name, line, why, by, created, print, closed, told: _, heard: _ } = self;
        let (id, resource, name, why, by) = (id.clone(), resource.clone(), name.clone(), why.clone(), by.clone());
        Recall { id, resource, name, line: *line, why, by, created: *created, print: print.clone(), closed: closed.clone(), ..Default::default() }
    }

    fn label(&self) -> String {
        format!("{} in {}", name(&self.name, 100), short(&self.resource))
    }
}

// ---------------------------------------------------------------- the notices

/// An edit of `agent` began to use or copy recalled code: it hears so, if it was not told of that yet.
pub fn met(s: &State, agent: &str, recalled: &[Part], out: &mut Vec<Body>) {
    let ids: BTreeSet<&String> = recalled.iter().map(|p| &p.recall).collect();
    for r in ids.into_iter().filter_map(|id| s.recalls.get(id)).filter(|r| r.is_open()) {
        // (a machine says it of its own agents: as much as one edit can hold)
        let parts = recalled.iter().filter(|p| p.recall == r.id).take(50).cloned().collect();
        // (it wrote this itself, whoever beside it was told of what was there before)
        out.extend(notice(s, r, agent, parts, |a| a == agent));
    }
}

/// Whether `agent` knows of the recall without State, for what is in the folder `at`: it made it, or it is of the
/// session that did and works in that one's folder. A subagent in a folder of its own knows as little as any
/// other session: nobody tells tens of them but State.
fn made_it(s: &State, r: &Recall, agent: &str, at: &String) -> bool {
    one_party(s, &r.by, s.agents.get(&r.by).and_then(|a| a.worktree.as_ref()), agent, Some(at))
}

/// What `agent` is told of its `parts`, but for those that somebody was told of who `counts`. None: nothing
/// is left of them, or the recall is its own.
fn notice(s: &State, r: &Recall, agent: &str, mut parts: Vec<Part>, counts: impl Fn(&str) -> bool) -> Option<Body> {
    // (a copy that was changed since it was told is seen to, not found anew)
    // (nor does who never read it, and it was taken back, know anything)
    let has_it = |a: &String| r.heard.contains(a) || s.pending_for(a).iter().any(|n| n.kind == KIND && n.refs.first() == Some(&r.id));
    let knows = |p: &Part| r.told.iter().any(|(a, told)| counts(a) && told.iter().any(|t| t.is(p) || p.was(t)) && has_it(a));
    parts.retain(|p| !knows(p) && !made_it(s, r, agent, &p.worktree));
    if parts.is_empty() || !live(s, agent) || is_operator(agent) {
        return None;
    }
    // what still waits for it goes in the same line
    let waits = s.pending_for(agent).into_iter().find(|n| n.kind == KIND && n.refs.first() == Some(&r.id));
    let key = waits.map(|n| n.key.clone()).unwrap_or_else(|| format!("{KIND}:{}:{}", r.id, r.told.get(agent).map_or(0, Vec::len)));
    let mut all: Vec<Part> = waits.map(|n| n.parts.clone()).unwrap_or_default();
    all.extend(parts);
    let who = if is_operator(&r.by) { "Your human".to_string() } else { s.agent_label(&r.by) };
    let mine = crate::replies::first(&all.iter().map(Part::says).collect::<Vec<_>>(), 4, "; ");
    let text = format!("{who} recalled {}: {}. In your work {mine}. Change or replace it there and build no more on it; State sees when that is done. ({})", r.label(), quote_to(&r.why, WHY), r.id);
    let files: BTreeSet<&String> = all.iter().map(|p| &p.file).collect();
    let refs = std::iter::once(&r.id).chain(files).cloned().collect();
    let body = match notify(agent, KIND, "high", text, refs, key) {
        Body::Notified { n } => Body::Notified { n: Notification { parts: all, ..n } },
        other => other,
    };
    Some(said(&r.by, body))
}

/// A recall is over: what was not read yet is taken back, and who has it in its work and read of it
/// hears that it need not change it any more.
pub fn over(s: &State, id: &str, out: &mut Vec<Body>) {
    let Some(r) = s.recalls.get(id) else { return };
    let unread: Vec<&Notification> = s.notifications.values().filter(|n| !n.acked && n.kind == KIND && n.refs.first() == Some(&r.id)).collect();
    out.extend(unread.iter().map(|n| notify(&n.agent, "withdrawn", "info", String::new(), vec![], n.key.clone())));
    let note = r.closed.as_ref().map(|c| c.note.as_str()).filter(|n| !n.trim().is_empty()).map(|n| format!(": {}", quote(n))).unwrap_or_default();
    for a in r.heard.iter().filter(|a| live(s, a)) {
        let text = format!("The recall of {} is over{note}. ({id})", r.label());
        out.push(said(&r.closed.as_ref().map(|c| c.by.clone()).unwrap_or_default(), notify(a, "recall_over", "info", text, vec![r.resource.clone()], format!("{KIND}-over:{id}"))));
    }
}

// ---------------------------------------------------------------- recalled code in one file

/// How a function of the file `res` is the recalled one, if it is: `has`, `copy` or `alike`, and how much of it.
fn is_it(r: &Recall, shape: u64, res: &str, f: &Func) -> Option<(&'static str, f32)> {
    let origin = res == r.resource && f.name == r.name;
    if f.shape == shape {
        let same_name = || last_name(&f.name) == last_name(&r.name) && hex(f.exact) == r.print.exact && f.tokens >= MIN_COPY / 2;
        return if origin { Some(("has", 1.0)) } else { (f.tokens >= MIN_COPY || same_name()).then_some(("copy", 1.0)) };
    }
    let part = if origin { 0.0 } else { likeness(&f.sketch, &r.print.sketch) };
    (part >= ALIKE).then_some(("alike", part))
}

/// The recalled code in a file's own functions.
fn own<'a>(r: &Recall, res: &str, file: &'a FileInfo) -> Vec<(&'static str, f32, &'a Func)> {
    let Ok(shape) = u64::from_str_radix(&r.print.shape, 16) else { return vec![] };
    if r.print.scheme != SCHEME {
        return vec![];
    }
    // (where the function itself is gone from its file, one that is like it is what became of it: it was
    // changed, and has another name)
    let renamed = res == r.resource && file.function(&r.name).is_none();
    let all = file.functions().unwrap_or_default().iter().filter_map(|f| is_it(r, shape, res, f).map(|(how, part)| (how, part, f)));
    all.filter(|(how, ..)| !(renamed && *how == "alike")).collect()
}

fn part(r: &Recall, wt: &str, res: &str, how: &str, name: &str) -> Part {
    Part { recall: r.id.clone(), worktree: wt.into(), file: res.into(), name: name.into(), how: how.into(), ..Default::default() }
}

/// The uses in `file` of the function `f` of `at`, as parts.
fn uses(r: &Recall, wt: &str, res: &str, file: &FileInfo, at: &str, there: &FileInfo, f: &Func, taken: Option<&BTreeSet<String>>) -> Vec<Part> {
    let Some(names) = Index::users(res, file, at, there, f, taken) else { return vec![] };
    let of = if last_name(&f.name) == last_name(&r.name) { String::new() } else { f.name.clone() };
    let names = if names.is_empty() { vec![String::new()] } else { names };
    names.iter().map(|n| Part { of: of.clone(), ..part(r, wt, res, "uses", n) }).collect()
}

/// What of recalled code this version of the file `res` has or uses in the worktree `wt`, and how much of
/// it each part is.
fn parts_in(idx: &Index, r: &Recall, res: &str, file: &FileInfo, wt: &str) -> Vec<(Part, f32)> {
    parts_of_version(idx, r, res, file, wt, false)
}

/// The same of what the file said before. The file that it took recalled code from may be gone there by
/// now, moved to another place: then it is as other worktrees have it.
fn parts_before(idx: &Index, r: &Recall, res: &str, file: &FileInfo, wt: &str) -> Vec<Part> {
    parts_of_version(idx, r, res, file, wt, true).into_iter().map(|(p, _)| p).collect()
}

fn parts_of_version(idx: &Index, r: &Recall, res: &str, file: &FileInfo, wt: &str, before: bool) -> Vec<(Part, f32)> {
    let mut out: Vec<(Part, f32)> = Vec::new();
    for (how, much, f) in own(r, res, file) {
        let shape = if how == "alike" { hex(f.shape) } else { String::new() };
        out.push((Part { shape, ..part(r, wt, res, how, &f.name) }, much));
        if how != "alike" {
            out.extend(uses(r, wt, res, file, res, file, f, None).into_iter().map(|p| (p, 1.0)));
        }
    }
    for (at, taken) in idx.takes_from(res, file, wt).into_iter().filter(|(at, _)| at != res) {
        let elsewhere = || idx.each_version(&at).find(|f| before && own(r, &at, f).iter().any(|(how, ..)| *how != "alike"));
        let Some(there) = idx.get(&at, wt).map(|f| idx.known(&at, f)).or_else(elsewhere) else { continue };
        // (the files of one Go package call each other by the bare name)
        let together = crate::imports::package_of(path_of(res)).is_some_and(|p| Some(p) == crate::imports::package_of(path_of(&at)));
        for (_, _, f) in own(r, &at, there).into_iter().filter(|(how, ..)| *how != "alike") {
            out.extend(uses(r, wt, res, file, &at, there, f, Some(&taken).filter(|_| !together)).into_iter().map(|p| (p, 1.0)));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    // (a method that calls itself through another of its copies is a copy, not a user)
    let has: HashSet<String> = out.iter().filter(|(p, _)| p.how != "uses").map(|(p, _)| p.name.clone()).collect();
    out.retain(|(p, _)| p.how != "uses" || !has.contains(&p.name));
    out
}

/// The other forms that the function has where it was called back: repaired ones, or older.
fn other_forms(idx: &Index, r: &Recall) -> Vec<Func> {
    let all = idx.versions(&r.resource);
    all.iter().filter_map(|v| v.file.function(&r.name)).filter(|f| hex(f.shape) != r.print.shape).cloned().collect()
}

/// Whether a text that is `much` like the recalled one is more like it than like any other form of it:
/// a copy of the repaired version is none of the recalled one.
fn nearest(f: &Func, much: f32, others: &[Func]) -> bool {
    others.iter().all(|o| f.shape != o.shape && f.alike(o) < much)
}

/// What of recalled code the edit of `agent` that made `new` out of `old` began to use or copy. Asked with
/// every edit, so it costs a look at the open recalls while there are none for this repository.
///
/// (The scan may have read the file before the hook came to say whose edit it was: then `old` is what
/// the file says now, and what it said before is asked of git.)
pub fn begins(engine: &Engine, agent: &str, wt: &str, res: &str, old: Option<&FileInfo>, new: &FileInfo) -> Vec<Part> {
    if new.functions().is_none() {
        return vec![];
    }
    let open: Vec<Recall> = engine.read(|s| s.open_recalls(res).map(Recall::untold).collect());
    let mut out = Vec::new();
    let mut committed: Option<Option<FileInfo>> = None;
    for r in &open {
        let mut idx = engine.index.read().unwrap();
        let mut now = parts_in(&idx, r, res, new, wt);
        if now.is_empty() {
            continue;
        }
        let mut old = old;
        if old.is_some_and(|o| o.hash == new.hash) {
            drop(idx);
            old = committed.get_or_insert_with(|| at_head(&engine.real(wt), path_of(res))).as_ref();
            idx = engine.index.read().unwrap();
        }
        // (a copy that gets another text is being repaired: it does not begin to be one)
        match old {
            Some(o) => {
                let before = parts_before(&idx, r, res, o, wt);
                now.retain(|(p, _)| !before.iter().any(|b| b.place() == p.place() || p.was(b)));
            }
            None => {
                let before = under_another_name(engine, &idx, r, res, new, wt);
                now.retain(|(p, _)| !before.iter().any(|b| p.moved_from(b)));
            }
        }
        if now.iter().any(|(p, _)| p.how == "alike") {
            let others = other_forms(&idx, r);
            drop(idx);
            let read = engine.read(|s| s.touches.get(&r.resource).is_some_and(|by| by.iter().any(|(a, t)| t.last_read > 0 && s.same_family(a, agent)))) || crate::observe::overlay(engine, agent, "read", &r.resource) > 0;
            now.retain(|(p, much)| p.how != "alike" || read && new.function(&p.name).is_some_and(|f| nearest(f, *much, &others)));
        }
        out.extend(now.into_iter().map(|(p, _)| p));
    }
    out
}

/// What a file says in the last commit there.
fn at_head(root: &str, rel: &str) -> Option<FileInfo> {
    Some(crate::observe::analyze_text(Path::new(root), rel, &crate::git::git(root, &["show", &format!("HEAD:{rel}")])?))
}

/// What of it was in the file that a new one, `res`, took the place of in the worktree `wt`: one that has some of the
/// same functions and is gone from the disk. (`git mv`: what the agent did not write is not its work.)
fn under_another_name(engine: &Engine, idx: &Index, r: &Recall, res: &str, new: &FileInfo, wt: &str) -> Vec<Part> {
    let has: HashSet<(&str, u64)> = new.functions().unwrap_or_default().iter().map(|f| (f.name.as_str(), f.exact)).collect();
    let alike = |f: &FileInfo| f.hash == new.hash || f.functions().unwrap_or_default().iter().any(|f| has.contains(&(f.name.as_str(), f.exact)));
    let root = engine.real(wt);
    let gone = |o: &str| !Path::new(&root).join(path_of(o)).exists();
    let before = idx.held_by(parts_of(res).map(|x| x.0).unwrap_or(""), wt).filter(|(o, f)| *o != res && alike(f) && gone(o));
    before.flat_map(|(o, f)| parts_before(idx, r, o, f, wt)).collect()
}

// ---------------------------------------------------------------- the whole repository

/// Where the recalled code is, and whose work has it in it.
#[derive(Default)]
struct Survey {
    /// the copies by whether the function has this form there: (worktree, whether); one that is not in
    /// the list has no such function
    forms: BTreeMap<String, bool>,
    /// copies with files whose functions are not known here
    unknown: BTreeSet<String>,
    concerned: BTreeMap<String, Vec<Part>>,
    /// a text that is only like it: (whose, it, how much)
    alike: Vec<(Option<String>, Part, f32)>,
    /// they read it and have nothing of it
    readers: Vec<String>,
    /// at work in the repository, and it is nothing to them
    others: usize,
    /// what was there when the agents came: on the base branch
    main: Vec<Part>,
    /// no copy of the base branch is known, nor its git: `main` is what no agent wrote
    no_base: bool,
    /// in the work of a session that is over, or of nobody State knows
    left: Vec<(Option<String>, Part)>,
    /// copies that only have it from an older state of the base branch, which has it no more
    behind: BTreeSet<String>,
    /// git took too long to say whether what these have is their own work: they are told by a later look
    late: BTreeSet<String>,
    /// everything that was found, wherever it is
    all: Vec<Part>,
    /// when the look began
    began: Ms,
    /// the worktrees of the repository, also those that no scan has listed
    trees: BTreeMap<String, Worktree>,
}

/// The worktrees of a repository that the log knows, and of the folders in `places` those that only the index does.
fn worktrees<'a>(engine: &Engine, repo: &str, places: impl Iterator<Item = &'a String>) -> BTreeMap<String, Worktree> {
    let mut out: BTreeMap<String, Worktree> = engine.read(|s| s.worktrees.values().filter(|w| w.repo == repo).map(|w| (w.path.clone(), w.clone())).collect());
    for p in places {
        if out.contains_key(p) || engine.remote || !engine.here(p) {
            continue;
        }
        let Some(i) = engine.git_info(&engine.real(p)) else { continue };
        let base = crate::git::base_branch(&i.root);
        out.insert(p.clone(), Worktree { path: p.clone(), repo: i.repo, branch: i.branch, base, ..Default::default() });
    }
    out
}

/// Whether a worktree is on the branch that work is merged into.
fn on_base(w: &Worktree) -> bool {
    !w.base.is_empty() && !w.detached() && (w.branch == w.base || w.base.ends_with(&format!("/{}", w.branch)))
}

/// The index, read for a long look over all of it. Whoever wrote a file waits for the reader, and with it the step
/// of an agent: so it is let go again and again.
struct Look<'a> {
    engine: &'a Engine,
    held: Option<(std::sync::RwLockReadGuard<'a, Index>, std::time::Instant)>,
    /// how often it was let go: what was seen before may be another by now
    turn: u32,
}

impl<'a> Look<'a> {
    const HOLD: Duration = Duration::from_micros(500);

    fn over(engine: &'a Engine) -> Look<'a> {
        Look { engine, held: None, turn: 0 }
    }

    fn index(&mut self) -> &Index {
        if self.held.as_ref().is_some_and(|(_, since)| since.elapsed() > Look::HOLD) {
            self.held = None;
            self.turn += 1;
            // (or this thread has it again before the one that waits is awake)
            std::thread::sleep(Look::HOLD / 2);
        }
        let engine = self.engine;
        &self.held.get_or_insert_with(|| (engine.index.read().unwrap(), std::time::Instant::now())).0
    }

    /// The same, not let go before.
    fn index_now(&mut self) -> &Index {
        let engine = self.engine;
        &self.held.get_or_insert_with(|| (engine.index.read().unwrap(), std::time::Instant::now())).0
    }
}

/// The versions of the files of a repository that have recalled code.
fn holders(engine: &Engine, r: &Recall) -> (Vec<Version>, Survey) {
    let repo = parts_of(&r.resource).map(|x| x.0).unwrap_or("");
    let mut look = Look::over(engine);
    // (the index also has the hashes of files that are no code)
    let files: Vec<String> = look.index().files_of(repo).into_iter().filter(|r| crate::analyze::is_code(path_of(r))).collect();
    let mut out = Vec::new();
    let mut found = Survey::default();
    for res in &files {
        let idx = look.index();
        let origin = *res == r.resource;
        // (most files have nothing of it: who holds which version is asked only of the others)
        if !origin && idx.each_version(res).all(|f| f.functions().is_some() && own(r, res, f).is_empty()) {
            continue;
        }
        let versions = idx.versions(res);
        // (any file could hold a copy)
        found.unknown.extend(versions.iter().filter(|v| v.file.functions().is_none()).flat_map(|v| v.places.iter().cloned()));
        if origin {
            for v in versions.iter().filter(|v| v.file.functions().is_some()) {
                let same = v.file.functions().unwrap_or_default().iter().filter(|f| f.name == r.name).map(|f| hex(f.shape) == r.print.shape).reduce(|a, b| a || b);
                found.forms.extend(same.into_iter().flat_map(|s| v.places.iter().map(move |p| (p.clone(), s))));
            }
        }
        out.extend(versions.into_iter().filter(|v| !own(r, res, &v.file).is_empty()));
    }
    (out, found)
}

/// Everything that has or uses recalled code, in every worktree, with how much of it.
fn everywhere(engine: &Engine, r: &Recall, holders: &[Version]) -> Vec<(Part, f32)> {
    let mut look = Look::over(engine);
    let mut at: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for v in holders {
        // (what is only alike has no users of the recalled code)
        let real = own(r, &v.res, &v.file).iter().any(|(how, ..)| *how != "alike");
        let users = if real { look.index().may_use(&v.res) } else { BTreeSet::from([v.res.clone()]) };
        for u in users {
            at.entry(u).or_default().extend(v.places.iter().cloned());
        }
    }
    let mut out = Vec::new();
    for (res, places) in at {
        for v in look.index().versions(&res) {
            // most worktrees have one version of the file and of all that it imports: one look says it for them
            let mut known: HashMap<Vec<*const FileInfo>, Vec<(Part, f32)>> = HashMap::new();
            let mut turn = look.turn;
            for wt in v.places.iter().filter(|p| places.contains(*p)) {
                look.index();
                if std::mem::replace(&mut turn, look.turn) != look.turn {
                    known.clear();
                }
                let idx = look.index_now();
                let Some(around) = idx.around(&res, &v.file, wt) else {
                    out.extend(parts_in(idx, r, &res, &v.file, wt));
                    continue;
                };
                let found = known.entry(around).or_insert_with(|| parts_in(idx, r, &res, &v.file, wt));
                out.extend(found.iter().map(|(p, much)| (Part { worktree: wt.clone(), ..p.clone() }, *much)));
            }
        }
    }
    out
}

/// What git has of a file in the commit that the work in a worktree began from.
struct Before<'a> {
    engine: &'a Engine,
    r: &'a Recall,
    /// worktree -> the commit
    commits: HashMap<String, Option<String>>,
    /// a file in a commit -> what it says, or that it is not there
    texts: HashMap<(String, String), Option<FileInfo>>,
    /// worktree -> the files of that commit that it has no more
    gone: HashMap<String, Vec<String>>,
    until: std::time::Instant,
}

/// Longer than this git is not asked: the call that waits has to be answered.
const ASK_GIT: Duration = Duration::from_secs(4);
/// So many files that are gone from a worktree are held against one that is new there.
const MOVED: usize = 50;
/// Nobody waits for the look that State takes by itself.
const ASK_LONG: Duration = Duration::from_secs(60);

impl Before<'_> {
    fn is_late(&self) -> bool {
        std::time::Instant::now() > self.until
    }

    /// Whether the part was there already. None: git is not here to say.
    fn had(&mut self, w: &Worktree, since: Ms, p: &Part) -> Option<bool> {
        if self.is_late() {
            return None;
        }
        let root = Some(self.engine.real(&w.path)).filter(|r| !self.engine.remote && self.engine.here(&w.path) && Path::new(r).is_dir())?;
        let commit = self.commits.entry(w.path.clone()).or_insert_with(|| {
            let base = if w.base.is_empty() { crate::git::base_branch(&root) } else { w.base.clone() };
            // (who works on the base branch itself began where it was then)
            let of = if on_base(w) || base.is_empty() { crate::git::git(&root, &["rev-list", "-1", &format!("--before={}", since / 1000), "HEAD"]) } else { crate::git::git(&root, &["merge-base", "HEAD", &base]) };
            of.map(|c| c.trim().to_string()).filter(|c| !c.is_empty())
        });
        let Some(commit) = commit.clone() else { return Some(false) };
        let rel = path_of(&p.file);
        let (engine, r) = (self.engine, self.r);
        if let Some(said) = self.said(&root, &commit, rel) {
            let idx = engine.index.read().unwrap();
            return Some(parts_before(&idx, r, &p.file, said, &p.worktree).iter().any(|b| b.place() == p.place()));
        }
        // the file is new there: it may have taken the place of one that is gone
        let gone = self.gone.entry(w.path.clone()).or_insert_with(|| {
            let gone = crate::git::git(&root, &["diff", "--no-renames", "--name-only", "--diff-filter=D", "-z", &commit]).unwrap_or_default();
            gone.split('\0').filter(|rel| crate::analyze::is_code(rel)).take(MOVED).map(String::from).collect()
        });
        for rel in gone.clone() {
            let Some(said) = self.said(&root, &commit, &rel) else { continue };
            let idx = engine.index.read().unwrap();
            let res = crate::index::file_res(&w.repo, &rel);
            if parts_before(&idx, r, &res, said, &p.worktree).iter().any(|b| p.moved_from(b)) {
                return Some(true);
            }
        }
        Some(false)
    }

    /// What a file said in a commit; None: it was not there.
    fn said(&mut self, root: &str, commit: &str, rel: &str) -> Option<&FileInfo> {
        let read = || Some(crate::observe::analyze_text(Path::new(root), rel, &crate::git::git(root, &["show", &format!("{commit}:{rel}")])?));
        self.texts.entry((commit.to_string(), rel.to_string())).or_insert_with(read).as_ref()
    }
}

/// When each agent first read a file, and first changed others, as far as the last events tell.
#[derive(Default)]
struct Firsts {
    read: HashMap<String, Ms>,
    wrote: HashMap<(String, String), Ms>,
}

impl Firsts {
    fn of(engine: &Engine, original: &str, copies: &HashSet<&str>) -> Firsts {
        let mut out = Firsts::default();
        let recent: Vec<Arc<Event>> = engine.inner.lock().unwrap().recent.iter().cloned().collect();
        for ev in recent {
            let Body::Touched { agent, resource, action, via, .. } = &ev.body else { continue };
            if action == "read" && resource == original {
                out.read.entry(agent.clone()).or_insert(ev.ts);
            } else if action != "read" && via != "sync" && copies.contains(resource.as_str()) {
                out.wrote.entry((agent.clone(), resource.clone())).or_insert(ev.ts);
            }
        }
        out
    }

    /// Whether somebody of the family of `agent` read the original before `agent` wrote the copy in the file
    /// `copy`: at `born`, if it came with a change of the file, or else with the file.
    fn read_before(&self, s: &State, original: &str, agent: &str, copy: &str, born: Option<Ms>) -> bool {
        let first = born.or_else(|| self.wrote.get(&(agent.to_string(), copy.to_string())).copied());
        let Some(wrote) = first.or_else(|| Some(s.touches.get(copy)?.get(agent)?.last_write)) else { return false };
        let first = |a: &String, t: &Touch| self.read.get(a).copied().unwrap_or(t.last_read);
        s.touches.get(original).into_iter().flatten().any(|(a, t)| t.last_read > 0 && s.same_family(a, agent) && first(a, t) <= wrote)
    }
}

/// Looks the whole repository over. `sure`: what cannot be held against the commit it began from is not
/// taken for an agent's own (asked again by itself, State must not tell a story it does not know). `patience`:
/// how long git may be asked.
fn survey(engine: &Engine, r: &Recall, sure: bool, patience: Duration) -> Survey {
    let began = engine.now();
    let (versions, mut found) = holders(engine, r);
    found.began = began;
    let others = other_forms(&engine.index.read().unwrap(), r);
    let mut all = everywhere(engine, r, &versions);
    // (a copy of the repaired version is not one of this)
    let near = |p: &Part, much: f32| versions.iter().filter(|v| v.res == p.file && v.places.contains(&p.worktree)).filter_map(|v| v.file.function(&p.name)).all(|f| nearest(f, much, &others));
    // (nor is one that was told and has another text since)
    let seen_to = |p: &Part| r.told.values().flatten().any(|t| p.was(t) && t.shape != p.shape);
    all.retain(|(p, much)| p.how != "alike" || near(p, *much) && !seen_to(p));
    found.all = all.iter().map(|(p, _)| p.clone()).collect();

    let repo = parts_of(&r.resource).map(|x| x.0).unwrap_or("").to_string();
    let files: HashSet<&str> = all.iter().map(|(p, _)| p.file.as_str()).collect();
    let trees = worktrees(engine, &repo, all.iter().map(|(p, _)| &p.worktree).chain(found.forms.keys()));
    let touches: HashMap<String, BTreeMap<String, Touch>> = engine.read(|s| files.iter().filter_map(|f| Some((f.to_string(), s.touches.get(*f)?.clone()))).collect());
    let wrote = |p: &Part| -> Vec<&String> {
        let by = touches.get(&p.file).into_iter().flatten();
        by.filter(|(a, t)| t.last_write > 0 && t.worktree.as_ref() == Some(&p.worktree) && !is_operator(a)).map(|(a, _)| a).collect()
    };
    let bases: BTreeSet<&String> = trees.values().filter(|w| on_base(w)).map(|w| &w.path).filter(|w| engine.index.read().unwrap().scanned.contains(*w)).collect();
    let on_a_base: HashSet<(&str, &str, &str, &str)> = all.iter().filter(|(p, _)| bases.contains(&p.worktree)).map(|(p, _)| p.place()).collect();
    let mut before = Before { engine, r, commits: HashMap::new(), texts: HashMap::new(), gone: HashMap::new(), until: std::time::Instant::now() + patience };
    // what is an agent's own, and what was there when it began
    let (mut mine, mut there): (Vec<(&Part, f32)>, Vec<&Part>) = Default::default();
    // (whom it may be told first: git may take longer over all the others than anybody waits)
    let mut looked: Vec<(&Part, f32, Vec<&String>)> = all.iter().map(|(p, much)| (p, *much, wrote(p))).collect();
    looked.sort_by_key(|(.., by)| by.is_empty());
    for (p, much, by) in looked {
        let w = trees.get(&p.worktree);
        if by.is_empty() && bases.contains(&p.worktree) {
            there.push(p);
            continue;
        }
        if !bases.contains(&p.worktree) && on_a_base.contains(&p.place()) {
            there.push(p);
            continue;
        }
        // (a session writes for a while before it is asked about: its first step is where it began)
        let since = engine.read(|s| by.iter().filter_map(|a| s.agents.get(*a)).filter(|a| a.status != "ended").map(|a| a.first_seen).min().unwrap_or(now_ms()));
        match w.and_then(|w| before.had(w, since, p)) {
            Some(true) => there.push(p),
            Some(false) => mine.push((p, much)),
            None if before.is_late() && !by.is_empty() => found.late.extend(by.into_iter().cloned()),
            None if before.is_late() => {
                found.no_base |= bases.is_empty();
                there.push(p);
            }
            None if sure && (bases.is_empty() || bases.contains(&p.worktree)) => {}
            None if by.is_empty() && bases.is_empty() => {
                found.no_base = true;
                there.push(p);
            }
            None => mine.push((p, much)),
        }
    }
    // what was there and the base branch has no more is only in copies that are behind it
    let gone = |p: &Part| !bases.is_empty() && !on_a_base.contains(&p.place());
    found.behind = there.iter().filter(|p| gone(p)).map(|p| p.worktree.clone()).collect();
    let mut on_main: BTreeMap<_, &Part> = BTreeMap::new();
    for p in there.iter().filter(|p| !gone(p)) {
        on_main.entry(p.place()).or_insert(p);
    }
    // (that the function itself is there is said of the branch)
    found.main = on_main.into_values().filter(|p| p.how == "uses" || p.how == "copy").cloned().collect();

    let firsts = Firsts::of(engine, &r.resource, &files);
    let form = u64::from_str_radix(&r.print.shape, 16).ok().and_then(|s| engine.index.read().unwrap().born(&r.resource, s));
    // when the changed copies came into files that were there
    let copied: HashMap<String, Ms> = {
        let idx = engine.index.read().unwrap();
        mine.iter().filter(|(p, _)| p.how == "alike").filter_map(|(p, _)| Some((p.shape.clone(), idx.born(&p.file, u64::from_str_radix(&p.shape, 16).ok()?)?))).collect()
    };
    engine.survey(|s| {
        // (in the copy of somebody who merged it, it is still the work of who wrote it)
        let written: HashSet<_> = mine.iter().filter(|(p, _)| !wrote(p).is_empty()).map(|(p, _)| p.place()).collect();
        for (p, much) in mine {
            let mut by = wrote(p);
            if by.is_empty() && (p.how == "has" || written.contains(&p.place())) {
                continue;
            }
            if p.how == "alike" {
                let last = by.last().map(|a| a.to_string());
                by.retain(|a| firsts.read_before(s, &r.resource, a, &p.file, copied.get(&p.shape).copied()));
                if by.is_empty() {
                    found.alike.push((last, p.clone(), much));
                    continue;
                }
            }
            // a subagent is done long before its session
            let mut at_work: BTreeSet<String> = by.iter().filter_map(|a| if live(s, a) { Some(a.to_string()) } else { s.agents.get(*a).and_then(|a| s.lead_of(a)).map(|l| l.id.clone()).filter(|l| live(s, l)) }).collect();
            // (several write one file in one folder: who was told of this is on it)
            let told: BTreeSet<String> = at_work.iter().filter(|a| r.told.get(*a).is_some_and(|t| t.iter().any(|t| t.is(p)))).cloned().collect();
            if !told.is_empty() {
                at_work = told;
            }
            if at_work.is_empty() {
                let last = by.iter().max_by_key(|a| touches[&p.file][**a].last_write);
                found.left.push((last.map(|a| a.to_string()), p.clone()));
            }
            for a in at_work {
                found.concerned.entry(a).or_default().push(p.clone());
            }
        }
        for a in s.active_agents().filter(|a| a.repo.as_deref() == Some(repo.as_str())) {
            // (who works beside one of them in its folder counts with it)
            let with = |o: &String| one_party(s, o, s.agents.get(o).and_then(|o| o.worktree.as_ref()), &a.id, a.worktree.as_ref());
            if with(&r.by) || found.concerned.contains_key(&a.id) || found.late.contains(&a.id) || a.is_subagent() && found.concerned.keys().any(with) {
                continue;
            }
            let read = s.touches.get(&r.resource).and_then(|t| t.get(&a.id)).filter(|t| t.last_read > 0);
            // it read the file when this form was in it, as far as that is known
            let this = |t: &Touch| t.worktree.as_ref().is_none_or(|w| found.forms.get(w) == Some(&true) || !found.forms.contains_key(w) && found.unknown.contains(w)) && form.is_none_or(|b| t.last_read >= b);
            if read.is_some_and(this) { found.readers.push(a.id.clone()) } else { found.others += 1 }
        }
    });
    found.alike.sort_by(|a, b| b.2.total_cmp(&a.2));
    found.trees = trees;
    found
}

/// Whether nothing of what a notice says is there any more, as `found` has it: somebody changed it, or a
/// repair was pulled, before the agent took another step.
fn is_past(engine: &Engine, n: &Notification, found: &Survey) -> bool {
    let idx = engine.index.read().unwrap();
    // (a file that is not in the index is not known, which is not clean)
    let known = |p: &Part| idx.get(&p.file, &p.worktree).is_some_and(|f| idx.known(&p.file, f).functions().is_some());
    n.created < found.began && !n.parts.is_empty() && n.parts.iter().all(|p| known(p) && !found.all.iter().any(|f| f.is(p)))
}

/// Tell those concerned who were not told yet, in a step of `actor`, and take back what nobody read and is
/// true no more. Returns whom it told.
fn tell(engine: &Engine, actor: &str, id: &str, found: &Survey) -> Result<Vec<String>, String> {
    let unread: Vec<Notification> = engine.read(|s| s.notifications.values().filter(|n| !n.acked && n.kind == KIND && n.refs.first().is_some_and(|r| r == id)).cloned().collect());
    let past: Vec<Notification> = unread.into_iter().filter(|n| is_past(engine, n, found)).collect();
    if !past.is_empty() {
        engine.commit_if(actor, |s| past.iter().filter(|n| s.notifications.get(&n.id).is_some_and(|n| !n.acked)).map(|n| notify(&n.agent, "withdrawn", "info", String::new(), vec![], n.key.clone())).collect())?;
    }
    let mut told = Vec::new();
    engine.commit_if(actor, |s| {
        let Some(r) = s.recalls.get(id).filter(|r| r.is_open()) else { return vec![] };
        let news: Vec<(String, Body)> = found.concerned.iter().filter_map(|(a, parts)| Some((a.clone(), notice(s, r, a, parts.clone(), |o| o == a || live(s, o))?))).collect();
        news.into_iter().map(|(a, b)| {
            told.push(a);
            b
        }).collect()
    })?;
    Ok(told)
}

/// The open recalls held against the index again, now and then: for what came without an edit that State saw
/// (a script, a copy it knows only since, a stop in the middle of telling). On an edge the cloud does it.
pub fn look_again(engine: &Arc<Engine>) {
    use std::sync::atomic::Ordering::Relaxed;
    let now = now_ms();
    if now - engine.recalls_looked.load(Relaxed) < LOOK_AGAIN || engine.follower.lock().unwrap().is_some() {
        return;
    }
    // (one look at a time: with many recalls and a slow git it may take longer than until the next is due)
    engine.recalls_looked.store(now + 3_600_000, Relaxed);
    let open: Vec<Recall> = engine.read(|s| s.recalls.values().filter(|r| r.is_open()).cloned().collect());
    if open.is_empty() {
        engine.recalls_looked.store(now, Relaxed);
        return;
    }
    let e = engine.clone();
    std::thread::spawn(move || {
        for r in open {
            let _ = tell(&e, "system", &r.id, &survey(&e, &r, true, ASK_LONG));
        }
        e.recalls_looked.store(now_ms(), Relaxed);
    });
}
