//! What State answers about a task that it does not hold.

use crate::broken_test::team;
use serde_json::{json, Value};

fn id(w: &str) -> String {
    crate::sessions::agent_id("claude", w)
}

/// A project's own list of tasks: its ids are unknown to State, and that is no mistake.
#[test]
fn a_task_of_the_projects_own_list_is_no_error() {
    let t = team("agree-task", &["ana", "ben"]);
    let e = t.engine.clone();
    let call = |tool: &str, args: Value| {
        let e = e.clone();
        let ctx = crate::mcp::Ctx { kind: "claude".into(), cwd: t.dir("ana"), process: None, agent: Some(id("ana")), operator: false, channel: false };
        let r = crate::mcp::handle_message(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}}), &ctx, &move |m, p, _| crate::rpc::call(&e, m, &p)).unwrap();
        (r["result"]["content"][0]["text"].as_str().unwrap().to_string(), r["result"]["isError"].as_bool().unwrap())
    };
    for args in [json!({"action": "get", "id": "t06"}), json!({"action": "claim", "id": "t06"}), json!({"action": "update", "id": "t06", "status": "done", "note": "on main"})] {
        let noted = args["note"].is_string();
        let (said, error) = call("state_task", args);
        assert!(!error && said.starts_with("State holds no tasks for this repository, so t06 is probably from a list that the project keeps itself. Nothing need be recorded here"), "{said}");
        assert_eq!(said.contains("state_remember"), noted, "{said}");
    }
    assert!(call("state_task", json!({"action": "list"})).0.starts_with("State holds no tasks for this repository."));
    // where State has tasks, an unknown id is a mistake
    call("state_task", json!({"action": "create", "title": "Round the prices"}));
    let (said, error) = call("state_task", json!({"action": "get", "id": "t06"}));
    assert!(error && said.contains("no task t06"), "{said}");
}
