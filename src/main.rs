//! `state` — shared state and coordination for autonomous agents.
//!
//!   state up [URL]              start in the background, wire every agent, show what State sees
//!   state down [--unwire]       stop it (and remove the wiring)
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

mod api;
mod auth;
mod bench;
mod client;
mod cloud;
mod docs;
mod edge;
mod engine;
mod git;
mod hooks;
mod index;
mod mcp;
mod memory;
mod model;
mod persist;
mod reactor;
mod rpc;
mod semantic;
mod store;
mod up;
mod view;
mod wake;
#[cfg(test)]
mod e2e_test;

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("STATE_DIR") {
        return PathBuf::from(d);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".state")
}

fn usage() -> ! {
    eprintln!("usage: state <command>\n\n  up [URL] [--local] [--dry-run] [--no-service]\n  down [--unwire]\n  serve [--local | --cloud | --upstream URL --token T]\n  login [URL]    join LINK    logout\n  install REPO   mcp KIND     hook KIND\n  rpc METHOD [JSON]\n  cloud init NAME | cloud token WS NAME [ROLE] | cloud list\n  bench [N] | bench scale [FILES WORKTREES AGENTS OPS]\n  version\n\nDocs: https://github.com/diane-memory/state/tree/main/docs");
    std::process::exit(2)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("serve") => {
            let flag = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
            if args.iter().any(|a| a == "--cloud") {
                serve_cloud()
            } else if let Some(up) = flag("--upstream").or_else(|| std::env::var("STATE_UPSTREAM").ok()).or_else(|| if args.iter().any(|a| a == "--local") { None } else { saved().map(|c| c.0) }) {
                let token = flag("--token").or_else(|| std::env::var("STATE_TOKEN").ok()).or_else(|| saved().map(|c| c.1)).unwrap_or_else(|| {
                    eprintln!("edge mode needs a workspace token: --token st_… (or STATE_TOKEN)");
                    std::process::exit(2)
                });
                serve_edge(&up, &token)
            } else {
                serve()
            }
        }
        Some("cloud") => cloud_cli(&args[1..]),
        Some("up") => up::up(&args[1..]),
        Some("down") => up::down(&args[1..]),
        Some("version") | Some("--version") | Some("-V") => println!("state {}", env!("CARGO_PKG_VERSION")),
        Some("login") => login(args.get(1).cloned()),
        Some("join") => join(args.get(1).cloned().unwrap_or_else(|| usage())),
        Some("logout") => {
            let _ = std::fs::remove_file(config_path());
            println!("Disconnected. `state serve` runs locally again.");
        }
        Some("hook") => hook(args.get(1).map(|s| s.as_str()).unwrap_or("claude")),
        Some("mcp") => mcp::serve(args.get(1).map(|s| s.as_str()).unwrap_or("agent")),
        Some("rpc") => {
            let method = args.get(1).cloned().unwrap_or_else(|| usage());
            let params: serde_json::Value = args.get(2).and_then(|p| serde_json::from_str(p).ok()).unwrap_or(serde_json::json!({}));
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
        Some("install") => install(args.get(1).map(|s| s.as_str()).unwrap_or(".")),
        Some("bench") if args.get(1).map(|s| s == "scale").unwrap_or(false) => {
            let n = |i: usize, d: usize| args.get(i).and_then(|x| x.parse().ok()).unwrap_or(d);
            bench::scale(n(2, 3000), n(3, 10), n(4, 30), n(5, 3000))
        }
        Some("bench") => bench::run(args.get(1).and_then(|n| n.parse().ok()).unwrap_or(20_000)),
        _ => usage(),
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
    data_dir().join("config.json")
}

/// The saved connection: (workspace URL, token).
fn saved() -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(config_path()).ok()?).ok()?;
    Some((v["upstream"].as_str()?.to_string(), v["token"].as_str()?.to_string()))
}

fn save(upstream: &str, token: &str, name: &str) {
    let p = config_path();
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let _ = std::fs::write(&p, serde_json::to_string_pretty(&serde_json::json!({"upstream": upstream, "token": token, "machine": name})).unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    }
}

fn connected(upstream: &str, name: &str) {
    println!("Connected as \"{name}\" to {upstream}");
    // `state up` goes on by itself; on their own these commands say what is next
    if std::env::var("STATE_UP").is_err() {
        println!("Next: state up    (starts State in the background and wires your agents)");
    }
}

fn hostname() -> String {
    std::process::Command::new("hostname").arg("-s").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "machine".into())
}

/// `state login [URL]`: the machine shows a code, the person confirms it in the browser.
fn login(url: Option<String>) {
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
                    save(up, tok, &name);
                    connected(up, &name);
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
fn join(link: String) {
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
    let name = who["name"].as_str().unwrap_or("machine").to_string();
    save(&url, &token, &name);
    connected(&url, &name);
}

fn public_url() -> String {
    std::env::var("STATE_PUBLIC_URL").unwrap_or_else(|_| format!("http://localhost:{}", std::env::var("PORT").unwrap_or_else(|_| "8080".into()))).trim_end_matches('/').to_string()
}

fn cloud_cli(args: &[String]) {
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
            let (Some(ws), Some(name)) = (args.get(1), args.get(2)) else { usage() };
            let role = args.get(3).map(|s| s.as_str()).unwrap_or("agent");
            println!("{}", acc.create_token(ws, name, role).unwrap_or_else(|e| fail(e)));
        }
        Some("list") => {
            for (id, name) in acc.list() {
                println!("{id}\t{name}");
            }
        }
        _ => usage(),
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

/// Edge: the local daemon for this machine's agents, attached to a cloud workspace. Hooks are
/// answered locally from a replica; facts go up through an outbox; decisions come from the cloud.
fn serve_edge(upstream: &str, token: &str) {
    let upstream = upstream.trim_end_matches('/').to_string();
    // the cloud knows this machine by its token's name: worktree ids are "<name>:<path>"
    let who: serde_json::Value = match ureq::post(&format!("{upstream}/v1/session")).set("Authorization", &format!("Bearer {token}")).set("X-State", "1").call() {
        Ok(r) => r.into_json().unwrap_or_default(),
        Err(e) => {
            eprintln!("cannot reach the workspace at {upstream}: {e}");
            std::process::exit(1)
        }
    };
    let name = who["name"].as_str().unwrap_or("edge").to_string();
    std::env::set_var("STATE_UPSTREAM", &upstream);
    std::env::set_var("STATE_EDGE_NAME", &name);
    let dir = data_dir().join("edge").join(&index::hash_hex(upstream.as_bytes())[..12]);
    let engine = match engine::Engine::open(&dir) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("cannot open {}: {e}", dir.display());
            std::process::exit(1)
        }
    };
    let f = edge::Follower::new(&upstream, token, &name);
    match f.attach_store(&dir) {
        Ok(0) => {}
        Ok(n) => eprintln!("state edge: {n} batch(es) from the last run were not sent yet; sending them first"),
        Err(e) => eprintln!("state edge: outbox stays in memory only ({e})"),
    }
    *engine.follower.lock().unwrap() = Some(f.clone());
    let addr = std::env::var("STATE_ADDR").unwrap_or_else(|_| "127.0.0.1:7777".into());
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("runtime");
    let handle = rt.handle().clone();
    {
        let (f1, e1) = (f.clone(), engine.clone());
        std::thread::Builder::new().name("edge-uplink".into()).spawn(move || f1.uplink(e1)).expect("thread");
        let (f2, e2) = (f.clone(), engine.clone());
        std::thread::Builder::new().name("edge-downlink".into()).spawn(move || f2.downlink(e2, handle)).expect("thread");
    }
    rt.block_on(async move {
        let (scan_tx, scan_rx) = tokio::sync::mpsc::channel::<String>(256);
        *engine.scan_tx.lock().unwrap() = Some(scan_tx);
        tokio::spawn(git::run_scanner(engine.clone(), scan_rx));
        tokio::spawn(git::run_fetcher(engine.clone()));
        let listener = match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("cannot bind {addr}: {e}");
                std::process::exit(1)
            }
        };
        eprintln!("state edge \"{name}\" on http://{addr}  attached to {upstream}");
        let shutdown = async move {
            stop_signal().await;
            // give the outbox a moment to drain
            for _ in 0..20 {
                if f.queued() == 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        };
        axum::serve(listener, api::router(engine)).with_graceful_shutdown(shutdown).await.ok();
    });
}

fn serve() {
    let dir = data_dir();
    let engine = match engine::Engine::open(&dir) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("cannot open {}: {e}", dir.display());
            std::process::exit(1)
        }
    };
    let addr = std::env::var("STATE_ADDR").unwrap_or_else(|_| "127.0.0.1:7777".into());
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("runtime");
    rt.block_on(async move {
        let (scan_tx, scan_rx) = tokio::sync::mpsc::channel::<String>(256);
        *engine.scan_tx.lock().unwrap() = Some(scan_tx);
        tokio::spawn(git::run_scanner(engine.clone(), scan_rx));
        tokio::spawn(git::run_fetcher(engine.clone()));
        let (sem_tx, sem_rx) = tokio::sync::mpsc::channel::<semantic::Job>(64);
        *engine.semantic_tx.lock().unwrap() = Some(sem_tx);
        tokio::spawn(semantic::run(engine.clone(), sem_rx));
        let e2 = engine.clone();
        tokio::spawn(async move {
            let mut t = tokio::time::interval(std::time::Duration::from_secs(5));
            loop {
                t.tick().await;
                let e = e2.clone();
                let _ = tokio::task::spawn_blocking(move || e.tick()).await;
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
            "state daemon on http://{addr}  data {}  version {} (replayed {} events){}",
            dir.display(),
            engine.version(),
            engine.replayed,
            if semantic::llm_mode().is_some() { "  semantic: claude haiku" } else { "  semantic: markers only" }
        );
        let e3: Arc<engine::Engine> = engine.clone();
        let shutdown = async move {
            stop_signal().await;
            e3.snapshot_now();
            eprintln!("snapshot saved, bye");
        };
        axum::serve(listener, api::router(engine)).with_graceful_shutdown(shutdown).await.ok();
    });
}

fn install(repo: &str) {
    let repo = std::fs::canonicalize(repo).unwrap_or_else(|_| PathBuf::from(repo));
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| "state".into());
    // hooks run on every tool call: use the tiny dedicated binary when it sits next to this one
    let hook_exe = std::env::current_exe().ok().map(|p| p.with_file_name("state-hook")).filter(|p| p.exists()).map(|p| p.to_string_lossy().to_string());
    let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let hook = |kind: &str, ev: &str, matcher: Option<&str>| {
        let cmd = match &hook_exe {
            Some(h) => format!("{} {kind}", q(h)),
            None => format!("{} hook {kind}", q(&exe)),
        };
        let mut h = serde_json::json!({"hooks": [{"type": "command", "command": cmd, "timeout": 3}]});
        if let Some(m) = matcher {
            h["matcher"] = serde_json::json!(m);
        }
        let _ = ev;
        h
    };
    let events = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd"];
    let mut claude = serde_json::Map::new();
    let mut codex = serde_json::Map::new();
    for ev in events {
        let m = if ev == "PreToolUse" { Some("Write|Edit|MultiEdit|NotebookEdit|apply_patch") } else { None };
        claude.insert(ev.into(), serde_json::json!([hook("claude", ev, m)]));
        codex.insert(ev.into(), serde_json::json!([hook("codex", ev, None)]));
    }
    // Claude Code: merge into .claude/settings.json
    let cdir = repo.join(".claude");
    let _ = std::fs::create_dir_all(&cdir);
    let sp = cdir.join("settings.json");
    let mut settings: serde_json::Value = std::fs::read_to_string(&sp).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(serde_json::json!({}));
    settings["hooks"] = serde_json::Value::Object(claude);
    let _ = std::fs::write(&sp, serde_json::to_string_pretty(&settings).unwrap());
    // MCP for Claude Code (.mcp.json)
    let mp = repo.join(".mcp.json");
    let mut mcpj: serde_json::Value = std::fs::read_to_string(&mp).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(serde_json::json!({"mcpServers": {}}));
    mcpj["mcpServers"]["state"] = serde_json::json!({"command": exe, "args": ["mcp", "claude"]});
    let _ = std::fs::write(&mp, serde_json::to_string_pretty(&mcpj).unwrap());
    // Codex: project hooks
    let xdir = repo.join(".codex");
    let _ = std::fs::create_dir_all(&xdir);
    let _ = std::fs::write(xdir.join("hooks.json"), serde_json::to_string_pretty(&serde_json::json!({"hooks": codex})).unwrap());
    let hook_cmd = hook_exe.clone().unwrap_or(format!("{exe} hook"));
    println!("wired {}:", repo.display());
    println!("  .claude/settings.json  hooks -> {hook_cmd} claude");
    println!("  .mcp.json              MCP server \"state\"");
    println!("  .codex/hooks.json      hooks -> {hook_cmd} codex (approve once in Codex: /hooks)");
    println!("Your own Claude Code as operator (any folder):\n  claude mcp add --scope user state -- {exe} mcp operator");
    println!("Codex MCP (once per machine):\n  codex mcp add state -- {exe} mcp codex");
}
