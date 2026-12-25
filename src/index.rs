//! The code index: what each file in each worktree says (`analyze.rs`), and from that who depends on
//! whom. It is a derived cache (rebuildable from git), so it lives outside the event log. It answers
//! "who depends on this resource?" in microseconds.

use crate::analyze::{exported_name, withheld, FileInfo};
use crate::contracts::{mount, route_path, type_of, PATCHED};
use crate::imports::{module_name, package_of, same_place};
use crate::syntax::join_route;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

pub mod functions;
mod routes;

pub fn fnv64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn hash_hex(data: &[u8]) -> String {
    format!("{:016x}", fnv64(data))
}

pub fn file_res(repo: &str, rel: &str) -> String {
    format!("file:{repo}/{rel}")
}
pub fn api_res(path: &str) -> String {
    format!("api:{path}")
}

#[derive(Default)]
pub struct Index {
    /// resource id -> worktree path -> info. Worktrees of one repository share almost every file,
    /// so identical versions share one analysed `FileInfo` (interned by git blob id).
    pub files: HashMap<String, HashMap<String, Arc<FileInfo>>>,
    /// "resource@blob" -> analysed version, so a file is parsed once however many worktrees hold it
    pub blobs: HashMap<String, Arc<FileInfo>>,
    pub scanned: HashSet<String>,
    pub scan_ms: BTreeMap<String, u128>,
    // reverse maps, maintained on every put/remove so impact queries never scan the whole index
    /// a file -> who imports it
    importers: Links,
    /// a route -> who calls it, and who serves it
    api_users: Links,
    api_providers: Links,
    /// a name that some file imports and no file has -> those files
    waiting: Links,
    /// repository -> its files that mount routers
    mounting: Links,
    /// a Go package (`package_of`) -> its files
    packages: Links,
    /// a file and the shape of a function -> when it was first seen there (`Index::born`)
    born: HashMap<(String, u64), crate::model::Ms>,
}

/// The languages whose imports name what they take, next to Rust.
const JS_EXT: &[&str] = &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "vue", "svelte"];

/// The start of a link of `Index::type_between`; the file in between follows.
pub const TYPE_BETWEEN: &str = "imports a type through ";

/// The start of a link of `Index::routes_speaking`: the route follows, " of " and the handler's file.
pub const SPEAKS: &str = "speaks a type through ";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Dependent {
    pub resource: String,
    pub via: String,
}

/// `file:shop/src/a.ts`: the repository and the path in it.
pub fn parts_of(res: &str) -> Option<(&str, &str)> {
    res.strip_prefix("file:")?.split_once('/')
}

fn repo_of(res: &str) -> &str {
    parts_of(res).map_or("", |x| x.0)
}

/// The path inside the repository of a `file:` resource.
pub fn path_of(res: &str) -> &str {
    parts_of(res).map_or(res, |x| x.1)
}

/// Of `names` in a module, those a re-export offers, by the name it gives them.
fn handed_on(passes: &BTreeMap<String, String>, names: &BTreeSet<String>) -> Vec<String> {
    let mut out: Vec<String> = passes.iter().filter(|(here, there)| *here != "*" && (*there == "*" || names.contains(*there))).map(|(here, _)| here.clone()).collect();
    if passes.contains_key("*") {
        out.extend(names.iter().filter(|n| *n != "default").cloned());
    }
    out
}

/// The other way: what taking `names` from the file with these re-exports takes from the module.
fn taken_from(passes: &BTreeMap<String, String>, names: &BTreeSet<String>) -> BTreeSet<String> {
    if names.contains("*") {
        return passes.values().cloned().collect();
    }
    let star = passes.contains_key("*");
    names.iter().filter_map(|n| passes.get(n).cloned().or((star && n != "default").then(|| n.clone()))).collect()
}

/// `Index::led_to` on what `Index::declared` found.
fn lead(declared: &[(&str, BTreeSet<String>)], mut names: BTreeSet<String>, back: bool) -> BTreeSet<String> {
    let mut lines: Vec<&(&str, BTreeSet<String>)> = declared.iter().collect();
    loop {
        let before = lines.len();
        lines.retain(|(name, words)| {
            let met = if back { !words.is_disjoint(&names) } else { names.contains(*name) };
            match (met, back) {
                (true, true) => names.extend([name.to_string()]),
                (true, false) => names.extend(words.iter().cloned()),
                _ => {}
            }
            !met
        });
        if lines.len() == before {
            return names;
        }
    }
}

/// What a file offers and by which ways a file may take it (`Index::offer`).
pub struct Offer<'a> {
    names: BTreeSet<&'a str>,
    /// the paths it is imported from: its own, and those of the files that hand it on
    from: HashSet<String>,
    /// of a Go file: its package, and what is declared there
    package: Option<(String, Vec<(&'a str, BTreeSet<String>)>)>,
}

/// Of `names`, those not yet noted for `file`, which are noted now.
fn unseen(seen: &mut HashMap<String, BTreeSet<String>>, file: &str, names: impl IntoIterator<Item = String>) -> BTreeSet<String> {
    let known = seen.entry(file.to_string()).or_default();
    names.into_iter().filter(|n| known.insert(n.clone())).collect()
}

pub fn same_repo(a: &str, b: &str) -> bool {
    repo_of(a) == repo_of(b)
}

/// A key -> the files that name it, each with how many of its versions do (one per worktree): a
/// file disappears only when no worktree's version of it still has the link.
#[derive(Default)]
struct Links(HashMap<String, HashMap<String, u32>>);

impl Links {
    /// The files that name this key.
    fn of(&self, key: &str) -> impl Iterator<Item = &String> {
        self.0.get(key).into_iter().flat_map(|m| m.keys())
    }

    fn count(&mut self, key: String, file: &str, up: bool) {
        let files = self.0.entry(key.clone()).or_default();
        let n = files.entry(file.to_string()).or_insert(0);
        *n = if up { *n + 1 } else { n.saturating_sub(1) };
        if *n == 0 {
            files.remove(file);
        }
        if files.is_empty() {
            self.0.remove(&key);
        }
    }
}

impl Index {
    pub fn get(&self, res: &str, wt: &str) -> Option<&FileInfo> {
        self.files.get(res).and_then(|m| m.get(wt)).map(|a| a.as_ref())
    }

    fn account(&mut self, res: &str, info: &FileInfo, up: bool) {
        let repo = repo_of(res).to_string();
        for i in &info.imports {
            self.importers.count(file_res(&repo, i), res, up);
        }
        for api in &info.api_used {
            self.api_users.count(api.clone(), res, up);
        }
        for api in &info.api_provided {
            self.api_providers.count(api.clone(), res, up);
        }
        for name in &info.missing {
            self.waiting.count(format!("{repo}/{name}"), res, up);
        }
        if info.exports.iter().any(|l| l.starts_with("route MOUNT ")) {
            self.mounting.count(repo.clone(), res, up);
        }
        if let Some(p) = package_of(path_of(res)) {
            self.packages.count(file_res(&repo, &p), res, up);
        }
    }

    /// This version of a file, or the same one that a worktree holds already: `any_version` goes over
    /// each once. (On one machine they are shared from the start; a cloud gets one from each worktree.)
    pub fn one_copy(&self, res: &str, info: FileInfo) -> Arc<FileInfo> {
        let same = |a: &&Arc<FileInfo>| a.hash == info.hash && ***a == info;
        self.files.get(res).into_iter().flat_map(|m| m.values()).find(same).cloned().unwrap_or_else(|| Arc::new(info))
    }

    pub fn put(&mut self, res: String, wt: &str, info: Arc<FileInfo>) -> Option<Arc<FileInfo>> {
        self.account(&res, &info, true);
        let old = self.files.entry(res.clone()).or_default().insert(wt.to_string(), info);
        if let Some(o) = &old {
            self.account(&res, o, false);
            let new = self.files.get(&res).and_then(|m| m.get(wt)).filter(|n| n.hash != o.hash).cloned();
            new.into_iter().for_each(|n| self.note_born(&res, wt, o, &n));
        }
        old
    }

    pub fn remove(&mut self, res: &str, wt: &str) -> Option<Arc<FileInfo>> {
        let old = self.files.get_mut(res).and_then(|m| m.remove(wt));
        if let Some(o) = &old {
            self.account(res, o, false);
        }
        old
    }

    /// The files of a worktree that import something by the name of `res` which was no file.
    pub fn waiting_for(&self, res: &str, wt: &str) -> Vec<String> {
        let name = module_name(path_of(res));
        let by = self.waiting.of(&format!("{}/{name}", repo_of(res)));
        by.filter(|r| self.get(r, wt).is_some_and(|f| f.missing.contains(name))).map(|r| path_of(r).to_string()).collect()
    }

    /// A project has another id now (`renamed.rs`).
    pub fn rename(&mut self, was: &str, now: &str) {
        let old = file_res(was, "");
        let to = |res: &str| res.strip_prefix(&old).map(|rel| file_res(now, rel));
        let had: Vec<(String, String)> = self.files.keys().filter_map(|r| Some((r.clone(), to(r)?))).collect();
        for (res, new) in had {
            for wt in self.files.get(&res).map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
                if let Some(f) = self.remove(&res, &wt) {
                    self.put(new.clone(), &wt, f);
                }
            }
            self.files.remove(&res);
        }
        // (a cloud's keys begin with the machine)
        let renamed = |k: &str| k.find(&old).map(|at| format!("{}{}", &k[..at], to(&k[at..]).unwrap_or_default()));
        self.blobs = std::mem::take(&mut self.blobs).into_iter().map(|(k, f)| (renamed(&k).unwrap_or(k), f)).collect();
    }

    /// The files of a worktree whose imports may lead to another file since `res` came or went there:
    /// those that import it, or a file it stands beside (`user.ts` and `user/index.ts`).
    pub fn led_here(&self, res: &str, wt: &str) -> Vec<String> {
        let path = path_of(res);
        let beside = same_place(path).into_iter().map(|p| file_res(repo_of(res), &p));
        let mut out: Vec<String> = std::iter::once(res.to_string()).chain(beside).flat_map(|r| {
            let of = path_of(&r).to_string();
            self.importers.of(&r).filter(|by| self.get(by, wt).is_some_and(|f| f.imports.contains(&of))).map(|by| path_of(by).to_string()).collect::<Vec<_>>()
        }).collect();
        out.sort();
        out.dedup();
        out
    }

    /// A worktree is gone: what only it held depends on nothing any more.
    pub fn forget(&mut self, wt: &str) {
        let had: Vec<String> = self.files.iter().filter(|(_, m)| m.contains_key(wt)).map(|(r, _)| r.clone()).collect();
        for res in had {
            self.remove(&res, wt);
        }
        self.files.retain(|_, m| !m.is_empty());
        self.blobs.retain(|_, a| Arc::strong_count(a) > 1);
        self.scanned.remove(wt);
        self.scan_ms.remove(wt);
    }

    /// The versions of a file the worktrees hold, each once (most hold the same one).
    fn any_version(&self, res: &str) -> impl Iterator<Item = &FileInfo> {
        let mut seen: Vec<*const FileInfo> = Vec::new();
        let mut new = move |a: &Arc<FileInfo>| !seen.contains(&Arc::as_ptr(a)) && {
            seen.push(Arc::as_ptr(a));
            true
        };
        self.files.get(res).into_iter().flat_map(|m| m.values()).filter(move |a| new(a)).map(|a| a.as_ref())
    }

    /// The other worktrees that hold another version of the file than `wt` does, or one while it has none.
    pub fn other_versions<'a>(&'a self, res: &str, wt: &'a str) -> impl Iterator<Item = &'a str> {
        let copies = self.files.get(res);
        let mine = copies.and_then(|m| m.get(wt));
        let same = move |a: &Arc<FileInfo>| mine.is_some_and(|m| Arc::ptr_eq(a, m) || a.hash == m.hash);
        copies.into_iter().flatten().filter(move |(w, a)| *w != wt && !same(a)).map(|(w, _)| w.as_str())
    }

    /// The names a file offers in any worktree, as far as its surface tells.
    fn defines(&self, res: &str) -> BTreeSet<&str> {
        self.any_version(res).flat_map(|f| f.exports.iter().filter_map(|l| exported_name(l))).collect()
    }

    /// The names of a Go package that `names` lead to by the types in their declarations, or, with
    /// `back`, those that lead to them: `New` gives a `Store`, whose `Get` gives a `User`.
    fn led_to(&self, package: &str, names: BTreeSet<String>, back: bool) -> BTreeSet<String> {
        lead(&self.declared(package, &names), names, back)
    }

    /// What each declaration of a Go package is called, and which names of the package it has in it:
    /// those declared there and `also`.
    fn declared(&self, package: &str, also: &BTreeSet<String>) -> Vec<(&str, BTreeSet<String>)> {
        let files = self.packages.of(package);
        let lines = files.flat_map(|r| self.any_version(r)).flat_map(|f| &f.exports);
        let lines: Vec<(&str, &String)> = lines.filter_map(|l| Some((exported_name(l)?, l))).collect();
        // (also an unexported type: `func New() *store`)
        let known: HashSet<&str> = lines.iter().map(|(n, _)| *n).chain(also.iter().map(|n| n.as_str())).collect();
        lines.iter().map(|(n, l)| (*n, crate::contracts::words(l).filter(|w| known.contains(w)).map(String::from).collect())).collect()
    }

    /// Resources (in any worktree) that depend on `res`: importers, and users of the HTTP routes it serves.
    pub fn dependents(&self, res: &str) -> BTreeSet<Dependent> {
        self.dependents_of_change(res, &[], &[])
    }

    /// Who depends on `res` through what a change of its surface removed and added: whoever
    /// calls a route among those lines (also one that is gone by now), whoever imports the file
    /// when there are other lines, and whoever takes one of its names through a file that hands
    /// it on. Without lines: everyone who depends on it.
    pub fn dependents_of_change(&self, res: &str, removed: &[String], added: &[String]) -> BTreeSet<Dependent> {
        let mut out = BTreeSet::new();
        if let Some(api) = res.strip_prefix("api:") {
            for r in self.api_users.of(api) {
                out.insert(Dependent { resource: r.clone(), via: format!("calls {api}") });
            }
            return out;
        }
        let repo = repo_of(res);
        let lines = || removed.iter().chain(added);
        if self.concerns(res, "imports", lines()) {
            for r in self.importers.of(res) {
                if r != res {
                    out.insert(Dependent { resource: r.clone(), via: "imports".into() });
                }
            }
            let mut names = self.defines(res);
            names.extend(removed.iter().filter_map(|l| exported_name(l)));
            let mut names: BTreeSet<String> = names.into_iter().map(String::from).collect();
            // an importer of a Go package has nothing to do with most of its files: it counts for
            // the names that changed, and what leads to them
            if let Some(p) = package_of(path_of(res)) {
                let changed: BTreeSet<&str> = lines().filter_map(|l| exported_name(l)).collect();
                names.retain(|n| changed.is_empty() || changed.contains(n.as_str()));
                names = self.led_to(&file_res(repo, &p), names, true);
            }
            self.through(res, names, &mut out);
            let types: BTreeSet<String> = removed.iter().filter_map(|l| type_of(l)).map(String::from).collect();
            let types = if types.is_empty() { HashMap::new() } else { self.offered(res, types) };
            let between: BTreeSet<&String> = types.keys().flat_map(|f| self.importers.of(f)).filter(|m| *m != res).collect();
            let linked: BTreeSet<String> = out.iter().map(|d| d.resource.clone()).collect();
            for r in between.into_iter().flat_map(|m| self.importers.of(m)).filter(|r| *r != res && !linked.contains(*r)) {
                out.extend(self.type_between(r, &types).map(|via| Dependent { resource: r.clone(), via }));
            }
        }
        for (api, by) in self.routes_speaking(res, lines()) {
            for r in self.api_users.of(&api).filter(|r| *r != res && repo_of(r) == repo) {
                out.insert(Dependent { resource: r.clone(), via: format!("{SPEAKS}{api} of {by}") });
            }
        }
        let mut routes: BTreeSet<&str> = removed.iter().filter_map(|l| route_path(l)).collect();
        routes.extend(self.any_version(res).flat_map(|f| f.exports.iter().filter_map(|l| route_path(l)).chain(f.api_provided.iter().map(|p| p.as_str()))));
        routes.retain(|p| lines().next().is_none() || lines().any(|l| withheld(l) || route_path(l) == Some(p)));
        // (a type that a route's handler names is as much its API)
        let types: BTreeSet<&str> = lines().filter_map(|l| type_of(l)).collect();
        let speaks = self.any_version(res).filter(|_| !types.is_empty()).flat_map(|f| &f.speaks);
        routes.extend(speaks.filter(|(_, s)| types.iter().any(|t| s.takes.contains(*t) || s.gives.contains(*t))).map(|(p, _)| p.as_str()));
        if routes.is_empty() {
            return out;
        }
        let at = self.mounted_at(res);
        let (mounts, routes): (Vec<&str>, Vec<&str>) = routes.into_iter().partition(|p| mount(p).is_some());
        let paths: HashSet<String> = routes.iter().flat_map(|p| at.iter().map(move |q| join_route(q, p))).collect();
        // (a router further down has routes of its own: any path below it may be one)
        let below = self.api_users.0.keys().filter(|api| mounts.iter().any(|p| self.serves(res, &at, p, api)));
        for api in paths.iter().chain(below) {
            for r in self.api_users.of(api).filter(|r| *r != res && repo_of(r) == repo) {
                out.insert(Dependent { resource: r.clone(), via: format!("calls {api}") });
            }
        }
        out
    }

    /// Whether a change of these lines of the surface of `res` is news for code linked through
    /// `via`: a caller cares for the routes it calls, an importer for the rest.
    pub fn concerns<'a>(&self, res: &str, via: &str, lines: impl IntoIterator<Item = &'a String>) -> bool {
        let mut lines = lines.into_iter().peekable();
        if lines.peek().is_none() {
            return true;
        }
        match via.strip_prefix("calls ").or_else(|| via.strip_prefix("serves ")) {
            // a machine that withholds its API sends fingerprints: any line may be the one
            Some(api) => {
                let at = self.mounted_at(res);
                let types = self.spoken(res, |p| self.serves(res, &at, p, api));
                lines.any(|l| withheld(l) || route_path(l).is_some_and(|p| self.serves(res, &at, p, api)) || type_of(l).is_some_and(|t| types.takes.contains(t) || types.gives.contains(t)))
            }
            None if via.starts_with("imports") => lines.any(|l| route_path(l).is_none()),
            None if via.starts_with(SPEAKS) => lines.any(|l| type_of(l).is_some()),
            // to who works on the file itself, another answer is another body of a function
            None => lines.any(|l| !l.starts_with("answer ")),
        }
    }

    /// How `res` has one of `types` (`offered`) without importing it: by a name it takes from a file
    /// that does, whose declaration names the type (`current(): User`). That says who may have one;
    /// what a change of the type asks of it is for `contracts::of_type_between`.
    fn type_between(&self, res: &str, types: &HashMap<String, BTreeSet<String>>) -> Option<String> {
        let takes = |f: &FileInfo, line: &str| {
            let mut own = f.uses.iter().filter_map(|(p, names)| Some((names, types.get(&file_res(repo_of(res), p))?)));
            own.any(|(names, types)| names.intersection(types).any(|t| crate::contracts::words(line).any(|w| w == t)))
        };
        // (whether the change asks something of it shows in its text alone, which a cloud has of no file:
        // there this was the slowest thing a change of an API did, and told nobody)
        let mut from = self.any_version(res).filter(|f| !f.names.is_empty()).flat_map(|f| &f.uses);
        from.find(|(m, taken)| {
            let by = |l: &&String| exported_name(l).is_some_and(|n| taken.contains(n) || taken.contains("*"));
            self.any_version(&file_res(repo_of(res), m)).any(|f| f.exports.iter().filter(by).any(|l| takes(f, l)))
        }).map(|(m, _)| format!("{TYPE_BETWEEN}{m}"))
    }

    /// Files that take one of `names` of `res` from a file that hands them on (a barrel, an
    /// `__init__.py`, `pub use`), however many such files are in between.
    fn through(&self, res: &str, names: BTreeSet<String>, out: &mut BTreeSet<Dependent>) {
        for (file, names) in self.offered(res, names).iter().filter(|(f, _)| *f != res) {
            let path = path_of(file);
            for r in self.importers.of(file).filter(|r| *r != res) {
                if self.any_version(r).filter_map(|f| f.uses.get(path)).flatten().any(|n| n == "*" || names.contains(n.trim_start_matches(PATCHED))) {
                    out.insert(Dependent { resource: r.clone(), via: format!("imports through {path}") });
                }
            }
        }
    }

    /// Every file that offers one of `names` of `res`, itself first, and under which names.
    fn offered(&self, res: &str, names: BTreeSet<String>) -> HashMap<String, BTreeSet<String>> {
        let mut out = HashMap::from([(res.to_string(), names.clone())]);
        // (who imports a Go package takes from all its files)
        out.extend(package_of(path_of(res)).map(|p| (file_res(repo_of(res), &p), names.clone())));
        let mut todo = vec![(res.to_string(), names)];
        while let Some((file, names)) = todo.pop() {
            for r in self.importers.of(&file).filter(|r| *r != res) {
                let on: Vec<String> = self.any_version(r).filter_map(|f| f.passes.get(path_of(&file))).flat_map(|p| handed_on(p, &names)).collect();
                // (two files may each hand on a part, so one that is known may get more)
                let new = if on.is_empty() { BTreeSet::new() } else { unseen(&mut out, r, on) };
                if !new.is_empty() {
                    todo.push((r.clone(), new));
                }
            }
        }
        out
    }

    /// Where `names` of the file `path` come from: that file and every one it takes them from to
    /// hand them on, with the names they have there. As the worktree `wt` has them, or any does.
    fn sources(&self, repo: &str, path: &str, names: BTreeSet<String>, wt: Option<&str>) -> HashMap<String, BTreeSet<String>> {
        let mut out = HashMap::new();
        let mut todo = vec![(path.to_string(), names)];
        while let Some((path, names)) = todo.pop() {
            let names = unseen(&mut out, &path, names);
            let file = file_res(repo, &path);
            let mut package = self.packages.of(&file).peekable();
            if package.peek().is_some() && !names.is_empty() {
                let names = self.led_to(&file, names, false);
                let has = |r: &&String| names.contains("*") || self.defines(r).iter().any(|n| names.contains(*n));
                todo.extend(package.filter(has).map(|r| (path_of(r).to_string(), names.clone())));
                continue;
            }
            let copies: Vec<&FileInfo> = match wt {
                Some(wt) => self.get(&file, wt).into_iter().collect(),
                None => self.any_version(&file).collect(),
            };
            for (from, passes) in copies.into_iter().flat_map(|f| &f.passes) {
                let taken = taken_from(passes, &names);
                if !taken.is_empty() {
                    todo.push((from.clone(), taken));
                }
            }
        }
        out
    }

    /// Whether `file`, in the worktree `wt`, takes something of `res` from a file that hands it on.
    pub fn takes_through(&self, file: &FileInfo, res: &str, wt: &str) -> bool {
        // (a Go file imports the package, also one that has nothing of what it takes any more)
        package_of(path_of(res)).is_some_and(|p| file.uses.contains_key(&p)) || file.uses.iter().any(|(p, names)| self.sources(repo_of(res), p, names.clone(), Some(wt)).contains_key(path_of(res)))
    }

    /// Whether `res`, as the worktree `wt` has it, still offers what this line of its surface said:
    /// the declaration moved to a file whose names it hands on (`export * from './account'`).
    pub fn hands_on(&self, res: &str, wt: &str, line: &str) -> bool {
        let (Some(f), Some(name)) = (self.get(res, wt), exported_name(line)) else { return false };
        let there = |p: &str| self.get(&file_res(repo_of(res), p), wt).is_some_and(|t| t.exports.contains(line));
        f.passes.iter().any(|(p, passes)| taken_from(passes, &[name.to_string()].into()).contains(name) && there(p))
    }

    /// Whether what this line of the surface of `res` said is where it was for whoever uses it, though
    /// the worktree `wt` has another surface there: `res` hands it on, another file of its Go package has
    /// it, the method of a Rust type is in another file (nobody imports a method), another file serves the route, or the file that took its place (`user.ts`, now
    /// `user/index.ts`) has it.
    pub fn still_there(&self, res: &str, wt: &str, line: &str) -> bool {
        let has = |r: &str, line: &str| r != res && self.get(r, wt).is_some_and(|f| f.exports.contains(line));
        if let Some(path) = route_path(line) {
            return self.served_elsewhere(res, wt, line, path);
        }
        let package = package_of(path_of(res)).map(|p| file_res(repo_of(res), &p));
        // (the other file, as this one, declares the type or imports the file that does)
        let method = || {
            let types = self.any_version(res).flat_map(|f| &f.imports).map(|i| file_res(repo_of(res), i)).chain([res.to_string()]).collect::<BTreeSet<String>>();
            types.iter().any(|t| has(t, line) || self.importers.of(t).any(|r| has(r, line)))
        };
        self.hands_on(res, wt, line)
            || res.ends_with(".rs") && line.starts_with("impl ") && method()
            || package.is_some_and(|p| self.packages.of(&p).any(|r| has(r, line)))
            || self.get(res, wt).is_none() && same_place(path_of(res)).iter().any(|p| has(&file_res(repo_of(res), p), line))
    }

    /// Whether a text that `has` names uses the name `n` of `res`, maybe under the one a file that
    /// hands it on gives it (`export { load as get } from './user'`), or calls the route `n` (`calls`). `n` as
    /// `contracts::names` writes it: `load`, `load(`, `User{`, `impl User`. A name that `file`, the
    /// text's own, imports from elsewhere is not that of `res`, unless the text reaches into something
    /// for it.
    pub fn uses_name(&self, res: &str, file: Option<&FileInfo>, n: &str, has: &dyn Fn(&str) -> bool) -> bool {
        if n.starts_with('/') || n.contains(" /") {
            return file.is_some_and(|f| self.calls(f, res, n));
        }
        let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
        let name = n.trim_start_matches("impl ").trim_end_matches(|c| !word(c));
        let uses = || file.into_iter().flat_map(|f| &f.uses);
        let named = uses().any(|(p, names)| p != path_of(res) && names.contains(name));
        if !named && has(n) {
            return true;
        }
        let offered = self.offered(res, [name.to_string()].into());
        let of = |p: &str| offered.get(&file_res(repo_of(res), p));
        let from_here = uses().any(|(p, names)| names.contains(name) && of(p).is_some_and(|o| o.contains(name)));
        if named && !from_here && has(&format!(".{name}")) || (from_here || !named) && has(n) {
            return true;
        }
        let mut others = uses().filter_map(|(p, names)| Some((names, of(p)?))).flat_map(|(names, o)| o.iter().filter(move |a| *a != name && (names.contains("*") || names.contains(*a))));
        others.any(|a| has(&n.replacen(name, a, 1)))
    }

    /// Whether `file` imports the export `name` of `res`, from there or from a file that hands it on.
    /// None: its imports do not say (all of a module, one passed around as a whole, a language whose
    /// imports name no exports). `=load`: whether it only puts something in its place (`PATCHED`).
    pub fn takes(&self, res: &str, file: &FileInfo, name: &str) -> Option<bool> {
        let rust = res.ends_with(".rs");
        if !rust && !res.ends_with(".py") && !JS_EXT.iter().any(|e| res.rsplit('.').next() == Some(e)) {
            return None;
        }
        let mut offered = self.offered(res, [name.trim_start_matches(PATCHED).to_string()].into());
        if name.starts_with(PATCHED) {
            offered.values_mut().for_each(|names| *names = names.iter().map(|n| format!("{PATCHED}{n}")).collect());
        }
        // (`use super::*` also brings what that file imported for itself)
        let has_it = |p: &str| rust && self.any_version(&file_res(repo_of(res), p)).any(|f| f.uses.get(path_of(res)).is_some_and(|u| u.contains(name) || u.contains("*")));
        let mut said = false;
        for (p, names) in &file.uses {
            let there = offered.get(&file_res(repo_of(res), p));
            // (`export { load } from './user'` takes it too)
            let on = file.passes.get(p).into_iter().flat_map(|passes| passes.values());
            if there.is_some_and(|there| names.iter().chain(on).any(|n| there.contains(n))) {
                return Some(true);
            }
            if names.contains("*") && (there.is_some() || has_it(p)) || there.is_some() && names.is_empty() && !rust {
                return None;
            }
            said |= there.is_some();
        }
        said.then_some(false)
    }

    /// The lines that say what the export `name` of `res` is now, in the worktree `wt`, for `file`, which takes it
    /// from another file that handed it on and has it from elsewhere now. None: it takes it from `res`, or it is
    /// nowhere.
    pub fn from_elsewhere(&self, res: &str, file: &FileInfo, name: &str, wt: &str) -> Option<Vec<String>> {
        let repo = repo_of(res);
        let offered = self.offered(res, [name.to_string()].into());
        let mut out = Vec::new();
        for (p, names) in &file.uses {
            if !offered.get(&file_res(repo, p)).is_some_and(|there| names.iter().any(|n| there.contains(n))) {
                continue;
            }
            let from = self.sources(repo, p, [name.to_string()].into(), Some(wt));
            let mut lines = from.iter().filter(|(f, _)| *f != path_of(res)).filter_map(|(f, names)| Some((self.get(&file_res(repo, f), wt)?, names))).flat_map(|(f, names)| f.exports.iter().filter(move |l| exported_name(l) == Some(name) && names.contains(name))).peekable();
            if p == path_of(res) || lines.peek().is_none() {
                return None;
            }
            out.extend(lines.cloned());
        }
        (!out.is_empty()).then_some(out)
    }

    /// `takes` for a change of `res` in the worktree `wt`, of which `STAR` may be a name: what came with an
    /// `export * from` that is gone.
    pub fn takes_in(&self, res: &str, file: &FileInfo, name: &str, wt: Option<&str>) -> Option<bool> {
        if name == crate::contracts::STAR { self.misses(res, file, wt?) } else { self.takes(res, file, name) }
    }

    /// Whether `file` takes a name from `res`, or from a file that hands it on, that nobody offers there any
    /// more in the worktree `wt`: it came through an `export * from` that is gone. None: it takes any name.
    fn misses(&self, res: &str, file: &FileInfo, wt: &str) -> Option<bool> {
        let repo = repo_of(res);
        let gone = |p: &String, n: &String| {
            let from = self.sources(repo, p, [n.clone()].into(), Some(wt));
            from.contains_key(path_of(res)) && !from.iter().any(|(p, names)| self.get(&file_res(repo, p), wt).is_some_and(|f| f.exports.iter().filter_map(|l| exported_name(l)).any(|n| names.contains(n))))
        };
        let mut taken = file.uses.iter().flat_map(|(p, names)| names.iter().filter(|n| !n.starts_with(PATCHED)).map(move |n| (p, n)));
        if taken.clone().any(|(p, n)| n == "*" && p == path_of(res)) {
            return None;
        }
        Some(taken.any(|(p, n)| n != "*" && gone(p, n)))
    }

    /// The fronts of packages (`__init__.py`, `index.ts`, `mod.rs`) that import `res`: what they offer
    /// themselves may rest on it.
    pub fn fronts(&self, res: &str) -> Vec<&String> {
        let is_front = |f: &&String| f.rsplit('/').next().and_then(|n| n.split('.').next()).is_some_and(|n| ["__init__", "index", "mod", "lib"].contains(&n));
        self.importers.of(res).filter(|f| *f != res).filter(is_front).collect()
    }

    /// Whether this version of a file takes the front itself, or something of its own, and not only what is
    /// had through it: a module of the package, a name it hands on. (Its surface does not say which are its
    /// own: `__all__` may leave them out.) No link by itself: a front imports most of its package.
    pub fn takes_front(&self, file: &FileInfo, front: &str) -> bool {
        let (folder, name) = front.rsplit_once('/').unwrap_or(("", front));
        let ext = name.split_once('.').map_or("", |x| x.1);
        let module = |n: &String| [format!("{folder}/{n}.{ext}"), format!("{folder}/{n}/{name}")].iter().any(|f| self.files.contains_key(f));
        let handed_on = |n: &String| self.any_version(front).any(|f| f.passes.values().any(|p| p.contains_key(n)));
        file.uses.get(path_of(front)).is_some_and(|names| names.iter().any(|n| n == "*" || !module(n) && !handed_on(n)))
    }

    /// The files that import it.
    pub fn importers(&self, res: &str) -> impl Iterator<Item = &String> {
        self.importers.of(res)
    }

    /// What `taken` has to know of `res`, once for all the files it is asked of.
    pub fn offer(&self, res: &str) -> Offer<'_> {
        let names = self.defines(res);
        let from = self.offered(res, names.iter().map(|n| n.to_string()).collect());
        let package = package_of(path_of(res)).map(|p| (p.clone(), self.declared(&file_res(repo_of(res), &p), &BTreeSet::new())));
        Offer { names, from: from.into_keys().map(|f| path_of(&f).to_string()).collect(), package }
    }

    /// The names of `res` that this version of a file takes from it, also through a file that hands them
    /// on. Of one that takes the whole module, those in its text, if that is known.
    pub fn taken(&self, res: &str, offer: &Offer, file: &FileInfo) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for (p, names) in file.uses.iter().filter(|(p, _)| offer.from.contains(*p)) {
            let taken = match &offer.package {
                Some((package, declared)) if package == p => Some(lead(declared, names.clone(), false)),
                _ => self.sources(repo_of(res), p, names.clone(), None).remove(path_of(res)),
            };
            if let Some(taken) = taken {
                let all = taken.contains("*") && !file.names.is_empty();
                out.extend(offer.names.iter().filter(|n| taken.contains(**n) || all && file.has(n)).map(|n| n.to_string()));
            }
        }
        out
    }

    /// What `res` depends on (union over worktrees).
    pub fn dependencies(&self, res: &str) -> BTreeSet<Dependent> {
        let mut out = BTreeSet::new();
        if !res.starts_with("file:") {
            return out;
        }
        let repo = repo_of(res);
        for f in self.any_version(res) {
            for i in f.imports.iter().filter(|i| !i.ends_with('/')) {
                out.insert(Dependent { resource: file_res(repo, i), via: "imports".into() });
            }
            // the files that define the names taken from a file that hands them on
            for (i, names) in &f.uses {
                for (path, taken) in self.sources(repo, i, names.clone(), None) {
                    let there = file_res(repo, &path);
                    if path != *i && there != res && (taken.contains("*") || self.defines(&there).iter().any(|n| taken.contains(*n))) {
                        out.insert(Dependent { resource: there, via: format!("imports through {i}") });
                    }
                }
            }
            let mounted: BTreeSet<String> = if f.api_used.is_empty() { BTreeSet::new() } else { self.mounts(res).into_iter().flat_map(|(_, m)| self.router_files(res, m)).collect() };
            let mounted: Vec<(&String, BTreeSet<String>)> = mounted.iter().map(|r| (r, self.mounted_at(r))).collect();
            for api in &f.api_used {
                let mut providers: BTreeSet<&String> = self.api_providers.of(api).filter(|r| repo_of(r) == repo).collect();
                providers.extend(mounted.iter().filter(|(r, at)| self.any_version(r).any(|v| v.api_provided.iter().any(|p| self.serves(r, at, p, api)))).map(|(r, _)| *r));
                if providers.is_empty() {
                    out.insert(Dependent { resource: api_res(api), via: "calls".into() });
                }
                for p in providers {
                    out.insert(Dependent { resource: p.clone(), via: format!("calls {api}") });
                }
            }
        }
        out
    }

    /// What the files that `res` takes names from take names from, through whoever hands them on:
    /// where a type may come from that `res` has and does not import. (Asked once for a file, and then
    /// of every change there is: looking for each of them took most of a step.)
    pub fn two_away(&self, res: &str) -> BTreeSet<&str> {
        let version = |p: &str| self.files.get(&file_res(repo_of(res), p)).into_iter().flat_map(|m| m.values());
        let between: BTreeSet<&str> = self.any_version(res).flat_map(|f| f.uses.keys()).map(String::as_str).collect();
        let mut out = BTreeSet::new();
        let mut todo: Vec<&str> = between.into_iter().flat_map(version).flat_map(|f| f.uses.keys()).map(String::as_str).collect();
        while let Some(p) = todo.pop() {
            if out.insert(p) {
                todo.extend(version(p).flat_map(|f| f.passes.keys()).map(String::as_str));
            }
        }
        out
    }

    /// How `res` used something that this change of the file `changed` took away and that the index
    /// has no link for: a route it calls or a name of a Go package, which nobody offers any more, or
    /// a type it has from a file in between. `far`: `two_away(res)`.
    pub fn used_removed(&self, res: &str, far: &BTreeSet<&str>, changed: &str, removed: &[String]) -> Option<String> {
        if let Some(p) = package_of(path_of(changed)) {
            let took = |n: &str| self.any_version(res).any(|f| f.uses.get(&p).is_some_and(|u| u.contains(n)));
            if res != changed && removed.iter().filter_map(|l| exported_name(l)).any(took) {
                return Some(format!("imports through {p}"));
            }
        }
        let near = far.contains(path_of(changed)) || package_of(path_of(changed)).is_some_and(|p| far.contains(p.as_str()));
        let types: BTreeSet<String> = removed.iter().filter(|_| near).filter_map(|l| type_of(l)).map(String::from).collect();
        let direct = || self.any_version(res).any(|f| f.imports.contains(path_of(changed)));
        if let Some(via) = (!types.is_empty() && same_repo(res, changed) && !direct()).then(|| self.type_between(res, &self.offered(changed, types))).flatten() {
            return Some(via);
        }
        let mut routes = removed.iter().filter_map(|l| route_path(l)).peekable();
        routes.peek()?;
        let at = self.mounted_at(changed);
        let called: BTreeSet<&String> = self.any_version(res).flat_map(|f| &f.api_used).collect();
        routes.find_map(|p| called.iter().find(|api| self.serves(changed, &at, p, api))).map(|api| format!("calls {api}"))
    }

    /// Dependency edges among a set of interesting resources (for the graph view).
    pub fn edges_among(&self, focus: &BTreeSet<String>) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        for r in focus {
            for d in self.dependencies(r) {
                out.push((r.clone(), d.via.clone(), d.resource.clone()));
            }
            for d in self.dependents(r) {
                out.push((d.resource.clone(), d.via.clone(), r.clone()));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    pub fn file_count(&self) -> usize {
        self.files.values().map(|m| m.len()).sum()
    }

    /// Distinct analysed versions actually held in memory.
    pub fn unique_count(&self) -> usize {
        let mut seen = HashSet::new();
        for m in self.files.values() {
            for a in m.values() {
                seen.insert(Arc::as_ptr(a) as usize);
            }
        }
        seen.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::analyze_path;
    use crate::imports::tests::temp_repo;

    /// An index of `files` in one worktree.
    fn index_of(name: &str, files: &[(&str, &str)]) -> Index {
        let root = temp_repo(name, files);
        let mut idx = Index::default();
        for (rel, _) in files {
            idx.put(file_res("shop", rel), "/w", Arc::new(analyze_path(&root, rel).unwrap()));
        }
        idx
    }

    fn links(d: BTreeSet<Dependent>) -> Vec<String> {
        d.into_iter().map(|d| format!("{} {}", d.via, d.resource.trim_start_matches("file:shop/"))).collect()
    }

    #[test]
    fn a_change_reaches_whoever_takes_the_name_through_a_barrel() {
        let idx = index_of(
            "barrel",
            &[
                ("lib/user.ts", "export function load(id: string) {}\nexport interface User { id: string }\n"),
                ("lib/order.ts", "export const order = 1;\n"),
                ("lib/index.ts", "export * from './user';\nexport { order as buy } from './order';\nexport * from './index2';\n"),
                // a circle of barrels
                ("lib/index2.ts", "export * from './index';\n"),
                ("index.ts", "import { load as l } from './lib';\nexport { l as loadUser };\n"),
                ("a.ts", "import { load } from './lib';\n"),
                ("b.ts", "import { buy } from './lib';\n"),
                ("c.ts", "import * as lib from './lib';\nlib.load('1');\n"),
                ("d.ts", "import { loadUser } from './index';\n"),
                ("e.ts", "import type { Gone } from './lib';\n"),
            ],
        );
        assert_eq!(links(idx.dependents("file:shop/lib/user.ts")), ["imports through lib/index.ts a.ts", "imports through lib/index.ts c.ts", "imports through index.ts d.ts", "imports through lib/index.ts index.ts", "imports lib/index.ts"]);
        assert_eq!(links(idx.dependents("file:shop/lib/order.ts")), ["imports through lib/index.ts b.ts", "imports lib/index.ts"]);
        // the name went away with the change itself
        let gone = ["export type Gone = string".to_string()];
        assert!(links(idx.dependents_of_change("file:shop/lib/user.ts", &gone, &[])).contains(&"imports through lib/index.ts e.ts".into()));
        // and the other way round, for whoever comes to the file later
        assert_eq!(links(idx.dependencies("file:shop/a.ts")), ["imports lib/index.ts", "imports through lib/index.ts lib/user.ts"]);
        assert_eq!(links(idx.dependencies("file:shop/d.ts")), ["imports index.ts", "imports through index.ts lib/user.ts"]);
    }

    #[test]
    fn a_route_is_served_where_its_router_is_mounted() {
        let files = [
            ("server/app.ts", "import express from 'express';\nimport { v1 } from './v1';\nimport { auth } from './auth';\nconst app = express();\napp.use('/api', auth, v1);\nconst own = express.Router();\nown.get('/', h);\napp.use('/own', own);\n"),
            ("server/auth.ts", "export function auth(req, res, next) {}\n"),
            ("server/v1/index.ts", "import { Router } from 'express';\nimport users from './users';\nimport { cartsRouter } from './carts';\nexport const v1 = Router();\nv1.use('/users', users);\nv1.use('/orders', require('./orders'));\nv1.use('/carts', cartsRouter(db));\n"),
            ("server/v1/carts.ts", "import { Router } from 'express';\nexport function cartsRouter(db) {\n  const router = Router();\n  router.get('/:id', h);\n  return router;\n}\n"),
            ("web/cart.ts", "fetch(`/api/carts/${id}`);\n"),
            ("server/v1/users.ts", "import { Router } from 'express';\nconst router = Router();\nrouter.get('/', h);\nrouter.get('/:id', h);\nexport default router;\n"),
            ("server/v1/orders.js", "const router = require('express').Router();\nrouter.get('/:id', h);\nmodule.exports = router;\n"),
            ("web/http.ts", "import axios from 'axios';\nexport const http = axios.create({ baseURL: process.env.API || 'http://localhost/api' });\n"),
            ("web/list.ts", "import { http } from './http';\nhttp.get('/users');\n"),
            ("web/one.ts", "fetch(`/api/users/${id}`);\n"),
            ("web/order.ts", "fetch(`/api/orders/${id}`);\n"),
            ("web/own.ts", "fetch('/own');\n"),
        ];
        let idx = index_of("mounts", &files);
        let of = |rel: &str, line: &str| links(idx.dependents_of_change(&format!("file:shop/{rel}"), &[line.to_string()], &[]));
        assert_eq!(of("server/v1/users.ts", "route GET /"), ["calls /api/users web/list.ts"]);
        assert_eq!(of("server/v1/users.ts", "route GET /*"), ["calls /api/users/* web/one.ts"]);
        assert_eq!(of("server/v1/orders.js", "route GET /*"), ["calls /api/orders/* web/order.ts"]);
        assert_eq!(of("server/v1/carts.ts", "route GET /*"), ["calls /api/carts/* web/cart.ts"], "a function makes the router");
        assert_eq!(of("server/v1/index.ts", "route MOUNT /users/** = default from server/v1/users.ts"), ["calls /api/users web/list.ts", "calls /api/users/* web/one.ts"]);
        assert_eq!(of("server/app.ts", "route MOUNT /api/** = v1 from server/v1/index.ts").len(), 4);
        assert_eq!(of("server/app.ts", "route MOUNT /api/** = auth from server/auth.ts"), Vec::<String>::new());
        assert_eq!(of("server/app.ts", "route MOUNT /own/** = own from server/app.ts"), ["calls /own web/own.ts"]);
        assert_eq!(links(idx.dependencies("file:shop/web/one.ts")), ["calls /api/users/* server/v1/users.ts"]);
        assert_eq!(idx.used_removed("file:shop/web/one.ts", &idx.two_away("file:shop/web/one.ts"), "file:shop/server/v1/users.ts", &["route GET /*".into()]), Some("calls /api/users/*".into()));
    }

    #[test]
    fn a_go_package_is_all_its_files() {
        let files = [
            ("go.work", "go 1.22\n\nuse (\n\t./api\n\t./lib/v2\n)\n"),
            ("api/go.mod", "module example.com/api\n\ngo 1.22\n"),
            ("lib/v2/go.mod", "module example.com/lib/v2\n"),
            ("lib/v2/lib.go", "package lib\n\nfunc Log(s string) {}\n"),
            ("api/store/store.go", "package store\n\nfunc New() *Store { return open() }\n\nfunc (s *Store) Get(id string) User { return User{} }\n"),
            ("api/store/types.go", "package store\n\ntype Store struct{}\n\ntype User struct {\n\tName string\n}\n"),
            ("api/store/size.go", "package store\n\nfunc Size() int { return 0 }\n"),
            ("api/store/size_test.go", "package store\n\nfunc TestSize(t *testing.T) { Size() }\n"),
            ("api/main.go", "package main\n\nimport (\n\t\"fmt\"\n\tdb \"example.com/api/store\"\n\t\"example.com/lib/v2\"\n)\n\nfunc main() { fmt.Println(db.New().Get(\"1\").Name); lib.Log(\"x\") }\n"),
            ("api/pool/pool.go", "package pool\n\ntype pool struct{}\n\nfunc New() *pool { return nil }\n\nfunc Size() int { return 0 }\n\nfunc (p *pool) Take(id string) int { return 0 }\n"),
            ("api/take.go", "package main\n\nimport \"example.com/api/pool\"\n\nvar t = pool.New().Take(\"1\")\n"),
            ("api/count.go", "package main\n\nimport \"example.com/api/pool\"\n\nvar s = pool.Size()\n"),
            ("api/dots.go", "package main\n\nimport . \"example.com/api/store\"\n\nvar n = Size()\n"),
        ];
        let idx = index_of("go", &files);
        let on = |rel: &str| links(idx.dependencies(&format!("file:shop/{rel}")));
        assert_eq!(on("api/main.go"), ["imports through api/store/ api/store/store.go", "imports through api/store/ api/store/types.go", "imports through lib/v2/ lib/v2/lib.go"]);
        assert_eq!(on("api/dots.go").len(), 3, "a dot import may take anything");
        assert_eq!(on("api/store/store.go"), ["imports through api/store/ api/store/types.go"]);
        assert_eq!(on("api/store/size_test.go"), ["imports through api/store/ api/store/size.go"]);
        let of = |rel: &str, line: &str| links(idx.dependents_of_change(&format!("file:shop/{rel}"), &[line.to_string()], &[]));
        assert_eq!(of("api/store/types.go", "type User struct.Name string"), ["imports through api/store/ api/dots.go", "imports through api/store/ api/main.go", "imports through api/store/ api/store/store.go"]);
        assert_eq!(of("api/store/size.go", "func Size() int"), ["imports through api/store/ api/dots.go", "imports through api/store/ api/store/size_test.go"]);
        assert_eq!(of("api/pool/pool.go", "func (p *pool) Take(id string) int"), ["imports through api/pool/ api/take.go"], "by a type that is not exported");
        assert_eq!(idx.used_removed("file:shop/api/main.go", &idx.two_away("file:shop/api/main.go"), "file:shop/api/store/store.go", &["func New() *Store".into()]), Some("imports through api/store/".into()));
    }

    /// Two barrels that each hand on a part of one file, behind a third.
    #[test]
    fn each_name_is_followed_through_every_file_that_hands_it_on() {
        let files = [
            ("res.ts", "export function load(a) {}\nexport function save(a) {}\n"),
            ("a.ts", "export { load } from './res';\n"),
            ("b.ts", "export { save as store } from './res';\n"),
            ("index.ts", "export * from './a';\nexport * from './b';\n"),
            ("top.ts", "export * from './index';\n"),
            ("x.ts", "import { load } from './top';\nload(1);\n"),
            ("y.ts", "import { store } from './top';\nstore(1);\n"),
            ("z.ts", "import { save } from './other';\nimport { load } from './top';\nsave(1);\n"),
            ("other.ts", "export function save() {}\n"),
        ];
        let idx = index_of("parts", &files);
        assert_eq!(links(idx.dependents("file:shop/res.ts")), ["imports a.ts", "imports b.ts", "imports through top.ts x.ts", "imports through top.ts y.ts", "imports through top.ts z.ts"]);
        for f in ["x.ts", "y.ts"] {
            assert!(links(idx.dependencies(&format!("file:shop/{f}"))).contains(&"imports through top.ts res.ts".into()), "{f}");
        }
        let uses = |rel: &str, n: &str| {
            let f = idx.get(&format!("file:shop/{rel}"), "/w").unwrap();
            idx.uses_name("file:shop/res.ts", Some(f), n, &|n| f.has(n))
        };
        assert!(uses("x.ts", "load(") && !uses("x.ts", "save("));
        assert!(uses("y.ts", "save(") && !uses("y.ts", "load("));
        assert!(!uses("z.ts", "save("), "it is the one of other.ts");
    }

    /// A word is no export of a file: whoever names one has imported it.
    #[test]
    fn an_export_is_used_by_who_imports_it() {
        let files = [
            ("src/main.rs", "mod git;\nmod look;\nmod store;\nmod all;\nmod inner;\n"),
            ("src/git.rs", "pub fn held() {}\npub fn root() {}\n"),
            ("src/look.rs", "pub fn held() {}\n"),
            ("src/store.rs", "use crate::git::root;\nfn f() { crate::look::held(); root() }\n"),
            ("src/all.rs", "use crate::git::*;\nfn f() { held() }\n"),
            ("src/inner.rs", "use super::store::*;\nuse crate::git;\nfn f() { git::held() }\n"),
        ];
        let idx = index_of("takes", &files);
        let takes = |rel: &str, n: &str| idx.takes("file:shop/src/git.rs", idx.get(&format!("file:shop/{rel}"), "/w").unwrap(), n);
        assert_eq!((takes("src/store.rs", "held"), takes("src/store.rs", "root")), (Some(false), Some(true)), "that `held` is the one of look.rs");
        assert_eq!(takes("src/all.rs", "held"), None);
        assert_eq!((takes("src/inner.rs", "held"), takes("src/inner.rs", "root")), (Some(true), None), "a glob may bring what store.rs imports");
        assert_eq!(takes("src/look.rs", "held"), None, "it does not import the file");
        let idx = index_of("takes-ts", &[("user.ts", "export function load() {}\nexport function split() {}\n"), ("lib.ts", "export { load as get } from './user';\nexport { split } from './user';\n"), ("a.ts", "import { split } from './lib';\nget(split());\n"), ("b.ts", "import * as user from './user';\nrun(user);\n"), ("c.ts", "import { split } from './user';\nexport { load } from './user';\nsplit();\n")]);
        let takes = |rel: &str, n: &str| idx.takes("file:shop/user.ts", idx.get(&format!("file:shop/{rel}"), "/w").unwrap(), n);
        assert_eq!((takes("a.ts", "load"), takes("a.ts", "split"), takes("b.ts", "load")), (Some(false), Some(true), None));
        assert_eq!(takes("c.ts", "load"), Some(true), "it hands `load` on, and imports something else for itself");
    }

    #[test]
    fn a_name_passes_through_init_py_and_pub_use() {
        let idx = index_of("init", &[("app/__init__.py", "from .models import load as load_user\nfrom . import jobs\n"), ("app/models.py", "def load(id): pass\n"), ("app/jobs.py", "def run(): pass\n"), ("a.py", "import app\napp.load_user(1)\n"), ("b.py", "from app import other\n")]);
        assert_eq!(links(idx.dependents("file:shop/app/models.py")), ["imports through app/__init__.py a.py", "imports app/__init__.py"]);
        // a name that goes from the package is a change of the package
        assert!(idx.get("file:shop/app/__init__.py", "/w").unwrap().exports.iter().eq(["jobs", "load_user"]));
        // from any module that imported the name, and to nobody who takes another one from it
        let idx = index_of("plain", &[("m.py", "def load(id): pass\n"), ("n.py", "from m import load\ndef own(): pass\n"), ("a.py", "from n import load\n"), ("b.py", "from n import own\n")]);
        assert_eq!(links(idx.dependents("file:shop/m.py")), ["imports through n.py a.py", "imports n.py"]);
        let idx = index_of("pubuse", &[("src/main.rs", "mod model;\nmod page;"), ("src/model/mod.rs", "mod user;\npub use user::load;\n"), ("src/model/user.rs", "pub fn load() {}\npub fn drop_it() {}"), ("src/page.rs", "use crate::model::load;")]);
        assert_eq!(links(idx.dependents("file:shop/src/model/user.rs")), ["imports src/model/mod.rs", "imports through src/model/mod.rs src/page.rs"]);
    }

    #[test]
    fn a_route_change_is_news_for_its_callers_only() {
        let idx = index_of("routes", &[("app.ts", "app.get('/api/users/:id', h);\napp.get('/api/orders', h);\nexport default app;\n"), ("main.ts", "import app from './app';\n"), ("user.ts", "fetch(`/api/users/${id}`);\n"), ("order.ts", "fetch('/api/orders');\n"), ("login.ts", "fetch('/api/login');\n")]);
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let hit = |removed: &[&str], added: &[&str]| links(idx.dependents_of_change("file:shop/app.ts", &lines(removed), &lines(added)));
        assert_eq!(hit(&["route GET /api/orders"], &["route POST /api/orders"]), ["calls /api/orders order.ts"]);
        // gone from every copy of the file: the callers are still known
        assert_eq!(hit(&["route POST /api/login"], &[]), ["calls /api/login login.ts"]);
        assert_eq!(idx.used_removed("file:shop/login.ts", &idx.two_away("file:shop/login.ts"), "file:shop/server.ts", &lines(&["route POST /api/login"])).as_deref(), Some("calls /api/login"));
        assert_eq!(hit(&["export const PORT"], &[]), ["imports main.ts"]);
        assert_eq!(links(idx.dependents("file:shop/app.ts")), ["imports main.ts", "calls /api/orders order.ts", "calls /api/users/* user.ts"]);
    }
}
