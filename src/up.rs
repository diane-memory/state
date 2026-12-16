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

/// A missing or empty file reads as `{}`. A file we cannot parse (comments, trailing commas, a
/// half-written file) is an error: State never rewrites what it could not read.
fn read_json(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Err(_) => Ok(json!({})),
        Ok(s) if s.trim().is_empty() => Ok(json!({})),
        Ok(s) => serde_json::from_str(&s).map_err(|_| format!("{} is not plain JSON, left it alone", path.display())),
    }
}

fn write_json(path: &Path, v: &Value, dry: bool) -> Result<(), String> {
    if dry {
        return Ok(());
    }
    backup(path, dry);
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, serde_json::to_string_pretty(v).unwrap() + "\n").map_err(|e| e.to_string())
}

fn ours(group: &Value) -> bool {
    group["hooks"].as_array().map(|hs| hs.iter().any(is_ours)).unwrap_or(false) || is_ours(group)
}

fn is_ours(h: &Value) -> bool {
    h["command"].as_str().map(|c| c.contains("state-hook") || c.contains("' hook ")).unwrap_or(false)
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
    if !cfg["hooks"].is_object() {
        if !add {
            return Ok(false);
        }
        cfg["hooks"] = json!({});
    }
    for ev in ["sessionStart", "beforeSubmitPrompt", "preToolUse", "postToolUse", "afterFileEdit", "stop", "sessionEnd"] {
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

/// Add (or refresh) State's hook group for every event, keeping everyone else's.
fn merge_hooks(cfg: &mut Value, kind: &str, add: bool) -> bool {
    let events = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd"];
    if !cfg["hooks"].is_object() {
        if !add {
            return false;
        }
        cfg["hooks"] = json!({});
    }
    let before = cfg["hooks"].clone();
    for ev in events {
        let list = cfg["hooks"][ev].as_array().cloned().unwrap_or_default();
        let mut kept: Vec<Value> = list.into_iter().filter(|g| !ours(g)).collect();
        if add {
            let mut g = json!({"hooks": [{"type": "command", "command": hook_cmd(kind), "timeout": 3}]});
            if kind == "claude" && ev == "PreToolUse" {
                g["matcher"] = json!("Write|Edit|MultiEdit|NotebookEdit|apply_patch|Bash");
            }
            kept.push(g);
        }
        if kept.is_empty() {
            cfg["hooks"].as_object_mut().unwrap().remove(ev);
        } else {
            cfg["hooks"][ev] = Value::Array(kept);
        }
    }
    cfg["hooks"] != before
}

fn merge_mcp(path: &Path, args: &[&str], add: bool, dry: bool) -> Result<bool, String> {
    let mut cfg = read_json(path).map_err(|e| format!("{e}; add the server `state` ({} {}) by hand", exe().display(), args.join(" ")))?;
    let want = json!({"command": exe().to_string_lossy(), "args": args});
    let has = cfg["mcpServers"]["state"] == want;
    if add == has {
        return Ok(false);
    }
    if add {
        if !cfg["mcpServers"].is_object() {
            cfg["mcpServers"] = json!({});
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

struct Wired {
    name: &'static str,
    what: Vec<String>,
    note: Option<String>,
}

fn wire_agents(o: &Opts, add: bool) -> Vec<Wired> {
    let h = home();
    let mut out = Vec::new();
    let e = exe();
    let es = e.to_string_lossy().to_string();

    // Claude Code: global hooks in ~/.claude/settings.json, MCP at user scope
    if on_path("claude") || h.join(".claude").exists() {
        let mut w = Wired { name: "Claude Code", what: vec![], note: None };
        let p = h.join(".claude/settings.json");
        match read_json(&p) {
            Ok(mut cfg) => {
                if merge_hooks(&mut cfg, "claude", add) {
                    let _ = write_json(&p, &cfg, o.dry);
                }
                if add {
                    w.what.push("hooks".into());
                }
            }
            Err(e) => w.note = Some(e),
        }
        let user = read_json(&h.join(".claude.json")).unwrap_or(json!({}));
        for (name, mode, wanted) in [("state", "claude", true), ("state-operator", "operator", o.operator)] {
            let present = user["mcpServers"][name].is_object();
            if add && wanted && !present {
                if on_path("claude") && (o.dry || run(Command::new("claude").args(["mcp", "add", "--scope", "user", name, "--", &es, "mcp", mode]))) {
                    w.what.push(if mode == "operator" { "operator MCP".into() } else { "MCP".into() });
                } else {
                    w.note = Some(format!("add the MCP server with: claude mcp add --scope user {name} -- {es} mcp {mode}"));
                }
            } else if add && wanted && present {
                w.what.push(if mode == "operator" { "operator MCP".into() } else { "MCP".into() });
            } else if !add && present && on_path("claude") && !o.dry {
                run(Command::new("claude").args(["mcp", "remove", "--scope", "user", name]));
            }
        }
        out.push(w);
    }

    // Codex: global hooks in ~/.codex/hooks.json (approved once in its TUI), MCP in config.toml
    if on_path("codex") || h.join(".codex").exists() {
        let mut w = Wired { name: "Codex", what: vec![], note: None };
        let p = h.join(".codex/hooks.json");
        match read_json(&p) {
            Ok(mut cfg) => {
                let changed = merge_hooks(&mut cfg, "codex", add);
                if changed {
                    let _ = write_json(&p, &cfg, o.dry);
                }
                if add {
                    w.what.push("hooks".into());
                    if changed {
                        w.note = Some("approve the new hooks once in Codex: /hooks".into());
                    }
                }
            }
            Err(e) => w.note = Some(e),
        }
        // the operator server too, so that a person who runs the agents from Codex hears about them
        let toml = std::fs::read_to_string(h.join(".codex/config.toml")).unwrap_or_default();
        for (name, mode, wanted) in [("state", "codex", true), ("state-operator", "operator", o.operator)] {
            let present = toml.contains(&format!("[mcp_servers.{name}]")) || toml.contains(&format!("[mcp_servers.\"{name}\"]"));
            let label = if mode == "operator" { "operator MCP" } else { "MCP" };
            if add && wanted && !present {
                if on_path("codex") && (o.dry || run(Command::new("codex").args(["mcp", "add", name, "--", &es, "mcp", mode]))) {
                    w.what.push(label.into());
                } else {
                    w.note = Some(format!("add the MCP server with: codex mcp add {name} -- {es} mcp {mode}"));
                }
            } else if add && wanted {
                w.what.push(label.into());
            } else if !add && present && on_path("codex") && !o.dry {
                run(Command::new("codex").args(["mcp", "remove", name]));
            }
        }
        out.push(w);
    }

    // Grok Build (formerly Cursor): hooks in ~/.cursor/hooks.json, MCP in ~/.cursor/mcp.json
    if on_path("cursor") || h.join(".cursor").exists() || Path::new("/Applications/Cursor.app").exists() || Path::new("/Applications/Grok Build.app").exists() {
        let mut w = Wired { name: "Grok Build", what: vec![], note: None };
        match merge_grok_hooks(&h.join(".cursor/hooks.json"), add, o.dry) {
            Ok(_) if add => w.what.push("hooks".into()),
            Err(e) => w.note = Some(e),
            _ => {}
        }
        match merge_mcp(&h.join(".cursor/mcp.json"), &["mcp", "grok"], add, o.dry) {
            Ok(_) if add => w.what.push("MCP".into()),
            Err(e) => w.note = Some(e),
            _ => {}
        }
        out.push(w);
    }

    // Antigravity (IDE, 2.0 and CLI share ~/.gemini/config/mcp_config.json)
    if h.join(".gemini/antigravity").exists() || Path::new("/Applications/Antigravity.app").exists() || on_path("agy") {
        let mut w = Wired { name: "Antigravity", what: vec![], note: None };
        match merge_antigravity_hooks(&h.join(".gemini/config/hooks.json"), add, o.dry) {
            Ok(_) if add => w.what.push("hooks".into()),
            Err(e) => w.note = Some(e),
            _ => {}
        }
        match merge_mcp(&h.join(".gemini/config/mcp_config.json"), &["mcp", "antigravity"], add, o.dry) {
            Ok(_) if add => w.what.push("MCP".into()),
            Err(e) => w.note = Some(e),
            _ => {}
        }
        out.push(w);
    }
    out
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
    for w in &wired {
        let what = if w.what.is_empty() { "not wired".to_string() } else { w.what.join(" + ") };
        line(if std::ptr::eq(w, &wired[0]) { "agents" } else { "" }, &format!("{:<12} {what}{}", w.name, w.note.as_ref().map(|n| format!("  ({n})")).unwrap_or_default()));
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
            println!("  {:<12} unwired", w.name);
        }
    } else {
        println!("Agents stay wired (their hooks do nothing while it is stopped). Remove them too: state down --unwire");
    }
}
