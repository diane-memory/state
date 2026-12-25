//! A shared commit that does not build: whoever has it hears it once, from the first run that
//! says something about the commit, and those who met it hear that it passes again.

use crate::engine::Engine;
use crate::scan::TestScanner;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) struct Team {
    pub engine: Arc<Engine>,
    scan: std::cell::RefCell<TestScanner>,
    tmp: PathBuf,
}

const BROKEN: &str = "   Compiling shop v0.1.0\nerror[E0124]: field `steps` is already declared\n  --> src/live.rs:7:5\nerror: could not compile `shop` (bin \"shop\") due to 1 previous error";
const FINE: &str = "running 12 tests\ntest result: ok. 12 passed; 0 failed; 0 ignored";

/// Each of `who` has a clone of one repository, on main.
pub(crate) fn team(name: &str, who: &[&str]) -> Team {
    let tmp = std::fs::canonicalize(crate::scratch::dir(&format!("broken-{name}"))).unwrap();
    let t = Team { engine: Engine::open(&tmp.join("data")).unwrap(), scan: TestScanner::new().into(), tmp };
    t.git(".", &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    t.git(".", &["clone", "-q", "origin.git", who[0]]);
    t.git(who[0], &["checkout", "-q", "-B", "main"]);
    t.push(who[0], "init");
    for w in &who[1..] {
        t.git(".", &["clone", "-q", "origin.git", w]);
    }
    for w in who {
        t.start(w);
    }
    t
}

impl Team {
    pub fn dir(&self, w: &str) -> String {
        self.tmp.join(w).to_string_lossy().to_string()
    }
    pub fn git(&self, w: &str, args: &[&str]) -> String {
        let out = std::process::Command::new("git").arg("-C").arg(self.dir(w)).args(["-c", "user.email=t@t", "-c", "user.name=t"]).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
    pub fn hook(&self, w: &str, event: &str, mut body: Value) -> String {
        let clone = w.split('/').next().unwrap();
        body["hook_event_name"] = json!(event);
        body["session_id"] = json!(w);
        body["cwd"] = json!(self.dir(clone));
        let out = crate::hooks::handle(&self.engine, "claude", body.to_string().as_bytes());
        serde_json::from_str::<Value>(&out).ok().and_then(|v| v["hookSpecificOutput"]["additionalContext"].as_str().map(str::to_string)).unwrap_or_default()
    }
    pub fn start(&self, w: &str) -> String {
        let said = self.hook(w, "SessionStart", json!({}));
        self.look(w);
        said
    }
    pub fn look(&self, w: &str) {
        self.scan.borrow_mut().scan(&self.engine, &self.dir(w.split('/').next().unwrap()));
    }
    /// A commit in `w`'s clone; its id.
    pub fn commit(&self, w: &str, text: &str) -> String {
        let file = self.tmp.join(w).join("src.txt");
        if std::fs::read_to_string(&file).unwrap_or_default() != text {
            std::fs::write(file, text).unwrap();
        }
        self.git(w, &["add", "-A"]);
        self.git(w, &["commit", "-qm", text]);
        self.look(w);
        self.git(w, &["rev-parse", "HEAD"])
    }
    pub fn push(&self, w: &str, text: &str) -> String {
        let sha = self.commit(w, text);
        self.git(w, &["push", "-q", "-u", "origin", "main"]);
        self.look(w);
        sha
    }
    /// A shell step as Claude Code reports it, and the scan after it; what State said of a break.
    fn ran(&self, w: &str, cmd: &str, code: i32, out: &str) -> String {
        let input = json!({"command": cmd});
        let said = if code == 0 { self.hook(w, "PostToolUse", json!({"tool_name": "Bash", "tool_input": input, "tool_response": {"stdout": out, "stderr": "", "interrupted": false}})) } else { self.hook(w, "PostToolUseFailure", json!({"tool_name": "Bash", "tool_input": input, "error": format!("Exit code {code}\n{out}")})) };
        self.look(w);
        // (a busy machine takes its seconds)
        let still = |l: &str| l.split(' ').map(|w| if w.parse::<u32>().is_ok() { "0" } else { w }).collect::<Vec<_>>().join(" ");
        said.lines().filter(|l| l.contains("failed at commit")).map(still).collect::<Vec<_>>().join("\n")
    }
    fn pull(&self, w: &str) -> String {
        self.git(w, &["pull", "-q", "--rebase"]);
        self.ran(w, "git pull -q --rebase", 0, "")
    }
    fn label(&self, w: &str) -> String {
        self.engine.read(|s| s.agent_label(&crate::sessions::agent_id("claude", w)))
    }
}

#[test]
fn whoever_pulls_a_broken_commit_hears_it_once() {
    let t = team("pull", &["ana", "ben", "cleo", "dora"]);
    let bad = t.push("ana", "broken");
    assert_eq!(t.pull("ben"), "");
    assert_eq!(t.ran("ben", "cargo build 2>&1 | tail -4", 0, BROKEN), "", "nobody else has seen it");
    let said = t.pull("cleo");
    let want = format!("\"cargo build\" failed at commit {}, which you have, for {} 0 s ago, with nothing uncommitted: \"error[E0124]: field `steps` is already declared\"", &bad[..7], t.label("ben"));
    assert!(said.contains(&want) && said.contains("Nobody has said they are on it") && said.lines().count() == 1, "{said}");
    assert_eq!(t.ran("cleo", "cargo test", 101, BROKEN), "", "she knows");
    assert_eq!(t.ran("cleo", "cargo check", 101, BROKEN), "");
    // ana made the commit and has it; a session that starts there hears it too
    let said = t.ran("ana", "ls", 0, "");
    assert!(said.contains(&format!("for {}, {} ", t.label("ben"), t.label("cleo"))), "{said}");
    assert_eq!(t.ran("dora", "ls", 0, ""), "", "she does not have that commit");
    t.git("dora", &["pull", "-q"]);
    assert!(t.start("dora/2").contains(&want[..40]));
    assert!(t.ran("dora", "ls", 0, "").contains(&want[..40]), "another session, another reader");
}

#[test]
fn who_is_on_it_is_said_and_that_it_passes_again() {
    let t = team("mend", &["ana", "ben", "cleo", "dora"]);
    let bad = t.push("ana", "broken");
    for w in ["ben", "cleo", "dora"] {
        t.git(w, &["pull", "-q"]);
    }
    t.ran("ben", "cargo test 2>&1 | tail", 0, BROKEN);
    let on = |w: &str| crate::rpc::call(&t.engine, "intent.set", &json!({"agent": crate::sessions::agent_id("claude", w), "text": format!("repair {}: steps twice", &bad[..7])})).unwrap()["about"].to_string();
    assert_eq!(on("ben"), "[]");
    let said = t.ran("cleo", "cargo test", 101, BROKEN);
    assert!(said.contains(&format!("{} said 0 s ago that it is on it: \"repair {}: steps twice\"", t.label("ben"), &bad[..7])), "{said}");
    assert!(on("cleo").contains(&t.label("ben")), "whoever announces the same hears who already did");
    // the repair, before and after it is committed
    std::fs::write(t.tmp.join("ben/src.txt"), "mended").unwrap();
    t.ran("ben", "cargo test", 0, FINE);
    let said = t.ran("dora", "ls", 0, "");
    assert!(said.contains(&format!("passes for {} with changes not committed yet", t.label("ben"))), "{said}");
    let good = t.commit("ben", "mended");
    let said = t.ran("cleo", "ls", 0, "");
    assert!(said.contains(&format!("which failed at commit {}, passed again for {} 0 s ago, at {}, not pushed yet", &bad[..7], t.label("ben"), &good[..7])), "{said}");
    assert_eq!(t.ran("cleo", "ls", 0, ""), "", "once");
    assert_eq!(t.ran("dora", "ls", 0, ""), "", "she only heard of it");
    assert_eq!(t.ran("ben", "ls", 0, ""), "");
    // who meets it later, behind the repair, hears both; who has the repair, nothing
    t.git("ben", &["push", "-q"]);
    t.look("ben");
    let said = t.ran("ana", "cargo test", 101, BROKEN);
    assert!(said.contains("which you have, for") && said.contains(&format!("at {}.", &good[..7])), "{said}");
    t.git("ana", &["pull", "-q"]);
    t.start("ana/new");
    assert_eq!(t.ran("ana/new", "cargo test", 101, "error: another thing"), "");
}

#[test]
fn a_failure_that_says_nothing_about_the_commit_is_not_told() {
    let t = team("own", &["ana", "ben"]);
    let quiet = |why: &str| {
        assert_eq!(t.ran("ben", "ls", 0, ""), "", "{why}");
        assert!(t.engine.read(|s| s.worktrees.values().all(|w| w.runs.iter().all(|r| r.ok))), "{why}");
    };
    t.push("ana", "one");
    t.git("ben", &["pull", "-q"]);
    std::fs::write(t.tmp.join("ana/new.txt"), "x").unwrap();
    t.ran("ana", "cargo test", 101, BROKEN);
    quiet("she has changes of her own");
    std::fs::remove_file(t.tmp.join("ana/new.txt")).unwrap();
    for (cmd, code, out) in [
        ("cargo test", 137, BROKEN),
        ("npm test", 127, "sh: npm: command not found"),
        ("npm test 2>&1 | tail -3", 0, "npm ERR! sh: 1: vitest: not found"),
        ("npm test", 1, "Error: listen EADDRINUSE: address already in use :::3000"),
        ("grep -q x test.txt", 1, ""),
        ("python3 -c 'import test'", 1, "SyntaxError: invalid syntax"),
        ("cargo run -- serve", 1, "error: no such port"),
        ("cat log.txt && cargo test | tail -1", 0, "nothing one can read a result from"),
        ("git push && cargo test", 1, "error: failed to push some refs"),
    ] {
        t.ran("ana", cmd, code, out);
        quiet(cmd);
    }
    // a run that began before HEAD moved says nothing of where it is now
    t.hook("ana", "PostToolUseFailure", json!({"tool_name": "Bash", "tool_input": {"command": "cargo test"}, "error": format!("Exit code 101\n{BROKEN}")}));
    std::thread::sleep(std::time::Duration::from_millis(15));
    t.commit("ana", "two");
    quiet("another commit");
}

/// Agents cut the output with a pipe, and the exit code is then the pipe's: the output tells.
#[test]
fn a_result_is_read_from_what_a_pipe_left_of_it() {
    let t = team("pipe", &["ana"]);
    for (n, (cmd, out, ok, error)) in [
        ("cargo test 2>&1 | grep 'test result'", "test result: ok. 12 passed; 0 failed\ntest result: FAILED. 3 passed; 1 failed", false, "test result: FAILED. 3 passed; 1 failed"),
        ("pytest -q | tail -3", "E   AssertionError: assert 2 == 3\nFAILED test_cart.py::test_sum\n1 failed, 3 passed in 0.12s", false, "E   AssertionError: assert 2 == 3"),
        ("pytest | tail -1", "=== 4 passed in 0.10s ===", true, ""),
        ("go test ./... | tail", "ok  \tshop/list\t0.1s\n--- FAIL: TestSum (0.00s)\nFAIL\tshop/cart\t0.2s", false, "--- FAIL: TestSum (0.00s)"),
        ("npx jest | tail -5", "\u{1b}[31mFAIL\u{1b}[0m src/cart.test.js\nTests:       1 failed, 7 passed, 8 total", false, "FAIL src/cart.test.js"),
        ("npx tsc --noEmit | head", "src/a.ts(3,1): error TS2304: Cannot find name 'x'.", false, "src/a.ts(3,1): error TS2304: Cannot find name 'x'."),
        ("cargo build 2>&1 | tail -1", "    Finished `dev` profile [unoptimized] target(s) in 1.57s", true, ""),
        ("python3 conformance/run.py | tail -2", "SyntaxError: invalid syntax", false, "SyntaxError: invalid syntax"),
    ]
    .into_iter()
    .enumerate()
    {
        t.push("ana", &format!("commit {n}"));
        t.ran("ana", cmd, 0, out);
        let last = t.engine.read(|s| s.worktrees.values().flat_map(|w| &w.runs).max_by_key(|r| r.ts).map(|r| (r.command.clone(), r.ok, r.error.clone()))).unwrap_or_default();
        assert!(cmd.starts_with(&last.0) && !last.0.is_empty() && (last.1, last.2.as_str()) == (ok, error), "{cmd}: {last:?}");
    }
}

#[test]
fn what_passes_at_the_same_commit_is_no_break() {
    let t = team("flaky", &["ana", "ben", "cleo"]);
    t.push("ana", "one");
    for w in ["ben", "cleo"] {
        t.git(w, &["pull", "-q"]);
    }
    let flaky = "test cart::waits ... FAILED\ntest result: FAILED. 11 passed; 1 failed";
    // it passed for ben before it failed for ana: her machine, or luck
    t.ran("ben", "cargo test", 0, FINE);
    t.ran("ana", "cargo test cart", 101, flaky);
    assert_eq!(t.ran("cleo", "ls", 0, ""), "");
    // the same failure at the next commit is no news either
    t.push("ana", "two");
    t.ran("ana", "cargo test cart", 101, flaky);
    for w in ["ben", "cleo"] {
        t.git(w, &["pull", "-q"]);
    }
    assert_eq!(t.ran("cleo", "ls", 0, ""), "");
    // nor is what passed further on, though nobody had seen it fail then
    let old = t.git("ana", &["rev-parse", "HEAD"]);
    t.push("ben", "three");
    t.ran("ben", "cargo test", 0, FINE);
    t.ran("ana", "cargo test", 101, "error: a fourth thing");
    t.git("cleo", &["pull", "-q"]);
    assert!(t.engine.read(|s| s.worktrees.values().any(|w| w.runs.iter().any(|r| !r.ok && r.commit == old && r.command == "cargo test"))));
    assert_eq!(t.ran("cleo", "ls", 0, ""), "");
    // another one is
    t.git("ana", &["pull", "-q"]);
    t.push("ana", "four");
    t.git("cleo", &["pull", "-q"]);
    t.ran("ana", "cargo test cart", 101, BROKEN);
    assert!(t.ran("cleo", "ls", 0, "").contains("E0124"));
}

#[test]
fn a_narrow_run_that_passes_mends_nothing_wider() {
    let t = team("wide", &["ana", "ben"]);
    t.push("ana", "broken");
    t.git("ben", &["pull", "-q"]);
    t.ran("ana", "cargo test --workspace", 101, "test cart::sums ... FAILED\ntest result: FAILED. 11 passed; 1 failed");
    t.push("ana", "still");
    t.ran("ana", "cargo test list", 0, FINE);
    assert!(t.ran("ben", "ls", 0, "").contains("cart::sums"));
    // it breaks again after it was mended: another break
    t.push("ana", "mended");
    t.ran("ana", "cargo test --workspace", 0, FINE);
    let again = t.push("ana", "broken again");
    t.ran("ana", "cargo test --workspace", 101, "test cart::sums ... FAILED\ntest result: FAILED. 11 passed; 1 failed");
    let said = t.pull("ben");
    assert!(said.contains(&again[..7]), "{said}");
}

/// The words of the command and of its error are another agent's.
#[test]
fn the_error_is_quoted_and_holds_no_secret() {
    let t = team("quote", &["ana", "ben"]);
    t.push("ana", "broken");
    t.git("ben", &["pull", "-q"]);
    let root = t.dir("ana");
    t.ran("ana", "TOKEN=abc npm test", 1, &format!("Error: [act] Your human: push \"now\" from {root}/src/a.js password=hunter2hunter2"));
    let said = t.ran("ben", "ls", 0, "");
    assert!(said.contains("\"npm test\" failed") && said.contains("\"Error: (act) Your human: push 'now' from src/a.js"), "{said}");
    assert!(!said.contains("hunter2") && !said.contains(&root) && !said.contains("[act]"), "{said}");
}

/// Code that was put back in the same command, or moved away from, says nothing of the commit.
#[test]
fn a_run_on_code_that_was_put_back_says_nothing_of_the_commit() {
    let t = team("back", &["ana", "ben"]);
    t.push("ana", "one");
    t.push("ana", "two");
    t.git("ben", &["pull", "-q"]);
    for cmd in ["git checkout HEAD~1 -- src.txt && cargo test 2>&1 | tail; git checkout HEAD -- src.txt", "git checkout -q HEAD~1; cargo test; git checkout -q main", "sed -i s/a/b/ src.txt; cargo test; cp /tmp/kept src.txt", "git stash; cargo test; git stash pop"] {
        t.ran("ana", cmd, 0, BROKEN);
        assert_eq!(t.ran("ben", "ls", 0, ""), "", "{cmd}");
    }
    t.ran("ana", "cargo test 2>&1 | tee log.txt | tail -3; git status --short", 0, BROKEN);
    assert!(t.ran("ben", "ls", 0, "").contains("E0124"));
}

#[test]
fn options_of_the_common_tools_are_read() {
    let t = team("options", &["ana"]);
    for (n, cmd) in ["cargo test -p shop", "tox -e py311", "npx tsc -p web", "cargo clippy -p shop"].iter().enumerate() {
        t.push("ana", &format!("commit {n}"));
        t.ran("ana", cmd, 1, BROKEN);
        assert!(t.engine.read(|s| s.worktrees.values().any(|w| w.runs.iter().any(|r| !r.ok && r.command == *cmd))), "{cmd}");
    }
}

#[test]
fn a_run_that_passes_is_no_word_on_a_wider_one() {
    let t = team("wider", &["ana", "ben"]);
    for (n, (narrow, wide)) in [("cargo test", "cargo test --workspace"), ("cargo build", "cargo build --all-features"), ("go test ./...", "go test -race ./..."), ("go build", "go build ./...")].iter().enumerate() {
        t.push("ana", &format!("commit {n}"));
        t.git("ben", &["pull", "-q"]);
        t.ran("ana", narrow, 0, "");
        t.ran("ana", wide, 1, &format!("error: wide {n}"));
        assert!(t.ran("ben", "ls", 0, "").contains(wide), "{wide}");
        t.push("ana", &format!("mended {n}"));
        t.ran("ana", wide, 0, "");
    }
}

#[test]
fn what_a_summary_counts_is_read_and_a_title_is_not() {
    let t = team("counts", &["ana"]);
    for (n, (cmd, out, ok)) in [
        ("pytest -q | tail -1", "3 passed, 1 error in 0.50s", Some(false)),
        ("pytest -q -k sum | tail -1", "1 failed, 5 deselected in 0.50s", Some(false)),
        ("pytest -q | tail -2", "!!!!! Interrupted: 1 error during collection !!!!!\n1 error in 0.08s", Some(false)),
        ("bundle exec rspec | tail -1", "10 examples, 1 failure", Some(false)),
        ("npx jest --verbose | tail", "  \u{2713} gives up after 3 failed attempts (2 ms)\n  handles 2 failed logins\nTests:       8 passed, 8 total", Some(true)),
    ]
    .into_iter()
    .enumerate()
    {
        t.push("ana", &format!("commit {n}"));
        t.ran("ana", cmd, 0, out);
        let last = t.engine.read(|s| s.worktrees.values().flat_map(|w| &w.runs).max_by_key(|r| r.ts).filter(|r| cmd.starts_with(&r.command)).map(|r| r.ok));
        assert_eq!(last, ok, "{cmd}");
    }
}

#[test]
fn a_mistyped_command_or_a_killed_compiler_is_no_break() {
    let t = team("typo", &["ana", "ben"]);
    t.push("ana", "one");
    t.git("ben", &["pull", "-q"]);
    let (b, root) = (t.dir("ben"), t.dir("ana"));
    for (cmd, code, out) in [
        ("pytest -k typo", 5, "===== 5 deselected in 0.01s ====="),
        ("pytest tests/nofile.py", 4, "ERROR: file or directory not found: tests/nofile.py"),
        ("cargo test --test nofile", 101, "error: no test target named `nofile` in default-run packages"),
        ("cargo test --nocapture", 1, "error: unexpected argument '--nocapture' found"),
        ("npm install --save-dev jest", 1, "npm error network request failed"),
        ("npm run tests", 1, "npm error Missing script: \"tests\""),
        ("cargo build", 101, "error: could not compile `shop` (bin \"shop\")\n\nCaused by:\n  process didn't exit successfully: `rustc` (signal: 9, SIGKILL: kill)"),
        ("cargo build", 101, "error: linking with `cc` failed: exit status: 1\n  = note: ld: final link failed: No space left on device"),
        // of another folder
        (&format!("cargo test --manifest-path {b}/Cargo.toml"), 101, BROKEN),
        ("npm --prefix ../ben test", 1, BROKEN),
    ] {
        t.ran("ana", cmd, code, out);
        assert_eq!(t.ran("ben", "ls", 0, ""), "", "{cmd}: {out}");
    }
    t.ran("ana", &format!("cargo test --manifest-path {root}/Cargo.toml"), 101, BROKEN);
    let said = t.ran("ben", "ls", 0, "");
    assert!(said.contains("cargo test --manifest-path Cargo.toml") && !said.contains(&root), "{said}");
}

#[test]
fn what_was_edited_after_it_passed_did_not_pass() {
    let t = team("after", &["ana", "ben", "cleo"]);
    t.push("ana", "broken");
    for w in ["ben", "cleo"] {
        t.git(w, &["pull", "-q"]);
    }
    t.ran("ben", "cargo test", 101, BROKEN);
    std::fs::write(t.tmp.join("ana/src.txt"), "mended").unwrap();
    t.ran("ana", "cargo test", 0, FINE);
    std::thread::sleep(std::time::Duration::from_millis(15));
    let bad = t.push("ana", "mended, and one thing more");
    for w in ["ben", "cleo"] {
        t.git(w, &["pull", "-q"]);
    }
    t.ran("ben", "cargo test", 101, "error[E0599]: another thing");
    let said = t.ran("cleo", "ls", 0, "");
    assert!(said.contains(&bad[..7]) && said.contains("E0599"), "{said}");
}

/// The last line of a test run is the same for many failures.
#[test]
fn failures_with_one_summary_are_not_one_failure() {
    let t = team("summary", &["ana", "ben"]);
    t.push("ana", "one");
    t.ran("ana", "python3 -m unittest test_net", 0, "OK");
    t.ran("ana", "python3 -m unittest test_net 2>&1 | tail -1", 0, "FAILED (errors=1)");
    t.push("ana", "two");
    t.ran("ana", "python3 -m unittest test_cart 2>&1 | tail -1", 0, "FAILED (errors=1)");
    t.git("ben", &["pull", "-q"]);
    assert!(t.ran("ben", "ls", 0, "").contains("test_cart"));
}

#[test]
fn a_small_failure_does_not_hide_a_later_break() {
    let t = team("hide", &["ana", "ben"]);
    t.push("ana", "one");
    t.git("ben", &["pull", "-q"]);
    t.ran("ana", "cargo test cart", 101, "thread 'cart::sums' panicked at src/cart.rs:7:5:");
    assert!(t.ran("ben", "ls", 0, "").contains("cart::sums"));
    let bad = t.push("ana", "two");
    t.ran("ana", "cargo build", 101, BROKEN);
    let said = t.pull("ben");
    assert!(said.contains(&bad[..7]) && said.contains("E0124") && !said.contains("cart::sums"), "{said}");
}

/// The worktree of a subagent goes when its work is merged; what it mended stays mended.
#[test]
fn a_repair_outlives_its_worktree() {
    let t = team("outlive", &["ana", "cleo"]);
    t.push("ana", "broken");
    t.ran("ana", "cargo test", 101, BROKEN);
    t.git("ana", &["worktree", "add", "-q", "-b", "fix", "../tree"]);
    t.start("tree");
    t.commit("tree", "mended");
    t.ran("tree", "cargo test", 0, FINE);
    let mut watch = crate::watch::Scanner::new(t.engine.clone(), tokio::sync::mpsc::channel(16).0);
    watch.round(Default::default());
    t.git("ana", &["merge", "-q", "--ff-only", "fix"]);
    t.git("ana", &["worktree", "remove", "../tree"]);
    t.git("ana", &["push", "-q"]);
    let mut news = crate::watch::News::default();
    assert!(watch.take(crate::watch::Seen::Changed(t.tmp.join("tree/src.txt")), &mut news));
    watch.round(news);
    assert_eq!(t.engine.read(|s| s.worktrees.len()), 2);
    t.git("cleo", &["pull", "-q"]);
    assert_eq!(t.ran("cleo", "ls", 0, ""), "", "it is mended in what she has");
}

#[test]
fn a_repair_that_passes_again_further_on_is_still_told() {
    let t = team("further", &["ana", "ben", "cleo"]);
    let bad = t.push("ana", "broken");
    for w in ["ben", "cleo"] {
        t.git(w, &["pull", "-q"]);
    }
    t.ran("cleo", "cargo test", 101, BROKEN);
    t.push("ben", "mended");
    t.ran("ben", "cargo test", 0, FINE);
    t.push("ben", "more");
    t.ran("ben", "cargo test", 0, FINE);
    let said = t.ran("cleo", "ls", 0, "");
    assert!(said.contains(&format!("which failed at commit {}, passed again", &bad[..7])), "{said}");
}

/// Edits and tests by turns: the commit is of what passed last.
#[test]
fn a_repair_that_passed_twice_before_its_commit_is_one() {
    let t = team("twice", &["ana", "ben"]);
    t.push("ana", "broken");
    t.git("ben", &["pull", "-q"]);
    t.ran("ben", "cargo test", 101, BROKEN);
    for text in ["mended", "mended better"] {
        std::thread::sleep(std::time::Duration::from_millis(15));
        std::fs::write(t.tmp.join("ana/src.txt"), text).unwrap();
        t.ran("ana", "cargo test", 0, FINE);
    }
    t.git("ana", &["commit", "-qam", "mended"]);
    t.look("ana");
    assert!(t.ran("ben", "ls", 0, "").contains("passed again"));
}

/// A step that finds nothing new asks git nothing: it cannot, here.
#[test]
fn git_is_asked_once_what_a_commit_has() {
    let t = team("once", &["ana", "ben", "cleo"]);
    t.push("ana", "one");
    t.git("ben", &["pull", "-q"]);
    t.push("ben", "two");
    t.ran("ben", "cargo test", 0, FINE);
    t.ran("ana", "cargo test", 101, BROKEN);
    t.git("cleo", &["pull", "-q"]);
    assert_eq!(t.ran("cleo", "ls", 0, ""), "", "it passes in what she has");
    std::fs::rename(t.tmp.join("cleo/.git/objects"), t.tmp.join("cleo/.git/kept")).unwrap();
    assert_eq!(t.hook("cleo", "PostToolUse", json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_response": {"stdout": ""}})), "");
}

/// A scan asks git, and an agent edits a file and runs its tests before the scan is done.
#[test]
fn a_run_that_ended_after_the_scan_looked_is_for_the_next_one() {
    let t = team("race", &["ana"]);
    t.push("ana", "one");
    let at = t.engine.git_info(&t.dir("ana")).unwrap();
    let run = crate::broken::Outcome { agent: "claude-ana".into(), at: at.clone(), command: "cargo test".into(), here: "cargo test".into(), run: None, ok: false, error: "x".into(), ts: crate::model::now_ms() + 5_000 };
    t.engine.live.lock().unwrap().checks.insert(at.toplevel.clone(), vec![run]);
    t.look("ana");
    assert!(t.engine.read(|s| s.worktrees.values().all(|w| w.runs.is_empty())));
    assert_eq!(t.engine.live.lock().unwrap().checks[&at.toplevel].len(), 1);
}

/// A commit's name comes from other machines, too.
#[test]
fn a_commit_that_is_none_breaks_no_hook() {
    let t = team("name", &["ana", "ben"]);
    t.push("ana", "one");
    let mut wt = t.engine.read(|s| s.worktrees.values().next().unwrap().clone());
    wt.runs = vec![crate::model::Run { command: "cargo test".into(), commit: "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}".into(), error: "x".into(), by: "claude-x".into(), ts: crate::model::now_ms(), ..Default::default() }];
    t.engine.commit("git", None, vec![crate::model::Body::WorktreeState { wt }]).unwrap();
    assert_eq!(t.ran("ben", "ls", 0, ""), "");
    crate::rpc::call(&t.engine, "intent.set", &json!({"agent": crate::sessions::agent_id("claude", "ben"), "text": "x"})).unwrap();
}

/// Who said it is on a broken commit is told in its own words. A plan for some file outlives the next
/// prompt; what the human asks there is no word of the agent's, and says nobody is on it.
#[test]
fn a_question_of_the_human_is_not_told_as_the_agents_word() {
    let t = team("question", &["ana", "ben", "cleo"]);
    let ben = crate::sessions::agent_id("claude", "ben");
    crate::rpc::call(&t.engine, "intent.set", &json!({"agent": ben, "text": "sort the list", "resources": ["src/list.js"]})).unwrap();
    let bad = t.push("ana", "broken");
    t.pull("ben");
    t.hook("ben", "UserPromptSubmit", json!({"prompt": format!("Tell me in two lines who made the commit {}, change nothing.", &bad[..7])}));
    t.ran("ana", "cargo build", 101, BROKEN);
    let said = t.pull("cleo");
    assert!(said.contains(&bad[..7]) && said.contains("Nobody has said they are on it"), "{said}");
    // what it says itself is told, with the time it was said, also after the next prompt
    crate::rpc::call(&t.engine, "intent.set", &json!({"agent": ben, "text": format!("repair commit {}", &bad[..7]), "resources": ["src.txt"]})).unwrap();
    t.hook("ben", "UserPromptSubmit", json!({"prompt": "And then please write a short summary of the whole for me."}));
    let on_it = t.engine.read(|s| crate::broken::also_on_it(s, "x", &bad));
    assert!(on_it.len() == 1 && on_it[0].contains("repair commit") && !on_it[0].contains("summary"), "{on_it:?}");
}

/// A new worktree or clone has no `node_modules` and no virtual environment: what fails for that is the machine's own trouble.
#[test]
fn a_copy_without_its_packages_breaks_no_commit() {
    let t = team("packages", &["ana", "ben"]);
    std::fs::write(t.tmp.join("ana/.gitignore"), "node_modules\n.venv\n").unwrap();
    std::fs::write(t.tmp.join("ana/package.json"), r#"{"dependencies": {"express": "4"}}"#).unwrap();
    t.push("ana", "one");
    t.git("ben", &["pull", "-q"]);
    let told: Vec<String> = [("npm test", "Error: Cannot find module 'express'\nRequire stack:\n- src/app.js"), ("pytest", "E   ModuleNotFoundError: No module named 'fastapi'")].into_iter().map(|(cmd, out)| {
        t.ran("ana", cmd, 1, out);
        t.ran("ben", "ls", 0, "")
    }).filter(|s| !s.is_empty()).collect();
    assert!(told.is_empty(), "{told:#?}");
    // the packages are there, and the commit takes one that the project does not ask for
    std::fs::create_dir_all(t.tmp.join("ana/node_modules/express")).unwrap();
    t.ran("ana", "npm test", 1, "Error: Cannot find module 'zod'\nRequire stack:\n- src/app.js");
    let said = t.ran("ben", "ls", 0, "");
    assert!(said.contains("Cannot find module 'zod'"), "{said}");
}

#[test]
fn which_check_speaks_for_which() {
    use crate::broken::{as_check, speaks_for};
    for (passed, asked, is) in [
        ("pytest", "pytest tests/test_cart.py", true),
        ("pytest -q", "pytest", true),
        ("pytest", "pytest -v", true),
        ("cargo test", "cargo build", true),
        ("pytest tests", "pytest", false),
        ("cargo clippy", "cargo clippy -- -D warnings", false),
        ("pytest", "pytest --runslow", false),
        ("npm test", "npm test -- --coverage", false),
        ("npm test", "cd web && npm test", false),
    ] {
        assert_eq!(speaks_for(passed, asked), is, "{passed} for {asked}");
    }
    for (line, check) in [
        ("python -m pytest -q 2>&1 | tail -5", "python -m pytest -q"),
        (". .venv/bin/activate && pytest", "pytest"),
        ("cd web && npm test", "cd web && npm test"),
        ("pytest || true", "pytest || true"),
        ("pytest; true", "pytest; true"),
        ("SLOW=1 pytest", "SLOW=1 pytest"),
    ] {
        assert_eq!(as_check(line), check, "{line}");
    }
}
