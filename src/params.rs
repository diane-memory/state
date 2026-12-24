//! What a call carries: texts, lists, and the files and ids it names.

use crate::engine::Engine;
use crate::git::GitInfo;
use crate::index::{file_res, parts_of};
use crate::reactor::is_operator;
use crate::words::quote_to;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// What a method answers: its result, or a sentence that says why not.
pub type R = Result<Value, String>;

/// A text that was given; an empty one was not.
pub fn ps<'a>(p: &'a Value, k: &str) -> Option<&'a str> {
    p.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}
pub fn req<'a>(p: &'a Value, k: &str) -> Result<&'a str, String> {
    ps(p, k).ok_or_else(|| format!("missing '{k}'"))
}
/// A list of texts, also when it came as one with commas.
pub fn list(p: &Value, k: &str) -> Vec<String> {
    match p.get(k) {
        Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect(),
        Some(Value::String(s)) if !s.is_empty() => s.split(',').map(|x| x.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        _ => vec![],
    }
}

/// The agent a view is asked about: `about` when it is given (MCP: there `agent` is the caller),
/// `""` for all of them, else `agent`.
pub fn about(p: &Value) -> Option<&str> {
    ps(p, if p.get("about").is_some() { "about" } else { "agent" })
}

/// Turn a user-facing resource reference into a resource id. Paths are resolved against the
/// caller's worktree; ids (`file:`, `api:`, `doc:` …) pass through; `*` suffix keeps globs.
/// (What is compared with the names of files, as a claim is, comes through `res_list`.)
pub fn resolve_res(engine: &Engine, agent: &str, r: &str) -> String {
    if r.contains(':') && !r.starts_with('/') && !r.contains(":\\") {
        return r.to_string();
    }
    let (repo, wt) = engine.read(|s| s.agents.get(agent).map(|a| (a.repo.clone(), a.worktree.clone()))).or_else(|| engine.staged_place(agent)).unwrap_or((None, None));
    if let (Some(repo), None) = (&repo, &wt) {
        // an agent on no machine works where it last named files, and may go on to another project's
        let cwd = engine.read(|s| s.agents.get(agent).map(|a| a.cwd.clone())).filter(|c| !c.is_empty()).unwrap_or_else(|| "/".into());
        let r = Path::new(r).strip_prefix(&cwd).ok().and_then(|p| p.to_str()).unwrap_or(r);
        let own = file_res(repo, r.trim_start_matches("./"));
        let known = |res: &String| engine.index.read().unwrap().files.contains_key(res) || engine.read(|s| s.touches.contains_key(res));
        return if known(&own) { own } else { Some(resolve_res(engine, "", r)).filter(known).unwrap_or(own) };
    }
    let Some(repo) = repo else {
        // a human or supervisor has no worktree: find the file or folder among the known repositories
        let rel = r.trim_start_matches("./").trim_end_matches('*');
        let suffix = format!("/{rel}");
        let idx = engine.index.read().unwrap();
        let hit = idx.files.keys().find(|k| k.ends_with(&suffix) && parts_of(k).is_some_and(|x| x.1 == rel)).cloned();
        drop(idx);
        let hit = hit.or_else(|| engine.read(|s| s.touches.keys().chain(s.files.keys()).find(|k| k.ends_with(&suffix)).cloned()));
        return match hit {
            Some(h) if r.ends_with('*') => format!("{h}*"),
            Some(h) => h,
            None => {
                let first = engine.read(|s| s.agents.values().find_map(|a| a.repo.clone()));
                let folder = rel.trim_end_matches('/');
                let having = projects_with(engine, |path| path.strip_prefix(folder).is_some_and(|p| p.starts_with('/')));
                let repo = first.filter(|f| having.is_empty() || having.contains(f)).or_else(|| having.first().cloned());
                repo.map(|repo| file_res(&repo, r.trim_start_matches("./"))).unwrap_or_else(|| format!("file:{r}"))
            }
        };
    };
    let rel = wt.as_ref().and_then(|wt| r.strip_prefix(&engine.real(wt))).filter(|r| r.is_empty() || r.starts_with('/')).map(|r| r.trim_start_matches('/')).unwrap_or(r);
    file_res(&repo, rel.trim_start_matches("./"))
}

/// The files State knows of, in any repository.
fn known_files<T>(engine: &Engine, look: impl FnOnce(&mut dyn Iterator<Item = &String>) -> T) -> T {
    let idx = engine.index.read().unwrap();
    engine.read(|s| look(&mut idx.files.keys().chain(s.touches.keys()).chain(s.files.keys())))
}

/// The repositories with a file whose path `is_it`.
pub fn projects_with(engine: &Engine, is_it: impl Fn(&str) -> bool) -> BTreeSet<String> {
    known_files(engine, |all| all.filter_map(|k| parts_of(k)).filter(|(_, path)| is_it(path)).map(|(repo, _)| repo.to_string()).collect())
}

/// The repositories somebody works in, or did.
pub fn projects_at_work(engine: &Engine) -> BTreeSet<String> {
    engine.read(|s| s.worktrees.values().map(|w| &w.repo).chain(s.agents.values().filter_map(|a| a.repo.as_ref())).filter(|r| !r.is_empty()).cloned().collect())
}

/// The folders on this machine's disk where the files of `repo` lie: the caller's own, if it stands
/// in one, and all of them.
fn copies(engine: &Engine, agent: &str, cwd: &str, repo: &str) -> (Option<PathBuf>, BTreeSet<PathBuf>) {
    if engine.remote {
        return Default::default();
    }
    // (a caller met in this call is not in the state yet, nor is a folder nobody has scanned)
    let staged = engine.staged_place(agent).filter(|(r, _)| r.as_deref() == Some(repo)).and_then(|(_, wt)| wt);
    let stands = Some(cwd).filter(|c| !c.is_empty()).and_then(|c| engine.git_info(c)).filter(|i| i.repo == repo).map(|i| PathBuf::from(i.root));
    engine.read(|s| {
        let of = |a: &&crate::model::Agent| a.repo.as_deref() == Some(repo);
        let here = |w: &String| engine.here(w).then(|| PathBuf::from(engine.real(w)));
        let own = stands.or_else(|| s.agents.get(agent).filter(of).and_then(|a| a.worktree.as_ref()).or(staged.as_ref()).and_then(here));
        let theirs = s.agents.values().filter(of).filter_map(|a| a.worktree.as_ref());
        let known = theirs.chain(s.worktrees.values().filter(|w| w.repo == repo).map(|w| &w.path));
        let all = known.filter_map(here).chain(own.clone()).collect();
        (own, all)
    })
}

/// Whether `name` is a folder; None: nothing goes by it that this machine knows. What it is in the
/// caller's own copy counts first: another branch may have a folder where this one has a file.
fn is_folder(engine: &Engine, agent: &str, cwd: &str, name: &str) -> Option<bool> {
    let (repo, rel) = parts_of(name)?;
    let (own, all) = copies(engine, agent, cwd, repo);
    if let Some(mine) = own.map(|c| c.join(rel)).filter(|p| p.exists()) {
        return Some(mine.is_dir());
    }
    let there: Vec<PathBuf> = all.iter().map(|c| c.join(rel)).filter(|p| p.exists()).collect();
    if !there.is_empty() {
        return Some(there.iter().any(|p| p.is_dir()));
    }
    let within = format!("{name}/");
    // (git keeps no empty folder, and a server sees no disk: what is always one goes by its name)
    if name.ends_with("/migrations") || known_files(engine, |all| all.filter(|k| k.starts_with(&within)).next().is_some()) {
        return Some(true);
    }
    let known = engine.index.read().unwrap().files.contains_key(name) || engine.read(|s| s.touches.contains_key(name) || s.files.contains_key(name));
    known.then_some(false)
}

/// The project a path in full lies in: that of the first folder above it that is there.
pub(crate) fn around(engine: &Engine, path: &Path) -> Option<GitInfo> {
    path.ancestors().skip(1).find(|d| d.is_dir()).and_then(|d| engine.git_info(&d.to_string_lossy()))
}

/// What the end of a name as it was typed says: `billing/*` is that folder, as `billing/` is, and not
/// all that starts with its name.
fn ending(r: &str) -> &'static str {
    match r.trim_end_matches('*') {
        "" => "/*",
        path if path.ends_with('/') => "/*",
        path if path.len() < r.len() => "*",
        _ => "",
    }
}

/// Only a name that ends in `*` covers more than itself, and nobody claims, freezes or plans to
/// change a folder's bare name: a folder, however it is written (`x/`, `./x`, `x/**`, or `x` where
/// that is one), is all that is in it (`x/*`). A file with a slash behind it is that file.
pub fn whole(engine: &Engine, agent: &str, cwd: &str, res: String) -> String {
    let Some(path) = res.strip_prefix("file:").filter(|p| !p.is_empty()) else { return res };
    let name = path.trim_end_matches(['*', '/']);
    let end = &path[name.len()..];
    let mut parts: Vec<&str> = Vec::new();
    for p in name.split('/') {
        match p {
            "." => {}
            "" if !parts.is_empty() => {}
            // (not out of the repository, which is the first part)
            ".." if parts.len() > 1 => drop(parts.pop()),
            _ => parts.push(p),
        }
    }
    let name = format!("file:{}", parts.join("/"));
    if end.starts_with('*') {
        return name + "*";
    }
    let dot = path == "." || path.ends_with("/.");
    let folder = is_folder(engine, agent, cwd, &name).unwrap_or(end.starts_with('/') || dot);
    if folder { name + "/*" } else { name }
}

/// Of the names a claim was made on, those nothing goes by yet and that do not look like a file's:
/// who meant a folder that is still to be made has claimed one name and nothing in it.
pub fn no_such(engine: &Engine, agent: &str, cwd: &str, resources: &[String]) -> Vec<String> {
    let bare = |r: &&String| !r.ends_with('*') && crate::model::migration(r).is_none() && parts_of(r).is_some_and(|(_, p)| !p.rsplit('/').next().unwrap_or(p).contains('.'));
    let missing = |r: &&String| parts_of(r).is_some_and(|(repo, p)| {
        let (_, copies) = copies(engine, agent, cwd, repo);
        !copies.is_empty() && !copies.iter().any(|c| c.join(p).exists())
    });
    resources.iter().filter(bare).filter(missing).map(|r| crate::engine::bare(r).to_string()).collect()
}

/// The file that `r` names for somebody who stands in `cwd`: one of the project they stand in, or of the
/// one a longer path leads into (`whole` says what a folder is). None for an id, and for a path that is in no repository here.
pub fn from_here(engine: &Engine, cwd: &str, r: &str) -> Option<String> {
    if r.contains(':') && !r.starts_with('/') {
        return None;
    }
    let (path, end) = (r.trim_end_matches('*'), ending(r));
    if engine.remote {
        // a server has none of the files: only where an edge said that this folder is
        let info = engine.git_info(cwd).filter(|_| !r.starts_with('/'))?;
        let full = Path::new(cwd).join(path.trim_start_matches("./"));
        let rel = full.strip_prefix(&info.toplevel).ok()?.to_string_lossy().trim_end_matches('/').to_string();
        return Some(file_res(&info.repo, &rel) + if rel.is_empty() { end.trim_start_matches('/') } else { end });
    }
    let cwd = std::fs::canonicalize(engine.real(cwd)).unwrap_or_default();
    let full = cwd.join(path);
    let of = |d: &Path| {
        let info = engine.git_info(&d.to_string_lossy())?;
        if std::fs::canonicalize(&full).is_ok_and(|f| f == Path::new(&info.root)) {
            return Some(file_res(&info.repo, "*"));
        }
        Some(file_res(&info.repo, &crate::git::rel_path(&info, &full.to_string_lossy(), "")?) + end)
    };
    if !full.is_absolute() {
        return None;
    }
    // the project they stand in, else the one around it, else it is a project itself
    let stands = Some(&cwd).filter(|_| !r.starts_with('/')).and_then(|d| of(d));
    stands.or_else(|| full.ancestors().skip(1).find(|d| d.is_dir()).and_then(of)).or_else(|| Some(&full).filter(|d| d.is_dir()).and_then(|d| of(d)))
}

/// The same as far as this machine knows for sure: which project a path is in that is given in full or
/// from a folder in it, or by an agent that works in one. Another stays as it was typed: the cloud, which
/// knows every machine's files, decides what it means, or that it could mean several.
pub fn res_known(engine: &Engine, agent: &str, cwd: &str, names: Vec<String>) -> Vec<String> {
    let at_home = engine.read(|s| s.agents.get(agent).map(|a| a.repo.is_some())).or_else(|| engine.staged_place(agent).map(|(repo, _)| repo.is_some())).unwrap_or(false);
    // (one the cloud knows and this machine does not yet names files from the top of its project, not
    // from its folder as a human does)
    let known = is_operator(agent) || engine.read(|s| s.agents.contains_key(agent));
    let here = Some(cwd).filter(|c| !c.is_empty() && !at_home && known).and_then(|c| engine.git_info(c));
    let stands = |r: &str| here.is_some() && !r.contains(':') || r.starts_with('/') && around(engine, Path::new(r)).is_some();
    let by = if at_home { agent } else { "human" };
    let id = |r: &String| res_names(engine, by, cwd, std::slice::from_ref(r)).pop();
    names.into_iter().map(|r| Some(&r).filter(|r| at_home || stands(r)).and_then(id).unwrap_or(r)).collect()
}

/// The files and ids a call names under `k`, as resource ids.
pub fn res_list(engine: &Engine, agent: &str, p: &Value, k: &str) -> Vec<String> {
    res_names(engine, agent, ps(p, "cwd").unwrap_or(""), &list(p, k))
}

/// Names somebody typed who stands in `cwd`, as resource ids.
pub fn res_names(engine: &Engine, agent: &str, cwd: &str, names: &[String]) -> Vec<String> {
    // a human writes a backlog from the project's folder, often before any agent has worked there
    let homeless = || engine.read(|s| s.agents.get(agent).map(|a| a.repo.is_none())).unwrap_or(is_operator(agent));
    let here = Some(cwd).filter(|c| !c.is_empty() && names.iter().any(|r| !r.contains(':')) && homeless()).and_then(|c| engine.git_info(c));
    let named = |r: &String| {
        // a path in full says itself which project it is in, wherever the caller stands
        let info = if r.starts_with('/') { around(engine, Path::new(r)) } else { here.clone().filter(|_| !r.contains(':')) }?;
        let path = r.trim_end_matches('*');
        let root = || std::fs::canonicalize(Path::new(cwd).join(path)).is_ok_and(|p| p == Path::new(&info.root)).then(String::new);
        let rel = crate::git::rel_path(&info, path, cwd).or_else(root)?;
        Some(file_res(&info.repo, &rel) + ending(r))
    };
    names.iter().map(|r| whole(engine, agent, cwd, named(r).unwrap_or_else(|| resolve_res(engine, agent, r)))).collect()
}

/// The paths and ids a call names are shown to everyone they concern, as names and not as
/// someone's words: what could not be one is refused.
pub fn names_only(method: &str, p: &Value) -> Result<(), String> {
    const MAX: usize = 1_000;
    let edge: &[&str] = if method.starts_with("edge.") { &["from", "to"] } else { &[] };
    for r in ["resources", "anchors", "scope"].iter().chain(edge).flat_map(|k| list(p, k)) {
        if r.chars().count() > MAX || r.contains(|c: char| c.is_control() || c == '"' || c == '\u{2028}' || c == '\u{2029}') {
            return Err(format!("{} is not a path or an id: one line without quotes, at most {MAX} characters", quote_to(&r, 60)));
        }
    }
    Ok(())
}

/// The kind of a problem or of a link: State shows it as its own word, so it is one.
pub fn a_word(s: &str, what: &str) -> Result<String, String> {
    let plain = !s.is_empty() && s.len() <= 40 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/'));
    if plain && s.split('_').count() <= 4 { Ok(s.to_string()) } else { Err(format!("{what} is a short word such as depends_on, not {}", quote_to(s, 60))) }
}

pub fn one_of(p: &Value, k: &str, all: &[&str]) -> Result<(), String> {
    match ps(p, k) {
        Some(v) if !all.contains(&v) => Err(format!("{k} is one of {}, not {}", all.join(", "), quote_to(v, 60))),
        _ => Ok(()),
    }
}
