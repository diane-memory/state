//! What the human sees and does: their freeze, their queue, their numbers.

use crate::e2e_test::{fixture, hook, sh, Fixture};
use serde_json::{json, Value};
use std::path::Path;

fn call(f: &Fixture, method: &str, p: Value) -> Value {
    crate::rpc::call(&f.engine, method, &p).unwrap()
}

fn session(f: &Fixture, sid: &str) -> String {
    f.engine.read(|s| s.agents.values().find(|a| a.session == sid).unwrap().id.clone())
}

/// Whether State refuses this tool call.
fn refused(f: &Fixture, sid: &str, cwd: &str, tool: &str, input: Value) -> bool {
    let kind = if sid == "s-codex" { "codex" } else { "claude" };
    hook(&f.engine, kind, sid, cwd, json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input})).contains("\"deny\"")
}

/// A freeze is on the file, wherever the session that edits it was started: in the main checkout while
/// it works in a worktree, or in the folder above the repository.
#[test]
fn a_frozen_file_is_frozen_in_every_copy_for_every_session() {
    let f = fixture("freeze-copies");
    let shop = std::fs::canonicalize(f._tmp.join("shop")).unwrap().to_string_lossy().to_string();
    let above = std::fs::canonicalize(&f._tmp).unwrap().to_string_lossy().to_string();
    for (sid, cwd) in [("s-main", &shop), ("s-above", &above)] {
        hook(&f.engine, "claude", sid, cwd, json!({"hook_event_name": "SessionStart"}));
    }
    call(&f, "lock.freeze", json!({"by": "human", "resources": ["server/auth.ts"], "reason": "audit"}));
    let edit = |sid: &str, cwd: &str, copy: &str| refused(&f, sid, cwd, "Edit", json!({"file_path": format!("{copy}/server/auth.ts")}));
    assert!(edit("s-main", &shop, &shop), "its own copy");
    let through: Vec<&str> = [
        ("a session of the main checkout edits a worktree", edit("s-main", &shop, &f.a)),
        ("the same after it went there (cd)", edit("s-main", &f.a, &f.a)),
        ("a shell command that goes there", refused(&f, "s-main", &shop, "Bash", json!({"command": format!("cd {} && rm server/auth.ts", f.a)}))),
        ("a session started above the repository", edit("s-above", &above, &shop)),
    ].into_iter().filter(|(_, refused)| !refused).map(|(what, _)| what).collect();
    assert!(through.is_empty(), "the frozen file was open to: {through:#?}");
}

/// The one who edited is blamed, not the one whose folder it was: State saw the call, with the file's path.
#[test]
fn an_edit_in_another_worktree_is_its_authors() {
    let f = fixture("blame");
    let shop = std::fs::canonicalize(f._tmp.join("shop")).unwrap().to_string_lossy().to_string();
    hook(&f.engine, "claude", "s-main", &shop, json!({"hook_event_name": "SessionStart"}));
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    call(&f, "lock.freeze", json!({"by": "human", "resources": ["server/auth.ts"], "reason": "audit"}));
    let step = |event: &str| hook(&f.engine, "claude", "s-main", &shop, json!({"hook_event_name": event, "tool_name": "Edit", "tool_use_id": "e1", "tool_input": {"file_path": format!("{}/server/auth.ts", f.a)}, "tool_response": {}}));
    if step("PreToolUse").contains("\"deny\"") {
        return; // (refused, as it should be: nothing to put down to anybody)
    }
    std::fs::write(Path::new(&f.a).join("server/auth.ts"), "export const x = 1;\n").unwrap();
    step("PostToolUse");
    scan.scan(&f.engine, &f.a);
    let (innocent, titles) = (session(&f, "s-claude"), |id: &str| f.engine.read(|s| s.conflicts.values().filter(|c| c.agents.iter().any(|a| a == id)).map(|c| c.title.clone()).collect::<Vec<_>>()));
    assert!(titles(&innocent).is_empty(), "claude in the worktree a did nothing, and the human reads: {:?}", titles(&innocent));
}

/// docs/architecture.md: refused are the shell commands whose writes are visible in the command: `mv`,
/// `cp`, `rm` … and git commands that rewrite files. A command on the folder is one on what is in it. (Git
/// puts back what is not committed; of a folder without such changes it changes nothing.)
#[test]
fn a_command_on_a_folder_is_one_on_the_frozen_file_in_it() {
    let f = fixture("freeze-folder");
    call(&f, "lock.freeze", json!({"by": "human", "resources": ["server/auth.ts", "web/*"], "reason": "audit"}));
    for file in ["server/auth.ts", "web/src/main.tsx"] {
        std::fs::write(Path::new(&f.u).join(file), "export const changed = 1;\n").unwrap();
    }
    crate::scan::TestScanner::new().scan(&f.engine, &f.u);
    let sh = |command: &str| refused(&f, "s-codex", &f.u, "Bash", json!({"command": command}));
    assert!(sh("rm server/auth.ts") && sh("git checkout a -- server/auth.ts") && sh("rm -rf web/src"));
    let through: Vec<&str> = [
        "rm -rf server", "mv server old", "rm -rf web", "git rm -r web", "git checkout -- web",
        "cp /tmp/auth.ts server/", "mv /tmp/auth.ts server/",
        "git checkout HEAD server/auth.ts", "git checkout -- .", "git restore .", "git reset --hard",
    ].into_iter().filter(|c| !sh(c)).collect();
    assert!(through.is_empty(), "went through with the files frozen: {through:#?}");
}

/// `state_tell` to "human" is for a question only the human can answer. Whoever then asks "what needs
/// me?" must see it, on the dashboard or through an assistant that looks for the first time.
#[test]
fn a_question_to_the_human_needs_the_human() {
    let f = fixture("ask-human");
    call(&f, "note.send", json!({"agent": session(&f, "s-codex"), "to": "human", "text": "Are totals in cents or in decimals?"}));
    let boss = |v: Value| hook(&f.engine, "claude", "s-boss", &f.a, v);
    boss(json!({"hook_event_name": "SessionStart"}));
    let asked = call(&f, "attention", json!({"kind": "human", "format": "text"}))["text"].as_str().unwrap().to_string();
    let after = boss(json!({"hook_event_name": "PostToolUse", "tool_name": "mcp__state-operator__state_attention", "tool_input": {}}));
    let next = boss(json!({"hook_event_name": "UserPromptSubmit", "prompt": "Did any of the agents ask me something today?"}));
    assert!([&asked, &after, &next].iter().any(|t| t.contains("cents or in decimals")), "asked what needs them: {asked:?}; then {after:?}; then {next:?}");
}

/// It waits as long as the question does: over the end of the session that asked, until the human
/// answers or says that it is settled, which no agent can.
#[test]
fn a_question_waits_until_the_human_answers_or_settles_it() {
    let f = fixture("ask-until");
    let (codex, claude) = (session(&f, "s-codex"), session(&f, "s-claude"));
    let ask = |text: &str| { call(&f, "note.send", json!({"agent": codex, "to": "human", "text": text})); };
    let items = || call(&f, "attention", json!({"kind": "human"}))["items"].as_array().unwrap().iter().filter(|i| i["kind"] == "Message to you").cloned().collect::<Vec<_>>();
    ask("Are totals in cents or in decimals?");
    call(&f, "note.send", json!({"agent": claude, "to": codex, "text": "In cents, I think"}));
    assert_eq!(items().len(), 1, "another agent's word is not the human's");
    call(&f, "note.send", json!({"by": "human", "from": "human", "to": codex, "text": "In cents"}));
    assert!(items().is_empty(), "answered: {:?}", items());
    ask("May I drop the old table?");
    ask("And the backup of it?");
    hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "SessionEnd"}));
    let [item] = &items()[..] else { panic!("one item for each agent: {:?}", items()) };
    assert!(item["severity"] == "warn" && item["title"].as_str().unwrap().contains("the backup") && item["detail"].as_str().unwrap().contains("drop the old table"), "{item:#}");
    let handled = item["actions"].as_array().unwrap().iter().find(|a| a["label"] == "Mark as handled").unwrap();
    let as_ = |who: &str| { let mut p = handled["params"].clone(); p["agent"] = json!(who); crate::rpc::call(&f.engine, handled["method"].as_str().unwrap(), &p) };
    assert!(as_(&claude).is_err() && items().len() == 1);
    as_("human").unwrap();
    assert!(items().is_empty(), "{:?}", items());
}

/// Agents that say what they did ask nothing: it is there to read, in one line, and does not call for the human as a
/// question does. What asks something is a question whatever it is called, and no report hides or settles one.
#[test]
fn a_report_to_the_human_is_no_question() {
    let f = fixture("reports");
    let items = || call(&f, "attention", json!({"kind": "human"}))["items"].as_array().unwrap().clone();
    let of = |kind: &str| items().into_iter().filter(|i| i["kind"] == kind).collect::<Vec<_>>();
    let tell = |sid: &str, text: &str, report: bool| call(&f, "note.send", json!({"agent": session(&f, sid), "to": "human", "text": text, "report": report}))["text"].as_str().unwrap().to_string();
    let sids: Vec<String> = (0..40).map(|n| format!("s-worker{n}")).collect();
    for (n, sid) in sids.iter().enumerate() {
        hook(&f.engine, "claude", sid, &f.a, json!({"hook_event_name": "SessionStart"}));
        tell(sid, &format!("Part {n} is done, 12 tests pass."), true);
        hook(&f.engine, "claude", sid, &f.a, json!({"hook_event_name": "SessionEnd"}));
    }
    let urgent: Vec<Value> = items().into_iter().filter(|i| i["severity"] != "info").collect();
    assert!(urgent.is_empty(), "forty reports call for the human: {} times", urgent.len());
    let [all] = &of("Reports to you")[..] else { panic!("{:#?}", items()) };
    assert!(all["title"].as_str().unwrap().starts_with("Reports to you from 40 agents in shop") && all["items"].as_array().unwrap().len() == 40, "{all:#}");
    let text = |all: bool| call(&f, "attention", json!({"kind": "human", "format": "text", "all": all}))["text"].as_str().unwrap().to_string();
    assert!(text(false).contains("Reports to you from 40 agents") && text(true).contains("Part 39 is done"), "{}", text(true));

    // a question is one, also when it is sent as a report, and more reports push none out
    let said = tell("s-codex", "Moved the prices. May I drop the old table?", true);
    assert!(said.contains("asks them something"), "{said}");
    (0..30).for_each(|n| drop(tell("s-codex", &format!("Step {n} is done."), true)));
    let [question] = &of("Message to you")[..] else { panic!("{:#?}", items()) };
    assert!(question["severity"] == "warn" && question["title"].as_str().unwrap().contains("drop the old table"), "{question:#}");
    // reading its reports does not answer it
    let codex = session(&f, "s-codex");
    let its = || of("Reports to you").iter().flat_map(|i| i["items"].as_array().unwrap().clone()).find(|i| i["agents"][0] == json!(codex));
    let read = its().unwrap()["actions"].as_array().unwrap().iter().find(|a| a["label"] == "Mark as read").unwrap().clone();
    let mut p = read["params"].clone();
    p["agent"] = json!("human");
    call(&f, read["method"].as_str().unwrap(), p);
    assert!(its().is_none() && of("Message to you").len() == 1);
    // one that does not say what it is is a question, as before
    tell("s-claude", "I need the key of the staging database", false);
    assert_eq!(of("Message to you").len(), 2);
}

/// The human's assistant is interrupted by a question at once; a report comes with the other news.
#[test]
fn a_report_waits_for_the_next_round_of_news() {
    let f = fixture("report-news");
    let (codex, boss) = (session(&f, "s-codex"), |payload: Value| hook(&f.engine, "claude", "s-boss", &f.a, payload));
    boss(json!({"hook_event_name": "SessionStart"}));
    boss(json!({"hook_event_name": "PostToolUse", "tool_name": "mcp__state-operator__state_attention", "tool_input": {}}));
    let step = || boss(json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_input": {"file_path": format!("{}/server/auth.ts", f.a)}}));
    call(&f, "note.send", json!({"agent": codex, "to": "human", "text": "The prices are moved", "report": true}));
    assert!(!step().contains("prices are moved"));
    assert!(boss(json!({"hook_event_name": "UserPromptSubmit", "prompt": "What is new?"})).contains("prices are moved"));
    call(&f, "note.send", json!({"agent": codex, "to": "human", "text": "Cents or decimals?"}));
    assert!(step().contains("Cents or decimals"));
}

/// "Only what happened is listed": six edits of one API are one piece of news to one agent, who has not
/// taken a step since and so heard nothing yet; and an agent's decision is not the human's.
#[test]
fn value_counts_what_was_told_and_once() {
    let f = fixture("value");
    let form = |body: &str| {
        std::fs::write(Path::new(&f.u).join("web/src/LoginForm.tsx"), format!("import type {{ LoginRequest }} from '../../server/auth';\nfetch('/api/auth/login', {{ body: '{body}' }});\n")).unwrap();
        hook(&f.engine, "codex", "s-codex", &f.u, json!({"hook_event_name": "PostToolUse", "tool_name": "Write", "tool_input": {"file_path": format!("{}/web/src/LoginForm.tsx", f.u)}}));
    };
    form("");
    for n in 1..=6 {
        std::fs::write(Path::new(&f.a).join("server/auth.ts"), format!("export interface LoginRequest {{\n  email: string;\n  password: string;\n  field{n}: string;\n}}\nrouter.post('/api/auth/login', h);\n")).unwrap();
        hook(&f.engine, "claude", "s-claude", &f.a, json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_input": {"file_path": format!("{}/server/auth.ts", f.a)}}));
    }
    let codex = session(&f, "s-codex");
    assert_eq!(f.engine.read(|s| s.pending_for(&codex).len()), 1, "one piece of news waits for codex");
    call(&f, "decision.record", json!({"agent": session(&f, "s-claude"), "title": "Validate with zod", "scope": ["server/auth.ts", "web/src/LoginForm.tsx"]}));
    let caught = |k: &str| call(&f, "state.value", json!({}))["caught"][k].as_u64().unwrap();
    // `state value` prints: "API changes told to the agents that use them", "acted on within 30 min",
    // "Human decisions delivered to agents"
    let before = caught("api_changes_delivered");
    form("x");
    let seen = (before, caught("api_changes_delivered"), caught("api_changes_acted_on"), caught("decisions_delivered"));
    assert!(seen == (0, 1, 0, 0), "told before codex took a step, told, acted on, decisions of the human: {seen:?}");
    // it hears of it, and adapts; and the human decides something
    form("y");
    assert_eq!((caught("api_changes_delivered"), caught("api_changes_acted_on")), (1, 1));
    call(&f, "decision.record", json!({"by": "human", "agent": "human", "title": "Totals are in cents", "scope": ["web/src/LoginForm.tsx"]}));
    form("z");
    assert_eq!(caught("decisions_delivered"), 1);
}

/// A repository whose main branch has a name State does not know, and no remote that says which it is:
/// nothing was compared, so nothing can be called safe.
#[test]
fn a_branch_without_a_known_base_is_not_called_safe() {
    let f = fixture("no-base");
    let dir = f._tmp.join("till");
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| sh(&dir, &[&["-c", "user.email=t@t", "-c", "user.name=t"], args].concat());
    let price = |n: u8| std::fs::write(dir.join("price.ts"), format!("export const price = {n};\n")).unwrap();
    price(1);
    git(&["init", "-q", "-b", "production"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "init"]);
    git(&["checkout", "-qb", "feature"]);
    price(2);
    git(&["commit", "-qam", "two"]);
    git(&["checkout", "-q", "production"]);
    price(3);
    git(&["commit", "-qam", "three"]);
    git(&["checkout", "-q", "feature"]);
    let dir = std::fs::canonicalize(&dir).unwrap().to_string_lossy().to_string();
    hook(&f.engine, "claude", "s-till", &dir, json!({"hook_event_name": "SessionStart"}));
    crate::scan::TestScanner::new().scan(&f.engine, &dir);
    let said = call(&f, "branch.report", json!({"kind": "human", "branch": "feature"}))["text"].as_str().unwrap().to_string();
    assert!(!said.contains("looks safe to merge"), "it collides with production on price.ts, yet: {said}");
}

/// What the assistant passes on, and the activity list, say why: the CLI's own words are in the log.
#[test]
fn a_wake_up_that_failed_says_why() {
    let f = fixture("wake-why");
    let codex = session(&f, "s-codex");
    crate::feed::take(&f.engine, "seat:/desk", crate::feed::Mode::All, None, true);
    // (as `wake::wake` records it: `text` is what the CLI said, `detail` how it was started)
    f.engine.commit(&codex, None, vec![crate::model::Body::Wake { agent: codex.clone(), by: "human".into(), text: "API Error: 401 invalid api key".into(), phase: "failed".into(), detail: "started a new session".into() }]).unwrap();
    let news = crate::feed::take(&f.engine, "seat:/desk", crate::feed::Mode::All, None, true).unwrap()["text"].as_str().unwrap().to_string();
    let line = news.lines().find(|l| l.contains("failed")).unwrap().to_string();
    assert!(line.contains("401"), "the human hears: {line}");
}

/// Five hours of steady work, a tool call a minute, are not 79 minutes of it.
#[test]
fn active_time_is_all_of_it() {
    let f = fixture("active");
    let (claude, now) = (session(&f, "s-claude"), crate::model::now_ms());
    for i in 0..300 {
        f.engine.trace(crate::engine::TraceRow { ts: now - (299 - i) * 60_000, agent: claude.clone(), hook: "PostToolUse".into(), tool: "Read".into(), target: format!("src/{i}.ts"), status: "ok".into(), detail: String::new(), raw_bytes: 1 });
    }
    let active = crate::view::agent_view(&f.engine, &claude)["stats"]["active_ms"].as_i64().unwrap() / 60_000;
    assert!((290..=300).contains(&active), "active {active} min of 299");
}

/// Whoever looks for the first time reads all of what was written to the human: the message may be long,
/// and the point of it at its end.
#[test]
fn a_long_question_is_read_whole() {
    let f = fixture("ask-long");
    let codex = session(&f, "s-codex");
    let read = || (call(&f, "attention", json!({"kind": "human", "format": "text"}))["text"].as_str().unwrap().to_string(), call(&f, "attention", json!({"kind": "human"}))["items"][0]["detail"].as_str().unwrap().to_string());
    let text = format!("{} So: may I drop the old table?", "The migration copies the orders in batches of a thousand. ".repeat(40));
    call(&f, "note.send", json!({"agent": codex, "to": "human", "text": text}));
    let (said, detail) = read();
    assert!(said.contains("may I drop") && detail.contains("may I drop"), "the assistant reads: {said}\nthe dashboard shows: {detail}");
}

/// An agent that reports to the human all day does not fill the state, which every edge holds and every
/// snapshot writes.
#[test]
fn what_waits_for_the_human_has_an_end() {
    let f = fixture("ask-much");
    let codex = session(&f, "s-codex");
    for i in 0..300 {
        call(&f, "note.send", json!({"agent": codex, "to": "human", "text": format!("Step {i} is done")}));
    }
    assert!(f.engine.read(|s| s.questions.len()) <= 100, "{} messages kept", f.engine.read(|s| s.questions.len()));
    let item = call(&f, "attention", json!({"kind": "human"}))["items"][0].clone();
    assert!(item["title"].as_str().unwrap().contains("Step 299"), "{item:#}");
}

/// From outside every project: a folder may be typed with its slash, and a path may go through the
/// folder that a project lies in.
#[test]
fn a_freeze_from_outside_takes_a_path_as_it_is_typed() {
    let f = fixture("freeze-typed");
    let other = f._tmp.join("blog");
    std::fs::create_dir_all(other.join("posts")).unwrap();
    std::fs::write(other.join("posts/one.ts"), "export const a = 1;\n").unwrap();
    for args in [&["init", "-q", "-b", "main"][..], &["add", "."], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "blog"]] {
        sh(&other, args);
    }
    let dir = std::fs::canonicalize(&other).unwrap().to_string_lossy().to_string();
    hook(&f.engine, "claude", "s-blog", &dir, json!({"hook_event_name": "SessionStart"}));
    for d in [&dir, &f.a] {
        call(&f, "repo.scan", json!({"cwd": d}));
    }
    let above = std::fs::canonicalize(&f._tmp).unwrap().to_string_lossy().to_string();
    let freeze = |path: &str| {
        let r = crate::rpc::call(&f.engine, "lock.freeze", &json!({"kind": "human", "cwd": above, "resources": [path], "reason": "audit"}));
        let held: Vec<String> = f.engine.read(|s| s.claims.values().map(|c| c.resource.clone()).collect());
        call(&f, "claim.release", json!({"by": "human", "all": true}));
        (r, held)
    };
    let mut wrong = vec![];
    for path in ["posts", "posts/", "posts/*", "./posts/one.ts", "blog/posts/one.ts", "blog/posts/*"] {
        let (r, held) = freeze(path);
        if !(r.is_ok() && held.iter().any(|h| h.starts_with("file:blog") && h.split_once('/').unwrap().1.starts_with("posts"))) {
            wrong.push(format!("{path}: {r:?} {held:?}"));
        }
    }
    // all of a project: by its folder, or by whoever stands in it (also when another came first)
    for (cwd, path) in [(&above, "blog/*"), (&above, "blog"), (&dir, "*")] {
        let r = crate::rpc::call(&f.engine, "lock.freeze", &json!({"kind": "human", "cwd": cwd, "resources": [path], "reason": "audit"}));
        let edit = |sid: &str, file: String| refused(&f, sid, Path::new(&file).parent().unwrap().to_str().unwrap(), "Edit", json!({"file_path": file}));
        if !edit("s-blog", format!("{dir}/posts/one.ts")) || edit("s-claude", format!("{}/server/auth.ts", f.a)) {
            wrong.push(format!("{path} from {cwd}: {r:?} {:?}", f.engine.read(|s| s.claims.values().map(|c| c.resource.clone()).collect::<Vec<_>>())));
        }
        call(&f, "claim.release", json!({"by": "human", "all": true}));
    }
    // a folder is all that is in it, however it is written, and is let go by the same words
    let id = format!("file:{}/posts", f.engine.git_info(&dir).unwrap().repo);
    for path in ["posts", "posts/", "blog/posts", id.as_str()] {
        let r = call(&f, "lock.freeze", json!({"kind": "human", "cwd": above, "resources": [path], "reason": "audit"}));
        let edit = || refused(&f, "s-blog", &dir, "Edit", json!({"file_path": format!("{dir}/posts/one.ts")}));
        let held = edit();
        call(&f, "claim.release", json!({"kind": "human", "cwd": above, "others": true, "reason": "done", "resources": [path]}));
        if !held || edit() {
            wrong.push(format!("{path}, frozen: {held}, then let go: {}; {r}", !edit()));
        }
        call(&f, "claim.release", json!({"by": "human", "all": true}));
    }
    let nowhere = crate::rpc::call(&f.engine, "lock.freeze", &json!({"kind": "human", "resources": [format!("{above}/notes.txt")], "reason": "audit"}));
    assert!(nowhere.as_ref().is_err_and(|e| e.contains("nothing was frozen")), "{nowhere:?}");
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The human's own words are not what the CLI said (an edge of 0.4.0 has them in `text`).
#[test]
fn a_wake_up_that_was_never_tried_quotes_nobody() {
    for detail in ["claude · shop is working right now — send it a message instead", "it is already being woken", "don't know how to start a cursor agent", "its folder /x no longer exists"] {
        assert_eq!(crate::wake::why(detail, "please commit"), detail);
    }
}
