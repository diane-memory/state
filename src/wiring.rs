//! State's hooks and MCP servers in the configs of the agents on this machine: Claude Code, Codex,
//! Grok Build, Antigravity.
//!
//! Config files are only ever extended: other hooks and MCP servers stay untouched, and the
//! first change to a file keeps a `<file>.before-state` copy.

use crate::daemon::{exe, run};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

fn hook_cmd(kind: &str) -> String {
    let q = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"));
    let hook = exe().with_file_name("state-hook");
    if hook.exists() {
        format!("{} {kind}", q(&hook))
    } else {
        format!("{} hook {kind}", q(&exe()))
    }
}

fn on_path(bin: &str) -> bool {
    std::env::var("PATH").unwrap_or_default().split(':').any(|d| Path::new(d).join(bin).is_file())
}

fn backup(path: &Path) -> std::io::Result<()> {
    let b = PathBuf::from(format!("{}.before-state", path.display()));
    if path.exists() && !b.exists() {
        // half a copy is none
        std::fs::copy(path, &b).inspect_err(|_| drop(std::fs::remove_file(&b)))?;
    }
    Ok(())
}

/// A missing or empty file reads as `{}`. A file we cannot read or parse (comments, trailing
/// commas, a half-written file) is an error: State never rewrites what it could not read.
fn read_json(path: &Path) -> Result<Value, String> {
    let left = |why: &str| format!("{} {why}, left it alone", path.display());
    let text = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(e) => return Err(left(&format!("cannot be read ({e})"))),
        Ok(s) => s,
    };
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_str(&text) {
        Ok(v @ Value::Object(_)) => Ok(v),
        Ok(_) => Err(left("is not a JSON object")),
        Err(_) => Err(left("is not plain JSON (a comment or a trailing comma?)")),
    }
}

/// Only what changed is written anew: the rest of the file keeps its order and formatting.
fn write_json(path: &Path, v: &Value, plan: &Plan) -> Result<(), String> {
    if plan.dry {
        return Ok(());
    }
    let e = |e: std::io::Error| format!("cannot write {}: {e}", path.display());
    // (what State is taken out of is no copy from before State: it made that file itself)
    if plan.add {
        backup(path).map_err(e)?;
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(e)?;
    }
    let was = std::fs::read_to_string(path).unwrap_or_default();
    std::fs::write(path, crate::keepjson::rewrite(&was, v)).map_err(|err| {
        // a full disk: back to what it was
        let _ = std::fs::write(path, was);
        e(err)
    })
}

/// Whether a hook command is State's: it runs `state-hook KIND` or `state hook KIND` (or this
/// binary's own name, if it has another).
fn is_ours(h: &Value) -> bool {
    let me = exe().file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let words: Vec<&str> = h["command"].as_str().unwrap_or("").split_whitespace().map(|w| w.trim_matches(['\'', '"']).rsplit('/').next().unwrap_or("")).collect();
    words.contains(&"state-hook") || words.windows(2).any(|w| w[1] == "hook" && (w[0] == "state" || w[0] == me))
}

/// An event's hook groups without State's own hooks. A group that also holds someone else's stays.
fn without_ours(groups: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for g in groups.as_array().into_iter().flatten() {
        let Some(hs) = g["hooks"].as_array().filter(|hs| hs.iter().any(is_ours)) else {
            out.push(g.clone());
            continue;
        };
        let rest: Vec<Value> = hs.iter().filter(|h| !is_ours(h)).cloned().collect();
        if !rest.is_empty() {
            let mut g = g.clone();
            g["hooks"] = json!(rest);
            out.push(g);
        }
    }
    out
}

/// Antigravity: `~/.gemini/config/hooks.json` maps hook names to definitions; ours is "state".
fn merge_antigravity_hooks(path: &Path, plan: &Plan) -> Result<bool, String> {
    let mut cfg = read_json(path)?;
    let cmd = hook_cmd("antigravity");
    let handler = json!({"type": "command", "command": cmd, "timeout": 5});
    let tools = json!([{"matcher": "*", "hooks": [handler.clone()]}]);
    let want = json!({"SessionStart": [handler.clone()], "PreInvocation": [handler.clone()], "PreToolUse": tools.clone(), "PostToolUse": tools, "Stop": [handler]});
    if plan.add && cfg["state"] == want {
        return Ok(false);
    }
    if plan.add {
        cfg["state"] = want;
    } else if cfg.as_object_mut().unwrap().remove("state").is_none() {
        return Ok(false);
    }
    write_json(path, &cfg, plan)?;
    Ok(true)
}

/// Grok Build (formerly Cursor): `~/.cursor/hooks.json`, `{"version": 1, "hooks": {event: [..]}}`.
fn merge_grok_hooks(path: &Path, plan: &Plan) -> Result<bool, String> {
    let mut cfg = read_json(path)?;
    let before = cfg.clone();
    if cfg["version"].is_null() && plan.add {
        cfg["version"] = json!(1);
    }
    if cfg["hooks"].is_null() {
        if !plan.add {
            return Ok(false);
        }
        cfg["hooks"] = json!({});
    }
    let events = ["sessionStart", "beforeSubmitPrompt", "preToolUse", "postToolUse", "afterFileEdit", "stop", "sessionEnd"];
    if !cfg["hooks"].as_object().is_some_and(|o| events.iter().all(|e| o.get(*e).is_none_or(|v| v.is_array()))) {
        return Err(format!("{} has hooks in a form State does not know, left it alone", path.display()));
    }
    for ev in events {
        let mut kept: Vec<Value> = cfg["hooks"][ev].as_array().cloned().unwrap_or_default().into_iter().filter(|h| !is_ours(h)).collect();
        if plan.add {
            kept.push(json!({"command": hook_cmd("grok"), "timeout": 5}));
        }
        if kept.is_empty() {
            cfg["hooks"].as_object_mut().unwrap().remove(ev);
        } else {
            cfg["hooks"][ev] = Value::Array(kept);
        }
    }
    if cfg == before {
        return Ok(false);
    }
    write_json(path, &cfg, plan)?;
    Ok(true)
}

/// Claude Code's and Codex's hooks file: add (or refresh) State's group for every event, or take it
/// out, keeping everyone else's hooks. Whether the file changed.
pub fn wire_hooks(path: &Path, kind: &str, plan: &Plan) -> Result<bool, String> {
    let by_hand = |e| if plan.add { format!("{e}; no hooks, so no news: fix the file and run this again, or run `{}` on {} by hand", hook_cmd(kind), events(kind).join(", ")) } else { e };
    let mut cfg = read_json(path).map_err(by_hand)?;
    if !merge_hooks(&mut cfg, kind, plan.add).map_err(|e| by_hand(format!("{} {e}, left it alone", path.display())))? {
        return Ok(false);
    }
    write_json(path, &cfg, plan)?;
    Ok(true)
}

/// The hooks State listens to.
fn events(kind: &str) -> &'static [&'static str] {
    // Claude Code also says when a subagent starts and ends, and reports a failed step apart
    const CLAUDE: &[&str] = &["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PostToolUseFailure", "SubagentStart", "SubagentStop", "Stop", "SessionEnd"];
    const NATIVE: &[&str] = &["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd"];
    if kind == "claude" { CLAUDE } else { NATIVE }
}

/// Claude Code asks State before what may be refused (edits, shell) and before State's own tools:
/// that hook says which subagent makes the call.
const CLAUDE_MATCHER: &str = "^(Write|Edit|MultiEdit|NotebookEdit|apply_patch|Bash|mcp__state__.*)$";

fn merge_hooks(cfg: &mut Value, kind: &str, add: bool) -> Result<bool, String> {
    let before = cfg["hooks"].clone();
    if before.is_null() && !add {
        return Ok(false);
    }
    let mut hooks = match &before {
        Value::Null => serde_json::Map::new(),
        Value::Object(o) if events(kind).iter().all(|e| o.get(*e).is_none_or(|v| v.is_array())) => o.clone(),
        _ => return Err("has hooks in a form State does not know".into()),
    };
    for &ev in events(kind) {
        let was = hooks.get(ev).cloned().unwrap_or(json!([]));
        let mut g = json!({"hooks": [{"type": "command", "command": hook_cmd(kind), "timeout": 3}]});
        if kind == "claude" && ev == "PreToolUse" {
            g["matcher"] = json!(CLAUDE_MATCHER);
        }
        let mut kept = without_ours(&was);
        if add {
            // already there: it keeps its place among the others
            if was.as_array().is_some_and(|w| w.contains(&g) && w.len() == kept.len() + 1) {
                continue;
            }
            kept.push(g);
        }
        if kept.is_empty() {
            hooks.remove(ev);
        } else {
            hooks.insert(ev.into(), Value::Array(kept));
        }
    }
    let after = Value::Object(hooks);
    if after == before {
        return Ok(false);
    }
    if !add && after == json!({}) {
        cfg.as_object_mut().map(|o| o.remove("hooks"));
    } else {
        cfg["hooks"] = after;
    }
    Ok(true)
}

pub fn merge_mcp(path: &Path, args: &[&str], plan: &Plan) -> Result<bool, String> {
    let mut cfg = read_json(path).map_err(|e| format!("{e}; add the server `state` ({} {}) by hand", exe().display(), args.join(" ")))?;
    let want = json!({"command": exe().to_string_lossy(), "args": args});
    let now = &cfg["mcpServers"]["state"];
    if plan.add && now["command"] == want["command"] && now["args"] == want["args"] {
        return Ok(false);
    }
    if plan.add {
        match &cfg["mcpServers"] {
            Value::Null => cfg["mcpServers"] = json!({}),
            Value::Object(_) => {}
            _ => return Err(format!("{} has MCP servers in a form State does not know, left it alone", path.display())),
        }
        // what a person added to it (an `env`) stays
        match cfg["mcpServers"]["state"].as_object_mut() {
            Some(s) => s.extend(want.as_object().cloned().unwrap_or_default()),
            None => cfg["mcpServers"]["state"] = want,
        }
    } else if let Some(m) = cfg["mcpServers"].as_object_mut() {
        if m.remove("state").is_none() {
            return Ok(false);
        }
        if m.is_empty() {
            cfg.as_object_mut().map(|o| o.remove("mcpServers"));
        }
    } else {
        return Ok(false);
    }
    write_json(path, &cfg, plan)?;
    Ok(true)
}

/// What to do to the agents' configs.
pub struct Plan {
    /// put State's hooks and servers in; false: take them out
    pub add: bool,
    /// only say what it would do
    pub dry: bool,
    /// the server of the person's own assistant too
    pub operator: bool,
}

/// One agent program on this machine, and how its wiring went.
#[derive(Default)]
pub struct Wired {
    pub name: &'static str,
    /// in place now (when unwiring: taken out)
    pub what: Vec<&'static str>,
    /// a dry run: what would be added
    pub todo: Vec<&'static str>,
    /// what did not work, or is left to the person
    pub notes: Vec<String>,
}

impl Wired {
    /// One part of the wiring: `Ok(true)` when it changed something.
    fn part(&mut self, plan: &Plan, what: &'static str, r: Result<bool, String>) -> bool {
        match r {
            Ok(true) if plan.dry => self.todo.push(what),
            Ok(changed) if plan.add || changed => self.what.push(what),
            Ok(_) => {}
            Err(e) => {
                self.notes.push(e);
                return false;
            }
        }
        true
    }

    /// The agent gets State's news and can be held: its hooks are in place.
    pub fn hears(&self) -> bool {
        self.what.contains(&"hooks")
    }

    /// An MCP server the agent's own CLI keeps. `there`: what its config says of it now.
    fn cli_mcp(&mut self, plan: &Plan, at: &Folder, cli: &str, server: &str, mode: &str, there: Option<Server>) {
        let what = if mode == "operator" { "operator MCP" } else { "MCP" };
        let e = exe().to_string_lossy().to_string();
        let moved = there.as_ref().filter(|s| plan.add && s.is_state_elsewhere());
        if plan.add == there.is_some() && moved.is_none() {
            self.part(plan, what, Ok(false));
            return;
        }
        // (the CLI knows no way to change one, and to take it out would lose what a person set in it)
        if let Some(s) = moved.filter(|s| s.more) {
            self.part(plan, what, Err(format!("{cli} mcp: the server {server} still runs {}. It has settings of yours: put {e} in its place yourself", s.command)));
            return;
        }
        if there.as_ref().is_some_and(|s| !plan.add && !s.ours) {
            self.notes.push(format!("{cli} mcp: the server {server} runs something else than State, left it alone"));
            return;
        }
        let scope: &[&str] = if cli == "claude" { &["--scope", "user"] } else { &[] };
        let (add, remove) = ([&["mcp", "add"], scope, &[server, "--", &e, "mcp", mode]].concat(), [&["mcp", "remove"], scope, &[server]].concat());
        let steps = match (plan.add, moved) {
            (true, None) => vec![add],
            (true, Some(_)) => vec![remove, add],
            (false, _) => vec![remove],
        };
        let done = match on_path(cli) {
            false => 0,
            true if plan.dry => steps.len(),
            true => steps.iter().take_while(|args| run(at.for_cli(Command::new(cli).args(*args)))).count(),
        };
        let by_hand = || steps[done..].iter().map(|args| format!("{cli} {}", args.join(" "))).collect::<Vec<_>>().join(" && ");
        let r = if done == steps.len() { Ok(true) } else { Err(format!("{} the MCP server with: {}", if plan.add { "add" } else { "remove" }, by_hand())) };
        self.part(plan, what, r);
    }
}

/// An MCP server in the config of Claude Code or Codex.
struct Server {
    command: String,
    /// a person set more in it than State does
    more: bool,
    /// it runs State, maybe behind a launcher; else it only has the same name
    ours: bool,
}

fn runs_state(args: &Value, mode: &str) -> bool {
    args.as_array().is_some_and(|a| a.ends_with(&[json!("mcp"), json!(mode)]))
}

impl Server {
    /// State's program where it was before it moved. (`state` without a path is found wherever it
    /// is, and a launcher in front of it is the person's own.)
    fn is_state_elsewhere(&self) -> bool {
        let (it, me) = (Path::new(&self.command), exe());
        it.is_absolute() && it != me && std::fs::canonicalize(it).ok() != std::fs::canonicalize(&me).ok() && (it.file_name() == me.file_name() || it.ends_with("state"))
    }

    fn in_claude(config: &Value, server: &str, mode: &str) -> Option<Server> {
        let s = config["mcpServers"][server].as_object()?;
        let args = s.get("args").unwrap_or(&Value::Null);
        let more = s.iter().any(|(k, v)| !["type", "command", "args"].contains(&k.as_str()) && *v != json!({})) || *args != json!(["mcp", mode]);
        Some(Server { command: s.get("command").and_then(|c| c.as_str()).unwrap_or("").to_string(), more, ours: runs_state(args, mode) })
    }

    /// (Codex writes a table of its own for each server.)
    fn in_codex(toml: &str, server: &str, mode: &str) -> Option<Server> {
        let heads = [format!("[mcp_servers.{server}]"), format!("[mcp_servers.\"{server}\"]")];
        let mut lines = toml.lines().map(str::trim);
        lines.find(|l| heads.iter().any(|h| l.starts_with(h.as_str())))?;
        let own = |l: &&str| !l.starts_with('[');
        let set: Vec<(&str, &str)> = lines.clone().take_while(own).filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim(), v.trim())).collect();
        let command = set.iter().find(|(k, _)| *k == "command").map(|(_, v)| serde_json::from_str(v).unwrap_or(v.trim_matches('\'').to_string())).unwrap_or_default();
        let below = heads.map(|h| h.replace(']', "."));
        let args = set.iter().find(|(k, _)| *k == "args").and_then(|(_, v)| serde_json::from_str::<Value>(&v.replace('\'', "\"")).ok());
        // (a list over several lines is not read)
        let ours = args.as_ref().is_none_or(|a| runs_state(a, mode));
        let more = set.iter().any(|(k, _)| !["command", "args"].contains(k)) || args != Some(json!(["mcp", mode])) || lines.any(|l| below.iter().any(|b| l.starts_with(b.as_str())));
        Some(Server { command, more, ours })
    }
}

/// The settings folders that were wired because a variable named them: `VAR=/folder`, one a line.
fn folders_file() -> PathBuf {
    crate::address::usual_dir().join("agent-folders")
}

fn remembered() -> Vec<(String, PathBuf)> {
    let text = std::fs::read_to_string(folders_file()).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once('=')).map(|(v, d)| (v.to_string(), PathBuf::from(d))).collect()
}

/// A folder an agent keeps its settings in.
struct Folder {
    at: PathBuf,
    /// the variable that names another folder than the usual one
    var: &'static str,
    named: bool,
}

impl Folder {
    /// The usual one, and the one `var` names in this shell: agents started here read that one, and
    /// those started from a desktop the usual one. Those another shell named to an earlier `state up`
    /// too: they have hooks to put right, or to take out. None: this agent is not on this machine.
    fn of(cli: &str, var: &'static str, usual: &str) -> Vec<Folder> {
        let usual = home().join(usual);
        let named = std::env::var_os(var).filter(|d| !d.is_empty()).map(PathBuf::from).filter(|d| *d != usual);
        let there = usual.exists() || named.is_none() && on_path(cli);
        let named = named.map(|d| std::path::absolute(&d).unwrap_or(d));
        let earlier = remembered().into_iter().filter(|(v, d)| v == var && d.exists() && Some(d) != named.as_ref()).map(|(_, d)| d);
        let others: Vec<Folder> = named.clone().into_iter().chain(earlier).map(|at| Folder { at, var, named: true }).collect();
        there.then_some(Folder { at: usual, var, named: false }).into_iter().chain(others).collect()
    }

    /// For the next `state up` or `state down --unwire`, whose shell may not name this folder.
    fn remember(&self, plan: &Plan) {
        let mut all = remembered();
        let me = (self.var.to_string(), self.at.clone());
        if plan.dry || !self.named || plan.add == all.contains(&me) {
            return;
        }
        all.retain(|f| *f != me && f.1.exists());
        all.extend(plan.add.then_some(me));
        let text: String = all.iter().map(|(v, d)| format!("{v}={}\n", d.display())).collect();
        let _ = if text.is_empty() { std::fs::remove_file(folders_file()) } else { std::fs::write(folders_file(), text) };
    }

    fn for_cli<'a>(&self, c: &'a mut Command) -> &'a mut Command {
        if self.named { c.env(self.var, &self.at) } else { c.env_remove(self.var) }
    }

    fn notes(&self) -> Vec<String> {
        self.named.then(|| format!("in {} ({})", self.at.display(), self.var)).into_iter().collect()
    }
}

/// Every agent program found here: hooks and MCP servers in its global config, for every repository
/// and worktree at once.
pub fn agents(plan: &Plan) -> Vec<Wired> {
    let h = home();
    let app = |a: &str| Path::new("/Applications").join(a).exists();
    let mut out = Vec::new();

    // Claude Code: global hooks in ~/.claude/settings.json, MCP at user scope
    for f in Folder::of("claude", "CLAUDE_CONFIG_DIR", ".claude") {
        let mut w = Wired { name: "Claude Code", notes: f.notes(), ..Default::default() };
        w.part(plan, "hooks", wire_hooks(&f.at.join("settings.json"), "claude", plan));
        let user = read_json(&if f.named { f.at.join(".claude.json") } else { h.join(".claude.json") }).unwrap_or(json!({}));
        for (server, mode, wanted) in [("state", "claude", true), ("state-operator", "operator", plan.operator)] {
            if wanted || !plan.add {
                w.cli_mcp(plan, &f, "claude", server, mode, Server::in_claude(&user, server, mode));
            }
        }
        f.remember(plan);
        out.push(w);
    }

    // Codex: global hooks in ~/.codex/hooks.json (approved once in its TUI), MCP in config.toml
    for f in Folder::of("codex", "CODEX_HOME", ".codex") {
        let mut w = Wired { name: "Codex", notes: f.notes(), ..Default::default() };
        let r = wire_hooks(&f.at.join("hooks.json"), "codex", plan);
        if plan.add && !plan.dry && r == Ok(true) {
            w.notes.push("approve the new hooks once in Codex: /hooks".into());
        }
        w.part(plan, "hooks", r);
        // the operator server too, so that a person who runs the agents from Codex hears about them
        let toml = std::fs::read_to_string(f.at.join("config.toml")).unwrap_or_default();
        for (server, mode, wanted) in [("state", "codex", true), ("state-operator", "operator", plan.operator)] {
            if wanted || !plan.add {
                w.cli_mcp(plan, &f, "codex", server, mode, Server::in_codex(&toml, server, mode));
            }
        }
        f.remember(plan);
        out.push(w);
    }

    // Grok Build (formerly Cursor): hooks in ~/.cursor/hooks.json, MCP in ~/.cursor/mcp.json
    if on_path("cursor") || h.join(".cursor").exists() || app("Cursor.app") || app("Grok Build.app") {
        let mut w = Wired { name: "Grok Build", ..Default::default() };
        w.part(plan, "hooks", merge_grok_hooks(&h.join(".cursor/hooks.json"), plan));
        w.part(plan, "MCP", merge_mcp(&h.join(".cursor/mcp.json"), &["mcp", "grok"], plan));
        out.push(w);
    }

    // Antigravity (IDE, 2.0 and CLI share ~/.gemini/config/mcp_config.json)
    if h.join(".gemini/antigravity").exists() || app("Antigravity.app") || on_path("agy") {
        let mut w = Wired { name: "Antigravity", ..Default::default() };
        w.part(plan, "hooks", merge_antigravity_hooks(&h.join(".gemini/config/hooks.json"), plan));
        w.part(plan, "MCP", merge_mcp(&h.join(".gemini/config/mcp_config.json"), &["mcp", "antigravity"], plan));
        out.push(w);
    }
    out
}
