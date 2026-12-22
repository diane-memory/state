//! Whoever takes up a task hears of the work an earlier holder committed for it and never pushed,
//! and can take it over with the command that is told.

use crate::broken_test::team;
use serde_json::{json, Value};

fn run(dir: &str, command: &str) {
    let out = std::process::Command::new("sh").args(["-c", command]).current_dir(dir).envs([("GIT_COMMITTER_NAME", "t"), ("GIT_COMMITTER_EMAIL", "t@t")]).output().unwrap();
    assert!(out.status.success(), "{command}: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn work_that_never_arrived_is_named_to_who_takes_the_task() {
    let t = team("stranded", &["ana", "ben", "kim"]);
    let call = |w: &str, method: &str, mut p: Value| {
        (p["kind"], p["cwd"]) = (json!("claude"), json!(t.dir(w)));
        crate::rpc::call(&t.engine, method, &p).unwrap()
    };
    let work = |w: &str, method: &str, id: &str| call(w, method, json!({"id": id}))["work"].as_array().map(|a| a.iter().map(|l| l.as_str().unwrap().to_string()).collect::<Vec<_>>()).unwrap_or_default();
    let id = call("ben", "task.create", json!({"title": "Paged lists"}))["id"].as_str().unwrap().to_string();

    // Ana does it, main moves on, and she gives the task back: her copy is as main is again
    call("ana", "task.claim", json!({"id": id}));
    t.commit("ana", "Paged lists, first try");
    let sha = t.commit("ana", "Lists are paged \"now\"");
    t.git("ana", &["push", "-q", "origin", "main:main"]);
    t.git("ana", &["reset", "-q", "--hard", "HEAD~2"]);
    t.git("ana", &["push", "-q", "-f", "origin", "main:main"]);
    assert!(work("ana", "task.get", &id).is_empty(), "her own work is no news to her");
    call("ana", "task.update", json!({"id": id, "status": "open", "note": "does not land as it is"}));
    t.look("ana");

    // (nothing points at it any more, not even a branch)
    // whoever takes it hears what there is and where, also when somebody else had it in between
    assert!(!work("kim", "task.claim", &id).is_empty());
    call("kim", "task.update", json!({"id": id, "status": "open", "note": "no time"}));
    let told = work("ben", "task.claim", &id);
    assert!(told.len() == 1 && told[0].contains("not on origin/main") && told[0].contains(&sha[..9]) && told[0].contains(&t.dir("ana")) && told[0].contains("\"Lists are paged 'now'\" (1 file)") && !told[0].contains("not committed"), "{told:?}");
    let shown = crate::replies::text("state_task", &json!({"action": "get", "id": id}), &call("ben", "task.get", json!({"id": id}))).unwrap();
    assert!(shown.contains(&told[0]), "{shown}");

    // the command brings it, and then nothing is left to tell, to anybody
    run(&t.dir("ben"), told[0].split('`').nth(1).unwrap());
    assert_eq!(t.git("ben", &["log", "-1", "--format=%s"]), "Lists are paged \"now\"");
    assert!(work("ben", "task.get", &id).is_empty());
    t.git("ben", &["push", "-q", "origin", "main"]);
    assert!(!work("kim", "task.get", &id).is_empty(), "kim's copy does not know yet");
    t.git("kim", &["fetch", "-q"]);
    assert!(work("kim", "task.get", &id).is_empty());
}

/// A commit made before the task, or after its last word on it, is other work.
#[test]
fn other_work_of_an_earlier_holder_is_not_the_tasks() {
    let t = team("stranded-other", &["ana", "ben"]);
    let call = |w: &str, method: &str, mut p: Value| {
        (p["kind"], p["cwd"]) = (json!("claude"), json!(t.dir(w)));
        crate::rpc::call(&t.engine, method, &p).unwrap()
    };
    t.commit("ana", "before");
    let created = crate::model::now_ms();
    let id = call("ben", "task.create", json!({"title": "x"}))["id"].as_str().unwrap().to_string();
    let old = t.engine.read(|s| s.commits.iter().find(|c| c.subject == "before").unwrap().ts);
    assert!(old <= created);
    call("ana", "task.claim", json!({"id": id}));
    call("ana", "task.update", json!({"id": id, "status": "open", "note": "not for me"}));
    // (git keeps whole seconds, so a commit of the same second may be told)
    if created / 1_000 > old / 1_000 + 1 {
        assert!(call("ben", "task.claim", json!({"id": id}))["work"].is_null());
    }
}

/// A session that was killed left no note and no commit: its files are named all the same.
#[test]
fn files_that_a_killed_session_did_not_commit_are_named() {
    let t = team("stranded-files", &["ana", "ben"]);
    let call = |w: &str, method: &str, mut p: Value| {
        (p["kind"], p["cwd"]) = (json!("claude"), json!(t.dir(w)));
        crate::rpc::call(&t.engine, method, &p).unwrap()
    };
    let id = call("ben", "task.create", json!({"title": "x"}))["id"].as_str().unwrap().to_string();
    call("ana", "task.claim", json!({"id": id}));
    let file = format!("{}/page.js", t.dir("ana"));
    std::fs::write(&file, "export const page = 1;\n").unwrap();
    t.hook("ana", "PostToolUse", json!({"tool_name": "Write", "tool_use_id": "1", "tool_input": {"file_path": file, "content": ""}, "tool_response": {}}));
    t.look("ana");
    t.hook("ana", "SessionEnd", json!({"reason": "exit"}));
    let work = call("ben", "task.claim", json!({"id": id}))["work"].clone();
    let said = work[0].as_str().unwrap_or_default();
    assert!(work.as_array().is_some_and(|a| a.len() == 1) && said.contains("not committed: page.js") && said.contains(&t.dir("ana")) && !said.contains("cherry-pick"), "{work}");
}
