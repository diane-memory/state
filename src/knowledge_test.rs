//! Notes and decisions between several agents: whose decision stands, who hears of what, and what
//! a search answers.

use crate::engine::Engine;
use crate::sessions::agent_id;
use crate::rpc;
use serde_json::{json, Value};
use std::sync::Arc;

struct Team {
    e: Arc<Engine>,
    dir: std::path::PathBuf,
}

impl Team {
    fn new(name: &str) -> Team {
        let dir = crate::scratch::dir(&format!("knowledge-{name}"));
        // no repository, also where the temporary folder lies in one
        std::fs::write(dir.join(".git"), "").unwrap();
        Team { e: Engine::open(&dir.join("data")).unwrap(), dir }
    }

    /// An agent at work in a folder of this test, a repository or not.
    fn agent(&self, name: &str, folder: &str, git: bool) -> String {
        let d = self.dir.join(folder);
        std::fs::create_dir_all(&d).unwrap();
        if git {
            assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&d).status().unwrap().success());
        }
        crate::hooks::handle(&self.e, "claude", json!({"hook_event_name": "SessionStart", "session_id": name, "cwd": d}).to_string().as_bytes());
        agent_id("claude", name)
    }

    fn ask(&self, who: &str, method: &str, mut p: Value) -> Result<Value, String> {
        p["agent"] = json!(who);
        rpc::call(&self.e, method, &p)
    }

    fn call(&self, who: &str, method: &str, p: Value) -> Value {
        self.ask(who, method, p).unwrap()
    }

    /// What `who` is told now, and no longer waits for it.
    fn news(&self, who: &str) -> String {
        self.call(who, "state.sync", json!({}))["text"].as_str().unwrap().to_string()
    }

    fn decide(&self, who: &str, title: &str, topic: &str, choice: &str) -> String {
        self.call(who, "decision.record", json!({"title": title, "rationale": "r", "topic": topic, "choice": choice}))["id"].as_str().unwrap().to_string()
    }

    fn status(&self, d: &str) -> String {
        self.e.read(|s| s.decisions[d].status.clone())
    }
}

#[test]
fn an_agent_cannot_replace_the_humans_decision() {
    let t = Team::new("human");
    let a = t.agent("a", "shop", true);
    let d = t.call("human", "decision.record", json!({"title": "Never delete customer data without a backup"}))["id"].as_str().unwrap().to_string();
    let why = t.ask(&a, "decision.record", json!({"title": "Deleting customer data is fine", "supersedes": d})).unwrap_err();
    assert!(why.contains("only the human") && why.contains("state_tell"), "{why}");
    assert_eq!((t.status(&d).as_str(), t.e.read(|s| s.decisions.len())), ("active", 1));
    // another choice than the human's is a problem to settle with them, not theirs to replace
    let h = t.decide("human", "Use Postgres", "db", "postgres");
    t.news(&a);
    let mine = t.decide(&a, "Use SQLite", "db", "sqlite");
    let news = t.news(&a);
    assert!(news.contains(&format!("Your human decided {h} \"Use Postgres\"; your decision {mine}")) && news.contains(&format!("supersedes={mine}")) && !news.contains("Replace one"), "{news}");
    // and doing as told settles it
    let r = t.call(&a, "decision.record", json!({"title": "Use Postgres", "rationale": "as the human says", "supersedes": mine}));
    assert_eq!((&r["id"], &r["superseded"]), (&json!(h), &json!(mine)));
    assert_eq!((t.status(&h).as_str(), t.status(&mine).as_str()), ("active", "superseded"));
    assert!(t.e.read(|s| s.conflicts.values().all(|c| c.status != "open")), "the disagreement is over");
    // the human may replace their own
    t.call("human", "decision.record", json!({"title": "Use MySQL", "supersedes": h}));
    assert_eq!(t.status(&h), "superseded");
    // what an agent decided before becomes the human's when the human says it too
    let theirs = t.decide(&a, "Ship on Friday", "ship", "friday");
    let r = t.call("human", "decision.record", json!({"title": "Ship on Friday"}));
    assert!(r["id"] != json!(theirs) && t.news(&a).contains("Your human decided: \"Ship on Friday\""), "{r}");
}

#[test]
fn decisions_that_differ_in_one_letter_are_two() {
    let t = Team::new("letter");
    let (a, b) = (t.agent("a", "lab", true), t.agent("b", "lab", true));
    let x = t.decide(&a, "Use catalyst X", "catalyst", "X");
    let y = t.decide(&b, "Use catalyst Y", "catalyst", "Y");
    assert_ne!(x, y);
    // both hear which two disagree, by id, and whose is whose
    for (who, mine, other) in [(&a, &x, &y), (&b, &y, &x)] {
        let news = t.news(who);
        assert!(news.contains(&format!("Your decision {mine} ")) && news.contains(&format!("and {other} ")) && news.contains("[act]"), "{news}");
        assert!(news.contains(&format!("its title and supersedes={other}. Theirs: with their title and supersedes={mine}")), "{news}");
        // (b heard of a's before its own)
        assert!(who == &b || !news.contains("New decision"), "one decision is one line: {news}");
    }
    assert_eq!(t.e.read(|s| s.conflicts.values().filter(|c| c.kind == "contradiction" && c.status == "open").count()), 1);
    // b's stands: recording it again with the other's id closes a's, and a hears it
    let r = t.call(&b, "decision.record", json!({"title": "Use catalyst Y", "rationale": "X failed", "topic": "catalyst", "choice": "y", "supersedes": x}));
    assert_eq!((&r["id"], &r["superseded"]), (&json!(y), &json!(x)));
    assert_eq!((t.status(&x).as_str(), t.status(&y).as_str()), ("superseded", "active"));
    assert_eq!(t.e.read(|s| s.conflicts.values().filter(|c| c.status == "open").count()), 0);
    let news = t.news(&a);
    assert!(news.contains(&format!("Your decision {x} \"Use catalyst X\" was replaced by")), "{news}");
    // what replaces a decision keeps its topic: a disagreement does not end by closing the wrong one
    let z = t.decide(&a, "Use catalyst Z", "catalyst", "Z");
    let y2 = t.call(&b, "decision.record", json!({"title": "Use catalyst Y", "rationale": "again", "supersedes": y}))["id"].as_str().unwrap().to_string();
    assert!(t.e.read(|s| s.conflicts.values().any(|c| c.status == "open" && c.refs.contains(&z) && c.refs.contains(&y2))));
    let y = y2;
    // the same title for another topic is another decision; said again as it was, it is one
    assert_ne!(t.decide(&a, "Use catalyst Y", "second reactor", "Y"), y);
    let again = t.call(&a, "decision.record", json!({"title": "Use catalyst Y"}));
    assert!(again["duplicate"] == json!(true) && again.get("superseded").is_none(), "{again}");
}

#[test]
fn a_decision_reaches_those_who_work_together() {
    let t = Team::new("reach");
    let (shop, papers, notes) = (t.agent("shop", "shop", true), t.agent("p1", "papers", false), t.agent("p2", "papers/notes", false));
    let elsewhere = t.agent("q", "taxes", false);
    let d = t.call(&papers, "decision.record", json!({"title": "All chapters are in the past tense", "rationale": "house style: dialogue is exempt"}))["id"].as_str().unwrap().to_string();
    assert!(t.news(&notes).contains(&format!("past tense\" ({d}) (why: \"house style: dialogue is exempt\")")));
    assert!(!t.news(&shop).contains("past tense") && !t.news(&elsewhere).contains("past tense"));
    // a human's reaches everyone, and so does its end
    let h = t.call("human", "decision.record", json!({"title": "Stop at six"}))["id"].as_str().unwrap().to_string();
    for a in [&shop, &papers, &elsewhere] {
        assert!(t.news(a).contains("Your human decided: \"Stop at six\""));
    }
    t.call("human", "decision.status", json!({"id": h, "status": "revoked"}));
    assert!(t.news(&shop).contains(&format!("Decision {h} \"Stop at six\" no longer holds: your human marked it revoked")));
}

#[test]
fn who_works_on_an_id_hears_of_a_note_about_it() {
    let t = Team::new("anchor");
    let (x, y, z) = (t.agent("x", "lab", true), t.agent("y", "lab", true), t.agent("z", "lab", true));
    let far = t.agent("far", "other", true);
    t.call(&y, "intent.set", json!({"text": "study salt", "resources": ["param:salt"]}));
    for a in [&x, &y, &z, &far] {
        t.news(a);
    }
    let m = t.call(&x, "memory.remember", json!({"title": "Salt ruins every zinc run", "body": "seen twice", "anchors": ["param:salt"]}))["id"].as_str().unwrap().to_string();
    let news = t.news(&y);
    assert!(news.contains(&format!("noted about param:salt: \"Salt ruins every zinc run\" ({m}). state_recall {m} has the text.")) && news.contains("[fyi]"), "{news}");
    assert!(!t.news(&z).contains("Salt") && !t.news(&x).contains("Salt"));
    // a note about nothing in particular is one line for the team, when an agent next asks State
    for n in ["one", "two", "three", "four"] {
        t.call(&x, "memory.remember", json!({"title": format!("Run {n} was dry"), "body": "b"}));
    }
    let news = t.news(&z);
    assert!(news.contains("New notes by others: \"Run four was dry\"") && news.contains("and 1 more") && news.lines().count() == 1, "{news}");
    assert!(!t.news(&z).contains("Run"), "said once");
    assert!(!t.news(&x).contains("Run") && !t.news(&far).contains("Run"));
    let digest = rpc::call(&t.e, "digest", &json!({"format": "text"})).unwrap();
    assert!(digest["text"].as_str().unwrap().contains("noted \"Run four was dry"), "{digest}");
    // no hook carries it: it would be a line about someone else's work on every step
    let out = crate::hooks::handle(&t.e, "claude", json!({"hook_event_name": "PostToolUse", "session_id": "y", "cwd": t.dir.join("lab"), "tool_name": "Bash", "tool_use_id": "1", "tool_input": {"command": "true"}}).to_string().as_bytes());
    assert!(!out.contains("New notes"), "{out}");
    // what it found by itself is no news
    t.call(&y, "memory.recall", json!({"query": "dry run", "brief": true}));
    assert!(!t.news(&y).contains("Run"));
}

#[test]
fn recall_ranks_and_says_how_much_more_there_is() {
    let t = Team::new("rank");
    let a = t.agent("a", "lab", true);
    for w in ["alpha", "bravo", "carbon", "delta", "ember", "falcon", "garnet", "helium"] {
        t.call(&a, "decision.record", json!({"title": format!("Yield plan for {w} runs"), "rationale": format!("{w} series"), "topic": format!("plan.{w}"), "scope": [format!("exp:{w}")]}));
    }
    let r = t.call(&a, "memory.recall", json!({"query": "yield plan for helium runs"}));
    assert_eq!(r["decisions"][0]["title"], json!("Yield plan for helium runs"), "{r}");
    let r = t.call(&a, "memory.recall", json!({"query": "yield plan"}));
    assert_eq!((r["decisions"].as_array().unwrap().len(), &r["more"]["decisions"]), (5, &json!(3)));
    // by topic and by what it governs too
    assert_eq!(t.call(&a, "memory.recall", json!({"query": "exp:falcon"}))["decisions"][0]["title"], json!("Yield plan for falcon runs"));
    // the latest, without a query
    assert_eq!(t.call(&a, "memory.recall", json!({"query": "*"}))["decisions"].as_array().unwrap().len(), 5);
}

#[test]
fn recall_answers_an_id_and_does_not_repeat_itself() {
    let t = Team::new("again");
    let (a, b) = (t.agent("a", "lab", true), t.agent("b", "lab", true));
    let d = t.call(&a, "decision.record", json!({"title": "fail(code, message)", "rationale": "one shape for errors"}))["id"].clone();
    let m = t.call(&a, "memory.remember", json!({"title": "Errors are logged twice", "body": "Once by the router, once by the handler."}))["id"].clone();
    let by_id = t.call(&b, "memory.recall", json!({"query": d, "brief": true}));
    assert_eq!((&by_id["decisions"][0]["rationale"], &by_id["memories"]), (&json!("one shape for errors"), &json!([])));
    let find = |who: &str| t.call(who, "memory.recall", json!({"query": "errors", "brief": true}))["memories"][0].clone();
    assert_eq!(find(&b)["body"], json!("Once by the router, once by the handler."));
    let again = find(&b);
    assert_eq!((&again["id"], &again["seen"], again.get("body")), (&m, &json!(true), None), "{again}");
    // its id brings the text back; another agent, or one whose context starts anew, gets it all
    assert!(t.call(&b, "memory.recall", json!({"query": m, "brief": true}))["memories"][0].get("body").is_some());
    assert!(find(&a).get("body").is_some());
    t.agent("b", "lab", true);
    assert!(find(&b).get("body").is_some());
    // who does not ask for the short form always gets the text
    assert!(t.call(&b, "memory.recall", json!({"query": "errors"}))["memories"][0].get("body").is_some());
}

#[test]
fn a_declared_link_is_a_dependency() {
    let t = Team::new("link");
    let a = t.agent("a", "lab", true);
    t.call(&a, "edge.add", json!({"from": "docs:api", "to": "api:/login"}));
    let of = |r: &str| t.call(&a, "deps.of", json!({"resource": r}));
    assert_eq!((&of("docs:api")["depends_on"][0]["resource"], &of("api:/login")["dependents"][0]["resource"]), (&json!("api:/login"), &json!("docs:api")));
    assert!(of("docs:api")["depends_on"][0]["by"].as_str().unwrap().contains("claude"));
    t.call(&a, "edge.remove", json!({"from": "docs:api", "to": "api:/login"}));
    assert_eq!(of("docs:api")["depends_on"], json!([]));
}

#[test]
fn a_message_to_who_has_left_says_where_it_is_read() {
    let t = Team::new("left");
    let (a, b) = (t.agent("a", "lab", true), t.agent("b", "cents", true));
    assert_eq!(t.call(&a, "note.send", json!({"to": "cents", "text": "is it done?"}))["text"], json!("Sent to claude · cents. If you can only wait for its answer or its push: state_sync with wait_s=300 returns when it is there (a sleep does not)."));
    crate::hooks::handle(&t.e, "claude", json!({"hook_event_name": "SessionEnd", "session_id": "b", "cwd": t.dir.join("cents")}).to_string().as_bytes());
    let sent = t.call(&a, "note.send", json!({"to": "cents", "text": "report.py reads Order.total"}));
    assert!(sent["text"].as_str().unwrap().contains("session ended 0 min ago") && !sent["text"].as_str().unwrap().contains("wait_s") && sent["text"].as_str().unwrap().contains("state_remember"), "{sent}");
    assert!(t.e.read(|s| s.pending_for(&b).iter().any(|n| n.text.contains("Order.total"))), "it waits for the session to be resumed");
    assert!(t.ask(&a, "note.send", json!({"to": "nobody", "text": "x"})).unwrap_err().contains("Working now"));
}

#[test]
fn whoever_follows_a_decision_hears_that_it_ended() {
    let t = Team::new("ended");
    let (a, b, c, late) = (t.agent("a", "lab", true), t.agent("b", "lab", true), t.agent("c", "lab", true), t.agent("late", "lab", true));
    let x = t.decide(&a, "Use catalyst X", "catalyst", "X");
    let y = t.decide(&b, "Use catalyst Y", "catalyst", "Y");
    let both = t.news(&c);
    assert!(both.contains(&x) && both.contains(&y));
    // b's stands: c, who was told of both, hears which one is over
    t.call(&b, "decision.record", json!({"title": "Use catalyst Y", "rationale": "X failed", "supersedes": x}));
    let news = t.news(&c);
    assert!(news.contains(&format!("[fyi] Decision {x} \"Use catalyst X\" was replaced by")) && news.contains(&y), "{news}");
    // who had not heard of the one that is over hears only of the one that holds
    for who in [&b, &late] {
        let news = t.news(who);
        assert!(!news.contains("New decision by claude · lab #1") && !news.contains("was replaced"), "{news}");
    }
    // a new decision says what it takes the place of, in one line
    let z = t.call(&b, "decision.record", json!({"title": "Use catalyst Z", "rationale": "Y failed", "supersedes": y}))["id"].as_str().unwrap().to_string();
    let news = t.news(&c);
    assert!(news.contains(&format!("\"Use catalyst Z\" ({z}), in place of {y} \"Use catalyst Y\"")) && !news.contains("was replaced"), "{news}");
}

#[test]
fn a_revoked_decision_is_told_on_the_next_step() {
    let t = Team::new("revoked");
    t.agent("a", "lab", true);
    let step = |n: &str| crate::hooks::handle(&t.e, "claude", json!({"hook_event_name": "PostToolUse", "session_id": "a", "cwd": t.dir.join("lab"), "tool_name": "Bash", "tool_use_id": n, "tool_input": {"command": "true"}}).to_string().as_bytes());
    let h = t.call("human", "decision.record", json!({"title": "Stop at six"}))["id"].as_str().unwrap().to_string();
    assert!(step("1").contains("Stop at six"));
    t.call("human", "decision.status", json!({"id": h, "status": "revoked"}));
    let out = step("2");
    assert!(out.contains("no longer holds"), "a rule told a moment ago is still followed: {out}");
}

#[test]
fn what_two_projects_decide_is_no_disagreement() {
    let t = Team::new("projects");
    let (shop, blog, blog2) = (t.agent("shop", "shop", true), t.agent("blog", "blog", true), t.agent("blog2", "blog", true));
    let one = t.decide(&shop, "Use Postgres", "db", "postgres");
    t.decide(&blog, "Use SQLite", "db", "sqlite");
    assert!(t.e.read(|s| s.conflicts.is_empty()));
    assert!(!t.news(&shop).contains("[act]") && !t.news(&blog).contains("[act]"));
    t.news(&blog2);
    // nor is one project's decision there already because the other has it
    let r = t.call(&blog, "decision.record", json!({"title": "Use Postgres", "rationale": "it grew"}));
    assert!(r["id"] != json!(one) && t.news(&blog2).contains("Use Postgres"), "{r}");
    // on one and the same thing they do disagree
    for (who, how) in [(&shop, "json"), (&blog, "xml")] {
        t.call(who, "decision.record", json!({"title": format!("Orders are {how}"), "rationale": "r", "topic": "orders", "choice": how, "scope": ["api:/orders"]}));
    }
    assert!(t.news(&shop).contains("[act]"));
}

#[test]
fn what_several_say_at_once_is_recorded_once() {
    for k in 0..5 {
        let t = Team::new(&format!("once{k}"));
        let who: Vec<String> = (0..8).map(|i| t.agent(&format!("a{i}"), "lab", i == 0)).collect();
        for (method, p) in [("decision.record", json!({"title": "Use X", "rationale": "r"})), ("memory.remember", json!({"title": "X is slow", "body": "seen twice"}))] {
            std::thread::scope(|s| for w in &who { s.spawn(|| t.call(w, method, p.clone())); });
        }
        assert_eq!(t.e.read(|s| (s.decisions.len(), s.memories.len())), (1, 1));
    }
}

#[test]
fn a_long_title_is_not_cut_out_of_the_note() {
    let t = Team::new("long");
    let a = t.agent("a", "lab", true);
    let say = |ph: u32| t.call(&a, "memory.remember", json!({"title": format!("After a night shift the reactor of the second line must be flushed twice, then refilled slowly from the lower valve, and its pH must be {ph}")}));
    let (six, seven) = (say(6), say(7));
    assert!(six["id"] != seven["id"] && say(6)["id"] == six["id"], "{six} {seven}");
    let note = t.call(&a, "memory.recall", json!({"query": seven["id"]}));
    assert!(note["memories"][0]["body"].as_str().unwrap().ends_with("pH must be 7"), "{note}");
}

/// Who heard of a decision hears that it was replaced, also when the new one governs less: outside
/// that they would follow the old one for good.
#[test]
fn a_decision_replaced_by_a_narrower_one_is_over_for_all_who_heard_it() {
    let t = Team::new("narrower");
    let (a, c) = (t.agent("a", "lab", true), t.agent("c", "lab", true));
    let x = t.call(&a, "decision.record", json!({"title": "Tabs everywhere", "rationale": "r"}))["id"].as_str().unwrap().to_string();
    assert!(t.news(&c).contains(&x));
    t.call(&a, "decision.record", json!({"title": "Tabs in Go files", "rationale": "the rest is formatted", "scope": ["server/*"], "supersedes": x}));
    assert_eq!(t.status(&x), "superseded");
    let news = t.news(&c);
    assert!(news.contains(&x), "c was told of {x} and still follows it: {news}");
}
