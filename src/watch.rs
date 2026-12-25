//! The scan loop: which worktrees of this machine to look at, and when.
//!
//! File-system notifications (inotify, FSEvents) on every worktree and its git directory say where
//! something changed, and so do hooks; a short debounce later only those worktrees are scanned. A
//! slow round looks at the rest, so a missed notification costs latency, not correctness. A
//! worktree that is gone from disk and from git leaves the shared state here.

use crate::engine::Engine;
use crate::git::{git, git_dir, GitInfo};
use crate::model::*;
use crate::scan::{open_worktree, scan_one, WtScan};
use notify::event::{AccessKind, AccessMode, CreateKind, EventKind, Flag, ModifyKind, RemoveKind, RenameMode};
use notify::{ErrorKind, RecursiveMode, Watcher};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// How often a worktree nothing was heard from is looked at anyway: with a session in it, with a
/// session in it but no notifications (then looking is how changes are found), and with nobody.
const ROUND: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_secs(2);
const QUIET: Duration = Duration::from_secs(30);
/// What looking anyway may take out of every POLL: a tenth, however many worktrees there are.
const SLICE: Duration = Duration::from_millis(200);
/// How long to wait before asking the system for notifications again after it had none to give.
const RETRY: Duration = Duration::from_secs(60);
const DAY: Ms = 24 * 3600_000;

/// One notification, as far as the loop cares.
pub(crate) enum Seen {
    Changed(PathBuf),
    /// a folder appeared here, or what git ignores below it changed: it needs watching (again)
    Folder(PathBuf),
    /// a folder is gone from here with those below it, and so are their watches
    Gone(PathBuf),
    /// notifications were lost: anything may have changed
    Lost,
}

/// What came in since the last look.
#[derive(Default)]
pub(crate) struct News {
    worktrees: HashSet<String>,
    folders: BTreeMap<String, BTreeSet<PathBuf>>,
    lost: bool,
}

pub(crate) struct Known {
    scan: WtScan,
    gitdir: PathBuf,
    /// every folder that matters is watched
    watched: bool,
    /// when to try watching it again
    pub retry: Instant,
    /// when to look at it without being told to; None = it was never looked at
    next: Option<Instant>,
}

pub(crate) struct Scanner {
    engine: Arc<Engine>,
    tx: mpsc::Sender<Seen>,
    pub watcher: Option<notify::RecommendedWatcher>,
    /// why there is no watcher
    refused: String,
    retry: Instant,
    /// the folders watched, and how many this process may take of what the user has
    pub folders: BTreeSet<PathBuf>,
    pub budget: usize,
    pub known: HashMap<String, Known>,
    /// path prefix -> worktree, the longest first (a linked worktree's git directory lies inside
    /// the main one's)
    roots: Vec<(PathBuf, String)>,
    /// said to be gone already (an edge's copy of the state learns it later)
    dropped: HashSet<String>,
    discover: Instant,
    /// when looking without a reason may go on
    slice: Instant,
}

pub async fn run(engine: Arc<Engine>, mut nudges: mpsc::Receiver<String>) {
    let (tx, mut seen) = mpsc::channel(4096);
    let mut scanner = Scanner::new(engine.clone(), tx.clone());
    let mut tick = tokio::time::interval(POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let mut news = News::default();
        let told = tokio::select! {
            _ = tick.tick() => false,
            Some(w) = nudges.recv() => { news.worktrees.insert(w); true }
            Some(s) = seen.recv() => scanner.take(s, &mut news),
        };
        // debounce: let a burst of writes (an editor save, a git commit) settle
        if told {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        while let Ok(w) = nudges.try_recv() {
            news.worktrees.insert(w);
        }
        while let Ok(s) = seen.try_recv() {
            scanner.take(s, &mut news);
        }
        let round = tokio::task::spawn_blocking(move || {
            scanner.round(news);
            scanner
        });
        scanner = round.await.unwrap_or_else(|_| Scanner::new(engine.clone(), tx.clone()));
    }
}

/// What one event of the watcher means here. Linux also reports files opened and closed for
/// reading, and a scan reads: taken for changes, those would start the next scan, for ever.
fn seen(ev: notify::Event) -> Vec<Seen> {
    if ev.flag() == Some(Flag::Rescan) {
        return vec![Seen::Lost];
    }
    if matches!(ev.kind, EventKind::Access(a) if a != AccessKind::Close(AccessMode::Write)) {
        return vec![];
    }
    let what: fn(PathBuf) -> Seen = match ev.kind {
        EventKind::Create(CreateKind::Folder) | EventKind::Modify(ModifyKind::Name(RenameMode::To)) => Seen::Folder,
        EventKind::Remove(RemoveKind::Folder) | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => Seen::Gone,
        _ => Seen::Changed,
    };
    ev.paths
        .into_iter()
        .filter(|p| {
            // watching a tree as a whole (macOS), what builds and installs write comes along
            let s = p.to_string_lossy();
            let noise = !FOLDER_BY_FOLDER && (s.contains("/node_modules/") || s.contains("/target/"));
            // (git's own file watcher answers every `git status` by writing there)
            !(noise || s.contains("/.git/objects/") || s.contains("/.git/fsmonitor--daemon/") || s.contains("/.git/") && s.ends_with(".lock"))
        })
        .map(|p| if p.file_name().is_some_and(|n| n == ".gitignore") { Seen::Folder(p.parent().unwrap_or(&p).to_path_buf()) } else { what(p) })
        .collect()
}

/// inotify watches single folders, out of a budget all of the user's programs share: only those
/// that can hold a change are worth one. Elsewhere one watch covers a whole tree.
const FOLDER_BY_FOLDER: bool = cfg!(target_os = "linux");

fn limit(name: &str) -> usize {
    std::fs::read_to_string(format!("/proc/sys/fs/inotify/{name}")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(usize::MAX)
}

/// The folders at and below `from` in which git would notice a change: not the ignored ones, and
/// not other checkouts, which are watched as worktrees of their own or not at all.
pub(crate) fn folders(root: &Path, from: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    // a branch switched to can bring thousands of folders: more than a command line takes
    let whole = BTreeSet::from([root.to_path_buf()]);
    let from = if from.len() > 200 { &whole } else { from };
    // ("matching": a folder that so far holds only ignored files is not an ignored one)
    let mut args = vec!["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all", "--ignored=matching", "--"];
    let rel: Vec<String> = from.iter().filter_map(|p| p.strip_prefix(root).ok()).map(|p| if p.as_os_str().is_empty() { ".".into() } else { format!(":(literal){}", p.display()) }).collect();
    args.extend(rel.iter().map(String::as_str));
    let Some(listing) = git(&root.to_string_lossy(), &args) else { return vec![] };
    let ignored: HashSet<PathBuf> = listing.split('\0').filter_map(|p| p.strip_prefix("!! ")?.strip_suffix('/')).map(|p| root.join(p)).collect();
    below(from, |p| p != root && (ignored.contains(p) || p.ends_with("node_modules") || p.join(".git").exists()))
}

/// The folders of a git directory that say something moved: not the objects, which only grow.
fn git_folders(from: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    below(from, |p| ["objects", "logs", "lfs", "modules"].iter().any(|n| p.ends_with(n)))
}

fn below(from: &BTreeSet<PathBuf>, skip: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut todo: Vec<PathBuf> = from.iter().filter(|p| !p.ancestors().skip(1).any(|a| from.contains(a)) && p.is_dir()).cloned().collect();
    while let Some(dir) = todo.pop() {
        if dir.ends_with(".git") && !from.contains(&dir) || skip(&dir) {
            continue;
        }
        // a link to a folder is a file to git
        let inside = std::fs::read_dir(&dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir()));
        todo.extend(inside.map(|e| e.path()));
        out.push(dir);
    }
    out
}

/// A worktree is where it was. (Its folder may stay behind without it, holding ignored files.) One
/// that git is still making is not there yet: git keeps it locked, HEAD names no commit at first,
/// and the index is written last. Read then, it would belong to another project and hold no files.
fn there(root: &str) -> bool {
    git_dir(root).is_some_and(|d| d.exists() && (d.join("index").exists() || !d.join("locked").exists()))
}

impl Scanner {
    pub fn new(engine: Arc<Engine>, tx: mpsc::Sender<Seen>) -> Self {
        let now = Instant::now();
        let mut s = Scanner { engine, tx, watcher: None, refused: String::new(), retry: now, folders: BTreeSet::new(), budget: limit("max_user_watches") / 2, known: HashMap::new(), roots: Vec::new(), dropped: HashSet::new(), discover: now, slice: now };
        s.start_watcher();
        s.report();
        s
    }

    fn start_watcher(&mut self) {
        let (tx, engine) = (self.tx.clone(), self.engine.clone());
        let lost = std::sync::atomic::AtomicBool::new(false);
        let made = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            for s in res.map(seen).unwrap_or_default() {
                engine.metrics.fs_events.fetch_add(1, Relaxed);
                // the loop is behind by thousands: say so when there is room again
                if lost.load(Relaxed) && tx.try_send(Seen::Lost).is_ok() {
                    lost.store(false, Relaxed);
                }
                if tx.try_send(s).is_err() {
                    lost.store(true, Relaxed);
                }
            }
        });
        self.retry = Instant::now() + RETRY;
        match made {
            Ok(w) => self.watcher = Some(w),
            Err(e) => self.refused = e.to_string(),
        }
    }

    /// Note what was seen; false when it concerns no worktree.
    pub fn take(&mut self, s: Seen, news: &mut News) -> bool {
        let gone = matches!(s, Seen::Gone(_));
        let (path, folder) = match s {
            Seen::Lost => {
                news.lost = true;
                return true;
            }
            Seen::Gone(p) => {
                let below: Vec<PathBuf> = self.folders.range(p.clone()..).take_while(|f| f.starts_with(&p)).cloned().collect();
                for f in &below {
                    self.folders.remove(f);
                }
                (p, false)
            }
            Seen::Folder(p) => (p, true),
            Seen::Changed(p) => (p, false),
        };
        let Some((_, w)) = self.roots.iter().find(|(root, _)| path.starts_with(root)) else { return false };
        if folder && FOLDER_BY_FOLDER && path.is_dir() {
            news.folders.entry(w.clone()).or_default().insert(path.clone());
        }
        // the worktree itself went: one in its place, even at once, needs its own watches
        if let Some(k) = self.known.get_mut(w).filter(|k| gone && (path == k.gitdir || path == Path::new(&k.scan.info.root))) {
            (k.watched, k.retry) = (false, Instant::now());
        }
        news.worktrees.insert(w.clone());
        true
    }

    pub fn round(&mut self, news: News) {
        let e = self.engine.clone();
        let started = Instant::now();
        if self.watcher.is_none() && started >= self.retry {
            self.start_watcher();
        }
        for (path, from) in &news.folders {
            self.watch_new(path, from);
        }
        for w in &news.worktrees {
            if self.meet(w, &e.real(w)) {
                self.discover = started;
            }
        }
        let live = live_worktrees(&e);
        let removed = news.worktrees.iter().any(|w| self.known.get(w).is_some_and(|k| !there(&k.scan.info.root)));
        if started >= self.discover || news.lost || removed {
            self.look_around();
            self.discover = Instant::now() + if live.is_empty() { QUIET } else { ROUND };
        }
        // sessions first, should the watches run out
        let now = Instant::now();
        let mut unwatched: Vec<String> = self.known.iter().filter(|(_, k)| news.lost || !k.watched && k.retry <= now).map(|(p, _)| p.clone()).collect();
        unwatched.sort_by_key(|p| !live.contains(p));
        if self.watcher.is_some() {
            for p in unwatched {
                self.watch_worktree(&p);
            }
        }
        self.report();
        // what changed or is new is scanned now; the others as they fall due, a slice at a time
        let mut due: Vec<(Instant, String)> = Vec::new();
        for (p, k) in &mut self.known {
            match k.next {
                Some(next) if !news.lost && !news.worktrees.contains(p) => due.extend((next <= now).then(|| (next, p.clone()))),
                _ => look(&e, p, k, &live),
            }
        }
        if due.is_empty() || now < self.slice {
            return;
        }
        due.sort();
        self.slice = now + POLL / 2;
        let since = Instant::now();
        for (_, p) in due {
            if since.elapsed() > SLICE {
                break;
            }
            look(&e, &p, self.known.get_mut(&p).unwrap(), &live);
        }
    }

    /// The worktree `id`, on disk at `root`: whether it is there and was not known yet.
    fn meet(&mut self, id: &str, root: &str) -> bool {
        if self.known.contains_key(id) || !there(root) {
            return false;
        }
        let info = self.engine.place(root).filter(|i| !self.known.contains_key(&i.toplevel));
        info.map(|i| self.add(i)).is_some()
    }

    fn add(&mut self, info: GitInfo) {
        let gitdir = git(&info.root, &["rev-parse", "--absolute-git-dir"]).map(|s| PathBuf::from(s.trim())).unwrap_or_default();
        let gitdir = std::fs::canonicalize(&gitdir).unwrap_or(gitdir);
        self.dropped.remove(&info.toplevel);
        self.roots.push((PathBuf::from(&info.root), info.toplevel.clone()));
        if !gitdir.as_os_str().is_empty() {
            self.roots.push((gitdir.clone(), info.toplevel.clone()));
        }
        self.roots.sort_by_key(|(p, _)| std::cmp::Reverse(p.as_os_str().len()));
        self.known.insert(info.toplevel.clone(), Known { scan: open_worktree(&self.engine, info), gitdir, watched: false, retry: Instant::now(), next: None });
    }

    /// Every worktree a session sits in, plus every worktree of their repositories; and those that
    /// are gone leave.
    fn look_around(&mut self) {
        let e = self.engine.clone();
        // where a worktree that is gone now was one of
        let commons = |known: &HashMap<String, Known>| known.values().map(|k| (k.scan.info.common.clone(), k.scan.info.repo.clone())).collect::<BTreeMap<_, _>>();
        let mut repositories = commons(&self.known);
        self.known.retain(|_, k| there(&k.scan.info.root));
        let known = &self.known;
        self.roots.retain(|(_, w)| known.contains_key(w));
        let paths: BTreeSet<String> = e.read(|s| s.agents.values().filter_map(|a| a.worktree.clone()).chain(s.worktrees.keys().cloned()).collect());
        for p in paths {
            self.meet(&p, &e.real(&p));
        }
        repositories.extend(commons(&self.known));
        let mut listed: HashSet<String> = HashSet::new();
        let mut repos: HashSet<String> = HashSet::new();
        for (common, repo) in repositories {
            let Some(list) = git(&common, &["worktree", "list", "--porcelain"]) else { continue };
            repos.insert(repo);
            for p in list.lines().filter_map(|l| l.strip_prefix("worktree ")) {
                let p = real_path(Path::new(p));
                let id = e.ns(&p);
                self.meet(&id, &p);
                listed.insert(id);
            }
        }
        let gone: Vec<Worktree> = gone(&e, &listed, &repos, now_ms()).into_iter().filter(|w| !self.dropped.contains(&w.path)).collect();
        for some in gone.chunks(50) {
            if e.commit("git", None, some.iter().map(|w| Body::WorktreeState { wt: Worktree { runs: vec![], fails: vec![], ..w.clone() } }).collect()).is_ok() {
                for w in some {
                    // (a subagent's worktree goes when its work is merged)
                    if let Some((_, k)) = self.known.iter_mut().filter(|(_, k)| !(w.runs.is_empty() && w.fails.is_empty()) && k.scan.info.repo == w.repo).min_by(|a, b| a.0.cmp(b.0)) {
                        crate::broken::inherit(&mut k.scan.runs, w.runs.clone());
                        crate::known::inherit(&mut k.scan.fails, w.fails.clone());
                        k.next = None;
                    }
                    e.forget_worktree(&w.path);
                    self.dropped.insert(w.path.clone());
                }
            }
        }
    }

    /// Folders that appeared in a worktree, or below which other files are ignored now.
    fn watch_new(&mut self, path: &str, from: &BTreeSet<PathBuf>) {
        let Some(k) = self.known.get(path) else { return };
        let (git, tree): (BTreeSet<PathBuf>, BTreeSet<PathBuf>) = from.iter().cloned().partition(|p| p.starts_with(&k.gitdir));
        let mut all = git_folders(&git);
        if !tree.is_empty() {
            all.extend(folders(Path::new(&k.scan.info.root), &tree));
        }
        if !self.watch(all) {
            self.known.get_mut(path).unwrap().watched = false;
        }
    }

    fn watch_worktree(&mut self, path: &str) {
        let k = &self.known[path];
        let (root, gitdir) = (PathBuf::from(&k.scan.info.root), k.gitdir.clone());
        let all = if FOLDER_BY_FOLDER {
            let mut all = git_folders(&BTreeSet::from([gitdir]));
            all.extend(folders(&root, &BTreeSet::from([root.clone()])));
            all
        } else if gitdir.starts_with(&root) {
            vec![root]
        } else {
            vec![root, gitdir]
        };
        let whole = self.watch(all);
        let k = self.known.get_mut(path).unwrap();
        (k.watched, k.retry) = (whole, Instant::now() + RETRY);
    }

    /// Watch these folders; false when the system, or our share of it, has no more to give.
    fn watch(&mut self, folders: Vec<PathBuf>) -> bool {
        let Some(w) = self.watcher.as_mut() else { return false };
        let mode = if FOLDER_BY_FOLDER { RecursiveMode::NonRecursive } else { RecursiveMode::Recursive };
        for f in folders {
            if !self.folders.contains(&f) && self.folders.len() >= self.budget {
                return false;
            }
            // where one watch covers a tree, asking for it again starts all of them anew, and what
            // changes in between is lost
            if !FOLDER_BY_FOLDER && self.folders.contains(&f) {
                continue;
            }
            match w.watch(&f, mode) {
                Ok(()) => {
                    self.folders.insert(f);
                }
                Err(e) if matches!(e.kind, ErrorKind::MaxFilesWatch) => return false,
                // gone again already
                Err(e) if FOLDER_BY_FOLDER || matches!(e.kind, ErrorKind::PathNotFound) => {}
                // none of them works now
                Err(e) => {
                    (self.refused, self.watcher) = (e.to_string(), None);
                    self.folders.clear();
                    self.known.values_mut().for_each(|k| k.watched = false);
                    return false;
                }
            }
        }
        true
    }

    /// Leave word of what is not watched where people look (`state status`, the dashboard).
    fn report(&self) {
        let (all, blind) = (self.known.len(), self.known.values().filter(|k| !k.watched).count());
        let raise = |name: &str, to: usize| if FOLDER_BY_FOLDER { format!(" Raise the limit: sudo sysctl fs.inotify.{name}={to}") } else { String::new() };
        let problem = if self.watcher.is_none() {
            format!("File watching unavailable ({}): what changes outside the agents' own tools is found by looking every few seconds, later and at a higher cost.{}", self.refused, raise("max_user_instances", limit("max_user_instances").saturating_mul(4).min(8192)))
        } else if blind == 0 {
            String::new()
        } else {
            format!("{blind} of {all} worktrees are not fully watched: this user's programs have reached the limit on watched folders, or State its half of it ({} folders). What changes there outside the agents' own tools is found by looking every few seconds.{}", self.folders.len(), raise("max_user_watches", limit("max_user_watches").saturating_mul(4).min(1 << 20)))
        };
        let mut said = self.engine.metrics.watch_problem.lock().unwrap();
        if *said != problem && !problem.is_empty() {
            eprintln!("state: {problem}");
        }
        *said = problem;
    }
}

fn look(engine: &Engine, path: &str, k: &mut Known, live: &HashSet<String>) {
    scan_one(engine, &mut k.scan);
    let every = if !live.contains(path) { QUIET } else if k.watched { ROUND } else { POLL };
    // due with the tick that comes nearest, not with the one after it
    k.next = Some(Instant::now() + every - POLL / 2);
}

/// The worktrees a session was at work in during the last minutes.
fn live_worktrees(engine: &Engine) -> HashSet<String> {
    let since = now_ms() - 10 * 60_000;
    engine.read(|s| s.agents.values().filter(|a| a.status != "ended" && a.last_seen > since).filter_map(|a| a.worktree.clone()).collect())
}

/// Resolves links as far as the path exists, so that a folder that is gone keeps its name.
fn real_path(p: &Path) -> String {
    std::fs::canonicalize(p).or_else(|e| p.parent().map(std::fs::canonicalize).unwrap_or(Err(e)).map(|d| d.join(p.file_name().unwrap_or_default()))).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_string()
}

/// This machine's worktrees that are no more: not on disk, and git no longer lists them. The disk
/// alone proves nothing (it may not be mounted), so where git cannot say, or still lists the
/// folder somebody deleted, a day without anyone at work there decides. (A clone counts as unlisted
/// where another clone of the project answers: clones are deleted more often than unmounted.)
pub(crate) fn gone(engine: &Engine, listed: &HashSet<String>, repos: &HashSet<String>, now: Ms) -> Vec<Worktree> {
    engine.read(|s| {
        s.worktrees
            .values()
            .filter(|w| {
                let real = engine.real(&w.path);
                if !Path::new(&real).is_absolute() || there(&real) {
                    return false;
                }
                let unlisted = repos.contains(&w.repo) && !listed.contains(&w.path);
                unlisted || s.agents.values().filter(|a| a.worktree.as_deref() == Some(w.path.as_str())).map(|a| a.last_seen).fold(w.updated, Ms::max) < now - DAY
            })
            .map(|w| Worktree { gone: true, dirty: vec![], more: 0, ahead: 0, unpushed: 0, trial: None, updated: now, ..w.clone() })
            .collect()
    })
}
