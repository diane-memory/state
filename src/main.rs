//! `state` — shared state and coordination for autonomous agents.
//!
//!   state up [URL]              start in the background, wire every agent, show what State sees
//!   state down [--unwire]       stop it (and remove the wiring)
//!   state status                is it running, who is wired, who was heard from
//!   state serve                 run the local daemon (HTTP on 127.0.0.1:7777, dashboard at /)
//!   state serve --cloud         run a server for many workspaces (0.0.0.0:$PORT, /w/<ws>/)
//!   state serve --upstream URL --token T
//!                               run the local daemon as an edge of a cloud workspace
//!   state login [URL]           connect this machine to a cloud workspace (confirm in the browser)
//!   state join LINK             connect with a workspace link (…/w/<ws>#token=…)
//!   state logout                forget the connection; `state serve` runs locally again
//!   state cloud init NAME       create a workspace on this server's storage, print its admin link
//!   state cloud token WS NAME [agent|operator|admin]
//!   state cloud list
//!   state hook <claude|codex>   hook command for Claude Code / Codex (reads the payload on stdin)
//!   state mcp <claude|codex>    MCP server over stdio
//!   state rpc <method> [json]   call the internal API
//!   state install <repo>        wire hooks + MCP into a repository for Claude Code and Codex
//!   state bench                 benchmark the fast path in-process
//!   state version               print the version

mod access;
mod address;
mod analyze;
mod api;
mod args;
mod attention;
mod auth;
mod backlog;
mod bench;
mod branches;
mod brand;
mod broken;
mod callers;
mod changes;
mod chaos;
mod claims;
mod client;
mod cloud;
mod contracts;
mod credit;
mod daemon;
mod docs;
mod deadlock;
mod digest;
mod edge;
mod engine;
mod errors;
mod families;
mod feed;
mod git;
mod handover;
mod history;
mod hooks;
mod housekeeping;
mod hub;
mod linescan;
mod localauth;
mod loopback;
mod locktable;
mod identities;
mod imports;
mod impact;
mod index;
mod keepjson;
mod knowledge;
mod mcp;
mod memory;
mod model;
mod observe;
mod overlap;
mod persist;
mod premerge;
mod process;
mod project;
mod push;
mod reactor;
mod replies;
mod rig;
mod routing;
mod rpc;
mod scan;
mod secrets;
mod tasks;
mod wakes;
mod semantic;
mod settings;
mod steps;
mod store;
mod swarm;
mod sync;
mod traces;
mod trial;
mod syntax;
mod under;
mod up;
mod usage;
mod view;
mod watch;
mod wake;
mod words;
#[cfg(test)]
mod scratch;
#[cfg(test)]
mod credit_test;
#[cfg(test)]
mod contracts_test;
#[cfg(test)]
mod e2e_test;
#[cfg(test)]
mod mcp_test;
#[cfg(test)]
mod news_test;
#[cfg(test)]
mod engine_test;
#[cfg(test)]
mod edge_test;
#[cfg(test)]
mod sessions_test;
#[cfg(test)]
mod locks_test;
#[cfg(test)]
mod access_test;
#[cfg(test)]
mod identities_test;
#[cfg(test)]
mod locktable_test;
#[cfg(test)]
mod routing_test;
#[cfg(test)]
mod overlap_test;
#[cfg(test)]
mod broken_test;
#[cfg(test)]
mod replay_test;
#[cfg(test)]
mod two_step_test;
#[cfg(test)]
mod profile_test;
#[cfg(test)]
mod push_test;
#[cfg(test)]
mod secrets_test;
#[cfg(test)]
mod words_test;
#[cfg(test)]
mod backlog_test;
#[cfg(test)]
mod tasks_test;
#[cfg(test)]
mod deadlock_test;
#[cfg(test)]
mod watch_test;
#[cfg(test)]
mod wakes_test;
#[cfg(test)]
mod knowledge_test;

use std::io::Read;

#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) use address::data_dir;

/// The dashboard, signed in as the human: the key travels in the link's fragment (never sent to
/// a server or kept in history), and the page trades it for a cookie.
fn open_dashboard() {
    if let Some(agent) = localauth::inside_agent() {
        eprintln!("`state open` signs a browser in as the human, and this shell belongs to {agent}. Run it in your own terminal.");
        std::process::exit(1)
    }
    let base = client::base();
    // the link carries the human's key: only to this machine's own daemon
    if base.starts_with("https://") {
        println!("{base}");
        return;
    }
    match daemon::look_at(&base) {
        daemon::Found::State(h) if h.mine() => {}
        daemon::Found::Nothing => {
            eprintln!("State is not running on {base}. Start it: state up");
            std::process::exit(1)
        }
        _ => {
            eprintln!("What answers on {base} is not the State daemon of this data folder. See `state status`.");
            std::process::exit(1)
        }
    }
    let url = format!("{}/#token={}", base.trim_end_matches('/'), localauth::load_or_create(&data_dir()));
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let opened = std::process::Command::new(opener).arg(&url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false);
    if opened {
        println!("Opened the dashboard in your browser, signed in as you.");
    } else {
        println!("Open this link in your browser (it signs you in; keep it to yourself):\n\n    {url}");
    }
}

/// What the agents did, as the human's assistant hears it (feed.rs), for this folder's seat.
/// `--until` stops after the first news: run in the background by an assistant (Claude Code
/// calls it back when a background command ends), it wakes it when there is something to say.
fn watch(args: &[String]) {
    let until = args.iter().any(|a| a == "--until");
    let as_json = args.iter().any(|a| a == "--json");
    let every = args.iter().position(|a| a == "--every").and_then(|i| args.get(i + 1)).and_then(|m| m.parse::<f64>().ok());
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let mut q = serde_json::json!({"cwd": cwd, "mode": "due"});
    if let Some(m) = every {
        q["every_min"] = serde_json::json!(m);
    }
    let mut since = 0u64;
    loop {
        match client::rpc("feed.take", q.clone()) {
            Ok(v) => {
                since = since.max(v["version"].as_u64().unwrap_or(0));
                if let Some(t) = v["text"].as_str().filter(|t| !t.is_empty()) {
                    if as_json {
                        println!("{v}");
                    } else {
                        println!("{t}\n");
                    }
                    use std::io::Write;
                    let _ = std::io::stdout().flush();
                    if until {
                        return;
                    }
                }
            }
            Err(e) => {
                eprintln!("error: {e}");
                std::thread::sleep(std::time::Duration::from_secs(5));
                continue;
            }
        }
        match client::rpc_timeout("state.wait", serde_json::json!({"since": since, "timeout_s": 50}), 60_000) {
            Ok(v) => since = v["version"].as_u64().unwrap_or(since),
            Err(_) => std::thread::sleep(std::time::Duration::from_secs(5)),
        }
    }
}

/// What State did for the team and what it cost them, in plain lines.
fn value(days: f64) {
    let v = match client::rpc("state.value", serde_json::json!({"days": days})) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1)
        }
    };
    let c = &v["caught"];
    let n = |k: &str| c[k].as_u64().unwrap_or(0);
    let agents = v["agents"].as_u64().unwrap_or(0);
    if agents == 0 {
        println!("No agent has worked here in the last {days} days. Is it set up: state status");
        return;
    }
    let hours = v["agent_hours"].as_f64().unwrap_or(0.0);
    let work = if hours < 0.1 { "a few minutes".to_string() } else { format!("{hours} agent-hours") };
    println!("Last {days} days: {agents} agent{}, {work} of work.\n", if agents == 1 { "" } else { "s" });
    println!("What State caught");
    let rows = [
        ("API changes told to the agents that use them", n("api_changes_delivered"), format!("{} acted on within 30 min", n("api_changes_acted_on"))),
        ("Merge conflicts seen coming (same file, different branches)", n("merge_conflicts_foreseen"), String::new()),
        ("Same file changed in several copies of one branch", n("same_file_same_branch"), "told to pull first".into()),
        ("Branches told that they stopped merging into the base", n("branches_diverged"), String::new()),
        ("Two migrations with one number", n("migration_collisions"), String::new()),
        ("Human decisions delivered to agents", n("decisions_delivered"), String::new()),
        ("Waits for a lock on something git cannot merge", n("lock_waits"), format!("{} holders asked to finish", n("lock_holders_asked"))),
        ("Agents waiting for each other (deadlocks)", n("deadlocks"), String::new()),
        ("Edits to locked files", n("lock_violations"), String::new()),
        ("Tasks handed back from agents that stopped", n("tasks_recovered"), String::new()),
        ("Tasks held too long, offered to split", n("long_tasks_flagged"), String::new()),
        ("Problems that closed", n("problems_resolved"), String::new()),
        ("Tasks done", n("tasks_done"), String::new()),
    ];
    if rows.iter().all(|r| r.1 == 0) {
        println!("  nothing yet: no agent's work met another's");
    }
    for (what, count, more) in rows.into_iter().filter(|r| r.1 > 0) {
        println!("  {count:>6}  {what}{}", if more.is_empty() { String::new() } else { format!(" ({more})") });
    }
    let s = &v["since_start"];
    for (k, what) in [("task_races", "Task grabs refused because another agent had it"), ("second_done_refused", "Second \"done\" on one task refused")] {
        if s[k].as_u64().unwrap_or(0) > 0 {
            println!("  {:>6}  {what} (since the daemon started)", s[k].to_string());
        }
    }
    println!();
    let k = &v["cost"];
    println!("What it cost the agents");
    if hours < 1.0 {
        println!("  {:>6}  notes, {} of them urgent", k["notes"].to_string(), k["urgent"]);
    } else {
        println!("  {:>6}  notes per agent-hour, {} of them urgent", k["notes_per_agent_hour"].to_string(), k["urgent_per_agent_hour"]);
    }
    println!("  {:>5}%  of what agents read came from State's hooks (since the daemon started)", k["context_share_pct"].to_string());
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    usage::check(&args);
    let word = || args.iter().skip(1).find(|a| !a.starts_with('-')).cloned();
    match args.first().map(|s| s.as_str()) {
        Some("serve") => {
            let flag = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
            if args.iter().any(|a| a == "--cloud") {
                serve_cloud()
            } else if let Some(up) = flag("--upstream").or_else(|| std::env::var("STATE_UPSTREAM").ok()) {
                let token = flag("--token").or_else(|| std::env::var("STATE_TOKEN").ok()).unwrap_or_else(|| {
                    eprintln!("edge mode needs a workspace token: --token st_… (or STATE_TOKEN)");
                    std::process::exit(2)
                });
                // everything on this machine goes to that workspace, nothing is saved
                let up = up.trim_end_matches('/').to_string();
                let mut cfg = hub::Config { default: Some(up.clone()), ..Default::default() };
                cfg.workspaces.insert(up, hub::Conn { token, name: String::new() });
                serve(cfg)
            } else if args.iter().any(|a| a == "--local") {
                serve(hub::Config::default())
            } else {
                serve(hub::Config::load())
            }
        }
        Some("cloud") => cloud_cli(&args[1..]),
        Some("up") => up::up(&args[1..]),
        Some("down") => up::down(&args[1..]),
        Some("status") => up::status(),
        Some("version") | Some("--version") | Some("-V") => println!("state {}", env!("CARGO_PKG_VERSION")),
        Some("login") => login(word(), args.iter().any(|a| a == "--all")),
        Some("join") => join(word().unwrap_or_else(|| usage::stop("join", "which workspace? it needs a link")), args.iter().any(|a| a == "--all")),
        Some("logout") => logout(args.get(1).cloned()),
        Some("hook") => hook(args.get(1).map(|s| s.as_str()).unwrap_or("claude")),
        Some("mcp") => mcp::serve(args.get(1).map(|s| s.as_str()).unwrap_or("agent")),
        Some("open") => open_dashboard(),
        Some("watch") => watch(&args[1..]),
        Some("check") => trial::run(&args[1..]),
        Some("value") => value(args.get(1).map(|d| d.parse().unwrap_or_else(|_| usage::stop("value", &format!("not a number of days: {d}")))).unwrap_or(7.0)),
        Some("rpc") => {
            let method = args.get(1).cloned().unwrap_or_else(|| usage::stop("rpc", "which method?"));
            // the human's own terminal acts as the human; an agent's shell does not
            match localauth::inside_agent() {
                None => client::act_as_human(localauth::load_or_create(&data_dir())),
                Some(agent) if localauth::OPERATOR_ONLY.contains(&method.as_str()) => {
                    eprintln!("error: {method} is the human's to do, and this shell belongs to {agent}. Run it in your own terminal, or use the dashboard (`state open`).");
                    std::process::exit(1)
                }
                Some(_) => {}
            }
            let mut params: serde_json::Value = args.get(2).map(|p| serde_json::from_str(p).unwrap_or_else(|e| usage::stop("rpc", &format!("the parameters are not JSON ({e})")))).unwrap_or(serde_json::json!({}));
            // what only the human may do is asked for by the human, about the folder they stand in
            if let Some(p) = params.as_object_mut().filter(|_| localauth::OPERATOR_ONLY.contains(&method.as_str())) {
                p.entry("kind").or_insert("human".into());
                if let Ok(here) = std::env::current_dir() {
                    p.entry("cwd").or_insert(here.to_string_lossy().into());
                }
            }
            match client::rpc(&method, params) {
                Ok(v) => {
                    if let Some(t) = v.get("text").and_then(|t| t.as_str()) {
                        println!("{t}");
                    } else {
                        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                    }
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1)
                }
            }
        }
        Some("install") => up::install(args.get(1).map(|s| s.as_str()).unwrap_or(".")),
        Some("bench") if args.get(1).map(|s| s == "swarm").unwrap_or(false) => swarm::run(&args[2..]),
        Some("bench") if args.get(1).map(|s| s == "chaos").unwrap_or(false) => chaos::run(&args[2..]),
        Some("bench") if args.get(1).map(|s| s == "scale").unwrap_or(false) => {
            let n = |i: usize, d: usize| args.get(i).and_then(|x| x.parse().ok()).unwrap_or(d);
            bench::scale(n(2, 3000), n(3, 10), n(4, 30), n(5, 3000))
        }
        Some("bench") => bench::run(args.get(1).and_then(|n| n.parse().ok()).unwrap_or(20_000)),
        _ => usage::stop("", "unknown command"),
    }
}

/// Hook client: never blocks or breaks the agent. Daemon down or slow => silent no-op.
fn hook(kind: &str) {
    if std::env::var("STATE_DISABLE").map(|v| v == "1").unwrap_or(false) {
        return;
    }
    let mut buf = Vec::new();
    if std::io::stdin().read_to_end(&mut buf).is_err() || buf.is_empty() {
        return;
    }
    if let Some(out) = client::post(&format!("/v1/hook/{kind}"), &buf, 1500) {
        if !out.trim().is_empty() {
            print!("{out}");
        }
    }
}

// ---------------------------------------------------------------- connecting a machine

fn config_path() -> PathBuf {
    hub::config_path()
}

/// This machine's name in a workspace it joins with `token`. If it was connected already, it goes on
/// under the name it had (`Accounts::continue_token`), so that its open sessions and unsent work
/// stay its own. A server that can't do that leaves it the new name.
fn name_again(upstream: &str, token: &str, name: &str) -> String {
    let was = hub::Config::load_checked().ok().and_then(|c| c.workspaces.get(upstream).map(|w| w.token.clone())).filter(|t| t != token);
    let Some(was) = was else { return name.to_string() };
    let r = ureq::post(&format!("{upstream}/v1/edge/continue")).set("Authorization", &format!("Bearer {token}")).set("X-State", "1").send_json(serde_json::json!({"token": was}));
    r.ok().and_then(|r| r.into_json::<serde_json::Value>().ok()).and_then(|v| v["result"]["name"].as_str().map(str::to_string)).unwrap_or_else(|| name.to_string())
}

/// Remember a workspace connection. Inside a repository, share that repository with it; with
/// `all`, share every repository on this machine. Anything else stays on this machine.
fn save(upstream: &str, token: &str, name: &str, all: bool) -> Option<String> {
    let upstream = upstream.trim_end_matches('/').to_string();
    let mut cfg = hub::Config::load_checked().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    cfg.machine = name.to_string();
    cfg.workspaces.insert(upstream.clone(), hub::Conn { token: token.to_string(), name: name.to_string() });
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let shared = cfg.share(Some(&upstream), &cwd, all);
    if let Err(e) = cfg.save() {
        eprintln!("cannot save {}: {e}", config_path().display());
        std::process::exit(1)
    }
    shared
}

fn connected(upstream: &str, name: &str, shared: Option<String>) {
    println!("Connected as \"{name}\" to {upstream}");
    match shared {
        Some(p) => println!("Shared with it: {p}"),
        None => println!("Nothing is shared yet: run `state up {upstream}` inside a repository to share it (or add --all to share every repository)."),
    }
    // `state up` goes on by itself; on their own these commands say what is next
    if std::env::var("STATE_UP").is_err() {
        println!("Next: state up    (starts State in the background and wires your agents)");
    }
}

/// `state logout [URL]`: forget one workspace (or all of them).
fn logout(url: Option<String>) {
    let mut cfg = hub::Config::load_checked().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    let gone: Vec<String> = match url {
        Some(u) => {
            let u = u.trim_end_matches('/').to_string();
            if !cfg.workspaces.contains_key(&u) {
                eprintln!("not connected to {u}");
                std::process::exit(1)
            }
            vec![u]
        }
        None => cfg.workspaces.keys().cloned().collect(),
    };
    for u in &gone {
        cfg.remove(u);
        println!("Disconnected from {u}");
    }
    let _ = cfg.save();
    println!("Restart State to apply: state up");
}

fn hostname() -> String {
    std::process::Command::new("hostname").arg("-s").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "machine".into())
}

/// `state login [URL]`: the machine shows a code, the person confirms it in the browser.
fn login(url: Option<String>, all: bool) {
    let base = url.or_else(|| std::env::var("STATE_CLOUD_URL").ok()).unwrap_or_else(|| {
        eprintln!("usage: state login https://your-state-server");
        std::process::exit(2)
    });
    let base = base.trim_end_matches('/').to_string();
    let name = hostname();
    let start: serde_json::Value = match ureq::post(&format!("{base}/v1/device/start")).send_json(serde_json::json!({"name": name})) {
        Ok(r) => r.into_json().unwrap_or_default(),
        Err(ureq::Error::Status(_, r)) => {
            let v: serde_json::Value = r.into_json().unwrap_or_default();
            eprintln!("{}", v["error"].as_str().unwrap_or("the server refused"));
            std::process::exit(1)
        }
        Err(e) => {
            eprintln!("cannot reach {base}: {e}");
            std::process::exit(1)
        }
    };
    let (device, code, verify) = (start["device_code"].as_str().unwrap_or(""), start["user_code"].as_str().unwrap_or(""), start["verify_url"].as_str().unwrap_or(""));
    println!("Confirm this machine in your browser:\n\n    {verify}\n\nCode: {code}   (machine \"{name}\")\nWaiting…");
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = std::process::Command::new(opener).arg(verify).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
    for _ in 0..300 {
        std::thread::sleep(std::time::Duration::from_secs(2));
        match ureq::post(&format!("{base}/v1/device/poll")).send_json(serde_json::json!({"device_code": device})) {
            Ok(r) => {
                let v: serde_json::Value = r.into_json().unwrap_or_default();
                if v["status"] == "approved" {
                    let (up, tok) = (v["upstream"].as_str().unwrap_or(""), v["token"].as_str().unwrap_or(""));
                    // the server may know it by another name than its own ("laptop-2")
                    let who = ureq::post(&format!("{up}/v1/session")).set("Authorization", &format!("Bearer {tok}")).set("X-State", "1").call().ok().and_then(|r| r.into_json::<serde_json::Value>().ok());
                    let name = name_again(up, tok, who.as_ref().and_then(|w| w["name"].as_str()).unwrap_or(&name));
                    let shared = save(up, tok, &name, all);
                    connected(up, &name, shared);
                    return;
                }
            }
            Err(ureq::Error::Status(410, _)) => {
                eprintln!("The code expired. Run `state login {base}` again.");
                std::process::exit(1)
            }
            Err(_) => {}
        }
    }
    eprintln!("Timed out waiting for the browser.");
    std::process::exit(1)
}

/// `state join https://host/w/<ws>#token=st_…`: connect with a link from the dashboard.
fn join(link: String, all: bool) {
    let (url, token) = match link.split_once("#token=") {
        Some((u, t)) => (u.trim_end_matches('/').to_string(), t.trim().to_string()),
        None => {
            eprintln!("expected a workspace link like https://host/w/my-team#token=st_…");
            std::process::exit(2)
        }
    };
    let who: serde_json::Value = match ureq::post(&format!("{url}/v1/session")).set("Authorization", &format!("Bearer {token}")).set("X-State", "1").call() {
        Ok(r) => r.into_json().unwrap_or_default(),
        Err(ureq::Error::Status(_, _)) => {
            eprintln!("This link is not valid (any more). Ask for a new one.");
            std::process::exit(1)
        }
        Err(e) => {
            eprintln!("cannot reach {url}: {e}");
            std::process::exit(1)
        }
    };
    let name = name_again(&url, &token, who["name"].as_str().unwrap_or("machine"));
    let shared = save(&url, &token, &name, all);
    connected(&url, &name, shared);
}

fn public_url() -> String {
    std::env::var("STATE_PUBLIC_URL").unwrap_or_else(|_| format!("http://localhost:{}", std::env::var("PORT").unwrap_or_else(|_| "8080".into()))).trim_end_matches('/').to_string()
}

fn cloud_cli(args: &[String]) {
    // opening the storage creates it: only for a command that needs it
    if !matches!(args.first().map(|s| s.as_str()), Some("init" | "token" | "list" | "tokens" | "revoke")) {
        usage::stop("cloud", "what should it do?")
    }
    let mut acc = match cloud::Accounts::open(&data_dir(), std::env::var("DATABASE_URL").ok().filter(|u| u.starts_with("postgres")).as_deref()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("cannot open accounts: {e}");
            std::process::exit(1)
        }
    };
    let fail = |e: String| -> ! {
        eprintln!("error: {e}");
        std::process::exit(1)
    };
    match args.first().map(|s| s.as_str()) {
        Some("init") => {
            let name = args.get(1).cloned().unwrap_or_else(|| "workspace".into());
            let (ws, token) = acc.create_workspace(&name).unwrap_or_else(|e| fail(e));
            let base = public_url();
            println!("workspace  {ws}");
            println!("admin      {token}");
            println!("dashboard  {base}/w/{ws}/#token={token}");
            println!("edge       state serve --upstream {base}/w/{ws} --token <token from `state cloud token {ws} <machine> operator`>");
            println!("remote MCP {base}/w/{ws}/mcp   (Authorization: Bearer <agent token>)");
        }
        Some("token") => {
            let (Some(ws), Some(name)) = (args.get(1), args.get(2)) else { usage::stop("cloud", "a workspace or a name is missing") };
            let role = args.get(3).map(|s| s.as_str()).unwrap_or("agent");
            println!("{}", acc.create_token(ws, name, role).unwrap_or_else(|e| fail(e)));
        }
        Some("list") => {
            for (id, name) in acc.list() {
                println!("{id}\t{name}");
            }
        }
        Some("tokens") => {
            let Some(ws) = args.get(1) else { usage::stop("cloud", "a workspace or a name is missing") };
            let when = |ms: i64| if ms == 0 { "-".to_string() } else { format!("{}d ago", (crate::model::now_ms() - ms) / 86_400_000) };
            println!("id\tname\trole\tcreated\tlast used\tstatus");
            for t in acc.list_tokens(ws).unwrap_or_else(|e| fail(e)) {
                let n = |k: &str| t[k].as_i64().unwrap_or(0);
                let status = if n("revoked") > 0 { "revoked".to_string() } else if n("expires") > 0 && n("expires") < crate::model::now_ms() { "expired".to_string() } else if n("expires") > 0 { format!("expires in {}d", (n("expires") - crate::model::now_ms()) / 86_400_000) } else { "active".to_string() };
                println!("{}\t{}\t{}\t{}\t{}\t{status}", t["id"].as_str().unwrap_or(""), t["name"].as_str().unwrap_or(""), t["role"].as_str().unwrap_or(""), when(n("created")), when(n("last_used")));
            }
        }
        Some("revoke") => {
            let (Some(ws), Some(id)) = (args.get(1), args.get(2)) else { usage::stop("cloud", "a workspace or a name is missing") };
            match acc.revoke_token(ws, id) {
                Ok(0) => fail("no active token with that id or name".to_string()),
                Ok(n) => println!("revoked {n} token(s); a running server stops honouring them within a minute"),
                Err(e) => fail(e),
            }
        }
        _ => usage::stop("cloud", "what should it do?"),
    }
}

/// Wait for ctrl-c or SIGTERM (what container platforms send before stopping an instance).
async fn stop_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

fn serve_cloud() {
    let dir = data_dir();
    // the test login must never reach a public server
    if std::env::var("STATE_DEV_LOGIN").map(|v| v == "1").unwrap_or(false) && std::env::var("STATE_PUBLIC_URL").map(|u| !u.contains("://localhost") && !u.contains("://127.0.0.1")).unwrap_or(false) {
        eprintln!("refusing to start: STATE_DEV_LOGIN is for local development only");
        std::process::exit(2)
    }
    let c = match cloud::Cloud::open(dir.clone()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("cannot open {}: {e}", dir.display());
            std::process::exit(1)
        }
    };
    let addr = std::env::var("STATE_ADDR").unwrap_or_else(|_| format!("0.0.0.0:{}", std::env::var("PORT").unwrap_or_else(|_| "8080".into())));
    let n = c.accounts.lock().unwrap().list().len();
    // the blocking Postgres client must be dropped outside the runtime: keep a handle out here
    let keep = c.clone();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
    rt.block_on(async move {
        let listener = match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("cannot bind {addr}: {e}");
                std::process::exit(1)
            }
        };
        eprintln!("state cloud on http://{addr}  storage {}  {n} workspace(s)", if c.db_url.is_some() { "postgres" } else { "sqlite" });
        let c2 = c.clone();
        let shutdown = async move {
            stop_signal().await;
            eprintln!("stopping: saving snapshots");
            let _ = tokio::task::spawn_blocking(move || c2.shutdown()).await;
        };
        axum::serve(listener, cloud::router(c)).with_graceful_shutdown(shutdown).await.ok();
    });
    drop(rt);
    drop(keep);
}

/// One edge per connected workspace: hooks are answered locally from a replica; facts go up
/// through an outbox; decisions come from the cloud.
fn open_space(url: &str, conn: &hub::Conn, handle: &tokio::runtime::Handle) -> Option<hub::Space> {
    // the cloud knows this machine by its token's name: worktree ids are "<name>:<path>"
    let who: Option<serde_json::Value> = ureq::post(&format!("{url}/v1/session")).set("Authorization", &format!("Bearer {}", conn.token)).set("X-State", "1").timeout(std::time::Duration::from_secs(5)).call().ok().and_then(|r| r.into_json().ok());
    let name = who.as_ref().and_then(|w| w["name"].as_str()).map(|s| s.to_string()).or_else(|| Some(conn.name.clone()).filter(|n| !n.is_empty()));
    let Some(name) = name else {
        eprintln!("state: cannot reach {url} and do not know this machine's name there yet; its repositories stay on this machine until State is started again");
        return None;
    };
    if who.is_none() {
        eprintln!("state: {url} does not answer; working from the local copy, changes wait in the outbox");
    }
    let dir = data_dir().join("edge").join(hub::key(url));
    let engine = match engine::Engine::open_edge(&dir, &name) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("state: cannot open {}: {e}", dir.display());
            return None;
        }
    };
    let f = edge::Follower::new(url, &conn.token, &name);
    match f.attach_store(&dir) {
        Ok(0) => {}
        Ok(n) => eprintln!("state edge: {n} batch(es) from the last run were not sent yet; sending them first"),
        Err(e) => eprintln!("state edge: outbox stays in memory only ({e})"),
    }
    *engine.follower.lock().unwrap() = Some(f.clone());
    let (f1, e1) = (f.clone(), engine.clone());
    std::thread::Builder::new().name("edge-uplink".into()).spawn(move || f1.uplink(e1)).expect("thread");
    let (f2, e2, h) = (f.clone(), engine.clone(), handle.clone());
    std::thread::Builder::new().name("edge-downlink".into()).spawn(move || f2.downlink(e2, h)).expect("thread");
    Some(hub::Space { key: hub::key(url), url: url.to_string(), machine: name, engine, follower: f })
}

fn serve(cfg: hub::Config) {
    let dir = data_dir();
    let engine = match engine::Engine::open(&dir) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("cannot open {}: {e}", dir.display());
            std::process::exit(1)
        }
    };
    let addr = address::listen();
    daemon::identity();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("runtime");
    let handle = rt.handle().clone();
    let spaces: Vec<hub::Space> = cfg.workspaces.iter().filter_map(|(u, c)| open_space(u, c, &handle)).collect();
    let hub = Arc::new(hub::Hub { local: engine.clone(), spaces, cfg, sessions: Default::default(), operator_key: localauth::load_or_create(&dir) });
    rt.block_on(async move {
        for e in std::iter::once(engine.clone()).chain(hub.spaces.iter().map(|s| s.engine.clone())) {
            let (scan_tx, scan_rx) = tokio::sync::mpsc::channel::<String>(256);
            *e.scan_tx.lock().unwrap() = Some(scan_tx);
            tokio::spawn(watch::run(e.clone(), scan_rx));
            tokio::spawn(git::run_fetcher(e.clone()));
            tokio::spawn(premerge::run_trials(e.clone()));
        }
        let (sem_tx, sem_rx) = tokio::sync::mpsc::channel::<semantic::Job>(64);
        *engine.semantic_tx.lock().unwrap() = Some(sem_tx);
        tokio::spawn(semantic::run(engine.clone(), sem_rx));
        let e2 = engine.clone();
        // a cloud workspace keeps its own time; only this machine can see that a process here is gone
        let edges: Vec<_> = hub.spaces.iter().map(|s| s.engine.clone()).collect();
        tokio::spawn(async move {
            let mut t = tokio::time::interval(std::time::Duration::from_secs(5));
            loop {
                t.tick().await;
                let (e, edges) = (e2.clone(), edges.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    e.tick();
                    edges.iter().for_each(|e| callers::bury(e));
                })
                .await;
            }
        });
        let listener = match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("cannot bind {addr}: {e}");
                std::process::exit(1)
            }
        };
        eprintln!(
            "state daemon on http://{addr}  data {}  version {} (replayed {} events{}){}",
            dir.display(),
            engine.version(),
            engine.replayed,
            if engine.skipped > 0 { format!(", SKIPPED {} UNREADABLE", engine.skipped) } else { String::new() },
            if semantic::llm_mode().is_some() { "  semantic: claude haiku" } else { "  semantic: markers only" }
        );
        for s in &hub.spaces {
            let n = hub.cfg.projects.values().filter(|u| **u == s.url).count();
            let what = if hub.cfg.default.as_deref() == Some(s.url.as_str()) { "every repository".to_string() } else { format!("{n} repositor{}", if n == 1 { "y" } else { "ies" }) };
            eprintln!("  edge \"{}\" of {}  ({what})", s.machine, s.url);
        }
        let h2 = hub.clone();
        let shutdown = async move {
            stop_signal().await;
            h2.local.snapshot_now();
            // an edge started again without the cloud goes on from here
            h2.spaces.iter().for_each(|s| s.engine.snapshot_now());
            // give the outboxes a moment to drain
            for _ in 0..20 {
                if h2.spaces.iter().all(|s| s.follower.queued() == 0) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            eprintln!("snapshot saved, bye");
        };
        axum::serve(listener, api::router(hub)).with_graceful_shutdown(shutdown).await.ok();
    });
}
