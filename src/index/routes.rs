//! The HTTP routes in the index: at which paths a file's routes are served when others mount its router,
//! who calls them, and which types their handlers speak.

use super::{file_res, path_of, repo_of, Index};
use crate::analyze::{withheld, FileInfo};
use crate::contracts::{mount, route_path, type_of, Ask};
use crate::syntax::{join_route, Speaks};
use std::collections::BTreeSet;

impl Index {
    /// The files that mount routers in the repository of `res`: each with what it mounts (`mount`).
    pub(super) fn mounts(&self, res: &str) -> Vec<(&str, (&str, &str, &str))> {
        let by = self.mounting.of(repo_of(res));
        by.flat_map(|r| self.any_version(r).flat_map(|f| &f.exports).filter_map(|l| Some((r.as_str(), mount(route_path(l)?)?)))).collect()
    }

    /// The files a mounted router may be made in: the one it is taken from, and those that one
    /// hands on.
    pub(super) fn router_files(&self, res: &str, (_, name, from): (&str, &str, &str)) -> Vec<String> {
        self.sources(repo_of(res), from, [name.to_string()].into(), None).into_keys().map(|p| file_res(repo_of(res), &p)).collect()
    }

    /// The paths in front of the routes of `res`: none, and those it is mounted at by other files,
    /// which may be mounted themselves (a few levels deep).
    pub fn mounted_at(&self, res: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::from([(res.to_string(), String::new())]);
        let mounts: Vec<_> = self.mounts(res).into_iter().map(|(by, m)| (by, m.0, self.router_files(res, m))).collect();
        let mut last = seen.clone();
        for _ in 0..4 {
            let up = |(file, at): &(String, String)| mounts.iter().filter(|(_, _, of)| of.contains(file)).map(|(by, prefix, _)| (by.to_string(), join_route(prefix, at))).collect::<Vec<_>>();
            last = last.iter().flat_map(up).filter(|x| seen.insert(x.clone())).collect();
        }
        seen.into_iter().map(|(_, at)| at).collect()
    }

    /// Whether whoever calls `api` calls the route `p` of `res`, which is mounted `at` these paths; or
    /// one of a router that `p` mounts (`mount`).
    pub fn serves(&self, res: &str, at: &BTreeSet<String>, p: &str, api: &str) -> bool {
        let Some(m) = mount(p) else { return at.iter().any(|q| join_route(q, p) == api) };
        let rest = |q: &String| api.strip_prefix(&join_route(q, m.0)).filter(|r| r.is_empty() || r.starts_with('/'));
        let mut rests = at.iter().filter_map(rest).peekable();
        if rests.peek().is_none() {
            return false;
        }
        let files = self.router_files(res, m);
        rests.any(|rest| files.iter().any(|f| self.has_route(f, rest, 4)))
    }

    /// Whether the route `path` of this line of `res` is served at the same paths by other files of the
    /// worktree `wt`; of a line about its answer, also whether `res` serves it no more.
    pub(super) fn served_elsewhere(&self, res: &str, wt: &str, line: &str, path: &str) -> bool {
        let there = |r: &str, line: &str| self.get(r, wt).is_some_and(|f| f.exports.contains(line));
        if mount(path).is_some() {
            return self.mounting.of(repo_of(res)).any(|r| r != res && there(r, line));
        }
        let method = line.split(' ').nth(1).unwrap_or("");
        let serves = |r: &str, path: &str| there(r, &format!("route {method} {path}")) || there(r, &format!("route ANY {path}"));
        let mut at = self.mounted_at(res);
        if at.len() > 1 {
            at.remove("");
        }
        // (a router says only the end of the path)
        let ends = |full: &str| full.match_indices('/').map(|(i, _)| full[i..].to_string()).chain(["/".to_string()]).collect::<Vec<_>>();
        let by_another = |full: String| ends(&full).iter().any(|p| self.api_providers.of(p).any(|r| r != res && repo_of(r) == repo_of(res) && serves(r, p) && self.mounted_at(r).iter().any(|q| join_route(q, p) == full)));
        (line.starts_with("route ") || !serves(res, path)) && at.iter().all(|q| by_another(join_route(q, path)))
    }

    /// Whether `res`, or a router it mounts, has the route `path` (empty: `/`).
    fn has_route(&self, res: &str, path: &str, deep: u8) -> bool {
        let own = self.any_version(res).any(|f| f.api_provided.contains(if path.is_empty() { "/" } else { path }));
        let nested = |l: &String| {
            let Some(m) = route_path(l).and_then(mount) else { return false };
            path.strip_prefix(m.0).is_some_and(|rest| self.router_files(res, m).iter().any(|f| f != res && self.has_route(f, rest, deep - 1)))
        };
        own || deep > 0 && self.any_version(res).any(|f| f.exports.iter().any(nested))
    }

    /// Whether this router (`mount`), which `res` mounts, serves anything.
    pub fn is_router(&self, res: &str, m: (&str, &str, &str)) -> bool {
        let routes = |f: &FileInfo| f.exports.iter().any(|l| route_path(l).is_some());
        self.router_files(res, m).iter().any(|f| self.any_version(f).any(routes))
    }

    /// `asks` of `file` without the routers in whose place `res`, with the surface `now`, serves all
    /// that the file calls of them.
    pub fn without_replaced(&self, res: &str, file: &FileInfo, mut asks: Vec<Ask>, now: &[String]) -> Vec<Ask> {
        if asks.iter().all(|a| a.mounted().is_none()) {
            return asks;
        }
        let at = self.mounted_at(res);
        let there = |api: &str| now.iter().filter_map(|l| route_path(l)).any(|p| self.serves(res, &at, p, api));
        asks.retain(|a| {
            let Some(p) = a.mounted() else { return true };
            let mut called = file.api_used.iter().filter(|api| self.serves(res, &at, p, api)).peekable();
            called.peek().is_none() || called.any(|api| !there(api))
        });
        asks
    }

    /// The routes whose handlers, in other files, name a type of `res` that these lines of its surface
    /// are about: (the path, the handler's file).
    pub(super) fn routes_speaking<'a>(&self, res: &str, lines: impl Iterator<Item = &'a String>) -> BTreeSet<(String, &str)> {
        let types: BTreeSet<String> = lines.filter_map(|l| type_of(l)).map(String::from).collect();
        let mut out = BTreeSet::new();
        if types.is_empty() {
            return out;
        }
        for (file, names) in self.offered(res, types) {
            for by in self.importers.of(&file).filter(|by| *by != res) {
                let taken = |f: &'_ FileInfo, s: &Speaks| f.uses.get(path_of(&file)).is_some_and(|u| u.iter().any(|t| names.contains(t) && (s.takes.contains(t) || s.gives.contains(t))));
                let routes: BTreeSet<&String> = self.any_version(by).flat_map(|f| f.speaks.iter().filter(move |(_, s)| taken(f, s))).map(|(p, _)| p).collect();
                if !routes.is_empty() {
                    let at = self.mounted_at(by);
                    out.extend(routes.iter().flat_map(|p| at.iter().map(move |q| (join_route(q, p), path_of(by)))));
                }
            }
        }
        out
    }

    /// The files that declare the types which the handler of the route `api`, in `by`, names and imports.
    pub fn spoken_from(&self, by: &str, api: &str) -> BTreeSet<String> {
        let types = self.spoken_at(by, api);
        let mut out = BTreeSet::new();
        for (path, names) in self.any_version(by).flat_map(|f| &f.uses) {
            let taken: BTreeSet<String> = names.iter().filter(|n| types.takes.contains(*n) || types.gives.contains(*n)).cloned().collect();
            if !taken.is_empty() {
                out.extend(self.sources(repo_of(by), path, taken, None).into_keys().map(|p| file_res(repo_of(by), &p)));
            }
        }
        out
    }

    /// The types that the handler of the route `api` names, which `res` serves.
    pub fn spoken_at(&self, res: &str, api: &str) -> Speaks {
        let at = self.mounted_at(res);
        self.spoken(res, |p| self.serves(res, &at, p, api))
    }

    /// The types that the handlers of these routes of `res` name.
    pub(super) fn spoken(&self, res: &str, of: impl Fn(&str) -> bool) -> Speaks {
        let mut all = Speaks::default();
        for (_, s) in self.any_version(res).flat_map(|f| &f.speaks).filter(|(p, _)| of(p)) {
            all.takes.extend(s.takes.iter().cloned());
            all.gives.extend(s.gives.iter().cloned());
        }
        all
    }

    /// Of `asks`, by a change that left `res` with the surface `now`, what is asked of `file`, which
    /// calls routes of `res` and does not import it: about those routes, and the types their handlers
    /// name. `has`: the names of its text (`contracts::names`).
    pub fn asked_of_caller(&self, res: &str, file: &FileInfo, asks: Vec<Ask>, now: &[String], has: &dyn Fn(&str) -> bool) -> Vec<Ask> {
        let at = self.mounted_at(res);
        let calls = |p: &str| file.api_used.iter().any(|api| self.serves(res, &at, p, api));
        let types = self.spoken(res, calls);
        let hidden = now.iter().any(|l| withheld(l));
        asks.into_iter().filter(|a| match a.users.first() {
            Some(p) if p.starts_with('/') => self.calls(file, res, &a.route()),
            Some(u) if !withheld(u) => crate::contracts::of_route(a, &types.takes, &types.gives, now, has),
            _ => hidden,
        }).collect()
    }

    /// Whether `file` calls the route `p` of `res`, as far as its code says with that method: `/api/users`,
    /// `DELETE /api/users`.
    pub fn calls(&self, file: &FileInfo, res: &str, p: &str) -> bool {
        let at = self.mounted_at(res);
        let (method, p) = p.split_once(' ').filter(|_| !p.starts_with('/')).unwrap_or(("", p));
        let so = |api: &&String| method.is_empty() || file.api_methods.get(*api).is_none_or(|m| m.contains(method));
        file.api_used.iter().filter(so).any(|api| self.serves(res, &at, p, api))
    }
}
