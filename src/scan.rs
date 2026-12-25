//! One look at a worktree: its branch, its commits and what is not committed, and every file that
//! changed since the last look, which goes the same way (`observe_write`) as an edit a hook reports.
//! `watch.rs` decides when.

use crate::analyze::FileInfo;
use crate::credit::{committer, session, worktree_agent, working_in, writer};
use crate::engine::Engine;
use crate::git::*;
use crate::index::file_res;
use crate::model::*;
use crate::observe::{analyze_text, held, index_worktree, observe_write, touched, unsee, Held};
use crate::under::Replaced;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

/// How many untracked files that no agent touched a worktree's state lists by name.
const UNTRACKED_LISTED: u32 = 100;
/// How often a worktree's state is logged again when only the line counts in it moved.
const LINES_EVERY: Ms = 30_000;

pub struct WtScan {
    pub info: GitInfo,
    head: String,
    dirty: BTreeSet<String>,
    pub runs: Vec<Run>,
    pub fails: Vec<Failure>,
}

/// What git says of a worktree at one moment.
struct Look {
    at: Ms,
    branch: String,
    head: String,
    subject: String,
    /// (path, status) of every file that differs from HEAD
    files: Vec<(String, String)>,
    /// a rebase, merge or cherry-pick is in progress
    busy: bool,
    /// the branch it goes into, and the one it is pushed to: how far apart it is from both
    base: String,
    behind: u32,
    ahead: u32,
    upstream: String,
    unpulled: u32,
    unpushed: u32,
    /// who works here
    agent: Option<String>,
}

/// None: it cannot be told now. (While git writes files, another scan is asked for.)
fn look(engine: &Engine, w: &mut WtScan) -> Option<Look> {
    // what this scan finds is true of this moment: an edit made while it runs is for the next one
    let at = now_ms();
    // (it may have got its remote or its first commit, and with it the project's id)
    if let Some(i) = engine.place(&w.info.root).filter(|i| i.toplevel == w.info.toplevel) {
        (w.info.repo, w.info.origin) = (i.repo, i.origin);
    }
    let (dir, root) = (&w.info.toplevel, &w.info.root);
    let line = |args: &[&str]| git(root, args).map(|s| s.trim().to_string()).unwrap_or_default();
    if git_writes(root) {
        engine.request_scan(dir);
        return None;
    }
    let (mut branch, files) = parse_status(&git(root, &["status", "--porcelain=v1", "-b", "-z", "--no-renames", "--untracked-files=all"])?);
    if branch.starts_with("HEAD (") {
        branch = rebased_branch(root).unwrap_or(branch);
    }
    w.info.branch = branch.clone();
    let head = line(&["rev-parse", "HEAD"]);
    if git_writes(root) {
        engine.request_scan(dir);
        return None;
    }
    let subject = if head.is_empty() { String::new() } else { line(&["log", "-1", "--format=%s"]) };
    let base = base_branch(root);
    let (behind, ahead) = if base.is_empty() || base == branch { (0, 0) } else { apart(root, &base) };
    let upstream = line(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"]);
    let (unpulled, unpushed) = if upstream.is_empty() { (0, 0) } else { apart(root, "@{upstream}") };
    Some(Look { at, branch, head, subject, files, busy: git_busy(root), base, behind, ahead, upstream, unpulled, unpushed, agent: worktree_agent(engine, dir) })
}

/// What a scan compared the files with when it looked at them.
#[derive(Default)]
struct Seen {
    index: Held,
    /// the version last told of each (`Engine::told_version`)
    told: HashMap<String, Told>,
}

/// Of a version: the hash of its text, if it has one, and its contract.
type Told = (Option<String>, Option<String>);

fn told(v: Option<&FileVer>) -> Told {
    (v.map(|v| v.hash.clone()).filter(|h| !h.is_empty()), v.and_then(|v| v.contract.clone()))
}

impl Seen {
    fn look(&mut self, engine: &Engine, info: &GitInfo, rel: &str) -> Option<Arc<FileInfo>> {
        let (res, was) = held(engine, info, rel);
        self.told.entry(res.clone()).or_insert_with(|| told(engine.told_version(&res, &info.toplevel).as_ref()));
        self.index.push((res, was.clone()));
        was
    }

    /// Whether `b` says of a file what was told of it since the scan looked: the hook of the edit came
    /// in between. `now`: the version last told.
    fn said(&self, b: &Body, dir: &str, now: impl Fn(&str) -> Told) -> bool {
        let (Body::Touched { resource, worktree: Some(wt), .. } | Body::ContractChanged { resource, worktree: Some(wt), .. }) = b else { return false };
        let Some((was, offered)) = self.told.get(resource).filter(|_| wt == dir) else { return false };
        let (there, offers) = now(resource);
        match b {
            Body::Touched { action, .. } if action == "delete" => there.is_none() && was.is_some(),
            Body::Touched { file: Some(f), .. } => there.as_ref() == Some(&f.hash) && *was != there,
            Body::ContractChanged { contract, .. } => offers == *contract && *offered != offers,
            _ => false,
        }
    }
}

/// Records what a scan found. What could not be recorded is news again for the next scan (false:
/// stop here); but a step that State itself fails on would fail each time, and hold up all that
/// happens here after it.
fn record(engine: &Engine, info: &GitInfo, mut bodies: Vec<Body>, seen: Seen) -> bool {
    let dir = &info.toplevel;
    let on_edge = engine.follower.lock().unwrap().is_some();
    let done = if on_edge {
        bodies.retain(|b| !seen.said(b, dir, |r| told(engine.told_version(r, dir).as_ref())));
        engine.commit("git", None, bodies).map(drop)
    } else {
        // (looked at once more under the writer's lock: nobody logs in between)
        engine.commit_if("git", |s| {
            bodies.retain(|b| !seen.said(b, dir, |r| told(s.files.get(r).and_then(|m| m.get(dir)))));
            bodies
        }).map(drop)
    };
    match done {
        Err(e) if e != crate::engine::BROKEN => {
            unsee(engine, info, seen.index);
            false
        }
        _ => true,
    }
}

pub fn scan_one(engine: &Engine, w: &mut WtScan) {
    let t0 = std::time::Instant::now();
    let Some(look) = look(engine, w) else { return };
    let dirty: BTreeSet<String> = look.files.iter().map(|f| f.0.clone()).collect();
    // anything dirty now, plus anything that was dirty and no longer is. During a rebase, merge or
    // cherry-pick git writes others' work into the files and commits it anew: what came of it is
    // looked at in one piece when it is done.
    let mut check: BTreeSet<String> = if look.busy { BTreeSet::new() } else { dirty.union(&w.dirty).cloned().collect() };
    let mut own = Own::new();
    let mut moves = None;
    let moved = !look.busy && !w.head.is_empty() && !look.head.is_empty() && w.head != look.head;
    if moved {
        let since = engine.read(|s| s.worktrees.get(&w.info.toplevel).map(|o| o.updated)).unwrap_or(Ms::MAX);
        moves = head_moves(&w.info.root, &w.head, &look.head, since);
        let between = git(&w.info.root, &["diff", "--no-renames", "--name-only", "-z", &w.head, &look.head]).unwrap_or_default();
        let between: Vec<String> = names(&between).collect();
        let bodies;
        (bodies, own) = commits(engine, w, &look, moves.as_deref(), &between);
        if !record(engine, &w.info, bodies, Seen::default()) {
            return;
        }
        check.extend(between);
    }
    let Some((mut bodies, seen)) = read_again(engine, w, &look, &check, &own, moves.as_deref()) else { return };
    let committed = moves.as_ref().and_then(|m| m.iter().find(|m| m.verb == "commit")).map(|m| m.to.as_str());
    let runs = crate::broken::runs(engine, &w.info, &w.runs, &look.head, look.files.is_empty() && !look.busy, look.at, committed);
    let fails = crate::known::keep(engine, &w.info, &w.fails, &look.head);
    if let Some(wt) = worktree_state(engine, &w.info, &look, &runs, (&w.fails, &fails)) {
        bodies.insert(0, Body::WorktreeState { wt });
    }
    let changed = bodies.iter().any(|b| matches!(b, Body::ContractChanged { .. }));
    if !record(engine, &w.info, bodies, seen) {
        return;
    }
    // the row was read before what this scan found was logged: once more, or it seems to lag behind it
    if changed {
        engine.request_scan(&w.info.toplevel);
    }
    if !look.busy {
        w.head = look.head;
        w.dirty = dirty;
    }
    w.runs = runs;
    w.fails = fails;
    engine.metrics.git_scans.fetch_add(1, Relaxed);
    engine.metrics.git_scan_us.fetch_add(t0.elapsed().as_micros() as u64, Relaxed);
}

// ---------------------------------------------------------------- commits

/// File -> who committed it, for the work that was committed here since the last scan. The rest of
/// what moved with HEAD came from elsewhere (a pull, a rebase, another branch): its new content is
/// the baseline the next edit is measured against, and nobody's edit here.
type Own = HashMap<String, Option<String>>;

/// The commits HEAD has now and had not at the last scan.
struct New {
    /// oldest first, each with whether it is new work done in this worktree
    commits: Vec<(CommitRec, bool)>,
    /// the files that came with the others
    brought: HashSet<String>,
    /// the commit that the work done here was built on, when it is all on top of the others
    under: Option<String>,
}

/// The same work under another id, as a rebase leaves it. (A machine that withholds its commits gets
/// them back from the cloud without author and subject.)
fn same_work(a: &CommitRec, b: &CommitRec) -> bool {
    a.ts == b.ts && ((&a.author, &a.subject) == (&b.author, &b.subject) || a.author.is_empty() && a.files == b.files)
}

/// A commit that came from elsewhere has no agent here: the folder it was made in says whose it is.
fn new_commits(engine: &Engine, w: &WtScan, look: &Look, moves: Option<&[Move]>) -> New {
    let (root, dir) = (&w.info.root, &w.info.toplevel);
    let log = git(root, &["log", &format!("{}..{}", w.head, look.head), "--no-renames", "--format=%x1e%H%x1f%an%x1f%at%x1f%s%x1f%P", "--name-only", "-z", "-n", "50"]).unwrap_or_default();
    let mut new = New { commits: Vec::new(), brought: HashSet::new(), under: None };
    let mut on_top = true;
    for rec in log.split('\u{1e}').filter(|r| !r.trim().is_empty()) {
        // (a line break stands between it and its files)
        let (said, files) = rec.split_once('\0').unwrap_or((rec, ""));
        let fields: Vec<&str> = said.split('\u{1f}').collect();
        let [sha, author, ts, subject, parents, ..] = fields[..] else { continue };
        let files: Vec<String> = names(files.strip_prefix('\n').unwrap_or(files)).collect();
        let made = moves.and_then(|m| m.iter().find(|m| m.made && m.to == sha));
        let mut c = CommitRec {
            sha: sha.to_string(),
            repo: w.info.repo.clone(),
            worktree: dir.clone(),
            branch: look.branch.clone(),
            subject: crate::secrets::redact(subject),
            author: author.to_string(),
            ts: ts.parse::<i64>().unwrap_or(0) * 1000,
            files,
            agent: None,
        };
        // a rebase makes a commit anew: the same work under another id
        let again = made.is_some_and(|m| matches!(m.verb.as_str(), "rebase" | "pull")) && engine.read(|s| s.commits.iter().any(|o| same_work(o, &c)));
        let here = (made.is_some() || moves.is_none()) && !again;
        on_top = on_top && here && !parents.contains(' ');
        if on_top {
            new.under = Some(parents.to_string()).filter(|p| !p.is_empty());
        } else if here {
            new.under = None;
        }
        if here {
            let res: Vec<String> = c.files.iter().map(|f| file_res(&w.info.repo, f)).collect();
            c.agent = committer(engine, dir, subject, made, &res, look.agent.as_deref());
        } else {
            new.brought.extend(c.files.iter().cloned());
        }
        if !again {
            new.commits.push((c, here));
        }
    }
    new.commits.reverse();
    new
}

/// What HEAD's way since the last scan says: the commits nobody has told of yet, and whose work it
/// brought here. `between`: the files that differ between the two.
fn commits(engine: &Engine, w: &WtScan, look: &Look, moves: Option<&[Move]>, between: &[String]) -> (Vec<Body>, Own) {
    let mut own = Own::new();
    let mut bodies = Vec::new();
    let mut new = new_commits(engine, w, look, moves);
    for (c, here) in new.commits {
        if here {
            own.extend(c.files.iter().map(|f| (f.clone(), c.agent.clone())));
        }
        // one commit is told once, not again by each clone that pulls it: only when now it is
        // known who made it
        let told = engine.read(|s| s.commits.iter().any(|o| (o.sha == c.sha || (!here && same_work(o, &c))) && (o.agent.is_some() || c.agent.is_none())));
        if !told {
            bodies.push(Body::Commit { commit: c });
        }
    }
    // (another branch may lack what the last one had, and no commit says so)
    if moves.into_iter().flatten().any(|m| matches!(m.verb.as_str(), "checkout" | "pull" | "merge" | "rebase")) {
        new.brought.extend(between.iter().filter(|rel| !own.contains_key(*rel)).cloned());
    }
    // a file that others changed as well: first what they made of it, then the work on top. When
    // the two were merged, what is whose cannot be told from the file. Edits that are not committed
    // (stashed, and back after a pull) are on top of what HEAD has.
    for rel in new.brought {
        let edited = look.files.iter().any(|(f, _)| *f == rel);
        let under = match own.contains_key(&rel) {
            true if new.under.is_some() => new.under.as_ref(),
            _ if edited => Some(&look.head),
            true => None,
            false => continue,
        };
        let theirs = under.and_then(|c| git(&w.info.root, &["show", &format!("{c}:{rel}")]));
        if let (Some(text), Some(agent)) = (theirs, &look.agent) {
            let file = analyze_text(Path::new(&w.info.root), &rel, &text);
            bodies.push(touched(agent, &file_res(&w.info.repo, &rel), &w.info, "write", Some(&file), "sync"));
        } else {
            own.remove(&rel);
        }
    }
    (bodies, own)
}

// ---------------------------------------------------------------- files

/// Reads the files again that may have changed (`check`), and says what came of it. `moves`: how
/// HEAD moved since the last scan. None when some of it could not be recorded.
fn read_again(engine: &Engine, w: &WtScan, look: &Look, check: &BTreeSet<String>, own: &Own, moves: Option<&[Move]>) -> Option<(Vec<Body>, Seen)> {
    let (dir, root) = (&w.info.toplevel, &w.info.root);
    // files that are gone are told of before the others are read again: a file that imports one of
    // them no longer leads to it then, and nobody would know whom to tell. New files come before
    // that: a file that is gone may have moved to one.
    let (gone, there): (Vec<&String>, Vec<&String>) = check.iter().partition(|rel| std::fs::symlink_metadata(Path::new(root).join(rel)).is_err());
    let (known, new): (Vec<&String>, Vec<&String>) = there.into_iter().partition(|rel| gone.is_empty() || engine.index.read().unwrap().get(&file_res(&w.info.repo, rel), dir).is_some());
    let first = new.len() + gone.len();
    let status: HashMap<&String, &str> = look.files.iter().map(|(f, status)| (f, status.as_str())).collect();
    // in a shared folder: what git replaced under the other sessions, and who had it do so
    let shared = moves.is_some() && working_in(engine, dir).iter().filter(|a| !a.is_subagent()).count() > 1;
    let mut replaced: Vec<Replaced> = Vec::new();
    let (mut bodies, mut seen): (Vec<Body>, Seen) = Default::default();
    let mut output = 0;
    for (i, rel) in new.into_iter().chain(gone).chain(known).enumerate() {
        if i == first && !record(engine, &w.info, std::mem::take(&mut bodies), std::mem::take(&mut seen)) {
            return None;
        }
        let (res, was) = (file_res(&w.info.repo, rel), seen.look(engine, &w.info, rel));
        // a file back in line with the commit (pulled, checked out, stashed, reset) moved the
        // baseline; one committed here was somebody's edit, also when the edit and the commit were
        // one command and nobody saw the file in between
        let (who, via) = match own.get(rel) {
            None if !status.contains_key(rel) => (look.agent.clone(), "sync"),
            by => (writer(engine, dir, root, rel, &res, by.cloned().flatten().as_deref().or(look.agent.as_deref())), "git"),
        };
        let before = was.as_ref().filter(|b| shared && via == "sync" && !b.exports.is_empty());
        let users = if before.is_some() { engine.index.read().unwrap().dependents(&res).into_iter().map(|d| d.resource).collect() } else { vec![] };
        let mut found = observe_write(engine, who.as_deref(), &w.info, rel, via);
        let (_, now) = held(engine, &w.info, rel);
        // a build that writes thousands of files nobody ignored: the first hundred say whose it is
        if status.get(rel) == Some(&"??") && now.as_ref().map(|f| &f.hash) != was.as_ref().map(|f| &f.hash) {
            output += 1;
            if output > UNTRACKED_LISTED {
                found.retain(|b| !matches!(b, Body::Touched { .. }));
            }
        }
        bodies.extend(found);
        replaced.extend(before.and_then(|b| replacement(res, &b.exports, now.map(|f| f.exports.clone()).unwrap_or_default(), users)));
    }
    if let Some(m) = moves.filter(|_| !replaced.is_empty()).and_then(|m| m.iter().find(|m| m.verb != "commit")) {
        bodies.extend(tell_replaced(engine, dir, m, &replaced));
    }
    Some((bodies, seen))
}

/// What of a file git replaced asks something of those who built on it.
fn replacement(resource: String, before: &BTreeSet<String>, after: BTreeSet<String>, users: Vec<String>) -> Option<Replaced> {
    let (removed, added): (Vec<String>, Vec<String>) = (before.difference(&after).cloned().collect(), after.difference(before).cloned().collect());
    let nothing = removed.is_empty() && added.is_empty() || crate::contracts::asks_nothing(&removed, &added, &after.into_iter().collect::<Vec<_>>());
    (!nothing).then_some(Replaced { resource, removed, added, users })
}

/// The news of what git replaced under the other sessions in a shared folder; on an edge they are
/// told here, and nothing of it goes to the cloud.
fn tell_replaced(engine: &Engine, dir: &str, m: &Move, replaced: &[Replaced]) -> Vec<Body> {
    let who = engine.live.lock().unwrap().ran.committed(dir, "", &m.verb, m.at);
    let by = session(engine, who).flatten();
    let news = engine.read(|s| crate::under::news(s, dir, by.as_deref(), &m.verb, replaced));
    if engine.follower.lock().unwrap().is_none() {
        return news;
    }
    let mut live = engine.live.lock().unwrap();
    for b in news {
        if let Body::Notified { n } = b {
            live.aside.entry(n.agent.clone()).or_default().push(n);
        }
    }
    vec![]
}

// ---------------------------------------------------------------- the worktree's own state

/// The row of this worktree in the shared state, if it is not the one that is there.
/// `fails`: what it had, and what it has.
fn worktree_state(engine: &Engine, info: &GitInfo, look: &Look, runs: &[Run], fails: (&[Failure], &[Failure])) -> Option<Worktree> {
    let (dirty, more) = listed(engine, info, look);
    let now = now_ms();
    let mut wt = Worktree {
        path: info.toplevel.clone(),
        repo: info.repo.clone(),
        name: Path::new(&info.toplevel).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
        branch: look.branch.clone(),
        head: look.head.clone(),
        subject: look.subject.clone(),
        dirty,
        agent: look.agent.clone(),
        updated: look.at,
        base: look.base.clone(),
        ahead: look.ahead,
        behind: look.behind,
        origin: info.origin.clone(),
        upstream: look.upstream.clone(),
        unpushed: look.unpushed,
        unpulled: look.unpulled,
        trial: trial(engine, info, look, now),
        store: crate::project::store(info),
        more,
        runs: runs.to_vec(),
        fails: fails.1.to_vec(),
        gone: false,
        was: String::new(),
    };
    // (on an edge the cloud's clock dates the changes)
    let ahead = engine.clock.load(Relaxed);
    let news = engine.read(|s| match s.worktrees.get(&wt.path) {
        None => true,
        Some(was) => {
            // while someone types, the line counts of the same files are news once in a while
            let typing = now - was.updated < LINES_EVERY && was.dirty.iter().map(|f| (&f.path, &f.status)).eq(wt.dirty.iter().map(|f| (&f.path, &f.status)));
            // what is said of a change goes by whether the row is younger than it
            let since = |c: &ContractChange| c.ts > was.updated + ahead && c.worktree.as_deref() == Some(wt.path.as_str());
            let found = s.contract_changes.values().chain(s.other_changes.values().flatten()).any(since);
            was.dirty != wt.dirty && !typing || found || differs(was, &wt) || fails.0 != fails.1
        }
    });
    // (while the cloud has not answered that the project has another id, the row says it again: it must
    // not take the new id back)
    if let Some((was, now, _)) = engine.live.lock().unwrap().moving.get(&wt.path).filter(|(was, ..)| *was == wt.repo) {
        (wt.repo, wt.was) = (now.clone(), was.clone());
    }
    news.then_some(wt)
}

/// Whether two rows of a worktree say different things, apart from the files in them.
fn differs(was: &Worktree, now: &Worktree) -> bool {
    let place = was.head != now.head || was.branch != now.branch || was.base != now.base || was.upstream != now.upstream || was.repo != now.repo || was.origin != now.origin;
    let counts = was.ahead != now.ahead || was.behind != now.behind || was.unpushed != now.unpushed || was.unpulled != now.unpulled || was.more != now.more;
    place || counts || was.trial != now.trial || was.runs != now.runs || now.agent.is_some() && was.agent != now.agent
}

/// The files that are not committed, with their line counts. Build output that nobody ignored may be
/// thousands of files: those no agent touched are counted, not listed, past the first hundred.
fn listed(engine: &Engine, info: &GitInfo, look: &Look) -> (Vec<DirtyFile>, u32) {
    let lines = numstat(&info.root);
    let mut others = 0;
    let dirty: Vec<DirtyFile> = engine.read(|s| {
        let mut listed = |path: &str, status: &str| {
            let other = status == "??" && !s.touches.contains_key(&file_res(&info.repo, path));
            others += other as u32;
            !other || others <= UNTRACKED_LISTED
        };
        let files = look.files.iter().filter(|(path, status)| listed(path, status));
        files
            .map(|(path, status)| {
                let (add, del) = lines.get(path).copied().unwrap_or((0, 0));
                DirtyFile { path: path.clone(), status: status.clone(), add, del }
            })
            .collect()
    });
    let more = (look.files.len() - dirty.len()) as u32;
    (dirty, more)
}

/// What the merge into the base would give (found by `premerge`, beside this scan). Another branch
/// in the same folder starts over.
fn trial(engine: &Engine, info: &GitInfo, look: &Look, now: Ms) -> Option<Trial> {
    if look.base.is_empty() || look.base == look.branch {
        return None;
    }
    let before = engine.read(|s| s.worktrees.get(&info.toplevel).filter(|o| o.branch == look.branch).and_then(|o| o.trial.clone()));
    let tried = engine.trials.lock().unwrap().get(&info.toplevel).filter(|t| t.branch == look.branch).and_then(|t| t.files.clone());
    let Some(files) = tried else { return before };
    let since = match before {
        // the first look at this branch: a collision it already had is a fact, not news
        None => 0,
        _ if files.is_empty() => 0,
        Some(old) if files.iter().all(|f| old.files.contains(f)) => old.since,
        Some(_) => now,
    };
    Some(Trial { files, since })
}

/// A worktree seen for the first time by this process: index it, and take up the scan where the
/// log left it.
pub fn open_worktree(engine: &Engine, info: GitInfo) -> WtScan {
    let missed = index_worktree(engine, &info);
    if !missed.is_empty() {
        let _ = engine.commit("git", None, missed);
    }
    let logged = engine.read(|s| s.worktrees.get(&info.toplevel).cloned());
    let head = || git(&info.root, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string()).unwrap_or_default();
    match logged {
        Some(w) => WtScan { info, head: w.head, dirty: w.dirty.into_iter().map(|d| d.path).collect(), runs: w.runs, fails: w.fails },
        None => WtScan { head: head(), info, dirty: BTreeSet::new(), runs: vec![], fails: vec![] },
    }
}

/// The background scanner, run by hand: tests drive it between git operations.
#[cfg(test)]
pub struct TestScanner(HashMap<String, WtScan>);

#[cfg(test)]
impl TestScanner {
    pub fn new() -> Self {
        TestScanner(HashMap::new())
    }

    pub fn scan(&mut self, engine: &Engine, dir: &str) {
        if !self.0.contains_key(dir) {
            let info = engine.git_info(dir).expect("a worktree");
            self.0.insert(dir.to_string(), open_worktree(engine, info));
        }
        for w in self.0.values_mut() {
            scan_one(engine, w);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hook of an edit comes while the scan is between its look at the file and the log: one change is logged once,
    /// by whoever comes first, and what only the scan saw is logged too.
    #[test]
    fn a_scan_does_not_log_what_the_hook_logged_meanwhile() {
        let f = crate::e2e_test::fixture("double");
        let e = &f.engine;
        let info = e.git_info(&f.a).unwrap();
        let (rel, path) = ("server/auth.ts", format!("{}/server/auth.ts", f.a));
        let claude = crate::sessions::agent_id("claude", "s-claude");
        let hook = |n: u32| crate::e2e_test::hook(e, "claude", "s-claude", &f.a, serde_json::json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": format!("e{n}"), "tool_input": {"file_path": path}}));
        let write = |text: &str| std::fs::write(&path, text).unwrap();
        // the scan looks, the hook logs, the scan logs; with what the file was before from the log
        let race = |n: u32, text: Option<&str>| {
            let before = e.version();
            match text {
                Some(t) => write(t),
                None => std::fs::remove_file(&path).unwrap(),
            }
            let mut seen = Seen::default();
            seen.look(e, &info, rel);
            let found = observe_write(e, Some(&claude), &info, rel, "git");
            hook(n);
            assert!(record(e, &info, found, seen));
            let count = |kind: &str| e.history_after(before, 1000).iter().filter(|ev| ev.body.kind() == kind).count();
            (count("contract_changed"), count("touched"))
        };
        write("export interface LoginRequest {\n  email: string;\n  password: string;\n}\nexport const VERSION = 1;\n");
        hook(0);
        assert_eq!(race(1, Some("export interface LoginRequest {\n  login: string;\n}\n")), (1, 1));
        assert_eq!(race(2, None), (1, 1), "deleted");
        assert_eq!(race(3, Some("export interface LoginRequest {\n  a: string;\n}\n")), (1, 1), "written again");
        // (an edit back to a version from before is a change like any other)
        assert_eq!(race(4, Some("export interface LoginRequest {\n  login: string;\n}\n")), (1, 1), "back");
    }
}
