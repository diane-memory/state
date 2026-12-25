//! What several features say of one step: a recall, a known failure, what a merge brought and a landing, side
//! by side. Each has tests of its own; here is what an agent hears when they meet.

use crate::light::tests::Team;
use crate::rpc::call;
use serde_json::{json, Value};

const TEST: &str = "tests/test_report.py::test_columns_keep_their_order";

fn id(w: &str) -> String {
    crate::sessions::agent_id("claude", w)
}

fn agent(t: &Team, w: &str, method: &str, mut p: Value) -> Value {
    (p["agent"], p["cwd"]) = (json!(id(w)), json!(t.tmp.join(w)));
    call(&t.engine, method, &p).unwrap()
}

fn human(t: &Team, method: &str, mut p: Value) -> Value {
    (p["kind"], p["cwd"]) = (json!("human"), json!(t.tmp.join("main")));
    call(&t.engine, method, &p).unwrap()
}

/// `w`'s own report, which takes `grouper` and `total` from the shop.
fn reports(t: &Team, w: &str) {
    t.put(w, "report.py", "from shop import grouper, total\n\n\ndef columns(orders):\n    return grouper(orders, 3), total(orders)\n");
    let file = json!({"tool_name": "Write", "tool_input": {"file_path": t.tmp.join(w).join("report.py")}, "tool_response": {}});
    t.hook(w, "PostToolUse", file);
    t.step(w, "git add -A && git commit -qm report");
}

/// The tests fail in the folder of `w` from here on.
fn breaks(t: &Team, w: &str) {
    t.put(w, "fail", &format!("E   AssertionError: columns 1, 0, 2\nFAILED {TEST}\n"));
    t.sh(w, "echo fail >> \"$(git rev-parse --git-common-dir)/info/exclude\"");
}

fn at(lines: &[&str], what: &str) -> usize {
    let all: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| l.contains(what)).map(|(i, _)| i).collect();
    assert_eq!(all.len(), 1, "{what:?} once in\n{}", lines.join("\n"));
    all[0]
}

/// One line for each, the most urgent first, and nothing twice: that the commit fails is the same failure as
/// the one there is a note on.
#[test]
fn a_step_with_news_of_every_kind() {
    let t = Team::new("together", &["ana", "ben", "cleo"]);
    reports(&t, "ben");
    breaks(&t, "ben");
    breaks(&t, "cleo");
    t.step("cleo", "pytest -q");
    // (ben works on the file the note is about, so that it was made is news to him, too)
    let note = agent(&t, "cleo", "memory.remember", json!({"title": "test_columns_keep_their_order fails when the cache is cold", "body": "Warm it with load_prices() first.", "anchors": ["report.py"]}));
    let note = note["id"].as_str().unwrap().to_string();
    t.lands("ana", "shop.py", &std::fs::read_to_string(t.tmp.join("ana/shop.py")).unwrap().replace("sum(items)", "sum(items, 0)"));
    human(&t, "recall.open", json!({"resource": "shop.py#grouper", "text": "it drops the last items, must not"}));
    human(&t, "note.send", json!({"text": "Nothing goes out before Monday."}));
    assert!(t.engine.read(|s| s.pending_for(&id("ben")).iter().any(|n| n.kind == "memory")), "the news of the note waits");

    // (what waits goes with the call, what the command brought with its answer)
    let said = t.both("ben", "git merge -q --no-edit main; pytest -q");
    let lines: Vec<&str> = said.lines().collect();
    let order = [
        "From your human",
        "Nothing goes out before Monday.",
        "[state] News",
        "main brought 1 commit (ana). ana changed total(); your columns() uses it. That may be why your check just failed.",
        "[state] There is a note on this failure of test_columns_keep_their_order",
    ];
    let found: Vec<usize> = order.iter().map(|w| at(&lines, w)).collect();
    assert!(found.is_sorted(), "{said}");
    let recall = at(&lines, "Your human recalled grouper in shop.py: \"it drops the last items, must not\". In your work columns in report.py uses it.");
    assert!(found[0] < recall && recall < found[2], "under the human's own words: {said}");
    assert!(lines[found[4]].contains(&note) && lines[found[4]].contains("Warm it with load_prices() first."), "{said}");
    assert!(!said.contains("noted about") && !said.contains("failed at commit"), "the note is said once, and no commit is blamed: {said}");
    assert_eq!(lines.len(), 6, "{said}");
    // all of it was heard
    assert_eq!(t.step("ben", "pytest -q"), "");
    assert!(t.engine.read(|s| s.pending_for(&id("ben")).is_empty()));
}

/// The check that `state land` runs fails: the note that speaks of the failure comes with that step.
#[test]
fn a_landing_that_fails_meets_the_note() {
    let t = Team::new("together-land", &["ana", "ben"]);
    breaks(&t, "ana");
    t.put("ana", "other.py", "x = 1\n");
    t.step("ana", "git add -A && git commit -qm other");
    t.step("ana", "pytest -q");
    agent(&t, "ana", "memory.remember", json!({"title": "test_columns_keep_their_order fails when the cache is cold", "body": "Warm it with load_prices() first."}));
    reports(&t, "ben");
    breaks(&t, "ben");
    let check = format!("cat fail; {}/pytest -q", t.tmp.join("bin").display());
    let (done, said) = t.lands_by_command("ben", Some(&check));
    assert!(done.is_err_and(|e| e.starts_with("The check fails on your branch merged with main.")));
    assert!(said.contains("There is a note on this failure of test_columns_keep_their_order") && said.contains("Warm it"), "{said}");
    assert_eq!(said.lines().count(), 1, "{said}");
}

/// What a landing merges is the work of others: that main uses recalled code by now is nothing for whoever
/// lands, and a recall of its own work it hears with that step at the latest.
#[test]
fn a_landing_and_a_recall() {
    let t = Team::new("together-recall", &["ana", "ben", "cleo"]);
    human(&t, "recall.open", json!({"resource": "shop.py#grouper", "text": "it drops the last items, must not"}));
    reports(&t, "ana");
    t.step("ana", "git merge -q --no-edit main; git push -q . HEAD:main");
    t.put("ben", "other.py", "def other():\n    return 1\n");
    t.step("ben", "git add -A && git commit -qm other");
    let (done, said) = t.lands_by_command("ben", Some("true"));
    assert!(done.unwrap().starts_with("Landed: ") && t.tmp.join("ben/report.py").exists());
    let said = said + &t.step("ben", "ls");
    assert!(!said.contains("recalled"), "{said}");

    t.put("cleo", "own.py", "from shop import total\n\n\ndef own(orders):\n    return total(orders)\n");
    t.hook("cleo", "PostToolUse", json!({"tool_name": "Write", "tool_input": {"file_path": t.tmp.join("cleo/own.py")}, "tool_response": {}}));
    t.step("cleo", "git add -A && git commit -qm own");
    human(&t, "recall.open", json!({"resource": "shop.py#total", "text": "it adds taxes twice"}));
    let said = t.hook("cleo", "PreToolUse", json!({"tool_name": "Bash", "tool_use_id": "l", "tool_input": {"command": "state land"}}));
    assert!(said.contains("Your human recalled total in shop.py") && said.contains("own in own.py uses it"), "{said}");
}

/// More than a step carries: what needs an answer now is all there and stands first, four of the rest follow, one
/// line says how many wait, and what the command itself brought comes on top.
#[test]
fn a_step_with_more_news_than_it_carries() {
    let t = Team::new("together-many", &["ana", "ben"]);
    reports(&t, "ben");
    for (n, sev) in ["warn", "warn", "info", "warn", "warn", "info", "warn"].iter().enumerate() {
        let news = crate::reactor::notify(&id("ben"), "test", sev, format!("news number {n}"), vec![], format!("test:{n}"));
        t.engine.commit("test", None, vec![news]).unwrap();
    }
    for f in ["grouper", "total"] {
        agent(&t, "ana", "recall.open", json!({"resource": format!("shop.py#{f}"), "text": "it is wrong"}));
    }
    t.lands("ana", "shop.py", &std::fs::read_to_string(t.tmp.join("ana/shop.py")).unwrap().replace("sum(items)", "sum(items, 0)"));
    // (a day later its digest is due)
    t.engine.live.lock().unwrap().digest.clear();
    let said = t.hook("ben", "PreToolUse", json!({"tool_name": "Bash", "tool_use_id": "x", "tool_input": {"command": "ls"}}));
    let marks: Vec<&str> = said.lines().skip(1).map(|l| l.split(' ').next().unwrap()).collect();
    assert_eq!(marks, ["[act]", "[act]", "[check]", "[check]", "[check]", "[check]", "…"], "{said}");
    assert!(said.ends_with("… and 1 [check], 2 [fyi] more: call state_sync"), "{said}");
    // what the next command brings is said, though the others wait on
    let said = t.both("ben", "git merge -q --no-edit main");
    assert!(said.contains("[check] main brought 1 commit (ana)") && !said.contains("news number"), "{said}");
}
