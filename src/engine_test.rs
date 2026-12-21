//! The engine under trouble and under weight: a step is recorded whole or not at all.

use crate::engine::{Engine, BREAK};
use crate::model::*;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

pub(crate) struct Dir(pub PathBuf);

impl Dir {
    pub(crate) fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("state-engine-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn engine(&self) -> Arc<Engine> {
        Engine::open(&self.0).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn seen(i: usize) -> Body {
    let w = format!("/w{i}");
    Body::AgentSeen { agent: format!("claude-{i}"), kind: "claude".into(), name: format!("claude · w{i}"), session: format!("s{i}"), cwd: w.clone(), repo: Some("shop~1".into()), worktree: Some(w), branch: Some(format!("b{i}")) }
}

fn touch(i: usize, file: &str, action: &str) -> Body {
    Body::Touched { agent: format!("claude-{i}"), resource: format!("file:shop~1/{file}"), action: action.into(), worktree: Some(format!("/w{i}")), file: None, via: "hook".into() }
}

fn json(e: &Engine) -> serde_json::Value {
    e.read(|s| serde_json::to_value(s).unwrap())
}

/// The log can be out of reach for a moment (another program holds the file, the disk is full).
/// The caller hears it, nothing of the step stays, and the same step sent again is a first try.
#[test]
fn a_step_that_could_not_be_written_can_be_sent_again() {
    let d = Dir::new("append");
    let e = d.engine();
    e.commit("claude-1", None, vec![seen(1)]).unwrap();
    let before = json(&e);
    let other = rusqlite::Connection::open(d.0.join("state.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(e.commit("claude-2", Some("step-1".into()), vec![seen(2)]).is_err());
    assert_eq!(json(&e), before);
    assert_eq!(e.metrics.failed_steps.load(Relaxed), 1);
    other.execute_batch("ROLLBACK").unwrap();
    let again = e.commit("claude-2", Some("step-1".into()), vec![seen(2)]).unwrap();
    assert!(!again.duplicate && again.events.len() == 1);
    assert!(e.read(|s| s.agents.contains_key("claude-2")));
    assert!(e.commit("claude-2", Some("step-1".into()), vec![seen(2)]).unwrap().duplicate);
}

/// A bug halfway through a step leaves the state as the log has it, and the next step is fine.
#[test]
fn a_bug_inside_a_step_leaves_nothing_of_it() {
    let d = Dir::new("apply");
    let e = d.engine();
    e.commit("claude-1", None, vec![seen(1)]).unwrap();
    let before = json(&e);
    BREAK.with(|b| b.set(Some("apply")));
    let r = e.commit("claude-2", Some("step-1".into()), vec![seen(2), touch(2, "a.ts", "write")]);
    BREAK.with(|b| b.set(None));
    assert!(r.is_err());
    assert_eq!(json(&e), before);
    assert_eq!(e.commit("claude-2", Some("step-1".into()), vec![seen(2)]).unwrap().events[0].seq, 2);
}

/// A bug in the reactor costs the news about an event, never the event.
#[test]
fn a_bug_in_the_reactor_does_not_lose_the_event() {
    let d = Dir::new("react");
    let e = d.engine();
    e.commit("claude-1", None, vec![seen(1), seen(2), touch(1, "a.ts", "write")]).unwrap();
    BREAK.with(|b| b.set(Some("react")));
    let r = e.commit("claude-2", None, vec![touch(2, "a.ts", "write")]);
    BREAK.with(|b| b.set(None));
    assert_eq!(r.unwrap().events.len(), 1);
    assert!(e.read(|s| s.touches["file:shop~1/a.ts"].contains_key("claude-2")));
    assert_eq!(e.metrics.failed_reactions.load(Relaxed), 1);
}
