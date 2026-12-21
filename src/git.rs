//! Artifacts: git repositories, worktrees, branches, commits and uncommitted changes. We shell out
//! to the `git` binary (always present where agents run, no libgit2 build, identical semantics to
//! what agents see). A scanner polls known worktrees and reacts to hook nudges; every file change
//! it finds goes through the same `observe_write` path as hook-reported edits.

use crate::engine::{Engine, READ_DEDUP, WRITE_DEDUP};
use crate::index::{self, file_res, FileInfo};
use crate::model::*;
use crate::steps::Who;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct GitInfo {
    /// the worktree's id in the shared state (on an edge: prefixed with the machine)
    pub toplevel: String,
    /// where it is on this machine's disk (empty on a cloud server)
    #[serde(default)]
    pub root: String,
    /// the project: "<name>~<hash>", the same on every machine (see `project_id`)
    pub repo: String,
    pub branch: String,
    pub common: String,
    /// where the project lives remotely, normalized ("github.com/org/shop"); empty if none
    #[serde(default)]
    pub origin: String,
}

/// `git@github.com:org/shop.git`, `https://user@github.com/org/shop` → `github.com/org/shop`
pub fn normalize_remote(url: &str) -> String {
    let mut u = url.trim().to_string();
    for p in ["https://", "http://", "ssh://", "git://", "file://"] {
        if let Some(r) = u.strip_prefix(p) {
            u = r.to_string();
        }
    }
    if let Some(i) = u.find('@') {
        if !u[..i].contains('/') {
            u = u[i + 1..].to_string();
        }
    }
    // scp-like host:path
    if let Some(i) = u.find(':') {
        if !u[..i].contains('/') {
            let rest = u[i + 1..].trim_start_matches(|c: char| c.is_ascii_digit()).trim_start_matches('/').to_string();
            u = format!("{}/{}", &u[..i], rest);
        }
    }
    u.trim_end_matches('/').trim_end_matches(".git").to_lowercase()
}

/// The `url` of remote "origin" from a repository's config file (no git process needed).
fn origin_url(common: &str) -> Option<String> {
    let cfg = std::fs::read_to_string(Path::new(common).join("config")).ok()?;
    let mut in_origin = false;
    for line in cfg.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_origin = l.replace(' ', "") == "[remote\"origin\"]";
        } else if in_origin {
            if let Some((k, v)) = l.split_once('=') {
                if k.trim() == "url" {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

/// A project's id is stable across machines and clone folder names: its name plus a short hash
/// of where it lives (the origin URL, or the first commit when there is no remote). No slashes:
/// file resources are "file:<project>/<path>".
fn project_id(common: &str, dir_name: &str, cwd: &str) -> (String, String) {
    let origin = origin_url(common).map(|u| normalize_remote(&u)).unwrap_or_default();
    let (name, key) = if !origin.is_empty() {
        (origin.rsplit('/').next().unwrap_or(dir_name).to_string(), origin.clone())
    } else {
        let root = git(cwd, &["rev-list", "--max-parents=0", "HEAD"]).and_then(|o| o.lines().last().map(|l| l.trim().to_string())).filter(|s| !s.is_empty());
        (dir_name.to_string(), root.unwrap_or_else(|| common.to_string()))
    };
    let name: String = name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' }).collect();
    (format!("{name}~{}", &crate::index::hash_hex(key.as_bytes())[..6]), origin)
}

/// "shop~3fa2c1" → "shop"
pub fn project_name(id: &str) -> &str {
    id.split('~').next().unwrap_or(id)
}

/// A git command in `dir` that takes no locks and prints file names as they are: git escapes
/// names outside ASCII by default, and an escaped name is no file on disk.
pub fn command(dir: &str) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(["-c", "core.quotePath=false"]).env("GIT_OPTIONAL_LOCKS", "0");
    c
}

fn git(dir: &str, args: &[&str]) -> Option<String> {
    let out = command(dir).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

pub fn resolve(cwd: &str) -> Option<GitInfo> {
    let out = git(cwd, &["rev-parse", "--show-toplevel", "--git-common-dir", "--abbrev-ref", "HEAD"])
        .or_else(|| git(cwd, &["rev-parse", "--show-toplevel", "--git-common-dir"]))?;
    let mut lines = out.lines();
    let toplevel = lines.next()?.trim().to_string();
    let common = lines.next()?.trim().to_string();
    let branch = lines.next().unwrap_or("HEAD").trim().to_string();
    let common_abs = if Path::new(&common).is_absolute() { common.clone() } else { Path::new(cwd).join(&common).to_string_lossy().to_string() };
    let common_abs = std::fs::canonicalize(&common_abs).map(|p| p.to_string_lossy().to_string()).unwrap_or(common_abs);
    let repo_dir = Path::new(&common_abs);
    let repo = if repo_dir.file_name().map(|n| n == ".git").unwrap_or(false) {
        repo_dir.parent().and_then(|p| p.file_name()).map(|s| s.to_string_lossy().to_string())
    } else {
        repo_dir.file_name().map(|s| s.to_string_lossy().trim_end_matches(".git").to_string())
    }
    .unwrap_or_else(|| "repo".into());
    let (repo, origin) = project_id(&common_abs, &repo, cwd);
    let toplevel = std::fs::canonicalize(&toplevel).map(|p| p.to_string_lossy().to_string()).unwrap_or(toplevel);
    Some(GitInfo { root: toplevel.clone(), toplevel, repo, branch, common: common_abs, origin })
}

impl Engine {
    pub fn git_info(&self, cwd: &str) -> Option<GitInfo> {
        // a cloud server never runs git on paths it is given: edges tell it what they are
        if self.remote {
            return self.remote_git.lock().unwrap().get(cwd).cloned();
        }
        let cwd = &self.real(cwd);
        let now = now_ms();
        if let Some((ts, info)) = self.git_cache.lock().unwrap().get(cwd) {
            if now - ts < 15_000 {
                return info.clone();
            }
        }
        let info = resolve(cwd).map(|mut i| {
            i.toplevel = self.ns(&i.root);
            i
        });
        self.git_cache.lock().unwrap().insert(cwd.to_string(), (now, info.clone()));
        info
    }
}

pub fn rel_path(info: &GitInfo, path: &str, cwd: &str) -> Option<String> {
    let p = Path::new(path);
    let abs = if p.is_absolute() { p.to_path_buf() } else { Path::new(cwd).join(p) };
    let abs = std::fs::canonicalize(&abs).unwrap_or_else(|_| {
        // a deleted file: canonicalize its parent
        abs.parent().and_then(|d| std::fs::canonicalize(d).ok()).map(|d| d.join(abs.file_name().unwrap_or_default())).unwrap_or(abs.clone())
    });
    abs.strip_prefix(&info.root).ok().map(|r| r.to_string_lossy().to_string()).filter(|r| !r.is_empty() && !r.starts_with(".git/"))
}

/// First sight of a worktree: index every tracked code file (bounded). Serialized by a lock so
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
    let t0 = std::time::Instant::now();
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
    // tsconfig paths and workspace packages, read once for this scan
    let js = index::JsConfigs::new(root);
    let mut batch: Vec<(String, String, Arc<FileInfo>)> = Vec::new();
    let mut fresh: Vec<(String, Arc<FileInfo>)> = Vec::new();
    let mut todo: Vec<(String, String, String)> = Vec::new();
    for line in listing.lines() {
        let Some((meta, rel)) = line.split_once('\t') else { continue };
        if !index::is_code(rel) {
            continue;
        }
        if batch.len() >= 5000 {
            break;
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
                let modified = &modified;
                sc.spawn(move || {
                    part.iter()
                        .filter_map(|(rel, res, key)| {
                            let content = if modified.contains(rel) { git(&info.root, &["show", &format!("HEAD:{rel}")]) } else { std::fs::read_to_string(root.join(rel)).ok() }?;
                            Some((rel.clone(), res.clone(), key.clone(), Arc::new(index::analyze_with(rel, &content, exists, Some(js)))))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    for (rel, res, key, a) in parsed {
        fresh.push((key, a.clone()));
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
        for (_, res, fi) in batch {
            if let Some(base) = baseline.get(&res) {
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
fn overlay(engine: &Engine, agent: &str, action: &str, res: &str) -> Ms {
    engine.follower.lock().unwrap().as_ref().map(|f| f.recent(agent, action, res)).unwrap_or(0)
}

/// The new export lines in the same form as the baseline: fingerprints when the baseline came
/// back from a cloud this machine withholds its API from.
fn aligned(old: &BTreeSet<String>, new: &BTreeSet<String>) -> BTreeSet<String> {
    if old.iter().any(|l| l.starts_with("api#")) {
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

fn filever(f: &FileInfo) -> FileVer {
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
    let old_idx = {
        let mut idx = engine.index.write().unwrap();
        // half-written, or half-merged with conflict markers in it: an export that cannot be read
        // is not one removed, so the file keeps what it last was until it parses again
        if let (Some(n), Some(o)) = (&mut new, idx.get(&res, &info.toplevel)) {
            if n.broken && !o.broken && !o.exports.is_subset(&n.exports) {
                *n = FileInfo { hash: n.hash.clone(), ..o.clone() };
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
    let contract_changed = !is_test(rel) && existed && old_contract.is_some() && old_contract != new_contract && crate::index::comparable(&old_contract, &new_contract);
    if via == "sync" {
        // the new baseline, contract included, without a contract-change notice: whoever made
        // the change was reported when they made it
        if let Some(agent) = agent {
            out.push(Body::Touched { agent: agent.to_string(), resource: res.clone(), action: if new.is_none() { "delete".into() } else { "write".into() }, worktree: Some(info.toplevel.clone()), file: new.as_ref().map(filever), via: via.into() });
        }
        // but a change that was made here and is gone (checkout --, reset --hard, a revert pulled
        // in) is over; one made on another branch than the one checked out now is still there
        if let Some(n) = new.as_ref().filter(|_| !is_test(rel)) {
            let gone: Vec<Body> = engine.read(|s| {
                let here = |c: &&crate::model::ContractChange| c.worktree.as_deref() == Some(info.toplevel.as_str()) && (c.branch.is_empty() || c.branch == info.branch);
                s.changes_of(&res)
                    .filter(here)
                    .filter_map(|c| {
                        let (removed, added) = c.undone_by(&aligned(&c.removed.iter().chain(&c.added).cloned().collect(), &n.exports));
                        (!removed.is_empty() || !added.is_empty()).then(|| Body::ContractChanged { agent: c.agent.clone(), resource: res.clone(), worktree: c.worktree.clone(), removed, added, contract: n.contract.clone(), exports: aligned(&old_exports, &n.exports).into_iter().collect() })
                    })
                    .collect()
            });
            out.extend(gone);
        }
        out.extend(check_dependents(engine, info, &res));
        return out;
    }
    if let Some(agent) = agent {
        if now_ms() - recent < WRITE_DEDUP && !contract_changed && new.is_some() && !contested && !shared && base.is_some() {
            engine.metrics.coalesced.fetch_add(1, Relaxed);
        } else {
            out.push(Body::Touched {
                agent: agent.to_string(),
                resource: res.clone(),
                action: if new.is_none() { "delete".into() } else { "write".into() },
                worktree: Some(info.toplevel.clone()),
                file: new.as_ref().map(filever),
                via: via.into(),
            });
        }
    }
    out.extend(check_dependents(engine, info, &res));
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
                    if removed.is_empty() && added.is_empty() {
                        return out;
                    }
                }
            }
            out.push(body);
        }
    }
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
    let open: Vec<(String, String, Vec<String>, ContractChange, Option<String>)> = engine.read(|s| {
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
                Some((c.id.clone(), agent, c.resources.clone(), cc.clone(), c.check.clone()))
            })
            .collect()
    });
    let mut out = Vec::new();
    for (id, agent, sides, cc, last) in open {
        let (changed, dep) = (&sides[0], &sides[1]);
        let rel = |r: &str| r.strip_prefix(&file_res(&info.repo, "")).unwrap_or(r).to_string();
        let source = rel(changed);
        let asks = asks(&cc.removed, &cc.added, &cc.exports);
        let (mine, file, linked) = {
            let idx = engine.index.read().unwrap();
            let get = |r: &str| idx.get(r, &info.toplevel);
            let (mine, file) = (get(changed).cloned(), get(dep).cloned());
            // it imports the file, directly or through one that does, or calls a route it has or had
            let imports = |f: &FileInfo| f.imports.contains(&source);
            let linked = file.as_ref().is_none_or(|f| {
                let routed = |p: &String| mine.as_ref().is_some_and(|m| m.api_provided.contains(p)) || asks.iter().any(|a| a.users.contains(p));
                imports(f) || f.imports.iter().any(|i| get(&file_res(&info.repo, i)).is_some_and(|f| imports(f))) || f.api_used.iter().any(routed)
            });
            (mine, file, linked)
        };
        let linked = linked || engine.read(|s| s.edges.iter().any(|e| e.from == *dep && e.to == *changed));
        // the copy came to have the change (a pull, a merge)
        let pulled = cc.worktree.as_deref() != Some(info.toplevel.as_str()) && mine.is_some_and(|f| cc.added.iter().all(|l| f.exports.contains(l)) && !cc.removed.iter().any(|l| f.exports.contains(l)));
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
            let imports = file.as_ref().is_some_and(|f| f.imports.contains(&source));
            let calls = |p: &str| file.as_ref().map(|f| f.api_used.contains(p)).unwrap_or_else(|| text.contains(p));
            let uses = Uses { has: &|n| if n.starts_with('/') { calls(n) } else { has.contains(n) }, imports };
            match check(&asks, &text, &uses) {
                (v, _) if v == "unknown" && pulled => ("ok".into(), "its copy has the change now".into()),
                (v, _) if v != "ok" && !linked => ("ok".into(), "it no longer uses that file".into()),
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

// ---------------------------------------------------------------- scanner

/// How many untracked files that no agent touched a worktree's state lists by name.
const UNTRACKED_LISTED: u32 = 100;
/// How often a worktree's state is logged again when only the line counts in it moved.
const LINES_EVERY: Ms = 30_000;

struct WtScan {
    info: GitInfo,
    head: String,
    dirty: BTreeSet<String>,
}

fn parse_status(out: &str) -> (String, Vec<(String, String)>) {
    let mut branch = String::new();
    let mut files = Vec::new();
    for line in out.lines() {
        if let Some(b) = line.strip_prefix("## ") {
            branch = b.split("...").next().unwrap_or(b).trim_start_matches("No commits yet on ").to_string();
            continue;
        }
        if line.len() < 4 {
            continue;
        }
        let code = line[..2].trim().to_string();
        let path = line[3..].trim_matches('"').to_string();
        files.push((path, if code.is_empty() { "M".into() } else { code }));
    }
    (branch, files)
}

/// The branch work is merged into: origin's default if known, else main, else master.
pub fn base_branch(dir: &str) -> String {
    if let Some(r) = git(dir, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]) {
        let r = r.trim();
        if !r.is_empty() {
            return r.to_string();
        }
    }
    for b in ["main", "master", "trunk", "develop"] {
        if git(dir, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{b}")]).is_some() {
            return b.to_string();
        }
    }
    String::new()
}

/// A rebase, merge or cherry-pick is in progress: what the files hold now is git's, half done.
fn git_busy(root: &str) -> bool {
    git_dir(root).map(|d| ["rebase-merge", "rebase-apply", "MERGE_HEAD", "CHERRY_PICK_HEAD"].iter().any(|f| d.join(f).exists())).unwrap_or(false)
}

fn git_dir(root: &str) -> Option<std::path::PathBuf> {
    git(root, &["rev-parse", "--git-dir"]).map(|d| Path::new(root).join(d.trim()))
}

/// The branch a rebase in progress is rewriting: git shows no branch until it is done.
fn rebased_branch(root: &str) -> Option<String> {
    let dir = git_dir(root)?;
    let name = ["rebase-merge", "rebase-apply"].iter().find_map(|d| std::fs::read_to_string(dir.join(d).join("head-name")).ok())?;
    name.trim().strip_prefix("refs/heads/").map(|b| b.to_string())
}

/// One worktree's last trial merge: what it was tried on, and what came out.
#[derive(Clone, Default)]
pub struct TrialRun {
    commits: String,
    edits: u64,
    at: Ms,
    took: Ms,
    pub branch: String,
    /// files that collide; None = it could not be tried
    pub files: Option<Vec<String>>,
}

#[cfg(test)]
impl TrialRun {
    pub fn forget_when(&mut self) {
        self.at = 0;
    }
}

/// Tries to merge every worktree with work in it into its base, when either side moved since the
/// last try. It writes nothing to the repository (see `trial`). A branch that starts to collide is
/// told so the same minute, while it is one file and its agent still has the change in mind.
/// New commits are tried at once; edits at most once a minute, and less often where a try is slow.
pub fn try_merges(engine: &Engine) {
    let wts = engine.read(|s| s.worktrees.values().filter(|w| !w.base.is_empty() && w.base != w.branch).map(|w| (w.path.clone(), w.branch.clone(), w.base.clone(), w.dirty.iter().map(|d| d.path.clone()).collect::<Vec<_>>())).collect::<Vec<_>>());
    for (path, branch, base, dirty) in wts {
        let root = engine.real(&path);
        if !Path::new(&root).is_dir() {
            continue;
        }
        let Some(commits) = git(&root, &["rev-parse", "--verify", &format!("{base}^{{commit}}")]).zip(git(&root, &["rev-parse", "--verify", "HEAD"])).map(|(b, h)| format!("{} {}", b.trim(), h.trim())) else { continue };
        let edits = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for f in &dirty {
                let m = std::fs::symlink_metadata(Path::new(&root).join(f)).ok();
                (f, m.as_ref().map(|m| m.len()), m.and_then(|m| m.modified().ok())).hash(&mut h);
            }
            h.finish()
        };
        let last = engine.trials.lock().unwrap().get(&path).cloned().unwrap_or_default();
        let wait = if last.commits != commits || last.branch != branch { last.took * 20 } else if last.edits != edits { (last.took * 50).max(60_000) } else { continue };
        let now = now_ms();
        if now - last.at < wait || git_busy(&root) {
            continue;
        }
        let (b, h) = commits.split_once(' ').unwrap_or_default();
        let files = crate::trial::collisions(Path::new(&root), b, h, &dirty).ok();
        let changed = files != last.files || branch != last.branch;
        engine.trials.lock().unwrap().insert(path.clone(), TrialRun { commits, edits, at: now, took: now_ms() - now, branch, files });
        if changed {
            engine.request_scan(&path);
        }
    }
}

pub async fn run_trials(engine: Arc<Engine>) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let e = engine.clone();
        let _ = tokio::task::spawn_blocking(move || try_merges(&e)).await;
    }
}

fn numstat(dir: &str) -> HashMap<String, (i64, i64)> {
    let mut m = HashMap::new();
    for line in git(dir, &["diff", "--no-renames", "--numstat", "HEAD"]).unwrap_or_default().lines() {
        let p: Vec<&str> = line.splitn(3, '\t').collect();
        if p.len() == 3 {
            m.insert(p[2].to_string(), (p[0].parse().unwrap_or(0), p[1].parse().unwrap_or(0)));
        }
    }
    m
}

/// One move of a worktree's HEAD, from its reflog.
struct Move {
    to: String,
    at: Ms,
    /// what git was asked for: "commit", "cherry-pick", "pull", "rebase", "merge", "checkout"…
    verb: String,
    /// this move made the commit it leads to; otherwise HEAD went to one that was there
    made: bool,
}

/// How HEAD came from `old` to `new` in this worktree. None when git keeps no record of it.
fn head_moves(root: &str, old: &str, new: &str) -> Option<Vec<Move>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(git_dir(root)?.join("logs/HEAD")).ok()?;
    // the last moves are at the end
    let start = f.metadata().ok()?.len().saturating_sub(256 * 1024);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut text = Vec::new();
    f.read_to_end(&mut text).ok()?;
    let mut moves = Vec::new();
    for line in String::from_utf8_lossy(&text).lines().rev() {
        let (head, said) = line.split_once('\t').unwrap_or((line, ""));
        let mut ids = head.split(' ');
        let (from, to) = (ids.next()?.to_string(), ids.next()?.to_string());
        // HEAD may have moved on since it was read
        if moves.is_empty() && to != new {
            continue;
        }
        let at = head.rsplit(' ').nth(1).and_then(|t| t.parse::<i64>().ok())? * 1000;
        let verb: String = said.chars().take_while(|c| c.is_ascii_lowercase() || *c == '-').collect();
        let made = matches!(verb.as_str(), "commit" | "cherry-pick" | "revert" | "am") || ["Merge made by", "(pick)", "(continue)", "(squash)", "(fixup)", "(reword)", "(edit)"].iter().any(|w| said.contains(w));
        let first = from == old;
        moves.push(Move { to, at, verb, made });
        if first {
            return Some(moves);
        }
    }
    None
}

/// When this file last changed: its inode's time, which a rename moves too; for a file that is
/// gone, its folder's.
fn changed_at(root: &str, rel: &str) -> Ms {
    let p = Path::new(root).join(rel);
    let Some(m) = p.ancestors().find_map(|p| std::fs::symlink_metadata(p).ok()) else { return 0 };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m.ctime() * 1000 + m.ctime_nsec() / 1_000_000
    }
    #[cfg(not(unix))]
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as Ms).unwrap_or(0)
}

/// Who changed a file: the session whose command ran when it changed. With several, their common
/// lead if they are one family, else nobody. When no command ran, `otherwise`, unless the file is
/// older than that session.
fn writer(engine: &Engine, place: &str, root: &str, rel: &str, res: &str, otherwise: Option<&str>) -> Option<String> {
    let at = changed_at(root, rel);
    let who = engine.live.lock().unwrap().ran.wrote(place, res, at);
    match who {
        Who::One(a) => Some(a),
        Who::Several(all) => common_lead(engine, &all),
        Who::Unknown => {
            let a = shared_writer(engine, place, &[res.to_string()]).unwrap_or_else(|| otherwise.map(|a| a.to_string()))?;
            let seen = engine.live.lock().unwrap().ran.first_seen(&a).unwrap_or(Ms::MAX);
            let since = engine.read(|s| s.agents.get(&a).map(|a| a.first_seen)).unwrap_or(0).min(seen);
            (at + 10 >= since).then_some(a)
        }
    }
}

/// The session these agents all belong to, themselves or as its subagents.
fn common_lead(engine: &Engine, all: &[String]) -> Option<String> {
    engine.read(|s| {
        let first = s.agents.get(all.first()?)?;
        if !all.iter().all(|a| s.same_family(a, &first.id)) {
            return None;
        }
        s.agents.values().find(|a| a.kind == first.kind && a.session == first.family()).map(|a| a.id.clone())
    })
}

/// Who made a commit in this worktree: the session whose command did it; without such a command,
/// whoever wrote its files, or works here.
fn committer(engine: &Engine, place: &str, subject: &str, made: Option<&Move>, res: &[String], otherwise: Option<&str>) -> Option<String> {
    let who = made.map(|m| engine.live.lock().unwrap().ran.committed(place, subject, &m.verb, m.at)).unwrap_or(Who::Unknown);
    match who {
        Who::One(a) => Some(a),
        Who::Several(all) => common_lead(engine, &all),
        Who::Unknown => match shared_writer(engine, place, res) {
            Some(who) => who,
            None => otherwise.map(|a| a.to_string()).or_else(|| worktree_owner(engine, place)),
        },
    }
}

/// Who a change found on disk belongs to when no command accounts for it: the main session working
/// in that worktree right now. Nobody when no agent there is live: a change made from outside (a
/// person, a script, another worktree's agent copying files) must not be blamed on an agent that
/// has ended or moved on.
fn worktree_agent(engine: &Engine, path: &str) -> Option<String> {
    let live = working_in(engine, path);
    // the main session, not its subagents
    live.into_iter().max_by_key(|a| (!a.is_subagent(), a.last_seen)).map(|a| a.id)
}

/// The agents at work in a worktree: heard of within ten minutes. One that reads, thinks or tests
/// for longer without a word is still there when nobody else is and its process runs.
fn working_in(engine: &Engine, path: &str) -> Vec<Agent> {
    let now = now_ms();
    let here: Vec<Agent> = engine.read(|s| s.agents.values().filter(|a| a.worktree.as_deref() == Some(path) && a.status != "ended").cloned().collect());
    let (live, quiet): (Vec<Agent>, Vec<Agent>) = here.into_iter().partition(|a| now - a.last_seen <= 10 * 60_000);
    if !live.is_empty() {
        return live;
    }
    let live = engine.live.lock().unwrap();
    let there = |a: &Agent| a.status == "active" && !a.is_subagent() && now - a.last_seen < 6 * 3_600_000 && live.processes.get(&a.id).map(|b| crate::process::alive(&b.process)).unwrap_or(true);
    let quiet: Vec<Agent> = quiet.into_iter().filter(there).collect();
    if quiet.len() == 1 { quiet } else { vec![] }
}

/// In a checkout shared by several live sessions, a change found on disk belongs to the session
/// whose own tool calls last wrote these files (within half an hour); when none did, to nobody
/// rather than to a guess. None when the checkout is not shared: the caller keeps its usual pick.
fn shared_writer(engine: &Engine, path: &str, res: &[String]) -> Option<Option<String>> {
    let now = now_ms();
    let live = working_in(engine, path);
    if live.iter().filter(|a| !a.is_subagent()).count() < 2 {
        return None;
    }
    let last = |a: &str| -> Ms { engine.read(|s| res.iter().map(|r| s.touches.get(r).and_then(|m| m.get(a)).map(|t| t.last_write).unwrap_or(0)).max().unwrap_or(0)).max(res.iter().map(|r| overlay(engine, a, "write", r)).max().unwrap_or(0)) };
    Some(live.into_iter().map(|a| (last(&a.id), a.id)).filter(|(t, _)| *t > now - 30 * 60_000).max().map(|(_, a)| a))
}

/// For a commit: the live agent, else whoever last worked in the worktree.
fn worktree_owner(engine: &Engine, path: &str) -> Option<String> {
    worktree_agent(engine, path).or_else(|| engine.read(|s| s.worktrees.get(path).and_then(|w| w.agent.clone())))
}

/// The commits HEAD has now and had not at the last scan, oldest first, each with whether it is new
/// work done in this worktree, the files that came with the others, and the commit that work was
/// built on when it is all on top of the others. A commit that came from elsewhere has no agent
/// here: the folder it was made in says whose it is.
fn new_commits(engine: &Engine, w: &WtScan, head: &str, branch: &str, agent: Option<&str>) -> (Vec<(CommitRec, bool)>, HashSet<String>, Option<String>) {
    let (root, dir) = (&w.info.root, &w.info.toplevel);
    let moves = head_moves(root, &w.head, head);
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
        let made = moves.as_ref().and_then(|m| m.iter().find(|m| m.made && m.to == f[0]));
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
        let again = made.map(|m| matches!(m.verb.as_str(), "rebase" | "pull")).unwrap_or(false) && engine.read(|s| s.commits.iter().any(|o| (&o.author, o.ts, &o.subject) == (&c.author, c.ts, &c.subject)));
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

fn scan_one(engine: &Engine, w: &mut WtScan) {
    let t0 = std::time::Instant::now();
    // what this scan finds is true of this moment: an edit made while it runs is for the next one
    let started = now_ms();
    let dir = w.info.toplevel.clone();
    let root = w.info.root.clone();
    let Some(status) = git(&root, &["status", "--porcelain=v1", "-b", "--no-renames", "--untracked-files=all"]) else { return };
    let (mut branch, files) = parse_status(&status);
    if branch.starts_with("HEAD (") {
        branch = rebased_branch(&root).unwrap_or(branch);
    }
    w.info.branch = branch.clone();
    let head = git(&root, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string()).unwrap_or_default();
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
    if moved {
        let (commits, brought, under) = new_commits(engine, w, &head, &branch, agent.as_deref());
        for (c, here) in commits {
            if here {
                own.extend(c.files.iter().map(|f| (f.clone(), c.agent.clone())));
            }
            // one commit is told once, not again by each clone that pulls it: only when now it is
            // known who made it
            let told = engine.read(|s| s.commits.iter().any(|o| (o.sha == c.sha || (!here && (&o.author, o.ts, &o.subject) == (&c.author, c.ts, &c.subject))) && (o.agent.is_some() || c.agent.is_none())));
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
                    let file = if index::is_code(&rel) { index::analyze_with(&rel, &text, &exists, None) } else { FileInfo { hash: index::hash_hex(text.as_bytes()), ..Default::default() } };
                    bodies.push(Body::Touched { agent: agent.clone(), resource: file_res(&w.info.repo, &rel), action: "write".into(), worktree: Some(dir.clone()), file: Some(filever(&file)), via: "sync".into() });
                }
                _ => {
                    own.remove(&rel);
                }
            }
        }
        if !bodies.is_empty() && engine.commit("git", None, std::mem::take(&mut bodies)).is_err() {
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
    for (i, rel) in new.into_iter().chain(gone).chain(known).enumerate() {
        if i == told && !bodies.is_empty() && engine.commit("git", None, std::mem::take(&mut bodies)).is_err() {
            return;
        }
        let res = file_res(&w.info.repo, rel);
        // a file back in line with the commit (pulled, checked out, stashed, reset) moved the
        // baseline; one committed here was somebody's edit, also when the edit and the commit were
        // one command and nobody saw the file in between
        let (who, via) = match own.get(rel) {
            None if !now_dirty.contains(rel) => (agent.clone(), "sync"),
            by => (writer(engine, &dir, &root, rel, &res, by.cloned().flatten().as_deref().or(agent.as_deref())), "git"),
        };
        bodies.extend(observe_write(engine, who.as_deref(), &w.info, rel, via));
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
    let rest = |o: &Worktree| o.head != head || o.branch != branch || o.more != more || (agent.is_some() && o.agent != agent) || o.ahead != ahead || o.behind != behind || o.base != base || o.upstream != upstream || o.unpushed != unpushed || o.unpulled != unpulled || o.trial != trial;
    let changed = engine.read(|s| match s.worktrees.get(&dir) {
        // while someone types, the line counts of the same files are news once in a while
        Some(o) if o.dirty != dirty && now - o.updated < LINES_EVERY && o.dirty.iter().map(|f| (&f.path, &f.status)).eq(dirty.iter().map(|f| (&f.path, &f.status))) => rest(o),
        Some(o) => o.dirty != dirty || rest(o),
        None => true,
    });
    if changed {
        bodies.insert(0, Body::WorktreeState { wt: Worktree { path: dir.clone(), repo: w.info.repo.clone(), name, branch: branch.clone(), head: head.clone(), subject, dirty, agent: agent.clone(), updated: started, base: base.clone(), ahead, behind, origin: w.info.origin.clone(), upstream, unpushed, unpulled, trial, more } });
    }
    // what could not be recorded is news again for the next scan
    if !bodies.is_empty() && engine.commit("git", None, bodies).is_err() {
        return;
    }
    if !git_op {
        w.head = head;
        w.dirty = now_dirty;
    }
    engine.metrics.git_scans.fetch_add(1, Relaxed);
    engine.metrics.git_scan_us.fetch_add(t0.elapsed().as_micros() as u64, Relaxed);
}

fn discover(engine: &Engine, known: &mut HashMap<String, WtScan>) {
    // every worktree an agent sits in, plus every worktree of their repositories
    let (paths, commons): (Vec<String>, HashSet<String>) = engine.read(|s| {
        let mut p: Vec<String> = s.agents.values().filter_map(|a| a.worktree.clone()).collect();
        p.extend(s.worktrees.keys().cloned());
        (p, HashSet::new())
    });
    let mut commons = commons;
    for p in paths {
        if known.contains_key(&p) {
            commons.insert(known[&p].info.common.clone());
            continue;
        }
        if let Some(info) = engine.git_info(&engine.real(&p)) {
            commons.insert(info.common.clone());
            add_worktree(engine, known, info);
        }
    }
    for c in commons {
        let Some(list) = git(&c, &["worktree", "list", "--porcelain"]) else { continue };
        for line in list.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                let p = std::fs::canonicalize(p).map(|x| x.to_string_lossy().to_string()).unwrap_or(p.to_string());
                if !known.contains_key(&engine.ns(&p)) && Path::new(&p).exists() {
                    if let Some(info) = engine.git_info(&p) {
                        add_worktree(engine, known, info);
                    }
                }
            }
        }
    }
}

fn add_worktree(engine: &Engine, known: &mut HashMap<String, WtScan>, info: GitInfo) {
    let missed = index_worktree(engine, &info);
    if !missed.is_empty() {
        let _ = engine.commit("git", None, missed);
    }
    let head = engine.read(|s| s.worktrees.get(&info.toplevel).map(|w| w.head.clone())).unwrap_or_else(|| git(&info.root, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string()).unwrap_or_default());
    let dirty = engine.read(|s| s.worktrees.get(&info.toplevel).map(|w| w.dirty.iter().map(|d| d.path.clone()).collect()).unwrap_or_default());
    known.insert(info.toplevel.clone(), WtScan { info, head, dirty });
}

/// The scanner is event-driven: file-system notifications (FSEvents / inotify) on every known
/// worktree and its git directory mark that worktree dirty; a short debounce later only those
/// worktrees are diffed. Hook nudges do the same. A slow tick (10 s) rediscovers worktrees and
/// re-scans everything as a safety net, so a missed notification costs latency, not correctness.
/// Opt-in (`STATE_GIT_FETCH=<seconds>`): fetch each project's remote now and then, so "behind
/// origin/main" and "not pulled yet" reflect what teammates pushed. Only remote-tracking refs
/// change (never the user's branches or files); the file watcher then rescans the worktrees.
pub async fn run_fetcher(engine: Arc<Engine>) {
    let Some(every) = std::env::var("STATE_GIT_FETCH").ok().and_then(|v| v.parse::<u64>().ok()).filter(|s| *s >= 30) else { return };
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(every));
    loop {
        tick.tick().await;
        let e = engine.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let paths: Vec<String> = e.read(|s| s.worktrees.keys().cloned().collect());
            let mut commons: HashSet<String> = HashSet::new();
            for p in paths {
                if let Some(i) = e.git_info(&e.real(&p)) {
                    if !i.origin.is_empty() && !i.root.is_empty() && commons.insert(i.common.clone()) {
                        // never prompt for credentials; a broken remote just stays stale
                        let _ = Command::new("git").arg("-C").arg(&i.root).args(["fetch", "--quiet", "--prune", "origin"]).env("GIT_TERMINAL_PROMPT", "0").env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes -o ConnectTimeout=10").output();
                    }
                }
            }
        })
        .await;
    }
}

pub async fn run_scanner(engine: Arc<Engine>, mut rx: tokio::sync::mpsc::Receiver<String>) {
    use notify::{RecursiveMode, Watcher};
    let (fs_tx, mut fs_rx) = tokio::sync::mpsc::channel::<std::path::PathBuf>(4096);
    let e_ev = engine.clone();
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            if !writes(&ev.kind) {
                return;
            }
            for p in ev.paths {
                let s = p.to_string_lossy();
                if s.contains("/node_modules/") || s.contains("/target/") || s.contains("/.git/objects/") || s.ends_with(".lock") {
                    continue;
                }
                e_ev.metrics.fs_events.fetch_add(1, Relaxed);
                let _ = fs_tx.try_send(p);
            }
        }
    });
    let mut watcher = match watcher {
        Ok(w) => Some(w),
        Err(e) => {
            eprintln!("state: file watching unavailable ({e}); falling back to polling");
            None
        }
    };
    let mut watched: HashSet<String> = HashSet::new();
    // watch path -> worktree it belongs to (worktree roots and their git dirs)
    let mut roots: Vec<(String, String)> = Vec::new();
    let mut known: HashMap<String, WtScan> = HashMap::new();
    let poll_ms = if watcher.is_some() { 10_000 } else { 2_000 };
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(poll_ms));
    loop {
        let mut pending: HashSet<String> = HashSet::new();
        let mut full = false;
        tokio::select! {
            _ = tick.tick() => full = true,
            Some(w) = rx.recv() => { pending.insert(w); }
            Some(p) = fs_rx.recv() => { if let Some(w) = owner(&roots, &p) { pending.insert(w); } }
        }
        // debounce: let a burst of writes (an editor save, a git commit) settle
        if !full {
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            while let Ok(w) = rx.try_recv() {
                pending.insert(w);
            }
            while let Ok(p) = fs_rx.try_recv() {
                if let Some(w) = owner(&roots, &p) {
                    pending.insert(w);
                }
            }
            if pending.is_empty() {
                continue;
            }
        }
        let e = engine.clone();
        let mut k = std::mem::take(&mut known);
        let res = tokio::task::spawn_blocking(move || {
            if full || k.is_empty() {
                discover(&e, &mut k);
            }
            for t in &pending {
                if !k.contains_key(t) {
                    if let Some(info) = e.git_info(&e.real(t)) {
                        add_worktree(&e, &mut k, info);
                    }
                }
            }
            for (path, w) in k.iter_mut() {
                if full || pending.contains(path) {
                    scan_one(&e, w);
                }
            }
            k
        })
        .await;
        known = res.unwrap_or_default();
        // start watching anything new
        for (path, w) in &known {
            if watched.insert(path.clone()) {
                let real = w.info.root.clone();
                let gitdir = git(&real, &["rev-parse", "--absolute-git-dir"]).map(|s| s.trim().to_string()).unwrap_or_default();
                let gitdir = std::fs::canonicalize(&gitdir).map(|p| p.to_string_lossy().to_string()).unwrap_or(gitdir);
                if let Some(wt) = watcher.as_mut() {
                    let _ = wt.watch(Path::new(&real), RecursiveMode::Recursive);
                    if !gitdir.is_empty() && !gitdir.starts_with(&format!("{real}/")) {
                        let _ = wt.watch(Path::new(&gitdir), RecursiveMode::Recursive);
                    }
                }
                roots.push((format!("{real}/"), path.clone()));
                if !gitdir.is_empty() {
                    roots.push((format!("{gitdir}/"), path.clone()));
                }

            }
        }
        // longest prefix wins (a linked worktree's git dir lives inside the main worktree's .git)
        roots.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    }
}

/// Whether a file-system event can mean a change. Linux also reports files opened and closed for
/// reading, and a scan reads: those would start the next scan, for ever.
fn writes(kind: &notify::EventKind) -> bool {
    use notify::event::{AccessKind, AccessMode, EventKind};
    !matches!(kind, EventKind::Access(a) if *a != AccessKind::Close(AccessMode::Write))
}

fn owner(roots: &[(String, String)], p: &Path) -> Option<String> {
    let s = p.to_string_lossy();
    roots.iter().find(|(prefix, _)| s.starts_with(prefix.as_str()) || s == prefix.trim_end_matches('/')).map(|(_, w)| w.clone())
}

#[cfg(test)]
mod tests {
    use super::normalize_remote as n;
    #[test]
    fn remotes_normalize_to_one_project() {
        let want = "github.com/org/shop";
        for u in ["git@github.com:org/shop.git", "https://github.com/org/shop.git", "https://user:tok@github.com/org/shop", "ssh://git@github.com/org/shop.git", "ssh://git@github.com:22/org/shop.git", "https://GitHub.com/Org/Shop/"] {
            assert_eq!(n(u), want, "{u}");
        }
        assert_eq!(n("git@gitlab.example.com:team/sub/app.git"), "gitlab.example.com/team/sub/app");
    }
}

/// The background scanner, run by hand: tests drive it between git operations.
#[cfg(test)]
pub(crate) struct TestScanner(HashMap<String, WtScan>);

#[cfg(test)]
impl TestScanner {
    pub fn new() -> Self {
        TestScanner(HashMap::new())
    }

    pub fn scan(&mut self, engine: &Engine, dir: &str) {
        if !self.0.contains_key(dir) {
            let info = engine.git_info(dir).expect("a worktree");
            add_worktree(engine, &mut self.0, info);
        }
        for w in self.0.values_mut() {
            scan_one(engine, w);
        }
    }
}
