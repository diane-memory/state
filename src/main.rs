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

/// Whoever reads the output may leave before its end (`state up | head -1`): the command still does
/// all it does, where the standard `println!` panics half way. (Tests keep the one that captures.)
#[cfg(not(test))]
macro_rules! println {
    ($($text:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($text)*);
    }};
}

mod access;
mod accounts;
mod agree;
mod address;
mod analyze;
mod api;
mod api_diff;
mod api_news;
mod args;
mod attention;
mod auth;
mod backlog;
mod bench;
mod branches;
mod brand;
mod briefing;
mod broken;
mod builton;
mod callers;
mod changes;
mod chaos;
mod claims;
mod client;
mod cloud;
mod cloud_api;
mod company;
mod connect;
mod contracts;
mod credit;
mod daemon;
mod docs;
mod deadlock;
mod delivery;
mod dialects;
mod digest;
mod edge;
mod engine;
mod failed;
mod errors;
mod fallback;
mod families;
mod feed;
mod git;
mod goals;
mod groundwork;
mod handover;
mod history;
mod hooks;
mod housekeeping;
mod hub;
mod light;
mod linescan;
mod localauth;
mod look;
mod loopback;
mod locktable;
mod identities;
mod imports;
mod impact;
mod index;
mod intake;
mod keepjson;
mod knowledge;
mod known;
mod land;
mod landed;
#[cfg(test)]
mod landed_test;
mod mcp;
mod memory;
mod model;
mod observe;
mod noted;
mod overlap;
mod params;
mod persist;
mod premerge;
mod process;
mod project;
mod push;
mod reactor;
mod recall;
mod replies;
mod rig;
mod routing;
mod rpc;
mod scan;
mod secrets;
mod tasks;
mod remains;
mod renamed;
mod wakes;
mod semantic;
mod serve;
mod sessions;
mod settings;
mod shell;
mod steps;
mod store;
mod stranded;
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
mod wiring;
mod withhold;
mod words;
#[cfg(test)]
mod scratch;
#[cfg(test)]
mod credit_test;
#[cfg(test)]
mod company_test;
#[cfg(test)]
mod contracts_test;
#[cfg(test)]
mod e2e_test;
#[cfg(test)]
mod mcp_test;
#[cfg(test)]
mod news_code_test;
#[cfg(test)]
mod news_test;
#[cfg(test)]
mod engine_test;
#[cfg(test)]
mod edge_test;
#[cfg(test)]
mod sessions_test;
#[cfg(test)]
mod stranded_test;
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
mod in_time_test;
#[cfg(test)]
mod builton_test;
#[cfg(test)]
mod broken_test;
#[cfg(test)]
mod known_test;
#[cfg(test)]
mod agree_test;
#[cfg(test)]
mod own_list_test;
#[cfg(test)]
mod together_test;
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
mod changes_test;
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
#[cfg(test)]
mod human_test;

pub(crate) use address::data_dir;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::time::Duration;
use usage::fail;

#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// A server's data: `STATE_DIR` or `~/.state`, wherever `state up` put this machine's daemon.
pub(crate) fn server_dir() -> std::path::PathBuf {
    std::env::var("STATE_DIR").map(Into::into).unwrap_or_else(|_| address::usual_dir())
}

/// The dashboard, signed in as the human: the key travels in the link's fragment (never sent to
/// a server or kept in history), and the page trades it for a cookie.
fn open_dashboard() {
    if let Some(agent) = localauth::inside_agent() {
        fail(format!("`state open` signs a browser in as the human, and this shell belongs to {agent}. Run it in your own terminal."))
    }
    let base = client::base();
    // the link carries the human's key: only to this machine's own daemon
    if base.starts_with("https://") {
        println!("{base}");
        return;
    }
    match daemon::look_at(&base) {
        daemon::Found::State(h) if h.mine() => {}
        daemon::Found::Nothing => fail(format!("State is not running on {base}. Start it: state up")),
        _ => fail(format!("What answers on {base} is not the State daemon of this data folder. See `state status`.")),
    }
    let url = format!("{}/#token={}", base.trim_end_matches('/'), localauth::load_or_create(&data_dir()));
    if connect::open_in_browser(&url) {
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
    let mut q = json!({"cwd": cwd, "mode": "due"});
    if let Some(m) = every {
        q["every_min"] = json!(m);
    }
    let mut since = 0u64;
    loop {
        match client::rpc("feed.take", q.clone()) {
            Ok(v) => {
                since = since.max(v["version"].as_u64().unwrap_or(0));
                if let Some(t) = v["text"].as_str().filter(|t| !t.is_empty()) {
                    let text = if as_json { v.to_string() } else { format!("{t}\n") };
                    // (nobody reads on: nothing is left to do)
                    let read = writeln!(std::io::stdout(), "{text}").and_then(|_| std::io::stdout().flush()).is_ok();
                    if until || !read {
                        return;
                    }
                }
            }
            Err(e) => {
                eprintln!("error: {e}");
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
        }
        match client::rpc_timeout("state.wait", json!({"since": since, "timeout_s": 50}), 60_000) {
            Ok(v) => since = v["version"].as_u64().unwrap_or(since),
            Err(_) => std::thread::sleep(Duration::from_secs(5)),
        }
    }
}

/// What State did for the team and what it cost them, in plain lines.
fn value(days: f64) {
    let v = client::rpc("state.value", json!({"days": days})).unwrap_or_else(|e| fail(format!("error: {e}")));
    let c = &v["caught"];
    let n = |k: &str| c[k].as_u64().unwrap_or(0);
    let agents = v["agents"].as_u64().unwrap_or(0);
    if agents == 0 {
        println!("No agent has worked here in the last {days} days. Is it set up: state status");
        return;
    }
    let hours = v["agent_hours"].as_f64().unwrap_or(0.0);
    let work = if hours < 0.1 { "a few minutes".to_string() } else { format!("{hours} agent-hours") };
    println!("Last {days} days: {}, {work} of work.\n", replies::plural(agents as usize, "agent"));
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
    if args.first().is_some_and(|c| c == light::BY_HAND) {
        return light::by_hand(&args[1..]);
    }
    usage::check(&args);
    let Some((command, args)) = args.split_first() else { return };
    let arg = |i: usize| args.get(i).map(String::as_str);
    let word = args.iter().find(|a| !a.starts_with('-')).map(String::as_str);
    let all = args.iter().any(|a| a == "--all");
    match command.as_str() {
        "up" => up::up(args),
        "down" => up::down(args),
        "status" => up::status(),
        "open" => open_dashboard(),
        "serve" => serve(args),
        "login" => {
            let cloud = std::env::var("STATE_CLOUD_URL").ok();
            let Some(server) = word.or(cloud.as_deref()) else {
                eprintln!("usage: state login https://your-state-server");
                std::process::exit(2)
            };
            connect::login(server, all);
            say_next();
        }
        "join" => {
            connect::join(word.unwrap_or_else(|| usage::stop("join", "which workspace? it needs a link")), all);
            say_next();
        }
        "logout" => connect::logout(arg(0)),
        "install" => up::install(arg(0).unwrap_or(".")),
        "hook" => hook(arg(0).unwrap_or("claude")),
        "mcp" => mcp::serve(arg(0).unwrap_or("agent")),
        "rpc" => rpc(arg(0).unwrap_or_else(|| usage::stop("rpc", "which method?")), arg(1).unwrap_or("{}")),
        "land" => land::run(args),
        "recall" => recall_code(args),
        "watch" => watch(args),
        "value" => value(arg(0).map(|d| d.parse().unwrap_or_else(|_| usage::stop("value", &format!("not a number of days: {d}")))).unwrap_or(7.0)),
        "check" => trial::run(args),
        "cloud" => cloud_cli(args),
        "bench" => bench(args),
        "version" | "--version" | "-V" => println!("state {}", env!("CARGO_PKG_VERSION")),
        _ => usage::stop("", "unknown command"),
    }
}

/// `state up` goes on by itself; after `login` and `join` it is what comes next.
fn say_next() {
    println!("Next: state up    (starts State in the background and wires your agents)");
}

fn serve(args: &[String]) {
    let has = |f: &str| args.iter().any(|a| a == f);
    let flag = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    if has("--cloud") {
        serve::cloud()
    } else if let Some(up) = flag("--upstream").or_else(|| std::env::var("STATE_UPSTREAM").ok()) {
        let token = flag("--token").or_else(|| std::env::var("STATE_TOKEN").ok()).unwrap_or_else(|| {
            eprintln!("edge mode needs a workspace token: --token st_… (or STATE_TOKEN)");
            std::process::exit(2)
        });
        // everything on this machine goes to that workspace, nothing is saved
        let up = up.trim_end_matches('/').to_string();
        let mut cfg = hub::Config { default: Some(up.clone()), ..Default::default() };
        cfg.workspaces.insert(up, hub::Conn { token, name: String::new() });
        serve::local(cfg)
    } else if has("--local") {
        serve::local(hub::Config::default())
    } else {
        serve::local(hub::Config::load())
    }
}

/// `state recall`: the human's, in their own terminal; an agent's shell only looks.
fn recall_code(args: &[String]) {
    let has = |f: &str| args.iter().any(|a| a == f);
    let close = args.iter().position(|a| a == "--close").and_then(|i| args.get(i + 1));
    let words: Vec<&String> = args.iter().enumerate().filter(|(i, a)| !a.starts_with('-') && (*i == 0 || args[i - 1] != "--close")).map(|(_, a)| a).collect();
    let (method, mut params) = match (close, &words[..]) {
        (Some(id), rest) => ("recall.close", json!({"id": id, "note": rest.iter().map(|w| w.as_str()).collect::<Vec<_>>().join(" ")})),
        (None, []) if has("--tell") => usage::stop("recall", "what is called back? FILE#FUNCTION"),
        (None, []) => ("recall.list", json!({})),
        (None, [_]) if has("--tell") => usage::stop("recall", "say why: those concerned read it"),
        (None, [target, why @ ..]) if has("--tell") => ("recall.open", json!({"resource": target, "text": why[0]})),
        (None, [target, ..]) => ("recall.show", json!({"resource": target})),
    };
    match localauth::inside_agent() {
        None => {
            client::act_as_human(localauth::load_or_create(&data_dir()));
            params["kind"] = json!("human");
        }
        Some(agent) if matches!(method, "recall.open" | "recall.close") => fail(format!("error: this shell belongs to {agent}, and a recall made here would read as the human's. An agent recalls code with state_tell (recall: \"src/net.ts#retry\", text: why) and closes its own with state_resolve.")),
        Some(_) => {}
    }
    if let Ok(here) = std::env::current_dir() {
        params["cwd"] = json!(here.to_string_lossy());
    }
    let v = client::rpc_timeout(method, params, 60_000).unwrap_or_else(|e| fail(format!("error: {e}")));
    match v["text"].as_str().filter(|_| !has("--json")) {
        Some(text) => println!("{text}"),
        None => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
    }
    if method == "recall.show" && !has("--json") && v["id"].is_null() {
        let why = words.get(1).map(|w| w.as_str()).unwrap_or("why it is wrong");
        println!("\nNobody was told. To tell those it concerns, now and later: state recall {} \"{}\" --tell", words[0], why.replace('"', "'"));
    }
}

fn rpc(method: &str, params: &str) {
    // the human's own terminal acts as the human; an agent's shell does not
    let humans = localauth::OPERATOR_ONLY.contains(&method);
    match localauth::inside_agent() {
        None => client::act_as_human(localauth::load_or_create(&data_dir())),
        Some(agent) if humans => fail(format!("error: {method} is the human's to do, and this shell belongs to {agent}. Run it in your own terminal, or use the dashboard (`state open`).")),
        Some(_) => {}
    }
    let mut params: Value = serde_json::from_str(params).unwrap_or_else(|e| usage::stop("rpc", &format!("the parameters are not JSON ({e})")));
    // what only the human may do is asked for by the human, about the folder they stand in
    if let Some(p) = params.as_object_mut().filter(|_| humans) {
        p.entry("kind").or_insert("human".into());
        if let Ok(here) = std::env::current_dir() {
            p.entry("cwd").or_insert(here.to_string_lossy().into());
        }
    }
    let v = client::rpc(method, params).unwrap_or_else(|e| fail(format!("error: {e}")));
    match v["text"].as_str() {
        Some(text) => println!("{text}"),
        None => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
    }
}

fn bench(args: &[String]) {
    let n = |i: usize, default: usize| args.get(i).and_then(|x| x.parse().ok()).unwrap_or(default);
    match args.first().map(String::as_str) {
        Some("swarm") => swarm::run(&args[1..]),
        Some("chaos") => chaos::run(&args[1..]),
        Some("scale") => bench::scale(n(1, 3000), n(2, 10), n(3, 30), n(4, 3000)),
        _ => bench::run(n(0, 20_000)),
    }
}

/// Hook client, for where `state-hook` is not: never blocks or breaks the agent. With the daemon
/// down or slow the agent goes on.
fn hook(kind: &str) {
    let mut payload = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut payload);
    let ask = !payload.is_empty() && !std::env::var("STATE_DISABLE").is_ok_and(|v| v == "1");
    let answer = ask.then(|| client::hook(kind, &payload)).flatten();
    match answer {
        Some(answer) if !answer.trim().is_empty() => print!("{answer}"),
        _ => print!("{}", fallback::answer_to(kind, &payload)),
    }
}

fn public_url() -> String {
    std::env::var("STATE_PUBLIC_URL").unwrap_or_else(|_| format!("http://localhost:{}", std::env::var("PORT").unwrap_or_else(|_| "8080".into()))).trim_end_matches('/').to_string()
}

fn cloud_cli(args: &[String]) {
    // opening the storage creates it: only for a command that needs it
    if !matches!(args.first().map(|s| s.as_str()), Some("init" | "token" | "list" | "tokens" | "revoke")) {
        usage::stop("cloud", "what should it do?")
    }
    let postgres = std::env::var("DATABASE_URL").ok().filter(|u| u.starts_with("postgres"));
    let mut acc = accounts::Accounts::open(&server_dir(), postgres.as_deref()).unwrap_or_else(|e| fail(format!("cannot open accounts: {e}")));
    let fail = |e: String| -> ! { fail(format!("error: {e}")) };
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
            const DAY: i64 = 86_400_000;
            let now = model::now_ms();
            let when = |ms: i64| if ms == 0 { "-".to_string() } else { format!("{}d ago", (now - ms) / DAY) };
            println!("id\tname\trole\tcreated\tlast used\tstatus");
            for t in acc.list_tokens(ws).unwrap_or_else(|e| fail(e)) {
                let n = |k: &str| t[k].as_i64().unwrap_or(0);
                let status = match (n("revoked"), n("expires")) {
                    (1.., _) => "revoked".to_string(),
                    (_, t) if t > 0 && t < now => "expired".into(),
                    (_, t) if t > 0 => format!("expires in {}d", (t - now) / DAY),
                    _ => "active".into(),
                };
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

