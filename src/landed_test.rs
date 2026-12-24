//! An agent that waits for the others hears when their answer or their work is there, and is not
//! kept waiting for nothing.

use crate::e2e_test::hook;
use crate::engine::Engine;
use crate::mcp::{handle_message, Ctx};
use crate::rig::git;
use crate::scan::TestScanner;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Two clones of one project, an agent in each.
struct Team {
    e: Arc<Engine>,
    ana: String,
    ben: String,
    _tmp: PathBuf,
}

fn commit(dir: &str, file: &str, text: &str, subject: &str) {
    let p = Path::new(dir).join(file);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
    assert!(git(Path::new(dir), &["add", "."]) && git(Path::new(dir), &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", subject]));
}

fn team(name: &str) -> Team {
    let tmp = std::fs::canonicalize(crate::scratch::dir(&format!("landed-{name}"))).unwrap();
    let at = |d: &str| tmp.join(d).to_string_lossy().to_string();
    std::fs::create_dir_all(at("seed")).unwrap();
    assert!(git(Path::new(&at("seed")), &["init", "-q", "-b", "main"]));
    commit(&at("seed"), "src/shop.ts", "export const shop = 1;\n", "shop");
    assert!(git(&tmp, &["clone", "-q", "--bare", "seed", "origin.git"]));
    assert!(git(&tmp, &["clone", "-q", "origin.git", "ana"]) && git(&tmp, &["clone", "-q", "origin.git", "ben"]));
    let t = Team { e: Engine::open(&tmp.join("data")).unwrap(), ana: at("ana"), ben: at("ben"), _tmp: tmp };
    hook(&t.e, "claude", "s-ana", &t.ana, json!({"hook_event_name": "SessionStart"}));
    hook(&t.e, "codex", "s-ben", &t.ben, json!({"hook_event_name": "SessionStart"}));
    t.look();
    t.ana("state_sync", json!({}));
    t
}

impl Team {
    fn look(&self) {
        let mut scan = TestScanner::new();
        for d in [&self.ana, &self.ben] {
            scan.scan(&self.e, d);
        }
    }
    fn tool(&self, kind: &str, cwd: &str, name: &str, args: Value) -> String {
        let ctx = Ctx { kind: kind.into(), cwd: cwd.into(), process: None, agent: None, operator: false, channel: false };
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
        handle_message(&msg, &ctx, &|m, p, _| crate::rpc::call(&self.e, m, &p)).unwrap()["result"]["content"][0]["text"].as_str().unwrap().to_string()
    }
    fn ana(&self, name: &str, args: Value) -> String {
        self.tool("claude", &self.ana, name, args)
    }
    fn ben(&self, name: &str, args: Value) -> String {
        self.tool("codex", &self.ben, name, args)
    }
    /// What Ana hears when she waits and `then` happens meanwhile: she was waiting, and is back soon.
    fn waits(&self, args: Value, then: impl FnOnce()) -> String {
        std::thread::scope(|sc| {
            let h = sc.spawn(|| (self.ana("state_sync", args), Instant::now()));
            std::thread::sleep(Duration::from_millis(1200));
            assert!(!h.is_finished(), "she did not wait: {}", h.join().unwrap().0);
            then();
            let at = Instant::now();
            let (text, back) = h.join().unwrap();
            assert!(back - at < Duration::from_secs(15), "{:?}: {text}", back - at);
            text
        })
    }
}

fn push(dir: &str) {
    assert!(git(Path::new(dir), &["pull", "-q", "--rebase", "origin", "main"]) && git(Path::new(dir), &["push", "-q", "origin", "HEAD:main"]));
}

#[test]
fn a_wait_ends_when_the_neighbour_has_pushed_and_not_before() {
    let t = team("push");
    let said = t.waits(json!({"wait_s": 60}), || {
        commit(&t.ben, "src/day.ts", "export const day = 6;\n", "days start at six");
        t.look();
        std::thread::sleep(Duration::from_millis(2500));
        push(&t.ben);
        t.look();
    });
    assert!(said.contains("On origin/main now") && said.contains("\"days start at six\"") && said.contains("git pull --rebase"), "{said}");
    // she waits again without having pulled: it is there, so there is nothing to wait for
    let at = Instant::now();
    assert!(t.ana("state_sync", json!({"wait_s": 60})).contains("days start at six") && at.elapsed() < Duration::from_secs(10));
    // pulled, it is no news, also when it is committed on top of her own work
    commit(&t.ana, "src/own.ts", "export const own = 1;\n", "her own");
    assert!(git(Path::new(&t.ana), &["pull", "-q", "--rebase", "origin", "main"]));
    t.look();
    assert!(t.ana("state_sync", json!({"wait_s": 1})).contains("Waited 1s: nothing came."));
}

#[test]
fn a_wait_for_a_file_is_not_ended_by_other_work() {
    let t = team("file");
    let said = t.waits(json!({"wait_s": 60, "resources": ["src/day.ts"]}), || {
        commit(&t.ben, "src/other.ts", "export const other = 1;\n", "something else");
        push(&t.ben);
        t.look();
        std::thread::sleep(Duration::from_millis(2500));
        commit(&t.ben, "src/day.ts", "export const day = 6;\n", "days start at six");
        push(&t.ben);
        t.look();
    });
    assert!(said.contains("days start at six") && !said.contains("something else"), "{said}");
    // her own change to a file is not the neighbour's work on it
    assert!(git(Path::new(&t.ana), &["pull", "-q", "--rebase", "origin", "main"]));
    commit(&t.ana, "src/shop.ts", "export const shop = 2;\n", "her own");
    commit(&t.ben, "src/other.ts", "export const other = 2;\n", "something else again");
    push(&t.ben);
    t.look();
    let said = t.ana("state_sync", json!({"wait_s": 1, "file": "src/shop.ts"}));
    assert!(said.contains("nothing came"), "{said}");
}

#[test]
fn a_wait_ends_on_an_answer_and_when_nobody_is_left() {
    let t = team("answer");
    let me = crate::sessions::agent_id("claude", "s-ana");
    let sent = t.ana("state_tell", json!({"to": "codex", "text": "Is the day helper pushed?"}));
    assert!(sent.contains("state_sync with wait_s"), "{sent}");
    let said = t.waits(json!({"wait_s": 60, "resources": ["src/day.ts"]}), || {
        t.ben("state_tell", json!({"to": me, "text": "in a minute"}));
    });
    assert!(said.contains("in a minute"), "{said}");
    let said = t.waits(json!({"wait_s": 60}), || {
        hook(&t.e, "codex", "s-ben", &t.ben, json!({"hook_event_name": "SessionEnd"}));
    });
    assert!(said.contains("nobody is left"), "{said}");
}

/// The file is being written, and the last look into the folder was before: it is not there to pull.
#[test]
fn a_file_that_is_only_written_does_not_end_the_wait() {
    let t = team("written");
    commit(&t.ben, "src/other.ts", "export const other = 1;\n", "something else");
    push(&t.ben);
    t.look();
    std::fs::write(Path::new(&t.ben).join("src/day.ts"), "export const day = 6;\n").unwrap();
    let me = crate::sessions::agent_id("claude", "s-ana");
    let file = t.e.read(|s| format!("file:{}/src/day.ts", s.agents[&me].repo.clone().unwrap()));
    assert!(crate::landed::landed(&t.e, &me, &[file.clone()], None).news.is_empty());
    commit(&t.ben, "src/day.ts", "export const day = 6;\n", "days start at six");
    push(&t.ben);
    t.look();
    assert_eq!(crate::landed::landed(&t.e, &me, &[file], None).news.len(), 1);
}

/// Worktrees of one repository: a commit is there without a push. What was on their branches before
/// is no news.
#[test]
fn in_worktrees_a_commit_is_enough() {
    let f = crate::e2e_test::fixture("landed");
    commit(&f.u, "web/src/old.ts", "export const old = 1;\n", "older work");
    let mut scan = TestScanner::new();
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    let me = crate::sessions::agent_id("claude", "s-claude");
    let first = crate::landed::landed(&f.engine, &me, &[], None);
    assert!(first.news.is_empty() && !first.seen.is_empty(), "{:?}", first.news);
    commit(&f.u, "web/src/new.ts", "export const fresh = 1;\n", "newer work");
    scan.scan(&f.engine, &f.u);
    let then = crate::landed::landed(&f.engine, &me, &[], Some(&first.seen));
    assert!(then.news.len() == 1 && then.news[0].contains("\"newer work\"") && then.news[0].contains("on u in the copy of"), "{:?}", then.news);
    assert!(crate::landed::landed(&f.engine, &me, &[], Some(&then.seen)).news.is_empty());
}

/// Asked for by name, a file that a neighbour has finished is there, however long: she would wait for
/// what she can read, or hear that nobody is left to wait for.
#[test]
fn a_file_that_is_already_there_is_told_at_once() {
    let f = crate::e2e_test::fixture("landed-before");
    commit(&f.u, "web/src/day.ts", "export const day = 6;\n", "days start at six");
    let mut scan = TestScanner::new();
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    let me = crate::sessions::agent_id("claude", "s-claude");
    let file = |rel: &str| f.engine.read(|s| format!("file:{}/{rel}", s.agents[&me].repo.clone().unwrap()));
    let there = crate::landed::landed(&f.engine, &me, &[file("web/src/day.ts")], None);
    assert!(there.news.len() == 1 && there.news[0].contains("days start at six") && there.news[0].contains("on u in the copy of"), "{:?}", there.news);
    assert!(crate::landed::landed(&f.engine, &me, &[file("web/src/other.ts")], None).news.is_empty());
    // and whether its author is still there to change it
    assert!(!there.news[0].contains("session is over"), "{:?}", there.news);
    let by = f.engine.read(|s| s.worktrees.values().find(|w| w.branch == "u").and_then(|w| w.agent.clone())).unwrap();
    f.engine.commit(&by, None, vec![crate::model::Body::AgentState { agent: by.clone(), status: "ended".into() }]).unwrap();
    let there = crate::landed::landed(&f.engine, &me, &[file("web/src/day.ts")], None);
    assert!(there.news[0].contains(", whose session is over"), "{:?}", there.news);
}
