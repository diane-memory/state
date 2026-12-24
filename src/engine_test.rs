//! The engine under trouble and under weight: a step is recorded whole or not at all.

use crate::engine::{Engine, BREAK};
use crate::model::*;
use crate::store::StoreCfg;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

pub(crate) struct Dir(pub PathBuf);

impl Dir {
    pub(crate) fn new(name: &str) -> Dir {
        Dir(crate::scratch::dir(&format!("engine-{name}")))
    }
    fn engine(&self) -> Arc<Engine> {
        Engine::open(&self.0).unwrap()
    }
}

/// Two processes may open one data folder at the same moment, when it is new or from an old version.
#[test]
fn a_log_opened_by_several_at_once_is_made_once() {
    for old in [false, true] {
        for _ in 0..20 {
            let d = Dir::new("together");
            if old {
                rusqlite::Connection::open(d.0.join("state.db")).unwrap().execute_batch("CREATE TABLE events(seq INTEGER PRIMARY KEY, ts INTEGER NOT NULL, v INTEGER NOT NULL, actor TEXT NOT NULL, kind TEXT NOT NULL, idem TEXT UNIQUE, body TEXT NOT NULL);").unwrap();
            }
            let at_once = std::sync::Barrier::new(6);
            std::thread::scope(|s| {
                let open = || {
                    at_once.wait();
                    crate::accounts::Accounts::open(&d.0, None)?;
                    crate::store::Log::open(&d.0).map(|_| ())
                };
                let all: Vec<_> = (0..6).map(|_| s.spawn(open)).collect();
                for t in all {
                    assert_eq!(t.join().unwrap(), Ok(()), "a log from an old version: {old}");
                }
            });
        }
    }
}

/// A log that another program holds locked is an error after some seconds, not a start that never ends.
#[test]
fn a_locked_log_is_an_error_and_not_a_wait() {
    let d = Dir::new("locked").0;
    let other = rusqlite::Connection::open(d.join("state.db")).unwrap();
    other.execute_batch("BEGIN EXCLUSIVE; CREATE TABLE x(a);").unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(crate::store::Log::open(&d).map(|_| ())));
    let r = rx.recv_timeout(std::time::Duration::from_secs(30)).expect("still waiting after 30 s");
    assert!(r.as_ref().is_err_and(|e| e.contains("locked")), "{r:?}");
}

fn seen(i: usize) -> Body {
    let w = format!("/w{i}");
    Body::AgentSeen { agent: format!("claude-{i}"), kind: "claude".into(), name: format!("claude · w{i}"), session: format!("s{i}"), cwd: w.clone(), repo: Some("shop~1".into()), worktree: Some(w), branch: Some(format!("b{i}")), teammate: false }
}

fn touch(i: usize, file: &str, action: &str) -> Body {
    Body::Touched { agent: format!("claude-{i}"), resource: format!("file:shop~1/{file}"), action: action.into(), worktree: Some(format!("/w{i}")), file: None, via: "hook".into() }
}

fn json(e: &Engine) -> serde_json::Value {
    e.read(|s| serde_json::to_value(s).unwrap())
}

/// The log can be out of reach for a moment (another program holds the file, the disk is full).
/// The caller hears it, nothing of the step stays, and the same step sent again is a first try.
#[test]
fn a_step_that_could_not_be_written_can_be_sent_again() {
    let d = Dir::new("append");
    let e = d.engine();
    e.commit("claude-1", None, vec![seen(1)]).unwrap();
    let before = json(&e);
    let other = rusqlite::Connection::open(d.0.join("state.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(e.commit("claude-2", Some("step-1".into()), vec![seen(2)]).is_err());
    assert_eq!(json(&e), before);
    assert_eq!(e.metrics.failed_steps.load(Relaxed), 1);
    other.execute_batch("ROLLBACK").unwrap();
    let again = e.commit("claude-2", Some("step-1".into()), vec![seen(2)]).unwrap();
    assert!(!again.duplicate && again.events.len() == 1);
    assert!(e.read(|s| s.agents.contains_key("claude-2")));
    assert!(e.commit("claude-2", Some("step-1".into()), vec![seen(2)]).unwrap().duplicate);
}

/// A bug halfway through a step leaves the state as the log has it, and the next step is fine.
#[test]
fn a_bug_inside_a_step_leaves_nothing_of_it() {
    let d = Dir::new("apply");
    let e = d.engine();
    e.commit("claude-1", None, vec![seen(1)]).unwrap();
    let before = json(&e);
    BREAK.with(|b| b.set(Some("apply")));
    let r = e.commit("claude-2", Some("step-1".into()), vec![seen(2), touch(2, "a.ts", "write")]);
    BREAK.with(|b| b.set(None));
    assert!(r.is_err());
    assert_eq!(json(&e), before);
    assert_eq!(e.commit("claude-2", Some("step-1".into()), vec![seen(2)]).unwrap().events[0].seq, 2);
}

/// A bug in the reactor costs the news about an event, never the event.
#[test]
fn a_bug_in_the_reactor_does_not_lose_the_event() {
    let d = Dir::new("react");
    let e = d.engine();
    e.commit("claude-1", None, vec![seen(1), seen(2), touch(1, "a.ts", "write")]).unwrap();
    BREAK.with(|b| b.set(Some("react")));
    let r = e.commit("claude-2", None, vec![touch(2, "a.ts", "write")]);
    BREAK.with(|b| b.set(None));
    assert_eq!(r.unwrap().events.len(), 1);
    assert!(e.read(|s| s.touches["file:shop~1/a.ts"].contains_key("claude-2")));
    assert_eq!(e.metrics.failed_reactions.load(Relaxed), 1);
}

fn note(to: usize, n: usize, key: &str) -> Body {
    Body::Notified { n: Notification { id: String::new(), agent: format!("claude-{to}"), kind: "note".into(), severity: "high".into(), text: format!("message <{n}>"), refs: vec![], created: now_ms(), acked: false, key: key.into(), from: None } }
}

/// What waits for an agent comes from the index, in the order a look at everything gives.
#[test]
fn what_waits_for_an_agent_is_found_without_a_look_at_the_rest() {
    let d = Dir::new("pending");
    let e = d.engine();
    let mut step = vec![seen(1), seen(2)];
    step.extend((0..30).map(|n| note(1 + n % 2, n, &if n % 3 == 0 { String::new() } else { format!("k{}", n % 9) })));
    e.commit("x", None, step).unwrap();
    let first = e.read(|s| s.pending_for("claude-1")[0].id.clone());
    e.commit("claude-1", None, vec![Body::Acked { agent: "claude-1".into(), ids: vec![first] }]).unwrap();
    let ids = |s: &State| -> Vec<Vec<String>> { ["claude-1", "claude-2", "claude"].iter().map(|a| s.pending_for(a).iter().map(|n| n.id.clone()).collect()).collect() };
    let mut scanned = e.read(|s| s.clone());
    scanned.indexed = false;
    assert_eq!(e.read(&ids), ids(&scanned));
    assert!(e.read(&ids).iter().take(2).all(|v| v.len() > 3));
}

/// One agent runs several tools at once; each message reaches it in one of them.
#[test]
fn parallel_hooks_of_one_agent_say_a_message_once() {
    let d = Dir::new("deliver");
    let e = d.engine();
    e.commit("claude-1", None, vec![seen(1)]).unwrap();
    for n in 0..60 {
        e.commit("x", None, vec![note(1, n, "")]).unwrap();
        let start = std::sync::Barrier::new(4);
        let said: usize = std::thread::scope(|s| {
            let run = || {
                start.wait();
                crate::delivery::deliver_for(&e, "claude-1", 8, Some(&[])).contains(&format!("message <{n}>")) as usize
            };
            let hooks: Vec<_> = (0..4).map(|_| s.spawn(run)).collect();
            hooks.into_iter().map(|h| h.join().unwrap()).sum()
        });
        assert_eq!(said, 1, "message {n}");
    }
    assert!(e.read(|s| s.pending_for("claude-1").is_empty()));
}

/// Whoever looks at the whole workspace holds nobody up: a step is recorded meanwhile, and the
/// next look has it.
#[test]
fn a_look_at_the_whole_workspace_does_not_stop_the_writer() {
    let d = Dir::new("survey");
    let e = d.engine();
    e.commit("claude-1", None, vec![seen(1)]).unwrap();
    e.survey(|s| {
        std::thread::scope(|t| t.spawn(|| e.commit("claude-2", None, vec![seen(2), touch(2, "a.ts", "write")]).unwrap()).join().unwrap());
        assert_eq!(s.agents.len(), 1);
    });
    let copy = |e: &Engine| e.survey(|s| serde_json::to_value(s).unwrap());
    assert_eq!(copy(&e), json(&e));
    // a state that came from elsewhere (an edge's replica) replaces the copy too
    let mut other = State::default();
    other.apply(&Event { seq: 7, ts: 1, v: 1, actor: "x".into(), idem: None, cause: None, body: seen(9) });
    e.replace_state(other);
    assert_eq!(copy(&e), json(&e));
    // and one nobody has read for a while is given up, and made again when asked for
    e.tick_at(now_ms() + 3_600_000);
    assert_eq!(copy(&e), json(&e));
}

/// History is read from memory as far as it goes and from the log before that, without a gap; the
/// snapshots are written in the background, and a start from one gives the same state.
/// (On Postgres too, which is written behind the engine, when STATE_TEST_PG points at one.)
#[test]
fn history_and_snapshots_span_memory_and_the_log() {
    spans(&Dir::new("history"), StoreCfg::Sqlite);
    if let Ok(url) = std::env::var("STATE_TEST_PG") {
        spans(&Dir::new("history-pg"), StoreCfg::Postgres { url, workspace: format!("history-{}", now_ms()) });
    }
}

fn spans(d: &Dir, cfg: StoreCfg) {
    let open = || Engine::open_cfg(&d.0, &cfg, false).unwrap();
    let e = open();
    e.commit("claude-1", None, vec![seen(1)]).unwrap();
    for n in 0..45 {
        e.commit("claude-1", None, (0..500).map(|i| touch(1, &format!("f{}.ts", (n * 500 + i) % 300), "read")).collect()).unwrap();
    }
    let all = e.version();
    assert!(all > 22_000, "{all}");
    let back: Vec<Seq> = e.history_before(Seq::MAX / 2, 1_000_000).iter().map(|e| e.seq).collect();
    assert_eq!(back, (1..=all).rev().collect::<Vec<_>>());
    let mut on = vec![];
    while let Some(last) = e.history_after(on.last().copied().unwrap_or(0), 5000).last().map(|l| l.seq) {
        on.extend(on.last().copied().unwrap_or(0) + 1..=last);
    }
    assert_eq!(on.len() as Seq, all);
    // a period starts where the log has it, without a read of what came before
    let half = e.history_after(9_999, 1)[0].ts;
    let first = e.history_after(0, 1_000_000).iter().find(|e| e.ts >= half).unwrap().seq;
    assert_eq!((e.seq_before(half), e.seq_before(0), e.seq_before(now_ms() + 1000)), (first - 1, 0, all));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while e.metrics.snapshots.load(Relaxed) == 0 && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(e.metrics.snapshots.load(Relaxed) > 0);
    e.snapshot_now();
    if e.persister.is_some() {
        std::thread::sleep(std::time::Duration::from_secs(2)); // (its snapshot follows the events)
    }
    let again = open();
    assert_eq!((again.replayed, json(&again)), (0, json(&e)));
}

/// However many keyed steps there were, the last ones are known when they come again: on Postgres
/// memory alone knows them.
#[test]
fn a_step_sent_twice_counts_once_after_any_number_of_steps() {
    let twice = |d: &Dir, cfg: &StoreCfg| {
        let e = Engine::open_cfg(&d.0, cfg, false).unwrap();
        e.inner.lock().unwrap().idems.extend((0..50_000).map(|i| format!("old-{i}")));
        let send = || e.commit("claude-1", Some("the step".into()), vec![seen(1)]).unwrap().duplicate;
        assert!(!send());
        assert!(e.inner.lock().unwrap().idems.contains("the step"));
        assert!(send() && e.version() == 1);
    };
    twice(&Dir::new("twice"), &StoreCfg::Sqlite);
    if let Ok(url) = std::env::var("STATE_TEST_PG") {
        twice(&Dir::new("twice-pg"), &StoreCfg::Postgres { url, workspace: format!("twice-{}", now_ms()) });
    }
}

/// A database that is behind by more than memory holds: nothing is forgotten before it is written.
#[test]
fn postgres_history_has_no_gap_while_the_log_is_behind() {
    let Ok(url) = std::env::var("STATE_TEST_PG") else { return };
    let (d, ws) = (Dir::new("behind"), format!("behind-{}", now_ms()));
    let e = Engine::open_cfg(&d.0, &StoreCfg::Postgres { url: url.clone(), workspace: ws.clone() }, false).unwrap();
    // every write of this workspace waits for this row
    let mut other = crate::store::pg_connect(&url).unwrap();
    let mut held = other.transaction().unwrap();
    held.execute("SELECT 1 FROM state_ws WHERE ws=$1 FOR UPDATE", &[&ws]).unwrap();
    for _ in 0..42 {
        e.commit("claude-1", None, (0..500).map(seen).collect()).unwrap();
    }
    let all = |e: &Engine| e.history_before(Seq::MAX / 2, 1_000_000).iter().map(|e| e.seq).eq((1..=e.version()).rev());
    assert!(all(&e), "while the database is behind");
    held.rollback().unwrap();
    assert!(e.wait_durable(e.version(), 60_000) && all(&e), "and when it has caught up");
}

/// The page of a file says the same thing each time: its branches in order, and the public API most
/// of them have.
#[test]
fn a_files_page_does_not_change_with_the_wind() {
    let d = Dir::new("file-page");
    let e = Engine::open(&d.0).unwrap();
    let branches = ["b0", "b1", "b2", "b3", "b4", "b5", "b6", "b7"];
    for (i, b) in branches.iter().enumerate() {
        let wt = Worktree { path: format!("/w/{b}"), repo: "r~1".into(), name: b.to_string(), branch: b.to_string(), ..Default::default() };
        e.commit("git", None, vec![Body::WorktreeState { wt }]).unwrap();
        let api = if i % 3 == 0 { "export const tax: string" } else { "export const tax: number" };
        let file = crate::analyze::FileInfo { hash: format!("h{}", i % 3), exports: [api.to_string()].into(), ..Default::default() };
        e.index.write().unwrap().put("file:r~1/a.ts".into(), &format!("/w/{b}"), Arc::new(file));
    }
    let page = crate::view::file_view(&e, "file:r~1/a.ts");
    let on: Vec<&str> = page["versions"].as_array().unwrap().iter().map(|v| v["branch"].as_str().unwrap()).collect();
    assert_eq!((on, &page["api"]), (branches.to_vec(), &serde_json::json!(["export const tax: number"])));
}

/// The dashboard's page stays readable, and small, on a log of months: old sessions are named but
/// not listed, and thousands of leftovers are counted, with the newest at hand.
#[test]
fn the_page_leaves_out_what_is_long_over() {
    let d = Dir::new("page");
    let e = d.engine();
    let long_ago = now_ms() - 8 * 86_400_000;
    TEST_NOW.with(|t| t.set(Some(long_ago)));
    e.commit("x", None, vec![seen(1), Body::AgentState { agent: "claude-1".into(), status: "ended".into() }]).unwrap();
    TEST_NOW.with(|t| t.set(None));
    e.commit("x", None, vec![seen(2), Body::AgentState { agent: "claude-2".into(), status: "ended".into() }]).unwrap();
    let snap = crate::view::snapshot(&e);
    let listed: Vec<&str> = snap["agents"].as_array().unwrap().iter().filter_map(|a| a["id"].as_str()).collect();
    assert_eq!(listed, ["claude-2"]);
    assert_eq!(snap["labels"]["claude-1"], "claude · w1");

    let left = (0..150).map(|i| serde_json::json!({"id": format!("problem:x{i}"), "kind": "Problem", "severity": "info", "dormant": true, "repo": "shop~1", "since": i})).collect();
    let folded = crate::attention::fold_leftovers(left);
    assert_eq!(folded.len(), 1);
    assert_eq!(folded[0]["title"], "150 things left in shop by work that stopped");
    assert_eq!((folded[0]["items"].as_array().unwrap().len(), folded[0]["items"][0]["since"].as_i64()), (100, Some(149)));
}

/// A codemod, a pull or a branch switch changes many APIs in one step: whoever works on any of
/// them hears of it, not only those on the first few.
#[test]
fn a_step_that_changes_many_apis_reaches_everyone_on_them() {
    let d = Dir::new("codemod");
    let e = d.engine();
    let (agents, files) = (20, 40);
    e.commit("x", None, (0..=agents).map(seen).collect()).unwrap();
    for i in 1..=agents {
        e.commit("x", None, (0..files).map(|f| touch(i, &format!("m{f}.ts"), "write")).collect()).unwrap();
    }
    let change = |f: usize| Body::ContractChanged {
        agent: Some("claude-0".into()),
        resource: format!("file:shop~1/m{f}.ts"),
        worktree: Some("/w0".into()),
        removed: vec![format!("export function f{f}(a)")],
        added: vec![format!("export function f{f}(a, b)")],
        contract: Some(format!("c{f}")),
        exports: vec![format!("export function f{f}(a, b)")],
    };
    e.commit("git", None, (0..files).map(change).collect()).unwrap();
    let told = e.read(|s| s.notifications.values().filter(|n| n.kind == "contract_changed").count());
    assert_eq!(told, agents * files);
    assert_eq!(e.metrics.reactions_cut.load(Relaxed), 0);
}

/// `cargo test --release a_large_codemod -- --ignored --nocapture`: how long such a step holds the
/// writer.
#[test]
#[ignore]
fn a_large_codemod_takes() {
    let d = Dir::new("codemod-large");
    let e = d.engine();
    e.commit("x", None, (0..=50).map(seen).collect()).unwrap();
    for i in 1..=50 {
        e.commit("x", None, (0..200).map(|f| touch(i, &format!("m{f}.ts"), "read")).collect()).unwrap();
    }
    let change = |f: usize| Body::ContractChanged { agent: Some("claude-0".into()), resource: format!("file:shop~1/m{f}.ts"), worktree: Some("/w0".into()), removed: vec!["export function f(a)".into()], added: vec!["export function f(a, b)".into()], contract: Some("c".into()), exports: vec!["export function f(a, b)".into()] };
    let t = std::time::Instant::now();
    let n = e.commit("git", None, (0..200).map(change).collect()).unwrap().events.len();
    eprintln!("200 APIs, 50 readers: {n} events in {:?}", t.elapsed());
}

/// What sessions left behind that ended over a week ago leaves the state, which would otherwise
/// only grow. Whoever is still here, and whoever left this week, keeps everything; a restart from
/// the log gives the same state.
#[test]
fn what_ended_sessions_left_behind_is_forgotten() {
    let d = Dir::new("forget");
    let day = 86_400_000;
    let now = now_ms();
    let at = |days: i64| TEST_NOW.with(|t| t.set(Some(now - days * day)));
    let ended = |i: usize| Body::AgentState { agent: format!("claude-{i}"), status: "ended".into() };
    let e = d.engine();
    // 1 and 2 collide on a file and end; 3 collides with them and is still here; 4 ends this week
    at(20);
    e.commit("x", None, vec![seen(1), seen(2), touch(1, "old.ts", "write"), touch(2, "old.ts", "write"), touch(1, "shared.ts", "write"), note(1, 1, "k"), note(1, 2, "")]).unwrap();
    e.commit("x", None, vec![ended(1), ended(2)]).unwrap();
    at(9);
    e.commit("x", None, vec![seen(3), seen(4), touch(3, "shared.ts", "write"), note(3, 3, "k"), note(4, 4, "k"), touch(4, "new.ts", "read")]).unwrap();
    at(3);
    e.commit("x", None, vec![ended(4)]).unwrap();
    let open = |a: usize, b: usize| Body::ConflictOpened { conflict: Conflict { id: format!("x-{a}-{b}"), key: format!("k-{a}-{b}"), kind: "overlap".into(), severity: "warn".into(), title: "t".into(), detail: String::new(), agents: vec![format!("claude-{a}"), format!("claude-{b}")], resources: vec![], refs: vec![], status: "open".into(), created: now - 20 * day, resolved_by: None, resolution: None, resolved_at: None, check: None } };
    e.commit("x", None, vec![open(1, 2), open(1, 3), open(2, 4)]).unwrap();
    TEST_NOW.with(|t| t.set(None));
    e.commit("claude-3", None, vec![touch(3, "shared.ts", "read")]).unwrap();

    e.tick();
    e.read(|s| {
        assert!(s.agents.contains_key("claude-1"), "who was here is still known");
        assert_eq!(s.touches.keys().collect::<Vec<_>>(), ["file:shop~1/new.ts", "file:shop~1/shared.ts"]);
        assert_eq!(s.touches["file:shop~1/shared.ts"].keys().collect::<Vec<_>>(), ["claude-3"]);
        assert!(s.pending_for("claude-1").is_empty() && !s.pending_for("claude-3").is_empty() && !s.pending_for("claude-4").is_empty());
        let left: Vec<&str> = s.conflicts.keys().map(|k| k.as_str()).filter(|k| k.starts_with("x-")).collect();
        assert_eq!(left, ["x-1-3", "x-2-4"]);
        assert!(s.open_conflict_by_key("k-1-2").is_none() && s.open_conflict_by_key("k-1-3").is_some());
    });
    // said once, not on every tick
    let v = e.version();
    e.tick();
    assert_eq!(e.version(), v);
    let again = Engine::open(&d.0).unwrap();
    assert!(again.replayed > 0);
    assert_eq!(json(&again), json(&e));
}

/// A label is found by name, not by a look at every agent there ever was, and stays what it was:
/// numbered in order of appearance, also after a rename and a restart.
#[test]
fn labels_come_from_the_names() {
    let d = Dir::new("labels");
    let e = d.engine();
    let named = |i: usize, name: &str, session: &str| match seen(i) {
        Body::AgentSeen { agent, kind, cwd, repo, worktree, branch, .. } => Body::AgentSeen { agent, kind, name: name.into(), session: session.into(), cwd, repo, worktree, branch, teammate: false },
        _ => unreachable!(),
    };
    e.commit("x", None, vec![named(3, "claude · a", "s3"), named(1, "claude · a", "s1"), named(2, "claude · b", "s2")]).unwrap();
    e.commit("x", None, vec![named(2, "claude · a", "s2"), named(4, "claude · b", "s4")]).unwrap();
    let labels = |e: &Engine| e.read(|s| (1..=4).map(|i| s.agent_label(&format!("claude-{i}"))).collect::<Vec<_>>());
    let scan = |e: &Engine| {
        let mut s = e.read(|s| s.clone());
        s.indexed = false;
        (1..=4).map(|i| s.agent_label(&format!("claude-{i}"))).collect::<Vec<_>>()
    };
    assert_eq!(labels(&e), scan(&e));
    assert_eq!(labels(&e)[3], "claude · b", "nobody else goes by that name any more");
    e.read(|s| assert_eq!(crate::view::display_labels(s).into_values().collect::<Vec<_>>(), labels_of(s)));
    assert_eq!(labels(&Engine::open(&d.0).unwrap()), labels(&e));
}

fn labels_of(s: &State) -> Vec<String> {
    s.agents.keys().map(|id| s.agent_label(id)).collect()
}

/// How long the engine takes over a log of weeks, on a copy of it:
/// `STATE_AGED=/path/to/data cargo test --release a_log_of_weeks_takes -- --ignored --nocapture`
/// (tools/lab/cases/speed makes such logs). What holds the writer lock is marked `lock`.
#[test]
#[ignore = "measures a log given in STATE_AGED"]
fn a_log_of_weeks_takes() {
    let Ok(from) = std::env::var("STATE_AGED") else { return };
    let d = Dir::new("aged");
    std::fs::copy(format!("{from}/state.db"), d.0.join("state.db")).unwrap();
    let _ = std::fs::copy(format!("{from}/state.db-wal"), d.0.join("state.db-wal"));
    let ms = |what: &str, f: &dyn Fn()| {
        let t: Vec<f64> = (0..5).map(|_| { let t = std::time::Instant::now(); f(); t.elapsed().as_secs_f64() * 1000.0 }).collect();
        eprintln!("{what:<34} first {:>8.2} ms, then {:>8.2} ms", t[0], t[1..].iter().copied().fold(f64::MAX, f64::min));
    };
    let t = std::time::Instant::now();
    let e = d.engine();
    eprintln!("start {:?}: {} events, {} sessions", t.elapsed(), e.version(), e.read(|s| s.agents.len()));
    let me = e.read(|s| s.agents.values().max_by_key(|a| a.last_seen).unwrap().id.clone());
    for round in ["as it was", "after forgetting"] {
        eprintln!("-- {round}: {:.1} MB of state", e.survey(|s| serde_json::to_vec(s).unwrap().len()) as f64 / 1e6);
        ms("lock  the state cloned", &|| drop(e.read(|s| s.clone())));
        ms("lock  a briefing", &|| drop(crate::briefing::briefing_sized(&e, &me, 16, 16_000)));
        ms("lock  a label", &|| drop(e.read(|s| s.agent_label(&me))));
        ms("lock  what waits for an agent", &|| { e.read(|s| s.pending_for(&me).len()); });
        ms("lock  a step", &|| drop(e.commit(&me, None, vec![Body::Note { from: me.clone(), to: Some(me.clone()), text: "x".into(), report: false }])));
        ms("      the dashboard", &|| drop(crate::view::snapshot(&e)));
        ms("      the queue", &|| drop(crate::attention::queue(&e)));
        ms("lock  a tick", &|| e.tick());
        ms("      a snapshot saved", &|| e.snapshot_now());
    }
}

/// Two agents that report the same problem at the same moment open one.
#[test]
fn one_problem_reported_twice_at_once_is_one() {
    let d = Dir::new("open");
    let e = d.engine();
    e.commit("x", None, vec![seen(1), seen(2)]).unwrap();
    for n in 0..40 {
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|t| {
            for i in 1..=2 {
                let (e, start) = (&e, &start);
                t.spawn(move || {
                    start.wait();
                    crate::rpc::call(e, "conflict.open", &serde_json::json!({"agent": format!("claude-{i}"), "title": "the build is red", "refs": [format!("r{n}")]})).unwrap()
                });
            }
        });
        assert_eq!(e.read(|s| s.conflicts.len()), n + 1);
    }
}

/// A problem that is still open keeps what tells whether it stands: whoever is still here goes on
/// hearing of the other's change, though its author ended long ago.
#[test]
fn an_open_problem_keeps_the_edits_it_is_about() {
    let d = Dir::new("forget-open");
    let day = 86_400_000;
    let now = now_ms();
    let at = |days: i64| TEST_NOW.with(|t| t.set(Some(now - days * day)));
    let e = d.engine();
    let wt = |i: usize| Body::WorktreeState { wt: Worktree { path: format!("/w{i}"), repo: "shop~1".into(), branch: format!("b{i}"), dirty: vec![DirtyFile { path: "a.ts".into(), status: "M".into(), add: 1, del: 0 }], updated: now_ms(), ..Default::default() } };
    // 1 commits a file, changes it again and ends without a commit; 2 changes it on its own branch
    at(10);
    let commit = serde_json::from_value(serde_json::json!({"sha": "c1", "repo": "shop~1", "worktree": "/w1", "branch": "b1", "agent": "claude-1", "author": "t", "subject": "a", "files": ["a.ts"], "ts": now_ms()})).unwrap();
    e.commit("x", None, vec![seen(1), seen(2), Body::Commit { commit }]).unwrap();
    at(9);
    e.commit("x", None, vec![touch(1, "a.ts", "write"), wt(1), touch(2, "a.ts", "write"), wt(2)]).unwrap();
    e.commit("x", None, vec![Body::AgentState { agent: "claude-1".into(), status: "ended".into() }]).unwrap();
    TEST_NOW.with(|t| t.set(None));
    e.commit("claude-2", None, vec![touch(2, "a.ts", "read")]).unwrap();
    let open = || e.read(|s| s.conflicts.values().filter(|c| c.status == "open" && c.kind == "overlap").count());
    assert_eq!(open(), 1);
    e.tick();
    e.tick();
    assert_eq!(open(), 1, "both copies still have a change");
    // and nothing is left to forget: the next start does not say so again
    assert!(!e.read(|s| s.has_past(now_ms() - 7 * day)));
}

/// One change of a file more agents work on than a step's budget: all hear of it, and nothing was cut.
#[test]
fn what_was_told_is_not_counted_as_cut() {
    let d = Dir::new("cut");
    let e = d.engine();
    e.commit("x", None, (0..=600).map(seen).collect()).unwrap();
    e.commit("x", None, (1..=600).map(|i| touch(i, "m.ts", "write")).collect()).unwrap();
    e.commit("git", None, vec![Body::ContractChanged { agent: Some("claude-0".into()), resource: "file:shop~1/m.ts".into(), worktree: Some("/w0".into()), removed: vec!["export function f(a)".into()], added: vec!["export function f(a, b)".into()], contract: Some("c".into()), exports: vec!["export function f(a, b)".into()] }]).unwrap();
    assert_eq!(e.read(|s| s.notifications.values().filter(|n| n.kind == "contract_changed").count()), 600);
    assert_eq!(e.metrics.reactions_cut.load(Relaxed), 0);
}

/// Overwrite the page of a stopped State's log that `is_it` finds (a bad block, a copy
/// that went wrong).
fn damage(d: &Dir, is_it: impl Fn(&[u8]) -> bool) {
    let file = d.0.join("state.db");
    rusqlite::Connection::open(&file).unwrap().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
    let mut all = std::fs::read(&file).unwrap();
    let page = all.chunks(4096).skip(1).position(|p| is_it(p)).unwrap() + 1;
    all[page * 4096..(page + 1) * 4096].fill(0xff);
    // (a file of its own: the threads of the State before still have the old one open)
    for f in ["state.db-wal", "state.db-shm", "state.db"] {
        let _ = std::fs::remove_file(d.0.join(f));
    }
    std::fs::write(&file, all).unwrap();
}

fn holds(page: &[u8], text: &str) -> bool {
    page.windows(text.len()).any(|w| w == text.as_bytes())
}

/// One bad page costs the events on it, not all that came after, and State says that they are missing.
#[test]
fn a_damaged_page_costs_what_was_on_it() {
    let d = Dir::new("page");
    let e = d.engine();
    let task = |n: usize| crate::rpc::call(&e, "task.create", &serde_json::json!({"title": format!("task {n}."), "detail": "x".repeat(150), "by": "human"})).unwrap();
    (0..300).for_each(|n| drop(task(n)));
    drop(e);
    damage(&d, |p| p[0] == 13 && holds(p, "task_created") && holds(p, "task 100."));
    let e = d.engine();
    let left = e.read(|s| s.tasks.values().map(|t| t.title.clone()).collect::<Vec<_>>());
    assert!(e.skipped > 0, "{} of 300 tasks are gone and State counts {} events it could not read", 300 - left.len(), e.skipped);
    assert!(left.contains(&"task 299.".into()), "every task after the bad page is gone: {} are left", left.len());
    // the damaged file is kept, a person is told, and each later start still knows what is missing
    let lost = e.skipped;
    let names = |d: &Dir| std::fs::read_dir(&d.0).unwrap().flatten().map(|f| f.file_name().into_string().unwrap()).filter(|n| n.starts_with("state.db.") && !n.ends_with("-wal") && !n.ends_with("-shm")).collect::<Vec<_>>();
    let kept = names(&d);
    assert!(kept.len() == 1 && kept[0].starts_with("state.db.damaged-"), "{kept:?}");
    let said = e.problems().join("\n");
    assert!(said.contains(&kept[0]) && said.contains(&format!("{lost} events")), "{said}");
    let state = json(&e);
    drop(e);
    let e = d.engine();
    assert_eq!((e.skipped, names(&d)), (lost, kept));
    assert!(json(&e) == state);
}

/// The last page is the one State writes to: with it gone, State still goes on, and gives no number
/// out twice.
#[test]
fn a_damaged_end_of_the_log_is_not_the_end_of_state() {
    let d = Dir::new("end");
    let e = d.engine();
    let task = |e: &Arc<Engine>, n: usize| crate::rpc::call(e, "task.create", &serde_json::json!({"title": format!("task {n}."), "detail": "x".repeat(150), "by": "human"})).unwrap()["id"].as_str().unwrap().to_string();
    let ids: Vec<String> = (0..300).map(|n| task(&e, n)).collect();
    let last = e.version();
    drop(e);
    damage(&d, |p| p[0] == 13 && holds(p, "task_created") && holds(p, "task 299."));
    // while another State has the file open, it stays where it is
    let other = rusqlite::Connection::open(d.0.join("state.db")).unwrap();
    other.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get::<_, i64>(0)).unwrap();
    let err = Engine::open(&d.0).map(|_| ()).unwrap_err().to_string();
    assert!(err.contains("another State is using it"), "{err}");
    assert!(!std::fs::read_dir(&d.0).unwrap().flatten().any(|f| f.file_name().to_string_lossy().contains("damaged")));
    drop(other);
    let e = d.engine();
    let left = e.read(|s| s.tasks.len());
    assert!(e.skipped > 0 && left > 250 && left + e.skipped >= 300, "{left} are left, {} skipped", e.skipped);
    assert_eq!(e.version(), last);
    let new = task(&e, 300);
    assert!(!ids.contains(&new) && e.version() > last);
    let lost = e.skipped;
    drop(e);
    let e = d.engine();
    assert!(e.skipped == lost && e.read(|s| s.tasks.contains_key(&new)));
}

/// Nothing of the log can be read: State does not start with an empty one as if nothing were there. It
/// says which file it is and what to do, and leaves it alone.
#[test]
fn a_log_that_is_none_is_said_and_left_alone() {
    let d = Dir::new("none");
    let none = "not a database ".repeat(400);
    std::fs::write(d.0.join("state.db"), &none).unwrap();
    let err = Engine::open(&d.0).map(|_| ()).unwrap_err().to_string();
    assert!(err.contains("state.db is damaged") && err.contains("backup"), "{err}");
    assert_eq!(std::fs::read_to_string(d.0.join("state.db")).unwrap(), none);
}

/// A file that ends too early (a copy that was cut off) costs its end.
#[test]
fn a_log_cut_off_keeps_what_is_there() {
    let d = Dir::new("cut");
    let e = d.engine();
    (0..300).for_each(|n| drop(crate::rpc::call(&e, "task.create", &serde_json::json!({"title": format!("task {n}."), "detail": "x".repeat(150), "by": "human"})).unwrap()));
    let last = e.version();
    drop(e);
    let file = d.0.join("state.db");
    rusqlite::Connection::open(&file).unwrap().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
    let all = std::fs::read(&file).unwrap();
    for f in ["state.db-wal", "state.db-shm", "state.db"] {
        let _ = std::fs::remove_file(d.0.join(f));
    }
    for pages in [1, 3, 6] {
        let d = Dir::new(&format!("cut-{pages}"));
        std::fs::write(d.0.join("state.db"), &all[..all.len() - pages * 4096]).unwrap();
        let e = Engine::open(&d.0).map_err(|e| e.to_string());
        assert_eq!(e.as_ref().err(), None, "State does not start without the last {pages} pages");
        let e = e.unwrap();
        let left = e.read(|s| s.tasks.len());
        assert!(left > 200 && e.version() <= last, "{left} of 300 tasks are left without the last {pages} pages");
        assert!(e.problems().iter().any(|p| p.contains("state.db was damaged")), "{:?}", e.problems());
    }
}

/// Nothing in the file says any more how many events there were (the last page of them is gone, and what
/// else lists them): what can be read is kept all the same.
#[test]
fn a_damaged_log_that_does_not_say_its_end_is_read_as_far_as_it_goes() {
    let d = Dir::new("no-end");
    let e = d.engine();
    (0..300).for_each(|n| drop(crate::rpc::call(&e, "task.create", &serde_json::json!({"title": format!("task {n}."), "detail": "x".repeat(150), "by": "human"})).unwrap()));
    drop(e);
    let file = d.0.join("state.db");
    rusqlite::Connection::open(&file).unwrap().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
    let mut all = std::fs::read(&file).unwrap();
    for p in all.chunks_mut(4096).skip(1).filter(|p| p[0] == 13 && holds(p, "task 299.") || p[0] == 10 && holds(p, "task_created")) {
        p.fill(0xff);
    }
    for f in ["state.db-wal", "state.db-shm", "state.db"] {
        let _ = std::fs::remove_file(d.0.join(f));
    }
    std::fs::write(&file, all).unwrap();
    let e = Engine::open(&d.0).map_err(|e| e.to_string());
    assert_eq!(e.as_ref().err(), None, "State does not start");
    let left = e.unwrap().read(|s| s.tasks.len());
    assert!(left > 250, "{left} of 300 tasks are left");
}

/// A copy of what is whole that was cut short (State was killed over it) is not taken for the log when
/// the damaged file is moved away, as State itself advises.
#[test]
fn half_a_copy_of_a_damaged_log_is_not_the_log() {
    let d = Dir::new("half");
    let e = d.engine();
    (1..=20).for_each(|n| drop(e.commit("claude-1", None, vec![seen(n)]).unwrap()));
    drop(e);
    std::fs::rename(d.0.join("state.db"), d.0.join("state.db.new")).unwrap();
    assert_eq!(d.engine().version(), 0, "a half-written copy was taken for the log");
}

/// The copy of what is whole takes the damaged file's place only once all of it is in that one file.
/// (Here somebody reads it meanwhile, so SQLite leaves part of it in its write-ahead log; a full disk
/// does the same.)
#[test]
fn a_damaged_log_stays_until_its_copy_is_whole() {
    let d = Dir::new("unfinished");
    let e = d.engine();
    let task = |n: usize| crate::rpc::call(&e, "task.create", &serde_json::json!({"title": format!("task {n}."), "detail": "x".repeat(150), "by": "human"})).unwrap();
    (0..300).for_each(|n| drop(task(n)));
    let last = e.version();
    drop(e);
    damage(&d, |p| p[0] == 13 && holds(p, "task_created") && holds(p, "task 100."));
    let new = d.0.join("state.db.new");
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let reader = std::thread::spawn(move || {
        let mut held = None;
        while stopped.try_recv().is_err() {
            if held.is_none() && new.exists() {
                let read = rusqlite::Connection::open(&new).and_then(|c| c.execute_batch("BEGIN; SELECT COUNT(*) FROM events;").map(|_| c));
                held = read.ok();
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
    });
    let e = Engine::open(&d.0).map(|e| (e.version(), e.skipped)).map_err(|e| e.to_string());
    stop.send(()).unwrap();
    reader.join().unwrap();
    // (it may be done before the reader comes; what is not whole must not be used)
    match e {
        Ok((version, skipped)) => assert!(version == last && skipped < 40, "event {version} of {last}, {skipped} skipped"),
        Err(e) => assert!(e.contains("could not be written") && !e.contains("nothing in it can be read"), "{e}"),
    }
    let e = d.engine();
    assert!(e.version() == last && e.skipped < 40, "event {} of {last}, {} skipped", e.version(), e.skipped);
}

/// A snapshot only saves time: with a damaged one, State starts from an older one or from the log.
#[test]
fn a_damaged_snapshot_does_not_keep_state_from_starting() {
    let d = Dir::new("snapshot");
    let e = d.engine();
    e.commit("claude-1", None, (0..300).map(seen).collect()).unwrap();
    e.snapshot_now();
    let whole = json(&e);
    drop(e);
    // (a page in the middle of its text)
    damage(&d, |p| holds(p, "\"last_seen\"") && holds(p, "\"first_seen\"") && !holds(p, "\"version\""));
    let e = Engine::open(&d.0).map_err(|e| e.to_string());
    assert_eq!(e.as_ref().err(), None, "State does not start");
    assert!(json(&e.unwrap()) == whole);
}

/// Raw tool calls are only telemetry: a damaged `traces.db` costs itself, not the daemon.
#[test]
fn a_damaged_trace_file_does_not_keep_state_from_starting() {
    let d = Dir::new("traces");
    d.engine().commit("claude-1", None, vec![seen(1)]).unwrap();
    // (a file of its own: the State before may still be closing the old one)
    for f in ["traces.db-wal", "traces.db-shm", "traces.db"] {
        let _ = std::fs::remove_file(d.0.join(f));
    }
    std::fs::write(d.0.join("traces.db"), "not a database ".repeat(400)).unwrap();
    let e = Engine::open(&d.0).map_err(|e| e.to_string());
    assert_eq!(e.as_ref().err(), None, "State does not start");
    let e = e.unwrap();
    assert!(e.read(|s| s.agents.contains_key("claude-1")));
    assert!(e.problems().iter().any(|p| p.contains("traces.db.damaged-")), "{:?}", e.problems());
}

/// A machine's copy of a workspace whose server came back with an older log: started again without the
/// server, the machine goes on from what it knew last, not from what was before.
#[test]
fn a_copy_that_went_back_is_the_one_a_restart_finds() {
    let d = Dir::new("copy-back");
    let e = Engine::open_edge(&d.0, "laptop").unwrap();
    let at = |version: Seq, id: &str| {
        let mut s = State::default();
        s.apply(&Event { seq: version, ts: 1, v: 1, actor: "human".into(), idem: None, cause: None, body: Body::Snoozed { id: id.into(), until: 9, by: "human".into() } });
        s
    };
    e.replace_state(at(100, "before"));
    e.snapshot_now();
    e.replace_state(at(10, "restored"));
    e.snapshot_now();
    drop(e);
    let e = Engine::open_edge(&d.0, "laptop").unwrap();
    assert_eq!(e.read(|s| (s.version, s.snoozed.keys().cloned().collect::<Vec<_>>())), (10, vec!["restored".to_string()]));
}

/// A machine's copy begins with a snapshot: what was before it is no loss, also when the file was
/// damaged and is made again.
#[test]
fn what_a_copy_never_had_is_not_missed() {
    let d = Dir::new("copy-damaged");
    let e = Engine::open_edge(&d.0, "laptop").unwrap();
    let mut s = State::default();
    s.apply(&Event { seq: 500, ts: 1, v: 1, actor: "human".into(), idem: None, cause: None, body: Body::Snoozed { id: "x".into(), until: 9, by: "human".into() } });
    e.replace_state(s);
    e.snapshot_now();
    drop(e);
    damage(&d, |p| p[0] == 13 && p[3..5] == [0, 0]);
    let e = Engine::open_edge(&d.0, "laptop").unwrap();
    assert!(e.problems().iter().any(|p| p.contains("made again from the server")), "{:?}", e.problems());
    assert_eq!((e.version(), e.skipped), (500, 0), "{:?}", e.problems());
}

/// An event is known by its number and its time: after a restore the numbers are given out again.
#[test]
fn a_place_is_of_one_log() {
    let d = Dir::new("places");
    let e = d.engine();
    e.commit("claude-1", None, vec![seen(1), seen(2)]).unwrap();
    let p = e.read(State::place).unwrap();
    let first = Place { seq: 1, ts: e.history_after(0, 1)[0].ts };
    let said = |e: &Engine| [p, first, Place { ts: p.ts - 1, ..p }, Place { seq: p.seq + 1, ..p }].map(|p| e.holds(p));
    assert_eq!(said(&e), [true, true, false, false]);
    e.snapshot_now();
    drop(e);
    let e = d.engine();
    assert_eq!((e.read(State::place), said(&e)), (Some(p), [true, true, false, false]));
}

/// Two servers on one database for a moment (a new one takes over): the older one has not read the
/// newer events, but they are in its log, and an edge that knows them is not told of another log.
/// When STATE_TEST_PG points at a database.
#[test]
fn a_postgres_server_that_is_behind_has_the_same_log() {
    let Ok(url) = std::env::var("STATE_TEST_PG") else { return };
    let cfg = StoreCfg::Postgres { url, workspace: format!("two-servers-{}", now_ms()) };
    let (a, b) = (Dir::new("behind-a"), Dir::new("behind-b"));
    let old = Engine::open_cfg(&a.0, &cfg, true).unwrap();
    old.commit("claude-1", None, vec![seen(1)]).unwrap();
    assert!(old.wait_durable(old.version(), 5_000));
    let new = Engine::open_cfg(&b.0, &cfg, true).unwrap();
    new.commit("claude-1", None, vec![seen(2)]).unwrap();
    assert!(new.wait_durable(new.version(), 5_000));
    let p = new.read(State::place).unwrap();
    assert!(p.seq > old.version());
    let other = [Place { ts: p.ts - 1, ..p }, Place { seq: p.seq + 1, ..p }].map(|p| old.holds(p));
    assert_eq!((old.holds(p), other), (true, [false, false]));
}

/// Its threads do not keep an engine: tests open hundreds of them in one process, and a Mac ran out of
/// threads at that.
#[test]
fn an_engine_that_nobody_holds_is_gone() {
    let d = Dir::new("gone");
    let e = d.engine();
    e.commit("claude-1", None, vec![seen(1)]).unwrap();
    e.snapshot_now();
    let left = Arc::downgrade(&e);
    drop(e);
    assert!(left.upgrade().is_none());
}
