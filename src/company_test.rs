//! An agent that works alone is asked for nothing that only others need, and hears when others come.

use crate::e2e_test::{fixture, hook};
use crate::engine::Engine;
use serde_json::{json, Value};
use std::sync::Arc;

const CAME: &str = "here too now";

fn start(e: &Arc<Engine>, sid: &str, cwd: &str) -> String {
    hook(e, "claude", sid, cwd, json!({"hook_event_name": "SessionStart"}))
}

fn prompt(e: &Arc<Engine>, sid: &str, cwd: &str, text: &str) -> String {
    hook(e, "claude", sid, cwd, json!({"hook_event_name": "UserPromptSubmit", "prompt": text}))
}

fn step(e: &Arc<Engine>, sid: &str, cwd: &str) -> String {
    hook(e, "claude", sid, cwd, json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_input": {"file_path": format!("{cwd}/server/auth.ts")}}))
}

fn end(e: &Arc<Engine>, sid: &str, cwd: &str) {
    hook(e, "claude", sid, cwd, json!({"hook_event_name": "SessionEnd"}));
}

fn call(e: &Arc<Engine>, sid: &str, tool: &str, method: &str, mut p: Value) -> String {
    p["agent"] = json!(crate::sessions::agent_id("claude", sid));
    let v = crate::rpc::call(e, method, &p).unwrap();
    crate::replies::text(tool, &p, &v).unwrap()
}

/// Its briefing asks for no plan, no lock and no look for news; the tools say why; and changing an
/// API brings no reminder to tell others.
#[test]
fn who_works_alone_is_asked_for_nothing_that_only_others_need() {
    let f = fixture("alone-quiet");
    let e = Engine::open(&f._tmp.join("alone")).unwrap();
    let brief = start(&e, "one", &f.a);
    assert!(brief.contains("No other agent works here now") && brief.contains("state_decide") && brief.contains("state_remember"), "{brief}");
    assert!(!["state_sync", "state_intend", "state_claim", "in parallel"].iter().any(|w| brief.contains(w)), "{brief}");
    prompt(&e, "one", &f.a, "Add tenants to login");
    assert!(call(&e, "one", "state_sync", "state.sync", json!({})).starts_with("No new changes affecting you: no other agent"));
    assert!(call(&e, "one", "state_intend", "intent.set", json!({"text": "tenants"})).contains("No other agent works here now"));
    let file = format!("{}/server/auth.ts", f.a);
    std::fs::write(&file, std::fs::read_to_string(&file).unwrap().replace("email", "mail")).unwrap();
    hook(&e, "claude", "one", &f.a, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_input": {"file_path": file}}));
    hook(&e, "claude", "one", &f.a, json!({"hook_event_name": "Stop"}));
    assert!(e.read(|s| !s.contract_changes.is_empty() && s.notifications.is_empty()), "{:?}", e.read(|s| s.notifications.values().map(|n| n.text.clone()).collect::<Vec<_>>()));
}

/// Another session is told of at the next step after it was given work, once, with what that asks of
/// the first one; the one that came hears of the first at its start.
#[test]
fn who_works_alone_hears_once_that_another_came() {
    let f = fixture("alone-came");
    let e = Engine::open(&f._tmp.join("alone")).unwrap();
    start(&e, "one", &f.a);
    prompt(&e, "one", &f.a, "Add tenants to login");
    assert!(start(&e, "two", &f.u).contains("Other agents work in parallel"));
    assert!(!step(&e, "one", &f.a).contains(CAME), "a window that was only opened is not at work");
    prompt(&e, "two", &f.u, "Rename the form");
    let told = step(&e, "one", &f.a);
    assert!(told.contains("claude · u on u (\\\"Rename the form\\\") works here too now") && told.contains("state_intend") && told.contains("state_claim"), "{told}");
    assert!(!step(&e, "one", &f.a).contains(CAME) && !step(&e, "two", &f.u).contains(CAME));
    // alone again after a compaction, and then not
    end(&e, "two", &f.u);
    assert!(start(&e, "one", &f.a).contains("No other agent works here now"));
    start(&e, "three", &f.u);
    prompt(&e, "three", &f.u, "Write the tests");
    // (a briefing that says it all takes the place of the line)
    assert!(start(&e, "one", &f.a).contains("Other agents work in parallel"));
    assert!(!step(&e, "one", &f.a).contains(CAME));
}

/// Its own subagents, the sessions of another repository and those that are over are no company; one
/// that waits for its human is.
#[test]
fn company_is_who_works_in_the_same_repository() {
    let f = fixture("alone-who");
    let e = Engine::open(&f._tmp.join("alone")).unwrap();
    let blog = f._tmp.join("blog").to_string_lossy().to_string();
    std::fs::create_dir_all(&blog).unwrap();
    assert!(std::process::Command::new("git").args(["init", "-q", &blog]).status().unwrap().success());
    let alone = |sid: &str, cwd: &str| start(&e, sid, cwd).contains("No other agent works here now");
    assert!(alone("one", &f.a));
    prompt(&e, "one", &f.a, "Add tenants to login");
    hook(&e, "claude", "one", &f.a, json!({"hook_event_name": "SubagentStart", "agent_id": "sub", "agent_type": "Explore"}));
    assert!(alone("one", &f.a), "its own subagent");
    assert!(alone("other", &blog), "another repository");
    prompt(&e, "other", &blog, "Write a post");
    assert!(!step(&e, "one", &f.a).contains(CAME) && alone("one", &f.a));
    hook(&e, "claude", "one", &f.a, json!({"hook_event_name": "Stop"}));
    assert!(!alone("two", &f.u), "one that waits for its human may go on at any time");
    end(&e, "one", &f.a);
    assert!(alone("two", &f.u));
}

/// The daemon may be replaced under it.
#[test]
fn who_works_alone_hears_of_others_after_a_restart_too() {
    let f = fixture("alone-restart");
    let dir = f._tmp.join("alone");
    let e = Engine::open(&dir).unwrap();
    start(&e, "one", &f.a);
    prompt(&e, "one", &f.a, "Add tenants to login");
    drop(e);
    let e = Engine::open(&dir).unwrap();
    prompt(&e, "two", &f.u, "Rename the form");
    assert!(step(&e, "one", &f.a).contains(CAME));
}

/// Problems between sessions that are over are counted, those of its own folder are told; asked for
/// the picture, State shows all.
#[test]
fn who_starts_alone_is_shown_the_problems_of_its_own_folder() {
    let f = fixture("alone-problems");
    let e = Engine::open(&f._tmp.join("alone")).unwrap();
    let root = f._tmp.join("shop").to_string_lossy().to_string();
    for (sid, cwd, field) in [("one", &f.a, "tenant"), ("two", &f.u, "org")] {
        start(&e, sid, cwd);
        prompt(&e, sid, cwd, "Change the login");
        let file = format!("{cwd}/server/auth.ts");
        std::fs::write(&file, std::fs::read_to_string(&file).unwrap().replace("email", field)).unwrap();
        hook(&e, "claude", sid, cwd, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_input": {"file_path": file}}));
    }
    let open = e.read(|s| s.conflicts.values().filter(|c| c.status == "open").count());
    assert!(open > 0);
    end(&e, "one", &f.a);
    end(&e, "two", &f.u);
    let elsewhere = start(&e, "three", &root);
    assert!(elsewhere.contains(&format!("{open} between sessions that are over (state_overview lists them)")) && !elsewhere.contains("auth.ts"), "{elsewhere}");
    assert!(call(&e, "three", "state_overview", "state.overview", json!({})).contains("auth.ts"));
    end(&e, "three", &root);
    let here = start(&e, "four", &f.a);
    assert!(here.contains("Open conflicts") && here.contains("auth.ts") && !here.contains("between sessions that are over"), "{here}");
}
