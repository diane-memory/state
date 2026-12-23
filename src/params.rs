//! What a call carries: texts, lists, and the files and ids it names.

use crate::engine::Engine;
use crate::index::file_res;
use crate::reactor::is_operator;
use crate::words::quote_to;
use serde_json::Value;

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
pub fn resolve_res(engine: &Engine, agent: &str, r: &str) -> String {
    if r.contains(':') && !r.starts_with('/') && !r.contains(":\\") {
        return r.to_string();
    }
    let (repo, wt) = engine.read(|s| s.agents.get(agent).map(|a| (a.repo.clone(), a.worktree.clone()))).or_else(|| engine.staged_place(agent)).unwrap_or((None, None));
    if let (Some(repo), None) = (&repo, &wt) {
        // an agent on no machine works where it last named files, and may go on to another project's
        let cwd = engine.read(|s| s.agents.get(agent).map(|a| a.cwd.clone())).unwrap_or_default();
        if let Some(res) = Some(r).filter(|r| r.starts_with('/')).and_then(|r| crate::git::file_by_name(engine, &cwd, r)) {
            return res;
        }
        let (own, other) = (file_res(repo, r.trim_start_matches("./")), resolve_res(engine, "", r));
        let known = |res: &String| engine.index.read().unwrap().files.contains_key(res) || engine.read(|s| s.touches.contains_key(res));
        return if known(&other) && !known(&own) { other } else { own };
    }
    let Some(repo) = repo else {
        // a human or supervisor has no worktree: find the file among the known repositories
        let rel = r.trim_start_matches("./").trim_end_matches('*');
        let suffix = format!("/{rel}");
        let idx = engine.index.read().unwrap();
        let hit = idx.files.keys().find(|k| k.starts_with("file:") && k.ends_with(&suffix) && k[5..].split_once('/').is_some_and(|x| x.1 == rel)).cloned();
        drop(idx);
        let hit = hit.or_else(|| engine.read(|s| s.touches.keys().chain(s.files.keys()).find(|k| k.ends_with(&suffix)).cloned()));
        return match hit {
            Some(h) if r.ends_with('*') => format!("{h}*"),
            Some(h) => h,
            None => engine.read(|s| s.agents.values().find_map(|a| a.repo.clone())).map(|repo| file_res(&repo, r.trim_start_matches("./"))).unwrap_or_else(|| format!("file:{r}")),
        };
    };
    let rel = wt.as_ref().and_then(|wt| r.strip_prefix(&format!("{wt}/"))).unwrap_or(r);
    file_res(&repo, rel.trim_start_matches("./"))
/// The same as far as this machine knows for sure: which project a path is in that is given in full or
/// from a folder in it, or by an agent that works in one. Another stays as it was typed: the cloud, which
/// knows every machine's files, decides what it means, or that it could mean several.
pub fn res_known(engine: &Engine, agent: &str, p: &Value, k: &str) -> Vec<String> {
    let at_home = engine.read(|s| s.agents.get(agent).map(|a| a.repo.is_some())).or_else(|| engine.staged_place(agent).map(|(repo, _)| repo.is_some())).unwrap_or(false);
    // (one the cloud knows and this machine does not yet names files from the top of its project, not
    // from its folder as a human does)
    let known = is_operator(agent) || engine.read(|s| s.agents.contains_key(agent));
    let cwd = ps(p, "cwd").unwrap_or("");
    let here = Some(cwd).filter(|c| !c.is_empty() && !at_home && known).and_then(|c| engine.git_info(c));
    let stands = |r: &str| here.is_some() && !r.contains(':') || r.starts_with('/') && std::path::Path::new(r).ancestors().skip(1).find(|d| d.is_dir()).is_some_and(|d| engine.git_info(&d.to_string_lossy()).is_some());
    let by = if at_home { agent } else { "human" };
    let id = |r: &String| res_list(engine, by, &serde_json::json!({"cwd": cwd, "r": [r]}), "r").pop();
    list(p, k).into_iter().map(|r| Some(&r).filter(|r| at_home || stands(r)).and_then(id).unwrap_or(r)).collect()
}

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
        let rel = crate::git::rel_path(&info, path, cwd)?;
        // (`billing/*` is that folder, not all that starts with its name)
        let end = if r.ends_with("/*") { "/*" } else if r.ends_with('*') { "*" } else { "" };
        Some(file_res(&info.repo, &rel) + end)
    };
    list.iter().map(|r| named(r).unwrap_or_else(|| resolve_res(engine, agent, r))).collect()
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
