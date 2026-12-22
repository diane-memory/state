//! One look at a worktree: its branch, its commits and what is not committed, and every file that
//! changed since the last look, which goes the same way (`observe_write`) as an edit a hook reports.
//! `watch.rs` decides when.

use crate::credit::{committer, session, worktree_agent, working_in, writer};
use crate::engine::Engine;
use crate::git::*;
use crate::index::{self, file_res, FileInfo};
use crate::model::*;
use crate::observe::{filever, held, index_worktree, observe_write, unsee, Held};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

/// How many untracked files that no agent touched a worktree's state lists by name.
const UNTRACKED_LISTED: u32 = 100;
/// How often a worktree's state is logged again when only the line counts in it moved.
const LINES_EVERY: Ms = 30_000;

pub struct WtScan {
    pub info: GitInfo,
    head: String,
    dirty: BTreeSet<String>,
    pub runs: Vec<Run>,
}

/// The same work under another id, as a rebase leaves it. (A machine that withholds its commits gets
/// them back from the cloud without author and subject.)
fn same_work(a: &CommitRec, b: &CommitRec) -> bool {
    a.ts == b.ts && ((&a.author, &a.subject) == (&b.author, &b.subject) || a.author.is_empty() && a.files == b.files)
}

/// The commits HEAD has now and had not at the last scan, oldest first, each with whether it is new
/// work done in this worktree, the files that came with the others, and the commit that work was
/// built on when it is all on top of the others. A commit that came from elsewhere has no agent
/// here: the folder it was made in says whose it is.
fn new_commits(engine: &Engine, w: &WtScan, moves: Option<&[Move]>, head: &str, branch: &str, agent: Option<&str>) -> (Vec<(CommitRec, bool)>, HashSet<String>, Option<String>) {
    let (root, dir) = (&w.info.root, &w.info.toplevel);
    let log = git(root, &["log", &format!("{}..{head}", w.head), "--no-renames", "--format=%x1e%H%x1f%an%x1f%at%x1f%s%x1f%P", "--name-only", "-n", "50"]).unwrap_or_default();
    let mut commits = Vec::new();
    let mut brought = HashSet::new();
    let (mut under, mut on_top) = (None, true);
    for rec in log.split('\u{1e}').filter(|r| !r.trim().is_empty()) {
        let mut lines = rec.lines();
        let f: Vec<&str> = lines.next().unwrap_or("").split('\u{1f}').collect();
        if f.len() < 5 {
            continue;
        }
        let files: Vec<String> = lines.map(|l| l.trim()).filter(|l| !l.is_empty()).map(|l| l.to_string()).collect();
        let made = moves.and_then(|m| m.iter().find(|m| m.made && m.to == f[0]));
        let mut c = CommitRec {
            sha: f[0].to_string(),
            repo: w.info.repo.clone(),
            worktree: dir.clone(),
            branch: branch.to_string(),
            subject: crate::secrets::redact(f[3]),
            author: f[1].to_string(),
            ts: f[2].parse::<i64>().unwrap_or(0) * 1000,
            files,
            agent: None,
        };
        // a rebase makes a commit anew: the same work under another id
        let again = made.map(|m| matches!(m.verb.as_str(), "rebase" | "pull")).unwrap_or(false) && engine.read(|s| s.commits.iter().any(|o| same_work(o, &c)));
        let here = (made.is_some() || moves.is_none()) && !again;
        on_top = on_top && here && !f[4].contains(' ');
        if on_top {
            under = Some(f[4].to_string()).filter(|p| !p.is_empty());
        } else if here {
            under = None;
        }
        if here {
            let res: Vec<String> = c.files.iter().map(|f| file_res(&w.info.repo, f)).collect();
            c.agent = committer(engine, dir, f[3], made, &res, agent);
        } else {
            brought.extend(c.files.iter().cloned());
        }
        if !again {
            commits.push((c, here));
        }
    }
    commits.reverse();
    (commits, brought, under)
}

pub fn scan_one(engine: &Engine, w: &mut WtScan) {
    let t0 = std::time::Instant::now();
    // what this scan finds is true of this moment: an edit made while it runs is for the next one
    let started = now_ms();
    let dir = w.info.toplevel.clone();
    let root = w.info.root.clone();
    // git is writing files (a checkout, a merge) and moves HEAD when it is done: until then its
    // work looks like somebody's edits
    let writing = || git_dir(&root).and_then(|d| std::fs::metadata(d.join("index.lock")).ok()?.modified().ok()).and_then(|t| t.elapsed().ok()).map(|t| t.as_secs() < 30).unwrap_or(false);
    if writing() {
        engine.request_scan(&dir);
        return;
    }
    let Some(status) = git(&root, &["status", "--porcelain=v1", "-b", "--no-renames", "--untracked-files=all"]) else { return };
    let (mut branch, files) = parse_status(&status);
    if branch.starts_with("HEAD (") {
        branch = rebased_branch(&root).unwrap_or(branch);
    }
    w.info.branch = branch.clone();
    let head = git(&root, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string()).unwrap_or_default();
    if writing() {
        engine.request_scan(&dir);
        return;
    }
    let subject = if head.is_empty() { String::new() } else { git(&root, &["log", "-1", "--format=%s"]).unwrap_or_default().trim().to_string() };
    let stats = numstat(&root);
    let agent = worktree_agent(engine, &dir);
    let base = base_branch(&root);
    // the remote side: is this branch pushed, and how far apart is it from what is pushed
    let upstream = git(&root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"]).map(|s| s.trim().to_string()).unwrap_or_default();
    let (unpulled, unpushed) = if upstream.is_empty() {
        (0, 0)
    } else {
        git(&root, &["rev-list", "--left-right", "--count", "@{upstream}...HEAD"])
            .and_then(|o| {
                let mut it = o.split_whitespace().map(|n| n.parse::<u32>().unwrap_or(0));
                Some((it.next()?, it.next()?))
            })
            .unwrap_or((0, 0))
    };
    let (behind, ahead) = if base.is_empty() || base == branch {
        (0, 0)
    } else {
        git(&root, &["rev-list", "--left-right", "--count", &format!("{base}...HEAD")])
            .and_then(|o| {
                let mut it = o.split_whitespace().map(|n| n.parse::<u32>().unwrap_or(0));
                Some((it.next()?, it.next()?))
            })
            .unwrap_or((0, 0))
    };
    let mut bodies = Vec::new();
    // what could not be recorded is news again for the next scan (false: stop here); but a step
    // that State itself fails on would fail each time, and hold up all that happens here after it
    let mut seen: Held = vec![];
    let record = |bodies: Vec<Body>, seen: Held| match engine.commit("git", None, bodies) {
        Err(e) if e != crate::engine::BROKEN => {
            unsee(engine, &w.info, seen);
            false
        }
        _ => true,
    };

    // file-level changes: anything dirty now, plus anything that was dirty and no longer is
    let now_dirty: BTreeSet<String> = files.iter().map(|f| f.0.clone()).collect();
    let mut check: BTreeSet<String> = now_dirty.clone();
    check.extend(w.dirty.iter().cloned());
    // a rebase, merge or cherry-pick in progress: git writes others' work into the files and
    // commits it anew. What came of it is looked at in one piece when it is done.
    let git_op = git_busy(&root);
    if git_op {
        check.clear();
    }
    let moved = !git_op && !w.head.is_empty() && !head.is_empty() && w.head != head;
    // file -> who committed it, for the work that was committed here since the last scan. The rest
    // of what moved with HEAD came from elsewhere (a pull, a rebase, another branch): its new
    // content is the baseline the next edit is measured against, and nobody's edit here.
    let mut own: HashMap<String, Option<String>> = HashMap::new();
    let moves = if moved { head_moves(&root, &w.head, &head, engine.read(|s| s.worktrees.get(&dir).map(|o| o.updated)).unwrap_or(Ms::MAX)) } else { None };
    if moved {
        let (commits, brought, under) = new_commits(engine, w, moves.as_deref(), &head, &branch, agent.as_deref());
        for (c, here) in commits {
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
        // a file that others changed as well: first what they made of it, then the work on top. When
        // the two were merged, what is whose cannot be told from the file.
        for rel in brought.iter().filter(|f| own.contains_key(*f)).cloned().collect::<Vec<_>>() {
            let theirs = under.as_ref().and_then(|c| git(&root, &["show", &format!("{c}:{rel}")]));
            match (theirs, &agent) {
                (Some(text), Some(agent)) => {
                    let exists = |r: &str| Path::new(&root).join(r).is_file();
                    let file = if index::is_code(&rel) { index::analyze(&rel, &text, &exists, None) } else { FileInfo { hash: index::hash_hex(text.as_bytes()), ..Default::default() } };
                    bodies.push(Body::Touched { agent: agent.clone(), resource: file_res(&w.info.repo, &rel), action: "write".into(), worktree: Some(dir.clone()), file: Some(filever(&file)), via: "sync".into() });
                }
                _ => {
                    own.remove(&rel);
                }
            }
        }
        if !record(std::mem::take(&mut bodies), vec![]) {
            return;
        }
        if let Some(out) = git(&root, &["diff", "--no-renames", "--name-only", &w.head, &head]) {
            check.extend(out.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()));
        }
    }
    // files that are gone are told of before the others are read again: a file that imports one of
    // them no longer leads to it then, and nobody would know whom to tell. New files come before
    // that: a file that is gone may have moved to one.
    let (gone, there): (Vec<&String>, Vec<&String>) = check.iter().partition(|rel| std::fs::symlink_metadata(Path::new(&root).join(rel)).is_err());
    let (known, new): (Vec<&String>, Vec<&String>) = there.into_iter().partition(|rel| gone.is_empty() || engine.index.read().unwrap().get(&file_res(&w.info.repo, rel), &dir).is_some());
    let told = new.len() + gone.len();
    let committed = moves.as_ref().and_then(|m| m.iter().find(|m| m.verb == "commit")).map(|m| m.to.clone());
    // in a shared folder: what git replaced under the other sessions, and who had it do so
    let shared = moved && working_in(engine, &dir).iter().filter(|a| !a.is_subagent()).count() > 1;
    let mut replaced: Vec<crate::under::Replaced> = Vec::new();
    let untracked: HashSet<&String> = files.iter().filter(|f| f.1 == "??").map(|f| &f.0).collect();
    let mut output = 0;
    for (i, rel) in new.into_iter().chain(gone).chain(known).enumerate() {
        if i == told && !record(std::mem::take(&mut bodies), std::mem::take(&mut seen)) {
            return;
        }
        let (res, was) = held(engine, &w.info, rel);
        seen.push((res.clone(), was.clone()));
        // a file back in line with the commit (pulled, checked out, stashed, reset) moved the
        // baseline; one committed here was somebody's edit, also when the edit and the commit were
        // one command and nobody saw the file in between
        let (who, via) = match own.get(rel) {
            None if !now_dirty.contains(rel) => (agent.clone(), "sync"),
            by => (writer(engine, &dir, &root, rel, &res, by.cloned().flatten().as_deref().or(agent.as_deref())), "git"),
        };
        let before = was.clone().filter(|_| shared && via == "sync");
        let users = if before.is_some() { engine.index.read().unwrap().dependents(&res).into_iter().map(|d| d.resource).collect() } else { vec![] };
        let mut found = observe_write(engine, who.as_deref(), &w.info, rel, via);
        // a build that writes thousands of files nobody ignored: the first hundred say whose it is
        if untracked.contains(rel) && engine.index.read().unwrap().get(&res, &dir).map(|f| &f.hash) != was.as_ref().map(|f| &f.hash) {
            output += 1;
            if output > UNTRACKED_LISTED {
                found.retain(|b| !matches!(b, Body::Touched { .. }));
            }
        }
        bodies.extend(found);
        if let Some(before) = before.filter(|b| !b.exports.is_empty()) {
            let after = engine.index.read().unwrap().get(&res, &dir).map(|f| f.exports.clone()).unwrap_or_default();
            let (removed, added): (Vec<String>, Vec<String>) = (before.exports.difference(&after).cloned().collect(), after.difference(&before.exports).cloned().collect());
            if !(removed.is_empty() && added.is_empty()) && !crate::contracts::asks_nothing(&removed, &added, &after.into_iter().collect::<Vec<_>>()) {
                replaced.push(crate::under::Replaced { resource: res, removed, added, users });
            }
        }
    }
    if let Some(m) = moves.filter(|_| !replaced.is_empty()).and_then(|m| m.into_iter().find(|m| m.verb != "commit")) {
        let who = engine.live.lock().unwrap().ran.committed(&dir, "", &m.verb, m.at);
        let by = session(engine, who).flatten();
        let news = engine.read(|s| crate::under::news(s, &dir, by.as_deref(), &m.verb, &replaced));
        if engine.follower.lock().unwrap().is_some() {
            let mut live = engine.live.lock().unwrap();
            for b in news {
                if let Body::Notified { n } = b {
                    live.aside.entry(n.agent.clone()).or_default().push(n);
                }
            }
        } else {
            bodies.extend(news);
        }
    }

    let mut dirty: Vec<DirtyFile> = files
        .iter()
        .map(|(p, st)| {
            let (a, d) = stats.get(p).copied().unwrap_or((0, 0));
            DirtyFile { path: p.clone(), status: st.clone(), add: a, del: d }
        })
        .collect();
    // build output that nobody ignored may be thousands of files: those no agent touched are
    // counted, not listed, past the first hundred
    let (mut others, all) = (0, dirty.len());
    engine.read(|s| {
        dirty.retain(|f| {
            let other = f.status == "??" && !s.touches.contains_key(&file_res(&w.info.repo, &f.path));
            others += other as u32;
            !other || others <= UNTRACKED_LISTED
        })
    });
    let more = (all - dirty.len()) as u32;
    let name = Path::new(&dir).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    // what the merge into the base would give (found by `try_merges`, beside this scan). Another
    // branch in the same folder starts over.
    let before = engine.read(|s| s.worktrees.get(&dir).filter(|o| o.branch == branch).and_then(|o| o.trial.clone()));
    let tried = engine.trials.lock().unwrap().get(&dir).filter(|t| t.branch == branch).and_then(|t| t.files.clone());
    let now = now_ms();
    let trial = if base.is_empty() || base == branch {
        None
    } else {
        match (tried, before) {
            // the first look at this branch: a collision it already had is a fact, not news
            (Some(files), None) => Some(Trial { files, since: 0 }),
            (Some(files), Some(old)) => {
                let since = if files.is_empty() { 0 } else if files.iter().all(|f| old.files.contains(f)) { old.since } else { now };
                Some(Trial { files, since })
            }
            (None, before) => before,
        }
    };
    let runs = crate::broken::runs(engine, &w.info, &w.runs, &head, files.is_empty() && !git_op, started, committed.as_deref());
    let rest = |o: &Worktree| o.runs != runs || o.head != head || o.branch != branch || o.more != more || (agent.is_some() && o.agent != agent) || o.ahead != ahead || o.behind != behind || o.base != base || o.upstream != upstream || o.unpushed != unpushed || o.unpulled != unpulled || o.trial != trial;
    let changed = engine.read(|s| match s.worktrees.get(&dir) {
        // while someone types, the line counts of the same files are news once in a while
        Some(o) if o.dirty != dirty && now - o.updated < LINES_EVERY && o.dirty.iter().map(|f| (&f.path, &f.status)).eq(dirty.iter().map(|f| (&f.path, &f.status))) => rest(o),
        Some(o) => o.dirty != dirty || rest(o),
        None => true,
    });
    if changed {
        // (with the machine's name, which stands before the path on an edge)
        let store = index::hash_hex(format!("{}{}", dir.strip_suffix(root.as_str()).unwrap_or(""), w.info.common).as_bytes());
        bodies.insert(0, Body::WorktreeState { wt: Worktree { path: dir.clone(), repo: w.info.repo.clone(), name, branch: branch.clone(), head: head.clone(), subject, dirty, agent: agent.clone(), updated: started, base: base.clone(), ahead, behind, origin: w.info.origin.clone(), upstream, unpushed, unpulled, trial, store, more, runs: runs.clone(), gone: false } });
    }
    if !record(bodies, seen) {
        return;
    }
    if !git_op {
        w.head = head;
        w.dirty = now_dirty;
    }
    w.runs = runs;
    engine.metrics.git_scans.fetch_add(1, Relaxed);
    engine.metrics.git_scan_us.fetch_add(t0.elapsed().as_micros() as u64, Relaxed);
}

/// A worktree seen for the first time by this process: index it, and take up the scan where the
/// log left it.
pub fn open_worktree(engine: &Engine, info: GitInfo) -> WtScan {
    let missed = index_worktree(engine, &info);
    if !missed.is_empty() {
        let _ = engine.commit("git", None, missed);
    }
    let head = engine.read(|s| s.worktrees.get(&info.toplevel).map(|w| w.head.clone())).unwrap_or_else(|| git(&info.root, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string()).unwrap_or_default());
    let dirty = engine.read(|s| s.worktrees.get(&info.toplevel).map(|w| w.dirty.iter().map(|d| d.path.clone()).collect()).unwrap_or_default());
    let runs = engine.read(|s| s.worktrees.get(&info.toplevel).map(|w| w.runs.clone())).unwrap_or_default();
    WtScan { info, head, dirty, runs }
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
