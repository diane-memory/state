//! What several agents write down in words of their own is decided once: the first decision stands,
//! the others confirm it, and a word of the human that everybody had is nobody's decision.

use crate::broken_test::{team, Team};
use serde_json::{json, Value};

const HUMAN: &str = "with_tax in courier/money.py: it has last year's rates and stays as it is for reprints; new documents take gross() from the same file";

fn id(w: &str) -> String {
    crate::sessions::agent_id("claude", w)
}

fn decide(t: &Team, w: &str, title: &str, choice: &str, more: Value) -> Value {
    let mut p = json!({"agent": id(w), "title": title, "choice": choice, "rationale": "The human said so.", "topic": "money.tax"});
    p.as_object_mut().unwrap().extend(more.as_object().cloned().unwrap_or_default());
    crate::rpc::call(&t.engine, "decision.record", &p).unwrap()
}

/// Who was told what of decisions since the last look.
fn told(t: &Team) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = t.engine.read(|s| s.notifications.values().filter(|n| !n.acked && ["decision", "contradiction"].contains(&n.kind.as_str())).map(|n| (n.agent.clone(), n.text.clone())).collect());
    all.sort();
    for w in all.iter().map(|x| &x.0).collect::<std::collections::BTreeSet<_>>() {
        crate::rpc::call(&t.engine, "notify.ack", &json!({"agent": w})).unwrap();
    }
    all
}

fn human_says(t: &Team, to: Option<&str>) {
    let mut p = json!({"kind": "human", "text": HUMAN});
    if let Some(w) = to {
        p["to"] = json!(id(w));
    }
    crate::rpc::call(&t.engine, "note.send", &p).unwrap();
}

#[test]
fn a_word_of_the_human_that_everybody_had_is_no_decision() {
    let t = team("agree-human", &["ana", "ben", "cleo"]);
    human_says(&t, None);
    let title = "New documents take money.gross(); money.with_tax stays unchanged, for reprints only";
    let r = decide(&t, "ana", title, "money.gross", json!({}));
    assert_eq!((&r["id"], &r["said"]), (&Value::Null, &json!("human")), "{r}");
    let said = crate::replies::text("state_decide", &json!({}), &r).unwrap();
    assert!(said.starts_with("Nothing recorded: this is what your human said") && said.contains("separate=true"), "{said}");
    assert!(t.engine.read(|s| s.decisions.is_empty()) && told(&t).is_empty());
    // what adds to it is a decision, and is told
    let more = decide(&t, "ben", "New documents tax a line once with gross(pieces * cents, country), not with_tax", "gross(), rounded once on the line", json!({}));
    assert!(more["id"].is_string() && more["duplicate"].is_null(), "{more}");
    assert_eq!(told(&t).len(), 2);
    // somebody who came later has not heard it: it is recorded, and told to nobody else
    t.start("cleo/late");
    let r = decide(&t, "ana", title, "money.gross", json!({"topic": "money.rates"}));
    assert!(r["id"].is_string(), "{r}");
    let now = told(&t);
    assert!(now.len() == 1 && now[0].0 == id("cleo/late"), "{now:?}");
    // and it is kept when that is asked for
    let r = decide(&t, "ben", "New documents take gross() from courier/money.py", "gross", json!({"separate": true, "topic": "money.rates"}));
    assert!(r["id"].is_string() && r["duplicate"].is_null(), "{r}");
    // (in a message of one sentence, State's "Your human writes" is no part of it)
    crate::rpc::call(&t.engine, "note.send", &json!({"kind": "human", "text": "New documents take parse_total() from now on"})).unwrap();
    let r = decide(&t, "ben", "New documents use parse_total()", "", json!({"topic": "totals"}));
    assert_eq!(r["said"], json!("human"), "{r}");
    // what the human told one agent only is news to the others
    let one = team("agree-one", &["ana", "ben"]);
    human_says(&one, Some("ana"));
    assert!(decide(&one, "ana", title, "money.gross", json!({}))["id"].is_string());
    assert_eq!(told(&one).len(), 1);
}

#[test]
fn the_same_decision_in_other_words_confirms_the_first() {
    let t = team("agree-words", &["ana", "ben", "cleo"]);
    let first = decide(&t, "ana", "New documents take money.gross() for prices with tax; with_tax stays unchanged for reprints", "gross() for new documents; with_tax unchanged, reprints only", json!({}));
    assert_eq!(told(&t).len(), 2);
    for (w, title, choice) in [("ben", "New documents price with tax through money.gross(); with_tax stays unchanged, for reprints only", "money.gross"), ("cleo", "New documents compute prices with tax with money.gross(), not with_tax()", "gross()"), ("cleo", "New documents compute prices with tax with money.gross(), not with_tax()", "gross()")] {
        // (its topic has another name)
        let r = decide(&t, w, title, choice, json!({"topic": "tax"}));
        assert_eq!((&r["id"], &r["duplicate"]), (&first["id"], &json!(true)), "{title}: {r}");
        let said = crate::replies::text("state_decide", &json!({}), &r).unwrap();
        assert!(said.contains("Already decided, as d") && said.contains("New documents take money.gross() for prices"), "{said}");
    }
    assert!(told(&t).is_empty(), "nobody hears of it again");
    // for a file that the first is not about it is another decision
    let r = decide(&t, "ben", "New documents price with tax through money.gross()", "money.gross", json!({"scope": ["docs/prices.md"]}));
    assert_eq!(r["duplicate"], json!(true), "the first is for all files: {r}");
    let of_one = decide(&t, "ana", "Old documents take parse_total()", "", json!({"topic": "totals", "scope": ["a.py"]}));
    assert_eq!(decide(&t, "ben", "Old documents use parse_total()", "", json!({"topic": "totals"}))["id"], of_one["id"]);
    let r = decide(&t, "ben", "Old documents use parse_total()", "", json!({"topic": "totals", "scope": ["b.py"]}));
    assert!(r["duplicate"].is_null(), "{r}");
    let by: Vec<String> = t.engine.read(|s| s.decisions[first["id"].as_str().unwrap()].confirmed_by().map(String::from).collect());
    assert_eq!(by, [id("ben"), id("cleo")], "who, and each once");
    assert!(t.engine.read(|s| s.decisions.len() == 3 && s.decisions.values().all(|d| d.status == "active")));
}

#[test]
fn decisions_that_agree_do_not_contradict_each_other() {
    let t = team("agree-choice", &["ana", "ben", "cleo"]);
    decide(&t, "ana", "New documents price with tax through money.gross(); with_tax stays unchanged, for reprints only", "money.gross", json!({}));
    // (no price: it says less of when, so it stays a decision of its own)
    let r = decide(&t, "ben", "New documents take gross() from courier/money.py; with_tax() stays unchanged for reprints", "gross() for new documents; with_tax() only for reprints", json!({}));
    assert!(r["id"].is_string() && r["duplicate"].is_null() && r["conflicts"] == json!([]), "{r}");
    // one that says otherwise does
    let r = decide(&t, "cleo", "New documents take with_tax(); gross() stays for reprints", "with_tax() for new documents", json!({}));
    assert_eq!(r["conflicts"].as_array().unwrap().len(), 2, "{r}");
}

/// Who confirmed a decision has none of its own: when it is withdrawn, or replaced by one that does not reach it,
/// it hears so like the author. And the news of a decision that somebody made at the same moment is not told
/// to who was just answered with it.
#[test]
fn who_confirmed_a_decision_hears_when_it_is_over() {
    for replaced in [false, true] {
        let t = team(&format!("agree-over-{replaced}"), &["ana", "ben", "cleo"]);
        // (nobody works on that file)
        let scope = json!({"topic": "totals", "scope": ["a.py"]});
        let first = decide(&t, "ana", "Old documents take parse_total()", "", scope.clone());
        assert_eq!(decide(&t, "ben", "Old documents use parse_total()", "", scope.clone())["id"], first["id"]);
        assert!(told(&t).is_empty());
        let (id_of, over) = (first["id"].as_str().unwrap(), "\"Old documents take parse_total()\", which you confirmed,");
        if replaced {
            decide(&t, "ana", "Old documents take sum_of_lines()", "", json!({"topic": "totals", "scope": ["a.py"], "supersedes": id_of}));
        } else {
            crate::rpc::call(&t.engine, "decision.status", &json!({"kind": "human", "id": id_of, "status": "revoked"})).unwrap();
        }
        let now = told(&t);
        let ben: Vec<&String> = now.iter().filter(|(a, _)| *a == id("ben")).map(|(_, text)| text).collect();
        assert!(ben.len() == 1 && ben[0].contains(&format!("Decision {id_of} {over}")), "{now:?}");
        assert!(ben[0].contains(if replaced { "was replaced by" } else { "no longer holds: your human marked it revoked" }), "{now:?}");
        assert!(!now.iter().any(|(a, _)| *a == id("cleo")), "{now:?}");
        // said again it is a new decision
        assert_ne!(decide(&t, "ben", "Old documents use parse_total()", "", json!({"topic": "totals", "scope": ["a.py"], "separate": replaced}))["id"], first["id"]);
    }
    let t = team("agree-pending", &["ana", "ben"]);
    let waits = || t.engine.read(|s| s.pending_for(&id("ben")).len());
    let first = decide(&t, "ana", "New documents take parse_total()", "", json!({"topic": "totals"}));
    assert_eq!(waits(), 1);
    assert_eq!(decide(&t, "ben", "New documents use parse_total()", "", json!({"topic": "totals"}))["id"], first["id"]);
    assert_eq!(waits(), 0, "the answer said it");
}
