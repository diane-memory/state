//! The `git` binary (always present where agents run, no libgit2 build, identical semantics to what
//! agents see) and what State reads beside it in a git directory: branches, the state of the files,
//! how HEAD moved.

use crate::engine::Engine;
use crate::model::*;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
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

/// A git command in `dir` that takes no locks and prints file names as they are: git escapes
/// names outside ASCII by default, and an escaped name is no file on disk.
pub fn command(dir: &str) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(["-c", "core.quotePath=false"]).env("GIT_OPTIONAL_LOCKS", "0");
    c
}

pub fn git(dir: &str, args: &[&str]) -> Option<String> {
    let out = command(dir).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

/// The names in what git lists with `-z`.
pub fn names(listed: &str) -> impl Iterator<Item = String> + '_ {
    listed.split('\0').filter(|n| !n.is_empty()).map(str::to_string)
}

/// A commit as a text names it, short enough to read and long enough to be the only one.
pub fn short_sha(sha: &str) -> &str {
    sha.get(..9).unwrap_or(sha)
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
    let (repo, origin) = crate::project::project_id(&common_abs, &crate::project::folder_name(&common_abs), cwd);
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
        let cached = self.git_cache.lock().unwrap().get(cwd).filter(|(ts, _)| now - ts < 15_000).map(|(_, info)| info.clone());
        let mut info = cached.unwrap_or_else(|| {
            let info = resolve(cwd).map(|mut i| {
                i.toplevel = self.ns(&i.root);
                i
            });
            self.git_cache.lock().unwrap().insert(cwd.to_string(), (now, info.clone()));
            info
        })?;
        // a copy without the remote that gave the project its id: the same project
        if let Some(repo) = self.read(|s| s.renamed.get(&info.repo).cloned()).filter(|_| !crate::project::is_by_place(&info)) {
            info.repo = repo;
        }
        Some(info)
    }

    /// A file by the repository it lies in and its path there ("": the worktree itself). That need not
    /// be where its session began (`home`): an agent makes a worktree and works there, or it was
    /// started above its repositories. With the engine that keeps the repository. None: in no repository.
    pub fn locate(self: &Arc<Self>, home: Option<&GitInfo>, path: &str, cwd: &str) -> Option<(Arc<Engine>, GitInfo, String)> {
        // (a cloud server has no such disk)
        if self.remote {
            return Some((self.clone(), home?.clone(), rel_path(home?, path, cwd)?));
        }
        let at = on_disk(path, cwd);
        let root = at.ancestors().find(|d| d.join(".git").exists());
        let (keeper, info) = match (root, home) {
            (Some(root), Some(home)) if root == Path::new(&home.root) => (self.clone(), home.clone()),
            (Some(root), _) => {
                let root = root.to_string_lossy();
                let keeper = self.kept_elsewhere(&self.git_info(&root)?).unwrap_or_else(|| self.clone());
                let info = keeper.place(&root)?;
                (keeper, info)
            }
            (None, home) => (self.clone(), home?.clone()),
        };
        let rel = at.strip_prefix(&info.root).ok()?.to_string_lossy().to_string();
        (!rel.starts_with(".git/")).then_some((keeper, info, rel))
    }

    /// The other engine of this machine that keeps a repository, if one does.
    pub fn kept_elsewhere(&self, i: &GitInfo) -> Option<Arc<Engine>> {
        self.keeper.get().and_then(|keeper| keeper(i))
    }
}

/// Where a path is on this disk, its links followed. Of a file or a folder that is not there (yet)
/// as far as it is: `~/shop/db/new.sql` is where `~/shop` leads.
pub fn on_disk(path: &str, cwd: &str) -> PathBuf {
    let abs = Path::new(cwd).join(path);
    let there = abs.ancestors().find_map(|a| Some((a, std::fs::canonicalize(a).ok()?)));
    let Some((known, mut out)) = there else { return abs };
    for part in abs.strip_prefix(known).unwrap_or(Path::new("")).components() {
        match part {
            Component::ParentDir => drop(out.pop()),
            Component::Normal(name) => out.push(name),
            _ => {}
        }
    }
    out
}

pub fn rel_path(info: &GitInfo, path: &str, cwd: &str) -> Option<String> {
    on_disk(path, cwd).strip_prefix(&info.root).ok().map(|r| r.to_string_lossy().to_string()).filter(|r| !r.is_empty() && !r.starts_with(".git/"))
}

/// `git status --porcelain=v1 -b -z`. (Without `-z` git escapes a quote, a backslash or a line break in
/// a name, and that is no file on disk.)
pub fn parse_status(out: &str) -> (String, Vec<(String, String)>) {
    let mut branch = String::new();
    let mut files = Vec::new();
    for line in out.split('\0') {
        if let Some(b) = line.strip_prefix("## ") {
            branch = b.split("...").next().unwrap_or(b).trim_start_matches("No commits yet on ").to_string();
            continue;
        }
        if line.len() < 4 {
            continue;
        }
        let code = line[..2].trim().to_string();
        let path = line[3..].to_string();
        files.push((path, if code.is_empty() { "M".into() } else { code }));
    }
    (branch, files)
}

/// The branch work is merged into: origin's default if known and there, else main, else master.
pub fn base_branch(dir: &str) -> String {
    if let Some(r) = git(dir, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]) {
        let r = r.trim();
        if !r.is_empty() {
            let there = |b: &str| git(dir, &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/{b}")]).is_some();
            // (it was renamed on the server, and a fetch with `--prune` took the old name away)
            if let Some(b) = [r, "origin/main", "origin/master"].into_iter().find(|b| there(b)) {
                return b.to_string();
            }
        }
    }
    for b in ["main", "master", "trunk", "develop"] {
        if git(dir, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{b}")]).is_some() {
            return b.to_string();
        }
    }
    String::new()
}

/// The commit that a name stands for.
pub fn commit_of(root: &str, of: &str) -> Option<String> {
    git(root, &["rev-parse", "--verify", "--quiet", &format!("{of}^{{commit}}")]).map(|s| s.trim().to_string())
}

/// The last commit that two have in common.
pub fn common(root: &str, a: &str, b: &str) -> Option<String> {
    git(root, &["merge-base", a, b]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// How many commits `base` and HEAD have that the other has not.
pub fn apart(root: &str, base: &str) -> (u32, u32) {
    let counts = git(root, &["rev-list", "--left-right", "--count", &format!("{base}...HEAD")]).unwrap_or_default();
    let mut counts = counts.split_whitespace().map(|n| n.parse().unwrap_or(0));
    counts.next().zip(counts.next()).unwrap_or((0, 0))
}

/// Git is writing files (a checkout, a merge) and moves HEAD when it is done: until then its work
/// looks like somebody's edits.
pub fn git_writes(root: &str) -> bool {
    let locked = || std::fs::metadata(git_dir(root)?.join("index.lock")).ok()?.modified().ok()?.elapsed().ok();
    locked().is_some_and(|t| t.as_secs() < 30)
}

/// A rebase, merge or cherry-pick is in progress: what the files hold now is git's, half done.
pub fn git_busy(root: &str) -> bool {
    git_dir(root).map(|d| ["rebase-merge", "rebase-apply", "MERGE_HEAD", "CHERRY_PICK_HEAD"].iter().any(|f| d.join(f).exists())).unwrap_or(false)
}

/// Of the merge or rebase in progress: the commit where the two sides parted, and the one whose work
/// comes in. (What a cherry-pick brings is the work of whoever asked for it.)
pub fn merged_in(root: &str) -> Option<(String, String)> {
    let dir = git_dir(root)?;
    let said = |f: &str| std::fs::read_to_string(dir.join(f)).ok().and_then(|t| t.lines().next().map(String::from));
    let rebase = || ["rebase-merge", "rebase-apply"].iter().find_map(|d| Some((said(&format!("{d}/orig-head"))?, said(&format!("{d}/onto"))?)));
    let (ours, theirs) = rebase().or_else(|| Some(("HEAD".to_string(), said("MERGE_HEAD")?)))?;
    let base = git(root, &["merge-base", &ours, &theirs])?.trim().to_string();
    Some((base, theirs))
}

pub fn git_dir(root: &str) -> Option<std::path::PathBuf> {
    let at = Path::new(root).join(".git");
    if at.is_dir() {
        return Some(at);
    }
    // a linked worktree or a submodule: a file that says where
    std::fs::read_to_string(at).ok()?.trim().strip_prefix("gitdir: ").map(|d| Path::new(root).join(d))
}

/// The branch a rebase in progress is rewriting: git shows no branch until it is done.
pub fn rebased_branch(root: &str) -> Option<String> {
    let dir = git_dir(root)?;
    let name = ["rebase-merge", "rebase-apply"].iter().find_map(|d| std::fs::read_to_string(dir.join(d).join("head-name")).ok())?;
    name.trim().strip_prefix("refs/heads/").map(|b| b.to_string())
}

pub fn numstat(dir: &str) -> HashMap<String, (i64, i64)> {
    let mut m = HashMap::new();
    for line in git(dir, &["diff", "--no-renames", "--numstat", "-z", "HEAD"]).unwrap_or_default().split('\0') {
        let p: Vec<&str> = line.splitn(3, '\t').collect();
        if p.len() == 3 {
            m.insert(p[2].to_string(), (p[0].parse().unwrap_or(0), p[1].parse().unwrap_or(0)));
        }
    }
    m
}

/// One move of a worktree's HEAD, from its reflog.
pub struct Move {
    pub to: String,
    pub at: Ms,
    /// what git was asked for: "commit", "cherry-pick", "pull", "rebase", "merge", "checkout"…
    pub verb: String,
    /// this move made the commit it leads to; otherwise HEAD went to one that was there
    pub made: bool,
}

/// When HEAD last moved in this worktree; None when git keeps no record of it.
pub fn head_moved(root: &str) -> Option<Ms> {
    let at = std::fs::metadata(git_dir(root)?.join("logs/HEAD")).ok()?.modified().ok()?;
    Some(at.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as Ms)
}

/// How HEAD came from `old` to `new` in this worktree, the last move first. None when git keeps no
/// record of it. `since`: `old` was last recorded then, and HEAD may have left it and come back
/// more than once (a branch made, committed to and merged in one command).
pub fn head_moves(root: &str, old: &str, new: &str, since: Ms) -> Option<Vec<Move>> {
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
pub fn changed_at(root: &str, rel: &str) -> Ms {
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
