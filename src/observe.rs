//! What an agent read and wrote, and what a scan found changed, as events: a touch, a change of the
//! file's contract against what the log last knew of it, a verdict on a conflict it is part of.

use crate::engine::{Engine, READ_DEDUP, WRITE_DEDUP};
use crate::git::{base_branch, git, git_busy, head_moves, GitInfo};
use crate::credit::worktree_agent;
use crate::index::{self, file_res, FileInfo};
use crate::model::*;
use std::collections::{BTreeSet, HashMap, HashSet};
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

/// First sight of a worktree: index every tracked code file. Serialized by a lock so
/// a concurrent observer never sees a half-built index. Returns contract changes that happened
/// while nobody was watching (the persisted baseline disagrees with the files on disk).
pub fn index_worktree(engine: &Engine, info: &GitInfo) -> Vec<Body> {
    if engine.index.read().unwrap().scanned.contains(&info.toplevel) {
        return vec![];
    }
    let _guard = engine.scan_lock.lock().unwrap();
    if engine.index.read().unwrap().scanned.contains(&info.toplevel) {
        return vec![];
    }
    let (t0, began) = (std::time::Instant::now(), std::time::SystemTime::now());
    // The baseline is what is committed (HEAD): a file already modified when we first look must
    // still count as changed, and an untracked file as new. `ls-files -s` gives each tracked
    // file's blob id, so a version already analysed for another worktree is reused, not re-parsed.
    if engine.remote || info.root.is_empty() {
        return vec![];
    }
    let listing = git(&info.root, &["ls-files", "-s"]).unwrap_or_default();
    let modified: HashSet<String> = git(&info.root, &["diff", "--name-only", "HEAD"]).unwrap_or_default().lines().map(|l| l.to_string()).collect();
    let root = Path::new(&info.root);
    let exists = |r: &str| root.join(r).is_file();
    // edited while this runs, after git looked
    let late = |r: &str| std::fs::metadata(root.join(r)).and_then(|m| m.modified()).is_ok_and(|t| t >= began);
    // tsconfig paths, workspace packages and crates, read once for this scan
    let js = index::Configs::new(root);
    let mut batch: Vec<(String, String, Arc<FileInfo>)> = Vec::new();
    let mut fresh: Vec<(String, Arc<FileInfo>)> = Vec::new();
    let mut todo: Vec<(String, String, String)> = Vec::new();
    for line in listing.lines() {
        let Some((meta, rel)) = line.split_once('\t') else { continue };
        if !index::is_code(rel) {
            continue;
        }
        let blob = meta.split_whitespace().nth(1).unwrap_or("");
        let res = file_res(&info.repo, rel);
        let key = format!("{res}@{blob}");
        let cached = engine.index.read().unwrap().blobs.get(&key).cloned();
        match cached {
            Some(a) => batch.push((rel.to_string(), res, a)),
            None => todo.push((rel.to_string(), res, key)),
        }
    }
    // parse what is new on every core; reading HEAD blobs stays serial (one git process each)
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    let chunk = todo.len().div_ceil(threads).max(1);
    let parsed: Vec<(String, String, String, Arc<FileInfo>)> = std::thread::scope(|sc| {
        let handles: Vec<_> = todo
            .chunks(chunk)
            .map(|part| {
                let exists = &exists;
                let js = &js;
                let (modified, late) = (&modified, &late);
                sc.spawn(move || {
                    part.iter()
                        .filter_map(|(rel, res, key)| {
                            let read = if modified.contains(rel) { None } else { std::fs::read_to_string(root.join(rel)).ok().filter(|_| !late(rel)) };
                            let content = read.or_else(|| git(&info.root, &["show", &format!("HEAD:{rel}")]))?;
                            Some((rel.clone(), res.clone(), key.clone(), Arc::new(index::analyze(rel, &content, exists, Some(js)))))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    for (rel, res, key, a) in parsed {
        // (what is staged, or was committed meanwhile, has another blob than the text that was read)
        if !modified.contains(&rel) && !late(&rel) {
            fresh.push((key, a.clone()));
        }
        batch.push((rel, res, a));
    }
    let baseline: HashMap<String, FileVer> = engine.read(|s| {
        s.files.iter().filter_map(|(r, m)| m.get(&info.toplevel).filter(|f| !f.exports.is_empty()).map(|f| (r.clone(), f.clone()))).collect()
    });
    let agent = worktree_agent(engine, &info.toplevel);
    let mut out = Vec::new();
    {
        let mut idx = engine.index.write().unwrap();
        for (k, a) in fresh {
            idx.blobs.insert(k, a);
        }
        for (rel, res, fi) in batch {
            // (of a file with edits, this is the committed version: the scan looks at what is there)
            if let Some(base) = baseline.get(&res).filter(|_| !modified.contains(&rel)) {
                if !is_test(&res) && base.contract != fi.contract && crate::index::comparable(&base.contract, &fi.contract) {
                    let old: BTreeSet<String> = base.exports.iter().cloned().collect();
                    out.push(contract_body(agent.as_deref(), &res, &info.toplevel, &old, &fi));
                }
            }
            idx.put(res, &info.toplevel, fi);
        }
        idx.scanned.insert(info.toplevel.clone());
        idx.scan_ms.insert(info.toplevel.clone(), t0.elapsed().as_millis());
        engine.metrics.index_files.store(idx.file_count() as u64, Relaxed);
    }
    // an edge ships the new worktree's index to the cloud
    if let Some(f) = engine.follower.lock().unwrap().clone() {
        f.announce(info);
    }
    out
}

/// On an edge: what this machine sent but the replica may not show yet.
pub fn overlay(engine: &Engine, agent: &str, action: &str, res: &str) -> Ms {
    engine.follower.lock().unwrap().as_ref().map(|f| f.recent(agent, action, res)).unwrap_or(0)
}

/// The new export lines in the same form as the baseline: fingerprints when the baseline came
/// back from a cloud this machine withholds its API from.
fn aligned(old: &BTreeSet<String>, new: &BTreeSet<String>) -> BTreeSet<String> {
    if old.iter().any(|l| index::withheld(l)) {
        new.iter().map(|l| index::api_line(l)).collect()
    } else {
        new.clone()
    }
}

fn contract_body(agent: Option<&str>, res: &str, wt: &str, old: &BTreeSet<String>, new: &FileInfo) -> Body {
    let new = &FileInfo { exports: aligned(old, &new.exports), ..new.clone() };
    Body::ContractChanged {
        agent: agent.map(|a| a.to_string()),
        resource: res.to_string(),
        worktree: Some(wt.to_string()),
        removed: old.difference(&new.exports).cloned().collect(),
        added: new.exports.difference(old).cloned().collect(),
        contract: new.contract.clone(),
        exports: new.exports.iter().cloned().collect(),
    }
}

fn analyze_any(root: &Path, rel: &str) -> Option<FileInfo> {
    if index::is_code(rel) {
        return index::analyze_path(root, rel);
    }
    let p = root.join(rel);
    let meta = std::fs::metadata(&p).ok()?;
    if !meta.is_file() || meta.len() > 4 * 1024 * 1024 {
        return None;
    }
    let data = std::fs::read(&p).ok()?;
    Some(FileInfo { hash: index::hash_hex(&data), ..Default::default() })
}

pub fn filever(f: &FileInfo) -> FileVer {
    FileVer { hash: f.hash.clone(), contract: f.contract.clone(), exports: f.exports.iter().cloned().collect() }
}

/// A file may have changed in a worktree: re-index it and return the coordination events that
/// change implies (a deduplicated touch, a contract change). The contract baseline is the
/// persisted state (`State.files`), falling back to the index, so restarts and the order in which
/// hooks and the scanner see a change do not matter.
pub fn observe_write(engine: &Engine, agent: Option<&str>, info: &GitInfo, rel: &str, via: &str) -> Vec<Body> {
    if engine.remote {
        return vec![];
    }
    let mut out = index_worktree(engine, info);
    let res = file_res(&info.repo, rel);
    let root = Path::new(&info.root);
    let mut new = analyze_any(root, rel);
    if new.is_none() && root.join(rel).is_file() {
        return out; // it is there and cannot be read (or is too big to look at): not deleted
    }
    // half-written, or half-merged with conflict markers in it: an export that cannot be read is
    // not one removed, so the file keeps what it last was (after a restart only the log knows)
    // until it parses again
    let broken = new.as_ref().is_some_and(|n| n.broken);
    let logged = broken.then(|| engine.read(|s| s.files.get(&res)?.get(&info.toplevel).filter(|f| !f.exports.is_empty() && !f.exports.iter().any(|l| index::withheld(l))).cloned())).flatten();
    let old_idx = {
        let mut idx = engine.index.write().unwrap();
        if let (true, Some(n), Some(o)) = (broken, &mut new, idx.get(&res, &info.toplevel).filter(|o| !o.broken)) {
            let (contract, exports) = logged.map(|f| (f.contract, f.exports.into_iter().collect())).unwrap_or_else(|| (o.contract.clone(), o.exports.clone()));
            if !exports.is_subset(&n.exports) {
                *n = FileInfo { hash: n.hash.clone(), contract, exports, ..o.clone() };
            }
        }
        match &new {
            Some(n) => idx.put(res.clone(), &info.toplevel, Arc::new(n.clone())),
            None => idx.remove(&res, &info.toplevel),
        }
    };
    let changed_on_disk = old_idx.as_ref().map(|o| Some(&o.hash) != new.as_ref().map(|n| &n.hash)).unwrap_or(new.is_some());
    if changed_on_disk {
        if let Some(f) = engine.follower.lock().unwrap().clone() {
            f.index_delta(crate::edge::IndexDelta { wt: info.toplevel.clone(), repo: info.repo.clone(), rel: rel.to_string(), info: new.clone() });
        }
    }
    // a file that was imported before it was there: whoever did depends on it from now on
    if old_idx.is_none() && new.is_some() {
        let waiting = engine.index.read().unwrap().waiting_for(&res, &info.toplevel);
        // (a hundred: `utils` or `types` may be missing in every file, and a hook waits for this)
        for rel in waiting.into_iter().take(100) {
            let Some(again) = index::analyze_path(root, &rel).filter(|f| !f.broken) else { continue };
            {
                let mut idx = engine.index.write().unwrap();
                let importer = file_res(&info.repo, &rel);
                if idx.get(&importer, &info.toplevel).is_none_or(|f| f.hash != again.hash) {
                    continue; // it changed too, which is looked at on its own
                }
                idx.put(importer, &info.toplevel, Arc::new(again.clone()));
            }
            if let Some(f) = engine.follower.lock().unwrap().clone() {
                f.index_delta(crate::edge::IndexDelta { wt: info.toplevel.clone(), repo: info.repo.clone(), rel, info: Some(again) });
            }
        }
    }
    let (base, recent, contested, shared) = engine.read(|s| {
        let base = s.files.get(&res).and_then(|m| m.get(&info.toplevel)).cloned();
        let recent = agent.and_then(|a| s.touches.get(&res).and_then(|m| m.get(a)).map(|t| t.last_write)).unwrap_or(0).max(overlay(engine, agent.unwrap_or(""), "write", &res));
        let contested = s.conflicts.values().any(|c| c.status == "open" && c.resources.contains(&res));
        // someone else has this file too: every write matters for whether the copies still match
        let shared = s.touches.get(&res).map(|m| m.iter().any(|(o, t)| Some(o.as_str()) != agent && t.last_write > 0)).unwrap_or(false);
        (base, recent, contested, shared)
    });
    // baseline: what the log last recorded for this worktree, else what the index had
    let old_hash = base.as_ref().map(|b| b.hash.clone()).or_else(|| old_idx.as_ref().map(|o| o.hash.clone()));
    let (old_contract, old_exports): (Option<String>, BTreeSet<String>) = match (&base, &old_idx) {
        (Some(b), _) if b.contract.is_some() || !b.exports.is_empty() => (b.contract.clone(), b.exports.iter().cloned().collect()),
        (_, Some(o)) => (o.contract.clone(), o.exports.clone()),
        (Some(b), None) => (b.contract.clone(), BTreeSet::new()),
        (None, None) => (None, BTreeSet::new()),
    };
    let existed = old_hash.is_some();
    let unchanged = match (&old_hash, &new) {
        (Some(h), Some(n)) => *h == n.hash,
        (None, None) => true,
        _ => false,
    };
    if unchanged {
        return out;
    }
    let new_contract = new.as_ref().and_then(|n| n.contract.clone());
    // nothing builds on the names in a test file (shared helpers have other names)
    // (a file that a change here deleted or emptied, and that is written again, had one)
    let had_api = old_contract.is_some() || existed && engine.read(|s| s.changes_of(&res).any(|c| c.worktree.as_deref() == Some(info.toplevel.as_str()) && !c.removed.is_empty()));
    let contract_changed = !is_test(rel) && existed && had_api && old_contract != new_contract && crate::index::comparable(&old_contract, &new_contract);
    if via == "sync" {
        // the new baseline, contract included, without a contract-change notice: whoever made
        // the change was reported when they made it
        if let Some(agent) = agent {
            out.push(Body::Touched { agent: agent.to_string(), resource: res.clone(), action: if new.is_none() { "delete".into() } else { "write".into() }, worktree: Some(info.toplevel.clone()), file: new.as_ref().map(filever), via: via.into() });
        }
        // but a change that was made here and is gone (checkout --, reset --hard, a revert pulled
        // in) is over; one made on another branch than the one checked out now is still there, and
        // one that was stashed is set aside
        if let Some(n) = new.as_ref().filter(|_| !is_test(rel)) {
            let gone: Vec<Body> = engine.read(|s| {
                let here = |c: &&crate::model::ContractChange| c.worktree.as_deref() == Some(info.toplevel.as_str()) && ["", info.branch.as_str()].contains(&crate::reactor::branch_now(s, &res, c).as_str());
                s.changes_of(&res)
                    .filter(here)
                    .filter_map(|c| {
                        let (removed, added) = c.undone_by(&aligned(&c.removed.iter().chain(&c.added).cloned().collect(), &n.exports));
                        (!removed.is_empty() || !added.is_empty()).then(|| Body::ContractChanged { agent: c.agent.clone(), resource: res.clone(), worktree: c.worktree.clone(), removed, added, contract: n.contract.clone(), exports: aligned(&old_exports, &n.exports).into_iter().collect() })
                    })
                    .collect()
            });
            // (the index saw the last edits of a body, the log may not have them)
            let was = [old_hash.as_deref(), old_idx.as_ref().map(|o| o.hash.as_str())];
            let stashed = || git(&info.root, &["show", &format!("refs/stash:{rel}")]).is_some_and(|t| was.contains(&Some(index::hash_hex(t.as_bytes()).as_str())));
            if !gone.is_empty() && !stashed() {
                out.extend(gone);
            }
        }
        out.extend(check_dependents(engine, info, &res));
        return out;
    }
    if let Some(agent) = agent {
        // (it may use now what others changed in a file it builds on: that is looked at with the edit)
        let builds_on_a_change = || {
            let on = engine.index.read().unwrap().dependencies(&res);
            engine.read(|s| on.iter().any(|d| s.contract_changes.contains_key(&d.resource)))
        };
        if now_ms() - recent < WRITE_DEDUP && !contract_changed && new.is_some() && !contested && !shared && base.is_some() && !builds_on_a_change() {
            engine.metrics.coalesced.fetch_add(1, Relaxed);
        } else {
            out.push(Body::Touched {
                agent: agent.to_string(),
                resource: res.clone(),
                action: if new.is_none() { "delete" } else if crate::model::migration(&res).is_some() && on_base(engine, info, rel) { "edit" } else { "write" }.into(),
                worktree: Some(info.toplevel.clone()),
                file: new.as_ref().map(filever),
                via: via.into(),
            });
        }
    }
    let mut change = None;
    if contract_changed {
        let n = new.unwrap_or_default();
        let now_exports = aligned(&old_exports, &n.exports);
        if old_exports.difference(&now_exports).next().is_some() || now_exports.difference(&old_exports).next().is_some() || new_contract.is_none() {
            let mut body = contract_body(agent, &res, &info.toplevel, &old_exports, &n);
            if let Body::ContractChanged { removed, added, .. } = &mut body {
                // in the middle of a merge or a rebase the file also takes in what others changed
                if git_busy(&info.root) {
                    engine.read(|s| {
                        let others = |c: &&crate::model::ContractChange| c.agent.as_deref() != agent;
                        removed.retain(|l| !s.changes_of(&res).filter(others).any(|c| c.removed.contains(l)));
                        added.retain(|l| !s.files.get(&res).map(|m| m.iter().any(|(w, f)| *w != info.toplevel && f.exports.contains(l))).unwrap_or(false));
                    });
                }
            }
            change = Some(body).filter(|b| !matches!(b, Body::ContractChanged { removed, added, .. } if removed.is_empty() && added.is_empty()));
        }
    }
    let checked = check_dependents(engine, info, &res);
    out.extend(change);
    out.extend(checked);
    out
}

/// Whether a file holds tests, by its name: test_x.py, x_test.go, x.test.ts, x.spec.ts.
fn is_test(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let stem = name.split('.').next().unwrap_or(name);
    stem.starts_with("test_") || stem.ends_with("_test") || name.contains(".test.") || name.contains(".spec.")
}

/// This file is one side of open dependency conflicts in this worktree: check the text of the
/// dependent file against each contract change and log the verdict (only when it changed since the
/// last check).
fn check_dependents(engine: &Engine, info: &GitInfo, res: &str) -> Vec<Body> {
    use crate::contracts::{asks, check, names, Uses};
    type Open = (String, String, Vec<String>, ContractChange, Option<BTreeSet<String>>, Option<String>);
    let open: Vec<Open> = engine.read(|s| {
        s.conflicts
            .values()
            .filter(|c| c.status == "open" && c.kind == "dependency" && c.resources.len() == 2 && c.resources.iter().any(|r| r == res))
            .filter_map(|c| {
                let agent = c.agents.get(1)?.clone();
                // the dependent agent's copy is the one that matters
                if s.agents.get(&agent).and_then(|a| a.worktree.as_deref()) != Some(info.toplevel.as_str()) {
                    return None;
                }
                let cc = s.changes_of(&c.resources[0]).find(|cc| cc.agent == c.agents.first().cloned())?;
                Some((c.id.clone(), agent, c.resources.clone(), cc.clone(), crate::reactor::changed_copy(s, &c.resources[0], cc), c.check.clone()))
            })
            .collect()
    });
    let mut out = Vec::new();
    for (id, agent, sides, mut cc, now, last) in open {
        let (changed, dep) = (&sides[0], &sides[1]);
        let rel = |r: &str| r.strip_prefix(&file_res(&info.repo, "")).unwrap_or(r).to_string();
        let source = rel(changed);
        // what the change is by now: its author or another may have gone on, in the edit that is
        // being looked at too (the index has it, the log not yet)
        let here = cc.worktree.as_deref() == Some(info.toplevel.as_str());
        let now = if here { engine.index.read().unwrap().get(changed, &info.toplevel).map(|f| f.exports.clone()) } else { now };
        if let Some(now) = now.filter(|_| !cc.removed.iter().chain(&cc.added).any(|l| index::withheld(l))) {
            (cc.removed, cc.added) = cc.as_it_is(&now, &agent);
            cc.exports = now.into_iter().collect();
        }
        let asks = asks(&cc.removed, &cc.added, &cc.exports);
        let (mine, file, imports, linked, asks) = {
            let idx = engine.index.read().unwrap();
            let get = |r: &str| idx.get(r, &info.toplevel);
            let (mine, file) = (get(changed).cloned(), get(dep).cloned());
            // it imports the file, directly or through others, or calls a route it has or had
            let imports = |f: &FileInfo| f.imports.contains(&source);
            let imported = file.as_ref().is_some_and(|f| imports(f) || f.imports.iter().any(|i| get(&file_res(&info.repo, i)).is_some_and(imports)) || idx.takes_through(f, changed, &info.toplevel));
            let routes = asks.iter().flat_map(|a| &a.users).filter(|u| u.starts_with('/')).chain(mine.iter().flat_map(|m| &m.api_provided));
            let linked = imported || file.as_ref().is_none_or(|f| routes.into_iter().any(|p| idx.calls(f, changed, p)));
            let asks = match &file {
                Some(f) => idx.without_replaced(changed, f, asks, &cc.exports),
                None => asks,
            };
            (mine, file, imported, linked, asks)
        };
        let linked = linked || engine.read(|s| s.edges.iter().any(|e| e.from == *dep && e.to == *changed));
        // the copy came to have the change (a pull, a merge)
        let pulled = !here && match &mine {
            Some(f) => cc.added.iter().all(|l| f.exports.contains(l)) && !cc.removed.iter().any(|l| f.exports.contains(l)),
            None => cc.exports.is_empty(),
        };
        let (verdict, evidence) = if changed == dep {
            if !pulled {
                continue;
            }
            ("ok".to_string(), "it has the new version now".to_string())
        } else {
            let text = std::fs::read_to_string(Path::new(&info.root).join(rel(dep))).unwrap_or_default();
            let mut has: BTreeSet<String> = BTreeSet::new();
            names(&text, &mut |n| {
                has.insert(n.to_string());
            });
            let idx = engine.index.read().unwrap();
            let uses = Uses { has: &|n| if file.is_none() && n.starts_with('/') { text.contains(n) } else { idx.uses_name(changed, file.as_ref(), n, &|n| has.contains(n)) }, imports };
            match check(&asks, &text, &uses) {
                (v, _) if v == "unknown" && pulled => ("ok".into(), "its copy has the change now".into()),
                (v, _) if v != "ok" && !linked && mine.is_some() => ("ok".into(), "it no longer uses that file".into()),
                found => found,
            }
        };
        if last.as_deref() == Some(format!("{verdict}: {evidence}").as_str()) && verdict != "ok" {
            continue;
        }
        out.push(Body::ConflictChecked { id, agent, verdict, evidence });
    }
    out
}

pub fn observe_read(engine: &Engine, agent: &str, info: &GitInfo, rel: &str) -> Vec<Body> {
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
    let file = engine.index.read().unwrap().get(&res, &info.toplevel).map(filever);
    out.push(Body::Touched { agent: agent.into(), resource: res, action: "read".into(), worktree: Some(info.toplevel.clone()), file, via: "hook".into() });
    out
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
