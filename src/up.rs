//! `state up`: one command from install to working. Starts the daemon in the background (a login
//! service on macOS and Linux), finds the agents on this machine and wires them globally (every
//! repository and worktree at once), scans the current repository and shows what State already
//! understands about it. `state down` reverses it.
//!
//! Config files are only ever extended: other hooks and MCP servers stay untouched, and the
//! first change to a file keeps a `<file>.before-state` copy.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::address;
use crate::daemon::{self, exe, run, Found};

struct Opts {
    url: Option<String>,
    local: bool,
    service: bool,
    dry: bool,
    operator: bool,
    all: bool,
}

/// What a person sets for the daemon (docs/configuration.md), and may think set when it is not.
const SETTINGS: &[&str] = &[
    "STATE_WITHHOLD", "STATE_LOCKS", "STATE_SERIAL", "STATE_LEASE_S", "STATE_QUIET_MIN", "STATE_KEEP_DAYS", "STATE_FEED_MIN", "STATE_TASK_NUDGE_MIN", "STATE_GIT_FETCH", "STATE_LLM", "STATE_INDEX", "STATE_WAKE_CLAUDE_MODEL", "STATE_WAKE_CLAUDE_TOOLS", "STATE_WAKE_CODEX_MODEL",
];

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

// ---------------------------------------------------------------- careful config edits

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
fn write_json(path: &Path, v: &Value, dry: bool) -> Result<(), String> {
    if dry {
        return Ok(());
    }
    let e = |e: std::io::Error| format!("cannot write {}: {e}", path.display());
    backup(path).map_err(e)?;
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
fn merge_antigravity_hooks(path: &Path, add: bool, dry: bool) -> Result<bool, String> {
    let mut cfg = read_json(path)?;
    let cmd = hook_cmd("antigravity");
    let handler = json!({"type": "command", "command": cmd, "timeout": 5});
    let tools = json!([{"matcher": "*", "hooks": [handler.clone()]}]);
    let want = json!({"SessionStart": [handler.clone()], "PreInvocation": [handler.clone()], "PreToolUse": tools.clone(), "PostToolUse": tools, "Stop": [handler]});
    let has = cfg["state"] == want;
    if add && has {
        return Ok(false);
    }
    if !cfg.is_object() {
        cfg = json!({});
    }
    if add {
        cfg["state"] = want;
    } else if cfg.as_object_mut().unwrap().remove("state").is_none() {
        return Ok(false);
    }
    write_json(path, &cfg, dry)?;
    Ok(true)
}

/// Grok Build (formerly Cursor): `~/.cursor/hooks.json`, `{"version": 1, "hooks": {event: [..]}}`.
fn merge_grok_hooks(path: &Path, add: bool, dry: bool) -> Result<bool, String> {
    let mut cfg = read_json(path)?;
    let before = cfg.clone();
    if !cfg.is_object() {
        cfg = json!({});
    }
    if cfg["version"].is_null() && add {
        cfg["version"] = json!(1);
    }
    if cfg["hooks"].is_null() {
        if !add {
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
        if add {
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
    write_json(path, &cfg, dry)?;
    Ok(true)
}

/// Claude Code's and Codex's hooks file: add (or refresh) State's group for every event, or take it
/// out, keeping everyone else's hooks. Whether the file changed.
fn wire_hooks(path: &Path, kind: &str, add: bool, dry: bool) -> Result<bool, String> {
    let by_hand = |e| if add { format!("{e}; no hooks, so no news: fix the file and run this again, or run `{}` on {} by hand", hook_cmd(kind), events(kind).join(", ")) } else { e };
    let mut cfg = read_json(path).map_err(by_hand)?;
    if !merge_hooks(&mut cfg, kind, add).map_err(|e| by_hand(format!("{} {e}, left it alone", path.display())))? {
        return Ok(false);
    }
    write_json(path, &cfg, dry)?;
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

fn merge_mcp(path: &Path, args: &[&str], add: bool, dry: bool) -> Result<bool, String> {
    let mut cfg = read_json(path).map_err(|e| format!("{e}; add the server `state` ({} {}) by hand", exe().display(), args.join(" ")))?;
    let want = json!({"command": exe().to_string_lossy(), "args": args});
    let now = &cfg["mcpServers"]["state"];
    if add && now["command"] == want["command"] && now["args"] == want["args"] {
        return Ok(false);
    }
    if add {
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
    write_json(path, &cfg, dry)?;
    Ok(true)
}

// ---------------------------------------------------------------- agents

#[derive(Default)]
struct Wired {
    name: &'static str,
    /// in place now (when unwiring: taken out)
    what: Vec<&'static str>,
    /// a dry run: what would be added
    todo: Vec<&'static str>,
    /// what did not work, or is left to the person
    notes: Vec<String>,
}

impl Wired {
    /// One part of the wiring: `Ok(true)` when it changed something.
    fn part(&mut self, o: &Opts, add: bool, what: &'static str, r: Result<bool, String>) -> bool {
        match r {
            Ok(true) if o.dry => self.todo.push(what),
            Ok(changed) if add || changed => self.what.push(what),
            Ok(_) => {}
            Err(e) => {
                self.notes.push(e);
                return false;
            }
        }
        true
    }

    /// The agent gets State's news and can be held: its hooks are in place.
    fn hears(&self) -> bool {
        self.what.contains(&"hooks")
    }

    /// An MCP server the agent's own CLI keeps.
    fn cli_mcp(&mut self, o: &Opts, add: bool, cli: &str, server: &str, mode: &str, present: bool) {
        let what = if mode == "operator" { "operator MCP" } else { "MCP" };
        if add == present {
            self.part(o, add, what, Ok(false));
            return;
        }
        let mut args = vec!["mcp", if add { "add" } else { "remove" }];
        if cli == "claude" {
            args.extend(["--scope", "user"]);
        }
        args.push(server);
        let e = exe().to_string_lossy().to_string();
        if add {
            args.extend(["--", &e, "mcp", mode]);
        }
        let done = on_path(cli) && (o.dry || run(Command::new(cli).args(&args)));
        let r = if done { Ok(true) } else { Err(format!("{} the MCP server with: {cli} {}", args[1], args.join(" "))) };
        self.part(o, add, what, r);
    }
}

fn wire_agents(o: &Opts, add: bool) -> Vec<Wired> {
    let h = home();
    let app = |a: &str| Path::new("/Applications").join(a).exists();
    let mut out = Vec::new();

    // Claude Code: global hooks in ~/.claude/settings.json, MCP at user scope
    if on_path("claude") || h.join(".claude").exists() {
        let mut w = Wired { name: "Claude Code", ..Default::default() };
        w.part(o, add, "hooks", wire_hooks(&h.join(".claude/settings.json"), "claude", add, o.dry));
        let user = read_json(&h.join(".claude.json")).unwrap_or(json!({}));
        for (server, mode, wanted) in [("state", "claude", true), ("state-operator", "operator", o.operator)] {
            if wanted || !add {
                w.cli_mcp(o, add, "claude", server, mode, user["mcpServers"][server].is_object());
            }
        }
        out.push(w);
    }

    // Codex: global hooks in ~/.codex/hooks.json (approved once in its TUI), MCP in config.toml
    if on_path("codex") || h.join(".codex").exists() {
        let mut w = Wired { name: "Codex", ..Default::default() };
        let r = wire_hooks(&h.join(".codex/hooks.json"), "codex", add, o.dry);
        if add && !o.dry && r == Ok(true) {
            w.notes.push("approve the new hooks once in Codex: /hooks".into());
        }
        w.part(o, add, "hooks", r);
        // the operator server too, so that a person who runs the agents from Codex hears about them
        let toml = std::fs::read_to_string(h.join(".codex/config.toml")).unwrap_or_default();
        for (server, mode, wanted) in [("state", "codex", true), ("state-operator", "operator", o.operator)] {
            if wanted || !add {
                w.cli_mcp(o, add, "codex", server, mode, toml.contains(&format!("[mcp_servers.{server}]")) || toml.contains(&format!("[mcp_servers.\"{server}\"]")));
            }
        }
        out.push(w);
    }

    // Grok Build (formerly Cursor): hooks in ~/.cursor/hooks.json, MCP in ~/.cursor/mcp.json
    if on_path("cursor") || h.join(".cursor").exists() || app("Cursor.app") || app("Grok Build.app") {
        let mut w = Wired { name: "Grok Build", ..Default::default() };
        w.part(o, add, "hooks", merge_grok_hooks(&h.join(".cursor/hooks.json"), add, o.dry));
        w.part(o, add, "MCP", merge_mcp(&h.join(".cursor/mcp.json"), &["mcp", "grok"], add, o.dry));
        out.push(w);
    }

    // Antigravity (IDE, 2.0 and CLI share ~/.gemini/config/mcp_config.json)
    if h.join(".gemini/antigravity").exists() || app("Antigravity.app") || on_path("agy") {
        let mut w = Wired { name: "Antigravity", ..Default::default() };
        w.part(o, add, "hooks", merge_antigravity_hooks(&h.join(".gemini/config/hooks.json"), add, o.dry));
        w.part(o, add, "MCP", merge_mcp(&h.join(".gemini/config/mcp_config.json"), &["mcp", "antigravity"], add, o.dry));
        out.push(w);
    }
    out
}

/// `state install REPO`: the same wiring for one repository only, in its own files.
pub fn install(repo: &str) {
    let repo = match std::fs::canonicalize(repo) {
        Ok(p) if p.is_dir() => p,
        _ => {
            eprintln!("no such folder: {repo}");
            std::process::exit(1)
        }
    };
    let e = exe().display().to_string();
    let mut failed = false;
    println!("Wiring {}:", repo.display());
    for (file, what, r) in [
        (".claude/settings.json", "Claude Code's hooks", wire_hooks(&repo.join(".claude/settings.json"), "claude", true, false)),
        (".mcp.json", "Claude Code's MCP server \"state\"", merge_mcp(&repo.join(".mcp.json"), &["mcp", "claude"], true, false)),
        (".codex/hooks.json", "Codex's hooks (approve them once in Codex: /hooks)", wire_hooks(&repo.join(".codex/hooks.json"), "codex", true, false)),
    ] {
        match r {
            Ok(true) => println!("  {file:<22} {what}: added"),
            Ok(false) => println!("  {file:<22} {what}: already there"),
            Err(e) => {
                failed = true;
                println!("  {file:<22} NOT WIRED: {e}");
            }
        }
    }
    println!("Your own Claude Code as operator (any folder):\n  claude mcp add --scope user state-operator -- {e} mcp operator");
    println!("Codex MCP (once per machine):\n  codex mcp add state -- {e} mcp codex");
    if failed {
        std::process::exit(1)
    }
}

// ---------------------------------------------------------------- the first look

fn scan(cwd: &str) -> Option<Value> {
    let r = ureq::post(&format!("http://{}/v1/rpc", address::call())).set("X-State", "1").timeout(std::time::Duration::from_secs(60)).send_json(json!({"method": "repo.scan", "params": {"cwd": cwd}})).ok()?;
    let v: Value = r.into_json().ok()?;
    if v["ok"] == json!(true) {
        Some(v["result"].clone())
    } else {
        None
    }
}

// ---------------------------------------------------------------- commands

fn parse(args: &[String]) -> Opts {
    let has = |f: &str| args.iter().any(|a| a == f);
    let url = args.iter().find(|a| !a.starts_with('-')).cloned();
    if let Some(u) = url.as_ref().filter(|u| !u.starts_with("http://") && !u.starts_with("https://")) {
        crate::usage::stop("up", &format!("not the address of a workspace server (https://…): {u}. Nothing was done"))
    }
    Opts { url, local: has("--local"), service: !has("--no-service"), dry: has("--dry-run"), operator: !has("--no-operator"), all: has("--all") }
}

fn remember_address(a: Option<String>) {
    let _ = match a {
        Some(a) => std::fs::create_dir_all(crate::data_dir()).and_then(|_| std::fs::write(address::file(), a)),
        None => std::fs::remove_file(address::file()),
    };
}

fn line(k: &str, v: &str) {
    println!("  {k:<11}{v}");
}

fn say_wired(wired: &[Wired], todo: &str) {
    if wired.is_empty() {
        line("agents", "none found (Claude Code, Codex, Grok Build, Antigravity)");
    }
    for (i, w) in wired.iter().enumerate() {
        let mut said = if w.what.is_empty() { vec![] } else { vec![w.what.join(" + ")] };
        if !w.todo.is_empty() {
            said.push(format!("{todo} {}", w.todo.join(" + ")));
        }
        if !w.hears() && !w.todo.contains(&"hooks") {
            said.push("NO HOOKS".into());
        }
        line(if i == 0 { "agents" } else { "" }, &format!("{:<12} {}", w.name, said.join(", ")));
        w.notes.iter().for_each(|n| line("", &format!("{:<12} - {n}", "")));
    }
}

pub fn up(args: &[String]) {
    let o = parse(args);
    if o.dry {
        println!("Dry run: nothing is changed.\n");
    }
    // who is on the port already: nothing is touched when State cannot run there
    let running = match daemon::look() {
        Found::Nothing => None,
        Found::State(h) if h.mine() => Some(h),
        found => {
            let who = if matches!(found, Found::Other) { "Another program" } else { "A State daemon with another data folder" };
            eprintln!("{who} answers on {}, so State cannot run there. Nothing was changed.\nStop it, or give State another address (it is remembered): STATE_ADDR=127.0.0.1:7788 state up", address::call());
            std::process::exit(1)
        }
    };
    // the same daemon, asked for on another address: it moves there
    let moves = if running.is_none() { daemon::elsewhere() } else { None };
    if let Some(h) = moves.as_ref().filter(|h| h.by_hand()) {
        eprintln!("A `state serve` you started yourself (pid {}) runs with this data folder on {}. Nothing was changed.\nStop it first, then run `state up` again.", h.pid(), address::remembered());
        std::process::exit(1)
    }
    // 1. where this repository's agents coordinate: a cloud workspace, or here
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let mut restart = moves.is_some();
    let before = crate::hub::Config::load_checked().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    if let Some(url) = &o.url {
        let base = before.find_workspace(url).unwrap_or_else(|| url.split('#').next().unwrap_or(url).trim_end_matches('/').to_string());
        if !o.dry {
            std::env::set_var("STATE_UP", "1");
            if before.workspaces.contains_key(&base) {
                // already connected: only say what is shared
                let mut cfg = before.clone();
                match cfg.share(Some(&base), &cwd, o.all) {
                    Some(p) => println!("Shared with {base}: {p}"),
                    None => println!("Connected to {base}; this folder is not a git repository, nothing new is shared."),
                }
                let _ = cfg.save();
            } else if url.contains("#token=") {
                crate::join(url.clone(), o.all);
            } else {
                crate::login(Some(base.clone()), o.all);
            }
        }
    } else if o.local && !o.dry {
        let mut cfg = before.clone();
        if let Some(p) = cfg.share(None, &cwd, o.all) {
            println!("Stays on this machine: {}", if o.all { "every repository not shared on its own".to_string() } else { p });
        }
        let _ = cfg.save();
    }
    let after = crate::hub::Config::load();
    restart |= serde_json::to_string(&before.workspaces).ok() != serde_json::to_string(&after.workspaces).ok() || before.projects != after.projects || before.default != after.default;
    let at = crate::git::resolve(&cwd);
    let here = at.as_ref().map(|i| after.project(i));
    let cloud = if o.dry { o.url.clone() } else { after.workspace_for(here.as_deref()).map(|s| s.to_string()) };

    let upgraded = running.as_ref().is_some_and(|h| !h.this_build());

    // 2. the daemon, on an address its hooks and MCP servers can find
    let daemon = if o.dry {
        match (&running, o.service) {
            _ if moves.is_some() => format!("runs on {}, would move here", address::remembered()),
            (Some(_), _) => "runs already".to_string(),
            (None, true) => "would install a login service and start it".into(),
            (None, false) => "would start in the background".into(),
        }
    } else {
        let was = std::fs::read_to_string(address::file()).ok();
        remember_address(Some(address::listen()).filter(|a| a != "127.0.0.1:7777"));
        daemon::start(o.service, running.or(moves), restart).unwrap_or_else(|e| {
            remember_address(was);
            eprintln!("could not start the daemon: {e}");
            std::process::exit(1)
        })
    };

    // 3. the agents
    let wired = wire_agents(&o, true);

    // 4. what State already sees here
    let seen = if o.dry { None } else { scan(&cwd) };

    println!("{}", if o.dry { "State would be up:" } else { "State is up." });
    line("daemon", &format!("http://{}  {daemon}", address::call()));
    let unseen: Vec<&str> = SETTINGS.iter().copied().filter(|v| daemon.contains("at login") && std::env::var_os(v).is_some()).collect();
    if !unseen.is_empty() {
        line("NOT SET", &format!("{}: a login service does not see this shell's variables. How to give it one: https://github.com/one-state/state/blob/main/docs/configuration.md#environment-variables", unseen.join(", ")));
    }
    line("this repo", &match (&cloud, &here) {
        // another machine sees the same work only under the same name
        (Some(u), _) => format!("shared with {u} as {}", at.as_ref().map(|i| if i.origin.is_empty() { format!("{} (no remote: known by its first commit)", i.repo) } else { format!("{} ({})", i.repo, i.origin) }).unwrap_or("-".into())),
        (None, Some(_)) => "stays on this machine (state up URL here shares it)".into(),
        (None, None) => "not a git repository".into(),
    });
    if let Some(s) = seen {
        let wts = s["worktrees"].as_array().map(|a| a.len()).unwrap_or(0);
        line("", &format!("{}: {} worktree(s), {} files, {} links between files", s["project"].as_str().unwrap_or("?"), wts, s["files"], s["links"]));
        for ex in s["examples"].as_array().into_iter().flatten().take(3) {
            line("", &format!("{} → {} → {}", ex[0].as_str().unwrap_or(""), ex[1].as_str().unwrap_or(""), ex[2].as_str().unwrap_or("")));
        }
    }
    for (u, _) in &after.workspaces {
        let n = after.projects.values().filter(|x| *x == u).count();
        let what = if after.default.as_deref() == Some(u.as_str()) { "every repository not listed otherwise".to_string() } else { format!("{n} repositor{}", if n == 1 { "y" } else { "ies" }) };
        line(if std::ptr::eq(u, after.workspaces.keys().next().unwrap()) { "workspaces" } else { "" }, &format!("{u}  ({what})"));
    }
    say_wired(&wired, if o.dry { "would add" } else { "NOT WIRED:" });
    if let Some(u) = &cloud {
        line("cloud MCP", &format!("{u}/mcp  for agents without a machine (token: Add machine in the dashboard)"));
    }
    println!();
    if o.dry {
        println!("Run `state up` to do it.");
    } else {
        let deaf: Vec<&str> = wired.iter().filter(|w| !w.hears()).map(|w| w.name).collect();
        if deaf.len() < wired.len() {
            println!("Start your agents as usual; they share one state from their next step. Is it working: state status");
            if upgraded {
                // their MCP servers are processes of the old build, and may not say whose they are
                println!("This is another build than before: restart the agents that are open now (claude --continue goes on where it was).");
            }
        } else {
            println!("NO AGENT IS WIRED YET. Install one and run `state up` again, or connect any agent that speaks MCP: state mcp KIND");
        }
        if !deaf.is_empty() && deaf.len() < wired.len() {
            println!("Not {}: without hooks it hears nothing (see above).", deaf.join(", "));
        }
        println!("Dashboard: state open (signs your browser in as you, at http://{})   Undo: state down", address::call());
    }
}

/// `state status`: does it run, who is wired, who was heard from. Changes nothing.
pub fn status() {
    let (up, daemon) = match daemon::look() {
        Found::State(h) if h.mine() => {
            let version = h.0["build"].as_str().and_then(|b| b.split('+').next()).map(|v| format!("  version {v}, pid {}", h.pid())).unwrap_or_default();
            (true, format!("{version}{}", if h.this_build() { "" } else { "  NOT THE BUILD OF THIS COMMAND: `state up` restarts it" }))
        }
        Found::State(_) => (false, "  a State daemon with another data folder answers there".into()),
        Found::Other => (false, "  another program answers there".into()),
        Found::Nothing => (false, "  nothing answers there".into()),
    };
    println!("{}", if up { "State is up." } else { "State is NOT running. Start it: state up" });
    line("daemon", &format!("http://{}{daemon}", address::call()));
    line("data", &crate::data_dir().display().to_string());
    let o = Opts { url: None, local: false, service: true, dry: true, operator: false, all: false };
    say_wired(&wire_agents(&o, true), "NOT WIRED, or by an older version (state up puts it right):");
    if up {
        let v = crate::client::rpc("state.snapshot", json!({})).unwrap_or_default();
        let mut seen: Vec<(i64, String)> = v["agents"].as_array().into_iter().flatten().filter_map(|a| Some((a["last_seen"].as_i64()?, a["name"].as_str().or(a["id"].as_str())?.to_string()))).collect();
        seen.sort();
        line("heard from", &match seen.last() {
            Some((t, name)) => {
                let when = match (crate::model::now_ms() - t).max(0) / 60_000 {
                    0 => "just now".to_string(),
                    m @ 1..=119 => format!("{m} min ago"),
                    m => format!("{} h ago", m / 60),
                };
                format!("{} agent{}, last {name}, {when}", seen.len(), if seen.len() == 1 { "" } else { "s" })
            }
            None => "nobody yet: agents show up with their next session".to_string(),
        });
        for w in crate::client::rpc("workspaces", json!({})).unwrap_or_default().as_array().into_iter().flatten().filter(|w| w["url"].is_string()) {
            let link = w["cut_off"].as_str().map(|c| format!("CUT OFF, {} steps wait. {c}", w["queued"])).unwrap_or("connected".into());
            line("team", &format!("{} as \"{}\": {link}", w["url"].as_str().unwrap_or(""), w["machine"].as_str().unwrap_or("")));
        }
        if let Some(p) = v["metrics"]["watch_problem"].as_str().filter(|p| !p.is_empty()) {
            line("WATCHING", p);
        }
    }
    if !up {
        std::process::exit(1)
    }
}

pub fn down(args: &[String]) {
    let unwire = args.iter().any(|a| a == "--unwire" || a == "--remove");
    let was = matches!(daemon::look(), Found::State(h) if h.mine());
    let stopped = daemon::stop_service() | daemon::stop_detached();
    let mut left = daemon::look();
    for _ in 0..60 {
        if !stopped || !matches!(&left, Found::State(h) if !h.by_hand()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        left = daemon::look();
    }
    let still = match left {
        Found::State(h) if h.mine() => Some((h.pid(), h.by_hand())),
        _ => None,
    };
    match &still {
        Some((pid, false)) => println!("The daemon (pid {pid}) still runs on {}: {}.", address::call(), daemon::OUT_OF_REACH),
        Some((pid, true)) => println!("A daemon you started yourself (`state serve`{}) still runs on {}: stop it where you started it.", if pid.is_empty() { String::new() } else { format!(", pid {pid}") }, address::call()),
        None if stopped && was => println!("The daemon is stopped."),
        None => println!("No daemon was running."),
    }
    if unwire {
        let o = Opts { url: None, local: false, service: false, dry: false, operator: true, all: false };
        for w in wire_agents(&o, false) {
            let what = if w.what.is_empty() { "nothing to remove".to_string() } else { format!("removed {}", w.what.join(" + ")) };
            println!("  {:<12} {what}", w.name);
            w.notes.iter().for_each(|n| println!("  {:<12} - {n}", ""));
        }
    } else if still.is_none() {
        println!("Agents stay wired (their hooks do nothing while it is stopped). Remove them too: state down --unwire");
    }
    if still.is_some() {
        std::process::exit(1)
    }
}
