//! Wake: an agent's CLI is started only on a request of the human or a supervisor.
//! `verified/guarantees/waking` proves `wakes::starts` (with `reactor::is_operator` and `push::on`) against the
//! rule; these tests check the copy, check the edge's choice on random wake events against the
//! statement, and check that nothing else starts a CLI.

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
    assert_eq!(body(REACTOR, "is_operator", false), body(RATTLE, "is_operator", true), "`is_operator` differs");
    assert_eq!(body(include_str!("push.rs"), "on", false), body(RATTLE, "on", true), "`push::on` differs");
    let fields = |t: &str| t[t.find("pub struct Asked<'a> {").unwrap()..].split("\n}\n").next().unwrap().to_string();
    assert_eq!(fields(RUST), fields(RATTLE));
}

/// Whether the statement has the edge of machine `m1` start a CLI for this event, written from the
/// rule rather than the code: the request, named as asked by the human, a person ("human …") or a
/// supervisor, sent by that same one, for an agent State has working on `m1`.
fn statement(e: &Engine, ev: &Event) -> bool {
    let Body::Wake { agent, by, phase, .. } = &ev.body else { return false };
    let person = by == "human" || by.strip_prefix("human ").is_some() || by.strip_prefix("supervisor").is_some();
    let here = e.read(|s| s.agents.get(agent).map(|a| a.cwd.strip_prefix("m1:").is_some()).unwrap_or(false));
    phase == "requested" && person && ev.actor == *by && here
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
                let body = if r(6) == 0 {
                    Body::Note { from: by.clone(), to: None, text: "x".into() }
                } else {
                    Body::Wake { agent: agents[r(agents.len())].into(), by, text: "go".into(), phase: phases[r(phases.len())].into(), detail: String::new() }
                };
                Event { seq: (round * 10 + i) as Seq, ts: 0, v: 1, actor, idem: None, cause: None, body }
            })
            .collect();
        let want: Vec<String> = events.iter().filter(|ev| statement(&e, ev)).map(|ev| if let Body::Wake { agent, .. } = &ev.body { agent.clone() } else { unreachable!() }).collect();
        let got: Vec<String> = crate::edge::wakes_to_start(&e, "m1:", &events).into_iter().map(|(agent, _, _)| agent).collect();
        assert_eq!(got, want, "{events:?}");
        started += got.len();
        total += events.len();
    }
    assert!(started > 200 && started < total / 4, "{started} of {total} started");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What starts an agent's CLI is `wake::wake`, and State calls it in two places only: `agent.wake`,
/// which an agent can't call (the local daemon wants the human's key, the cloud an operator's
/// token), and the edge, for the wake-ups `wakes::starts` allows. The request an edge acts on is
/// written by `agent.wake` alone (an edge may not push one: guarantee 5).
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
    // and a wake-up in phase `requested`, which an edge would act on, is written by `agent.wake` only
    let mut written = vec![];
    for (name, text) in &sources {
        for (at, _) in text.match_indices("phase: \"requested\"") {
            let before = &text[..at];
            written.push((name.as_str(), if before.rfind("\"agent.wake\" =>") > before.rfind("\n        \"") { "agent.wake" } else { "elsewhere" }));
        }
    }
    assert_eq!(written, [("rpc.rs", "agent.wake")], "{written:?}");
    // whoever calls `agent.wake` needs the human's key locally, and an operator's token in the cloud
    assert!(crate::localauth::OPERATOR_ONLY.contains(&"agent.wake") && crate::access::OPERATOR_ONLY.contains(&"agent.wake"));
}
