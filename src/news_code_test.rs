//! News of a change in code as people write it, in whole small projects: one agent works on a file, another
//! changes what it builds on, in the same folder. Who has to act hears so, and who has not does not.

use crate::e2e_test::{fixture, hook, sh, Fixture};
use serde_json::json;
use std::path::Path;

type Files<'a> = &'a [(&'a str, &'a str)];

fn put(root: &str, rel: &str, text: &str) {
    let p = Path::new(root).join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn commit(root: &str) {
    sh(Path::new(root), &["add", "-A"]);
    sh(Path::new(root), &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "project"]);
}

/// The project `files`, committed in the folder `a`, and a daemon that starts after that.
fn project(name: &str, files: Files) -> Fixture {
    let mut f = fixture(name);
    files.iter().for_each(|(rel, text)| put(&f.a, rel, text));
    commit(&f.a);
    f.engine = crate::engine::Engine::open(&Path::new(&f.a).parent().unwrap().join("data-project")).unwrap();
    for (sid, wt) in [("author", &f.a), ("user", &f.a), ("far", &f.u)] {
        hook(&f.engine, "claude", sid, wt, json!({"hook_event_name": "SessionStart"}));
    }
    f
}

/// An agent writes a file; an empty text deletes it.
fn write(f: &Fixture, sid: &str, wt: &str, rel: &str, text: &str) {
    match text {
        "" => std::fs::remove_file(Path::new(wt).join(rel)).unwrap(),
        _ => put(wt, rel, text),
    }
    let n = f.engine.read(|s| s.version);
    hook(&f.engine, "claude", sid, wt, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": format!("t{n}"), "tool_input": {"file_path": Path::new(wt).join(rel).to_string_lossy()}}));
}

/// What an agent was told to act on.
fn asked(f: &Fixture, sid: &str) -> Vec<String> {
    let id = crate::sessions::agent_id("claude", sid);
    f.engine.read(|s| s.notifications.values().filter(|n| n.agent == id && n.kind == "contract_changed" && n.severity != "info").map(|n| n.text.clone()).collect())
}

/// What the agent at work on the file `at` is told to act on after the files `change`.
fn news(name: &str, files: Files, at: &str, change: Files) -> Vec<String> {
    let f = project(name, files);
    let text = files.iter().find(|(rel, _)| *rel == at).unwrap().1;
    write(&f, "user", &f.a, at, &format!("{text}\n"));
    change.iter().for_each(|(rel, text)| write(&f, "author", &f.a, rel, text));
    asked(&f, "user")
}

/// `await f<T>(…)`: how TypeScript code calls a typed client.
#[test]
fn a_typed_call_that_is_awaited_is_a_call_of_its_route() {
    let api = |path: &str| format!("app.get('{path}', (req, res) => res.json([]));\n");
    let mut deaf = vec![];
    for (i, call) in ["axios.get<User[]>('/api/users')", "$fetch<User[]>('/api/users')", "axios.get('/api/users')"].iter().enumerate() {
        let page = format!("import axios from 'axios';\nexport async function load() {{\n  const r = await {call};\n  return r;\n}}\n");
        if news(&format!("typed-{i}"), &[("src/api.ts", &api("/api/users")), ("src/page.ts", &page)], "src/page.ts", &[("src/api.ts", &api("/api/people"))]).is_empty() {
            deaf.push(call);
        }
    }
    assert!(deaf.is_empty(), "calls State does not see: {deaf:?}");
}
