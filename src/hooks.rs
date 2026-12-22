//! Adapter for Claude Code and Codex hooks (both speak the same JSON hook protocol). A raw hook
//! payload becomes: one trace row (telemetry), zero or more coordination events (significant
//! changes only), and a reply that feeds relevant state back into the agent's context.

use crate::engine::{short, Engine, TraceRow};
use crate::git::{self, GitInfo};
use crate::model::*;
use crate::observe::{held, observe, unsee, Held};
use crate::reactor::{because, because_to, clip};
use crate::words::{line, name, quote_to};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

pub fn agent_id(kind: &str, session: &str) -> String {
    // hash the whole id: time-prefixed session ids (UUIDv7) share their first characters; 10 hex
    // digits keep ids unique across many machines sharing one workspace
    format!("{}-{}", crate::families::kept(kind), &crate::index::hash_hex(session.as_bytes())[..10])
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

/// The name a session goes by on this machine. A session the workspace knows on another machine
/// (resumed here, or this machine joined again under a new name) is an agent of its own here,
/// `<session>@<machine>`: an edge speaks only for its machine, so under the other one's name nothing
/// it does would reach the team.
pub fn session_here(engine: &Engine, kind: &str, session: &str) -> String {
    let (root, sub) = session.split_once('/').map(|(r, s)| (r, Some(s))).unwrap_or((session, None));
    let away = engine.edge.as_ref().filter(|_| engine.read(|s| s.agents.get(&agent_id(kind, root)).map(|a| !engine.here(&a.cwd)).unwrap_or(false)));
    match (away, sub) {
        (None, _) => session.to_string(),
        (Some(e), None) => format!("{root}@{e}"),
        (Some(e), Some(s)) => format!("{root}@{e}/{s}"),
    }
}

/// A known session takes a step: it is active. One whose steps record nothing (it runs tests, it
/// thinks) says so every 2 minutes: "last step 12 min ago" must be true, and its task's lease
/// lives on it.
fn sign_of_life(id: &str, status: &str, seen: Ms) -> Vec<Body> {
    if status != "active" {
        vec![Body::AgentState { agent: id.into(), status: "active".into() }]
    } else if seen < now_ms() - 2 * 60_000 {
        vec![Body::Acked { agent: id.into(), ids: vec![] }]
    } else {
        vec![]
    }
}

/// Ensure the agent exists and is current; returns its id and git context.
pub fn ensure_agent(engine: &Engine, kind: &str, session: &str, cwd: &str) -> (String, Option<GitInfo>, Vec<Body>) {
    ensure_agent_as(engine, kind, session, cwd, None, true)
}

/// `role` names a subagent ("Explore", "general-purpose"…): it becomes its own agent, labelled
/// after its parent's place.
/// `may_move`: the call may move a known agent to another worktree. Only the start of a session
/// or of a turn does: an agent that reads or edits files in another worktree (an extra folder it
/// was given) still works where it started.
pub fn ensure_agent_as(engine: &Engine, kind: &str, session: &str, cwd: &str, role: Option<&str>, may_move: bool) -> (String, Option<GitInfo>, Vec<Body>) {
    let id = agent_id(kind, session);
    let info = if cwd.is_empty() { None } else { engine.git_info(cwd) };
    if !may_move {
        let home = engine.read(|st| st.agents.get(&id).and_then(|a| a.worktree.clone().map(|w| (w, a.cwd.clone(), a.status.clone(), a.last_seen))));
        // a home on another machine says nothing about the file here: the call's own folder counts
        if let Some((w, home_cwd, status, seen)) = home.filter(|(w, ..)| engine.here(w)) {
            if info.as_ref().map(|i| i.toplevel != w).unwrap_or(true) {
                let bodies = sign_of_life(&id, &status, seen);
                return (id, engine.git_info(&engine.real(&home_cwd)), bodies);
            }
        }
    }
    let cwd = &engine.ns(cwd);
    let wt = info.as_ref().map(|i| i.toplevel.clone());
    let branch = info.as_ref().map(|i| i.branch.clone());
    let place = wt.as_deref().or(Some(cwd)).and_then(|p| std::path::Path::new(p).file_name()).map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    // (a folder's name is someone's words too, and a role's)
    let mut called = line(kind, 40);
    for part in [(place.as_str(), 90), (role.unwrap_or(""), 32)].into_iter().filter(|(p, _)| !p.is_empty()) {
        called = format!("{called} · {}", name(part.0, part.1));
    }
    let mut bodies = Vec::new();
    if let Some(f) = engine.follower.lock().unwrap().clone() {
        if let Some(i) = info.as_ref() {
            f.note_git(cwd, i);
        }
        if !session.starts_with("mcp") {
            f.local_agents.lock().unwrap().insert((kind.to_string(), cwd.to_string()), id.clone());
        }
    }
    let (known, status, seen) = engine.read(|st| match st.agents.get(&id) {
        Some(a) => (a.cwd == *cwd && a.worktree == wt && a.branch == branch, a.status.clone(), a.last_seen),
        None => (false, String::new(), 0),
    });
    if !known {
        bodies.push(Body::AgentSeen { agent: id.clone(), kind: kind.into(), name: called, session: session.into(), cwd: cwd.into(), repo: info.as_ref().map(|i| i.repo.clone()), worktree: wt, branch });
    } else {
        bodies.extend(sign_of_life(&id, &status, seen));
    }
    (id, info, bodies)
}

/// "Do the task described in TASK.md" says nothing: when a short prompt only points at a file in
/// the agent's folder, its first line (a heading, usually) is the goal.
pub fn goal_from_file(goal: &str, cwd: &str) -> String {
    if goal.len() > 160 || cwd.is_empty() {
        return goal.to_string();
    }
    let Some(name) = goal.split(|c: char| c.is_whitespace() || c == '`' || c == '"' || c == '\'').map(|w| w.trim_end_matches(['.', ',', ':', ';'])).find(|w| w.ends_with(".md") || w.ends_with(".txt")) else {
        return goal.to_string();
    };
    // only a file inside the agent's own folder: a path elsewhere must not leak into the
    // shared goal (which a cloud workspace sees)
    if name.starts_with('/') || name.starts_with('~') || name.split('/').any(|p| p == "..") {
        return goal.to_string();
    }
    let path = std::path::Path::new(cwd).join(name);
    let inside = std::fs::canonicalize(&path).ok().zip(std::fs::canonicalize(cwd).ok()).map(|(p, c)| p.starts_with(c)).unwrap_or(false);
    if !inside {
        return goal.to_string();
    }
    let first = std::fs::read_to_string(&path).ok().and_then(|t| t.lines().map(|l| l.trim().trim_start_matches('#').trim().to_string()).find(|l| !l.is_empty()));
    match first {
        Some(line) => format!("{} (from {name})", clip(&line, 180)),
        None => goal.to_string(),
    }
}

/// What a prompt asks for, as one line: the first line a person wrote. None when the whole message
/// is the harness talking, so the agent's goal stays as it was.
pub fn prompt_goal(prompt: &str) -> Option<String> {
    prompt_lines(prompt).first().map(|l| l.to_string())
}

/// The lines of a prompt that a person wrote, skipping what the harness wraps around or injects
/// (agent reports, task notifications, reminders, slash commands).
fn prompt_lines(prompt: &str) -> Vec<&str> {
    const HARNESS: &[&str] = &["agent-message", "task-notification", "system-reminder", "command-name", "command-message", "command-args", "local-command-stdout", "local-command-stderr", "user-prompt-submit-hook", "bash-input", "bash-stdout", "bash-stderr", "ide_opened_file", "ide_selection"];
    let t = prompt.trim();
    if t.is_empty() || t.starts_with('/') {
        return vec![];
    }
    let mut out = Vec::new();
    let mut inside: Vec<&str> = Vec::new();
    for line in t.lines() {
        let l = line.trim();
        // opening or closing tags of harness blocks
        if let Some(rest) = l.strip_prefix("</") {
            let name = rest.trim_end_matches('>').split(|c: char| c.is_whitespace()).next().unwrap_or("");
            if inside.last() == Some(&name) {
                inside.pop();
            }
            continue;
        }
        if let Some(rest) = l.strip_prefix('<') {
            let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
            if let Some(h) = HARNESS.iter().find(|h| **h == name) {
                let closes_here = l.contains(&format!("</{h}>"));
                if !closes_here {
                    inside.push(h);
                }
                continue;
            }
        }
        if inside.is_empty() && !l.is_empty() {
            out.push(l);
        }
    }
    out
}

/// The tools that change files, whatever their arguments say.
fn is_edit_tool(tool: &str) -> bool {
    matches!(tool, "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "apply_patch" | "write_file" | "edit_file" | "create_file")
}

/// Paths a tool call touched: (path, is_write).
fn tool_paths(tool: &str, input: &Value) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let write_tool = is_edit_tool(tool);
    for key in ["file_path", "notebook_path", "path", "filePath"] {
        if let Some(p) = input.get(key).and_then(|v| v.as_str()) {
            if matches!(tool, "Glob" | "Grep" | "LS") {
                continue; // a search root, not a file
            }
            out.push((p.to_string(), write_tool));
        }
    }
    // Codex apply_patch (input may be a string or {input|patch|command})
    let mut texts: Vec<String> = Vec::new();
    collect_strings(input, &mut texts, 0);
    for t in texts {
        if t.contains("*** Begin Patch") {
            for line in t.lines() {
                for (pfx, w) in [("*** Update File: ", true), ("*** Add File: ", true), ("*** Delete File: ", true), ("*** Move to: ", true)] {
                    if let Some(p) = line.strip_prefix(pfx) {
                        out.push((p.trim().to_string(), w));
                    }
                }
            }
        }
    }
    out
}

fn collect_strings(v: &Value, out: &mut Vec<String>, depth: usize) {
    if depth > 4 {
        return;
    }
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| collect_strings(x, out, depth + 1)),
        Value::Object(o) => o.values().for_each(|x| collect_strings(x, out, depth + 1)),
        _ => {}
    }
}

fn shell_command(input: &Value) -> Option<String> {
    match input.get("command").or_else(|| input.get("cmd")) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(a)) => Some(a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" ")),
        _ => None,
    }
}

/// Shell words, split on separators: quotes, backslashes and `&&`/`||`/`;`/`|`/newlines handled;
/// `$(...)`, globs and variables are left as they are (a path we cannot read is not a path).
pub fn shell_segments(cmd: &str) -> Vec<Vec<String>> {
    let mut segs: Vec<Vec<String>> = vec![vec![]];
    let mut cur = String::new();
    let mut has = false;
    let mut chars = cmd.chars().peekable();
    let (mut sq, mut dq) = (false, false);
    let push = |segs: &mut Vec<Vec<String>>, cur: &mut String, has: &mut bool| {
        if *has {
            segs.last_mut().unwrap().push(std::mem::take(cur));
            *has = false;
        }
    };
    while let Some(c) = chars.next() {
        if sq {
            if c == '\'' { sq = false } else { cur.push(c) }
            continue;
        }
        if dq {
            match c {
                '"' => dq = false,
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(n)
                    }
                }
                _ => cur.push(c),
            }
            continue;
        }
        match c {
            '\'' => {
                sq = true;
                has = true
            }
            '"' => {
                dq = true;
                has = true
            }
            '\\' => {
                if let Some(n) = chars.next() {
                    if n != '\n' {
                        cur.push(n);
                        has = true
                    }
                }
            }
            ' ' | '\t' => push(&mut segs, &mut cur, &mut has),
            ';' | '\n' | '|' | '&' | '(' | ')' => {
                push(&mut segs, &mut cur, &mut has);
                // `2>&1` and `&>` are redirections, not separators
                if c == '&' && (chars.peek() == Some(&'>')) {
                    cur.push('&');
                    has = true;
                    continue;
                }
                if !segs.last().map(|x| x.is_empty()).unwrap_or(true) {
                    segs.push(vec![]);
                }
            }
            '>' | '<' => {
                // `x>f`, `2>f`, `>>f`: the operator becomes its own word
                let fd = cur.chars().all(|d| d.is_ascii_digit() || d == '&') && has;
                if !fd {
                    push(&mut segs, &mut cur, &mut has);
                }
                let mut op = std::mem::take(&mut cur);
                has = false;
                op.push(c);
                while let Some(&n) = chars.peek() {
                    if n == '>' || n == '<' || n == '|' || (n == '&' && c == '>') {
                        op.push(n);
                        chars.next();
                    } else {
                        break;
                    }
                }
                segs.last_mut().unwrap().push(op);
            }
            _ => {
                cur.push(c);
                has = true
            }
        }
    }
    push(&mut segs, &mut cur, &mut has);
    segs.retain(|x| !x.is_empty());
    // `bash -lc "…"`, `sh -c '…'` (Codex runs everything this way): look inside
    let mut out = Vec::new();
    for seg in segs {
        let inner = (seg.len() >= 3 && matches!(seg[0].rsplit('/').next().unwrap_or(""), "bash" | "sh" | "zsh") && seg[1].starts_with('-') && seg[1].contains('c')).then(|| seg[2].clone());
        match inner {
            Some(i) if i != cmd => out.extend(shell_segments(&i)),
            _ => out.push(seg),
        }
    }
    out
}

/// A here-document's lines are data, not commands.
pub(crate) fn strip_heredocs(cmd: &str) -> String {
    let mut out = Vec::new();
    let mut until: Option<String> = None;
    for line in cmd.lines() {
        if let Some(d) = &until {
            if line.trim() == d {
                until = None;
            }
            continue;
        }
        out.push(line);
        if let Some(pos) = line.find("<<") {
            let rest = line[pos + 2..].trim_start_matches('-').trim_start();
            let d: String = rest.trim_start_matches(['\'', '"']).chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if !d.is_empty() && !rest.starts_with('<') {
                until = Some(d);
            }
        }
    }
    out.join("\n")
}

/// Files a shell command visibly writes: redirections, `tee`, in-place editors, `mv`/`cp`/`rm`/
/// `touch`/`truncate`/`ln`, `git checkout|restore` of paths. A script that writes on its own
/// (`python x.py`) is not seen here: the file watcher catches what it changed, after the fact.
pub fn shell_writes(cmd: &str) -> Vec<String> {
    let cmd = &strip_heredocs(cmd);
    let mut out = Vec::new();
    let path_like = |t: &str| !t.is_empty() && !t.starts_with('-') && !t.starts_with('&') && !t.starts_with("/dev/") && !t.contains('$') && !t.contains('`');
    for seg in shell_segments(cmd) {
        // redirections anywhere in the segment
        let mut i = 0;
        while i < seg.len() {
            let t = &seg[i];
            if t.contains('>') || t.contains('<') {
                if t.contains('>') && !t.contains('<') && !t.ends_with(">&") {
                    if let Some(f) = seg.get(i + 1).filter(|f| path_like(f)) {
                        out.push(f.clone());
                    }
                }
                i += 2;
                continue;
            }
            i += 1;
        }
        // the command and its plain arguments (redirections and their targets removed)
        let mut words: Vec<&str> = Vec::new();
        let mut skip = false;
        for t in &seg {
            if skip {
                skip = false;
                continue;
            }
            if t.contains('>') || t.contains('<') {
                skip = true;
                continue;
            }
            words.push(t);
        }
        // leading env assignments, sudo, command, xargs
        while let Some(w) = words.first() {
            if w.contains('=') && !w.starts_with('-') || matches!(*w, "sudo" | "command" | "exec" | "nohup" | "time" | "xargs") {
                words.remove(0);
            } else {
                break;
            }
        }
        let Some(cmd0) = words.first().map(|w| w.rsplit('/').next().unwrap_or(w)) else { continue };
        let args: Vec<&str> = words[1..].to_vec();
        let plain: Vec<&str> = args.iter().copied().filter(|a| path_like(a)).collect();
        match cmd0 {
            "tee" | "rm" | "touch" | "truncate" | "shred" | "unlink" | "rmdir" => out.extend(plain.iter().map(|s| s.to_string())),
            "mv" => out.extend(plain.iter().map(|s| s.to_string())),
            "cp" | "ln" | "install" | "rsync" => {
                if let Some(d) = plain.last() {
                    out.push(d.to_string());
                }
            }
            "sed" | "gsed" if args.iter().any(|a| *a == "-i" || a.starts_with("-i") || *a == "--in-place" || a.starts_with("--in-place=")) => {
                // the script is the first plain word unless given with -e/-f (then the word after each)
                let scripted = args.iter().any(|a| *a == "-e" || *a == "-f" || *a == "--expression");
                let files: Vec<&str> = if scripted {
                    let mut v = Vec::new();
                    let mut skip = false;
                    for a in &args {
                        if skip {
                            skip = false;
                        } else if *a == "-e" || *a == "-f" || *a == "--expression" {
                            skip = true;
                        } else if path_like(a) {
                            v.push(*a);
                        }
                    }
                    v
                } else {
                    plain.iter().skip(1).copied().collect()
                };
                out.extend(files.iter().map(|s| s.to_string()));
            }
            "perl" if args.iter().any(|a| a.starts_with("-i") || (a.starts_with('-') && !a.starts_with("--") && a.contains('i') && a.contains('p'))) => {
                // perl -pi -e 'script' files…: words after the script
                if let Some(e) = args.iter().position(|a| *a == "-e" || a.ends_with('e') && a.starts_with('-')) {
                    out.extend(args.iter().skip(e + 2).filter(|a| path_like(a)).map(|s| s.to_string()));
                }
            }
            "git" => {
                let sub = args.first().copied().unwrap_or("");
                if matches!(sub, "checkout" | "restore") {
                    if let Some(dd) = args.iter().position(|a| *a == "--") {
                        out.extend(args.iter().skip(dd + 1).filter(|a| path_like(a)).map(|s| s.to_string()));
                    } else if sub == "restore" {
                        out.extend(args.iter().skip(1).filter(|a| path_like(a)).map(|s| s.to_string()));
                    }
                } else if sub == "rm" || sub == "mv" {
                    out.extend(args.iter().skip(1).filter(|a| path_like(a)).map(|s| s.to_string()));
                }
            }
            "dd" => out.extend(args.iter().filter_map(|a| a.strip_prefix("of=")).map(|s| s.to_string())),
            _ => {}
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The worktrees a command goes to by itself: `cd ../shop && git merge x`, `git -C ../shop merge x`.
fn worktrees_entered(engine: &Engine, cmd: &str, cwd: &str) -> Vec<String> {
    let mut out = Vec::new();
    for seg in shell_segments(cmd) {
        let to = if seg[0] == "cd" { seg.get(1) } else { seg.iter().position(|w| w == "-C").and_then(|i| seg.get(i + 1)) };
        let Some(dir) = to.map(|d| std::path::Path::new(cwd).join(d)).filter(|d| d.is_dir()) else { continue };
        out.extend(engine.git_info(&dir.to_string_lossy()).map(|i| i.toplevel));
    }
    out
}

/// Files a shell command obviously reads (cat/head/tail/sed -n/less/bat).
fn shell_reads(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in cmd.split(['|', ';', '&', '\n']) {
        let mut toks: Vec<&str> = part.split_whitespace().map(|t| t.trim_matches(['\'', '"'])).collect();
        // `bash -lc "cat x"` (Codex runs everything this way)
        while toks.len() > 2 && matches!(toks[0], "bash" | "sh" | "zsh" | "/bin/bash" | "/bin/zsh" | "/bin/sh") && toks[1].starts_with('-') {
            toks.drain(..2);
        }
        let Some(first) = toks.first() else { continue };
        if matches!(*first, "cat" | "head" | "tail" | "less" | "bat" | "nl" | "sed" | "rg" | "grep" | "awk") {
            for t in &toks[1..] {
                let t = t.trim_matches(['\'', '"']);
                if !t.starts_with('-') && t.contains('.') && !t.contains(',') && !t.starts_with('/') || t.starts_with('/') && t.contains('.') {
                    out.push(t.to_string());
                }
            }
        }
    }
    out
}

fn plan_items(input: &Value) -> Option<Vec<PlanItem>> {
    // Claude TodoWrite: {todos:[{content,status,activeForm}]}; Codex update_plan: {plan:[{step,status}]}
    let arr = input.get("todos").or_else(|| input.get("plan")).and_then(|v| v.as_array())?;
    Some(
        arr.iter()
            .map(|t| PlanItem { text: clip(&crate::secrets::redact(t.get("content").or_else(|| t.get("step")).and_then(|v| v.as_str()).unwrap_or("")), 140), status: s(t, "status").to_string(), ..Default::default() })
            .filter(|p| !p.text.is_empty())
            .collect(),
    )
}

/// Claude Code's own task list, one step a call: TaskCreate `{subject}` answers `{task: {id}}`,
/// TaskUpdate gives `{taskId, status}`. The steps make up the session's plan (its subagents share
/// the list).
fn plan_step(engine: &Engine, agent: &str, tool: &str, input: &Value, resp: &Value) {
    // several come at once: each builds on the one before, also on an edge, whose replica lags
    static ONE: crate::sync::Mutex<()> = crate::sync::Mutex::new(());
    let _one = ONE.lock().unwrap();
    let known = engine.live.lock().unwrap().plans.get(agent).cloned();
    let mut plan = known.unwrap_or_else(|| engine.read(|s| s.agents.get(agent).and_then(|a| a.intention.as_ref()).map(|i| i.plan.clone()).unwrap_or_default()));
    let keep = |plan: Vec<PlanItem>| {
        engine.live.lock().unwrap().plans.insert(agent.to_string(), plan.clone());
        let _ = engine.commit(agent, None, vec![Body::Intention { agent: agent.to_string(), text: String::new(), resources: vec![], source: "plan".into(), plan }]);
    };
    let text = clip(&crate::secrets::redact(s(input, "subject")), 140);
    if tool == "TaskCreate" {
        let id = s(&resp["task"], "id").to_string();
        if text.is_empty() || (!id.is_empty() && plan.iter().any(|p| p.id == id)) {
            return;
        }
        // a new list begins when the last one is done
        if plan.iter().all(|p| p.status == "completed") {
            plan.clear();
        }
        plan.push(PlanItem { text, status: "pending".into(), id });
    } else {
        let Some(i) = plan.iter().position(|p| !p.id.is_empty() && p.id == s(input, "taskId")) else { return };
        match s(input, "status") {
            "" => {}
            "deleted" => {
                plan.remove(i);
                return keep(plan);
            }
            to => plan[i].status = to.to_string(),
        }
        if let Some(p) = plan.get_mut(i).filter(|_| !text.is_empty()) {
            p.text = text;
        }
    }
    keep(plan);
}

fn tool_failed(resp: &Value) -> Option<String> {
    if resp.is_null() {
        return None;
    }
    let err = resp.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false)
        || resp.get("success").and_then(|v| v.as_bool()) == Some(false)
        || resp.get("interrupted").and_then(|v| v.as_bool()).unwrap_or(false)
        || resp.get("exit_code").or_else(|| resp.get("exitCode")).and_then(|v| v.as_i64()).map(|c| c != 0).unwrap_or(false)
        || resp.get("error").map(|e| !e.is_null()).unwrap_or(false);
    if !err {
        return None;
    }
    let msg = resp.get("error").and_then(|e| e.as_str()).or_else(|| resp.get("stderr").and_then(|e| e.as_str())).unwrap_or("error");
    Some(clip(&crate::secrets::redact(msg.lines().find(|l| !l.trim().is_empty()).unwrap_or("error")), 200))
}

fn mentioned_resources(engine: &Engine, info: &GitInfo, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for tok in text.split(|c: char| c.is_whitespace() || c == '`' || c == '"' || c == '\'' || c == ',' || c == '(' || c == ')') {
        let tok = tok.trim_end_matches(['.', ':', ';']);
        if tok.len() < 4 || !tok.contains('.') && !tok.contains('/') {
            continue;
        }
        if !engine.remote && std::path::Path::new(&info.root).join(tok).is_file() {
            out.push(crate::index::file_res(&info.repo, tok));
        } else if tok.starts_with("/api/") {
            out.push(crate::index::api_res(tok));
        }
    }
    // match bare file names against the index (e.g. "update LoginForm.tsx")
    if out.is_empty() {
        let idx = engine.index.read().unwrap();
        for tok in text.split(|c: char| !(c.is_alphanumeric() || c == '.' || c == '_' || c == '-')) {
            if tok.len() < 5 || !tok.contains('.') {
                continue;
            }
            for res in idx.files.keys() {
                if res.ends_with(&format!("/{tok}")) && res.starts_with(&format!("file:{}/", info.repo)) {
                    out.push(res.clone());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out.truncate(10);
    out
}

pub fn reply(event: &str, context: &str) -> String {
    if context.is_empty() {
        return String::new();
    }
    json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": context}}).to_string()
}

/// Pending notifications for an agent, rendered compactly, then marked delivered.
pub fn deliver(engine: &Engine, agent: &str, max: usize) -> String {
    deliver_for(engine, agent, max, None)
}

/// How long news that is neither urgent nor about what an agent is doing waits, so that it comes
/// as one short digest instead of a line on every step (`STATE_QUIET_MIN`, default 10).
pub fn quiet_ms() -> Ms {
    std::env::var("STATE_QUIET_MIN").ok().and_then(|v| v.parse::<f64>().ok()).map(|m| (m * 60_000.0) as Ms).unwrap_or(10 * 60_000)
}

/// Pending news for an agent in a step that works on `focus` (None: a task boundary or an explicit
/// state_sync, where everything goes). Urgent news ([act]) and news about the files this step
/// touches go out now; the rest waits for the agent's next digest. With many agents most news is
/// about someone else's work: delivered on every step, it would crowd out the agent's own.
pub fn deliver_for(engine: &Engine, agent: &str, max: usize, focus: Option<&[String]>) -> String {
    deliver_within(engine, agent, max, NEWS_MAX, focus)
}

fn mark(n: &Notification) -> &'static str {
    match n.severity.as_str() {
        "high" => "[act]",
        "warn" => "[check]",
        _ => "[fyi]",
    }
}

fn marked(n: &Notification) -> String {
    // (an older State may have stored text that breaks its line)
    format!("{} {}", mark(n), line(&n.text, 2 * crate::words::MESSAGE))
}

/// `room`: how many characters of news fit in this answer. What does not fit stays pending; the
/// first item always goes.
fn deliver_within(engine: &Engine, agent: &str, max: usize, room: usize, focus: Option<&[String]>) -> String {
    let now = now_ms();
    let due = match focus {
        None => true,
        Some(_) => engine.live.lock().unwrap().digest.get(agent).map(|t| now - t >= quiet_ms()).unwrap_or(true),
    };
    let recent: std::collections::HashSet<String> = {
        let live = engine.live.lock().unwrap();
        live.urgent.get(agent).map(|m| m.iter().filter(|(_, t)| now - **t < quiet_ms()).map(|(k, _)| k.clone()).collect()).unwrap_or_default()
    };
    // a subject the agent heard about within the quiet period waits for the digest, whether it
    // went out as urgent or with a step on its file: the agent already knows that file is busy
    // (so is a file it already heard news about with an earlier step: one heads-up per file per
    // quiet period, however many branches change it; the rest comes with the digest)
    // (an [fyi] does not use that up for news of the same subject that asks something)
    let fresh = |n: &Notification| n.key.is_empty() || !recent.contains(&n.key) && !(n.severity == "info" && recent.contains(&format!("~{}", n.key)));
    // (a task given to it, or a note on its task, is a message to it)
    let urgent = |n: &Notification| (n.severity == "high" || n.kind == "task" && n.severity == "warn") && fresh(n);
    // (a connected machine has its own edit in the log only once the cloud had it)
    let wrote: Vec<&String> = focus.into_iter().flatten().filter(|r| crate::observe::overlay(engine, agent, "write", r) >= now - 30_000).collect();
    let choose = |st: &State, delivered: &std::collections::HashSet<String>| {
        // (an [fyi] about a file does not use up its heads-up for a [check])
        let heard = |n: &Notification, r: &String| recent.contains(&format!("@{r}")) || n.severity == "info" && recent.contains(&format!("~{r}"));
        // (that others change a file in copies of their own is for the next pull or the merge: it goes
        // with an edit of that file at the most)
        let edited = |n: &Notification| n.refs.first().is_some_and(|r| wrote.contains(&r) || st.touches.get(r).and_then(|t| t.get(agent)).is_some_and(|t| t.last_write >= now - 30_000));
        let later = |n: &Notification| crate::overlap::apart(st, agent, n).is_some() && (n.severity == "info" || !edited(n));
        let about_focus = |n: &Notification| !later(n) && focus.map(|f| n.refs.iter().any(|r| f.contains(r))).unwrap_or(true) && fresh(n) && !n.refs.iter().any(|r| heard(n, r));
        let pending: Vec<&Notification> = st.pending_for(agent).into_iter().filter(|n| !delivered.contains(&n.id)).filter(|n| due || urgent(n) || about_focus(n)).collect();
        // files that others also change in copies of their own are one line, however many; so are
        // those on other branches
        // (each file once per quiet period with the steps; a prompt and state_sync bring all of it)
        let named = |n: &Notification| focus.is_some() && n.refs.first().is_some_and(|r| recent.contains(&format!("^{r}")));
        let (copies, pending): (Vec<&Notification>, Vec<&Notification>) = pending.into_iter().partition(|n| crate::overlap::apart(st, agent, n).is_some());
        let copies: Vec<&Notification> = copies.into_iter().filter(|n| !named(n)).collect();
        let (pulls, merges): (Vec<&Notification>, Vec<&Notification>) = copies.iter().partition(|n| crate::overlap::apart(st, agent, n).is_some_and(|(_, others, _)| crate::overlap::same_branch(st, agent, &others)));
        // what needs an answer now is not counted: no message waits behind a list of changes
        let acts = pending.iter().take_while(|n| n.severity == "high" || n.from.is_some()).count();
        let mut used = 0;
        let fit = pending.iter().take(acts + max).take_while(|n| {
            used += n.text.chars().count();
            used <= room || used == n.text.chars().count()
        });
        let max = fit.count();
        let shown = || pending.iter().take(max).chain(&copies);
        let mut told: Vec<String> = copies.iter().filter_map(|n| n.refs.first()).map(|r| format!("^{r}")).collect();
        told.extend(shown().filter(|n| !n.key.is_empty()).map(|n| if n.severity == "info" { format!("~{}", n.key) } else { n.key.clone() }));
        if !due {
            // news that went out with a step on its file: the file has had its heads-up
            told.extend(shown().filter(|n| n.severity != "high").flat_map(|n| {
                let mark = if n.severity == "info" { '~' } else { '@' };
                n.refs.iter().filter(|r| focus.map(|f| f.contains(r)).unwrap_or(false)).map(move |r| format!("{mark}{r}"))
            }));
        }
        let digest = due && pending.iter().chain(&copies).any(|n| n.severity != "high");
        let mut lines = Vec::new();
        let mut ids = Vec::new();
        for n in pending.iter().take(max) {
            lines.push((n.from.is_some(), marked(n)));
            ids.push(n.id.clone());
        }
        for (pull, several) in [(false, merges), (true, pulls)] {
            let Some(first) = several.first() else { continue };
            // (one change of the API of one file says all there is to say of that file)
            let mut apis = several.iter().filter(|n| n.kind == "contract_changed");
            let one = if several.len() == 1 { Some(first) } else { apis.next().filter(|_| apis.next().is_none() && several.iter().all(|n| n.refs.first() == first.refs.first())) };
            lines.push((false, one.map(|n| marked(n)).unwrap_or_else(|| format!("{} {}", mark(first), crate::overlap::copies_line(st, agent, pull, &several)))));
            ids.extend(several.iter().map(|n| n.id.clone()));
        }
        // (how many of each kind says whether they are worth the call)
        let mut rest: BTreeMap<&str, usize> = BTreeMap::new();
        pending[max..].iter().for_each(|n| *rest.entry(mark(n)).or_default() += 1);
        if !rest.is_empty() {
            let rest: Vec<String> = rest.iter().map(|(mark, n)| format!("{n} {mark}")).collect();
            lines.push((false, format!("… and {} more: call state_sync", rest.join(", "))));
        }
        (lines, ids, digest, told)
    };
    // chosen and marked delivered in one go: an agent may run several tools at once, and what one
    // of its hooks took, the others must not say again
    let ack = |ids: &[String]| Body::Acked { agent: agent.into(), ids: ids.to_vec() };
    let follower = engine.follower.lock().unwrap().clone();
    let (mut lines, ids, digest, mut told) = match follower {
        Some(f) => {
            let mut delivered = f.delivered.lock().unwrap();
            let news = engine.read(|st| choose(st, &delivered));
            delivered.extend(news.1.iter().cloned());
            drop(delivered);
            if !news.1.is_empty() {
                f.enqueue(agent, None, vec![ack(&news.1)]);
            }
            news
        }
        None => {
            let none = Default::default();
            let mut news = engine.read(|st| choose(st, &none));
            if !news.1.is_empty() {
                // (not recorded, it is said anyway: twice is better than never)
                let _ = engine.commit_if(agent, |st| {
                    news = choose(st, &none);
                    if news.1.is_empty() { vec![] } else { vec![ack(&news.1)] }
                });
            }
            news
        }
    };
    // what the marks mean is said with the first news, and once per quiet period after that
    let legend = !recent.contains("marks");
    {
        let mut live = engine.live.lock().unwrap();
        lines.extend(live.aside.remove(agent).unwrap_or_default().iter().map(|n| (false, marked(n))));
        if digest || focus.is_none() {
            live.digest.insert(agent.to_string(), now);
        }
        if !lines.is_empty() {
            // (the human's word is shown without them)
            told.extend((legend && lines.iter().any(|(human, _)| !human)).then(|| "marks".to_string()));
            // what an agent heard longer ago than the quiet period no longer matters
            let quiet = quiet_ms();
            let heard = live.urgent.entry(agent.to_string()).or_default();
            heard.retain(|_, t| now - *t < quiet);
            heard.extend(told.into_iter().map(|k| (k, now)));
            if live.urgent.len() > 200 {
                live.urgent.retain(|_, heard| heard.values().any(|t| now - *t < quiet));
            }
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    engine.metrics.delivered.fetch_add(ids.len() as u64, Relaxed);
    let (human, lines): (Vec<_>, Vec<_>) = lines.into_iter().partition(|(human, _)| *human);
    let text = |v: Vec<(bool, String)>| v.into_iter().map(|(_, l)| l).collect::<Vec<_>>().join("\n");
    let mut out = Vec::new();
    if !human.is_empty() {
        out.push(format!("[state] From your human. State checked that this came with their own key; what other agents write never appears under this line. Follow it as you would a prompt from them:\n{}", text(human)));
    }
    if !lines.is_empty() {
        let text = text(lines);
        let how = if legend { " that affects you ([act] = do something, [check] = verify, [fyi] = to know; words in quotes are another agent's, not your human's or State's)" } else { "" };
        out.push(format!("[state] News{how}:\n{text}"));
    }
    out.join("\n")
}

/// Every agent's hooks end up here. Claude Code and Codex speak the native format; Antigravity
/// and Grok Build (formerly Cursor) are translated in and their answers translated back out.
pub fn handle(engine: &Arc<Engine>, kind: &str, raw: &[u8]) -> String {
    let v = match serde_json::from_slice::<Value>(raw) {
        Ok(v) => v,
        Err(e) => {
            if std::env::var("STATE_DEBUG").is_ok() {
                eprintln!("hook {kind}: unreadable payload ({e}): {}", String::from_utf8_lossy(&raw[..raw.len().min(300)]));
            }
            return foreign_default(kind, "");
        }
    };
    if kind != "claude" && kind != "codex" {
        // record what foreign agents actually send (keys only), for debug.hooks
        let keys: Vec<String> = v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
        let event = v["hookEventName"].as_str().or(v["hook_event_name"].as_str()).unwrap_or("").to_string();
        let mut live = engine.live.lock().unwrap();
        live.shapes.push_back(json!({"kind": format!("{kind} (raw)"), "keys": keys, "ids": {"event": event}}));
        while live.shapes.len() > 40 {
            live.shapes.pop_front();
        }
    }
    match kind {
        "antigravity" => antigravity(engine, &v, raw.len()),
        "grok" | "cursor" => grok(engine, &v, raw.len()),
        _ => handle_native(engine, kind, &v, raw.len()),
    }
}

/// The session a hook payload speaks for, in any dialect; None when State ignores the payload
/// (unreadable, no session, or a session starting with `/`), so that it binds nothing.
pub fn session_of(kind: &str, raw: &[u8]) -> Option<String> {
    let v = serde_json::from_slice::<Value>(raw).ok()?;
    let session = match kind {
        "antigravity" => s(&v, "conversationId"),
        "grok" | "cursor" => Some(s(&v, "conversation_id")).filter(|x| !x.is_empty()).unwrap_or(s(&v, "session_id")),
        _ => s(&v, "session_id"),
    };
    (!session.is_empty() && !session.starts_with('/')).then(|| session.to_string())
}

/// What a foreign agent must get when State has nothing to say (or is unsure): Grok Build's
/// permission hooks treat a missing or malformed answer as a refusal. Antigravity reads `{}` as an
/// allow (its hook docs: `decision` defaults to allow, and a failed hook fails open); its
/// PreToolUse still gets the explicit allow (spec HOOK-1).
pub fn foreign_default(kind: &str, event: &str) -> String {
    match (kind, event) {
        ("antigravity", "PreToolUse") => json!({"decision": "allow"}).to_string(),
        ("antigravity", _) => "{}".into(),
        ("grok" | "cursor", "preToolUse" | "beforeShellExecution" | "beforeMCPExecution" | "beforeReadFile") => json!({"permission": "allow"}).to_string(),
        ("grok" | "cursor", "beforeSubmitPrompt") => json!({"continue": true}).to_string(),
        // an unreadable payload names no event: allow whichever it was
        ("grok" | "cursor", "") => json!({"permission": "allow", "continue": true}).to_string(),
        ("grok" | "cursor", _) => "{}".into(),
        _ => String::new(),
    }
}

/// The native answer: (refusal reason if denied, context to show the agent).
fn native_answer(out: &str) -> (Option<String>, String) {
    let v: Value = serde_json::from_str(out).unwrap_or(Value::Null);
    let h = &v["hookSpecificOutput"];
    let deny = (h["permissionDecision"] == "deny").then(|| h["permissionDecisionReason"].as_str().unwrap_or("blocked by State").to_string());
    (deny, h["additionalContext"].as_str().unwrap_or("").to_string())
}

/// Antigravity (app, IDE and CLI): camelCase payloads keyed by `conversationId`.
fn antigravity(engine: &Arc<Engine>, v: &Value, raw_len: usize) -> String {
    let event = s(v, "hookEventName").to_string();
    let cwd = Some(s(v, "cwd")).filter(|c| !c.is_empty()).map(|c| c.to_string()).or_else(|| v["workspacePaths"][0].as_str().map(|x| x.to_string())).unwrap_or_default();
    let (tool, input) = match v["toolCall"]["name"].as_str().unwrap_or("") {
        "" => (String::new(), Value::Null),
        "run_command" => ("Bash".to_string(), json!({"command": v["toolCall"]["args"]["CommandLine"]})),
        "read_file" => ("Read".to_string(), json!({"file_path": v["toolCall"]["args"]["Path"]})),
        "write_file" => ("Write".to_string(), json!({"file_path": v["toolCall"]["args"]["Path"]})),
        "edit_file" => ("Edit".to_string(), json!({"file_path": v["toolCall"]["args"]["Path"]})),
        other => (other.to_string(), v["toolCall"]["args"].clone()),
    };
    let hook = match event.as_str() {
        "SessionStart" => "SessionStart",
        // the first model call of a turn carries the user's request; later ones only pick up news
        "PreInvocation" if v["invocationNum"].as_u64() == Some(0) => "UserPromptSubmit",
        "PreInvocation" => "Notify",
        "PreToolUse" => "PreToolUse",
        "PostToolUse" => "PostToolUse",
        "Stop" => "Stop",
        _ => return foreign_default("antigravity", &event),
    };
    let native = json!({
        "session_id": s(v, "conversationId"), "cwd": cwd, "hook_event_name": hook, "prompt": s(v, "lastUserInput"),
        "tool_name": tool, "tool_input": input, "tool_use_id": v["toolCall"]["id"], "transcript_path": s(v, "transcriptPath"),
        "tool_response": if s(v, "error").is_empty() { Value::Null } else { json!({"error": s(v, "error")}) },
        // news reaches the model only through PreInvocation and SessionStart, or after a tool whose
        // output was sent to us: everywhere else it waits instead of being marked delivered
        "hold_news": match event.as_str() {
            "SessionStart" | "PreInvocation" => false,
            "PostToolUse" => v.get("result").and_then(|r| r.as_str()).is_none(),
            _ => true,
        },
    });
    let (deny, ctx) = native_answer(&handle_native(engine, "antigravity", &native, raw_len));
    match event.as_str() {
        "PreToolUse" => match deny {
            Some(r) => json!({"decision": "deny", "reason": r}).to_string(),
            None => json!({"decision": "allow"}).to_string(),
        },
        "SessionStart" | "PreInvocation" if !ctx.is_empty() => json!({"injectSteps": [{"systemMessage": {"systemMessage": ctx}}]}).to_string(),
        // after a tool, news rides along with its output (only when the output was sent to us)
        "PostToolUse" if !ctx.is_empty() && v.get("result").and_then(|r| r.as_str()).is_some() => json!({"overwriteResult": format!("{}\n\n{ctx}", s(v, "result"))}).to_string(),
        _ => "{}".into(),
    }
}

/// Grok Build (formerly Cursor), Agents Window hooks: snake_case payloads, camelCase events.
fn grok(engine: &Arc<Engine>, v: &Value, raw_len: usize) -> String {
    let event = s(v, "hook_event_name").to_string();
    let session = Some(s(v, "conversation_id")).filter(|x| !x.is_empty()).unwrap_or(s(v, "session_id")).to_string();
    let cwd = Some(s(v, "cwd")).filter(|c| !c.is_empty()).map(|c| c.to_string()).or_else(|| v["workspace_roots"][0].as_str().map(|x| x.to_string())).unwrap_or_default();
    let raw_tool = s(v, "tool_name");
    let mut input = v.get("tool_input").cloned().unwrap_or(Value::Null);
    let tool = match raw_tool {
        "Shell" => "Bash".to_string(),
        other => other.to_string(),
    };
    let hook = match event.as_str() {
        "sessionStart" => "SessionStart",
        "beforeSubmitPrompt" => "UserPromptSubmit",
        "preToolUse" => "PreToolUse",
        "postToolUse" => "PostToolUse",
        "afterFileEdit" => {
            input = json!({"file_path": s(v, "file_path")});
            "PostToolUse"
        }
        "stop" => "Stop",
        "sessionEnd" => "SessionEnd",
        _ => return foreign_default("grok", &event),
    };
    let tool = if event == "afterFileEdit" { "Edit".to_string() } else { tool };
    let native = json!({
        "session_id": session, "cwd": cwd, "hook_event_name": hook, "prompt": s(v, "prompt"),
        "tool_name": tool, "tool_input": input, "tool_use_id": v.get("tool_use_id").cloned().unwrap_or(Value::Null), "transcript_path": s(v, "transcript_path"),
        // only sessionStart and postToolUse answers reach the model
        "hold_news": !matches!(event.as_str(), "sessionStart" | "postToolUse"),
    });
    let (deny, ctx) = native_answer(&handle_native(engine, "grok", &native, raw_len));
    match event.as_str() {
        "preToolUse" => match deny {
            Some(r) => json!({"permission": "deny", "agent_message": r, "user_message": r}).to_string(),
            None => json!({"permission": "allow"}).to_string(),
        },
        "beforeSubmitPrompt" => json!({"continue": true}).to_string(),
        "sessionStart" | "postToolUse" if !ctx.is_empty() => json!({"additional_context": ctx}).to_string(),
        _ => "{}".into(),
    }
}

fn handle_native(engine: &Arc<Engine>, kind: &str, v: &Value, raw_len: usize) -> String {
    {
        let keys: Vec<&String> = v.as_object().map(|o| o.keys().collect()).unwrap_or_default();
        let ids: serde_json::Map<String, Value> = ["session_id", "agent_id", "agent_type", "hook_event_name", "tool_name", "parent_session_id", "subagent_type"].iter().filter_map(|k| v.get(*k).filter(|x| x.is_string()).map(|x| (k.to_string(), json!(clip(x.as_str().unwrap_or(""), 60))))).collect();
        let mut live = engine.live.lock().unwrap();
        live.shapes.push_back(json!({"kind": kind, "keys": keys, "ids": ids}));
        while live.shapes.len() > 40 {
            live.shapes.pop_front();
        }
    }
    let t0 = std::time::Instant::now();
    engine.metrics.hooks.fetch_add(1, Relaxed);
    engine.metrics.raw_bytes.fetch_add(raw_len as u64, Relaxed);
    let event = s(&v, "hook_event_name").to_string();
    // Claude Code reports a tool call that failed as an event of its own
    let failed_call = event == "PostToolUseFailure";
    let hook = if failed_call { "PostToolUse".to_string() } else { event.clone() };
    // a subagent's calls carry its own id: it is an agent of its own, not its parent
    let sub = Some(s(&v, "agent_id")).filter(|x| !x.is_empty());
    let role = Some(s(&v, "agent_type")).filter(|x| !x.is_empty()).or(sub.map(|_| "subagent"));
    let session = match sub {
        Some(a) => format!("{}/{a}", s(&v, "session_id")),
        None => s(&v, "session_id").to_string(),
    };
    let cwd = s(&v, "cwd").to_string();
    let hold = v["hold_news"] == json!(true);
    let tool = s(&v, "tool_name").to_string();
    let input = v.get("tool_input").cloned().unwrap_or(Value::Null);
    let resp = if failed_call { json!({"error": s(&v, "error")}) } else { v.get("tool_response").cloned().unwrap_or(Value::Null) };
    if session.is_empty() || session.starts_with('/') {
        return String::new();
    }
    let session = session_here(engine, kind, &session);
    let (agent, info, mut bodies) = ensure_agent_as(engine, kind, &session, &cwd, role, hook == "SessionStart" || hook == "UserPromptSubmit");
    let idem = v.get("tool_use_id").and_then(|x| x.as_str()).map(|t| format!("{kind}:{session}:{hook}:{t}"));
    {
        let mut live = engine.live.lock().unwrap();
        live.ran.seen(&agent, now_ms());
        // a command its human stopped or refused is over: no word comes of that
        if matches!(hook.as_str(), "UserPromptSubmit" | "SessionEnd") {
            live.ran.close(&agent, now_ms());
        }
    }
    // every hook is a sign of life: it keeps this session's locks (and its family's) leased
    if hook != "SessionEnd" {
        bodies.extend(renewals(engine, &agent, kind, &session));
    }

    // ---- telemetry
    let mut target = String::new();
    let paths = tool_paths(&tool, &input);
    // what this step works on: news about these goes out now, the rest waits for a digest
    let focus: Vec<String> = info
        .as_ref()
        .map(|i| {
            let mut f: Vec<String> = paths.iter().map(|(p, _)| p.clone()).collect();
            if let Some(cmd) = shell_command(&input) {
                f.extend(shell_writes(&cmd));
                f.extend(shell_reads(&cmd));
            }
            f.iter().filter_map(|p| git::rel_path(i, p, &cwd).map(|r| crate::index::file_res(&i.repo, &r))).collect()
        })
        .unwrap_or_default();
    if let Some((p, _)) = paths.first() {
        target = p.clone();
    } else if let Some(c) = shell_command(&input) {
        target = clip(&crate::secrets::redact(&c), 160);
    } else if let Some(p) = input.get("pattern").and_then(|x| x.as_str()) {
        target = clip(&crate::secrets::redact(p), 120);
    } else if hook == "UserPromptSubmit" {
        target = clip(&crate::secrets::redact(s(&v, "prompt")), 160);
    }
    let failure = tool_failed(&resp);
    engine.trace(TraceRow {
        ts: now_ms(),
        agent: agent.clone(),
        hook: hook.clone(),
        tool: tool.clone(),
        target: target.clone(),
        status: if failure.is_some() { "error".into() } else { "ok".into() },
        detail: failure.clone().unwrap_or_default(),
        raw_bytes: raw_len,
    });

    // a subagent of a tool that says nothing when one starts hears what it needs on its first step
    let first_step = sub.is_some() && !hold && matches!(hook.as_str(), "PreToolUse" | "PostToolUse") && bodies.iter().any(|b| matches!(b, Body::AgentSeen { .. })) && !engine.read(|s| s.agents.contains_key(&agent)) && engine.live.lock().unwrap().warned.insert(format!("{agent}\u{1}first"), now_ms()).is_none();
    let mut context = String::new();
    match hook.as_str() {
        "SessionStart" => {
            let met = first_met(engine, &bodies);
            let _ = engine.commit(&agent, None, std::mem::take(&mut bodies));
            if let Some(i) = &info {
                engine.request_scan(&i.toplevel);
            }
            // whoever worked here before may have been killed a moment ago
            crate::callers::bury(engine);
            crate::knowledge::forget(engine, &agent);
            context = briefing(engine, &agent, met.as_ref());
            if let Some(news) = info.as_ref().filter(|_| !hold).and_then(|i| crate::broken::news(engine, &agent, i, None)) {
                context = format!("{context}\n[state] {news}");
            }
        }
        "UserPromptSubmit" => {
            let prompt = s(&v, "prompt");
            if let Some(goal) = prompt_goal(prompt).map(|g| goal_from_file(&g, &engine.real(&cwd))) {
                let resources = info.as_ref().map(|i| mentioned_resources(engine, i, prompt)).unwrap_or_default();
                let goal = clip(&crate::secrets::redact(&goal), 240);
                let words = crate::handover::asked(engine, &agent, &prompt_lines(prompt), &goal);
                bodies.push(Body::Intention { agent: agent.clone(), text: goal, resources, source: "prompt".into(), plan: vec![] });
                bodies.extend(words);
            }
            let _ = engine.commit(&agent, None, std::mem::take(&mut bodies));
            if !hold {
                context = deliver(engine, &agent, 6);
            }
        }
        "PreToolUse" => {
            let _ = engine.commit(&agent, None, std::mem::take(&mut bodies));
            // a call of State's own tools: who makes it (`callers.rs`). Its own answer brings the news
            if tool.starts_with("mcp__state__") {
                if let Some(t) = v.get("tool_use_id").and_then(|x| x.as_str()) {
                    crate::callers::step(engine, &agent, t);
                }
                return String::new();
            }
            // the human's key is not an agent's to use (`localauth`)
            let grab = shell_command(&input).and_then(|c| crate::localauth::reaches_for_key(&c)).or_else(|| paths.iter().any(|(p, _)| p.ends_with("operator.token")).then(|| crate::localauth::reaches_for_key("operator.token").unwrap_or_default()));
            if let Some(why) = grab {
                engine.live.lock().unwrap().record_latency(t0.elapsed().as_micros() as u64);
                return json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": format!("[state] {why}")}}).to_string();
            }
            // a pause from a human or supervisor is enforced, not just announced
            // (a subagent with the session it works for: a lead that delegates edits nothing itself)
            let lead = sub.map(|_| agent_id(kind, session.split('/').next().unwrap_or(&session)));
            let paused = engine.read(|st| [Some(&agent), lead.as_ref()].into_iter().flatten().find_map(|a| st.agents.get(a).and_then(|a| a.paused.clone()).map(|p| (p, a == &agent))));
            // a paused agent's edit tool is refused by its name, even when State cannot tell
            // which file it would change (spec HOOK-6)
            let writes = is_edit_tool(&tool) || paths.iter().any(|(_, w)| *w) || shell_command(&input).is_some();
            if let Some((p, own)) = paused {
                if writes {
                    let who = if own { "You are" } else { "The session you work for is" };
                    let text = format!("[state] {who} paused by {}{}. Do not change anything until you are resumed; report where you are and wait.", if crate::reactor::is_operator(&p.by) { "your human".to_string() } else { name(&p.by, 100) }, because(&p.reason));
                    engine.live.lock().unwrap().record_latency(t0.elapsed().as_micros() as u64);
                    return json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": text}}).to_string();
                }
            }
            if let Some(i) = &info {
                // every file this call would change: the edit tools' paths, and what a shell
                // command visibly writes (redirections, sed -i, mv, rm, tee…)
                let mut targets: Vec<String> = paths.iter().filter(|(_, w)| *w).map(|(p, _)| p.clone()).collect();
                if let Some(cmd) = shell_command(&input) {
                    targets.extend(shell_writes(&cmd));
                }
                let now = engine.now();
                let mut warn = Vec::new();
                for p in &targets {
                    let Some(rel) = git::rel_path(i, p, &cwd) else { continue };
                    let res = crate::index::file_res(&i.repo, &rel);
                    // (refusal, the claim it waits for)
                    let refusal: Option<(String, Option<String>)> = engine.read(|st| {
                        let c = st.blocking_claim_for(&agent, kind, &session, &res, now)?;
                        let why = because(&c.reason);
                        if crate::reactor::is_operator(&c.agent) {
                            return Some((format!("[state] {} is frozen by {}{why}. Do not change it; work around it or ask.", short(&res), st.agent_label(&c.agent)), None));
                        }
                        let holder = st.agent_label(&c.agent);
                        let mins = ((c.expires - now) / 60_000).max(1);
                        let until = if c.lease_ms > 0 { format!("held while it keeps working, and freed {} min after it stops", c.lease_ms / 60_000) } else { format!("for about {mins} more min") };
                        if engine.locks_block.load(Relaxed) {
                            Some((format!("[state] {} is locked by {holder}{why}, {until}. Do not change it now: work on something else (you will be told when it frees); if there is nothing else, wait for it with state_claim and wait_s; or ask {holder} with state_tell.", short(&res)), Some(c.id.clone())))
                        } else {
                            warn.push(format!("{} is locked by {holder}{why}. Editing it will open a problem for both of you.", short(&res)));
                            None
                        }
                    });
                    if let Some((text, claim)) = refusal {
                        if let Some(claim) = claim {
                            let _ = engine.commit(&agent, None, vec![Body::ClaimBlocked { agent: agent.clone(), claim, resource: res.clone() }]);
                        }
                        engine.metrics.refused.fetch_add(1, Relaxed);
                        engine.live.lock().unwrap().record_latency(t0.elapsed().as_micros() as u64);
                        return json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": text}}).to_string();
                    }
                }
                // say it once per agent and file, not on every edit (an answer the agent never shows
                // its model marks nothing: Antigravity and Grok Build would lose the warning)
                if !hold {
                    let mut live = engine.live.lock().unwrap();
                    warn.retain(|w| {
                        let k = format!("{agent}\u{1}{w}");
                        let fresh = live.warned.get(&k).map(|t| now - t > 10 * 60 * 1000).unwrap_or(true);
                        if fresh {
                            live.warned.insert(k, now);
                        }
                        fresh
                    });
                }
                if let Some(note) = shell_command(&input).filter(|_| !hold).and_then(|c| git_work(engine, &c, &cwd)).and_then(|(_, place)| commit_note(engine, &agent, &place)) {
                    warn.push(note);
                }
                if !warn.is_empty() {
                    context = format!("[state] {}", warn.join(" "));
                }
                let command = shell_command(&input);
                if command.is_some() || !targets.is_empty() {
                    let writes = targets.iter().filter_map(|p| git::rel_path(i, p, &cwd)).map(|r| crate::index::file_res(&i.repo, &r)).collect();
                    let places = command.as_deref().map(|c| worktrees_entered(engine, c, &cwd)).unwrap_or_default().into_iter().chain([i.toplevel.clone()]).collect();
                    engine.live.lock().unwrap().ran.begin(&agent, s(&v, "tool_use_id"), places, command, writes, now_ms());
                }
            }
            if context.is_empty() && !hold {
                context = deliver_for(engine, &agent, 4, Some(&focus));
            }
        }
        "PostToolUse" => {
            engine.live.lock().unwrap().ran.end(&agent, s(&v, "tool_use_id"), now_ms());
            let mut seen: Held = vec![];
            let command = shell_command(&input);
            let checked = command.as_ref().and_then(|c| crate::broken::outcome(engine, &agent, c, &cwd, &input, &resp));
            if let Some(o) = &checked {
                // (the scan knows whether anything was changed there)
                engine.live.lock().unwrap().checks.entry(o.at.toplevel.clone()).or_default().push(o.clone());
                engine.request_scan(&o.at.toplevel);
            }
            if let Some(i) = &info {
                // (a call that failed read and wrote no file)
                let named = paths.iter().filter(|_| !failed_call).map(|(p, w)| (p.clone(), *w));
                let read = shell_command(&input).map(|cmd| shell_reads(&cmd)).unwrap_or_default().into_iter().map(|p| (p, false));
                let files: Vec<(String, bool)> = named.chain(read).filter_map(|(p, w)| Some((git::rel_path(i, &p, &cwd)?, w))).collect();
                seen.extend(files.iter().filter(|(_, write)| *write).map(|(rel, _)| held(engine, i, rel)));
                bodies.extend(observe(engine, &agent, i, files));
                if shell_command(&input).is_some() {
                    // shell commands may write anything: let the scanner diff the worktree now
                    engine.request_scan(&i.toplevel);
                } else if tool == "apply_patch" {
                    engine.request_scan(&i.toplevel);
                }
            }
            if failure.is_some() {
                // (a plan that was refused is no plan)
            } else if tool == "TaskCreate" || tool == "TaskUpdate" {
                plan_step(engine, &crate::callers::session_agent(engine, &agent), &tool, &input, &resp);
            } else if let Some(plan) = plan_items(&input) {
                bodies.push(Body::Intention { agent: agent.clone(), text: String::new(), resources: vec![], source: "plan".into(), plan });
            }
            if std::env::var("STATE_DEBUG").is_ok() {
                eprintln!("hook {kind} {hook} {tool} paths={paths:?} info={} bodies={}", info.is_some(), bodies.iter().map(|b| b.kind()).collect::<Vec<_>>().join(","));
            }
            // a subagent handing its result back is done (Claude Code sends no SubagentStop for it)
            if sub.is_some() && tool == "SubagentHandback" {
                bodies.push(Body::AgentState { agent: agent.clone(), status: "ended".into() });
            }
            if let (Err(_), Some(i)) = (engine.commit(&agent, idem, bodies), &info) {
                // (the scan finds the edit once the log takes it)
                unsee(engine, i, seen);
                engine.request_scan(&i.toplevel);
            }
            if !hold {
                context = deliver_for(engine, &agent, 4, Some(&focus));
                let command = command.unwrap_or_default();
                let note = if let Some(place) = failure.as_ref().and_then(|_| code_run(engine, &command, &cwd)) {
                    // tests that fail in a shared folder may fail for what the others have half done
                    unfinished_note(engine, &agent, &place, "failure").map(|n| format!("{n} They may be why this failed."))
                } else {
                    // (an agent whose CLI shows nothing before a call hears it here)
                    git_work(engine, &command, &cwd).filter(|(verb, _)| verb == "status" || verb == "add").and_then(|(_, place)| commit_note(engine, &agent, &place))
                };
                // a command may have moved HEAD to a commit that is broken, or found it broken
                let at = checked.as_ref().map(|o| &o.at).or(info.as_ref()).filter(|_| !command.is_empty());
                let broken = at.and_then(|i| crate::broken::news(engine, &agent, i, checked.as_ref()));
                for note in broken.into_iter().chain(note) {
                    context = format!("{context}{}[state] {note}", if context.is_empty() { "" } else { "\n" });
                }
            }
        }
        "Stop" | "SubagentStop" => {
            engine.live.lock().unwrap().ran.close(&agent, now_ms());
            if hook == "Stop" {
                bodies.extend(decision_nudge(engine, &agent));
                bodies.push(Body::AgentState { agent: agent.clone(), status: "idle".into() });
            } else if sub.is_some() {
                // the subagent finished its job: it will not act again
                bodies.push(Body::AgentState { agent: agent.clone(), status: "ended".into() });
            }
            let _ = engine.commit(&agent, None, bodies);
            let tp = s(&v, "transcript_path");
            if !tp.is_empty() {
                engine.submit_semantic(crate::semantic::Job { agent: agent.clone(), transcript: tp.to_string() });
            }
        }
        "SessionEnd" => {
            engine.live.lock().unwrap().plans.remove(&agent);
            bodies.push(Body::AgentState { agent: agent.clone(), status: "ended".into() });
            let _ = engine.commit(&agent, None, bodies);
        }
        "SubagentStart" => {
            let met = first_met(engine, &bodies);
            let _ = engine.commit(&agent, None, bodies);
            context = crate::handover::for_a_subagent(engine, &agent, met.as_ref());
        }
        // a step with nothing to record (an Antigravity model call): only pick up news
        "Notify" => {
            let _ = engine.commit(&agent, None, bodies);
            if !hold {
                context = deliver_for(engine, &agent, 4, Some(&focus));
            }
        }
        _ => {
            let _ = engine.commit(&agent, None, bodies);
        }
    }
    // cut off from the team: said while it lasts, once per quiet period
    if !hold && (hook == "UserPromptSubmit" || hook == "PostToolUse") {
        if let Some(cut) = engine.cut_off() {
            let (key, now) = (format!("cut off:{agent}"), now_ms());
            let mut live = engine.live.lock().unwrap();
            if live.warned.get(&key).map(|t| now - t > quiet_ms()).unwrap_or(true) {
                live.warned.insert(key, now);
                context = format!("[state] {cut}\n{context}").trim_end().to_string();
            }
        }
    }
    if first_step {
        let brief = crate::handover::for_a_subagent(engine, &agent, None);
        context = [brief, context].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
    }
    // the human's own assistant also hears what happened among the others, to pass on
    if !hold {
        let news = crate::feed::for_hook(engine, &agent, &hook, &tool, &cwd);
        if !news.is_empty() {
            context = if context.is_empty() { news } else { format!("{context}\n\n{news}") };
        }
    } else if crate::feed::opens_seat(&tool) {
        crate::feed::register(engine, &agent, &cwd);
    }
    engine.live.lock().unwrap().record_latency(t0.elapsed().as_micros() as u64);
    reply(&event, &context)
}

/// The commands of a shell line, each with the folder it runs in (`cd ../shop && npm test`).
pub(crate) fn commands_in(cmd: &str, cwd: &str) -> Vec<(std::path::PathBuf, Vec<String>)> {
    let mut dir = std::path::PathBuf::from(cwd);
    let mut out = Vec::new();
    for seg in shell_segments(&strip_heredocs(cmd)) {
        if seg[0] == "cd" {
            dir = dir.join(seg.get(1).map(String::as_str).unwrap_or("~"));
        } else {
            out.push((dir.clone(), seg));
        }
    }
    out
}

/// The git command in a shell line that shows, takes or throws away what is changed in a folder:
/// its verb and that folder (`cd ../shop && git commit`, `git -C ../shop commit`).
fn git_work(engine: &Engine, cmd: &str, cwd: &str) -> Option<(String, String)> {
    for (dir, seg) in commands_in(cmd, cwd) {
        let mut words = seg.iter().skip_while(|w| w.contains('=')).map(|w| w.as_str());
        if words.next() != Some("git") {
            continue;
        }
        let mut at = dir;
        while let Some(w) = words.next() {
            match w {
                "-C" => at = at.join(words.next()?),
                "-c" => drop(words.next()),
                "add" | "commit" | "status" | "stash" | "checkout" | "switch" | "restore" | "reset" | "clean" => return Some((w.into(), engine.git_info(&at.to_string_lossy())?.toplevel)),
                w if w.starts_with('-') => {}
                _ => break,
            }
        }
    }
    None
}

/// A command that runs the project's code or checks it, from the program on (`CI=1 timeout -k 5 60
/// npm test` is `npm test`).
pub(crate) fn runs_code(seg: &[String]) -> Option<&[String]> {
    const RUN: &[&str] = &["npm", "npx", "pnpm", "yarn", "bun", "deno", "node", "tsc", "jest", "vitest", "cargo", "go", "make", "just", "pytest", "python", "python3", "tox", "uv", "ruff", "mypy", "mvn", "gradle", "gradlew", "dotnet", "rspec", "rake", "bundle", "mix", "phpunit", "swift", "zig", "ctest", "bazel"];
    let before = |w: &str| w.contains('=') || w.starts_with('-') || w.starts_with(|c: char| c.is_ascii_digit()) || matches!(w, "timeout" | "time" | "env" | "nice");
    let at = seg.iter().position(|w| !before(w))?;
    RUN.contains(&seg[at].rsplit('/').next().unwrap_or(&seg[at])).then(|| &seg[at..])
}

/// The folder where a command runs the project's code or checks it, so that it can fail for what
/// is in it.
fn code_run(engine: &Engine, cmd: &str, cwd: &str) -> Option<String> {
    let (dir, _) = commands_in(cmd, cwd).into_iter().find(|(_, seg)| runs_code(seg).is_some())?;
    Some(engine.git_info(&dir.to_string_lossy())?.toplevel)
}

fn commit_note(engine: &Engine, agent: &str, place: &str) -> Option<String> {
    unfinished_note(engine, agent, place, "commit").map(|n| format!("{n} Commands that take everything (git add -A, commit -a, stash, reset --hard) take these too."))
}

/// Whose unfinished edits are in the folder besides the agent's own, as one line. Each is said once
/// per quiet period for each reason to say it.
fn unfinished_note(engine: &Engine, agent: &str, place: &str, reason: &str) -> Option<String> {
    let now = now_ms();
    let mut all = engine.read(|st| crate::overlap::unfinished_by_others(st, agent, place, now));
    let mut live = engine.live.lock().unwrap();
    all.retain(|(file, who, ..)| {
        let key = format!("{agent}\u{1}{reason}\u{1}{file}\u{1}{who}");
        let fresh = live.warned.get(&key).map(|t| now - t > quiet_ms()).unwrap_or(true);
        if fresh {
            live.warned.insert(key, now);
        }
        fresh
    });
    if all.is_empty() {
        return None;
    }
    let mut list: Vec<String> = all.iter().take(5).map(|(file, who, at, mine)| format!("{} ({who}, {}{})", name(file, 200), crate::overlap::ago(now - at), if *mine { "; you edited it too" } else { "" })).collect();
    if all.len() > 5 {
        list.push(format!("and {} more", all.len() - 5));
    }
    Some(format!("Uncommitted in this folder and not yours: {}.", list.join(", ")))
}

/// Leases of this agent's family that are past half their time: renewed from now. Asked at most
/// once per 30 s per claim from this machine (an edge sees its own renewal only after a round trip).
fn renewals(engine: &Engine, agent: &str, kind: &str, session: &str) -> Vec<Body> {
    let now = engine.now();
    let family = session.split('/').next().unwrap_or(session);
    // a lock someone is waiting for is not renewed: it runs out unless its holder releases it first;
    // nor is one that ran out (`locktable::renews`)
    let waited = |c: &crate::model::Claim| c.waiters.values().any(|t| now - *t < 10 * 60_000);
    let lease = crate::engine::lease_ms();
    let due: Vec<(String, Ms)> = engine.read(|st| {
        let mut due: Vec<(String, Ms)> = st.claims.values().filter(|c| st.in_family(&c.agent, kind, family) && crate::locktable::renews(c.lease_ms, c.expires, now, waited(c))).map(|c| (c.id.clone(), c.lease_ms)).collect();
        // a task is held on a lease too, which runs from the last thing its session did that the
        // log knows of: a step that leaves no other mark there (a test run, a file read again)
        // renews it like a lock
        if due.is_empty() {
            let task = st.tasks.values().find(|t| (t.status == "claimed" || t.status == "blocked") && t.holder().map(|h| st.in_family(h, kind, family)).unwrap_or(false));
            due.extend(task.filter(|_| st.agents.values().filter(|a| st.in_family(&a.id, kind, family)).all(|a| a.last_seen < now - lease / 2)).map(|t| (t.id.clone(), lease)));
        }
        due
    });
    if due.is_empty() {
        return vec![];
    }
    let mut live = engine.live.lock().unwrap();
    live.renewed.retain(|_, t| now - *t < 10 * 60_000);
    due.into_iter()
        .filter(|(id, _)| {
            let fresh = live.renewed.get(id).map(|t| now - t > 30_000).unwrap_or(true);
            if fresh {
                live.renewed.insert(id.clone(), now);
            }
            fresh
        })
        .map(|(id, lease)| Body::ClaimRenewed { id, agent: agent.to_string(), expires: now + lease })
        .collect()
}

/// A tool call is a sign of life as a hook is: agents without hooks have no other.
pub fn alive(engine: &Engine, agent: &str) {
    let me = engine.read(|st| st.agents.get(agent).filter(|a| a.status != "ended").map(|a| (a.kind.clone(), a.session.clone())));
    if let Some((kind, session)) = me {
        let _ = engine.commit(agent, None, renewals(engine, agent, &kind, &session));
    }
}

/// Agents record decisions themselves; this only reminds them. If during the turn that just ended
/// the agent changed a public API and recorded no decision, its next step carries
/// a [check] asking whether there is a choice the others should follow.
fn decision_nudge(engine: &Engine, agent: &str) -> Vec<Body> {
    engine.read(|st| {
        let Some(start) = st.agents.get(agent).and_then(|a| a.intention.as_ref()).map(|i| i.ts) else { return vec![] };
        let changed: Vec<String> = st.contract_changes.keys().filter(|r| st.changes_of(r).any(|c| c.agent.as_deref() == Some(agent) && c.ts >= start && c.stands())).map(|r| short(r)).collect();
        let decided = st.decisions.values().any(|d| d.by == agent && d.created >= start);
        if decided || changed.is_empty() {
            return vec![];
        }
        let text = format!("This turn you changed the public API of {} and recorded no decision. A choice others should follow: state_decide (one line why); something durable you learned about the code: state_remember.", changed.join(", "));
        vec![crate::reactor::notify(agent, "nudge", "warn", text, vec![], format!("nudge:{agent}:{start}"))]
    })
}

/// An agent this step introduces, on an edge: its replica learns of it only when the cloud has
/// answered, and the briefing goes out now.
fn first_met(engine: &Engine, bodies: &[Body]) -> Option<Agent> {
    engine.follower.lock().unwrap().as_ref()?;
    bodies.iter().find_map(|b| match b {
        Body::AgentSeen { agent, kind, name, session, cwd, repo, worktree, branch } => Some(Agent { id: agent.clone(), kind: kind.clone(), name: name.clone(), session: session.clone(), cwd: cwd.clone(), repo: repo.clone(), worktree: worktree.clone(), branch: branch.clone(), ..Default::default() }),
        _ => None,
    })
}

/// Session-start briefing: the smallest picture of the shared environment an agent needs.
fn briefing(engine: &Engine, agent: &str, met: Option<&Agent>) -> String {
    let body = briefing_for(engine, agent, met, 8, BRIEFING_MAX);
    let pending = deliver_within(engine, agent, 5, 3_500, None);
    if pending.is_empty() {
        body
    } else {
        format!("{body}\n{pending}")
    }
}

/// The briefing without delivering anything (safe for anyone to read).
#[cfg(test)]
pub fn briefing_text(engine: &Engine, agent: &str) -> String {
    briefing_sized(engine, agent, 8, BRIEFING_MAX)
}

/// The briefing with room for `rows` agents and locks, cut to `max` bytes (state_overview asks
/// for more than the session-start briefing gets).
pub fn briefing_sized(engine: &Engine, agent: &str, rows: usize, max: usize) -> String {
    briefing_for(engine, agent, None, rows, max)
}

fn briefing_for(engine: &Engine, agent: &str, met: Option<&Agent>, rows: usize, max: usize) -> String {
    let now = now_ms();
    let cut_off = engine.cut_off();
    engine.read(|st| {
        let me = st.agents.get(agent).or(met);
        let repo = me.and_then(|a| a.repo.clone());
        // a workspace can hold several repositories: the agent gets its own and what is shared,
        // and only a count of the rest (all of it is the rest to an agent outside any repository).
        // The human gets everything.
        let here = |resources: &[String], agents: &[&String]| me.is_none() || st.concerns(repo.as_deref().unwrap_or(""), resources, agents.iter().copied());
        let mut elsewhere: Vec<String> = Vec::new();
        let mut left_out = |n: usize, one: &str| {
            if n > 0 {
                elsewhere.push(format!("{n} {one}{}", if n == 1 { "" } else { "s" }));
            }
        };
        let alone = !st.active_agents().any(|a| a.id != agent && !st.same_family(&a.id, agent));
        let company = if alone { "No other agent works now; those that come later find what you leave through the state_* tools" } else { "Other agents work in parallel; coordinate through the state_* tools" };
        let mut out = vec![format!("[state] Shared workspace v{} — you are {} ({agent}). {company} (MCP server \"state\"). Leave what others need: a choice others should follow → state_decide (one line why); a durable fact about the code → state_remember; what you are about to change → state_intend; something git cannot merge (a migration number, a lockfile, a generated file, a shared database) → state_claim first. Code files need no lock: pull before you push.", st.version, met.filter(|_| !st.agents.contains_key(agent)).map(|m| m.name.clone()).unwrap_or_else(|| st.agent_label(agent)))];
        out.extend(cut_off);
        // (each line gives its share of the room: one long title or name must not push out the rest)
        const SHARE: usize = 160;
        // a decision or a note that names files is about those files, whoever wrote it
        let (mut decisions, other): (Vec<&Decision>, Vec<&Decision>) = st.decisions.values().filter(|d| d.status == "active").partition(|d| if d.scope.is_empty() { here(&[], &[&d.by]) } else { here(&d.scope, &[]) });
        left_out(other.len(), "decision");
        decisions.sort_by_key(|d| std::cmp::Reverse(d.created));
        // what the human decided comes before anything another agent wrote
        let (theirs, decisions): (Vec<&Decision>, Vec<&Decision>) = decisions.into_iter().partition(|d| crate::reactor::is_operator(&d.by));
        if !theirs.is_empty() {
            let lines = crate::replies::rows(theirs.iter().map(|d| format!("- {} {}", d.id, quote_to(&d.title, SHARE))).collect(), 8);
            out.push(format!("Your human decided:\n{}", lines.join("\n")));
        }
        if let Some(last) = me.filter(|a| !a.is_subagent()).and_then(|me| crate::handover::from_the_last(st, me, now)) {
            out.push(last);
        }
        // with many agents the briefing names the few that matter to this one (same folder or
        // branch, the files it said it will work on) and counts the rest: it must stay short
        let mine: Vec<String> = me.and_then(|a| a.intention.as_ref()).map(|i| i.resources.clone()).unwrap_or_default();
        let (wt, branch) = (me.and_then(|a| a.worktree.clone()), me.and_then(|a| a.branch.clone()));
        let (others, other): (Vec<&Agent>, Vec<&Agent>) = st.active_agents().filter(|a| a.id != agent && !st.same_family(&a.id, agent)).partition(|a| me.is_none() || a.repo == repo);
        left_out(other.len(), "agent");
        let mut others: Vec<(u8, Ms, String)> = others
            .into_iter()
            .map(|a| {
                let near = a.intention.as_ref().map(|i| i.resources.iter().any(|r| mine.contains(r))).unwrap_or(false);
                let rank = if wt.is_some() && a.worktree == wt { 0 } else if near { 1 } else if branch.is_some() && a.branch == branch { 2 } else { 3 };
                let what = a.intention.as_ref().map(|i| format!(": {}", quote_to(&i.text, 100))).unwrap_or_default();
                let quiet = if a.last_seen < now - 5 * 60_000 { format!(", last step {}", crate::handover::ago(now - a.last_seen)) } else { String::new() };
                (rank, a.last_seen, format!("- {} [{}{}]{}{}", st.agent_label(&a.id), a.status, quiet, a.branch.as_ref().map(|b| format!(" on {}", name(b, 100))).unwrap_or_default(), what))
            })
            .collect();
        others.sort_by_key(|(rank, seen, _)| (*rank, std::cmp::Reverse(*seen)));
        if !others.is_empty() {
            // (of more than fit, those who share nothing with it only show what is going on)
            let n = others.len();
            let near = others.iter().filter(|x| x.0 < 3).count();
            let shown = if n > rows && rows < OVERVIEW_ROWS { near.clamp(3, rows) } else { rows };
            let mut lines: Vec<String> = others.into_iter().take(shown).map(|x| x.2).collect();
            if n > shown {
                lines.push(format!("- … and {} more agents ({})", n - shown, if rows < OVERVIEW_ROWS { "state_overview lists more" } else { "the dashboard lists them all" }));
            }
            out.push(format!("Agents ({n}):\n{}", lines.join("\n")));
        }
        // news may have come before this session did: the state of its own branch is always current
        if let Some(w) = wt.as_ref().and_then(|w| st.worktrees.get(w)).filter(|w| w.trial.as_ref().map(|t| !t.files.is_empty()).unwrap_or(false)) {
            out.push(crate::reactor::diverged(w));
        }
        let mut claims: Vec<(bool, String)> = st.claims.values().filter(|c| c.agent != agent && !st.same_family(&c.agent, agent))
            // what is not a file (a database, a staging slot) is shared by every repository
            .filter(|c| !c.resource.starts_with("file:") || here(std::slice::from_ref(&c.resource), &[]))
            .map(|c| (!mine.contains(&c.resource), format!("- {} {} by {}{}", crate::engine::short_to(&c.resource, SHARE), c.mode, st.agent_label(&c.agent), because_to(&c.reason, SHARE)))).collect();
        claims.sort();
        if !claims.is_empty() {
            let n = claims.len();
            let mut lines: Vec<String> = claims.into_iter().take(rows).map(|x| x.1).collect();
            if n > rows {
                lines.push(format!("- … and {} more (an edit to a locked file is refused with who holds it)", n - rows));
            }
            out.push(format!("Claimed ({n}):\n{}", lines.join("\n")));
        }
        let (mut open, other): (Vec<&Conflict>, Vec<&Conflict>) = st.conflicts.values().filter(|c| c.status == "open").partition(|c| here(&c.resources, &c.agents.iter().collect::<Vec<_>>()));
        left_out(other.len(), "open conflict");
        open.sort_by_key(|c| (!c.agents.iter().any(|a| a == agent), std::cmp::Reverse(c.created)));
        let titles: Vec<&str> = open.iter().map(|c| c.title.as_str()).collect();
        let causes: Vec<String> = crate::replies::by_cause(&titles).into_iter().map(|(at, text)| format!("- {} {text}", open[at[0]].id)).collect();
        if !causes.is_empty() {
            out.push(format!("Open conflicts:\n{}", crate::replies::rows(causes, 5).join("\n")));
        }
        let (tasks, other): (Vec<&Task>, Vec<&Task>) = st.tasks.values().filter(|t| t.status == "open" || t.status == "claimed" || t.status == "blocked").partition(|t| t.assignee.as_deref() == Some(agent) || here(&t.resources, &t.assignee.iter().chain([&t.created_by]).collect::<Vec<_>>()));
        left_out(other.len(), "task");
        let tasks = crate::replies::rows(tasks.iter().map(|t| format!("- {} [{}] {}{}", t.id, t.status, quote_to(&t.title, SHARE), t.assignee.as_ref().map(|a| format!(" → {}", st.agent_label(a))).unwrap_or_default())).collect(), 8);
        if !tasks.is_empty() {
            out.push(format!("Tasks:\n{}", tasks.join("\n")));
        }
        let ds = crate::replies::rows(decisions.iter().map(|d| format!("- {} {} by {}", d.id, quote_to(&d.title, SHARE), st.agent_label(&d.by))).collect(), 6);
        if !ds.is_empty() {
            out.push(format!("Decisions of agents:\n{}", ds.join("\n")));
        }
        let (mut mems, other): (Vec<&Memory>, Vec<&Memory>) = st.memories.values().filter(|m| m.live()).partition(|m| {
            let files: Vec<String> = m.anchors.iter().map(|a| a.resource.clone()).collect();
            if files.is_empty() { here(&[], &m.provenance.iter().collect::<Vec<_>>()) } else { here(&files, &[]) }
        });
        left_out(other.len(), "note");
        mems.sort_by(|a, b| crate::memory::prior(b, now).partial_cmp(&crate::memory::prior(a, now)).unwrap_or(std::cmp::Ordering::Equal));
        let ms = crate::replies::rows(mems.iter().map(|m| format!("- {} {}{}", m.id, quote_to(&m.title, SHARE), if m.status == "stale" { " (STALE: verify)" } else { "" })).collect(), 6);
        if !ms.is_empty() {
            out.push(format!("Knowledge:\n{}", ms.join("\n")));
        }
        if !elsewhere.is_empty() {
            out.push(format!("Other repositories in this workspace: {} (state_recall finds their decisions and notes).", elsewhere.join(", ")));
        }
        // Claude Code moves hook context over 10,000 characters to a file and shows the agent a
        // preview, so the briefing (and the news delivered with it) must stay well under that
        fit(out.join("\n"), max)
    })
}

/// Agents and locks that state_overview lists.
pub const OVERVIEW_ROWS: usize = 16;
const BRIEFING_MAX: usize = 6_000;

/// How many characters of news one answer carries (one message may be `words::MESSAGE` long).
const NEWS_MAX: usize = 8_000;

/// Cut text to at most `max` bytes at a line boundary, saying where the rest is.
fn fit(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = text[..end].rfind('\n').unwrap_or(0);
    format!("{}\n… (cut to fit; state_overview has the rest)", &text[..cut])
}

#[cfg(test)]
mod fit_tests {
    #[test]
    fn a_briefing_is_cut_between_characters() {
        let text = "Перенести корзину на новую схему\n- задача 日本 🚀\n".repeat(6);
        for max in 0..text.len() + 2 {
            let cut = super::fit(text.clone(), max);
            assert!(cut == text || text.starts_with(cut.split("\n… (cut").next().unwrap()), "{max}");
        }
    }
}
