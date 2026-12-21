//! Notes and decisions between several agents: whose decision stands, who hears of what, and what
//! a search answers.

use crate::engine::Engine;
use crate::hooks::agent_id;
use crate::rpc;
use serde_json::{json, Value};
use std::sync::Arc;

struct Team {
    e: Arc<Engine>,
    dir: std::path::PathBuf,
}

impl Drop for Team {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Team {
    fn new(name: &str) -> Team {
        let dir = std::env::temp_dir().join(format!("state-knowledge-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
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
    }
    assert_eq!(t.e.read(|s| s.conflicts.values().filter(|c| c.kind == "contradiction" && c.status == "open").count()), 1);
    // b's stands: recording it again with the other's id closes a's, and a hears it
    let r = t.call(&b, "decision.record", json!({"title": "Use catalyst Y", "rationale": "X failed", "topic": "catalyst", "choice": "y", "supersedes": x}));
    assert_eq!((&r["id"], &r["superseded"]), (&json!(y), &json!(x)));
    assert_eq!((t.status(&x).as_str(), t.status(&y).as_str()), ("superseded", "active"));
    assert_eq!(t.e.read(|s| s.conflicts.values().filter(|c| c.status == "open").count()), 0);
    let news = t.news(&a);
    assert!(news.contains(&format!("Your decision {x} \"Use catalyst X\" was replaced by")), "{news}");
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
    let d = t.call(&papers, "decision.record", json!({"title": "All chapters are in the past tense"}))["id"].as_str().unwrap().to_string();
    assert!(t.news(&notes).contains(&format!("past tense\" ({d})")));
    assert!(!t.news(&shop).contains("past tense") && !t.news(&elsewhere).contains("past tense"));
    // a human's reaches everyone, and so does its end
    let h = t.call("human", "decision.record", json!({"title": "Stop at six"}))["id"].as_str().unwrap().to_string();
    for a in [&shop, &papers, &elsewhere] {
        assert!(t.news(a).contains("Your human decided: \"Stop at six\""));
    }
    t.call("human", "decision.status", json!({"id": h, "status": "revoked"}));
    assert!(t.news(&shop).contains(&format!("Decision {h} \"Stop at six\" no longer holds: your human marked it revoked")));
}
