//! Branches that merge cleanly and break each other: one changes what a file offers (a function it
//! exports, the parameters, the field of a type, a route), and another has code that was written for the
//! old one; or both define the same name in one file. Git finds nothing there, as the two are in different
//! files or on different lines.
//!
//! Judged as the daemon judges it for live agents (`contracts.rs`, `index.rs`), but from git alone:
//! nothing has to have watched the branches being made. By names and numbers of arguments, no type is
//! worked out and nothing runs. Not seen: a change of behaviour, and what a branch breaks by itself in
//! code that no other branch touched (its own tests show that).

use super::{Base, Branch, Git, Met};
use crate::analyze::{analyze, is_code, FileInfo, MAX_FILE};
use crate::api_diff::diff_for;
use crate::api_news::asked_in;
use crate::changes::ContractChange;
use crate::contracts::{asks, check, names, route_path, Ask, Uses, What};
use crate::imports::{module_name, Configs};
use crate::index::{file_res, hash_hex, path_of, Index, SPEAKS};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// Files read for one branch at most, besides its own: what it imports, and what those hand on.
const AROUND: usize = 2_000;

/// The copies of the index: the base, the branch that is looked at, the one that changed something.
const BASE: &str = "base";
const MINE: &str = "mine";
const THEIRS: &str = "theirs";

fn res(path: &str) -> String {
    file_res("r", path)
}

/// Files as they are in the repository, asked one after the other.
struct Texts {
    git: Child,
    out: BufReader<ChildStdout>,
    known: HashMap<String, Option<Arc<str>>>,
}

impl Drop for Texts {
    fn drop(&mut self) {
        let _ = self.git.kill();
        let _ = self.git.wait();
    }
}

impl Texts {
    fn open(g: &Git) -> Option<Texts> {
        let mut git = g.cmd(&g.root, &["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let out = BufReader::new(git.stdout.take()?);
        Some(Texts { git, out, known: HashMap::new() })
    }

    /// The file `path` of a commit or tree. None: there is none, or it is too large to be read.
    fn get(&mut self, tree: &str, path: &str) -> Option<Arc<str>> {
        let name = format!("{tree}:{path}");
        if let Some(t) = self.known.get(&name) {
            return t.clone();
        }
        let text = if path.contains('\n') { None } else { self.ask(&name) };
        self.known.insert(name, text.clone());
        text
    }

    fn ask(&mut self, name: &str) -> Option<Arc<str>> {
        let to = self.git.stdin.as_mut()?;
        writeln!(to, "{name}").and_then(|_| to.flush()).ok()?;
        let mut head = String::new();
        self.out.read_line(&mut head).ok()?;
        // "<id> blob <size>", or "<name> missing"
        let size: u64 = head.trim_end().strip_suffix(" missing").is_none().then(|| head.trim_end().rsplit(' ').next()?.parse().ok()).flatten()?;
        let mut text = Vec::new();
        if size > MAX_FILE {
            std::io::copy(&mut (&mut self.out).take(size + 1), &mut std::io::sink()).ok()?;
            return None;
        }
        (&mut self.out).take(size + 1).read_to_end(&mut text).ok()?;
        text.pop();
        Some(String::from_utf8_lossy(&text).into())
    }
}

/// What changed in what a file offers.
struct Offer {
    path: String,
    old: Arc<FileInfo>,
    /// None: the file is gone
    new: Option<Arc<FileInfo>>,
}

/// What one side did to the code.
#[derive(Default)]
struct Work {
    /// its files as they are now
    files: Vec<(String, Arc<FileInfo>)>,
    /// those among them, and those it removed, that offer something else now, so that who used them may
    /// have to change
    offers: Vec<Offer>,
}

impl Offer {
    /// What it changed and what that asks. `there`: whether a line that is gone from the file is still to be
    /// had where it was.
    fn change(&self, there: impl Fn(&str) -> bool) -> Option<(ContractChange, Vec<Ask>)> {
        let now = self.new.iter().flat_map(|n| n.exports.iter().cloned()).collect::<Vec<_>>();
        let removed: Vec<String> = self.old.exports.iter().filter(|l| !now.contains(l) && !there(l)).cloned().collect();
        let added: Vec<String> = now.iter().filter(|l| !self.old.exports.contains(*l)).cloned().collect();
        // (a text that does not parse may lack anything; one that did not before either, by a word the parser
        // does not know, lacks the same as then)
        if self.new.as_ref().is_some_and(|n| n.broken != self.old.broken) || removed.is_empty() && added.is_empty() {
            return None;
        }
        let asked = asks(&removed, &added, &now);
        (!asked.is_empty()).then(|| (ContractChange { worktree: Some(THEIRS.into()), removed, added, exports: now, ..Default::default() }, asked))
    }
}

/// Where the files are looked up that a pair of branches is about.
struct Pair<'a> {
    /// who changed something: a branch, or the base itself
    with: &'a str,
    work: &'a Work,
    /// the branch without that change, and with it
    before: &'a str,
    after: &'a str,
    /// the change without the branch
    alone: &'a str,
}

struct Look<'a> {
    g: &'a Git,
    base: &'a Base,
    /// every path of the base
    there: BTreeSet<String>,
    configs: Configs,
    /// files as the base has them
    read: Mutex<HashMap<String, Arc<FileInfo>>>,
}

impl Look<'_> {
    fn read(&self, path: &str, text: &str, also: &BTreeSet<String>) -> Arc<FileInfo> {
        Arc::new(analyze(path, text, &|p| self.there.contains(p) || also.contains(p), Some(&self.configs)))
    }

    /// The same of a file that is as the base has it.
    fn of_base(&self, path: &str, text: &str) -> Arc<FileInfo> {
        if let Some(f) = self.read.lock().unwrap().get(path) {
            return f.clone();
        }
        let info = self.read(path, text, &BTreeSet::new());
        self.read.lock().unwrap().insert(path.to_string(), info.clone());
        info
    }

    /// The code files that differ between two commits or trees.
    fn differ(&self, from: &str, to: &str) -> BTreeSet<String> {
        let listed = self.g.at_root(&["diff", "--name-only", "-z", "--no-renames", "--no-ext-diff", "--ignore-submodules", from, to]).unwrap_or_default();
        crate::git::names(&listed).filter(|p| is_code(p)).collect()
    }

    /// What was done to the code between the two.
    fn work(&self, from: &str, to: &str) -> Work {
        let Some(mut texts) = Texts::open(self.g) else { return Work::default() };
        let changed = self.differ(from, to);
        let read: Vec<_> = changed.iter().map(|p| (p, texts.get(from, p), texts.get(to, p))).collect();
        let one = |i: usize| {
            let (path, old, new) = &read[i];
            let at = |tree: &str, t: &str| if tree == self.base.tree { self.of_base(path, t) } else { self.read(path, t, &changed) };
            let new = new.as_ref().map(|t| at(to, t));
            let offer = old.as_ref().map(|t| Offer { path: path.to_string(), old: at(from, t), new: new.clone() });
            (new.map(|n| (path.to_string(), n)), offer.filter(|o| o.change(|_| false).is_some()))
        };
        let (files, offers): (Vec<_>, Vec<_>) = each(read.len(), one).into_iter().unzip();
        Work { files: files.into_iter().flatten().collect(), offers: offers.into_iter().flatten().collect() }
    }

    /// The branch's own files, what they import, and what hands those on.
    fn around(&self, texts: &mut Texts, b: &Branch, mine: &BTreeSet<String>, works: &[&Work]) -> Index {
        let mut idx = Index::default();
        let mut todo: Vec<String> = Vec::new();
        for p in mine {
            let Some(text) = texts.get(&b.tree, p) else { continue };
            let info = self.read(p, &text, mine);
            todo.extend(info.imports.iter().cloned());
            idx.put(res(p), MINE, info);
        }
        // (a router is mounted by a file that nobody who calls its routes imports)
        let routers = works.iter().flat_map(|w| &w.offers).filter(|o| o.old.exports.iter().any(|l| route_path(l).is_some()));
        let named: BTreeSet<&str> = routers.map(|o| module_name(&o.path)).collect();
        for name in named.into_iter().filter(|n| n.len() > 2) {
            let found = self.g.at_root(&["grep", "-l", "-z", "-w", "-F", "-e", name, &self.base.tree]).unwrap_or_default();
            todo.extend(crate::git::names(&found).filter_map(|f| Some(f.split_once(':')?.1.to_string())).filter(|p| is_code(p)).take(50));
        }
        let mut seen: BTreeSet<String> = BTreeSet::new();
        while let Some(p) = todo.pop() {
            if seen.len() >= AROUND || !is_code(&p) || !seen.insert(p.clone()) {
                continue;
            }
            let Some(text) = texts.get(&self.base.tree, &p) else { continue };
            let info = self.of_base(&p, &text);
            todo.extend(info.passes.keys().cloned());
            idx.put(res(&p), BASE, info);
        }
        idx
    }

    /// What of the branch's code was written for what `pair` changed.
    fn broken(&self, texts: &mut Texts, idx: &mut Index, b: &Branch, mine: &BTreeSet<String>, pair: &Pair) -> Vec<Value> {
        let mut out = Vec::new();
        // the other side's copy of all that is known here: what is gone from one file may be in another
        let gone: BTreeSet<String> = pair.work.offers.iter().filter(|o| o.new.is_none()).map(|o| res(&o.path)).collect();
        for (r, info) in idx.held_by("r", BASE).map(|(r, f)| (r.clone(), f.clone())).collect::<Vec<_>>() {
            if !gone.contains(&r) {
                idx.put(r, THEIRS, Arc::new(info));
            }
        }
        for (path, info) in &pair.work.files {
            idx.put(res(path), THEIRS, info.clone());
        }
        for o in &pair.work.offers {
            // (the branch changed that file too: then as the two together have it)
            let both = mine.contains(&o.path).then(|| {
                let old = texts.get(pair.before, &o.path)?;
                let new = texts.get(pair.after, &o.path);
                Some(Offer { path: o.path.clone(), old: self.read(&o.path, &old, mine), new: new.map(|t| self.read(&o.path, &t, mine)) })
            });
            let o = match &both {
                Some(None) => continue,
                Some(Some(both)) => both,
                None => o,
            };
            let changed = res(&o.path);
            let was = idx.put(changed.clone(), BASE, o.old.clone());
            if let (Some(_), Some(new)) = (&both, &o.new) {
                idx.put(changed.clone(), THEIRS, new.clone());
            }
            let told = o.change(|l| idx.still_there(&changed, THEIRS, l)).map(|(change, asked)| self.told(texts, idx, b, mine, pair, o, &change, &asked)).unwrap_or_default();
            out.extend(told);
            match was {
                Some(was) => idx.put(changed, BASE, was),
                None => idx.remove(&changed, BASE),
            };
        }
        idx.forget(THEIRS);
        out
    }

    /// Whom of the branch's files one change of a file concerns.
    #[allow(clippy::too_many_arguments)]
    fn told(&self, texts: &mut Texts, idx: &mut Index, b: &Branch, mine: &BTreeSet<String>, pair: &Pair, o: &Offer, change: &ContractChange, asked: &[Ask]) -> Vec<Value> {
        let changed = res(&o.path);
        let mut out = Vec::new();
        let mut told = BTreeSet::new();
        for d in idx.dependents_of_change(&changed, &change.removed, &change.added) {
            let user = path_of(&d.resource).to_string();
            // (what a handler answers is a reason to look, not a break)
            if user == o.path || !mine.contains(&user) || d.via.starts_with(SPEAKS) || told.contains(&user) {
                continue;
            }
            let Some(text) = texts.get(pair.after, &user) else { continue };
            let Some(says) = self.judge(idx, &d.resource, &d.via, &text, mine, change, asked, &changed) else { continue };
            // it is as broken without the branch: that is for who changed it
            let alone = texts.get(pair.alone, &user).and_then(|t| self.judge(idx, &d.resource, &d.via, &t, mine, change, asked, &changed));
            if alone.as_ref() == Some(&says) {
                continue;
            }
            told.insert(user.clone());
            out.push(json!({
                "branch": b.name, "file": user, "with": pair.with, "changed": o.path, "gone": o.new.is_none(),
                "change": diff_for(&change.removed, &change.added, &says.2), "why": says.1, "severity": if says.0 { "high" } else { "check" },
                "removed": change.removed, "added": change.added,
            }));
        }
        out
    }

    /// Whether this text needs what was there before: whether that is certain, and what says so.
    #[allow(clippy::too_many_arguments)]
    fn judge(&self, idx: &mut Index, user: &str, via: &str, text: &str, mine: &BTreeSet<String>, change: &ContractChange, asked: &[Ask], changed: &str) -> Option<(bool, String, Vec<Ask>)> {
        let path = path_of(user);
        let own = idx.get(user, MINE).filter(|f| f.hash == hash_hex(text.as_bytes())).cloned().map(Arc::new).unwrap_or_else(|| self.read(path, text, mine));
        let was = idx.put(user.to_string(), MINE, own.clone());
        let asked = asked_in(idx, changed, user, via, MINE, asked.to_vec(), change, &change.exports);
        let mut has: BTreeSet<String> = BTreeSet::new();
        names(text, &mut |n| {
            has.insert(n.to_string());
        });
        let imports = via.starts_with("imports");
        let uses = Uses { has: &|n| idx.uses_name(changed, Some(&own), n, &|n| has.contains(n)), takes: &|n| idx.takes_in(changed, &own, n, Some(THEIRS)), imports };
        let (verdict, why) = check(&asked, text, &uses);
        // Certain is what names do prove: an export that is nowhere any more, a number of arguments, and in
        // Rust the field of a type. In TypeScript, say, a word that is the name of a field may be anybody's.
        let rust = path.ends_with(".rs");
        let proves = |a: &&Ask| match &a.what {
            What::Drop(n) if a.exports || a.of.is_none() => idx.from_elsewhere(changed, &own, n, THEIRS).is_none(),
            What::Drop(_) => rust,
            What::Give(_) => rust || path.ends_with(".py"),
            What::Call(..) => true,
            What::Fit => false,
        };
        let firm: Vec<Ask> = asked.iter().filter(proves).cloned().collect();
        let certain = verdict == "missing" && check(&firm, text, &uses).0 == "missing";
        if let Some(was) = was {
            idx.put(user.to_string(), MINE, was);
        }
        (!asked.is_empty() && verdict != "ok").then_some((certain, why, asked))
    }
}

/// `f` of each number below `n`, several at once, in their order.
fn each<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let threads = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(4).min(8);
    let next = AtomicUsize::new(0);
    let work = || std::iter::from_fn(|| Some(next.fetch_add(1, Relaxed)).filter(|i| *i < n)).map(|i| (i, f(i))).collect::<Vec<_>>();
    let mut all: Vec<(usize, T)> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads.min(n)).map(|_| s.spawn(&work)).collect();
        hs.into_iter().flat_map(|h| h.join().expect("a comparison of two branches")).collect()
    });
    all.sort_by_key(|x| x.0);
    all.into_iter().map(|x| x.1).collect()
}

/// Top-level definitions introduced independently by both sides in the same cleanly-merged file
/// (e.g. Rust E0428): only flagged when the merged file has more copies than either side alone.
fn dupes(texts: &mut Texts, path: &str, left_name: &str, left_tree: &str, right_name: &str, right_tree: &str, merged_tree: &str) -> Vec<Value> {
    let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("");
    let (Some(ml), Some(mr), Some(mm)) = (texts.get(left_tree, path), texts.get(right_tree, path), texts.get(merged_tree, path)) else {
        return Vec::new();
    };
    let merged = crate::syntax::top_level_defs(ext, &mm);
    if !merged.values().any(|&c| c >= 2) {
        return Vec::new();
    }
    let left = crate::syntax::top_level_defs(ext, &ml);
    let right = crate::syntax::top_level_defs(ext, &mr);
    let mut out = Vec::new();
    for ((ns, name), count) in merged {
        if count < 2 {
            continue;
        }
        let was = left.get(&(ns, name.clone())).copied().unwrap_or(0).max(right.get(&(ns, name.clone())).copied().unwrap_or(0));
        if count > was {
            out.push(json!({
                "branch": left_name, "file": path, "with": right_name, "changed": path, "gone": false,
                "change": format!("also defines `{name}`"),
                "why": format!("defines `{name}` twice after merge"),
                "severity": "high", "removed": [], "added": [name],
            }));
        }
    }
    out
}

/// Every branch that merges cleanly against each other one, and against what the base got since it was
/// begun. How many pairs were looked at comes with it.
pub(super) fn find(g: &Git, base: &Base, clean: &[Branch], met: &Met, most: usize) -> (Vec<Value>, usize) {
    let n = clean.len().min(most);
    let clean = &clean[..n];
    let there = crate::git::names(&g.at_root(&["ls-tree", "-r", "-z", "--name-only", "--full-tree", &base.tree]).unwrap_or_default()).collect();
    let look = Look { g, base, there, configs: Configs::new(&g.root), read: Mutex::default() };
    // (a branch that is all inside another one is looked at there)
    let works: Vec<Work> = each(n, |i| if met.inside[i].is_none() { look.work(&base.tree, &clean[i].tree) } else { Work::default() });
    // what the base got since a branch was begun, by where that was
    let mut since: BTreeMap<String, Work> = BTreeMap::new();
    let begun: Vec<Option<String>> = (0..n).map(|i| g.at_root(&["merge-base", &base.commit, &clean[i].tip]).ok().filter(|m| *m != base.commit && met.inside[i].is_none())).collect();
    let starts: Vec<&String> = begun.iter().flatten().collect::<BTreeSet<_>>().into_iter().collect();
    let of = each(starts.len(), |i| look.work(starts[i], &base.tree));
    since.extend(starts.iter().map(|m| m.to_string()).zip(of));
    let one = |i: usize| -> (Vec<Value>, usize) {
        let b = &clean[i];
        let mine: BTreeSet<String> = b.files.iter().filter(|p| is_code(p)).cloned().collect();
        let others = |j: &usize| *j != i && !works[*j].offers.is_empty() && met.inside[i].is_none() && met.inside[*j].is_none() && !met.clash[i].iter().any(|(k, _)| k == j);
        let with: Vec<usize> = (0..n).filter(others).collect();
        let old = begun[i].as_ref().map(|m| &since[m]).filter(|w| !w.offers.is_empty());
        let shared_pairs: Vec<(usize, &String)> = (i + 1..n)
            .filter(|&j| met.inside[i].is_none() && met.inside[j].is_none())
            .filter_map(|j| met.trees.get(&(i, j)).map(|t| (j, t)))
            .collect();
        let base_shared: Vec<&String> = begun[i]
            .as_ref()
            .map(|m| since[m].files.iter().map(|(p, _)| p).filter(|p| mine.contains(*p)).collect())
            .unwrap_or_default();
        if mine.is_empty() || with.is_empty() && old.is_none() && shared_pairs.is_empty() && base_shared.is_empty() {
            return (vec![], 0);
        }
        let Some(mut texts) = Texts::open(g) else { return (vec![], 0) };
        let mut out = Vec::new();
        let all: Vec<&Work> = with.iter().map(|j| &works[*j]).chain(old).collect();
        if !all.is_empty() {
            let mut idx = look.around(&mut texts, b, &mine, &all);
            for j in &with {
                // (the two change no file in common: each file is as the one that changed it has it)
                let merged = met.trees.get(&(i.min(*j), i.max(*j)));
                let a = &clean[*j];
                let pair = Pair { with: &a.name, work: &works[*j], before: &b.tree, after: merged.unwrap_or(&b.tree), alone: &a.tree };
                out.extend(look.broken(&mut texts, &mut idx, b, &mine, &pair));
            }
            if let Some(work) = old {
                let pair = Pair { with: &base.name, work, before: &b.tip, after: &b.tree, alone: &base.tree };
                out.extend(look.broken(&mut texts, &mut idx, b, &mine, &pair));
            }
        }
        // Cleanly-merged shared files: catch duplicate top-level definitions added by both sides.
        for (j, merged) in shared_pairs {
            let a = &clean[j];
            for path in mine.iter().filter(|p| a.files.contains(*p)) {
                out.extend(dupes(&mut texts, path, &b.name, &b.tree, &a.name, &a.tree, merged));
            }
        }
        for path in base_shared {
            out.extend(dupes(&mut texts, path, &b.name, &b.tip, &base.name, &base.tree, &b.tree));
        }
        (out, all.len())
    };
    let found = each(n, one);
    let mut pairs: usize = found.iter().map(|f| f.1).sum();
    let mut all: Vec<Value> = found.into_iter().flat_map(|f| f.0).collect();

    // Reverse post-land check: waiting branches whose API changes break files that landed on base
    // since the branch was begun. Grouped by fork commit so base's neighborhood is indexed once.
    let mut by_start: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        if let Some(m) = begun[i].as_deref() {
            if !works[i].offers.is_empty() && !since[m].files.is_empty() {
                by_start.entry(m).or_default().push(i);
            }
        }
    }
    let groups: Vec<(&str, Vec<usize>)> = by_start.into_iter().collect();
    let reverse = each(groups.len(), |gi| -> (Vec<Value>, usize) {
        let (m, idxs) = &groups[gi];
        let base_files: BTreeSet<String> = since[*m].files.iter().map(|(p, _)| p.clone()).collect();
        let Some(mut texts) = Texts::open(g) else { return (vec![], 0) };
        let base_branch = Branch { name: base.name.clone(), tree: base.tree.clone(), ..Default::default() };
        let wrefs: Vec<&Work> = idxs.iter().map(|&i| &works[i]).collect();
        let mut idx = look.around(&mut texts, &base_branch, &base_files, &wrefs);
        let mut out = Vec::new();
        for &i in idxs {
            let b = &clean[i];
            let pair = Pair { with: &b.name, work: &works[i], before: &base.tree, after: &b.tree, alone: &b.tip };
            out.extend(look.broken(&mut texts, &mut idx, &base_branch, &base_files, &pair));
        }
        (out, idxs.len())
    });
    pairs += reverse.iter().map(|r| r.1).sum::<usize>();
    all.extend(reverse.into_iter().flat_map(|r| r.0));

    // (a name that is gone from its file, and from the one that handed it on)
    let mut said = BTreeSet::new();
    all.retain(|v| said.insert(["branch", "file", "with", "why"].map(|k| v[k].to_string())));
    all.sort_by_key(|v| v["severity"] != "high");
    (all, pairs)
}

#[cfg(test)]
mod tests {
    use super::super::check;
    use crate::e2e_test::sh;
    use crate::scratch;
    use std::path::{Path, PathBuf};

    type Files<'a> = &'a [(&'a str, &'a str)];

    fn put(dir: &Path, files: Files) {
        for (rel, text) in files {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            if text.is_empty() { std::fs::remove_file(p).unwrap() } else { std::fs::write(p, text).unwrap() }
        }
    }

    fn commit(dir: &Path, files: Files) {
        put(dir, files);
        sh(dir, &["add", "-A"]);
        sh(dir, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "work"]);
    }

    /// `main`, and branches begun there with these files changed (an empty text: removed).
    fn repo(name: &str, main: Files, branches: &[(&str, Files)]) -> PathBuf {
        let dir = scratch::dir(&format!("breaks-{name}")).join("shop");
        std::fs::create_dir_all(&dir).unwrap();
        sh(&dir, &["init", "-q", "-b", "main"]);
        commit(&dir, main);
        for (b, files) in branches {
            sh(&dir, &["checkout", "-q", "-b", b, "main"]);
            commit(&dir, files);
        }
        sh(&dir, &["checkout", "-q", "main"]);
        dir
    }

    /// "+who file < with: why", `+` where it is certain.
    fn found(dir: &Path) -> Vec<String> {
        let v = check(dir, Some("main"), true).unwrap();
        let t = |b: &serde_json::Value, k: &str| b[k].as_str().unwrap().to_string();
        let mut all: Vec<String> = v["breaks"].as_array().unwrap().iter().map(|b| format!("{}{} {} < {}: {}", if b["severity"] == "high" { "+" } else { "?" }, t(b, "branch"), t(b, "file"), t(b, "with"), t(b, "why"))).collect();
        all.sort();
        all
    }

    const USER: &str = "pub enum Role { Admin }\npub struct RoleName(pub String);\npub struct User {\n    pub id: u32,\n    pub role: Role,\n}\npub fn find(id: u32) -> Option<User> { None }\npub fn load(id: u32) -> u8 { 1 }\n";
    const RUST: Files = &[
        ("Cargo.toml", "[workspace]\nmembers = [\"core\", \"app\"]\n"),
        ("core/Cargo.toml", "[package]\nname = \"core-lib\"\n"),
        ("app/Cargo.toml", "[package]\nname = \"app\"\n[dependencies]\ncore-lib = { path = \"../core\" }\n"),
        ("core/src/lib.rs", "pub mod user;\npub use user::{User, Role, RoleName, find, load};\n"),
        ("core/src/user.rs", USER),
        ("app/src/lib.rs", "pub mod old;\n"),
        ("app/src/old.rs", "use core_lib::find;\npub fn known(id: u32) -> bool { find(id).is_some() }\n"),
    ];

    /// Two crates, through the `lib.rs` that hands the names on, as the three breaks that a user of State
    /// replayed on a project of theirs: a field more, a function that is gone, the new type of a field.
    #[test]
    fn a_branch_that_was_written_for_what_another_one_changed_is_named() {
        let with = |from: &str, to: &str| USER.replace(from, to);
        let (more, gone) = (with("pub id: u32,", "pub id: u32,\n    pub mail: String,"), with("pub fn find(id: u32) -> Option<User> { None }\n", ""));
        let (typed, args) = (with("pub role: Role,", "pub role: RoleName,"), with("load(id: u32)", "load(id: u32, deep: bool)"));
        let fresh = "use core_lib::{User, Role, find, load};\npub fn first() -> u8 { find(1); load(1) }\npub fn new() -> User { User { id: 7, role: Role::Admin } }\n";
        let dir = repo("crates", RUST, &[
            ("more", &[("core/src/user.rs", &more)]),
            ("gone", &[("core/src/user.rs", &gone), ("core/src/lib.rs", "pub mod user;\npub use user::{User, Role, RoleName, load};\n"), ("app/src/old.rs", ""), ("app/src/lib.rs", "// nothing\n")]),
            ("typed", &[("core/src/user.rs", &typed)]),
            ("args", &[("core/src/user.rs", &args)]),
            ("fresh", &[("app/src/fresh.rs", fresh)]),
            ("calm", &[("app/src/calm.rs", "use core_lib::User;\npub fn id(u: &User) -> u32 { u.id }\n")]),
        ]);
        assert_eq!(found(&dir), [
            "+fresh app/src/fresh.rs < args: calls `load` with 1 argument, and it takes 2",
            "+fresh app/src/fresh.rs < gone: still uses `find`",
            "+fresh app/src/fresh.rs < more: does not use `mail` yet",
            "?fresh app/src/fresh.rs < typed: uses `role`, which changed in a way names do not show",
        ]);
    }

    const PRICE: &str = "export function price(id: string): number { return 1; }\nexport function tax(n: number): number { return n; }\n";
    const CART: &str = "import { price } from './price';\nexport const cart = (id: string) => price(id);\n";

    /// What is broken without the branch too is for who changed it; and one that has the new version, or
    /// that uses something else of the file, is told nothing.
    #[test]
    fn nothing_is_said_of_what_goes_together() {
        let new = PRICE.replace("price(id: string)", "price(id: string, at: Date)");
        let dir = repo("calm", &[("src/price.ts", PRICE), ("src/cart.ts", CART), ("src/tax.ts", "export {};\n")], &[
            // (it leaves cart.ts broken by itself)
            ("price", &[("src/price.ts", &new)]),
            ("cart", &[("src/cart.ts", &format!("{CART}export const N = 1;\n"))]),
            ("ready", &[("src/ready.ts", "import { price } from './price';\nexport const now = (id: string) => price(id, new Date());\n")]),
            ("other", &[("src/other.ts", "import { tax } from './price';\nexport const t = tax(1);\n")]),
            ("added", &[("src/tax.ts", "export const rate = 2;\n")]),
        ]);
        assert_eq!(found(&dir), Vec::<String>::new());
    }

    /// `abstract` as the name of a field is an error to the parser: the rest of the file counts all the same.
    /// A file that one branch leaves half written says nothing of what is gone.
    #[test]
    fn a_word_that_the_parser_does_not_know_hides_nothing() {
        let types = |of: &str| format!("export interface Paper {{\n  abstract: string | null;\n}}\n\nexport interface Code {{\n  code: {of};\n  name: string;\n}}\n");
        let half = "export function tax(n: number): number { return n; }\nexport function price(id: string { return 1 }\n";
        let dir = repo("odd", &[("src/types.ts", &types("string")), ("src/price.ts", PRICE)], &[
            ("typed", &[("src/types.ts", &types("Map<string, string>"))]),
            ("half", &[("src/price.ts", half)]),
            ("reads", &[("src/reads.ts", "import type { Code } from './types';\nimport { price } from './price';\nexport const c = (x: Code) => x.code + price('a');\n")]),
        ]);
        assert_eq!(found(&dir), ["?reads src/reads.ts < typed: uses `code`, which changed in a way names do not show"]);
    }

    /// The base went on since the branch was begun; what is not committed counts; a branch that holds
    /// another's work is not held against it.
    #[test]
    fn what_landed_since_a_branch_was_begun_is_held_against_it_too() {
        let late = "import { price } from './price';\nexport const late = price('a');\n";
        let dir = repo("landed", &[("src/price.ts", PRICE)], &[("late", &[("src/late.ts", late)])]);
        sh(&dir, &["worktree", "add", "-q", "../open", "-b", "open"]);
        put(&dir.join("../open"), &[("src/open.ts", "import { price } from './price';\nexport const open = price('b');\n")]);
        commit(&dir, &[("src/price.ts", "export function tax(n: number): number { return n; }\n")]);
        sh(&dir, &["checkout", "-q", "-b", "both", "late"]);
        commit(&dir, &[("src/more.ts", "export const more = 1;\n")]);
        sh(&dir, &["checkout", "-q", "main"]);
        assert_eq!(found(&dir), ["+both src/late.ts < main: still uses `price`", "+open src/open.ts < main: still uses `price`"]);
    }

    /// A form calls a route that another branch moved; the router is mounted in a third file.
    #[test]
    fn a_route_that_moved_breaks_who_calls_it() {
        let api = |path: &str| format!("import {{ Router }} from 'express';\nexport const users = Router();\nusers.get('{path}', (req, res) => res.json([]));\n");
        let dir = repo("route", &[("src/users.ts", &api("/list")), ("src/app.ts", "import express from 'express';\nimport { users } from './users';\nconst app = express();\napp.use('/api/users', users);\n")], &[
            ("moved", &[("src/users.ts", &api("/all"))]),
            ("page", &[("web/page.ts", "export const load = () => fetch('/api/users/list');\n")]),
        ]);
        assert_eq!(found(&dir), ["+page web/page.ts < moved: still uses `/list`"]);
    }

    /// The reverse post-land direction: callers landed on the base after a branch forked, and the
    /// waiting branch changes a definition those newly landed callers depend on.
    #[test]
    fn a_waiting_branch_that_breaks_what_landed_in_base_is_named() {
        let with = |from: &str, to: &str| USER.replace(from, to);
        let more = with("pub id: u32,", "pub id: u32,\n    pub mail: String,");
        let typed = with("pub role: Role,", "pub role: RoleName,");
        let dir = repo("landed-reverse", RUST, &[
            ("more", &[("core/src/user.rs", &more)]),
            ("typed", &[("core/src/user.rs", &typed)]),
            ("calm", &[("app/src/calm.rs", "use core_lib::User;\npub fn id(u: &User) -> u32 { u.id }\n")]),
        ]);
        // Now a wave lands on main with a new caller written against the old User struct.
        let fresh = "use core_lib::{User, Role};\npub fn new() -> User { User { id: 7, role: Role::Admin } }\n";
        commit(&dir, &[("app/src/fresh.rs", fresh)]);
        assert_eq!(found(&dir), [
            "+main app/src/fresh.rs < more: does not use `mail` yet",
            "?main app/src/fresh.rs < typed: uses `role`, which changed in a way names do not show",
        ]);
    }

    /// Two branches that merge cleanly in git yet both introduce the same top-level definition in
    /// one file (e.g. Rust E0428) are named, while legal same-name forms (cfg-gated, inline mods,
    /// distinct type/value namespaces, TS interface merging, TS const+type) stay quiet.
    #[test]
    fn two_branches_that_define_the_same_top_level_symbol_in_one_file_are_named() {
        let base_rs = "pub struct A {\n    pub x: u8,\n}\n\n\n\n\n\npub struct B {\n    pub y: u8,\n}\n";
        let rs_a = format!("pub fn is_false(v: &bool) -> bool {{ !v }}\n#[cfg(unix)]\nfn plat() {{}}\npub struct Tag {{ pub z: u8 }}\npub struct Unit;\n{base_rs}");
        let rs_b = format!("{base_rs}\nfn is_false(flag: &bool) -> bool {{ !*flag }}\n#[cfg(windows)]\nfn plat() {{}}\n#[allow(non_snake_case)]\npub fn Tag() {{}}\n#[allow(non_snake_case)]\npub fn Unit() {{}}\nmod sub {{ fn is_false() {{}} }}\n");
        let base_ts = "export const BASE = 1;\n\n\n\n\n\nexport const END = 2;\n";
        let ts_a = format!("export function helper() {{ return 1; }}\nexport interface Opts {{ a: number }}\nexport const Schema = 1;\nexport class Row {{ a = 1 }}\n{base_ts}");
        let ts_b = format!("{base_ts}\nfunction helper() {{ return 2; }}\nexport interface Opts {{ b: string }}\nexport type Schema = number;\nexport type Row = number;\n");
        let dir = repo("dupes", &[("src/lib.rs", base_rs), ("src/util.ts", base_ts)], &[
            ("a", &[("src/lib.rs", &rs_a), ("src/util.ts", &ts_a)]),
            ("b", &[("src/lib.rs", &rs_b), ("src/util.ts", &ts_b)]),
        ]);
        let got = found(&dir);
        assert_eq!(got.len(), 4, "expected exactly 4 duplicate-def breaks (2 Rust, 2 TS), got: {got:?}");
        // (a unit struct is a value as well, and a class a type)
        assert!(got.iter().any(|l| l.contains("defines `Unit` twice")) && got.iter().any(|l| l.contains("defines `Row` twice")), "{got:?}");
        assert!(got.iter().any(|l| l.contains("src/lib.rs") && l.contains("defines `is_false` twice after merge") && l.starts_with('+')), "{got:?}");
        assert!(got.iter().any(|l| l.contains("src/util.ts") && l.contains("defines `helper` twice after merge") && l.starts_with('+')), "{got:?}");
        assert!(!got.iter().any(|l| l.contains("plat") || l.contains("Tag") || l.contains("Opts") || l.contains("Schema")), "false positive in {got:?}");

        // Also catches when one definition landed on base after the branch forked.
        let dir2 = repo("dupes-base", &[("src/lib.rs", base_rs)], &[("waiting", &[("src/lib.rs", &rs_b)])]);
        commit(&dir2, &[("src/lib.rs", &rs_a)]);
        let got2 = found(&dir2);
        assert_eq!(got2, ["+waiting src/lib.rs < main: defines `Unit` twice after merge", "+waiting src/lib.rs < main: defines `is_false` twice after merge"]);
    }
}
