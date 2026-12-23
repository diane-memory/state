//! What a call carries: texts, lists, and the files and ids it names.

use crate::engine::Engine;
use crate::index::file_res;
use crate::reactor::is_operator;
use crate::words::quote_to;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;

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
    let Some(repo) = repo else {
        // a human or supervisor has no worktree: find the file or folder among the known repositories
        let rel = r.trim_start_matches("./").trim_end_matches('*');
        let suffix = format!("/{rel}");
        let idx = engine.index.read().unwrap();
        let hit = idx.files.keys().find(|k| k.starts_with("file:") && k.ends_with(&suffix) && k[5..].split_once('/').is_some_and(|x| x.1 == rel)).cloned();
        drop(idx);
        let hit = hit.or_else(|| engine.read(|s| s.touches.keys().chain(s.files.keys()).find(|k| k.ends_with(&suffix)).cloned()));
        return match hit {
            Some(h) if r.ends_with('*') => format!("{h}*"),
            Some(h) => h,
            None => {
                let first = engine.read(|s| s.agents.values().find_map(|a| a.repo.clone()));
                let having = having(engine, rel.trim_end_matches('/'));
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

/// The repositories with files in a folder of this name.
fn having(engine: &Engine, folder: &str) -> BTreeSet<String> {
    let inside = |k: &String| k.strip_prefix("file:")?.split_once('/').filter(|(_, path)| path.strip_prefix(folder).is_some_and(|p| p.starts_with('/'))).map(|(repo, _)| repo.to_string());
    known_files(engine, |all| all.filter_map(inside).collect())
}

/// The folders on this machine's disk where the files of `repo` lie.
fn copies(engine: &Engine, agent: &str, cwd: &str, repo: &str) -> BTreeSet<PathBuf> {
    if engine.remote {
        return BTreeSet::new();
    }
    // (a caller met in this call is not in the state yet, nor is a folder nobody has scanned)
    let staged = engine.staged_place(agent).filter(|(r, _)| r.as_deref() == Some(repo)).and_then(|(_, wt)| wt);
    let mut all: BTreeSet<String> = engine.read(|s| {
        let theirs = s.agents.values().filter(|a| a.repo.as_deref() == Some(repo)).filter_map(|a| a.worktree.as_ref());
        let known = theirs.chain(s.worktrees.values().filter(|w| w.repo == repo).map(|w| &w.path));
        known.chain(&staged).filter(|w| engine.here(w)).map(|w| engine.real(w)).collect()
    });
    all.extend(Some(cwd).filter(|c| !c.is_empty()).and_then(|c| engine.git_info(c)).filter(|i| i.repo == repo).map(|i| i.root));
    all.into_iter().map(PathBuf::from).collect()
}

/// `file:shop/src`: the repository and the path in it.
fn in_repo(res: &str) -> Option<(&str, &str)> {
    res.strip_prefix("file:")?.split_once('/')
}

/// Only a name that ends in `*` covers more than itself, and nobody claims, freezes or plans to
/// change a folder's bare name: a folder, however it is written (`x/`, `./x`, `x/**`, or `x` where
/// that is one), is all that is in it (`x/*`).
fn whole(engine: &Engine, agent: &str, cwd: &str, res: String) -> String {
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
    let folder = || {
        let Some((repo, rel)) = in_repo(&name) else { return false };
        let within = format!("{name}/");
        // (git keeps no empty folder, and a server sees no disk: what is always one goes by its name)
        name.ends_with("/migrations") || copies(engine, agent, cwd, repo).iter().any(|c| c.join(rel).is_dir()) || known_files(engine, |all| all.filter(|k| k.starts_with(&within)).next().is_some())
    };
    let dot = path == "." || path.ends_with("/.");
    if end.starts_with('/') || dot || end.is_empty() && folder() { name + "/*" } else if end.is_empty() { name } else { name + "*" }
}

/// Of the names a claim was made on, those nothing goes by yet and that do not look like a file's:
/// who meant a folder that is still to be made has claimed one name and nothing in it.
pub fn no_such(engine: &Engine, agent: &str, cwd: &str, resources: &[String]) -> Vec<String> {
    let bare = |r: &&String| !r.ends_with('*') && crate::model::migration(r).is_none() && in_repo(r).is_some_and(|(_, p)| !p.rsplit('/').next().unwrap_or(p).contains('.'));
    let missing = |r: &&String| in_repo(r).is_some_and(|(repo, p)| {
        let copies = copies(engine, agent, cwd, repo);
        !copies.is_empty() && !copies.iter().any(|c| c.join(p).exists())
    });
    resources.iter().filter(bare).filter(missing).map(|r| crate::engine::bare(r).to_string()).collect()
}

/// The files and ids a call names under `k`, as resource ids.
pub fn res_list(engine: &Engine, agent: &str, p: &Value, k: &str) -> Vec<String> {
    // a human writes a backlog from the project's folder, often before any agent has worked there
    let homeless = || engine.read(|s| s.agents.get(agent).map(|a| a.repo.is_none())).unwrap_or(is_operator(agent));
    let list = list(p, k);
    let cwd = ps(p, "cwd").unwrap_or("");
    let here = Some(cwd).filter(|c| !c.is_empty() && list.iter().any(|r| !r.contains(':')) && homeless()).and_then(|c| engine.git_info(c));
    let named = |r: &String| {
        // a path in full says itself which project it is in, wherever the caller stands
        let there = || std::path::Path::new(r).ancestors().skip(1).find(|d| d.is_dir()).and_then(|d| engine.git_info(&d.to_string_lossy()));
        let info = if r.starts_with('/') { there() } else { here.clone().filter(|_| !r.contains(':')) }?;
        let path = r.trim_end_matches('*');
        let root = || std::fs::canonicalize(std::path::Path::new(cwd).join(path)).is_ok_and(|p| p == std::path::Path::new(&info.root)).then(String::new);
        let rel = crate::git::rel_path(&info, path, cwd).or_else(root)?;
        // (`billing/*` is that folder, not all that starts with its name)
        let end = if path.is_empty() || path.ends_with('/') { "/*" } else if r.ends_with('*') { "*" } else { "" };
        Some(file_res(&info.repo, &rel) + end)
    };
    list.iter().map(|r| whole(engine, agent, cwd, named(r).unwrap_or_else(|| resolve_res(engine, agent, r)))).collect()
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
