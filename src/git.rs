//! Artifacts: git repositories, worktrees, branches, commits and uncommitted changes. We shell out
//! to the `git` binary (always present where agents run, no libgit2 build, identical semantics to
//! what agents see). `watch` decides when a worktree is scanned; every file change a scan
//! finds goes through the same `observe_write` path as hook-reported edits.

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

/// A remote's URL as (its host and whether ssh goes there, the path), in lowercase; no host for a
/// folder on disk.
fn remote_parts(url: &str) -> (Option<(String, bool)>, String) {
    let u = url.trim();
    let (scheme, u) = u.split_once("://").filter(|(s, _)| ["https", "http", "ssh", "git", "file"].contains(s)).map(|(s, r)| (Some(s), r)).unwrap_or((None, u));
    let u = u.split_once('@').filter(|(user, _)| !user.contains('/')).map(|(_, r)| r).unwrap_or(u);
    let clean = |p: &str| p.trim_end_matches('/').trim_end_matches(".git").to_lowercase();
    let (host, path) = match (u.split_once(':').filter(|(h, _)| !h.contains('/') && scheme != Some("file")), scheme) {
        // "host:22/path" in a URL has a port; "host:2048/path", as scp writes it, a folder
        (Some((h, rest)), Some(_)) => (h, rest.trim_start_matches(|c: char| c.is_ascii_digit())),
        (Some((h, rest)), None) => (h, rest),
        (None, Some(s)) if s != "file" => u.split_once('/').unwrap_or((u, "")),
        _ => return (None, clean(u)),
    };
    (Some((host.to_lowercase(), matches!(scheme, None | Some("ssh")))), clean(path.trim_start_matches('/')))
}

/// `git@github.com:org/shop.git`, `https://user@github.com/org/shop` → `github.com/org/shop`.
/// `real` says where a host name leads (an ssh alias), given whether ssh goes there.
fn normalize(url: &str, real: impl Fn(&str, bool) -> String) -> String {
    let (host, path) = remote_parts(url);
    let Some((host, ssh)) = host else { return path };
    let host = real(&host, ssh).to_lowercase();
    // other doors of the same house: the web name, and ssh over the https port
    let host = match host.strip_prefix("www.").unwrap_or(&host) {
        "ssh.github.com" => "github.com",
        "altssh.gitlab.com" => "gitlab.com",
        "altssh.bitbucket.org" => "bitbucket.org",
        h => h,
    };
    format!("{host}/{path}")
}

/// Hosts everybody calls by the same name.
const HOSTS: &[&str] = &["github.com", "gitlab.com", "bitbucket.org"];

/// Of a remote's URL as it stands (`said`) and as this machine's git and ssh read it, the one the
/// other machines have too. A shorthand or an alias is known here only. A full domain name is what
/// everybody writes, and the address ssh dials for it, or the mirror git reads instead, is this
/// machine's own affair, unless it leads to one of `HOSTS` ("personal.github.com").
fn shared_name(said: String, read: impl Fn() -> String) -> String {
    let host = |o: &str| o.split('/').next().unwrap_or("").to_string();
    let full = host(&said).rsplit_once('.').is_some_and(|(_, top)| !top.is_empty() && top.chars().all(|c| c.is_alphabetic()));
    if HOSTS.contains(&host(&said).as_str()) {
        return said;
    }
    let read = read();
    if full && !HOSTS.contains(&host(&read).as_str()) { said } else { read }
}

/// Where ssh goes for a host name of its config ("github-work" → "github.com"). No network.
fn ssh_host(host: &str, ssh: bool) -> String {
    let plain = || host.to_string();
    if !ssh || host.starts_with('-') || HOSTS.contains(&host) {
        return plain();
    }
    let Ok(o) = Command::new("ssh").args(["-G", host]).stdin(std::process::Stdio::null()).output() else { return plain() };
    String::from_utf8_lossy(&o.stdout).lines().find_map(|l| l.strip_prefix("hostname ").map(|h| h.trim().to_string())).filter(|h| !h.is_empty()).unwrap_or_else(plain)
}

/// The remote a repository is shared through, as its config file has it: "origin", or the only one
/// there is. (its name, its URL)
fn shared_remote(common: &str) -> Option<(String, String)> {
    let cfg = std::fs::read_to_string(Path::new(common).join("config")).ok()?;
    let (mut section, mut remotes) = (None, Vec::<(String, String)>::new());
    for l in cfg.lines().map(str::trim) {
        if l.starts_with('[') {
            section = l.strip_prefix("[remote").and_then(|r| r.trim().strip_prefix('"')).and_then(|r| r.strip_suffix("\"]")).map(str::to_string);
        } else if let (Some(name), Some(("url", url))) = (&section, l.split_once('=').map(|(k, v)| (k.trim(), v.trim()))) {
            if !remotes.iter().any(|(n, _)| n == name) {
                remotes.push((name.clone(), url.to_string()));
            }
        }
    }
    match remotes.iter().position(|(n, _)| n == "origin") {
        Some(i) => Some(remotes.swap_remove(i)),
        None if remotes.len() == 1 => remotes.pop(),
        None => None,
    }
}

/// Where the repository lives remotely, normalized; empty when it has no remote to go by. Git and
/// ssh are asked what the configured URL means (`insteadOf`, host aliases), once per URL.
fn origin_of(common: &str, cwd: &str) -> String {
    static KNOWN: std::sync::OnceLock<crate::sync::Mutex<HashMap<(String, String), String>>> = std::sync::OnceLock::new();
    let Some((name, url)) = shared_remote(common) else { return String::new() };
    let known = KNOWN.get_or_init(Default::default);
    let key = (common.to_string(), url.clone());
    if let Some(o) = known.lock().unwrap().get(&key) {
        return o.clone();
    }
    let origin = shared_name(normalize(&url, |h, _| h.into()), || {
        normalize(&git(cwd, &["ls-remote", "--get-url", &name]).map(|u| u.trim().to_string()).filter(|u| !u.is_empty() && *u != name).unwrap_or(url.clone()), ssh_host)
    });
    known.lock().unwrap().insert(key, origin.clone());
    origin
}

/// A project's id is stable across machines and clone folder names: its name plus a short hash
/// of where it lives (the origin URL, or the first commit when there is no remote). No slashes:
/// file resources are "file:<project>/<path>".
fn project_id(common: &str, dir_name: &str, cwd: &str) -> (String, String) {
    let origin = origin_of(common, cwd);
    if !origin.is_empty() {
        return (origin_id(&origin), origin);
    }
    (id(dir_name, &first_commit(cwd).unwrap_or_else(|| common.to_string())), origin)
}

fn first_commit(cwd: &str) -> Option<String> {
    git(cwd, &["rev-list", "--max-parents=0", "HEAD"]).and_then(|o| o.lines().last().map(|l| l.trim().to_string())).filter(|s| !s.is_empty())
}

fn origin_id(origin: &str) -> String {
    id(origin.rsplit('/').next().unwrap_or(origin), origin)
}

fn id(name: &str, key: &str) -> String {
    let name: String = name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' }).collect();
    format!("{name}~{}", &crate::index::hash_hex(key.as_bytes())[..6])
}

/// The id the project of `i` had when the configured URL was taken as it stands:
/// `~/.state/config.json` may still share the project under it.
pub fn former_id(i: &GitInfo) -> Option<String> {
    let (name, url) = shared_remote(&i.common)?;
    if name != "origin" {
        // asked at every call from a repository that is not shared, and git walks the whole history for it
        static FIRST: std::sync::OnceLock<crate::sync::Mutex<HashMap<String, String>>> = std::sync::OnceLock::new();
        let known = FIRST.get_or_init(Default::default);
        let had = known.lock().unwrap().get(&i.common).cloned();
        let first = had.or_else(|| first_commit(&i.root))?;
        known.lock().unwrap().insert(i.common.clone(), first.clone());
        return Some(id(Path::new(&i.common).parent()?.file_name()?.to_str()?, &first));
    }
    Some(origin_id(&match remote_parts(&url) {
        // a number after "host:" was taken for a port in every form
        (Some((host, _)), path) => format!("{host}/{}", path.trim_start_matches(|c: char| c.is_ascii_digit() && !url.contains("://")).trim_start_matches('/')),
        (None, path) => path,
    }))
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

pub(crate) fn git(dir: &str, args: &[&str]) -> Option<String> {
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
                            Some((rel.clone(), res.clone(), key.clone(), Arc::new(index::analyze_with(rel, &content, exists, Some(js)))))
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
fn overlay(engine: &Engine, agent: &str, action: &str, res: &str) -> Ms {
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

// ---------------------------------------------------------------- scanner

/// How many untracked files that no agent touched a worktree's state lists by name.
const UNTRACKED_LISTED: u32 = 100;
/// How often a worktree's state is logged again when only the line counts in it moved.
const LINES_EVERY: Ms = 30_000;

pub(crate) struct WtScan {
    pub info: GitInfo,
    head: String,
    dirty: BTreeSet<String>,
    pub runs: Vec<Run>,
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

pub(crate) fn git_dir(root: &str) -> Option<std::path::PathBuf> {
    let at = Path::new(root).join(".git");
    if at.is_dir() {
        return Some(at);
    }
    // a linked worktree or a submodule: a file that says where
    std::fs::read_to_string(at).ok()?.trim().strip_prefix("gitdir: ").map(|d| Path::new(root).join(d))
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

/// When HEAD last moved in this worktree; None when git keeps no record of it.
pub(crate) fn head_moved(root: &str) -> Option<Ms> {
    let at = std::fs::metadata(git_dir(root)?.join("logs/HEAD")).ok()?.modified().ok()?;
    Some(at.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as Ms)
}

/// How HEAD came from `old` to `new` in this worktree, the last move first. None when git keeps no
/// record of it. `since`: `old` was last recorded then, and HEAD may have left it and come back
/// more than once (a branch made, committed to and merged in one command).
fn head_moves(root: &str, old: &str, new: &str, since: Ms) -> Option<Vec<Move>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(git_dir(root)?.join("logs/HEAD")).ok()?;
    // the last moves are at the end
    let start = f.metadata().ok()?.len().saturating_sub(256 * 1024);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut text = Vec::new();
    f.read_to_end(&mut text).ok()?;
    let (mut moves, mut found) = (Vec::new(), false);
    for line in String::from_utf8_lossy(&text).lines().rev() {
        let (head, said) = line.split_once('\t').unwrap_or((line, ""));
        let mut ids = head.split(' ');
        let (Some(from), Some(to)) = (ids.next(), ids.next().map(|t| t.to_string())) else { break };
        // HEAD may have moved on since it was read
        if moves.is_empty() && to != new {
            continue;
        }
        let Some(at) = head.rsplit(' ').nth(1).and_then(|t| t.parse::<i64>().ok()).map(|s| s * 1000) else { break };
        if found && at < since {
            break;
        }
        let verb: String = said.chars().take_while(|c| c.is_ascii_lowercase() || *c == '-').collect();
        let made = matches!(verb.as_str(), "commit" | "cherry-pick" | "revert" | "am") || ["Merge made by", "(pick)", "(continue)", "(squash)", "(fixup)", "(reword)", "(edit)"].iter().any(|w| said.contains(w));
        found |= from == old;
        moves.push(Move { to, at, verb, made });
    }
    found.then_some(moves)
}

/// When this file last changed: its inode's time, which a rename moves too; for a file that is
/// gone, its folder's.
pub(crate) fn changed_at(root: &str, rel: &str) -> Ms {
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
    session(engine, who).unwrap_or_else(|| {
        let a = shared_writer(engine, place, &[res.to_string()]).unwrap_or_else(|| otherwise.map(|a| a.to_string()))?;
        let seen = engine.live.lock().unwrap().ran.first_seen(&a).unwrap_or(Ms::MAX);
        let since = engine.read(|s| s.agents.get(&a).map(|a| a.first_seen)).unwrap_or(0).min(seen);
        (at + 10 >= since).then_some(a)
    })
}

/// Whose command it was: with several sessions, their common lead if there is one. None when no
/// command ran.
fn session(engine: &Engine, who: Who) -> Option<Option<String>> {
    match who {
        Who::One(a) => Some(Some(a)),
        Who::Several(all) => Some(common_lead(engine, &all)),
        Who::Unknown => None,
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
    session(engine, who).or_else(|| shared_writer(engine, place, res)).unwrap_or_else(|| otherwise.map(|a| a.to_string()).or_else(|| worktree_owner(engine, place)))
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

pub(crate) fn scan_one(engine: &Engine, w: &mut WtScan) {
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
                    let file = if index::is_code(&rel) { index::analyze_with(&rel, &text, &exists, None) } else { FileInfo { hash: index::hash_hex(text.as_bytes()), ..Default::default() } };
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
pub(crate) fn open_worktree(engine: &Engine, info: GitInfo) -> WtScan {
    let missed = index_worktree(engine, &info);
    if !missed.is_empty() {
        let _ = engine.commit("git", None, missed);
    }
    let head = engine.read(|s| s.worktrees.get(&info.toplevel).map(|w| w.head.clone())).unwrap_or_else(|| git(&info.root, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string()).unwrap_or_default());
    let dirty = engine.read(|s| s.worktrees.get(&info.toplevel).map(|w| w.dirty.iter().map(|d| d.path.clone()).collect()).unwrap_or_default());
    let runs = engine.read(|s| s.worktrees.get(&info.toplevel).map(|w| w.runs.clone())).unwrap_or_default();
    WtScan { info, head, dirty, runs }
}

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

#[cfg(test)]
mod tests {
    fn n(u: &str) -> String {
        super::normalize(u, |h, ssh| if ssh && h == "github-work" { "ssh.github.com".into() } else { h.into() })
    }
    #[test]
    fn remotes_normalize_to_one_project() {
        let want = "github.com/org/shop";
        for u in ["git@github.com:org/shop.git", "https://github.com/org/shop.git", "https://user:tok@github.com/org/shop", "ssh://git@github.com/org/shop.git", "ssh://git@github.com:22/org/shop.git", "https://GitHub.com/Org/Shop/", "https://www.github.com/org/shop.git", "ssh://git@ssh.github.com:443/org/shop.git", "git@github-work:org/shop.git", "git@github.com:/org/shop.git"] {
            assert_eq!(n(u), want, "{u}");
        }
        assert_eq!(n("git@gitlab.example.com:team/sub/app.git"), "gitlab.example.com/team/sub/app");
        // a group with a number for a name is not a port
        assert_eq!((n("git@gitlab.com:2048/shop.git"), n("https://gitlab.com/2048/shop.git")), ("gitlab.com/2048/shop".into(), "gitlab.com/2048/shop".into()));
        assert_eq!((n("/srv/git/shop.git"), n("file:///srv/git/shop.git")), ("/srv/git/shop".into(), "/srv/git/shop".into()));
    }

    /// The id from before is looked up at every call from a repository that is not shared: git, which
    /// walks the whole history for it, is asked once.
    #[test]
    fn the_id_from_before_costs_one_walk_of_the_history() {
        let d = crate::scratch::dir("git-former");
        for a in [&["init", "-q"][..], &["remote", "add", "github", "git@github.com:me/other.git"], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init", "--allow-empty"]] {
            assert!(std::process::Command::new("git").arg("-C").arg(&d).args(a).status().unwrap().success());
        }
        let i = super::resolve(d.to_str().unwrap()).unwrap();
        let first = super::former_id(&i);
        std::fs::remove_dir_all(d.join(".git/objects")).unwrap();
        assert!(first.is_some() && super::former_id(&i) == first);
    }

    /// What one machine's ssh or git makes of a name everybody writes does not split the team.
    #[test]
    fn an_address_or_a_mirror_of_one_machine_is_not_the_projects_name() {
        let name = |said: &str, read: &str| super::shared_name(said.into(), || read.into());
        for (said, read, want) in [
            ("git.corp.example/acme/shop", "10.1.2.3/acme/shop", "git.corp.example/acme/shop"),
            ("github.com/acme/shop", "mirror.corp.example/github/acme/shop", "github.com/acme/shop"),
            ("personal.github.com/acme/shop", "github.com/acme/shop", "github.com/acme/shop"),
            ("github.com-work/acme/shop", "github.com/acme/shop", "github.com/acme/shop"),
            ("work/acme/shop", "git.corp.example/acme/shop", "git.corp.example/acme/shop"),
        ] {
            assert_eq!(name(said, read), want, "{said} read as {read}");
        }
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
            self.0.insert(dir.to_string(), open_worktree(engine, info));
        }
        for w in self.0.values_mut() {
            scan_one(engine, w);
        }
    }
}
