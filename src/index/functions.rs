//! Who uses a function: which files take it, in the very worktree where it is, and which of their
//! functions name it. (What the prints of a function are: `syntax/functions.rs`.)

use super::{file_res, path_of, repo_of, Index};
use crate::analyze::FileInfo;
use crate::contracts::PATCHED;
use crate::imports::package_of;
use crate::syntax::functions::{last_name, name_hash, Func};
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

/// A version of a file and the worktrees that hold it.
pub struct Version {
    pub res: String,
    pub file: Arc<FileInfo>,
    pub places: Vec<String>,
}

impl FileInfo {
    /// Its functions; None: not known here, or known by prints of another scheme.
    pub fn functions(&self) -> Option<&[Func]> {
        self.functions.as_ref().filter(|f| f.readable()).map(|f| &*f.all)
    }

    pub fn function(&self, name: &str) -> Option<&Func> {
        self.functions()?.iter().find(|f| f.name == name)
    }
}

impl Index {
    /// The files of a repository that some worktree has.
    pub fn files_of(&self, repo: &str) -> Vec<String> {
        let prefix = file_res(repo, "");
        self.files.keys().filter(|r| r.starts_with(&prefix)).cloned().collect()
    }

    /// The files of a repository that the worktree `wt` has.
    pub fn held_by<'a>(&'a self, repo: &str, wt: &'a str) -> impl Iterator<Item = (&'a String, &'a FileInfo)> + 'a {
        let prefix = file_res(repo, "");
        self.files.iter().filter(move |(r, _)| r.starts_with(&prefix)).filter_map(move |(r, by)| Some((r, &**by.get(wt)?)))
    }

    /// The versions of a file that the worktrees hold, each once, with their functions if anybody knows
    /// them (`known`).
    pub fn versions(&self, res: &str) -> Vec<Version> {
        let mut out: Vec<Version> = Vec::new();
        for (wt, f) in self.files.get(res).into_iter().flatten() {
            let elsewhere = || self.files[res].values().find(|o| o.hash == f.hash && o.functions().is_some());
            let f = if f.functions().is_none() { elsewhere().unwrap_or(f) } else { f };
            match out.iter_mut().find(|v| Arc::ptr_eq(&v.file, f)) {
                Some(v) => v.places.push(wt.clone()),
                None => out.push(Version { res: res.to_string(), file: f.clone(), places: vec![wt.clone()] }),
            }
        }
        out
    }

    /// This version of a file with its functions: a machine whose State is older says nothing of them, but
    /// the same text elsewhere does.
    pub fn known<'a>(&'a self, res: &str, file: &'a FileInfo) -> &'a FileInfo {
        if file.functions().is_some() {
            return file;
        }
        self.any_version(res).find(|f| f.hash == file.hash && f.functions().is_some()).unwrap_or(file)
    }

    /// The versions of a file, without who holds them.
    pub fn each_version<'a>(&'a self, res: &str) -> impl Iterator<Item = &'a FileInfo> + 'a {
        self.any_version(res)
    }

    /// What decides which functions of others a version of a file uses in the worktree `wt`: the versions of
    /// the files that it imports there. None: one of these hands on what others have, and it is not so easy.
    pub fn around(&self, res: &str, file: &FileInfo, wt: &str) -> Option<Vec<*const FileInfo>> {
        let repo = repo_of(res);
        let mut out = Vec::with_capacity(file.uses.len());
        for p in file.uses.keys() {
            if p.ends_with('/') {
                return None;
            }
            let there = self.get(&file_res(repo, p), wt);
            if there.is_some_and(|f| !f.passes.is_empty()) {
                return None;
            }
            out.push(there.map_or(std::ptr::null(), |f| f as *const FileInfo));
        }
        Some(out)
    }

    /// When this form of a function was first seen in this file, if that was since State runs: another
    /// form of it was there before.
    pub fn born(&self, res: &str, shape: u64) -> Option<crate::model::Ms> {
        self.born.get(&(res.to_string(), shape)).copied()
    }

    /// A file has another version: the forms of functions in it that no worktree had.
    pub(super) fn note_born(&mut self, res: &str, wt: &str, old: &FileInfo, new: &FileInfo) {
        let (Some(was), Some(is)) = (old.functions(), new.functions()) else { return };
        // (sets: a generated file has thousands of functions, and whoever writes the index waits for this)
        let was: HashSet<u64> = was.iter().map(|f| f.shape).collect();
        let mut new: HashSet<u64> = is.iter().map(|f| f.shape).filter(|s| !was.contains(s)).collect();
        // (most worktrees hold the same version: each is looked at once)
        let mut seen: HashSet<*const FileInfo> = HashSet::new();
        for (_, f) in self.files.get(res).into_iter().flatten().filter(|(w, _)| *w != wt) {
            if new.is_empty() {
                return;
            }
            if seen.insert(Arc::as_ptr(f)) {
                for f in f.functions().unwrap_or_default() {
                    new.remove(&f.shape);
                }
            }
        }
        for shape in new {
            if self.born.len() > 50_000 {
                self.born.clear();
            }
            self.born.entry((res.to_string(), shape)).or_insert_with(crate::model::now_ms);
        }
    }

    /// The files that may use something of `res`: those that import it or a file that hands it on, those of
    /// its Go package, and itself.
    pub fn may_use(&self, res: &str) -> BTreeSet<String> {
        let mut out: BTreeSet<String> = self.dependents(res).into_iter().filter(|d| d.via.starts_with("imports")).map(|d| d.resource).collect();
        out.insert(res.to_string());
        if let Some(p) = package_of(path_of(res)) {
            let p = file_res(repo_of(res), &p);
            out.extend(self.packages.of(&p).cloned());
            out.extend(self.importers.of(&p).cloned());
        }
        out
    }

    /// The files that this version of `res` takes something from in the worktree `wt`, through whoever hands it
    /// on, with the names it takes there (`*`: any).
    pub fn takes_from(&self, res: &str, file: &FileInfo, wt: &str) -> Vec<(String, BTreeSet<String>)> {
        let repo = repo_of(res);
        let mut out = Vec::new();
        for (p, names) in &file.uses {
            if p.ends_with('/') {
                // (a Go package: any of its files)
                let of: Vec<&String> = self.packages.of(&file_res(repo, p)).collect();
                out.extend(of.into_iter().map(|r| (r.clone(), names.clone())));
                continue;
            }
            let names: BTreeSet<String> = names.iter().map(|n| n.trim_start_matches(PATCHED).to_string()).collect();
            out.extend(self.sources(repo, p, names, Some(wt)).into_iter().map(|(p, names)| (file_res(repo, &p), names)));
        }
        out
    }

    /// The functions of `file` (a version of `res`) that use the function `of`, which `there` (a version
    /// of `at`) has; none when only the file as a whole does. None: it does not use it. `taken`: the names that
    /// it takes from `at` (nothing: `at` is itself, or of its Go package).
    pub fn users(res: &str, file: &FileInfo, at: &str, there: &FileInfo, of: &Func, taken: Option<&BTreeSet<String>>) -> Option<Vec<String>> {
        let (plain, member) = (name_hash(of.last_name()), name_hash(&format!(".{}", of.last_name())));
        let method = of.name.contains('.');
        let inner = |f: &Func| res == at && (f.name == of.name || f.name.starts_with(&format!("{}.", of.name)));
        // (what holds the function itself: the class, or the function it is made in)
        let holds = |f: &Func| res == at && of.name.starts_with(&format!("{}.", f.name)) && !f.names(plain) && !f.names(member);
        let naming = |hashes: &[u32]| -> Vec<String> {
            let all = file.functions().unwrap_or_default().iter();
            all.filter(|f| !inner(f) && !holds(f) && hashes.iter().any(|h| f.names(*h))).map(|f| f.name.clone()).collect()
        };
        let some = |v: Vec<String>| (!v.is_empty()).then_some(v);
        let Some(taken) = taken else {
            // (one made inside another function is called by its bare name)
            return some(naming(&[plain, if method { member } else { plain }]));
        };
        let top = of.name.split('.').next().unwrap_or("");
        let default = || taken.contains("default") && there.exports.iter().any(|l| l.starts_with("export default") && l.contains(top)) || of.name == "default" && taken.contains("default");
        let any = taken.contains("*");
        // a Go package is taken from by what is called on it
        let go = at.ends_with(".go");
        if method {
            return if go || any || taken.contains(top) || default() { some(naming(&[member])) } else { None };
        }
        if taken.contains(last_name(&of.name)) || default() {
            return Some(naming(&[plain, member]));
        }
        if any { some(naming(&[plain, member])) } else { None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::analyze_path;
    use crate::imports::tests::temp_repo;

    /// Who uses the function `at#name` in one worktree with these files: `file: function` or `file`.
    fn users(name: &str, files: &[(&str, &str)], at: &str, func: &str) -> Vec<String> {
        let root = temp_repo(&format!("users-{name}"), files);
        let mut idx = Index::default();
        for (rel, _) in files {
            idx.put(file_res("shop", rel), "/w", Arc::new(analyze_path(&root, rel).unwrap()));
        }
        let res = file_res("shop", at);
        let there = idx.get(&res, "/w").unwrap();
        let of = there.function(func).unwrap_or_else(|| panic!("{:?}", there.functions()));
        let mut out = Vec::new();
        for (rel, _) in files {
            let r = file_res("shop", rel);
            let f = idx.get(&r, "/w").unwrap();
            let together = rel.ends_with(".go") && rel.rsplit_once('/').map(|x| x.0) == at.rsplit_once('/').map(|x| x.0);
            let taken = idx.takes_from(&r, f, "/w").into_iter().find(|(a, _)| *a == res).map(|(_, names)| names);
            let found = if r == res || together { Index::users(&r, f, &res, there, of, None) } else { taken.and_then(|t| Index::users(&r, f, &res, there, of, Some(&t))) };
            for n in found.into_iter().flat_map(|n| if n.is_empty() { vec![String::new()] } else { n }) {
                out.push(if n.is_empty() { rel.to_string() } else { format!("{rel}: {n}") });
            }
        }
        out
    }

    #[test]
    fn whoever_takes_a_function_uses_it_however_it_comes() {
        let files = [
            ("net.ts", "export function retry(f) { return f() }\nexport function get(u) { return retry(() => fetch(u)) }\nexport function other() { return 1 }\n"),
            ("index.ts", "export { retry as again } from './net';\n"),
            ("a.ts", "import { retry } from './net';\nexport const one = () => retry(x);\nexport const two = () => 2;\n"),
            ("alias.ts", "import { retry as r } from './net';\nexport const one = () => r(x);\n"),
            ("all.ts", "import * as net from './net';\nexport function one() { return net.retry(x) }\nexport function two() { return net.other() }\n"),
            ("barrel.ts", "import { again } from './index';\nagain(x);\n"),
            ("callback.ts", "import { retry } from './net';\nexport const one = () => run(retry);\n"),
            ("not.ts", "import { other } from './net';\nexport const one = () => { const retry = other; return retry() };\n"),
            ("own.ts", "function retry() {}\nexport const one = () => retry();\n"),
        ];
        assert_eq!(users("ts", &files, "net.ts", "retry"), ["net.ts: get", "a.ts: one", "alias.ts", "all.ts: one", "barrel.ts", "callback.ts: one"]);
    }

    /// A generated file with thousands of functions, another text of it in each of many worktrees.
    #[test]
    fn a_file_of_very_many_functions_does_not_hold_the_index_up() {
        let text = |v: usize, n: usize| (0..n).map(|i| format!("export function f{i}(a) {{ return call{v}(a + {i}, x{i}) }}\n")).collect::<String>();
        let put = |n: usize| {
            let all: Vec<_> = (0..8).map(|v| Arc::new(crate::observe::analyze_text(std::path::Path::new("/none"), "gen.ts", &text(v, n)))).collect();
            let mut idx = Index::default();
            (0..8).for_each(|w| drop(idx.put("file:shop/gen.ts".into(), &format!("/w{w}"), all[w].clone())));
            idx.put("file:shop/gen.ts".into(), "/w9", all[0].clone());
            let shape = all[3].functions().unwrap()[5].shape;
            idx.forget("/w3");
            let began = std::time::Instant::now();
            idx.put("file:shop/gen.ts".into(), "/w9", all[3].clone());
            assert!(idx.born("file:shop/gen.ts", shape).is_some());
            // (what other worktrees have is not new)
            idx.put("file:shop/gen.ts".into(), "/w9", all[4].clone());
            assert_eq!(idx.born("file:shop/gen.ts", all[4].functions().unwrap()[5].shape), None);
            began.elapsed()
        };
        let (few, many) = ((0..5).map(|_| put(300)).min().unwrap(), (0..3).map(|_| put(3000)).min().unwrap());
        assert!(many < few * 40, "ten times as many took {many:?} after {few:?}");
    }

    #[test]
    fn a_method_and_a_default_export_have_users_too() {
        let files = [
            ("store.ts", "export class Store {\n  get(id) { return this.all[id] }\n  first() { return this.get(1) }\n}\n"),
            ("a.ts", "import { Store } from './store';\nexport function one() { return new Store().get(1) }\nexport function two(s: Store) { return s.first() }\n"),
            ("b.ts", "export function one(m) { return m.get(1) }\n"),
            ("page.tsx", "export default function Page() { return <a/> }\n"),
            ("c.tsx", "import Front from './page';\nexport const App = () => <Front/>;\n"),
            ("d.tsx", "import { x } from './page';\nexport const App = () => x;\n"),
        ];
        assert_eq!(users("method", &files, "store.ts", "Store.get"), ["store.ts: Store.first", "a.ts: one"]);
        assert_eq!(users("default", &files, "page.tsx", "Page"), ["c.tsx"]);
    }

    #[test]
    fn users_in_python_rust_and_go() {
        let py = [("app/__init__.py", "from .net import retry\n"), ("app/net.py", "def retry(f): return f()\nclass Client:\n    def send(self): return retry(self.go)\n"), ("a.py", "from app import retry\ndef one(): return retry(x)\n"), ("b.py", "import app.net\ndef one(): return app.net.retry(x)\ndef two(): return 2\n"), ("c.py", "from app.net import Client\ndef one(): return Client().send()\n")];
        assert_eq!(users("py", &py, "app/net.py", "retry"), ["app/__init__.py", "app/net.py: Client.send", "a.py: one", "b.py: one"]);
        assert_eq!(users("pym", &py, "app/net.py", "Client.send"), ["c.py: one"]);
        let rs = [("src/main.rs", "mod net;\nmod a;\nmod b;\nfn main() { net::retry() }\n"), ("src/net.rs", "pub fn retry() {}\npub fn get() { retry() }\n"), ("src/a.rs", "use crate::net::retry;\npub fn one() { retry() }\npub fn two() {}\n"), ("src/b.rs", "pub fn one() { crate::net::get() }\n")];
        assert_eq!(users("rs", &rs, "src/net.rs", "retry"), ["src/main.rs: main", "src/net.rs: get", "src/a.rs: one"]);
        let go = [("go.mod.go", "package x\n"), ("net/net.go", "package net\n\nfunc Retry() {}\n"), ("net/get.go", "package net\n\nfunc Get() { Retry() }\n"), ("a/a.go", "package a\n\nimport \"example.com/shop/net\"\n\nfunc One() { net.Retry() }\n\nfunc Two() { net.Get() }\n")];
        let mut go: Vec<(&str, &str)> = go.to_vec();
        go[0] = ("tools/x.go", "package tools\n");
        let root = [("go.mod", "module example.com/shop\n")];
        assert_eq!(users_with("go", &root, &go, "net/net.go", "Retry"), ["net/get.go: Get", "a/a.go: One"]);
    }

    /// The same with files beside them that are no code.
    fn users_with(name: &str, beside: &[(&str, &str)], files: &[(&str, &str)], at: &str, func: &str) -> Vec<String> {
        let all: Vec<(&str, &str)> = beside.iter().chain(files).copied().collect();
        users(name, &all, at, func)
    }
}
