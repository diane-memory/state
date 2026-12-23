//! `state up`: one command from install to working. Starts the daemon in the background (a login
//! service on macOS and Linux), finds the agents on this machine and wires them globally (every
//! repository and worktree at once), scans the current repository and shows what State already
//! understands about it. `state down` reverses it.

use crate::daemon::{self, exe, Found, Health};
use crate::git::GitInfo;
use crate::hub::Config;
use crate::replies::plural;
use crate::usage::fail;
use crate::wiring::{self, merge_mcp, wire_hooks, Plan, Wired};
use crate::{address, client, connect};
use serde_json::{json, Value};
use std::path::Path;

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
    "STATE_WITHHOLD", "STATE_LOCKS", "STATE_SERIAL", "STATE_LEASE_S", "STATE_QUIET_MIN", "STATE_KEEP_DAYS", "STATE_FEED_MIN", "STATE_TASK_NUDGE_MIN", "STATE_GIT_FETCH", "STATE_LLM", "STATE_INDEX", "STATE_WAKE_CLAUDE_MODEL", "STATE_WAKE_CLAUDE_TOOLS", "STATE_WAKE_CODEX_MODEL", "STATE_PUBLIC_URL",
];

/// `state install REPO`: the same wiring for one repository only, in its own files.
pub fn install(repo: &str) {
    let repo = std::fs::canonicalize(repo).ok().filter(|p| p.is_dir()).unwrap_or_else(|| fail(format!("no such folder: {repo}")));
    let e = exe().display().to_string();
    let plan = Plan { add: true, dry: false, operator: false };
    let mut failed = false;
    println!("Wiring {}:", repo.display());
    for (file, what, r) in [
        (".claude/settings.json", "Claude Code's hooks", wire_hooks(&repo.join(".claude/settings.json"), "claude", &plan)),
        (".mcp.json", "Claude Code's MCP server \"state\"", merge_mcp(&repo.join(".mcp.json"), &["mcp", "claude"], &plan)),
        (".codex/hooks.json", "Codex's hooks (approve them once in Codex: /hooks)", wire_hooks(&repo.join(".codex/hooks.json"), "codex", &plan)),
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

fn parse(args: &[String]) -> Opts {
    let has = |f: &str| args.iter().any(|a| a == f);
    let url = args.iter().find(|a| !a.starts_with('-')).cloned();
    if let Some(u) = url.as_ref().filter(|u| !u.starts_with("http://") && !u.starts_with("https://")) {
        crate::usage::stop("up", &format!("not the address of a workspace server (https://…): {u}. Nothing was done"))
    }
    if url.is_some() && has("--local") {
        crate::usage::stop("up", "--local keeps this repository on this machine, and an address shares it: give one of the two. Nothing was done")
    }
    Opts { url, local: has("--local"), service: !has("--no-service"), dry: has("--dry-run"), operator: !has("--no-operator"), all: has("--all") }
}

/// For the shells and agents that do not see this one's `STATE_ADDR` and `STATE_DIR`.
fn remember(file: &Path, what: Option<String>) {
    let _ = match what {
        Some(w) => file.parent().map(std::fs::create_dir_all).unwrap_or(Ok(())).and_then(|_| std::fs::write(file, w)),
        None => std::fs::remove_file(file),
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
    if let Some(gone) = address::gone() {
        fail(format!("State's data folder {} is gone: moved, deleted, or on a disk that is not there now. Nothing was changed.\nSay where it is (STATE_DIR=/its/folder state up), or start with the usual one: STATE_DIR=~/.state state up", gone.display()))
    }
    let (now, moves) = daemon_now();
    let upgraded = now.as_ref().is_some_and(|h| !h.this_build());

    // 1. where this repository's agents coordinate: a cloud workspace, or here
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let before = Config::load_checked().unwrap_or_else(|e| fail(e));
    let after = share(&o, before, &cwd);
    // (`state join` and `state logout` may have changed them before this command)
    let restart = moves || now.as_ref().is_some_and(|h| !h.has_connections(&after));
    let repo = crate::git::resolve(&cwd);
    let cloud = after.workspace_for(repo.as_ref().map(|i| after.project(i)).as_deref()).map(str::to_string);

    // 2. the daemon, on an address its hooks and MCP servers can find
    let daemon = match (&now, o.service) {
        _ if !o.dry => start(o.service, now, restart),
        _ if moves => "runs on another address, would move here".to_string(),
        (Some(_), _) => "runs already".to_string(),
        (None, true) => "would install a login service and start it".into(),
        (None, false) => "would start in the background".into(),
    };

    // 3. the agents
    let wired = wiring::agents(&Plan { add: true, dry: o.dry, operator: o.operator });

    println!("{}", if o.dry { "State would be up:" } else { "State is up." });
    line("daemon", &format!("http://{}  {daemon}", address::call()));
    let unseen: Vec<&str> = SETTINGS.iter().copied().filter(|v| daemon.contains("at login") && std::env::var_os(v).is_some()).collect();
    if !unseen.is_empty() {
        line("NOT SET", &format!("{}: a login service does not see this shell's variables. How to give it one: https://github.com/one-state/state/blob/main/docs/configuration.md#environment-variables", unseen.join(", ")));
    }
    line("this repo", &match (&cloud, &repo) {
        // another machine sees the same work only under the same name
        (Some(url), repo) => format!("shared with {url} as {}", repo.as_ref().map(known_as).unwrap_or("-".into())),
        (None, Some(_)) => "stays on this machine (state up URL here shares it)".into(),
        (None, None) => "not a git repository".into(),
    });
    // 4. what State already sees here
    if !o.dry {
        say_seen(&cwd);
    }
    say_workspaces(&after);
    say_wired(&wired, if o.dry { "would add" } else { "NOT WIRED:" });
    if let Some(url) = &cloud {
        line("cloud MCP", &format!("{url}/mcp  for agents without a machine (token: Add machine in the dashboard)"));
    }
    println!();
    if o.dry {
        println!("Run `state up` to do it.");
    } else {
        say_next(&wired, upgraded);
    }
}

/// This folder's daemon, if it runs, and whether it has to move here from another address. Ends
/// here, with nothing touched, when State cannot run on this one.
fn daemon_now() -> (Option<Health>, bool) {
    match daemon::find() {
        (Found::Nothing, _) => (None, false),
        // asked for on another address than the one it has: it moves there
        (Found::State(h), true) if h.by_hand() => fail(format!("A `state serve` you started yourself (pid {}) runs with this data folder on another address. Nothing was changed.\nStop it first, then run `state up` again.", h.pid())),
        (Found::State(h), moves) if h.mine() => (Some(h), moves),
        (found, _) => {
            let who = if matches!(found, Found::Other) { "Another program" } else { "A State daemon with another data folder" };
            fail(format!("{who} answers on {}, so State cannot run there. Nothing was changed.\nStop it, or give State another address (it is remembered): STATE_ADDR=127.0.0.1:7788 state up", address::call()))
        }
    }
}

/// Connects this repository to the workspace that was named, or keeps it on this machine. What is
/// shared then (in a dry run: would be).
fn share(o: &Opts, mut cfg: Config, cwd: &str) -> Config {
    if let Some(url) = &o.url {
        let base = cfg.find_workspace(url).unwrap_or_else(|| url.split('#').next().unwrap_or(url).trim_end_matches('/').to_string());
        let token = url.split_once("#token=").map(|(_, t)| t.trim());
        // (a link with another token than the saved one is how a machine that was cut off comes back)
        let connected = cfg.workspaces.get(&base).is_some_and(|w| token.is_none_or(|t| t == w.token));
        if !connected && !o.dry {
            match token {
                Some(t) => connect::join(&format!("{base}#token={t}"), o.all),
                None => connect::login(&base, o.all),
            }
            return Config::load();
        }
        cfg.workspaces.entry(base.clone()).or_default();
        let shared = cfg.share(Some(&base), cwd, o.all);
        if o.dry {
            return cfg;
        }
        match shared {
            Some(p) => println!("Shared with {base}: {p}"),
            None => println!("Connected to {base}; this folder is not a git repository, nothing new is shared."),
        }
    } else if o.local {
        let kept = cfg.share(None, cwd, o.all);
        if o.dry {
            return cfg;
        }
        if let Some(p) = kept {
            println!("Stays on this machine: {}", if o.all { "every repository not shared on its own".to_string() } else { p });
        }
    } else {
        return cfg;
    }
    cfg.save().unwrap_or_else(|e| fail(format!("cannot save {}: {e}", crate::hub::config_path().display())));
    cfg
}

/// How it runs now, in words.
fn start(service: bool, now: Option<Health>, restart: bool) -> String {
    let files = [address::file(), address::dir_file()];
    let was = files.clone().map(|f| std::fs::read_to_string(f).ok());
    remember(&files[0], Some(address::listen()).filter(|a| a != "127.0.0.1:7777"));
    remember(&files[1], daemon::own_dir());
    daemon::start(service, now, restart).unwrap_or_else(|e| {
        files.iter().zip(was).for_each(|(f, w)| remember(f, w));
        fail(format!("could not start the daemon: {e}"))
    })
}

fn known_as(i: &GitInfo) -> String {
    if i.origin.is_empty() { format!("{} (no remote: known by its first commit)", i.repo) } else { format!("{} ({})", i.repo, i.origin) }
}

/// The first look at this repository: its worktrees, and a few links between its files.
fn say_seen(cwd: &str) {
    // (this machine's daemon, whatever STATE_URL says)
    let ask = ureq::post(&format!("http://{}/v1/rpc", address::call())).set("X-State", "1").timeout(std::time::Duration::from_secs(60));
    let answer: Value = ask.send_json(json!({"method": "repo.scan", "params": {"cwd": cwd}})).ok().and_then(|r| r.into_json().ok()).unwrap_or_default();
    if answer["ok"] != true {
        return;
    }
    let s = &answer["result"];
    let worktrees = s["worktrees"].as_array().map(|a| a.len()).unwrap_or(0);
    line("", &format!("{}: {worktrees} worktree(s), {} files, {} links between files", s["project"].as_str().unwrap_or("?"), s["files"], s["links"]));
    for link in s["examples"].as_array().into_iter().flatten() {
        let part = |i: usize| link[i].as_str().unwrap_or("");
        line("", &format!("{} → {} → {}", part(0), part(1), part(2)));
    }
}

fn say_workspaces(cfg: &Config) {
    for (i, url) in cfg.workspaces.keys().enumerate() {
        let n = cfg.projects.values().filter(|x| *x == url).count();
        let what = if cfg.default.as_ref() == Some(url) { "every repository not listed otherwise".to_string() } else { format!("{n} repositor{}", if n == 1 { "y" } else { "ies" }) };
        line(if i == 0 { "workspaces" } else { "" }, &format!("{url}  ({what})"));
    }
}

fn say_next(wired: &[Wired], upgraded: bool) {
    let deaf: Vec<&str> = wired.iter().filter(|w| !w.hears()).map(|w| w.name).collect();
    if deaf.len() == wired.len() {
        println!("NO AGENT IS WIRED YET. Install one and run `state up` again, or connect any agent that speaks MCP: state mcp KIND");
    } else {
        println!("Start your agents as usual; they share one state from their next step. Is it working: state status");
        if upgraded {
            // their MCP servers are processes of the old build, and may not say whose they are
            println!("This is another build than before: restart the agents that are open now (claude --continue goes on where it was).");
        }
        if !deaf.is_empty() {
            println!("Not {}: without hooks it hears nothing (see above).", deaf.join(", "));
        }
    }
    println!("Dashboard: state open (signs your browser in as you, at http://{})   Undo: state down", address::call());
}

/// `state status`: does it run, who is wired, who was heard from. Changes nothing.
pub fn status() {
    let mut problems = vec![];
    let (up, daemon) = match daemon::look() {
        Found::State(h) if h.mine() => {
            problems.extend(h.0["problems"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_string)));
            let version = h.0["build"].as_str().and_then(|b| b.split('+').next()).map(|v| format!("  version {v}, pid {}", h.pid())).unwrap_or_default();
            let old = match h.this_build() {
                false => "  NOT THE BUILD OF THIS COMMAND: ",
                true if !h.has_connections(&Config::load()) => "  STILL SHARES WHAT IT DID WHEN IT STARTED, not what is saved now: ",
                true => "",
            };
            let cure = match h.by_hand() {
                _ if old.is_empty() => "",
                true => "stop it (you started it yourself), then `state up`",
                false => "`state up` restarts it",
            };
            (true, format!("{version}{old}{cure}"))
        }
        Found::State(_) => (false, "  a State daemon with another data folder answers there".into()),
        Found::Other => (false, "  another program answers there".into()),
        Found::Nothing => (false, daemon::holder().map(|pid| format!("  nothing answers there; a daemon with this data folder (pid {pid}) is just starting, or runs on another address")).unwrap_or("  nothing answers there".into())),
    };
    println!("{}", if up { "State is up." } else { "State is NOT running. Start it: state up" });
    line("daemon", &format!("http://{}{daemon}", address::call()));
    line("data", &crate::data_dir().display().to_string());
    say_wired(&wiring::agents(&Plan { add: true, dry: true, operator: false }), "NOT WIRED, or by an older version (state up puts it right):");
    if up {
        let v = client::rpc("state.snapshot", json!({})).unwrap_or_default();
        let mut seen: Vec<(i64, String)> = v["agents"].as_array().into_iter().flatten().filter_map(|a| Some((a["last_seen"].as_i64()?, a["name"].as_str().or(a["id"].as_str())?.to_string()))).collect();
        seen.sort();
        line("heard from", &match seen.last() {
            Some((t, name)) => {
                let when = match (crate::model::now_ms() - t).max(0) / 60_000 {
                    0 => "just now".to_string(),
                    m @ 1..=119 => format!("{m} min ago"),
                    m => format!("{} h ago", m / 60),
                };
                format!("{}, last {name}, {when}", plural(seen.len(), "agent"))
            }
            None => "nobody yet: agents show up with their next session".to_string(),
        });
        for w in client::rpc("workspaces", json!({})).unwrap_or_default().as_array().into_iter().flatten().filter(|w| w["url"].is_string()) {
            let link = w["cut_off"].as_str().map(|c| format!("CUT OFF, {} steps wait. {c}", w["queued"])).unwrap_or("connected".into());
            line("team", &format!("{} as \"{}\": {link}", w["url"].as_str().unwrap_or(""), w["machine"].as_str().unwrap_or("")));
        }
        if let Some(p) = v["metrics"]["watch_problem"].as_str().filter(|p| !p.is_empty()) {
            line("WATCHING", p);
        }
    }
    problems.iter().for_each(|p| line("PROBLEM", p));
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
        for w in wiring::agents(&Plan { add: false, dry: false, operator: true }) {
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
