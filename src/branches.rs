//! The branches of the repositories State knows, for the people who look after them: `branch.*`, and
//! the first look at a repository (`repo.scan`). Git is only read here, and only on the machine the
//! folder is on.

use crate::engine::{bare, Engine};
use crate::params::{about, ps, req, R};
use crate::replies::{arr, by_cause, rows, str};
use crate::rpc::{dashboard_url, resolve_agents};
use crate::words::{name, quote};
use serde_json::{json, Value};
use std::sync::Arc;

/// What git says in a worktree of the shared state. A failure is the caller's to hear: an empty
/// answer would read as "nothing on this branch".
fn git(engine: &Engine, wt: &str, args: &[&str]) -> Result<String, String> {
    if !engine.here(wt) {
        return Err(format!("{wt} is on another machine: ask there, or use state_branch"));
    }
    let o = crate::git::command(&engine.real(wt)).args(args).output().map_err(|e| format!("cannot run git: {e}"))?;
    if !o.status.success() {
        return Err(format!("git {} in {wt}: {}", args[0], String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).to_string())
}

/// One branch, for an operator: whether it looks safe to merge, the commits it has and the ones it
/// misses, what is not committed.
pub fn report(engine: &Engine, p: &Value) -> R {
    let wt = match (ps(p, "branch"), about(p)) {
        (Some(b), _) => engine.read(|s| s.worktrees.values().find(|w| w.branch == b || w.name == b || w.path == b).map(|w| w.path.clone())),
        (None, Some(a)) => resolve_agents(engine, a).into_iter().next().and_then(|id| engine.read(|s| s.agents.get(&id).and_then(|x| x.worktree.clone()))),
        _ => None,
    }
    .ok_or("name a branch (or an agent) that state knows")?;
    let log = if engine.remote || !engine.here(&wt) {
        // no git here (a server, or another machine's folder): what the edge reported is enough for the verdict
        let w = engine.read(|s| s.worktrees.get(&wt).cloned()).ok_or("unknown worktree")?;
        json!({"worktree": w, "base": w.base, "ahead": [], "behind": []})
    } else {
        log(engine, &wt)?
    };
    let w = &log["worktree"];
    let base = name(log["base"].as_str().unwrap_or("base"), 100);
    let dirty: Vec<String> = arr(w, "dirty").iter().filter_map(|x| x["path"].as_str().map(|s| name(s, 200))).collect();
    let why = in_the_way(engine, w, &base, &dirty);
    let verdict = if why.is_empty() { "looks safe to merge".to_string() } else { format!("check before merging: {}", why.join("; ")) };
    let agent = w["agent"].as_str().map(|a| engine.read(|s| s.agent_label(a))).unwrap_or("nobody".into());
    let mut text = vec![
        format!("Branch {} (folder {}, agent {agent}) — {verdict}", name(str(w, "branch"), 100), name(str(w, "name"), 100)),
    ];
    if !str(w, "base").is_empty() {
        text.push(format!("{} commit(s) ahead of {base}, {} behind.", w["ahead"], w["behind"].as_u64().unwrap_or(0)));
    }
    for (title, side) in [("Its commits:", "ahead"), ("Missing from it:", "behind")] {
        let commits = arr(&log, side);
        if !commits.is_empty() {
            text.push(title.into());
            text.extend(commits.iter().map(|c| format!("  {} {}", str(c, "sha").get(..7).unwrap_or(str(c, "sha")), quote(str(c, "subject")))));
        }
    }
    if !dirty.is_empty() {
        text.push(format!("Not committed: {}", dirty.join(", ")));
    }
    text.push(format!("Open in the dashboard: {}/#branch/{}", dashboard_url(engine, p), urlenc(&wt)));
    Ok(json!({"text": text.join("\n")}))
}

const NO_BASE: &str = "State does not know what it is merged into (it looks for origin's default branch, then main, master, trunk and develop), so nothing was compared";

/// What speaks against merging a worktree's branch as it is now.
fn in_the_way(engine: &Engine, w: &Value, base: &str, dirty: &[String]) -> Vec<String> {
    let mut why = Vec::new();
    if str(w, "base").is_empty() {
        why.push(NO_BASE.into());
    }
    if !dirty.is_empty() {
        why.push(format!("{} uncommitted file(s): {}", dirty.len(), dirty.join(", ")));
    }
    let behind = w["behind"].as_u64().unwrap_or(0);
    let collides: Vec<String> = arr(&w["trial"], "files").iter().filter_map(|x| x.as_str().map(|s| name(s, 200))).collect();
    if !collides.is_empty() {
        why.push(format!("collides with {base} on {}", collides.join(", ")));
    } else if behind > 0 && !w["trial"]["files"].is_array() {
        // (once tried, and git can merge it, being behind is no reason to wait)
        why.push(format!("{behind} commit(s) behind {base}"));
    }
    let agent = w["agent"].as_str();
    let open: Vec<String> = engine.read(|s| s.conflicts.values().filter(|c| c.status == "open" && c.agents.iter().any(|x| Some(x.as_str()) == agent)).map(|c| c.title.clone()).collect());
    let titles: Vec<&str> = open.iter().map(String::as_str).collect();
    why.extend(rows(by_cause(&titles).into_iter().map(|(_, t)| format!("open problem: {t}")).collect(), 6));
    why
}

/// A worktree's commits that its base does not have, the base's that it does not have, and the
/// base's last few.
pub fn log(engine: &Engine, wt: &str) -> R {
    let w = engine.read(|s| s.worktrees.get(wt).cloned()).ok_or("unknown worktree")?;
    let base = if w.base.is_empty() { "HEAD".to_string() } else { w.base.clone() };
    let commits = |args: &[&str]| -> Result<Vec<Value>, String> {
        // a commit starts with 0x1e, its fields are parted by 0x1f, its files follow a line each
        let out = git(engine, wt, &[&["log", "--format=%x1e%H%x1f%an%x1f%at%x1f%s"], args].concat())?;
        Ok(out.split('\u{1e}').filter_map(commit).collect())
    };
    let ahead = commits(&[&format!("{base}..HEAD"), "--name-only", "-n", "100"])?;
    let behind = commits(&[&format!("HEAD..{base}"), "--name-only", "-n", "30"])?;
    let recent = commits(&[&base, "-n", "5"])?;
    Ok(json!({"worktree": w, "base": base, "ahead": ahead, "behind": behind, "base_recent": recent}))
}

fn commit(record: &str) -> Option<Value> {
    let mut lines = record.lines();
    let [sha, author, ts, subject, ..] = lines.next()?.split('\u{1f}').collect::<Vec<_>>()[..] else { return None };
    let files: Vec<&str> = lines.map(str::trim).filter(|l| !l.is_empty()).collect();
    Some(json!({"sha": sha, "author": author, "ts": ts.parse::<i64>().unwrap_or(0) * 1000, "subject": subject, "files": files}))
}

/// What a worktree holds that is not committed: stat, untracked files and the patch.
pub fn diff(engine: &Engine, p: &Value) -> R {
    const PATCH_MAX: usize = 120_000;
    let wt = match ps(p, "worktree") {
        Some(w) => w.to_string(),
        None => {
            let id = req(p, "agent")?;
            engine.read(|s| s.agents.get(id).and_then(|a| a.worktree.clone())).ok_or("that agent has no worktree")?
        }
    };
    let w = engine.read(|s| s.worktrees.get(&wt).cloned()).ok_or("unknown worktree")?;
    let mut patch = git(engine, &wt, &["diff", "HEAD", "--no-color"])?;
    let truncated = patch.len() > PATCH_MAX;
    if truncated {
        let cut = (0..=PATCH_MAX).rev().find(|i| patch.is_char_boundary(*i)).unwrap_or(0);
        patch.truncate(cut);
    }
    let untracked: Vec<String> = git(engine, &wt, &["ls-files", "--others", "--exclude-standard", "-z"])?.split('\0').filter(|f| !f.is_empty()).map(str::to_string).collect();
    let stat = git(engine, &wt, &["diff", "HEAD", "--stat", "--no-color"])?;
    Ok(json!({"worktree": wt, "branch": w.branch, "name": w.name, "agent": w.agent, "stat": stat, "patch": patch, "truncated": truncated, "untracked": untracked}))
}

/// `state up`: index every worktree of the repository here and show what State sees.
pub fn scan(engine: &Arc<Engine>, p: &Value) -> R {
    let info = engine.git_info(req(p, "cwd")?).ok_or("not a git repository")?;
    let list = std::process::Command::new("git").arg("-C").arg(&info.root).args(["worktree", "list", "--porcelain"]).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    let mut paths: Vec<&str> = list.lines().filter_map(|l| l.strip_prefix("worktree ")).collect();
    if paths.is_empty() {
        paths.push(&info.root);
    }
    let mut worktrees = Vec::new();
    for i in paths.into_iter().filter_map(|path| engine.git_info(path)) {
        let bodies = crate::observe::index_worktree(engine, &i);
        if !bodies.is_empty() {
            let _ = engine.commit("git", None, bodies);
        }
        // on the dashboard's Branches page before any agent comes
        engine.request_scan(&i.toplevel);
        worktrees.push(json!({"branch": i.branch, "path": i.toplevel}));
    }
    let idx = engine.index.read().unwrap();
    let prefix = format!("file:{}/", info.repo);
    let files: Vec<&String> = idx.files.keys().filter(|r| r.starts_with(&prefix)).collect();
    let (mut links, mut calls, mut imports) = (0, Vec::new(), Vec::new());
    for r in &files {
        for d in idx.dependencies(r) {
            links += 1;
            let (kind, via) = match d.via.strip_prefix("calls ") {
                Some(api) => (&mut calls, api),
                None => (&mut imports, "imports"),
            };
            if kind.len() < 3 && d.resource.starts_with("file:") {
                kind.push(json!([bare(r), via, bare(&d.resource)]));
            }
        }
    }
    // HTTP calls across files say the most; imports fill in when there are none
    let examples: Vec<Value> = calls.into_iter().chain(imports).take(3).collect();
    Ok(json!({"project": crate::project::project_name(&info.repo), "worktrees": worktrees, "files": files.len(), "links": links, "examples": examples}))
}

fn urlenc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}
