//! `state serve`: this machine's daemon, also as an edge of the workspaces the machine is connected
//! to, and the server for many workspaces. Both run until they are told to stop, and save a snapshot.

use std::future::IntoFuture;
use crate::engine::Engine;
use crate::usage::fail;
use crate::{address, api, cloud, cloud_api, connect, daemon, data_dir, edge, git, hub, localauth, premerge, semantic, watch};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

/// Ctrl-c or SIGTERM (what container platforms send before stopping an instance).
async fn stop_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

async fn listen(addr: &str) -> TcpListener {
    TcpListener::bind(addr).await.unwrap_or_else(|e| fail(format!("cannot bind {addr}: {e}")))
}

/// `state serve [--local | --upstream URL --token T]`
pub fn local(cfg: hub::Config) {
    let dir = data_dir();
    // it stays with this folder, and the agents it wakes find it, whatever a later `state up` is given
    let _ = std::fs::create_dir_all(&dir);
    let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
    std::env::set_var("STATE_DIR", &dir);
    // the log has one writer
    if let Some(pid) = daemon::holder() {
        fail(format!("a State daemon (pid {pid}) runs with {} already: `state status`", dir.display()))
    }
    let engine = Engine::open(&dir).unwrap_or_else(|e| fail(format!("cannot open {}: {e}", dir.display())));
    let addr = address::listen();
    daemon::identity();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("runtime");
    let (mut spaces, mut closed) = (vec![], vec![]);
    for (url, conn) in &cfg.workspaces {
        match open_space(url, conn, rt.handle()) {
            Ok(space) => spaces.push(space),
            Err(why) => {
                eprintln!("state: {url} is not open here: {why}; its repositories stay on this machine until State is started again");
                closed.push((url.clone(), why));
            }
        }
    }
    let hub = Arc::new(hub::Hub { local: engine, spaces, closed, cfg, saved: hub::Config::load_checked().unwrap_or_default().mark(), sessions: Default::default(), operator_key: localauth::load_or_create(&dir) });
    hub.introduce();
    rt.block_on(async move {
        start_background(&hub);
        let listener = listen(&addr).await;
        say_started(&hub, &addr, &dir);
        // (once the port is ours: no other daemon is at these runs)
        std::iter::once(&hub.local).chain(hub.spaces.iter().map(|s| &s.engine)).for_each(crate::wake::take_up);
        let until = stopped(hub.clone());
        answer_until(until, |stop| axum::serve(listener, api::router(hub)).with_graceful_shutdown(stop).into_future()).await;
    });
}

/// What the daemon does beside answering.
pub(crate) fn start_background(hub: &hub::Hub) {
    let edges: Vec<Arc<Engine>> = hub.spaces.iter().map(|s| s.engine.clone()).collect();
    let engine = hub.local.clone();
    for e in std::iter::once(&engine).chain(&edges) {
        let (scan_tx, scan_rx) = tokio::sync::mpsc::channel::<String>(256);
        *e.scan_tx.lock().unwrap() = Some(scan_tx);
        tokio::spawn(watch::run(e.clone(), scan_rx));
        tokio::spawn(git::run_fetcher(e.clone()));
        tokio::spawn(premerge::run_trials(e.clone()));
    }
    let (sem_tx, sem_rx) = tokio::sync::mpsc::channel::<semantic::Job>(64);
    *engine.semantic_tx.lock().unwrap() = Some(sem_tx);
    tokio::spawn(semantic::run(engine.clone(), sem_rx));
    tokio::spawn(async move {
        let mut t = tokio::time::interval(Duration::from_secs(5));
        loop {
            t.tick().await;
            let (e, edges) = (engine.clone(), edges.clone());
            let _ = tokio::task::spawn_blocking(move || {
                e.tick();
                crate::recall::look_again(&e);
                edges.iter().for_each(|e| e.look_here());
            })
            .await;
        }
    });
}

fn say_started(hub: &hub::Hub, addr: &str, dir: &std::path::Path) {
    let engine = &hub.local;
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
}

type Stop = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

/// Serves until `stop`, then lets the answers under way finish, for a moment: the stream of an open
/// dashboard never ends by itself, and whoever starts the next daemon waits for this one.
async fn answer_until<F: std::future::Future>(stop: impl std::future::Future<Output = ()> + Send + 'static, serve: impl FnOnce(Stop) -> F) {
    let (told, stopping) = tokio::sync::oneshot::channel::<()>();
    let server = serve(Box::pin(async move {
        stop.await;
        let _ = told.send(());
    }));
    let late = async {
        let _ = stopping.await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    tokio::select! {
        _ = server => {}
        _ = late => {}
    }
}

/// Ends when the daemon is told to stop and has saved what it holds.
async fn stopped(hub: Arc<hub::Hub>) {
    stop_signal().await;
    hub.local.snapshot_now();
    // an edge started again without the cloud goes on from here
    hub.spaces.iter().for_each(|s| s.engine.snapshot_now());
    // give the outboxes a moment to drain
    for _ in 0..20 {
        if hub.spaces.iter().all(|s| s.follower.queued() == 0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    eprintln!("snapshot saved, bye");
}

/// One edge per connected workspace: hooks are answered locally from a replica; facts go up
/// through an outbox; decisions come from the cloud.
fn open_space(url: &str, conn: &hub::Conn, handle: &tokio::runtime::Handle) -> Result<hub::Space, String> {
    // the cloud knows this machine by its token's name: worktree ids are "<name>:<path>"
    let who = connect::session(url, &conn.token, Duration::from_secs(5)).ok();
    let name = who.as_ref().and_then(|w| w["name"].as_str()).unwrap_or(&conn.name).to_string();
    if name.is_empty() {
        return Err("its server cannot be reached, and this machine's name there is not known yet".into());
    }
    if who.is_none() {
        eprintln!("state: {url} does not answer; working from the local copy, changes wait in the outbox");
    }
    let dir = data_dir().join("edge").join(hub::key(url));
    let engine = Engine::open_edge(&dir, &name).map_err(|e| format!("cannot open {}: {e}", dir.display()))?;
    let f = edge::Follower::new(url, &conn.token, &name);
    match f.attach_store(&dir) {
        Ok(0) => {}
        Ok(n) => eprintln!("state edge: {n} batch(es) from the last run were not sent yet; sending them first"),
        Err(e) => eprintln!("state edge: outbox stays in memory only ({e})"),
    }
    f.recall(&engine);
    f.follows(&engine);
    *engine.follower.lock().unwrap() = Some(f.clone());
    let (f1, e1) = (f.clone(), engine.clone());
    std::thread::Builder::new().name("edge-uplink".into()).spawn(move || f1.uplink(e1)).expect("thread");
    let (f2, e2, h) = (f.clone(), engine.clone(), handle.clone());
    std::thread::Builder::new().name("edge-downlink".into()).spawn(move || f2.downlink(e2, h)).expect("thread");
    Ok(hub::Space { key: hub::key(url), url: url.to_string(), machine: name, engine, follower: f })
}

/// `state serve --cloud`
pub fn cloud() {
    let dir = crate::server_dir();
    // the test login must never reach a public server
    let public = std::env::var("STATE_PUBLIC_URL").is_ok_and(|u| !u.contains("://localhost") && !u.contains("://127.0.0.1"));
    if public && std::env::var("STATE_DEV_LOGIN").is_ok_and(|v| v == "1") {
        eprintln!("refusing to start: STATE_DEV_LOGIN is for local development only");
        std::process::exit(2)
    }
    let c = cloud::Cloud::open(dir.clone()).unwrap_or_else(|e| fail(format!("cannot open {}: {e}", dir.display())));
    let addr = std::env::var("STATE_ADDR").unwrap_or_else(|_| format!("0.0.0.0:{}", std::env::var("PORT").unwrap_or_else(|_| "8080".into())));
    let n = c.accounts.lock().unwrap().list().len();
    // the blocking Postgres client must be dropped outside the runtime: keep a handle out here
    let keep = c.clone();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
    rt.block_on(async move {
        let listener = listen(&addr).await;
        eprintln!("state cloud on http://{addr}  storage {}  {n} workspace(s)", if c.db_url.is_some() { "postgres" } else { "sqlite" });
        let c2 = c.clone();
        let shutdown = async move {
            stop_signal().await;
            eprintln!("stopping: saving snapshots");
            let _ = tokio::task::spawn_blocking(move || c2.shutdown()).await;
        };
        answer_until(shutdown, |stop| axum::serve(listener, cloud_api::router(c).into_make_service_with_connect_info::<std::net::SocketAddr>()).with_graceful_shutdown(stop).into_future()).await;
    });
    drop(rt);
    drop(keep);
}
