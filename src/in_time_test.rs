//! News that asks something of an agent reaches it while it can still act on it: that a file is busy
//! holds back nothing that is wrong with it, a commit brings what is held about its files, and a
//! message to everyone waits two minutes at the most.

use crate::model::{now_ms, TEST_NOW};
use crate::overlap_test::{neighbours, Shop};
use serde_json::json;
use std::path::Path;

const BUSY: &str = "also changed src/app.js";
const BROKEN: &str = "changed the public API of src/list.js";
const UNMATCHED: &str = "src/app.js still does not match the new API of src/list.js";

/// The session writes the whole file with its tool; what State says to that.
fn write(s: &Shop, sid: &str, folder: &str, file: &str, text: &str) -> String {
    let path = Path::new(&s.dir(folder)).join(file);
    let input = json!({"file_path": path.to_string_lossy()});
    let before = s.hook(sid, folder, "PreToolUse", json!({"tool_name": "Write", "tool_input": input}));
    std::fs::write(&path, text).unwrap();
    before + &s.hook(sid, folder, "PostToolUse", json!({"tool_name": "Write", "tool_input": input, "tool_response": {}}))
}

/// What a session hears before a command runs.
fn before(s: &Shop, sid: &str, folder: &str, cmd: &str) -> String {
    s.hook(sid, folder, "PreToolUse", json!({"tool_name": "Bash", "tool_input": {"command": cmd}}))
}

/// The same `s` seconds from now.
fn later<T>(s: i64, what: impl FnOnce() -> T) -> T {
    TEST_NOW.with(|t| t.set(Some(now_ms() + s * 1000)));
    let out = what();
    TEST_NOW.with(|t| t.set(None));
    out
}

/// An [fyi] for a session about a file.
fn note(s: &Shop, sid: &str, text: &str, file: &str) {
    let repo = s.engine.read(|st| st.worktrees.values().next().unwrap().repo.clone());
    let n = crate::reactor::notify(&crate::sessions::agent_id("codex", sid), "test", "info", text.into(), vec![crate::index::file_res(&repo, file)], String::new());
    s.engine.commit("test", None, vec![n]).unwrap();
}

fn tells_everyone(s: &Shop, sid: &str, text: &str) {
    crate::rpc::call(&s.engine, "note.send", &json!({"agent": crate::sessions::agent_id("codex", sid), "text": text})).unwrap();
}

/// `ben` (w2) changes app.js, which uses `list`, and has heard that `cleo` changes app.js too.
fn busy(name: &str) -> Shop {
    let s = neighbours(&format!("in-time-{name}"));
    s.start("cleo", "shop");
    s.sh("cleo", "shop", "git checkout -q -b w3");
    s.scan("shop");
    s.edit("ben", "w2", "src/app.js", "// ben");
    s.edit("cleo", "shop", "src/app.js", "// cleo");
    let said = s.edit("ben", "w2", "src/app.js", "// ben again");
    assert!(said.contains(BUSY), "{said}");
    s
}

#[test]
fn a_busy_file_does_not_hide_that_what_it_uses_has_changed() {
    let s = busy("gone");
    write(&s, "ana", "w1", "src/list.js", "export const items = [];\n");
    let said = s.edit("ben", "w2", "src/app.js", "// next");
    assert!(said.contains("[check]") && said.contains(BROKEN) && said.contains("removed `export const list`"), "{said}");
    // that change once
    let more = s.edit("ben", "w2", "src/app.js", "// and on");
    assert!(!more.contains(BROKEN), "{more}");
    // and the next one, though it has the same author and the same file
    write(&s, "ana", "w1", "src/list.js", "export const list = 1;\nexport const items = [];\n");
    s.edit("ben", "w2", "src/app.js", "// it is back");
    write(&s, "ana", "w1", "src/list.js", "export const items = [];\n");
    let said = s.edit("ben", "w2", "src/app.js", "// and gone");
    assert!(said.contains(BROKEN), "{said}");
}

/// An agent that has just heard of a change is at it, and may take the old and the new for a while: it is
/// told that its file does not match when it had the time, and never once the file does.
#[test]
fn a_busy_file_that_still_does_not_match_says_so_in_time() {
    for adapted in [false, true] {
        let s = busy(&format!("unmatched-{adapted}"));
        write(&s, "ana", "w1", "src/list.js", "export const items = [];\n");
        assert!(s.edit("ben", "w2", "src/app.js", "// heard").contains(BROKEN));
        s.scan("w2");
        assert!(s.pending("ben").join(" ").contains(UNMATCHED), "{:?}", s.pending("ben"));
        let said = s.edit("ben", "w2", "src/app.js", "// at it");
        assert!(!said.contains(UNMATCHED), "{said}");
        if adapted {
            write(&s, "ben", "w2", "src/app.js", "import { items } from './list.js';\nitems.push(1);\n");
        }
        let said = later(130, || s.edit("ben", "w2", "src/app.js", "// the next thing"));
        assert_eq!(said.contains(UNMATCHED), !adapted, "{said}");
        assert_eq!(s.pending("ben").join(" ").contains(UNMATCHED), false, "{:?}", s.pending("ben"));
    }
}

/// The last step before it ends: `ben` has a test of `list`, knows that others are on list.js, and
/// touches neither file any more.
#[test]
fn a_commit_brings_what_is_broken_in_it() {
    let s = busy("commit");
    write(&s, "ana", "w1", "src/list.js", "export const items = [];\n");
    // (and somebody else has something unfinished in the folder, which is said there too)
    s.start("dan", "w2");
    write(&s, "dan", "w2", "src/dan.js", "export const dan = 1;\n");
    note(&s, "ben", "the file is busy", "src/app.js");
    assert!(!before(&s, "ben", "w2", "ls").contains(BROKEN), "a step on nothing waits");
    let said = before(&s, "ben", "w2", "git status --short; git add src/app.js && git commit -qm app");
    assert!(said.contains(BROKEN) && said.contains("Uncommitted in this folder and not yours: src/dan.js"), "{said}");
    assert!(!said.contains("the file is busy") && s.pending("ben").iter().any(|t| t == "the file is busy"), "an [fyi] stays: {said}");
}

/// `state land` is the last step of many, and brings what waits as a commit does.
#[test]
fn landing_brings_what_is_broken_in_it() {
    for cmd in ["state land", "cd . && timeout 300 /opt/state/bin/state land --push 2>&1 | tail -20"] {
        let s = busy("land");
        write(&s, "ana", "w1", "src/list.js", "export const items = [];\n");
        tells_everyone(&s, "ana", "the port is 4000");
        assert!(!before(&s, "ben", "w2", "git log --grep 'state land'").contains(BROKEN));
        let said = before(&s, "ben", "w2", cmd);
        assert!(said.contains(BROKEN) && said.contains("4000"), "{cmd}: {said}");
    }
}

/// Grok Build shows its model nothing before a command runs: it hears with the answer.
#[test]
fn a_commit_that_cannot_say_it_before_says_it_after() {
    let s = busy("after");
    let grok = |event: &str, tool: &str, input: serde_json::Value| {
        let body = json!({"hook_event_name": event, "conversation_id": "gil", "cwd": s.dir("w2"), "tool_name": tool, "tool_input": input});
        crate::hooks::handle(&s.engine, "grok", body.to_string().as_bytes())
    };
    grok("sessionStart", "", json!({}));
    let file = json!({"file_path": format!("{}/src/app.js", s.dir("w2"))});
    std::fs::write(Path::new(&s.dir("w2")).join("src/app.js"), "import { list } from './list.js';\nlist.push(3);\n").unwrap();
    grok("postToolUse", "Edit", file);
    write(&s, "ana", "w1", "src/list.js", "export const items = [];\n");
    let commit = json!({"command": "git commit -qam app"});
    let (first, then) = (grok("preToolUse", "Shell", commit.clone()), grok("postToolUse", "Shell", commit));
    assert!(!first.contains(BROKEN) && then.contains(BROKEN), "{first} {then}");
}

/// The tests and the commit are often one command, and what is said with that comes after it: a run of
/// the project's code before it is a step on all that the agent changed.
#[test]
fn whoever_tries_its_work_hears_what_is_broken_in_it() {
    let s = busy("tries");
    write(&s, "ana", "w1", "src/list.js", "export const items = [];\n");
    let said = before(&s, "ben", "w2", "npm test");
    assert!(said.contains(BROKEN), "{said}");
    assert!(!before(&s, "ben", "w2", "npm test").contains(BROKEN), "once");
}

/// That others change a file too is news at the commit for who never heard of any of them.
#[test]
fn a_commit_says_that_others_are_on_its_files_to_who_does_not_know() {
    for knows in [false, true] {
        let s = neighbours(&format!("in-time-others-{knows}"));
        s.edit("ben", "w2", "src/app.js", "// ben");
        s.edit("ben", "w2", "src/list.js", "// ben");
        if knows {
            s.edit("ana", "w1", "src/list.js", "// ana");
            assert!(s.edit("ben", "w2", "src/list.js", "// ben again").contains("also changed src/list.js"));
        }
        s.edit("ana", "w1", "src/app.js", "// ana");
        // (so long after its last edit of the file that no step is on it)
        let said = later(60, || before(&s, "ben", "w2", "git commit -qam both"));
        assert_eq!(said.contains(BUSY), !knows, "{said}");
    }
}

#[test]
fn a_message_to_everyone_waits_two_minutes_at_the_most() {
    let s = neighbours("in-time-everyone");
    tells_everyone(&s, "ana", "the port is 4000");
    assert!(!before(&s, "ben", "w2", "ls").contains("4000"), "it does not interrupt");
    later(90, || tells_everyone(&s, "ana", "and the host is local"));
    assert!(!later(100, || before(&s, "ben", "w2", "ls")).contains("4000"));
    // they come together
    let said = later(125, || before(&s, "ben", "w2", "ls"));
    assert!(said.contains("4000") && said.contains("the host is local"), "{said}");
    // more of them than a step brings lines, and all at once
    for n in 0..7 {
        later(200, || tells_everyone(&s, "ana", &format!("message <{n}>")));
    }
    let said = later(330, || before(&s, "ben", "w2", "ls"));
    assert!((0..7).all(|n| said.contains(&format!("message <{n}>"))), "{said}");
}

#[test]
fn a_message_to_everyone_goes_with_a_commit() {
    let s = neighbours("in-time-everyone-commit");
    s.edit("ben", "w2", "src/app.js", "// ben");
    tells_everyone(&s, "ana", "the port is 4000");
    let said = before(&s, "ben", "w2", "git commit -qam app");
    assert!(said.contains("4000"), "{said}");
}

/// Who changed the API puts it back: what was asked of the file is asked no more.
#[test]
fn a_change_that_was_taken_back_asks_nothing_of_a_file() {
    let s = busy("back");
    let was = std::fs::read_to_string(Path::new(&s.dir("w1")).join("src/list.js")).unwrap();
    write(&s, "ana", "w1", "src/list.js", "export const items = [];\n");
    assert!(s.edit("ben", "w2", "src/app.js", "// heard").contains(BROKEN));
    s.scan("w2");
    assert!(s.pending("ben").join(" ").contains(UNMATCHED), "{:?}", s.pending("ben"));
    write(&s, "ana", "w1", "src/list.js", &was);
    assert!(s.pending("ben").join(" ").contains("was taken back"), "{:?}", s.pending("ben"));
    let said = later(130, || s.edit("ben", "w2", "src/app.js", "// the next thing"));
    assert!(!said.contains(UNMATCHED) && !s.pending("ben").join(" ").contains(UNMATCHED), "{said}");
}

/// The file is changed so that its text no longer shows whether it matches: it is not said to miss what
/// it missed before.
#[test]
fn what_state_cannot_tell_any_more_is_not_said() {
    let s = neighbours("in-time-unknown");
    for w in ["w1", "w2"] {
        std::fs::write(Path::new(&s.dir(w)).join("src/list.js"), "export function add(a) {}\n").unwrap();
        s.sh(if w == "w1" { "ana" } else { "ben" }, w, "git commit -qam add");
        s.scan(w);
    }
    write(&s, "ben", "w2", "src/app.js", "import { add } from './list.js';\nadd(1);\n");
    write(&s, "ana", "w1", "src/list.js", "export function add(a, b) {}\n");
    assert!(s.edit("ben", "w2", "src/app.js", "// heard").contains(BROKEN));
    s.edit("ben", "w2", "src/app.js", "// at it");
    assert!(s.pending("ben").join(" ").contains(UNMATCHED), "{:?}", s.pending("ben"));
    write(&s, "ben", "w2", "src/app.js", "import { add } from './list.js';\n[[1, 2]].forEach(pair => add(...pair));\n");
    let said = later(130, || s.edit("ben", "w2", "src/app.js", "// the next thing"));
    assert!(!said.contains(UNMATCHED), "{said}");
}

/// Who knows that others are on its files learns at the commit all the same what else asks something:
/// that its lines were taken out, or that the branch no longer merges.
#[test]
fn a_commit_brings_what_is_more_than_that_others_are_there() {
    let s = busy("more");
    let repo = s.engine.read(|st| st.worktrees.values().next().unwrap().repo.clone());
    let n = |kind: &str, text: &str| crate::reactor::notify(&crate::sessions::agent_id("codex", "ben"), kind, "warn", text.into(), vec![crate::index::file_res(&repo, "src/app.js")], format!("{kind}:1"));
    s.engine.commit("test", None, vec![n("lost_work", "your lines are gone"), n("left", "somebody else was there")]).unwrap();
    let said = before(&s, "ben", "w2", "git commit -qam app");
    assert!(said.contains("your lines are gone") && !said.contains("somebody else was there"), "{said}");
}

/// The news is dated by the server's clock, which on a connected machine may be another than its own.
#[test]
fn a_wrong_clock_does_not_hold_up_a_message_to_everyone() {
    let s = neighbours("in-time-clock");
    tells_everyone(&s, "ana", "the port is 4000");
    s.engine.clock.store(5 * 60_000, std::sync::atomic::Ordering::Relaxed);
    assert!(later(-150, || before(&s, "ben", "w2", "ls")).contains("4000"), "it is 150 s old by the clock it was dated with");
}
