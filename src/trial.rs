//! `state check`: try the merges before anyone makes them. Every branch with work in it, what is
//! not committed yet included, is merged into the base in memory, alone and then with the others:
//! which merge cleanly and in what order, which collide and on what files, and which bring
//! nothing new.
//!
//! The repository is only read. Git writes the trial's objects to a temporary folder
//! (GIT_OBJECT_DIRECTORY, with the repository's own as the alternate) and stages uncommitted work
//! in a copy of the index, so no branch, index, file or object of the repository changes.

mod breaks;

use crate::replies::{arr, plural, str};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Pairs are tried among this many branches at most, the most recent first.
const PAIRS_MAX: usize = 60;
/// A branch without a worktree counts if its last commit is at most this old (`--all`: any age).
const RECENT_DAYS: i64 = 30;

/// So many breaks of a kind the text shows.
const BREAKS_SHOWN: usize = 20;

/// In the background, uncommitted work above this is left out: staging it costs too much.
const SNAPSHOT_FILES: usize = 2_000;
const SNAPSHOT_BYTES: u64 = 200 << 20;

/// The first line of what git complained about.
fn said(o: &std::process::Output, or: &str) -> String {
    String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or(or).to_string()
}

struct Git {
    root: PathBuf,
    tmp: PathBuf,
    objects: String,
}

impl Drop for Git {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp);
    }
}

impl Git {
    fn open(dir: &Path) -> Result<Git, String> {
        let ask = |what: &[&str]| -> Result<String, String> {
            let o = Command::new("git").arg("-C").arg(dir).args(["rev-parse", "--path-format=absolute"]).args(what).output().map_err(|e| format!("cannot run git: {e}"))?;
            if !o.status.success() {
                return Err(format!("{} is not in a git repository", dir.display()));
            }
            Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
        };
        let objects = ask(&["--git-path", "objects"])?;
        let root = ask(&["--show-toplevel"]).or_else(|_| ask(&["--git-common-dir"]))?;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let tmp = std::env::temp_dir().join(format!("state-check-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(tmp.join("objects")).map_err(|e| format!("cannot make {}: {e}", tmp.display()))?;
        Ok(Git { root: root.into(), tmp, objects })
    }

    fn cmd(&self, dir: &Path, args: &[&str]) -> Command {
        let mut c = Command::new("git");
        c.arg("-C").arg(dir).args(["-c", "core.quotePath=false", "-c", "core.fsmonitor=false", "-c", "gc.auto=0", "-c", "commit.gpgsign=false", "-c", "core.splitIndex=false"]);
        // LFS would keep a copy of every staged file inside the repository
        c.args(["-c", "filter.lfs.clean=", "-c", "filter.lfs.smudge=", "-c", "filter.lfs.process=", "-c", "filter.lfs.required=false"]).args(args);
        c.env("GIT_OBJECT_DIRECTORY", self.tmp.join("objects")).env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &self.objects);
        c.env("GIT_OPTIONAL_LOCKS", "0").env("GIT_LITERAL_PATHSPECS", "1").env("LC_ALL", "C");
        for who in ["AUTHOR", "COMMITTER"] {
            c.env(format!("GIT_{who}_NAME"), "state check").env(format!("GIT_{who}_EMAIL"), "check@state.invalid");
        }
        c
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Result<String, String> {
        let o = self.cmd(dir, args).output().map_err(|e| e.to_string())?;
        if !o.status.success() {
            return Err(format!("git {}: {}", args.first().unwrap_or(&""), said(&o, "failed")));
        }
        Ok(String::from_utf8_lossy(&o.stdout).trim_end_matches('\n').to_string())
    }

    fn at_root(&self, args: &[&str]) -> Result<String, String> {
        self.run(&self.root, args)
    }

    fn tree(&self, commit: &str) -> Result<String, String> {
        self.at_root(&["rev-parse", &format!("{commit}^{{tree}}")])
    }

    /// The merge of two commits: its tree, and the files that conflict.
    fn merge(&self, ours: &str, theirs: &str) -> Result<(String, Vec<String>), String> {
        let o = self.cmd(&self.root, &["merge-tree", "--write-tree", "-z", "--name-only", "--no-messages", ours, theirs]).output().map_err(|e| e.to_string())?;
        // 129: git before 2.38 does not know --write-tree
        if o.status.code() == Some(129) {
            return self.merge_aside(ours, theirs);
        }
        if !matches!(o.status.code(), Some(0) | Some(1)) {
            return Err(said(&o, "git merge-tree failed"));
        }
        let text = String::from_utf8_lossy(&o.stdout).to_string();
        let mut parts = text.split('\0').map(|s| s.trim_matches('\n')).filter(|s| !s.is_empty());
        let tree = parts.next().unwrap_or("").to_string();
        let files: BTreeSet<String> = parts.map(str::to_string).collect();
        Ok((tree, files.into_iter().collect()))
    }

    /// The same with an older git (Ubuntu 22.04 has 2.34): the merge `git merge` makes, with an
    /// index and a working folder of its own. Only the files it touches are written there.
    fn merge_aside(&self, ours: &str, theirs: &str) -> Result<(String, Vec<String>), String> {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = self.tmp.join(format!("merge-{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        std::fs::create_dir_all(dir.join("files")).map_err(|e| e.to_string())?;
        let git = |args: &[&str]| -> Result<(i32, String), String> {
            let o = self.cmd(&self.root, args).env("GIT_INDEX_FILE", dir.join("index")).env("GIT_WORK_TREE", dir.join("files")).output().map_err(|e| e.to_string())?;
            match o.status.code() {
                Some(c @ (0 | 1)) => Ok((c, String::from_utf8_lossy(&o.stdout).trim_end().to_string())),
                _ => Err(format!("git {}: {}", args[0], said(&o, "failed"))),
            }
        };
        let bases = self.at_root(&["merge-base", "--all", ours, theirs]).map_err(|_| "the two have no history in common")?;
        git(&["read-tree", ours])?;
        let mut args = vec!["merge-recursive"];
        args.extend(bases.lines().chain(["--", ours, theirs]));
        let conflicts = git(&args)?.0 == 1;
        // "mode object stage<TAB>path" for every side of a conflict
        let files: BTreeSet<String> = git(&["ls-files", "--unmerged", "-z"])?.1.split('\0').filter_map(|l| Some(l.split_once('\t')?.1.to_string())).collect();
        if conflicts && files.is_empty() {
            return Err("git merge-recursive failed".into());
        }
        let tree = if conflicts { String::new() } else { git(&["write-tree"])?.1 };
        let _ = std::fs::remove_dir_all(&dir);
        Ok((tree, files.into_iter().collect()))
    }

    fn commit(&self, tree: &str, parents: &[&str]) -> Result<String, String> {
        let mut args = vec!["commit-tree", tree, "-m", "trial"];
        for p in parents {
            args.extend(["-p", p]);
        }
        self.at_root(&args)
    }

    /// What a worktree holds now, committed or not, as a commit on top of `head`.
    fn snapshot(&self, wt: &Path, head: &str, paths: &[String], n: usize) -> Result<String, String> {
        let index = self.tmp.join(format!("index-{n}"));
        let own = self.run(wt, &["rev-parse", "--path-format=absolute", "--git-path", "index"])?;
        std::fs::copy(&own, &index).map_err(|e| format!("cannot read its index: {e}"))?;
        // what `git mv` or `git rm` took away is out of the index already, and `git add` stops at a path
        // that is neither there nor in the folder
        let gone = self.run(wt, &["diff", "--cached", "--name-only", "--diff-filter=D", "--no-renames", "-z"])?;
        let gone: BTreeSet<&str> = gone.split('\0').filter(|p| wt.join(p).symlink_metadata().is_err()).collect();
        let paths: Vec<&str> = paths.iter().map(String::as_str).filter(|p| !gone.contains(p)).collect();
        // (without a path, `git add -A` would take everything)
        if !paths.is_empty() {
            let mut child = self.cmd(wt, &["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"]).env("GIT_INDEX_FILE", &index).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
            if let Some(mut i) = child.stdin.take() {
                let _ = i.write_all(paths.join("\0").as_bytes());
            }
            let o = child.wait_with_output().map_err(|e| e.to_string())?;
            if !o.status.success() {
                return Err(said(&o, "git add failed"));
            }
        }
        let o = self.cmd(wt, &["write-tree"]).env("GIT_INDEX_FILE", &index).output().map_err(|e| e.to_string())?;
        if !o.status.success() {
            return Err(said(&o, "git write-tree failed"));
        }
        self.commit(String::from_utf8_lossy(&o.stdout).trim(), &[head])
    }
}

#[derive(Clone, Debug, Default)]
struct Branch {
    name: String,
    path: Option<String>,
    /// head, or a commit of what the worktree holds
    tip: String,
    ahead: usize,
    uncommitted: usize,
    /// last commit, or the last edit of an uncommitted file (seconds)
    touched: i64,
    /// merged into the base alone: the commit, its tree, the files it changes there
    merged: String,
    tree: String,
    files: BTreeSet<String>,
}

impl Branch {
    fn json(&self) -> Value {
        json!({"branch": self.name, "worktree": self.path, "commits": self.ahead, "uncommitted": self.uncommitted, "files": self.files.len(), "touched": self.touched * 1000})
    }
}

/// Paths `git status` lists. A nested repository (a worktree kept inside this one) ends with "/":
/// it is its own work, not this branch's.
fn dirty(g: &Git, wt: &Path) -> Vec<String> {
    g.run(wt, &["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all", "--ignore-submodules=all"]).unwrap_or_default().split('\0').filter(|e| e.len() > 3).map(|e| e[3..].to_string()).filter(|p| !p.ends_with('/')).collect()
}

fn worktrees(g: &Git) -> Result<Vec<(String, String, String)>, String> {
    let mut out = Vec::new();
    for block in g.at_root(&["worktree", "list", "--porcelain"])?.split("\n\n") {
        let get = |k: &str| block.lines().find_map(|l| l.strip_prefix(k)).map(|s| s.trim().to_string());
        let (Some(path), Some(head)) = (get("worktree "), get("HEAD ")) else { continue };
        if !Path::new(&path).is_dir() || head.chars().all(|c| c == '0') {
            continue;
        }
        let name = get("branch refs/heads/").unwrap_or_else(|| format!("{} (no branch)", Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()));
        out.push((path, head, name));
    }
    Ok(out)
}

/// The files on which one worktree, uncommitted work included, collides with its base. For the
/// daemon: it knows the commits and the changed paths already.
pub fn collisions(wt: &Path, base: &str, head: &str, dirty: &[String]) -> Result<Vec<String>, String> {
    let g = Git::open(wt)?;
    // nothing new on the base's side: whatever the branch holds goes on top of it
    if g.at_root(&["merge-base", "--is-ancestor", base, head]).is_ok() {
        return Ok(Vec::new());
    }
    let paths: Vec<String> = if dirty.is_empty() { Vec::new() } else { self::dirty(&g, wt) };
    let size: u64 = paths.iter().filter_map(|p| std::fs::metadata(wt.join(p)).ok()).map(|m| m.len()).sum();
    let tip = if paths.is_empty() || paths.len() > SNAPSHOT_FILES || size > SNAPSHOT_BYTES { head.to_string() } else { g.snapshot(wt, head, &paths, 0)? };
    Ok(g.merge(base, &tip)?.1)
}

/// What everything is merged into.
struct Base {
    name: String,
    commit: String,
    tree: String,
}

/// Try everything. `base`: what to merge into (default: the remote's main branch, else main).
pub fn check(dir: &Path, base: Option<&str>, all: bool) -> Result<Value, String> {
    let g = Git::open(dir)?;
    let name = match base {
        Some(b) => b.to_string(),
        None => Some(crate::git::base_branch(&g.root.to_string_lossy())).filter(|b| !b.is_empty()).ok_or("no main branch found: name one with --base")?,
    };
    let commit = g.at_root(&["rev-parse", "--verify", "--quiet", &format!("{name}^{{commit}}")]).map_err(|_| format!("no such branch or commit: {name}"))?;
    let base = Base { tree: g.tree(&commit)?, name, commit };

    let (found, old) = candidates(&g, &base, all)?;
    let (mut idle, mut landed, mut skipped, mut with_base, mut clean) = (0, Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (n, (path, head, name)) in found.into_iter().enumerate() {
        match alone(&g, &base, path, head, name, n)? {
            Alone::Idle => idle += 1,
            Alone::Landed(b) => landed.push(b.json()),
            Alone::Clean(b) => clean.push(b),
            Alone::Collides(b, files) => {
                let mut v = b.json();
                v["files"] = Value::Null;
                v["conflicts"] = json!(files);
                with_base.push((b.touched, v));
            }
            Alone::Skipped(b, why) => skipped.push(json!({"branch": b.name, "worktree": b.path, "why": why})),
        }
    }
    with_base.sort_by_key(|x| std::cmp::Reverse(x.0));
    clean.sort_by_key(|b| std::cmp::Reverse(b.touched));

    let met = in_pairs(&g, &clean);
    let contained: Vec<Value> = clean.iter().enumerate().filter(|(i, _)| met.inside[*i].is_some()).map(|(i, b)| {
        let mut v = b.json();
        v["inside"] = json!(clean[met.outermost(i)].name);
        v
    }).collect();
    let (order, blocked) = in_order(&g, &base, &clean, &met)?;
    let (breaks, compared) = breaks::find(&g, &base, &clean, &met, PAIRS_MAX);
    // (a branch of this repository may have a "/" in its name, too)
    let remote = g.at_root(&["rev-parse", "--verify", "--quiet", &format!("refs/remotes/{}", base.name)]).is_ok();
    let fetched = if remote { last_fetch(&g) } else { None };
    Ok(json!({
        "base": base.name, "base_commit": base.commit, "fetched": fetched,
        "order": order, "blocked": blocked, "conflicts_with_base": with_base.into_iter().map(|x| x.1).collect::<Vec<_>>(),
        "contained": contained, "landed": landed, "skipped": skipped, "breaks": breaks, "compared": compared, "nothing_new": idle, "old_branches": old,
    }))
}

/// When the remote was last asked for news (ms): in any worktree, each has a FETCH_HEAD of its own.
fn last_fetch(g: &Git) -> Option<i64> {
    let dir = PathBuf::from(g.at_root(&["rev-parse", "--path-format=absolute", "--git-common-dir"]).ok()?);
    let worktrees = std::fs::read_dir(dir.join("worktrees")).into_iter().flatten().flatten().map(|e| e.path());
    std::iter::once(dir.clone()).chain(worktrees).filter_map(|d| modified(&d.join("FETCH_HEAD"))).max().map(|d| d.as_millis() as i64)
}

fn modified(file: &Path) -> Option<std::time::Duration> {
    std::fs::metadata(file).ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()
}

/// A worktree's folder, if the branch has one, its last commit and its name.
type Candidate = (Option<String>, String, String);

/// Every worktree, and the recent branches without one; and how many older ones have work.
fn candidates(g: &Git, base: &Base, all: bool) -> Result<(Vec<Candidate>, usize), String> {
    let now = crate::model::now_ms() / 1000;
    let mut found: Vec<Candidate> = worktrees(g)?.into_iter().map(|(path, head, name)| (Some(path), head, name)).collect();
    let held: BTreeSet<String> = found.iter().map(|x| x.2.clone()).collect();
    let mut old = 0;
    for l in g.at_root(&["for-each-ref", "refs/heads", "--format=%(objectname) %(committerdate:unix) %(refname:lstrip=2)"])?.lines() {
        let [commit, ts, name] = l.splitn(3, ' ').collect::<Vec<_>>()[..] else { continue };
        let Ok(ts) = ts.parse::<i64>() else { continue };
        if held.contains(name) {
            continue;
        }
        if !all && now - ts > RECENT_DAYS * 86_400 {
            old += usize::from(g.at_root(&["merge-base", "--is-ancestor", commit, &base.commit]).is_err());
            continue;
        }
        found.push((None, commit.to_string(), name.to_string()));
    }
    Ok((found, old))
}

/// How a branch goes with the base, before any other is merged.
enum Alone {
    /// it has no work
    Idle,
    /// all of its work is in the base already
    Landed(Branch),
    Clean(Branch),
    /// on these files
    Collides(Branch, Vec<String>),
    /// it could not be tried, and why
    Skipped(Branch, String),
}

fn alone(g: &Git, base: &Base, path: Option<String>, head: String, name: String, n: usize) -> Result<Alone, String> {
    let ahead: usize = g.at_root(&["rev-list", "--count", &format!("{}..{head}", base.commit)])?.parse().unwrap_or(0);
    let paths = path.as_ref().map(|p| dirty(g, Path::new(p))).unwrap_or_default();
    if ahead == 0 && paths.is_empty() {
        return Ok(Alone::Idle);
    }
    let wt = path.clone().unwrap_or_default();
    let edited = paths.iter().filter_map(|p| modified(&Path::new(&wt).join(p))).max().map(|d| d.as_secs() as i64);
    let committed = if ahead > 0 { g.at_root(&["log", "-1", "--format=%ct", &head]).ok().and_then(|t| t.parse::<i64>().ok()) } else { None };
    let mut b = Branch { name, path, tip: head.clone(), ahead, uncommitted: paths.len(), touched: edited.max(committed).unwrap_or(0), ..Default::default() };
    if !paths.is_empty() {
        b.tip = match g.snapshot(Path::new(&wt), &head, &paths, n) {
            Ok(tip) => tip,
            Err(why) => return Ok(Alone::Skipped(b, why)),
        };
    }
    let (tree, conflicts) = match g.merge(&base.commit, &b.tip) {
        Ok(merged) => merged,
        Err(why) => return Ok(Alone::Skipped(b, why)),
    };
    if !conflicts.is_empty() {
        return Ok(Alone::Collides(b, conflicts));
    }
    if tree == base.tree {
        return Ok(Alone::Landed(b));
    }
    b.files = crate::git::names(&g.at_root(&["diff", "--name-only", "-z", "--no-renames", &base.tree, &tree])?).collect();
    b.merged = g.commit(&tree, &[&base.commit, &b.tip])?;
    b.tree = tree;
    Ok(Alone::Clean(b))
}

/// What the branches are to each other, by their place in the list.
struct Met {
    /// the branch that holds all of this one's work
    inside: Vec<Option<usize>>,
    /// the branches this one collides with, and on what files
    clash: Vec<Vec<(usize, Vec<String>)>>,
    /// the tree of two that change a file in common and merge cleanly
    trees: HashMap<(usize, usize), String>,
}

impl Met {
    /// Of a branch inside one that is itself inside another: the outermost.
    fn outermost(&self, mut i: usize) -> usize {
        for _ in 0..self.inside.len() {
            match self.inside[i] {
                Some(o) => i = o,
                None => break,
            }
        }
        i
    }
}

fn in_pairs(g: &Git, clean: &[Branch]) -> Met {
    // only branches that change a file in common can collide or contain one another
    let n = clean.len().min(PAIRS_MAX);
    let pairs: Vec<(usize, usize)> = (0..n).flat_map(|i| (i + 1..n).map(move |j| (i, j))).filter(|(i, j)| !clean[*i].files.is_disjoint(&clean[*j].files)).collect();
    let threads = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(4).min(8);
    let try_one = |&(i, j): &(usize, usize)| g.merge(&clean[i].merged, &clean[j].tip).ok().map(|(tree, files)| (i, j, tree, files));
    let tried: Vec<(usize, usize, String, Vec<String>)> = std::thread::scope(|s| {
        let (pairs, try_one) = (&pairs, &try_one);
        let hs: Vec<_> = (0..threads).map(|t| s.spawn(move || pairs.iter().skip(t).step_by(threads).filter_map(try_one).collect::<Vec<_>>())).collect();
        hs.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    let mut met = Met { inside: vec![None; clean.len()], clash: vec![Vec::new(); clean.len()], trees: HashMap::new() };
    for (i, j, tree, files) in tried {
        if !files.is_empty() {
            met.clash[i].push((j, files.clone()));
            met.clash[j].push((i, files));
        } else if tree == clean[i].tree {
            met.inside[j] = Some(i);
        } else if tree == clean[j].tree {
            met.inside[i] = Some(j);
        } else {
            met.trees.insert((i, j), tree);
        }
    }
    met
}

/// The branches one after the other: which go in together, and which then collide with those. Those
/// that collide with the fewest others go first, then the smallest.
fn in_order(g: &Git, base: &Base, clean: &[Branch], met: &Met) -> Result<(Vec<Value>, Vec<Value>), String> {
    let mut queue: Vec<usize> = (0..clean.len()).filter(|i| met.inside[*i].is_none()).collect();
    queue.sort_by_key(|i| (met.clash[*i].iter().filter(|(j, _)| met.inside[*j].is_none()).count(), clean[*i].files.len(), clean[*i].touched));
    let (mut at, mut order, mut blocked) = (base.commit.clone(), Vec::new(), Vec::new());
    let mut taken: Vec<usize> = Vec::new();
    for i in queue {
        let b = &clean[i];
        let (tree, files) = g.merge(&at, &b.tip)?;
        if files.is_empty() {
            at = g.commit(&tree, &[&at, &b.tip])?;
            taken.push(i);
            order.push(b.json());
        } else {
            let mut v = b.json();
            v["conflicts"] = json!(files);
            v["with"] = json!(met.clash[i].iter().filter(|(j, _)| taken.contains(j)).map(|(j, f)| json!({"branch": clean[*j].name, "files": f})).collect::<Vec<_>>());
            blocked.push(v);
        }
    }
    Ok((order, blocked))
}

fn some_files(f: &Value) -> String {
    let f: Vec<&str> = f.as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
    crate::replies::first(&f, 3, ", ")
}

pub fn text(v: &Value) -> String {
    let now = crate::model::now_ms();
    let base = str(v, "base");
    let groups = ["order", "blocked", "conflicts_with_base", "contained", "landed", "skipped"].map(|k| arr(v, k));
    let [order, blocked, with_base, contained, landed, skipped] = groups;
    let fetched = v["fetched"].as_i64().map(|t| format!(" as of the last fetch, {}", crate::handover::ago(now - t))).unwrap_or_default();
    let total: usize = groups.iter().map(|g| g.len()).sum();
    if total == 0 {
        return format!("No branch has work that is not in {base}{fetched}.");
    }
    let wide = groups.iter().flat_map(|g| g.iter()).map(|b| str(b, "branch").chars().count()).max().unwrap_or(0).min(44);
    let branches = |n: usize| format!("{n} branch{}", if n == 1 { "" } else { "es" });
    // "1 merges", "3 merge"
    let verb = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    let row = |b: &Value, says: String| format!("   -  {:<wide$}  {says}", str(b, "branch"));
    let work = |b: &Value| {
        let n = |k: &str| b[k].as_u64().filter(|n| *n > 0);
        // (the files are not known of one that collides with the base)
        let files = b["files"].as_u64().map(|f| plural(f as usize, "file"));
        let commits = n("commits").map(|c| plural(c as usize, "commit"));
        let uncommitted = n("uncommitted").map(|u| format!("{u} uncommitted"));
        let touched = crate::handover::ago(now - b["touched"].as_i64().unwrap_or(0));
        [files, commits, uncommitted, Some(touched)].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    };
    let mut o = vec![format!("{} with work that is not in {base}{fetched}. Nothing was changed.", branches(total))];
    if !order.is_empty() {
        o.push(format!("\n{} cleanly{}:", verb(order.len(), "merges", "merge"), if order.len() > 1 { ", all together, in this order" } else { "" }));
        o.extend(order.iter().enumerate().map(|(i, b)| format!("  {:>2}. {:<wide$}  {}", i + 1, str(b, "branch"), work(b))));
    }
    if !blocked.is_empty() {
        o.push(format!("\n{} with a branch above:", verb(blocked.len(), "collides", "collide")));
        for b in blocked {
            o.push(row(b, work(b)));
            let with = arr(b, "with");
            if with.is_empty() {
                o.push(format!("      with the ones above together: {}", some_files(&b["conflicts"])));
            }
            o.extend(with.iter().map(|w| format!("      with {}: {}", str(w, "branch"), some_files(&w["files"]))));
        }
    }
    // (git merges these; what the two mean does not fit)
    for (severity, title) in [("high", "Merges cleanly and breaks all the same"), ("check", "To look at: names do not show whether it still fits")] {
        let of: Vec<&Value> = arr(v, "breaks").iter().filter(|b| str(b, "severity") == severity).collect();
        if of.is_empty() {
            continue;
        }
        o.push(format!("\n{title}:"));
        for b in of.iter().take(BREAKS_SHOWN) {
            o.push(row(b, format!("{} {}", str(b, "file"), str(b, "why"))));
            o.push(format!("      {} changed {}: {}", str(b, "with"), str(b, "changed"), str(b, "change")));
        }
        if of.len() > BREAKS_SHOWN {
            o.push(format!("      and {} more (--json has all)", of.len() - BREAKS_SHOWN));
        }
    }
    if !with_base.is_empty() {
        o.push(format!("\n{} with {base} itself:", verb(with_base.len(), "collides", "collide")));
        for b in with_base {
            o.push(row(b, work(b)));
            o.push(format!("      {}", some_files(&b["conflicts"])));
        }
    }
    if !contained.is_empty() || !landed.is_empty() {
        o.push(format!("\n{} nothing new:", verb(contained.len() + landed.len(), "brings", "bring")));
        o.extend(contained.iter().map(|b| row(b, format!("all of it is in {}", str(b, "inside")))));
        o.extend(landed.iter().map(|b| row(b, format!("all of it is in {base}"))));
    }
    if !skipped.is_empty() {
        o.push("\nNot checked:".into());
        o.extend(skipped.iter().map(|b| row(b, str(b, "why").into())));
    }
    let old = v["old_branches"].as_u64().unwrap_or(0) as usize;
    if old > 0 {
        o.push(format!("\n{} untouched for {RECENT_DAYS} days left out (--all checks {} too).", branches(old), if old == 1 { "it" } else { "them" }));
    }
    if !order.is_empty() {
        o.push("\nA clean merge means git can combine the text. State looks for names and arguments that no longer fit; it does not say that the tests pass.".into());
    }
    o.join("\n")
}

/// `state check [FOLDER] [--base REF] [--all] [--json]`
pub fn run(args: &[String]) {
    let (mut dir, mut base, mut all, mut as_json) = (String::from("."), None, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--base" => base = it.next().cloned(),
            "--all" => all = true,
            "--json" => as_json = true,
            x => dir = x.to_string(),
        }
    }
    match check(Path::new(&dir), base.as_deref(), all) {
        Ok(v) if as_json => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
        Ok(v) => println!("{}", text(&v)),
        Err(e) => crate::usage::fail(format!("error: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) -> String {
        // a commit may start git's maintenance in the background, whose lock file would come and go
        // between the two listings below
        let quiet = ["-c", "maintenance.auto=false", "-c", "gc.auto=0"];
        let o = Command::new("git").arg("-C").arg(dir).args(["-c", "user.email=t@t", "-c", "user.name=t", "-c", "commit.gpgsign=false"]).args(quiet).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).to_string()
    }

    fn all_files(d: &Path, out: &mut Vec<(PathBuf, u64)>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() { all_files(&p, out) } else { out.push((p.clone(), std::fs::metadata(&p).unwrap().len())) }
        }
    }

    /// Both ways to merge say the same (with git before 2.38 there is only the second one).
    #[test]
    fn an_older_git_merges_the_same() {
        let repo = crate::scratch::dir("trial-old");
        std::fs::create_dir_all(repo.join("lib")).unwrap();
        let write = |f: &str, t: &str| std::fs::write(repo.join(f), t).unwrap();
        let ten: String = (1..=10).map(|i| format!("line {i}\n")).collect();
        sh(&repo, &["init", "-q", "-b", "main"]);
        write("lib/a.txt", &ten);
        write("b.txt", "b\n");
        write("c d.txt", "c\n");
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-qm", "init"]);
        // renamed here and changed there; changed on both sides; removed here and changed there
        sh(&repo, &["checkout", "-qb", "moved"]);
        sh(&repo, &["mv", "lib/a.txt", "lib/z.txt"]);
        sh(&repo, &["commit", "-qm", "mv"]);
        sh(&repo, &["checkout", "-qb", "rival", "main"]);
        write("b.txt", "rival\n");
        sh(&repo, &["rm", "-q", "c d.txt"]);
        sh(&repo, &["commit", "-qam", "rival"]);
        sh(&repo, &["checkout", "-q", "main"]);
        write("lib/a.txt", &ten.replace("line 5\n", "line five\n"));
        write("b.txt", "main\n");
        write("c d.txt", "main\n");
        sh(&repo, &["commit", "-qam", "main"]);
        sh(&repo, &["checkout", "-q", "--orphan", "stranger"]);
        sh(&repo, &["commit", "-qm", "stranger"]);
        let g = Git::open(&repo).unwrap();
        type Way = fn(&Git, &str, &str) -> Result<(String, Vec<String>), String>;
        for way in [Git::merge as Way, Git::merge_aside] {
            let (tree, files) = way(&g, "main", "moved").unwrap();
            assert!(files.is_empty(), "{files:?}");
            assert_eq!(g.at_root(&["ls-tree", "-r", "--name-only", &tree]).unwrap(), "b.txt\nc d.txt\nlib/z.txt");
            assert!(g.at_root(&["show", &format!("{tree}:lib/z.txt")]).unwrap().contains("line five"));
            assert_eq!(way(&g, "main", "rival").unwrap().1, ["b.txt", "c d.txt"]);
            assert!(way(&g, "main", "stranger").is_err());
        }
        drop(g);
    }

    #[test]
    fn finds_the_order_the_collisions_and_what_is_already_there() {
        let tmp = crate::scratch::dir("trial");
        let repo = tmp.join("shop");
        std::fs::create_dir_all(&repo).unwrap();
        let write = |d: &Path, f: &str, t: &str| std::fs::write(d.join(f), t).unwrap();
        let ten: String = (1..=10).map(|i| format!("line {i}\n")).collect();
        write(&repo, "a.txt", &ten);
        write(&repo, "b.txt", "one\n");
        sh(&repo, &["init", "-q", "-b", "main"]);
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-qm", "init"]);
        let wt = |name: &str| {
            sh(&repo, &["worktree", "add", "-q", &format!("../{name}"), "-b", name]);
            tmp.join(name)
        };
        // two branches on different lines of one file: no collision, whatever the file names say
        let top = wt("top");
        write(&top, "a.txt", &ten.replace("line 1\n", "line one\n"));
        sh(&top, &["commit", "-qam", "top"]);
        let bottom = wt("bottom");
        write(&bottom, "a.txt", &ten.replace("line 10\n", "line ten\n"));
        // not committed: the check sees it all the same, new files included
        write(&bottom, "new file.txt", "x\n");
        // the same line as `top`
        let rival = wt("rival");
        write(&rival, "a.txt", &ten.replace("line 1\n", "LINE 1\n"));
        write(&rival, "c.txt", "c\n");
        sh(&rival, &["add", "."]);
        sh(&rival, &["commit", "-qm", "rival"]);
        // a part of `top`, then main moves: one branch has landed, one collides with main
        let part = wt("part");
        write(&part, "a.txt", &ten.replace("line 1\n", "line one\n"));
        let squashed = wt("squashed");
        write(&squashed, "d.txt", "d\n");
        sh(&squashed, &["add", "."]);
        sh(&squashed, &["commit", "-qm", "d"]);
        let late = wt("late");
        write(&late, "b.txt", "late\n");
        wt("idle");
        write(&top, "e.txt", "e\n");
        write(&repo, "b.txt", "two\n");
        write(&repo, "d.txt", "d\n");
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-qm", "main moves"]);

        let mut before = Vec::new();
        all_files(&tmp, &mut before);
        let refs = sh(&repo, &["for-each-ref"]);
        let v = check(&repo, None, false).unwrap();
        let mut after = Vec::new();
        all_files(&tmp, &mut after);
        before.sort();
        after.sort();
        assert_eq!(before, after, "the repository is only read");
        assert_eq!(refs, sh(&repo, &["for-each-ref"]));

        let names = |k: &str| arr(&v, k).iter().map(|b| b["branch"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(v["base"], "main");
        assert_eq!(names("conflicts_with_base"), ["late"], "{v:#}");
        assert_eq!(names("landed"), ["squashed"], "{v:#}");
        assert_eq!(names("contained"), ["part"], "{v:#}");
        assert_eq!(v["contained"][0]["inside"], "top");
        assert_eq!(names("order").len(), 2, "{v:#}");
        assert_eq!(names("order")[0], "bottom", "it collides with nobody: first. {v:#}");
        assert_eq!(v["order"][0]["uncommitted"], 2);
        assert_eq!(names("blocked").len(), 1, "{v:#}");
        assert_eq!(v["blocked"][0]["with"][0]["files"], json!(["a.txt"]), "{v:#}");
        let t = text(&v);
        assert!(t.contains("2 merge cleanly, all together, in this order") && t.contains("all of it is in top"), "{t}");
    }

    /// `git mv` and `git rm` stage what they do: such a branch is tried like any other, by hand and by the
    /// daemon, which tells an agent that its branch began to collide.
    #[test]
    fn a_staged_move_or_removal_is_tried_too() {
        let tmp = crate::scratch::dir("trial-staged");
        let repo = tmp.join("shop");
        std::fs::create_dir_all(&repo).unwrap();
        let write = |d: &Path, f: &str, t: &str| std::fs::write(d.join(f), t).unwrap();
        for f in ["a.txt", "b.txt", "c.txt"] {
            write(&repo, f, &format!("{f}\n"));
        }
        sh(&repo, &["init", "-q", "-b", "main"]);
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-qm", "init"]);
        for name in ["moves", "removes"] {
            sh(&repo, &["worktree", "add", "-q", &format!("../{name}"), "-b", name]);
        }
        let (moves, removes) = (tmp.join("moves"), tmp.join("removes"));
        sh(&moves, &["mv", "a.txt", "z.txt"]);
        sh(&removes, &["rm", "-q", "b.txt"]);
        // this one collides: main changes the same line
        write(&removes, "c.txt", "removes\n");
        write(&repo, "c.txt", "main\n");
        sh(&repo, &["commit", "-qam", "main moves"]);
        let v = check(&repo, None, false).unwrap();
        let daemon = collisions(&removes, "main", "HEAD", &["b.txt".into(), "c.txt".into()]);
        assert!(arr(&v, "skipped").is_empty() && daemon == Ok(vec!["c.txt".into()]), "not checked: {:#}\nthe daemon: {daemon:?}", v["skipped"]);
    }

    #[test]
    fn a_branch_with_a_tags_name_is_one_branch() {
        let tmp = crate::scratch::dir("trial-tag");
        let repo = tmp.join("shop");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a.txt"), "1\n").unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-qm", "init"]);
        sh(&repo, &["tag", "v2"]);
        sh(&repo, &["worktree", "add", "-q", "../v2", "-b", "v2", "main"]);
        std::fs::write(tmp.join("v2/a.txt"), "2\n").unwrap();
        sh(&tmp.join("v2"), &["commit", "-qam", "two"]);
        let t = text(&check(&repo, None, false).unwrap());
        assert!(t.starts_with("1 branch with work"), "{t}");
    }

    /// Agents fetch in their worktrees, and git keeps a FETCH_HEAD for each.
    #[test]
    fn a_fetch_in_a_worktree_is_a_fetch() {
        let tmp = crate::scratch::dir("trial-fetch");
        let (origin, repo) = (tmp.join("origin"), tmp.join("shop"));
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::write(origin.join("a.txt"), "1\n").unwrap();
        sh(&origin, &["init", "-q", "-b", "main"]);
        sh(&origin, &["add", "."]);
        sh(&origin, &["commit", "-qm", "init"]);
        sh(&tmp, &["clone", "-q", "origin", "shop"]);
        sh(&repo, &["fetch", "-q"]);
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86_400);
        std::fs::File::options().write(true).open(repo.join(".git/FETCH_HEAD")).unwrap().set_modified(long_ago).unwrap();
        sh(&repo, &["worktree", "add", "-q", "../b", "-b", "b"]);
        std::fs::write(tmp.join("b/b.txt"), "b\n").unwrap();
        sh(&tmp.join("b"), &["fetch", "-q"]);
        let t = text(&check(&tmp.join("b"), None, false).unwrap());
        assert!(!t.contains("3 days ago"), "fetched a moment ago: {t}");
    }
}
