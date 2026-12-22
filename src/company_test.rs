//! An agent that works alone is asked for nothing that only others need, and hears when others come.

use crate::e2e_test::{fixture, hook};
use crate::engine::Engine;
use serde_json::{json, Value};
use std::sync::Arc;

const CAME: &str = "here too now";
const ALONE: &str = "No other agent works in this repository now";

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

/// Its briefing asks for no plan and no look for news; the tools say why; and changing an
/// API brings no reminder to tell others.
#[test]
fn who_works_alone_is_asked_for_nothing_that_only_others_need() {
    let f = fixture("alone-quiet");
    let e = Engine::open(&f._tmp.join("alone")).unwrap();
    let brief = start(&e, "one", &f.a);
    assert!(brief.contains(ALONE) && ["state_decide", "state_remember", "other repositories use too", "state_claim"].iter().all(|w| brief.contains(w)), "{brief}");
    assert!(!["state_sync", "state_intend", "in parallel"].iter().any(|w| brief.contains(w)), "{brief}");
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
    assert!(start(&e, "one", &f.a).contains(ALONE));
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
    // (as the agents name their folders, past the links that /tmp and /var are on a Mac)
    let above = std::fs::canonicalize(&f._tmp).unwrap();
    let blog = above.join("blog").to_string_lossy().to_string();
    std::fs::create_dir_all(&blog).unwrap();
    assert!(std::process::Command::new("git").args(["init", "-q", &blog]).status().unwrap().success());
    let alone = |sid: &str, cwd: &str| start(&e, sid, cwd).contains(ALONE);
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
    // from the folder above the repositories, those in them are at work there
    let above = above.to_string_lossy().to_string();
    assert!(start(&e, "above", &above).contains("Other agents work in parallel"));
    assert!(alone("two", &f.u), "whether that one has to do with this repository is not known");
    end(&e, "two", &f.u);
    end(&e, "other", &blog);
    assert!(start(&e, "above", &above).contains("No other agent works here now"));
    prompt(&e, "two", &f.u, "Rename the form");
    let look = hook(&e, "claude", "above", &above, json!({"hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_input": {"command": "ls"}}));
    assert!(look.contains(CAME), "{look}");
}

/// Whatever the other session does first, and however it was started, counts; so do its subagents.
#[test]
fn a_session_is_at_work_once_it_did_anything() {
    let f = fixture("alone-work");
    type Does = fn(&Arc<Engine>, &str);
    let claims: Does = |e, _| drop(call(e, "two", "state_claim", "claim.acquire", json!({"resources": ["db:staging"]})));
    let delegates: Does = |e, cwd| {
        let edit = json!({"hook_event_name": "PostToolUse", "tool_name": "Write", "agent_id": "sub", "agent_type": "coder", "tool_input": {"file_path": format!("{cwd}/server/new.ts")}});
        std::fs::write(format!("{cwd}/server/new.ts"), "export const n = 1;\n").unwrap();
        hook(e, "claude", "two", cwd, edit);
    };
    let reads: Does = |e, cwd| drop(step(e, "two", cwd));
    for (name, does) in [("claims", claims), ("delegates", delegates), ("reads", reads)] {
        let e = Engine::open(&f._tmp.join(name)).unwrap();
        start(&e, "one", &f.a);
        start(&e, "two", &f.u);
        prompt(&e, "two", &f.u, "/implement 5");
        std::thread::sleep(std::time::Duration::from_millis(5));
        does(&e, &f.u);
        let told = step(&e, "one", &f.a);
        assert!(told.contains("claude · u on u works here too now"), "{name}: {told}");
    }
}

#[test]
fn of_several_that_came_the_last_one_is_named() {
    let f = fixture("alone-many");
    let e = Engine::open(&f._tmp.join("alone")).unwrap();
    start(&e, "one", &f.a);
    for (sid, goal) in [("two", "Rename the form"), ("three", "Write the tests")] {
        std::thread::sleep(std::time::Duration::from_millis(5));
        prompt(&e, sid, &f.u, goal);
    }
    let told = step(&e, "one", &f.a);
    assert!(told.contains("Write the tests\\\") and 1 more work here too now"), "{told}");
}

/// Its subagents hear it too, each once: the lead may wait for them all the while.
#[test]
fn the_subagents_of_a_lone_session_hear_that_another_came() {
    let f = fixture("alone-subs");
    let e = Engine::open(&f._tmp.join("alone")).unwrap();
    start(&e, "one", &f.a);
    let sub = |event: &str| hook(&e, "claude", "one", &f.a, json!({"hook_event_name": event, "agent_id": "sub", "agent_type": "coder", "tool_name": "Read", "tool_input": {"file_path": format!("{}/server/auth.ts", f.a)}}));
    assert!(!sub("SubagentStart").contains("state_"), "nothing to say to it yet");
    prompt(&e, "two", &f.u, "Rename the form");
    assert!(sub("PostToolUse").contains(CAME) && !sub("PostToolUse").contains(CAME));
    assert!(step(&e, "one", &f.a).contains(CAME));
    // one that starts while the other waits for its human hears of it when that goes on
    let sub = |event: &str| hook(&e, "claude", "one", &f.a, json!({"hook_event_name": event, "agent_id": "sub2", "agent_type": "coder", "tool_name": "Read", "tool_input": {"file_path": format!("{}/server/auth.ts", f.a)}}));
    hook(&e, "claude", "two", &f.u, json!({"hook_event_name": "Stop"}));
    assert!(!sub("SubagentStart").contains("claude · u") && !sub("PostToolUse").contains(CAME));
    prompt(&e, "two", &f.u, "And the tests");
    assert!(sub("PostToolUse").contains(CAME) && !sub("PostToolUse").contains(CAME));
    // and one that starts while it works is told at once
    let start = hook(&e, "claude", "one", &f.a, json!({"hook_event_name": "SubagentStart", "agent_id": "sub3", "agent_type": "coder"}));
    assert!(start.contains("Other sessions at work"), "{start}");
}

/// "No other agent works here now" is said in an answer too, to agents that never had a briefing or
/// had one in company: whoever read it hears when that is over.
#[test]
fn who_is_told_so_in_an_answer_hears_it_too() {
    let f = fixture("alone-answer");
    let e = Engine::open(&f._tmp.join("alone")).unwrap();
    start(&e, "zero", &f.u);
    assert!(!start(&e, "one", &f.a).contains(ALONE));
    end(&e, "zero", &f.u);
    let sync = || call(&e, "one", "state_sync", "state.sync", json!({}));
    assert!(call(&e, "one", "state_overview", "state.overview", json!({})).contains("Nobody else is working here"));
    prompt(&e, "aside", &f.u, "Look around");
    assert!(step(&e, "one", &f.a).contains(CAME));
    end(&e, "aside", &f.u);
    assert!(sync().contains("no other agent works here now"));
    prompt(&e, "two", &f.u, "Rename the form");
    // (asking for something else in between does not use it up)
    assert!(!call(&e, "one", "state_intend", "intent.set", json!({"text": "tenants"})).contains("No other agent"));
    assert!(sync().contains(CAME) && !sync().contains(CAME));
}

/// The daemon may be replaced under it, before the other comes, after it was only opened, or once
/// it is at work. Who came later knows of the first one and hears nothing.
#[test]
fn who_works_alone_hears_of_others_after_a_restart_too() {
    let f = fixture("alone-restart");
    for (name, before) in [("comes after", 0), ("only opened", 1), ("at work", 2)] {
        let dir = f._tmp.join(name);
        let e = Engine::open(&dir).unwrap();
        start(&e, "one", &f.a);
        std::thread::sleep(std::time::Duration::from_millis(5));
        if before > 0 {
            start(&e, "two", &f.u);
        }
        if before > 1 {
            prompt(&e, "two", &f.u, "Rename the form");
        }
        drop(e);
        let e = Engine::open(&dir).unwrap();
        prompt(&e, "two", &f.u, "Rename the form, please");
        assert!(step(&e, "one", &f.a).contains(CAME), "{name}");
        assert!(!step(&e, "one", &f.a).contains(CAME) && !step(&e, "two", &f.u).contains(CAME), "{name}");
        drop(e);
        let e = Engine::open(&dir).unwrap();
        assert!(!step(&e, "one", &f.a).contains(CAME), "{name}: it knows");
    }
}

/// Files that finished sessions changed on several branches are counted; what git will not show at
/// the merge is told, and so are the problems of its own folder. Asked for, State shows all.
#[test]
fn who_starts_alone_is_told_the_problems_that_git_will_not_show() {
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
    let form = format!("{}/web/src/form.ts", f.u);
    std::fs::write(&form, "import type { LoginRequest } from '../../server/auth';\nexport const f = (r: LoginRequest) => r.org;\n").unwrap();
    hook(&e, "claude", "two", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Write", "tool_input": {"file_path": form}}));
    let auth = format!("{}/server/auth.ts", f.a);
    std::fs::write(&auth, std::fs::read_to_string(&auth).unwrap().replace("password: string", "password: string;\n  code: string")).unwrap();
    hook(&e, "claude", "one", &f.a, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_input": {"file_path": auth}}));
    call(&e, "one", "state_decide", "decision.record", json!({"title": "Sessions are cookies", "rationale": "simple", "topic": "auth", "choice": "cookie"}));
    crate::rpc::call(&e, "decision.record", &json!({"kind": "human", "by": "human", "title": "Sessions are tokens", "rationale": "mobile", "topic": "auth", "choice": "token"})).unwrap();
    let open = |kind: &str| e.read(|s| s.conflicts.values().filter(|c| c.status == "open" && c.kind == kind).count());
    assert!(open("overlap") == 1 && open("dependency") > 0 && open("contradiction") == 1, "{:?}", e.read(|s| s.conflicts.values().map(|c| (c.kind.clone(), c.title.clone())).collect::<Vec<_>>()));
    end(&e, "one", &f.a);
    end(&e, "two", &f.u);
    let merger = start(&e, "three", &root);
    assert!(merger.contains("- 1 file changed on several branches by sessions that are over (state_overview lists them)") && !merger.contains("Same file"), "{merger}");
    assert!(merger.contains("may break") && merger.contains("Decisions disagree on"), "{merger}");
    assert!(call(&e, "three", "state_overview", "state.overview", json!({})).contains("Same file changed on several branches"));
    end(&e, "three", &root);
    let here = start(&e, "four", &f.a);
    assert!(here.contains("Same file changed on several branches") && !here.contains("by sessions that are over"), "{here}");
}
