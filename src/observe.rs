//! What an agent read and wrote, and what a scan found changed, as events: a touch, a change of the
//! file's contract against what the log last knew of it, a verdict on a conflict it is part of.

use crate::analyze::{analyze, analyze_path, api_line, comparable, is_code, withheld, FileInfo};
use crate::credit::worktree_agent;
use crate::engine::{Engine, OVERLAP_WINDOW, READ_DEDUP, WRITE_DEDUP};
use crate::git::{base_branch, changed_at, git, git_busy, head_moved, head_moves, merged_in, GitInfo};
use crate::imports::Configs;
use crate::index::{self, file_res};
use crate::model::*;
use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

/// How long a hook waits for the first index of a worktree. An agent's step waits 1.5 s for the
/// whole hook; 20,000 files take longer to read. (A test's step may take longer on a busy machine,
/// and the test looks at once at what came of it.)
const INDEX_WAIT: std::time::Duration = std::time::Duration::from_millis(if cfg!(test) { 5_000 } else { 600 });

/// What an agent read and wrote in one step, as events. When its worktree has never been indexed
/// and that takes long, the step goes on without it: the files are looked at when the index is
/// there (an edit is a change of an API only against what was there before), and the news it makes
/// arrives with a later step.
pub fn observe(engine: &Arc<Engine>, agent: &str, info: &GitInfo, files: Vec<(String, bool)>) -> Vec<Body> {
    let look = |e: &Engine, agent: &str, info: &GitInfo, files: &[(String, bool)]| -> Vec<Body> {
        files.iter().flat_map(|(rel, write)| if *write { observe_write(e, Some(agent), info, rel, "hook") } else { observe_read(e, agent, info, rel) }).collect()
    };
    let ready = || engine.remote || info.root.is_empty() || engine.index.read().unwrap().scanned.contains(&info.toplevel);
    if files.is_empty() || ready() {
        return look(engine, agent, info, &files);
    }
    let (e, i) = (engine.clone(), info.clone());
    std::thread::spawn(move || {
        let missed = index_worktree(&e, &i);
        if !missed.is_empty() {
            let _ = e.commit("git", None, missed);
        }
    });
    let until = std::time::Instant::now() + INDEX_WAIT;
    while std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(5));
        if ready() {
            return look(engine, agent, info, &files);
        }
    }
    let (e, a, i) = (engine.clone(), agent.to_string(), info.clone());
    std::thread::spawn(move || {
        let bodies = look(&e, &a, &i, &files); // (waits for the index)
        if !bodies.is_empty() {
            let _ = e.commit(&a, None, bodies);
        }
    });
    vec![]
}

/// What the index held of files before they were read again.
pub type Held = Vec<(String, Option<Arc<FileInfo>>)>;

pub fn held(engine: &Engine, info: &GitInfo, rel: &str) -> (String, Option<Arc<FileInfo>>) {
    let res = file_res(&info.repo, rel);
    let old = engine.index.read().unwrap().files.get(&res).and_then(|m| m.get(&info.toplevel)).cloned();
    (res, old)
}

/// The log could not take what came of reading these files: put back what the index held, or the
/// next look would find nothing new in them.
pub fn unsee(engine: &Engine, info: &GitInfo, seen: Held) {
    let mut idx = engine.index.write().unwrap();
    for (res, old) in seen.into_iter().rev() {
        match old {
            Some(old) => idx.put(res, &info.toplevel, old),
            None => idx.remove(&res, &info.toplevel),
        };
    }
}

// ---------------------------------------------------------------- the first look at a worktree

/// First sight of a worktree: index every tracked code file. Serialized by a lock so
/// a concurrent observer never sees a half-built index. Returns contract changes that happened
/// while nobody was watching (the persisted baseline disagrees with the files on disk).
pub fn index_worktree(engine: &Engine, info: &GitInfo) -> Vec<Body> {
    let scanned = || engine.index.read().unwrap().scanned.contains(&info.toplevel);
    if engine.remote || info.root.is_empty() || scanned() {
        return vec![];
    }
    let _guard = engine.scan_lock.lock().unwrap();
    if scanned() {
        return vec![];
    }
    let t0 = std::time::Instant::now();
    let files = committed_files(engine, info);
    let agent = worktree_agent(engine, &info.toplevel);
    // (of a file with edits, this is the committed version: the scan looks at what is there)
    let missed = engine.read(|s| {
        let changed = |f: &Committed| {
            let base = s.files.get(&f.res)?.get(&info.toplevel).filter(|b| !b.exports.is_empty())?;
            let other = base.contract != f.said.contract && comparable(&base.contract, &f.said.contract);
            other.then(|| contract_body(agent.as_deref(), &f.res, &info.toplevel, &base.exports.iter().cloned().collect(), &f.said))
        };
        files.iter().filter(|f| !f.edited && !is_test(&f.res)).filter_map(changed).collect()
    });
    {
        let mut idx = engine.index.write().unwrap();
        for f in files {
            if let Some(blob) = f.blob {
                idx.blobs.insert(blob, f.said.clone());
            }
            idx.put(f.res, &info.toplevel, f.said);
        }
        idx.scanned.insert(info.toplevel.clone());
        idx.scan_ms.insert(info.toplevel.clone(), t0.elapsed().as_millis());
        engine.metrics.index_files.store(idx.file_count() as u64, Relaxed);
    }
    // an edge ships the new worktree's index to the cloud
    if let Some(f) = engine.follower.lock().unwrap().clone() {
        f.announce(info);
    }
    missed
}

/// A tracked code file as it is committed.
struct Committed {
    res: String,
    /// it has changes that are not committed
    edited: bool,
    said: Arc<FileInfo>,
    /// its key in `Index::blobs`, when it was parsed just now
    blob: Option<String>,
}

/// Every code file of a worktree at HEAD: a file already modified when we first look must still
/// count as changed, and an untracked file as new. `ls-files -s` gives each tracked file's blob id,
/// so a version already analysed for another worktree is reused, not parsed again.
fn committed_files(engine: &Engine, info: &GitInfo) -> Vec<Committed> {
    let began = std::time::SystemTime::now();
    let root = Path::new(&info.root);
    let mut out: Vec<Committed> = Vec::new();
    let mut todo: Vec<(&str, String, String)> = Vec::new();
    let listing = git(&info.root, &["ls-files", "-s", "-z"]).unwrap_or_default();
    let edits = git(&info.root, &["diff", "--name-only", "-z", "HEAD"]).unwrap_or_default();
    let edits: HashSet<&str> = edits.split('\0').collect();
    let tracked: HashSet<&str> = listing.split('\0').filter_map(|l| l.split_once('\t')).map(|(_, rel)| rel).collect();
    for line in listing.split('\0') {
        let Some((meta, rel)) = line.split_once('\t').filter(|(_, rel)| is_code(rel)) else { continue };
        let res = file_res(&info.repo, rel);
        let blob = format!("{res}@{}", meta.split_whitespace().nth(1).unwrap_or(""));
        let known = engine.index.read().unwrap().blobs.get(&blob).cloned();
        // (its imports may lead to files that this branch does not have: `./user` to user.ts there, and to
        // user/index.ts here)
        let leads = |said: &Arc<FileInfo>| said.imports.iter().all(|i| i.ends_with('/') || tracked.contains(i.as_str()));
        match known.filter(leads) {
            Some(said) => out.push(Committed { res, edited: edits.contains(rel), said, blob: None }),
            None => todo.push((rel, res, blob)),
        }
    }
    // tsconfig paths, workspace packages and crates, read once for this scan
    let cfg = Configs::new(root);
    let exists = |r: &str| root.join(r).is_file();
    // edited while this runs, after git looked
    let late = |r: &str| std::fs::metadata(root.join(r)).and_then(|m| m.modified()).is_ok_and(|t| t >= began);
    let read = |(rel, res, blob): &(&str, String, String)| {
        let edited = edits.contains(rel);
        let on_disk = if edited { None } else { std::fs::read_to_string(root.join(rel)).ok().filter(|_| !late(rel)) };
        let text = on_disk.or_else(|| git(&info.root, &["show", &format!("HEAD:{rel}")]))?;
        let said = Arc::new(analyze(rel, &text, &exists, Some(&cfg)));
        // (what is staged, or was committed meanwhile, has another blob than the text that was read)
        let blob = Some(blob.clone()).filter(|_| !edited && !late(rel));
        Some(Committed { res: res.clone(), edited, said, blob })
    };
    // parse what is new on every core
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    let work = |part: &[(&str, String, String)]| part.iter().filter_map(read).collect::<Vec<_>>();
    std::thread::scope(|sc| {
        let parts: Vec<_> = todo.chunks(todo.len().div_ceil(threads).max(1)).map(|part| sc.spawn(|| work(part))).collect();
        out.extend(parts.into_iter().flat_map(|p| p.join().unwrap_or_default()));
    });
    out
}

// ---------------------------------------------------------------- what a file was, and what it is

/// On an edge: what this machine sent but the replica may not show yet.
pub fn overlay(engine: &Engine, agent: &str, action: &str, res: &str) -> Ms {
    engine.follower.lock().unwrap().as_ref().map(|f| f.recent(agent, action, res)).unwrap_or(0)
}

/// The new export lines in the same form as the baseline: fingerprints when the baseline came
/// back from a cloud this machine withholds its API from.
fn aligned(old: &BTreeSet<String>, new: &BTreeSet<String>) -> BTreeSet<String> {
    if old.iter().any(|l| withheld(l)) {
        new.iter().map(|l| api_line(l)).collect()
    } else {
        new.clone()
    }
}

fn contract_body(agent: Option<&str>, res: &str, wt: &str, old: &BTreeSet<String>, new: &FileInfo) -> Body {
    let exports = aligned(old, &new.exports);
    Body::ContractChanged {
        agent: agent.map(|a| a.to_string()),
        resource: res.to_string(),
        worktree: Some(wt.to_string()),
        removed: old.difference(&exports).cloned().collect(),
        added: exports.difference(old).cloned().collect(),
        contract: new.contract.clone(),
        exports: exports.into_iter().collect(),
    }
}

/// `agent` did this to a file, which is now as `file` says.
pub fn touched(agent: &str, res: &str, info: &GitInfo, action: &str, file: Option<&FileInfo>, via: &str) -> Body {
    Body::Touched { agent: agent.to_string(), resource: res.to_string(), action: action.to_string(), worktree: Some(info.toplevel.clone()), file: file.map(filever), via: via.to_string(), recalled: vec![] }
}

/// `touched` for an edit that made `new` out of `old`, with what of recalled code it began to use or copy.
#[allow(clippy::too_many_arguments)]
fn written(engine: &Engine, agent: &str, res: &str, info: &GitInfo, action: &str, old: Option<&FileInfo>, new: Option<&FileInfo>, via: &str) -> Body {
    let mut body = touched(agent, res, info, action, new, via);
    if let (Body::Touched { recalled, .. }, Some(n)) = (&mut body, new) {
        *recalled = crate::recall::begins(engine, agent, &info.toplevel, res, old, n);
    }
    body
}

fn filever(f: &FileInfo) -> FileVer {
    FileVer { hash: f.hash.clone(), contract: f.contract.clone(), exports: f.exports.iter().cloned().collect() }
}

/// What a text says that is to be the file `rel`; only its hash when it is no code.
pub fn analyze_text(root: &Path, rel: &str, text: &str) -> FileInfo {
    if !is_code(rel) {
        return FileInfo { hash: index::hash_hex(text.as_bytes()), ..Default::default() };
    }
    analyze(rel, text, &|r| root.join(r).is_file(), Some(&Configs::new(root)))
}

fn analyze_any(root: &Path, rel: &str) -> Option<FileInfo> {
    if is_code(rel) {
        return analyze_path(root, rel);
    }
    let p = root.join(rel);
    let meta = std::fs::metadata(&p).ok()?;
    if !meta.is_file() || meta.len() > 4 * 1024 * 1024 {
        return None;
    }
    let data = std::fs::read(&p).ok()?;
    Some(FileInfo { hash: index::hash_hex(&data), ..Default::default() })
}

/// On an edge: the cloud's index learns of this file, too.
fn ship(engine: &Engine, info: &GitInfo, rel: &str, now: Option<&FileInfo>) {
    if let Some(f) = engine.follower.lock().unwrap().clone() {
        f.index_delta(crate::edge::IndexDelta { wt: info.toplevel.clone(), repo: info.repo.clone(), rel: rel.to_string(), info: now.cloned() });
    }
}

/// Whether a file that offered something was emptied a moment ago. Most programs that write a file
/// empty it first, and a slow one is caught at that: nothing was removed from it, and the next scan
/// says what it became. (An agent's own hook comes when the writing is done.)
fn being_written(engine: &Engine, info: &GitInfo, rel: &str, res: &str) -> bool {
    const A_MOMENT: std::time::Duration = std::time::Duration::from_secs(2);
    let emptied = std::fs::metadata(Path::new(&info.root).join(rel)).is_ok_and(|m| m.is_file() && m.len() == 0 && m.modified().is_ok_and(|t| t.elapsed().is_ok_and(|age| age < A_MOMENT)));
    emptied && engine.index.read().unwrap().get(res, &info.toplevel).is_some_and(|f| !f.exports.is_empty())
}

/// Reads a file again into the index: what it says now (None: it is gone), and what the index had.
/// None at all when it is there and cannot be read, or is too big to look at: that is not deleted.
fn reread(engine: &Engine, info: &GitInfo, rel: &str, res: &str) -> Option<(Option<Arc<FileInfo>>, Option<Arc<FileInfo>>)> {
    let root = Path::new(&info.root);
    let mut new = analyze_any(root, rel);
    if new.is_none() && root.join(rel).is_file() {
        return None;
    }
    // half-written, or half-merged with conflict markers in it: an export that cannot be read is
    // not one removed, so the file keeps what it last was (after a restart only the log knows)
    // until it parses again
    let whole = |f: &&FileVer| !f.exports.is_empty() && !f.exports.iter().any(|l| withheld(l));
    let logged = new.as_ref().filter(|n| n.broken).and_then(|_| engine.told_version(res, &info.toplevel).filter(|f| whole(&f)));
    let mut idx = engine.index.write().unwrap();
    if let (Some(n), Some(o)) = (new.as_mut().filter(|n| n.broken), idx.get(res, &info.toplevel).filter(|o| !o.broken)) {
        let (contract, exports) = logged.map(|f| (f.contract, f.exports.into_iter().collect())).unwrap_or_else(|| (o.contract.clone(), o.exports.clone()));
        if !exports.is_subset(&n.exports) {
            *n = FileInfo { hash: std::mem::take(&mut n.hash), contract, exports, ..o.clone() };
        }
    }
    let new = new.map(Arc::new);
    let old = match &new {
        Some(n) => idx.put(res.to_string(), &info.toplevel, n.clone()),
        None => idx.remove(res, &info.toplevel),
    };
    drop(idx);
    if old.as_ref().map(|o| &o.hash) != new.as_ref().map(|n| &n.hash) {
        ship(engine, info, rel, new.as_deref());
    }
    Some((new, old))
}

/// A file came or went. Who imported it before it was there depends on it from now on, and whose import
/// leads elsewhere now (`./user` was user.ts and is user/index.ts), on that.
fn link_again(engine: &Engine, info: &GitInfo, res: &str, came: bool) {
    let place = crate::imports::same_place(index::path_of(res));
    // (what imports a file that is gone, and nothing in its place, still depends on it: it has to change)
    if !came && !place.iter().any(|p| Path::new(&info.root).join(p).is_file()) {
        return;
    }
    let importers = {
        let idx = engine.index.read().unwrap();
        let mut all = idx.led_here(res, &info.toplevel);
        all.extend(if came { idx.waiting_for(res, &info.toplevel) } else { vec![] });
        all
    };
    // (a hundred: `utils` or `types` may be missing in every file, and a hook waits for this)
    for rel in importers.into_iter().take(100) {
        let Some(again) = analyze_path(Path::new(&info.root), &rel).filter(|f| !f.broken).map(Arc::new) else { continue };
        if !came && !place.iter().any(|p| again.imports.contains(p)) {
            continue;
        }
        {
            let mut idx = engine.index.write().unwrap();
            let importer = file_res(&info.repo, &rel);
            if idx.get(&importer, &info.toplevel).is_none_or(|f| f.hash != again.hash) {
                continue; // it changed too, which is looked at on its own
            }
            if idx.get(&importer, &info.toplevel) == Some(&*again) {
                continue;
            }
            idx.put(importer, &info.toplevel, again.clone());
        }
        ship(engine, info, &rel, Some(&again));
    }
}

/// What a file was before: as the log last recorded it for this worktree, else as the index had it. Also
/// where an older State recorded it, in a form that today's cannot be held against, if the index has read the
/// very text that this was.
struct Before {
    hash: Option<String>,
    contract: Option<String>,
    exports: BTreeSet<String>,
}

impl Before {
    fn of(logged: Option<&FileVer>, indexed: Option<&FileInfo>) -> Before {
        let hash = logged.map(|b| &b.hash).or(indexed.map(|o| &o.hash)).cloned();
        let older = |b: &FileVer| indexed.is_some_and(|o| o.hash == b.hash && !comparable(&b.contract, &o.contract));
        let (contract, exports) = match (logged.filter(|b| (b.contract.is_some() || !b.exports.is_empty()) && !older(b)), indexed) {
            (Some(b), _) => (b.contract.clone(), b.exports.iter().cloned().collect()),
            (None, Some(o)) => (o.contract.clone(), o.exports.clone()),
            (None, None) => (None, BTreeSet::new()),
        };
        Before { hash, contract, exports }
    }
}

// ---------------------------------------------------------------- writes and reads

/// A file may have changed in a worktree: re-index it and return the coordination events that
/// change implies (a deduplicated touch, a contract change). The contract baseline is the
/// persisted state (`State.files`), falling back to the index, so restarts and the order in which
/// hooks and the scanner see a change do not matter. (One between the look and the log of the other:
/// `scan::Seen::said`.)
pub fn observe_write(engine: &Engine, agent: Option<&str>, info: &GitInfo, rel: &str, via: &str) -> Vec<Body> {
    if engine.remote {
        return vec![];
    }
    let mut out = index_worktree(engine, info);
    let res = file_res(&info.repo, rel);
    if via == "git" && being_written(engine, info, rel, &res) {
        engine.request_scan(&info.toplevel);
        return out;
    }
    let Some((new, indexed)) = reread(engine, info, rel, &res) else { return out };
    if indexed.is_some() != new.is_some() {
        link_again(engine, info, &res, new.is_some());
    }
    let logged = engine.told_version(&res, &info.toplevel);
    let before = Before::of(logged.as_ref(), indexed.as_deref());
    // (an "edit": of a migration that is there already)
    let wrote = || if new.is_none() { "delete" } else if migration(&res).is_some() && on_base(engine, info, rel) { "edit" } else { "write" };
    if before.hash.as_ref() == new.as_ref().map(|n| &n.hash) {
        // (the scanner may have read what the agent wrote before its hook came to say so: it is the
        // agent's all the same. Git is asked only of a file that the last scan found changed, or that
        // changed since HEAD last moved)
        let listed = || engine.read(|s| s.worktrees.get(&info.toplevel).is_some_and(|w| w.dirty.iter().any(|d| d.path == rel)));
        let changed_since = || head_moved(&info.root).is_none_or(|t| changed_at(&info.root, rel) >= t);
        let unsaid = via == "hook" && logged.is_none() && new.is_some() && (listed() || changed_since()) && git(&info.root, &["status", "--porcelain", "--", rel]).is_some_and(|s| !s.is_empty());
        out.extend(agent.filter(|_| unsaid).map(|a| written(engine, a, &res, info, wrote(), indexed.as_deref(), new.as_deref(), via)));
        return out;
    }
    if via == "sync" {
        // the new baseline, contract included, without a contract-change notice: whoever made
        // the change was reported when they made it
        out.extend(agent.map(|a| touched(a, &res, info, if new.is_none() { "delete" } else { "write" }, new.as_deref(), via)));
        if let Some(n) = new.as_ref().filter(|_| !is_test(rel)) {
            out.extend(taken_back(engine, info, rel, &res, n, &before, indexed.as_deref()));
        }
    } else {
        let changed = contract_changed(engine, info, &res, &before, new.as_deref());
        if let Some(agent) = agent {
            // (an edit that brings no new word begins to use nothing)
            let same_words = indexed.as_ref().zip(new.as_ref()).is_some_and(|(o, n)| o.hash != n.hash && (&o.names, &o.uses, &o.api_used, &o.api_methods) == (&n.names, &n.uses, &n.api_used, &n.api_methods));
            // (nor what an older State recorded: from this edit on the log has it in today's form)
            let as_now = logged.as_ref().zip(new.as_ref()).is_some_and(|(l, n)| comparable(&l.contract, &n.contract));
            let body = written(engine, agent, &res, info, wrote(), indexed.as_deref(), new.as_deref(), via);
            let begins = matches!(&body, Body::Touched { recalled, .. } if !recalled.is_empty());
            if !begins && as_now && !changed && said_already(engine, agent, &res, same_words) {
                engine.metrics.coalesced.fetch_add(1, Relaxed);
            } else {
                out.push(body);
            }
        }
        if changed {
            out.extend(contract_change(engine, agent, info, rel, &res, &before.exports, &new.unwrap_or_default()));
        }
    }
    out.extend(check_dependents(engine, info, &res));
    out
}

/// Whether another write of this file by this agent tells nobody anything: it wrote it just now, no
/// copy of someone else has to be compared with it, and it builds on nothing that others changed
/// lately (which it may use since this edit, unless that left it the `same_words`).
fn said_already(engine: &Engine, agent: &str, res: &str, same_words: bool) -> bool {
    let (last, matters) = engine.read(|s| {
        let touches = s.touches.get(res);
        let contested = s.conflicts.values().any(|c| c.status == "open" && c.resources.iter().any(|r| r == res));
        let shared = touches.is_some_and(|m| m.iter().any(|(o, t)| o != agent && t.last_write > 0));
        (touches.and_then(|m| m.get(agent)).map(|t| t.last_write).unwrap_or(0), contested || shared)
    });
    if matters || now_ms() - last.max(overlay(engine, agent, "write", res)) >= WRITE_DEDUP {
        return false;
    }
    if same_words {
        return true;
    }
    let since = now_ms() - OVERLAP_WINDOW;
    let others = |s: &State, r: &str| s.changes_of(r).any(|c| c.ts >= since && c.agent.as_deref() != Some(agent));
    let idx = engine.index.read().unwrap();
    !engine.read(|s| crate::api_news::builds_on(s, &idx, res, since).iter().any(|(r, _)| others(s, r)))
}

/// Whether what a file offers is another than before, for anyone to build on. Nothing builds on the
/// names in a test file (shared helpers have other names).
fn contract_changed(engine: &Engine, info: &GitInfo, res: &str, before: &Before, new: Option<&FileInfo>) -> bool {
    let contract = new.and_then(|n| n.contract.clone());
    if is_test(res) || before.hash.is_none() || before.contract == contract || !comparable(&before.contract, &contract) {
        return false;
    }
    // (a file that a change here deleted or emptied, and that is written again, had one)
    before.contract.is_some() || engine.read(|s| s.changes_of(res).any(|c| c.worktree.as_deref() == Some(info.toplevel.as_str()) && !c.removed.is_empty()))
}

/// What a file offers now that it did not, and the other way round; None when that is nothing.
fn contract_change(engine: &Engine, agent: Option<&str>, info: &GitInfo, rel: &str, res: &str, old: &BTreeSet<String>, new: &FileInfo) -> Option<Body> {
    let mut body = contract_body(agent, res, &info.toplevel, old, new);
    let Body::ContractChanged { removed, added, .. } = &mut body else { return None };
    // in the middle of a merge or a rebase the file also takes in what others changed
    if git_busy(&info.root) {
        engine.read(|s| {
            let others = |c: &&ContractChange| c.agent.as_deref() != agent;
            removed.retain(|l| !s.changes_of(res).filter(others).any(|c| c.removed.contains(l)));
            added.retain(|l| !s.files.get(res).is_some_and(|m| m.iter().any(|(w, f)| *w != info.toplevel && f.exports.contains(l))));
        });
        // (and what somebody changed whom State does not see)
        if let Some((base, theirs)) = merged_in(&info.root) {
            let had = |commit: String| {
                let text = git(&info.root, &["show", &format!("{commit}:{rel}")]).unwrap_or_default();
                aligned(old, &analyze_text(Path::new(&info.root), rel, &text).exports)
            };
            let (base, theirs) = (had(base), had(theirs));
            removed.retain(|l| theirs.contains(l) || !base.contains(l));
            added.retain(|l| base.contains(l) || !theirs.contains(l));
        }
    }
    let nothing = removed.is_empty() && added.is_empty();
    (!nothing).then_some(body)
}

/// A change that was made here and is gone (checkout --, reset --hard, a revert pulled in) is over;
/// one made on another branch than the one checked out now is still there, and one that was stashed
/// is set aside.
fn taken_back(engine: &Engine, info: &GitInfo, rel: &str, res: &str, new: &FileInfo, before: &Before, indexed: Option<&FileInfo>) -> Vec<Body> {
    let gone: Vec<Body> = engine.read(|s| {
        let here = |c: &&ContractChange| c.worktree.as_deref() == Some(info.toplevel.as_str()) && ["", info.branch.as_str()].contains(&crate::api_news::branch_now(s, res, c).as_str());
        let undone = |c: &ContractChange| {
            let (removed, added) = c.undone_by(&aligned(&c.removed.iter().chain(&c.added).cloned().collect(), &new.exports));
            let exports = aligned(&before.exports, &new.exports).into_iter().collect();
            (!removed.is_empty() || !added.is_empty()).then(|| Body::ContractChanged { agent: c.agent.clone(), resource: res.to_string(), worktree: c.worktree.clone(), removed, added, contract: new.contract.clone(), exports })
        };
        s.changes_of(res).filter(here).filter_map(undone).collect()
    });
    // (the index saw the last edits of a body, the log may not have them)
    let was = [before.hash.as_deref(), indexed.map(|o| o.hash.as_str())];
    let stashed = || git(&info.root, &["show", &format!("refs/stash:{rel}")]).is_some_and(|t| was.contains(&Some(index::hash_hex(t.as_bytes()).as_str())));
    if gone.is_empty() || stashed() { vec![] } else { gone }
}

fn observe_read(engine: &Engine, agent: &str, info: &GitInfo, rel: &str) -> Vec<Body> {
    let mut out = index_worktree(engine, info);
    if engine.remote || !Path::new(&info.root).join(rel).is_file() {
        return out;
    }
    let res = file_res(&info.repo, rel);
    let recent = engine.read(|s| s.touches.get(&res).and_then(|m| m.get(agent)).map(|t| t.last_read.max(t.last_write)).unwrap_or(0)).max(overlay(engine, agent, "read", &res));
    if now_ms() - recent < READ_DEDUP {
        engine.metrics.coalesced.fetch_add(1, Relaxed);
        return out;
    }
    out.push(touched(agent, &res, info, "read", engine.index.read().unwrap().get(&res, &info.toplevel), "hook"));
    out
}

/// Whether a file holds tests, by its name: test_x.py, x_test.go, x.test.ts, x.spec.ts.
fn is_test(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let stem = name.split('.').next().unwrap_or(name);
    stem.starts_with("test_") || stem.ends_with("_test") || name.contains(".test.") || name.contains(".spec.")
}

/// Whether the branch work is merged into has this file already: a change to it creates nothing.
/// (Made, committed and pushed in one step it is there too, and is new all the same.)
fn on_base(engine: &Engine, info: &GitInfo, rel: &str) -> bool {
    let (root, base) = (&info.root, base_branch(&info.root));
    let has = |commit: &str| git(root, &["cat-file", "-e", &format!("{commit}:{rel}")]).is_some();
    if !has(&base) {
        return false;
    }
    let seen = engine.read(|s| s.worktrees.get(&info.toplevel).map(|w| (w.head.clone(), w.updated))).filter(|(h, _)| !h.is_empty() && !has(h));
    let committed_here = |(seen, at): (String, Ms)| {
        let line = |args: &[&str]| git(root, args).map(|o| o.trim().to_string());
        let added = line(&["log", "-1", "--diff-filter=A", "--format=%H", &base, "--", rel])?;
        Some(head_moves(root, &seen, &line(&["rev-parse", "HEAD"])?, at)?.iter().any(|m| m.made && m.to == added))
    };
    !seen.and_then(committed_here).unwrap_or(false)
}

// ---------------------------------------------------------------- conflicts it is part of

/// An open dependency conflict whose dependent file is this worktree's.
struct Open {
    id: String,
    /// who works on the dependent file
    agent: String,
    changed: String,
    dep: String,
    change: ContractChange,
    /// what the changed file offers by now where it was changed
    now: Option<BTreeSet<String>>,
    /// what the last check said
    last: Option<String>,
}

fn open_on(engine: &Engine, info: &GitInfo, res: &str) -> Vec<Open> {
    engine.read(|s| {
        let open = |c: &Conflict| {
            let [changed, dep] = c.resources.as_slice() else { return None };
            if c.status != "open" || c.kind != "dependency" || changed != res && dep != res {
                return None;
            }
            let agent = c.agents.get(1)?.clone();
            // the dependent agent's copy is the one that matters
            if s.agents.get(&agent)?.worktree.as_deref() != Some(info.toplevel.as_str()) {
                return None;
            }
            let change = s.changes_of(changed).find(|cc| cc.agent == c.agents.first().cloned())?;
            Some(Open { id: c.id.clone(), agent, changed: changed.clone(), dep: dep.clone(), change: change.clone(), now: crate::api_news::changed_copy(s, changed, change), last: c.check.clone() })
        };
        s.conflicts.values().filter_map(open).collect()
    })
}

/// This file is one side of open dependency conflicts in this worktree: check the text of the
/// dependent file against each contract change and log the verdict (only when it changed since the
/// last check).
fn check_dependents(engine: &Engine, info: &GitInfo, res: &str) -> Vec<Body> {
    let mut out = Vec::new();
    for mut o in open_on(engine, info, res) {
        let Some((verdict, evidence)) = judge(engine, info, &mut o) else { continue };
        if verdict == "ok" || o.last != Some(format!("{verdict}: {evidence}")) {
            out.push(Body::ConflictChecked { id: o.id, agent: o.agent, verdict, evidence });
        }
    }
    out
}

/// Open problems are looked at again now and then, and closed where nothing is left to adapt: the file
/// may have changed while no State was there, and a newer build may read it better than the one that
/// said it does not match.
pub fn look_again(engine: &Engine) {
    if engine.remote {
        return;
    }
    let open: BTreeSet<(String, String)> = engine.read(|s| {
        let place = |a: &String| s.agents.get(a).and_then(|a| a.worktree.clone());
        s.conflicts.values().filter(|c| c.status == "open" && c.kind == "dependency").filter_map(|c| Some((place(c.agents.get(1)?)?, c.resources.get(1)?.clone()))).collect()
    });
    for (wt, dep) in open {
        // (a copy that is not indexed yet says nothing)
        if engine.index.read().unwrap().get(&dep, &wt).is_none() {
            continue;
        }
        let Some(info) = engine.git_info(&wt) else { continue };
        let mut found = check_dependents(engine, &info, &dep);
        found.retain(|b| matches!(b, Body::ConflictChecked { verdict, .. } if verdict == "ok"));
        if !found.is_empty() {
            let _ = engine.commit("git", None, found);
        }
    }
}

/// Whether the dependent file still has to change, and what says so. None: nothing to say yet.
fn judge(engine: &Engine, info: &GitInfo, o: &mut Open) -> Option<(String, String)> {
    use crate::contracts::{asks, check, names, Uses, What};
    let (changed, dep, cc) = (&o.changed, &o.dep, &mut o.change);
    let rel = |r: &str| r.strip_prefix(&file_res(&info.repo, "")).unwrap_or(r).to_string();
    let source = rel(changed);
    // what the change is by now: its author or another may have gone on, in the edit that is
    // being looked at too (the index has it, the log not yet)
    let here = cc.worktree.as_deref() == Some(info.toplevel.as_str());
    let now = if here { engine.index.read().unwrap().get(changed, &info.toplevel).map(|f| f.exports.clone()) } else { o.now.take() };
    if let Some(now) = now.filter(|_| !cc.removed.iter().chain(&cc.added).any(|l| withheld(l))) {
        (cc.removed, cc.added) = cc.as_it_is(&now, &o.agent);
        cc.exports = now.into_iter().collect();
    }
    let text = std::fs::read_to_string(Path::new(&info.root).join(rel(dep))).unwrap_or_default();
    // a pull writes both files, and the index may have looked at one of them so far
    let known = engine.index.read().unwrap().get(dep, &info.toplevel).cloned();
    let file = known.map(|f| if f.hash == index::hash_hex(text.as_bytes()) { f } else { analyze_text(Path::new(&info.root), &rel(dep), &text) });
    if let Some(wt) = cc.worktree.as_deref() {
        let idx = engine.index.read().unwrap();
        cc.removed.retain(|l| !idx.still_there(changed, wt, l));
    }
    let asks = asks(&cc.removed, &cc.added, &cc.exports);
    let (mine, imports, linked, mut asks) = {
        let idx = engine.index.read().unwrap();
        let get = |r: &str| idx.get(r, &info.toplevel);
        let mine = get(changed).cloned();
        // it imports the file, directly or through others, or calls a route it has or had
        let imports = |f: &FileInfo| f.imports.contains(&source);
        let imported = file.as_ref().is_some_and(|f| imports(f) || f.imports.iter().any(|i| get(&file_res(&info.repo, i)).is_some_and(imports)) || idx.takes_through(f, changed, &info.toplevel));
        let routes = asks.iter().flat_map(|a| &a.users).filter(|u| u.starts_with('/')).chain(mine.iter().flat_map(|m| &m.api_provided));
        let linked = imported || file.as_ref().is_none_or(|f| routes.into_iter().any(|p| idx.calls(f, changed, p)));
        let asks = match &file {
            // (a caller of its routes was asked only what its text showed then, and may be adapted now)
            Some(f) if !imported && linked => idx.asked_of_caller(changed, f, idx.without_replaced(changed, f, asks, &cc.exports), &cc.exports, &|_| true),
            Some(f) => idx.without_replaced(changed, f, asks, &cc.exports),
            None => asks,
        };
        (mine, imported, linked, asks)
    };
    let linked = linked || engine.read(|s| s.edges.iter().any(|e| e.from == *dep && e.to == *changed));
    // the copy came to have the change (a pull, a merge)
    let pulled = !here && match &mine {
        Some(f) => cc.added.iter().all(|l| f.exports.contains(l)) && !cc.removed.iter().any(|l| f.exports.contains(l)),
        None => cc.exports.is_empty(),
    };
    if changed == dep {
        return pulled.then(|| ("ok".into(), "it has the new version now".into()));
    }
    let mut has: BTreeSet<String> = BTreeSet::new();
    names(&text, &mut |n| {
        has.insert(n.to_string());
    });
    let idx = engine.index.read().unwrap();
    // Where the change was made the dependent file is the very same: its author went on with it as it
    // is, so a word that also is the name of what went away does not say that it is used.
    let same = |f: &FileInfo| cc.worktree.as_ref().and_then(|w| idx.get(dep, w)).is_some_and(|t| t.hash == f.hash);
    if let Some(f) = file.as_ref().filter(|f| pulled && same(f)) {
        let module = source.rsplit('/').find_map(|p| p.split('.').next().filter(|p| *p != "mod")).unwrap_or("");
        let reached = |n: &str| if source.ends_with(".rs") { text.contains(&format!("{module}::{n}")) } else { has.contains(&format!(".{n}")) };
        asks.retain(|a| !matches!(&a.what, What::Drop(n) if !n.starts_with('/') && !(a.exports && idx.takes(changed, f, n) == Some(true)) && !reached(n) && !(!a.exports && has.contains(&format!(".{n}")))));
    }
    let uses = Uses { has: &|n| if let Some(path) = n.find('/').filter(|_| file.is_none()) { text.contains(&n[path..]) } else { idx.uses_name(changed, file.as_ref(), n, &|n| has.contains(n)) }, takes: &|n| idx.takes_in(changed, file.as_ref()?, n, cc.worktree.as_deref()), imports };
    Some(match check(&asks, &text, &uses) {
        (v, _) if v == "unknown" && pulled => ("ok".into(), "its copy has the change now".into()),
        (v, _) if v != "ok" && !linked && mine.is_some() => ("ok".into(), "it no longer uses that file".into()),
        found => found,
    })
}
