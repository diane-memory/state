//! Wake: an agent's CLI is started only on a request of the human or a supervisor.
//! `verified/guarantees/waking` proves `wakes::starts` (with `reactor::is_operator` and `push::on`)
//! against the rule, and the types carry the rest: a request names an `Operator`, and so does every
//! start. These tests check the copy, the types, and the edge's choice on random events against the
//! statement.

use crate::access_test::body;
use crate::engine::Engine;
use crate::model::*;

const RATTLE: &str = include_str!("../verified/guarantees/waking/src/lib.rt");
const RUST: &str = include_str!("wakes.rs");
const REACTOR: &str = include_str!("reactor.rs");

#[test]
fn rattle_copy_is_verbatim() {
    for name in ["same", "starts"] {
        assert_eq!(body(RUST, name, false), body(RATTLE, name, true), "`{name}` differs");
    }
    // a method: its body, to its own closing brace
    let method = |t: &str, opener: &str| {
        let f = &t[t.find("pub fn check(id: &str) -> Option<Operator>").unwrap()..];
        let f = &f[f.find(opener).unwrap() + opener.len()..];
        f[..f.find("\n    }\n").unwrap()].to_string()
    };
    assert_eq!(method(RUST, " {\n"), method(RATTLE, "\n    {\n"), "`Operator::check` differs");
    assert!(RATTLE.contains("pub struct Operator(String);"));
    assert_eq!(body(REACTOR, "is_operator", false), body(RATTLE, "is_operator", true), "`is_operator` differs");
    assert_eq!(body(include_str!("push.rs"), "on", false), body(RATTLE, "on", true), "`push::on` differs");
    let fields = |t: &str| t[t.find("pub struct Asked<'a> {").unwrap()..].split("\n}\n").next().unwrap().to_string();
    assert_eq!(fields(RUST), fields(RATTLE));
}

/// Whether the statement has the edge of machine `m1` start a CLI for this event, written from the
/// rule rather than the code: a request (`wake_requested`), named as asked by the human, a person
/// ("human …") or a supervisor, sent by that same one, for an agent State has working on `m1`.
/// A `wake` in phase `requested`, as logs before 0.2.0 have it, starts nothing.
fn statement(e: &Engine, ev: &Event) -> bool {
    let Body::WakeRequested(r) = &ev.body else { return false };
    let by = r.by.as_str();
    let person = by == "human" || by.strip_prefix("human ").is_some() || by.strip_prefix("supervisor").is_some();
    let here = e.read(|s| s.agents.get(&r.agent).map(|a| a.cwd.strip_prefix("m1:").is_some()).unwrap_or(false));
    person && ev.actor == by && here
}

/// 20,000 random wake events (any phase, asked and sent by people, supervisors, agents or
/// impostors, for agents on this machine, another or none State knows), among other events: the
/// edge of `m1` starts a CLI for exactly those the statement names.
#[test]
fn an_edge_starts_a_cli_only_on_a_persons_request() {
    let dir = std::env::temp_dir().join(format!("state-wakes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let e = Engine::open(&dir).unwrap();
    for (id, cwd) in [("claude-a", "m1:/r"), ("codex-b", "m1:/r/b"), ("claude-c", "m2:/r"), ("claude-d", "/r"), ("claude-e", "m10:/r")] {
        e.commit(id, None, vec![Body::AgentSeen { agent: id.into(), kind: "claude".into(), name: id.into(), session: id.into(), cwd: cwd.into(), repo: None, worktree: None, branch: None }]).unwrap();
    }
    let mut seed: u64 = 0x3a7e_0f_0b;
    let mut r = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let who = ["human", "human Ada", "humane", "human", "supervisor", "supervisor-1", "super", "claude-a", "claude-c", "", "Human"];
    let agents = ["claude-a", "codex-b", "claude-c", "claude-d", "claude-e", "claude-new"];
    let phases = ["requested", "started", "finished", "failed", "Requested", ""];
    let (mut started, mut total) = (0, 0);
    for round in 0..2_000 {
        let events: Vec<Event> = (0..10)
            .map(|i| {
                let by = who[r(who.len())].to_string();
                // mostly sent by the one named, sometimes by someone else
                let actor = if r(3) == 0 { who[r(who.len())].to_string() } else { by.clone() };
                let agent = agents[r(agents.len())].to_string();
                // a request can only name an operator: for anyone else, the other kinds
                let body = match (r(6), crate::wakes::Operator::check(&by)) {
                    (0, _) => Body::Note { from: by.clone(), to: None, text: "x".into() },
                    (1 | 2, _) | (_, None) => Body::Wake { agent, by, text: "go".into(), phase: phases[r(phases.len())].into(), detail: String::new() },
                    (_, Some(op)) => Body::WakeRequested(crate::wakes::Request { agent, by: op, text: "go".into() }),
                };
                Event { seq: (round * 10 + i) as Seq, ts: 0, v: 1, actor, idem: None, cause: None, body }
            })
            .collect();
        let want: Vec<String> = events.iter().filter(|ev| statement(&e, ev)).map(|ev| if let Body::WakeRequested(r) = &ev.body { r.agent.clone() } else { unreachable!() }).collect();
        let got: Vec<String> = crate::edge::wakes_to_start(&e, "m1:", &events).into_iter().map(|(agent, _, _)| agent).collect();
        assert_eq!(got, want, "{events:?}");
        started += got.len();
        total += events.len();
    }
    assert!(started > 200 && started < total / 4, "{started} of {total} started");
    // and an edge can't push one: a request is the cloud's to record, from an operator's call
    let req = Body::WakeRequested(crate::wakes::Request { agent: "claude-a".into(), by: crate::wakes::Operator::check("human").unwrap(), text: "go".into() });
    assert!(!crate::edge::admitted(&e, "m1:", &mut Default::default(), &req));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The types: a request names an `Operator`, and so does every start of a CLI (`wake::wake`). An
/// `Operator` is made only by `Operator::check`, which asks `is_operator`: in State's code, and when
/// a request is read from a log, where one naming anyone else doesn't read.
#[test]
fn a_request_and_a_start_name_an_operator_by_type() {
    let wakes = include_str!("wakes.rs");
    // the field is private to `wakes.rs` (no other module can write `Operator(…)`), and there it is
    // made in `check` only
    assert!(wakes.contains("pub struct Operator(String);"));
    assert_eq!(wakes.matches("Operator(").count(), 2, "Operator is made outside `check`");
    assert!(include_str!("wake.rs").contains("pub fn wake(engine: &Arc<Engine>, agent: &str, text: &str, by: &crate::wakes::Operator)"));
    assert!(wakes.contains("    pub by: Operator,"));
    // read from a log: an operator's request reads, anyone else's doesn't
    for (by, reads) in [("human", true), ("human Ada", true), ("supervisor-2", true), ("claude-a", false), ("humane", false), ("Human", false), ("", false)] {
        let line = serde_json::json!({"seq": 1, "ts": 1, "v": 1, "actor": by, "body": {"type": "wake_requested", "agent": "claude-a", "by": by, "text": "go"}});
        assert_eq!(serde_json::from_value::<Event>(line).is_ok(), reads, "{by}");
        assert_eq!(crate::wakes::Operator::check(by).is_some(), reads, "{by}");
    }
    // a request written and read back is the same
    let ev = Event { seq: 1, ts: 1, v: 1, actor: "human".into(), idem: None, cause: None, body: Body::WakeRequested(crate::wakes::Request { agent: "claude-a".into(), by: crate::wakes::Operator::check("human").unwrap(), text: "go".into() }) };
    let back: Event = serde_json::from_str(&serde_json::to_string(&ev).unwrap()).unwrap();
    assert!(matches!(back.body, Body::WakeRequested(r) if r.by.as_str() == "human" && r.agent == "claude-a"));
}

/// `agent.wake` asks for the one who asks to be an operator, whoever calls it: a call naming anyone
/// else is refused and writes nothing; in the cloud, one that isn't writes one request.
#[test]
fn agent_wake_asks_for_an_operator() {
    let dir = std::env::temp_dir().join(format!("state-wake-call-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let e = Engine::open_cfg(&dir, &crate::store::StoreCfg::Sqlite, true).unwrap();
    e.commit("claude-a", None, vec![Body::AgentSeen { agent: "claude-a".into(), kind: "claude".into(), name: "a".into(), session: "s".into(), cwd: "m1:/r".into(), repo: None, worktree: None, branch: None }]).unwrap();
    for by in ["claude-a", "humane", "Human", "supervisr"] {
        let before = e.read(|s| s.version);
        let r = crate::rpc::call(&e, "agent.wake", &serde_json::json!({"id": "claude-a", "text": "go", "by": by}));
        assert!(r.is_err() && e.read(|s| s.version) == before, "{by}: {r:?}");
    }
    let before = e.read(|s| s.version);
    crate::rpc::call(&e, "agent.wake", &serde_json::json!({"id": "claude-a", "text": "go", "by": "human Ada"})).unwrap();
    let mut log = crate::store::Log::open_cfg(&dir, &crate::store::StoreCfg::Sqlite).unwrap();
    let new: Vec<Event> = log.events_after(before, 100).unwrap();
    assert!(matches!(&new[..], [Event { body: Body::WakeRequested(r), actor, .. }] if r.by.as_str() == "human Ada" && actor == "human Ada" && r.agent == "claude-a"), "{new:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What starts an agent's CLI is `wake::wake`, and State calls it in two places only: `agent.wake`,
/// which an agent can't call (the local daemon wants the human's key, the cloud an operator's
/// token), and the edge, for the wake-ups `wakes::starts` allows. The types already say that both
/// name an operator; this says where they are. The request an edge acts on is written by
/// `agent.wake` alone (an edge may not push one: guarantee 5).
#[test]
fn only_a_persons_request_reaches_the_code_that_starts_a_cli() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut sources: Vec<(String, String)> = std::fs::read_dir(&src).unwrap().filter_map(|f| f.ok()).map(|f| f.path()).filter(|p| p.extension().map(|x| x == "rs").unwrap_or(false) && !p.to_string_lossy().ends_with("_test.rs")).map(|p| (p.file_name().unwrap().to_string_lossy().to_string(), std::fs::read_to_string(&p).unwrap())).collect();
    sources.sort();
    assert!(sources.len() > 30);
    let mut calls = vec![];
    for (name, text) in &sources {
        for (at, _) in text.match_indices("wake::wake(") {
            let before = &text[..at];
            let place = if before.rfind("\"agent.wake\" =>") > before.rfind("\n        \"") { "agent.wake" } else if before.rfind("wakes_to_start(") > before.rfind("\n    fn ").max(before.rfind("\n    pub fn ")) { "the edge's allowed wake-ups" } else { "elsewhere" };
            calls.push((name.as_str(), place));
        }
    }
    assert_eq!(calls, [("edge.rs", "the edge's allowed wake-ups"), ("rpc.rs", "agent.wake")], "{calls:?}");
    // and a request, which an edge acts on, is written by `agent.wake` only
    let mut written = vec![];
    for (name, text) in &sources {
        for (at, _) in text.match_indices("Body::WakeRequested(crate::wakes::Request {") {
            let before = &text[..at];
            written.push((name.as_str(), if before.rfind("\"agent.wake\" =>") > before.rfind("\n        \"") { "agent.wake" } else { "elsewhere" }));
        }
    }
    assert_eq!(written, [("rpc.rs", "agent.wake")], "{written:?}");
    // whoever calls `agent.wake` needs the human's key locally, and an operator's token in the cloud
    assert!(crate::localauth::OPERATOR_ONLY.contains(&"agent.wake") && crate::access::OPERATOR_ONLY.contains(&"agent.wake"));
}
