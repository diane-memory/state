//! Who uses a function: which files take it, in the very worktree where it is, and which of their
//! functions name it. (What the prints of a function are: `syntax/functions.rs`.)

use super::{file_res, path_of, repo_of, Index};
use crate::analyze::FileInfo;
use crate::contracts::PATCHED;
use crate::imports::package_of;
use crate::syntax::functions::{last_name, name_hash, Func};
use std::collections::BTreeSet;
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

    /// When this form of a function was first seen in this file, if that was since State runs: another
    /// form of it was there before.
    pub fn born(&self, res: &str, shape: u64) -> Option<crate::model::Ms> {
        self.born.get(&(res.to_string(), shape)).copied()
    }

    /// A file has another version: the forms of functions in it that no worktree had.
    pub(super) fn note_born(&mut self, res: &str, old: &FileInfo, new: &FileInfo) {
        let (Some(was), Some(is)) = (old.functions(), new.functions()) else { return };
        let new: Vec<u64> = is.iter().map(|f| f.shape).filter(|s| !was.iter().any(|w| w.shape == *s)).collect();
        for shape in new {
            let known = self.any_version(res).filter(|f| f.hash != old.hash).filter_map(|f| f.functions()).flatten().filter(|f| f.shape == shape).count() > 1;
            if !known {
                if self.born.len() > 50_000 {
                    self.born.clear();
                }
                self.born.entry((res.to_string(), shape)).or_insert_with(crate::model::now_ms);
            }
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
