//! `state up`: one command from install to working. Starts the daemon in the background (a login
//! service on macOS and Linux), finds the agents on this machine and wires them globally (every
//! repository and worktree at once), scans the current repository and shows what State already
//! understands about it. `state down` reverses it.
//!
//! Config files are only ever extended: other hooks and MCP servers stay untouched, and the
//! first change to a file keeps a `<file>.before-state` copy.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const LABEL: &str = "dev.state.daemon";

struct Opts {
    url: Option<String>,
    local: bool,
    service: bool,
    dry: bool,
    operator: bool,
    all: bool,
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

fn addr() -> String {
    std::env::var("STATE_ADDR").unwrap_or_else(|_| "127.0.0.1:7777".into())
}

fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("state"))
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

fn healthy() -> bool {
    ureq::get(&format!("http://{}/v1/health", addr())).timeout(std::time::Duration::from_millis(700)).call().is_ok()
}

// ---------------------------------------------------------------- careful config edits

fn backup(path: &Path, dry: bool) {
    let b = PathBuf::from(format!("{}.before-state", path.display()));
    if !dry && path.exists() && !b.exists() {
        let _ = std::fs::copy(path, b);
    }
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
    backup(path, dry);
    let e = |e: std::io::Error| format!("cannot write {}: {e}", path.display());
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(e)?;
    }
    std::fs::write(path, crate::keepjson::rewrite(&std::fs::read_to_string(path).unwrap_or_default(), v)).map_err(e)
}

/// Whether a hook command is State's: it runs `state-hook KIND` or `state hook KIND`.
fn is_ours(h: &Value) -> bool {
    let words: Vec<&str> = h["command"].as_str().unwrap_or("").split_whitespace().map(|w| w.trim_matches(['\'', '"']).rsplit('/').next().unwrap_or("")).collect();
    words.contains(&"state-hook") || words.windows(2).any(|w| w == ["state", "hook"])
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
    if add == has {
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
    let by_hand = |e| if add { format!("{e}; no hooks, so no news: fix the file and run this again, or run `{}` on {} by hand", hook_cmd(kind), EVENTS.join(", ")) } else { e };
    let mut cfg = read_json(path).map_err(by_hand)?;
    if !merge_hooks(&mut cfg, kind, add).map_err(|e| by_hand(format!("{} {e}, left it alone", path.display())))? {
        return Ok(false);
    }
    write_json(path, &cfg, dry)?;
    Ok(true)
}

const EVENTS: [&str; 6] = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd"];

fn merge_hooks(cfg: &mut Value, kind: &str, add: bool) -> Result<bool, String> {
    let before = cfg["hooks"].clone();
    if before.is_null() && !add {
        return Ok(false);
    }
    let mut hooks = match &before {
        Value::Null => serde_json::Map::new(),
        Value::Object(o) if EVENTS.iter().all(|e| o.get(*e).is_none_or(|v| v.is_array())) => o.clone(),
        _ => return Err("has hooks in a form State does not know".into()),
    };
    for ev in EVENTS {
        let was = hooks.get(ev).cloned().unwrap_or(json!([]));
        let mut g = json!({"hooks": [{"type": "command", "command": hook_cmd(kind), "timeout": 3}]});
        if kind == "claude" && ev == "PreToolUse" {
            g["matcher"] = json!("Write|Edit|MultiEdit|NotebookEdit|apply_patch|Bash");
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
    let has = cfg["mcpServers"]["state"] == want;
    if add == has {
        return Ok(false);
    }
    if add {
        match &cfg["mcpServers"] {
            Value::Null => cfg["mcpServers"] = json!({}),
            Value::Object(_) => {}
            _ => return Err(format!("{} has MCP servers in a form State does not know, left it alone", path.display())),
        }
        cfg["mcpServers"]["state"] = want;
    } else if let Some(m) = cfg["mcpServers"].as_object_mut() {
        if m.remove("state").is_none() {
            return Ok(false);
        }
    }
    write_json(path, &cfg, dry)?;
    Ok(true)
}

fn run(cmd: &mut Command) -> bool {
    cmd.stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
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
        if add && r == Ok(true) {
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

// ---------------------------------------------------------------- the daemon

fn service_file() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some(home().join(format!("Library/LaunchAgents/{LABEL}.plist")))
    } else if cfg!(target_os = "linux") {
        Some(home().join(".config/systemd/user/state.service"))
    } else {
        None
    }
}

fn uid() -> String {
    Command::new("id").arg("-u").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// Start the daemon in the background. With a service it also starts at login and restarts if
/// it stops; without one it is a detached process remembered in daemon.pid.
fn start(o: &Opts, restart: bool) -> Result<String, String> {
    let data = crate::data_dir();
    let log = data.join("daemon.log");
    if o.dry {
        return Ok(if o.service { "would install a login service and start it".into() } else { "would start in the background".into() });
    }
    std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
    let es = exe().to_string_lossy().to_string();
    let path = format!("{}/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin", home().display());
    if o.service {
        if let Some(f) = service_file() {
            std::fs::create_dir_all(f.parent().unwrap()).map_err(|e| e.to_string())?;
            if cfg!(target_os = "macos") {
                let plist = format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{es}</string><string>serve</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
  <key>EnvironmentVariables</key><dict><key>PATH</key><string>{path}</string></dict>
</dict></plist>
"#,
                    log = log.display()
                );
                let changed = std::fs::read_to_string(&f).ok().as_deref() != Some(plist.as_str());
                std::fs::write(&f, &plist).map_err(|e| e.to_string())?;
                let target = format!("gui/{}", uid());
                if changed || !healthy() {
                    run(Command::new("launchctl").args(["bootout", &format!("{target}/{LABEL}")]));
                    if !run(Command::new("launchctl").args(["bootstrap", &target, &f.to_string_lossy()])) {
                        return Err("launchctl could not start the service".into());
                    }
                } else if restart {
                    run(Command::new("launchctl").args(["kickstart", "-k", &format!("{target}/{LABEL}")]));
                }
                return Ok("runs in the background and starts at login (launchd)".into());
            }
            let unit = format!("[Unit]\nDescription=State daemon\n\n[Service]\nExecStart={es} serve\nEnvironment=PATH={path}\nRestart=always\n\n[Install]\nWantedBy=default.target\n");
            std::fs::write(&f, unit).map_err(|e| e.to_string())?;
            if run(Command::new("systemctl").args(["--user", "daemon-reload"])) {
                let verb = if restart { "restart" } else { "start" };
                run(Command::new("systemctl").args(["--user", "enable", "state.service"]));
                if run(Command::new("systemctl").args(["--user", verb, "state.service"])) {
                    return Ok("runs in the background and starts at login (systemd)".into());
                }
            }
            let _ = std::fs::remove_file(&f);
        }
    }
    // no service manager: a detached process
    let pidf = data.join("daemon.pid");
    if restart {
        stop_detached();
    }
    if !healthy() {
        use std::os::unix::process::CommandExt;
        let out = std::fs::OpenOptions::new().create(true).append(true).open(&log).map_err(|e| e.to_string())?;
        let child = Command::new(&es).arg("serve").stdin(Stdio::null()).stdout(out.try_clone().map_err(|e| e.to_string())?).stderr(out).process_group(0).spawn().map_err(|e| e.to_string())?;
        let _ = std::fs::write(&pidf, child.id().to_string());
    }
    Ok("runs in the background until you log out (state down stops it)".into())
}

fn stop_detached() {
    let pidf = crate::data_dir().join("daemon.pid");
    if let Ok(pid) = std::fs::read_to_string(&pidf) {
        run(Command::new("kill").arg(pid.trim()));
        let _ = std::fs::remove_file(pidf);
        for _ in 0..30 {
            if !healthy() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

// ---------------------------------------------------------------- the first look

fn scan(cwd: &str) -> Option<Value> {
    let r = ureq::post(&format!("http://{}/v1/rpc", addr())).set("X-State", "1").timeout(std::time::Duration::from_secs(60)).send_json(json!({"method": "repo.scan", "params": {"cwd": cwd}})).ok()?;
    let v: Value = r.into_json().ok()?;
    if v["ok"] == json!(true) {
        Some(v["result"].clone())
    } else {
        None
    }
}

// ---------------------------------------------------------------- commands

fn parse(args: &[String]) -> Opts {
    Opts {
        url: args.iter().find(|a| a.starts_with("http://") || a.starts_with("https://")).cloned(),
        local: args.iter().any(|a| a == "--local"),
        service: !args.iter().any(|a| a == "--no-service"),
        dry: args.iter().any(|a| a == "--dry-run"),
        operator: !args.iter().any(|a| a == "--no-operator"),
        all: args.iter().any(|a| a == "--all"),
    }
}

pub fn up(args: &[String]) {
    let o = parse(args);
    let line = |k: &str, v: &str| println!("  {k:<11}{v}");
    if o.dry {
        println!("Dry run: nothing is changed.\n");
    }
    // 1. where this repository's agents coordinate: a cloud workspace, or here
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let mut restart = false;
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
    let here = crate::hub::project_here(&cwd);
    let cloud = if o.dry { o.url.clone() } else { after.workspace_for(here.as_deref()).map(|s| s.to_string()) };

    // 2. the daemon
    let daemon = match start(&o, restart) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("could not start the daemon: {e}");
            std::process::exit(1)
        }
    };
    if !o.dry {
        let mut up = false;
        for _ in 0..60 {
            if healthy() {
                up = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if !up {
            eprintln!("the daemon did not answer on {}; see {}", addr(), crate::data_dir().join("daemon.log").display());
            std::process::exit(1)
        }
    }

    // 3. the agents
    let wired = wire_agents(&o, true);

    // 4. what State already sees here
    let seen = if o.dry { None } else { scan(&cwd) };

    println!("{}", if o.dry { "State would be up:" } else { "State is up." });
    line("daemon", &format!("http://{}  {daemon}", addr()));
    line("this repo", &match (&cloud, &here) {
        (Some(u), _) => format!("shared with {u}"),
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
    if wired.is_empty() {
        line("agents", "none found (Claude Code, Codex, Grok Build, Antigravity)");
    }
    for (i, w) in wired.iter().enumerate() {
        let mut said = if w.what.is_empty() { vec![] } else { vec![w.what.join(" + ")] };
        if !w.todo.is_empty() {
            said.push(format!("would add {}", w.todo.join(" + ")));
        }
        if !w.hears() && !o.dry {
            said.push("NO HOOKS".into());
        }
        line(if i == 0 { "agents" } else { "" }, &format!("{:<12} {}", w.name, said.join(", ")));
        w.notes.iter().for_each(|n| line("", &format!("{:<12} - {n}", "")));
    }
    if let Some(u) = &cloud {
        line("cloud MCP", &format!("{u}/mcp  for agents without a machine (token: Add machine in the dashboard)"));
    }
    println!();
    if o.dry {
        println!("Run `state up` to do it.");
    } else {
        println!("Start your agents as usual; they share one state from their next step.");
        println!("Dashboard: state open (signs your browser in as you, at http://{})   Undo: state down", addr());
    }
}

pub fn down(args: &[String]) {
    let unwire = args.iter().any(|a| a == "--unwire" || a == "--remove");
    if let Some(f) = service_file().filter(|f| f.exists()) {
        if cfg!(target_os = "macos") {
            run(Command::new("launchctl").args(["bootout", &format!("gui/{}/{LABEL}", uid())]));
        } else {
            run(Command::new("systemctl").args(["--user", "disable", "--now", "state.service"]));
        }
        let _ = std::fs::remove_file(f);
    }
    stop_detached();
    println!("The daemon is stopped.");
    if unwire {
        let o = Opts { url: None, local: false, service: false, dry: false, operator: true, all: false };
        for w in wire_agents(&o, false) {
            let what = if w.what.is_empty() { "nothing to remove".to_string() } else { format!("removed {}", w.what.join(" + ")) };
            println!("  {:<12} {what}", w.name);
            w.notes.iter().for_each(|n| println!("  {:<12} - {n}", ""));
        }
    } else {
        println!("Agents stay wired (their hooks do nothing while it is stopped). Remove them too: state down --unwire");
    }
}
