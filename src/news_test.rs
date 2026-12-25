//! What agents are told of a change to a file's public API, through the hooks and the scanner on a
//! real repository: only what its author did and they do not have, all of it, and no longer than it
//! is true.

use crate::e2e_test::{fixture, hook, sh, Fixture};
use serde_json::json;
use std::path::Path;

const BASE: &str = "export function login(a) {}\nexport function list() {}\n";

/// Two worktrees (`a`, `u`) with src/api.ts and a file that uses it, committed on both.
fn shop(name: &str) -> Fixture {
    let mut f = fixture(name);
    for wt in [&f.a, &f.u] {
        std::fs::create_dir_all(Path::new(wt).join("src")).unwrap();
        std::fs::write(Path::new(wt).join("src/api.ts"), BASE).unwrap();
        std::fs::write(Path::new(wt).join("src/use.ts"), "import { login } from './api';\nlogin(1);\n").unwrap();
    }
    commit(&f.a, "api");
    sh(Path::new(&f.u), &["clean", "-fdq"]);
    sh(Path::new(&f.u), &["merge", "-q", "a"]);
    // a daemon that starts now: it has looked at no folder yet
    f.engine = crate::engine::Engine::open(&Path::new(&f.a).parent().unwrap().join("data-shop")).unwrap();
    for (sid, wt) in [("ab", &f.a), ("ua", &f.u)] {
        hook(&f.engine, "claude", sid, wt, json!({"hook_event_name": "SessionStart"}));
    }
    f
}

fn commit(wt: &str, msg: &str) {
    sh(Path::new(wt), &["add", "-A"]);
    sh(Path::new(wt), &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", msg]);
}

/// An agent by its session name, `s-claude` (in `a`), `s-codex` (in `u`) or another.
fn id(sid: &str) -> String {
    crate::sessions::agent_id("claude", sid)
}

fn step(f: &Fixture, sid: &str, wt: &str, tool: &str, input: serde_json::Value) -> String {
    let n = f.engine.read(|s| s.version);
    hook(&f.engine, "claude", sid, wt, json!({"hook_event_name": "PostToolUse", "tool_name": tool, "tool_use_id": format!("t{n}"), "tool_input": input}))
}

fn edit(f: &Fixture, sid: &str, wt: &str, rel: &str, text: &str) -> String {
    let p = Path::new(wt).join(rel);
    std::fs::write(&p, text).unwrap();
    step(f, sid, wt, "Edit", json!({"file_path": p.to_string_lossy()}))
}

fn read(f: &Fixture, sid: &str, wt: &str, rel: &str) -> String {
    step(f, sid, wt, "Read", json!({"file_path": Path::new(wt).join(rel).to_string_lossy()}))
}

/// What an agent was told of changed APIs, delivered or not: (severity, text).
fn told(f: &Fixture, sid: &str) -> Vec<(String, String)> {
    f.engine.read(|s| s.notifications.values().filter(|n| n.agent == id(sid) && n.kind == "contract_changed").map(|n| (n.severity.clone(), n.text.clone())).collect())
}

/// A program that writes a file empties it first. Seen at that moment, nothing was removed yet; a file
/// that stays empty has lost all it offered.
#[test]
fn a_file_that_is_being_written_has_lost_nothing() {
    let f = shop("half");
    let mut scanner = crate::scan::TestScanner::new();
    // (two in one folder: whose a change is that no hook reported, is not known)
    hook(&f.engine, "claude", "cd", &f.a, json!({"hook_event_name": "SessionStart"}));
    for sid in ["ab", "cd"] {
        read(&f, sid, &f.a, "src/use.ts");
    }
    scanner.scan(&f.engine, &f.a);
    let api = Path::new(&f.a).join("src/api.ts");
    std::fs::write(&api, "").unwrap();
    scanner.scan(&f.engine, &f.a);
    assert!(told(&f, "ab").is_empty(), "{:?}", told(&f, "ab"));
    std::fs::write(&api, BASE.replace("login(a)", "login(a, b)")).unwrap();
    scanner.scan(&f.engine, &f.a);
    let news = told(&f, "ab");
    assert!(news.len() == 1 && news[0].1.contains("login(a, b)") && !news[0].1.contains("removed"), "{news:?}");
    std::fs::write(&api, "").unwrap();
    std::fs::File::options().write(true).open(&api).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(5)).unwrap();
    scanner.scan(&f.engine, &f.a);
    assert!(told(&f, "ab").iter().any(|(_, t)| t.contains("removed")), "{:?}", told(&f, "ab"));
}

/// Another answer of a route is news for whoever calls it: to look at, no problem to close.
#[test]
fn the_callers_of_a_route_hear_that_it_answers_something_else() {
    let f = shop("answer");
    let api = |answer: &str| format!("{BASE}app.get('/api/users', (req, res) => {{\n  const users = list();\n  res.json({answer});\n}});\napp.get('/api/health', (req, res) => res.json('ok'));\n");
    edit(&f, "ab", &f.a, "src/api.ts", &api("users"));
    edit(&f, "ua", &f.u, "src/page.ts", "fetch('/api/users');\n");
    let other = id("uo");
    hook(&f.engine, "claude", "uo", &f.u, json!({"hook_event_name": "SessionStart"}));
    edit(&f, "uo", &f.u, "src/health.ts", "fetch('/api/health');\n");
    commit(&f.a, "users");
    let before = told(&f, "uo").len();
    // (it heard of the new route, and builds on what that answered)
    hook(&f.engine, "claude", "ua", &f.u, json!({"hook_event_name": "UserPromptSubmit", "prompt": "go on"}));
    edit(&f, "ab", &f.a, "src/api.ts", &api("{ items: users }"));
    let news = told(&f, "ua");
    assert!(news.iter().any(|(s, t)| s == "warn" && t.contains("GET /api/users answers `{ items: users }` now") && t.contains("check what it reads from the answer")), "{news:?}");
    assert_eq!(told(&f, "uo").len(), before, "{other} calls another route");
    assert_eq!(f.engine.read(|s| s.conflicts.values().filter(|c| c.kind == "dependency").count()), 0);
}

/// A file whose code moved and that hands on all of it is as good as before.
#[test]
fn what_a_file_still_hands_on_was_not_removed() {
    let f = shop("shim");
    read(&f, "ua", &f.u, "src/use.ts");
    edit(&f, "ab", &f.a, "src/account.ts", BASE);
    edit(&f, "ab", &f.a, "src/api.ts", "export * from './account';\n");
    let news = told(&f, "ua");
    assert!(news.iter().all(|(s, t)| s == "info" && !t.contains("removed")), "{news:?}");
    // what did not move is gone
    edit(&f, "ab", &f.a, "src/account.ts", "export function list() {}\n");
    edit(&f, "ab", &f.a, "src/api.ts", "export * from './account';\n// login went\n");
    let lines = |l: &str| f.engine.index.read().unwrap().hands_on(&f.engine.read(|s| s.contract_changes.keys().find(|r| r.ends_with("src/api.ts")).unwrap().clone()), &f.a, l);
    assert!(lines("export function list()") && !lines("export function login(a)"));
}

/// What of that waits for it, and what else is new about a file it read.
fn news(f: &Fixture, sid: &str) -> Vec<(String, String)> {
    f.engine.read(|s| s.notifications.values().filter(|n| n.agent == id(sid) && !n.acked && ["contract_changed", "contract_undone", "changed"].contains(&n.kind.as_str())).map(|n| (n.severity.clone(), n.text.clone())).collect())
}

fn problems(f: &Fixture) -> usize {
    f.engine.read(|s| s.conflicts.values().filter(|c| c.status == "open" && c.kind == "dependency").count())
}

fn prompt(f: &Fixture, sid: &str, wt: &str) -> String {
    hook(&f.engine, "claude", sid, wt, json!({"hook_event_name": "UserPromptSubmit", "prompt": "go on"}))
}

#[test]
fn nobody_removed_what_only_the_reader_has() {
    let f = shop("only-mine");
    edit(&f, "ua", &f.u, "src/api.ts", &format!("{BASE}export function mine() {{}}\n"));
    edit(&f, "ab", &f.a, "src/api.ts", &format!("{BASE}export function theirs() {{}}\n"));
    for who in ["ua", "ab"] {
        assert!(told(&f, who).is_empty(), "an addition is no work: {:?}", told(&f, who));
    }
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\nexport function theirs() {}\n");
    let n = told(&f, "ua");
    assert!(n.len() == 1 && n[0].1.contains("login(a, b)") && !n[0].1.contains("mine") && !n[0].1.contains("removed"), "{n:?}");
}

#[test]
fn a_change_on_another_branch_says_where_it_is_and_when_it_matters() {
    let f = shop("elsewhere");
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    let n = news(&f, "ua");
    assert!(n.len() == 1 && n[0].0 == "warn" && n[0].1.contains("it has to match when a is merged into yours, not before. It is not committed there yet"), "{n:?}");
    assert!(!n[0].1.contains("update it to match"), "{n:?}");
    // a later reader is told where to see it, and so is who has not read the news yet
    commit(&f.a, "login takes b");
    scan.scan(&f.engine, &f.a);
    let still = news(&f, "ua");
    assert_eq!(still, [("warn".to_string(), n[0].1.replace("It is not committed there yet", "See it: `git show a:src/api.ts`"))]);
    read(&f, "late", &f.u, "src/use.ts");
    let seen: Vec<String> = told(&f, "late").into_iter().map(|n| n.1).collect();
    assert!(seen.len() == 1 && seen[0].contains("src/use.ts, which you read, imports that file") && seen[0].contains("`git show a:src/api.ts`"), "{seen:?}");
}

#[test]
fn a_break_survives_the_next_edit_of_the_file() {
    let f = shop("next-edit");
    read(&f, "near", &f.a, "src/api.ts");
    edit(&f, "near", &f.a, "src/use.ts", "import { list, login } from './api';\nlogin(2);\nlist();\n");
    prompt(&f, "near", &f.a);
    let broken = "export function login(a, b) {}\nexport function list() {}\n";
    edit(&f, "ab", &f.a, "src/api.ts", broken);
    // the body of a function, then an export more
    edit(&f, "ab", &f.a, "src/api.ts", &broken.replace("list() {}", "list() { return 1 }"));
    edit(&f, "ab", &f.a, "src/api.ts", &format!("{broken}export function extra() {{}}\n"));
    let n = news(&f, "near");
    assert!(n.len() == 1 && n[0].0 == "high" && n[0].1.contains("login") && n[0].1.contains("extra"), "one message, and it asks for work: {n:?}");
    // delivered; a second break of the same author is heard, without the first
    let out = step(&f, "near", &f.a, "Bash", json!({"command": "ls"}));
    assert!(out.contains("[act]") && out.contains("`export function login(a)` is now `export function login(a, b)`"), "{out}");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list(page) {}\nexport function extra() {}\n");
    let n = news(&f, "near");
    assert!(n.len() == 1 && n[0].0 == "high" && n[0].1.contains("list(page)") && !n[0].1.contains("login"), "{n:?}");
}

#[test]
fn an_addition_followed_by_a_break_is_one_message_of_a_break() {
    let f = shop("add-break");
    read(&f, "near", &f.a, "src/api.ts");
    read(&f, "near", &f.a, "src/use.ts");
    edit(&f, "ab", &f.a, "src/api.ts", &format!("{BASE}export function extra(a) {{}}\n"));
    assert!(news(&f, "near").is_empty(), "nothing asks for it: {:?}", news(&f, "near"));
    edit(&f, "ab", &f.a, "src/api.ts", &format!("{BASE}export function extra(a, b) {{}}\n"));
    assert!(news(&f, "near").is_empty(), "a function still being written breaks nobody: {:?}", news(&f, "near"));
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\nexport function extra(a, b) {}\n");
    let n = news(&f, "near");
    assert!(n.len() == 1 && n[0].0 == "high" && n[0].1.contains("login(a, b)"), "{n:?}");
}

#[test]
fn the_other_worktree_hears_a_break_after_two_harmless_edits() {
    let f = shop("s3");
    let using = |k: u8| edit(&f, "ua", &f.u, "src/use.ts", &format!("import {{ login }} from './api';\nlogin({k});\n"));
    using(2);
    edit(&f, "ab", &f.a, "src/api.ts", &format!("{BASE}export function foo(a) {{}}\n"));
    prompt(&f, "ua", &f.u);
    edit(&f, "ab", &f.a, "src/api.ts", &format!("{BASE}export function foo(a, b) {{}}\n"));
    using(3);
    assert_eq!((news(&f, "ua").len(), problems(&f)), (0, 0));
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, tenant) {}\nexport function list() {}\nexport function foo(a, b) {}\n");
    // the next step on the file brings it
    let n = news(&f, "ua");
    assert!(n.len() == 1 && n[0].0 == "warn" && n[0].1.contains("login(a, tenant)"), "{n:?}");
    assert_eq!(problems(&f), 1);
    let out = read(&f, "ua", &f.u, "src/use.ts");
    assert!(out.contains("[check]") && out.contains("login(a, tenant)"), "{out}");
    // its next edit does not match yet, and need not before the merge
    using(4);
    let checks: Vec<String> = f.engine.read(|s| s.notifications.values().filter(|n| n.agent == id("ua") && n.kind == "check").map(|n| n.text.clone()).collect());
    assert!(checks.len() == 1 && checks[0].contains("calls `login` with 1 argument") && checks[0].ends_with("It has to match when the two are merged, not before."), "{checks:?}");
    // once the change is in its copy, it does
    std::fs::write(Path::new(&f.u).join("src/api.ts"), std::fs::read_to_string(Path::new(&f.a).join("src/api.ts")).unwrap()).unwrap();
    crate::scan::TestScanner::new().scan(&f.engine, &f.u);
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(1, 2, 3);\n");
    let checks: Vec<String> = f.engine.read(|s| s.notifications.values().filter(|n| n.agent == id("ua") && n.kind == "check").map(|n| n.text.clone()).collect());
    assert!(checks.last().is_some_and(|c| c.contains("with 3 arguments") && !c.contains("not before")), "{checks:?}");
}

#[test]
fn two_branches_that_change_one_file_are_both_told() {
    let f = shop("both");
    let main = Path::new(&f.a).parent().unwrap().join("shop").to_string_lossy().to_string();
    sh(Path::new(&main), &["merge", "-q", "a"]);
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list(page) {}\n");
    edit(&f, "ub", &f.u, "src/api.ts", &format!("{BASE}export function extra() {{}}\n"));
    // someone who comes to the file afterwards, in a third copy
    edit(&f, "late", &main, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    let seen: Vec<String> = told(&f, "late").into_iter().map(|n| n.1).collect();
    assert!(seen.len() == 1 && seen[0].contains("login(a, b)") && seen[0].contains("list(page)"), "the addition asks nothing: {seen:?}");
}

#[test]
fn a_reader_who_has_the_change_is_not_told_of_it() {
    let f = shop("pulled");
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    commit(&f.u, "use");
    scan.scan(&f.engine, &f.u);
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    assert_eq!(news(&f, "ua").len(), 1);
    commit(&f.a, "login takes b");
    scan.scan(&f.engine, &f.a);
    sh(Path::new(&f.u), &["-c", "user.email=t@t", "-c", "user.name=t", "merge", "-q", "--no-edit", "a"]);
    scan.scan(&f.engine, &f.u);
    assert_eq!(news(&f, "ua"), vec![], "news it has not seen of a change it has now");
    // and whoever comes later in that copy has it too
    read(&f, "late", &f.u, "src/use.ts");
    assert!(told(&f, "late").is_empty());
}

/// Taken back by an edit, by `git checkout --`, by `git reset --hard`.
#[test]
fn a_change_taken_back_is_taken_back_for_everyone() {
    for (how, committed) in [("edit", false), ("checkout", false), ("reset", true)] {
        let f = shop(&format!("undone-{how}"));
        let mut scan = crate::scan::TestScanner::new();
        scan.scan(&f.engine, &f.a);
        edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
        edit(&f, "ub", &f.u, "src/use.ts", "import { login } from './api';\nlogin(3);\n");
        edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
        assert!(prompt(&f, "ua", &f.u).contains("login(a, b)"));
        assert_eq!((news(&f, "ub").len(), problems(&f)), (1, 2));
        if committed {
            commit(&f.a, "login takes b");
        }
        scan.scan(&f.engine, &f.a);
        match how {
            "edit" => drop(edit(&f, "ab", &f.a, "src/api.ts", BASE)),
            "checkout" => sh(Path::new(&f.a), &["checkout", "-q", "--", "src/api.ts"]),
            _ => sh(Path::new(&f.a), &["reset", "-q", "--hard", "HEAD~1"]),
        }
        scan.scan(&f.engine, &f.a);
        let n = news(&f, "ua");
        assert!(n.len() == 1 && n[0].1.contains("was taken back: `export function login(a)` is as it was"), "{how}: {n:?}");
        assert_eq!(news(&f, "ub"), vec![], "{how}: who had not heard of it is spared both");
        assert_eq!(problems(&f), 0, "{how}");
        read(&f, "late", &f.u, "src/use.ts");
        assert!(told(&f, "late").is_empty(), "{how}");
    }
}

/// Another branch checked out in the author's folder takes nothing back: the change is where it was.
#[test]
fn a_branch_switch_takes_nothing_back() {
    let f = shop("switch");
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    commit(&f.a, "login takes b");
    scan.scan(&f.engine, &f.a);
    sh(Path::new(&f.a), &["checkout", "-q", "-b", "other", "HEAD~1"]);
    scan.scan(&f.engine, &f.a);
    let n = news(&f, "ua");
    assert!(n.len() == 1 && n[0].1.contains("login(a, b)"), "{n:?}");
    read(&f, "late", &f.u, "src/use.ts");
    let seen: Vec<String> = told(&f, "late").into_iter().map(|n| n.1).collect();
    assert!(seen.len() == 1 && seen[0].contains("on branch a:") && seen[0].contains("`git show a:src/api.ts`"), "{seen:?}");
}

/// A file with conflict markers or half of a function in it has lost no exports, and what a merge
/// brings in was not made by whoever settles it.
#[test]
fn a_half_merged_file_removes_nothing() {
    let f = shop("half");
    let mut scan = crate::scan::TestScanner::new();
    let g = |wt: &str, args: &[&str]| std::process::Command::new("git").arg("-C").arg(wt).args(["-c", "user.email=t@t", "-c", "user.name=t"]).args(args).output().unwrap();
    let third = Path::new(&f.a).parent().unwrap().join("third").to_string_lossy().to_string();
    assert!(g(&f.a, &["worktree", "add", "-q", "-b", "third", &third]).status.success());
    edit(&f, "far", &third, "src/use.ts", "import { login } from './api';\nlogin(3);\n");
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    edit(&f, "ua", &f.u, "src/api.ts", &BASE.replace("list() {}", "list() { return 1 }\nexport function ours() {}"));
    commit(&f.u, "ours");
    edit(&f, "ab", &f.a, "src/api.ts", &BASE.replace("list() {}", "list() { return 2 }\nexport function theirs() {}"));
    commit(&f.a, "theirs");
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    let before = f.engine.read(|s| s.version);
    assert!(!g(&f.a, &["rebase", "u"]).status.success(), "the two conflict");
    let api = Path::new(&f.a).join("src/api.ts");
    let marked = std::fs::read_to_string(&api).unwrap();
    assert!(marked.contains("<<<<<<<"));
    scan.scan(&f.engine, &f.a);
    assert_eq!(f.engine.read(|s| s.worktrees[&f.a].branch.clone()), "a", "a rebase is not another branch");
    // half of it settled, then all of it
    edit(&f, "ab", &f.a, "src/api.ts", &marked.replacen("<<<<<<<", "", 1));
    edit(&f, "ab", &f.a, "src/api.ts", &BASE.replace("list() {}", "list() { return 3 }\nexport function ours() {}\nexport function theirs() {}"));
    g(&f.a, &["add", "-A"]);
    assert!(g(&f.a, &["-c", "core.editor=true", "rebase", "--continue"]).status.success());
    scan.scan(&f.engine, &f.a);
    let said: Vec<String> = f.engine.history_after(before, 1000).iter().filter_map(|e| match &e.body { crate::model::Body::ContractChanged { removed, added, .. } => Some(format!("-{removed:?} +{added:?}")), _ => None }).collect();
    assert_eq!(said, Vec::<String>::new());
    // the next real change is measured against the merged file
    prompt(&f, "far", &third);
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\nexport function ours() {}\nexport function theirs() {}\n");
    let n = news(&f, "far");
    assert!(n.len() == 1 && n[0].1.contains("login(a, b)") && !n[0].1.contains("ours()"), "{n:?}");
}

#[test]
fn a_test_file_has_no_api() {
    let f = shop("tests");
    for (rel, news) in [("src/api.test.ts", 0), ("src/helpers.ts", 1)] {
        for wt in [&f.a, &f.u] {
            std::fs::write(Path::new(wt).join(rel), "export function one() {}\n").unwrap();
            read(&f, if *wt == f.a { "ab" } else { "ua" }, wt, rel);
        }
        edit(&f, "ua", &f.u, rel, "export function one() {}\n// ua\n");
        edit(&f, "ab", &f.a, rel, "export function one() {}\nexport function two() {}\n");
        edit(&f, "ab", &f.a, rel, "export function one(a) {}\n");
        assert_eq!(told(&f, "ua").len(), news, "{rel}");
    }
}

/// Who only read a file that uses the API is told so, and is not told to change it.
#[test]
fn a_reader_of_a_dependent_is_not_its_author() {
    let f = shop("reader");
    edit(&f, "writer", &f.a, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    read(&f, "reader", &f.a, "src/use.ts");
    let reply = edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    let (w, r) = (told(&f, "writer"), told(&f, "reader"));
    assert!(w.len() == 1 && w[0].0 == "high" && w[0].1.contains("Your src/use.ts imports that file — update it to match"), "{w:?}");
    assert!(r.len() == 1 && r[0].0 == "warn" && r[0].1.ends_with("src/use.ts, which you read, imports that file."), "{r:?}");
    assert!(reply.contains("they will be told"), "nothing was delivered yet: {reply}");
    // who reads the changed file afterwards has seen the new version
    std::thread::sleep(std::time::Duration::from_millis(5));
    read(&f, "late", &f.a, "src/api.ts");
    assert_eq!(told(&f, "late"), vec![]);
}

#[test]
fn a_function_is_shown_whole_and_a_type_by_its_fields() {
    let diff = |a: &str, b: &str| crate::api_diff::summarize_diff(&[a.to_string()], &[b.to_string()]);
    assert_eq!(diff("export function list({ store })", "export function list({ config, store })"), "`export function list({ store })` is now `export function list({ config, store })`");
    assert_eq!(diff("export interface User { name: string }", "export interface User { name: string; age: number }"), "User gained `age: number`");
}

/// A machine that withholds its API sends fingerprints of the lines (`api#…`): they are compared
/// with the fingerprints of the reader's own.
#[test]
fn a_withheld_api_is_compared_by_its_fingerprints() {
    use crate::model::Body;
    let f = shop("withheld");
    let res = f.engine.read(|s| crate::index::file_res(s.agents[&id("ab")].repo.as_deref().unwrap(), "src/api.ts"));
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    let hide = |l: &[&str]| l.iter().map(|l| crate::analyze::api_line(l)).collect::<Vec<_>>();
    let change = |removed: &[&str], added: &[&str]| Body::ContractChanged { agent: Some(id("ab")), resource: res.clone(), worktree: Some("elsewhere".into()), removed: hide(removed), added: hide(added), contract: Some("t1:x".into()), exports: hide(added) };
    let (old, new) = ("export function login(a)", "export function login(a, b)");
    f.engine.commit(&id("ab"), None, vec![change(&["export function never(x)"], &["export function list()"])]).unwrap();
    assert_eq!(told(&f, "ua"), vec![], "it never had the one, and has the other");
    f.engine.commit(&id("ab"), None, vec![change(&[old], &[new])]).unwrap();
    let n = told(&f, "ua");
    assert!(n.len() == 1 && n[0].0 == "warn" && n[0].1.contains(&hide(&[old])[0]), "{n:?}");
}

/// A stash sets a change aside: it is not taken back, and not told again when it returns.
#[test]
fn a_stash_is_no_news() {
    let f = shop("stash");
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    read(&f, "ua", &f.u, "src/use.ts");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    assert!(prompt(&f, "ua", &f.u).contains("login(a, b)"));
    // (another edit of the same file soon after is not logged when its API stays)
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() { return 1 }\n");
    scan.scan(&f.engine, &f.a);
    for (cmd, there) in [("push", false), ("pop", true)] {
        sh(Path::new(&f.a), &["-c", "user.email=t@t", "-c", "user.name=t", "stash", cmd, "-q"]);
        assert_eq!(std::fs::read_to_string(Path::new(&f.a).join("src/api.ts")).unwrap().contains("login(a, b)"), there);
        scan.scan(&f.engine, &f.a);
        assert_eq!(news(&f, "ua"), vec![], "stash {cmd}");
    }
}

/// The same change brought to a third branch by another agent is not told twice.
#[test]
fn one_change_by_two_hands_is_told_once() {
    let f = shop("twice");
    let third = Path::new(&f.a).parent().unwrap().join("third").to_string_lossy().to_string();
    sh(Path::new(&f.a), &["worktree", "add", "-q", "-b", "third", &third]);
    read(&f, "cc", &third, "src/api.ts");
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    let new = "export function login(a, b) {}\nexport function list() {}\n";
    edit(&f, "ab", &f.a, "src/api.ts", new);
    prompt(&f, "ua", &f.u);
    edit(&f, "cc", &third, "src/api.ts", new);
    assert_eq!(news(&f, "ua"), vec![]);
    // but in the agent's own folder it is news: now the code has to match
    edit(&f, "ub", &f.u, "src/api.ts", new);
    let n = news(&f, "ua");
    assert!(n.len() == 1 && n[0].0 == "high", "{n:?}");
}

/// A function that came, was heard of and used, and then takes more, has another name or is gone:
/// against the file as it was before, that is still only an addition, or nothing at all.
#[test]
fn whoever_uses_an_addition_hears_that_it_changed_or_went() {
    let after = [("more", "export function send(to, body) {}\n", "`export function send(to)` is now `export function send(to, body)`"), ("renamed", "export function post(to) {}\n", "removed `export function send(to)`"), ("gone", "", "removed `export function send(to)`")];
    for (how, text, says) in after {
        let f = shop(&format!("addition-{how}"));
        edit(&f, "near", &f.a, "src/use.ts", "import { login } from './api';\nlogin(1);\n");
        edit(&f, "ab", &f.a, "src/api.ts", &format!("{BASE}export function send(to) {{}}\n"));
        edit(&f, "near", &f.a, "src/use.ts", "import { send } from './api';\nsend(1);\n");
        assert_eq!((told(&f, "near").len(), news(&f, "near")), (1, vec![]), "it heard of the addition");
        edit(&f, "near", &f.a, "src/first.ts", "import { login } from './api';\nlogin(1);\n");
        edit(&f, "ab", &f.a, "src/api.ts", &format!("{BASE}{text}"));
        let n = news(&f, "near");
        assert!(n.len() == 1 && n[0].0 == "high" && n[0].1.contains(says) && n[0].1.contains("Your src/use.ts"), "{how}: {n:?}");
    }
}

/// A word of a file that is also the name of something new elsewhere is no use of it: it is not taken
/// from there.
#[test]
fn a_word_that_is_the_name_of_an_addition_is_no_use_of_it() {
    let f = shop("a-word");
    edit(&f, "near", &f.a, "src/use.ts", "import { login } from './api';\nlogin({ send: 1 });\n");
    edit(&f, "ab", &f.a, "src/api.ts", &format!("{BASE}export function send(to) {{}}\n"));
    assert!(told(&f, "near").is_empty(), "{:?}", told(&f, "near"));
    edit(&f, "near", &f.a, "src/use.ts", "import { login, send } from './api';\nlogin(1);\nsend(1);\n");
    assert_eq!(told(&f, "near").len(), 1);
}

/// The same export of someone else's, changed and then renamed: heard of each time, or of both at once.
#[test]
fn whoever_uses_an_addition_hears_of_every_change_to_it() {
    for (how, hears_between, wt) in [("each", true, 'a'), ("both", false, 'a'), ("each-far", true, 'u'), ("both-far", false, 'u')] {
        let f = shop(&format!("addition-twice-{how}"));
        let mut scan = crate::scan::TestScanner::new();
        scan.scan(&f.engine, &f.a);
        scan.scan(&f.engine, &f.u);
        let at = if wt == 'a' { &f.a } else { &f.u };
        edit(&f, "near", at, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
        let api = |text: &str| format!("{BASE}{text}");
        edit(&f, "ab", &f.a, "src/api.ts", &api("export function send(to) {}\n"));
        // (news of it comes with the first use)
        assert!(!prompt(&f, "near", at).contains("send"), "{how}");
        let said = edit(&f, "near", at, "src/use.ts", "import { send } from './api';\nsend(1);\n");
        assert!(said.contains("added `export function send(to)`") && said.contains("uses what was added"), "{how}: {said} {:?}", told(&f, "near"));
        edit(&f, "ab", &f.a, "src/api.ts", &api("export function send(to, body) {}\n"));
        if hears_between {
            let said = prompt(&f, "near", at);
            assert!(said.contains("`export function send(to)` is now `export function send(to, body)`"), "{how}: {said}");
            edit(&f, "near", at, "src/use.ts", "import { send } from './api';\nsend(1, 2);\n");
        }
        edit(&f, "ab", &f.a, "src/api.ts", &api("export function post(to, body) {}\n"));
        let n = news(&f, "near");
        let was = if hears_between { "removed `export function send(to, body)`" } else { "removed `export function send(to" };
        assert!(n.len() == 1 && n[0].0 == if wt == 'a' { "high" } else { "warn" } && n[0].1.contains(was) && n[0].1.contains("post(to, body)"), "{how}: {n:?}");
        assert_eq!(problems(&f), 1, "{how}");
    }
}

/// A copy that pulled a break and was adapted to it hears that its author went back on it, also
/// when nobody there was ever told of the break.
#[test]
fn whoever_pulled_a_change_hears_that_it_was_taken_back() {
    let f = shop("pulled-back");
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    commit(&f.a, "login takes b");
    scan.scan(&f.engine, &f.a);
    sh(Path::new(&f.u), &["merge", "-q", "a"]);
    scan.scan(&f.engine, &f.u);
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2, 3);\n");
    assert_eq!(told(&f, "ua"), vec![]);
    edit(&f, "ab", &f.a, "src/api.ts", BASE);
    let n = news(&f, "ua");
    assert!(n.len() == 1 && n[0].0 == "warn" && n[0].1.contains("`export function login(a, b)` is now `export function login(a)`"), "{n:?}");
    assert_eq!(problems(&f), 1);
}

/// Two breaks, one heard of and one not yet; then the first is taken back.
#[test]
fn a_break_that_was_heard_of_and_undone_is_told_with_the_one_that_waits() {
    let f = shop("two-one-back");
    edit(&f, "near", &f.a, "src/use.ts", "import { list, login } from './api';\nlogin(2);\nlist();\n");
    edit(&f, "ua", &f.u, "src/use.ts", "import { list, login } from './api';\nlogin(2);\nlist();\n");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    for (sid, wt) in [("near", &f.a), ("ua", &f.u)] {
        assert!(prompt(&f, sid, wt).contains("login(a, b)"));
    }
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list(page) {}\n");
    assert!(!news(&f, "near")[0].1.contains("login"), "it was heard of");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a) {}\nexport function list(page) {}\n");
    let n = news(&f, "near");
    assert!(n.len() == 1 && n[0].1.contains("list(page)") && n[0].1.contains("`export function login(a, b)` is now `export function login(a)`"), "{n:?}");
    let n = news(&f, "ua");
    assert!(n.len() == 2 && n.iter().any(|n| n.1.contains("list(page)") && !n.1.contains("login")) && n.iter().any(|n| n.1.contains("taken back: `export function login(a)` is as it was")), "{n:?}");
    // what State says of the file afterwards is about the API as it is now
    let checks: Vec<String> = f.engine.read(|s| s.notifications.values().filter(|n| n.agent == id("near") && n.kind == "check" && !n.acked).map(|n| n.text.clone()).collect());
    assert!(checks.iter().all(|t| !t.contains("`login`")), "{checks:?}");
}

/// A change that someone else takes back is over as well.
#[test]
fn a_change_undone_by_another_agent_is_undone() {
    let f = shop("undone-by-another");
    for (sid, n) in [("ua", 2), ("ub", 3)] {
        edit(&f, sid, &f.u, "src/use.ts", &format!("import {{ login }} from './api';\nlogin({n});\n"));
    }
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    assert!(prompt(&f, "ua", &f.u).contains("login(a, b)"));
    assert_eq!((news(&f, "ub").len(), problems(&f)), (1, 2));
    edit(&f, "ac", &f.a, "src/api.ts", BASE);
    let n = news(&f, "ua");
    assert!(n.len() == 1 && n[0].1.contains("was taken back: `export function login(a)` is as it was"), "{n:?}");
    assert_eq!((news(&f, "ub"), problems(&f)), (vec![], 0));
}

/// A daemon that starts anew finds a file with a change that is not committed, and one that is half
/// merged: neither is another change, and nothing was lost.
#[test]
fn a_restart_changes_no_api() {
    use crate::model::Body;
    let mut f = shop("restart");
    let top = Path::new(&f.a).parent().unwrap().to_path_buf();
    edit(&f, "near", &f.a, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    let new = "export function login(a, b) {}\nexport function list() {}\n";
    edit(&f, "ab", &f.a, "src/api.ts", new);
    let half = format!("{} HEAD\n{new}{}\nexport function login(a) {{\n{} theirs\n", "<".repeat(7), "=".repeat(7), ">".repeat(7));
    for (i, text) in [new, half.as_str()].into_iter().enumerate() {
        std::fs::write(Path::new(&f.a).join("src/api.ts"), text).unwrap();
        let (from, to) = (if i == 0 { "data-shop".to_string() } else { format!("data-{i}") }, format!("data-{}", i + 1));
        assert!(std::process::Command::new("cp").args(["-r", &from, &to]).current_dir(&top).status().unwrap().success());
        f.engine = crate::engine::Engine::open(&top.join(&to)).unwrap();
        let before = f.engine.read(|s| s.version);
        crate::scan::TestScanner::new().scan(&f.engine, &f.a);
        let said: Vec<String> = f.engine.history_after(before, 1000).iter().filter(|e| matches!(&e.body, Body::ContractChanged { .. }) || matches!(&e.body, Body::Notified { n } if n.kind != "check")).map(|e| format!("{:?}", e.body)).collect();
        assert_eq!(said, Vec::<String>::new(), "{text}");
    }
}

/// `rm` and a new file in its place is a change like an edit: what is there again is told.
#[test]
fn a_file_that_is_written_again_has_its_api_back() {
    let f = shop("again");
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    std::fs::remove_file(Path::new(&f.a).join("src/api.ts")).unwrap();
    crate::scan::TestScanner::new().scan(&f.engine, &f.a);
    assert!(prompt(&f, "ua", &f.u).contains("removed `export function login(a)`"));
    assert_eq!(problems(&f), 1);
    edit(&f, "ab", &f.a, "src/api.ts", BASE);
    let n = news(&f, "ua");
    assert!(n.len() == 1 && n[0].1.contains("`export function login(a)` is as it was"), "{n:?}");
    assert_eq!(problems(&f), 0);
}

/// Code written in another copy for what an agent heard of there: it may not have it yet.
#[test]
fn code_written_ahead_for_an_addition_hears_that_it_changed() {
    let f = shop("ahead");
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    edit(&f, "ab", &f.a, "src/api.ts", &format!("{BASE}export function send(to) {{}}\n"));
    edit(&f, "ua", &f.u, "src/use.ts", "import { login, send } from './api';\nlogin(2);\nsend(1);\n");
    assert_eq!((told(&f, "ua").len(), news(&f, "ua")), (1, vec![]));
    edit(&f, "ab", &f.a, "src/api.ts", &format!("{BASE}export function send(to, body) {{}}\n"));
    let n = news(&f, "ua");
    assert!(n.len() == 1 && n[0].0 == "warn" && n[0].1.contains("`export function send(to)` is now `export function send(to, body)`"), "{n:?}");
}

/// The problem a change made ends with the change for a file nobody had adapted, and stays for one
/// that somebody had.
#[test]
fn the_problem_of_a_change_ends_with_it_unless_the_code_was_adapted() {
    for (adapted, open) in [(false, 0), (true, 1)] {
        let f = shop(&format!("problem-{adapted}"));
        for wt in [&f.a, &f.u] {
            std::fs::write(Path::new(wt).join("src/api.py"), "def login(a):\n    pass\n\nclass User:\n    name: str\n").unwrap();
            std::fs::write(Path::new(wt).join("src/__init__.py"), "").unwrap();
        }
        commit(&f.a, "python");
        commit(&f.u, "python");
        let code = "from src.api import User, login\nlogin(1)\nUser().name\n";
        edit(&f, "near", &f.a, "src/user.py", code);
        edit(&f, "ua", &f.u, "src/user.py", code);
        edit(&f, "ab", &f.a, "src/api.py", "def login(a, b):\n    pass\n\nclass User:\n    title: str\n");
        assert_eq!(problems(&f), 2);
        prompt(&f, "ua", &f.u);
        prompt(&f, "near", &f.a);
        if adapted {
            std::thread::sleep(std::time::Duration::from_millis(5));
            edit(&f, "near", &f.a, "src/user.py", "from src.api import User, login\nlogin(1, b=2)\nUser().title\n");
        }
        edit(&f, "ab", &f.a, "src/api.py", "def login(a):\n    pass\n\nclass User:\n    name: str\n");
        let what: Vec<String> = f.engine.read(|s| s.conflicts.values().filter(|c| c.kind == "dependency").map(|c| format!("{} {} {:?} {:?}", c.status, c.title, c.check, c.resolution)).collect());
        assert_eq!(problems(&f), open, "adapted: {adapted}: {what:#?}");
    }
}

/// What State says of the dependent file is about the API as it is, whoever changed it last.
#[test]
fn a_check_is_against_the_api_as_it_is() {
    let f = shop("check-now");
    edit(&f, "near", &f.a, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    edit(&f, "ac", &f.a, "src/api.ts", "export function login(a, b, c) {}\nexport function list() {}\n");
    let checks = || f.engine.read(|s| s.notifications.values().filter(|n| n.agent == id("near") && n.kind == "check").map(|n| n.text.clone()).collect::<Vec<_>>());
    assert!(checks().last().is_some_and(|t| t.contains("it takes 3")), "{:?}", checks());
    edit(&f, "near", &f.a, "src/use.ts", "import { login } from './api';\nlogin(2, 3, 4);\n");
    assert_eq!(problems(&f), 0, "{:?}", checks());
}

/// Where a change can be read is told by a command that works there: a clone has no branch of
/// another clone before it is pushed. And a change goes with `git checkout -b`.
#[test]
fn news_from_another_clone_names_no_branch_it_does_not_have() {
    let mut f = shop("clones");
    let top = Path::new(&f.a).parent().unwrap().to_path_buf();
    sh(&top, &["clone", "-q", "--bare", &f.a, "origin.git"]);
    let clone = |name: &str| {
        sh(&top, &["clone", "-q", "-b", "a", "origin.git", name]);
        sh(&top.join(name), &["checkout", "-q", "-b", &format!("of-{name}")]);
        std::fs::canonicalize(top.join(name)).unwrap().to_string_lossy().to_string()
    };
    let (c, d) = (clone("c"), clone("d"));
    f.engine = crate::engine::Engine::open(&top.join("data-clones")).unwrap();
    for (sid, wt) in [("cc", &c), ("dd", &d)] {
        hook(&f.engine, "claude", sid, wt, json!({"hook_event_name": "SessionStart"}));
    }
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &c);
    scan.scan(&f.engine, &d);
    edit(&f, "cc", &c, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    sh(Path::new(&c), &["checkout", "-q", "-b", "login-b"]);
    let heard = |scan: &mut crate::scan::TestScanner, sid: &str| {
        scan.scan(&f.engine, &c);
        read(&f, sid, &d, "src/use.ts");
        told(&f, sid).pop().unwrap().1
    };
    let n = heard(&mut scan, "one");
    assert!(n.contains("on branch login-b:") && n.contains("when login-b is merged into yours") && n.ends_with("It is not committed there yet."), "{n}");
    commit(&c, "login takes b");
    let n = heard(&mut scan, "two");
    assert!(n.ends_with("It is committed there and not pushed yet."), "{n}");
    sh(Path::new(&c), &["push", "-q", "-u", "origin", "login-b"]);
    let n = heard(&mut scan, "three");
    assert!(n.ends_with("See it: `git fetch`, then `git show origin/login-b:src/api.ts`."), "{n}");
}

/// The map of the dashboard shows a change that stands, also when another to the file is over.
#[test]
fn the_map_shows_the_change_that_stands() {
    let f = shop("map");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    edit(&f, "ua", &f.u, "src/api.ts", &format!("{BASE}export function extra() {{}}\n"));
    edit(&f, "ua", &f.u, "src/api.ts", BASE);
    let map = f.engine.read(|s| crate::impact::impact(&f.engine.index, s, &Default::default())).to_string();
    assert!(map.contains("is now `export function login(a, b)`"), "{map}");
}

/// A rewrite of a large file is told short, with what the reader's file uses first: a line that is
/// cut off for its length tells nothing.
#[test]
fn news_of_many_changes_starts_with_what_the_file_uses() {
    let f = shop("many");
    let api = |of: &str| (10..99).map(|i| format!("export function a_function_with_a_name_{i}({of}) {{}}\n")).collect::<String>();
    std::fs::write(Path::new(&f.a).join("src/api.ts"), api("id: string")).unwrap();
    commit(&f.a, "many");
    edit(&f, "near", &f.a, "src/use.ts", "import { a_function_with_a_name_87 } from './api';\na_function_with_a_name_87('');\n");
    edit(&f, "ab", &f.a, "src/api.ts", &api("id: string, tenant: string"));
    let n = news(&f, "near");
    assert!(n.len() == 1 && n[0].1.contains("a_function_with_a_name_87(id: string, tenant: string)") && n[0].1.contains("and 83 more, `function a_function_with_a_name_15`") && n[0].1.ends_with("update it to match."), "{n:?}");
    prompt(&f, "near", &f.a);
    edit(&f, "ab", &f.a, "src/api.ts", &api("id: string"));
    assert!(news(&f, "near").iter().all(|n| n.1.len() < 2500), "{:?}", news(&f, "near"));
}

/// Staged when a daemon first looks, committed later: the next worktree has what was committed.
#[test]
fn a_staged_file_is_not_taken_for_the_one_before() {
    let f = shop("staged");
    std::fs::write(Path::new(&f.a).join("src/api.ts"), "export function login(a, b) {}\n").unwrap();
    sh(Path::new(&f.a), &["add", "-A"]);
    let e = crate::engine::Engine::open(&f._tmp.join("data-staged")).unwrap();
    crate::observe::index_worktree(&e, &e.git_info(&f.a).unwrap());
    commit(&f.a, "login takes b");
    sh(Path::new(&f.u), &["merge", "-q", "a"]);
    let info = e.git_info(&f.u).unwrap();
    crate::observe::index_worktree(&e, &info);
    let index = e.index.read().unwrap();
    assert!(index.get(&crate::index::file_res(&info.repo, "src/api.ts"), &f.u).unwrap().exports.contains("export function login(a, b)"));
}

/// A break three files away is as much one as next door, also while they work around it.
#[test]
fn a_break_behind_several_barrels_is_told_and_stays_open() {
    let f = shop("barrels");
    for (sid, wt) in [("ab", &f.a), ("ua", &f.u)] {
        for (rel, text) in [("one", "export * from './api';\n"), ("two", "export * from './one';\n"), ("three", "export * from './two';\n"), ("use", "import { login } from './three';\nlogin(1);\n")] {
            edit(&f, sid, wt, &format!("src/{rel}.ts"), text);
        }
    }
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    let n = told(&f, "ua");
    assert!(n.len() == 1 && n[0].0 == "warn" && n[0].1.contains("Your src/use.ts imports that file through src/three.ts"), "{n:?}");
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './three';\nlogin(1);\n// more\n");
    assert_eq!(problems(&f), 1);
    edit(&f, "ua", &f.u, "src/use.ts", "// nothing of it\n");
    assert_eq!(problems(&f), 0);
}

/// `current().name`: the reader never imported the type whose field was renamed.
#[test]
fn a_field_two_files_away_is_news_for_who_reads_it() {
    let f = shop("far-field");
    let user = |field: &str| format!("export interface User {{\n  id: string;\n  {field}: string;\n}}\nexport function load() {{}}\n");
    let text = [("user", user("name")), ("session", "import { User } from './user';\nexport function current(): User {}\n".into()), ("page", "import { current } from './session';\nshow(current().name);\n".into()), ("log", "import { current } from './session';\nlog(current());\n".into())];
    for (sid, wt) in [("ab", &f.a), ("ua", &f.u)] {
        for (rel, text) in &text[..3] {
            edit(&f, sid, wt, &format!("src/{rel}.ts"), text);
        }
    }
    commit(&f.u, "session");
    hook(&f.engine, "claude", "uo", &f.u, json!({"hook_event_name": "SessionStart"}));
    edit(&f, "uo", &f.u, "src/log.ts", &text[3].1);
    let near = format!("{}// near\n", text[2].1);
    edit(&f, "near", &f.a, "src/page.ts", &near);
    let before = told(&f, "uo").len();
    edit(&f, "ab", &f.a, "src/user.ts", &user("full"));
    // the same folder: the break is there
    let n = news(&f, "near");
    assert!(n.len() == 1 && n[0].0 == "high" && n[0].1.contains("Your src/page.ts has that type from src/session.ts"), "{n:?}");
    // another copy, and later: only what the page uses is news
    edit(&f, "ab", &f.a, "src/user.ts", &user("full").replace("load()", "load(id)"));
    read(&f, "late", &f.u, "src/page.ts");
    let n = told(&f, "late");
    assert!(n.len() == 1 && n[0].0 == "warn" && n[0].1.contains("src/page.ts, which you read, has that type from src/session.ts"), "{n:?}");
    assert_eq!(told(&f, "uo").len(), before, "it reads nothing of a user");
    assert_eq!(problems(&f), 0, "nothing in such a file shows an end");
}

/// The path a caller uses is written in two files: the router's, and the one that mounts it.
#[test]
fn a_break_of_a_mounted_route_stays_open_until_its_caller_is_adapted() {
    let f = shop("mounted");
    let router = |path: &str| format!("import {{ Router }} from 'express';\nconst router = Router();\nrouter.get('{path}', (req, res) => res.json([]));\nexport default router;\n");
    let app = |at: &str| format!("import express from 'express';\nimport users from './users';\nconst app = express();\napp.use('{at}', users);\n");
    for (sid, wt) in [("ab", &f.a), ("ua", &f.u)] {
        edit(&f, sid, wt, "src/users.ts", &router("/list"));
        edit(&f, sid, wt, "src/app.ts", &app("/api/users"));
        edit(&f, sid, wt, "src/page.ts", "fetch('/api/users/list');\n");
    }
    let heard = |file: &str| told(&f, "ua").into_iter().filter(|n| n.1.contains(file) && n.1.contains("Your src/page.ts calls /api/users/list")).collect::<Vec<_>>();
    edit(&f, "ab", &f.a, "src/users.ts", &router("/all"));
    assert!(heard("API of src/users.ts").iter().any(|n| n.0 == "warn" && n.1.contains("removed `route GET /list`")), "{:?}", told(&f, "ua"));
    edit(&f, "ua", &f.u, "src/page.ts", "fetch('/api/users/list');\n// more\n");
    assert_eq!(problems(&f), 1);
    edit(&f, "ua", &f.u, "src/page.ts", "fetch('/api/users/all');\n");
    assert_eq!(problems(&f), 0);
    // the other half of the path
    edit(&f, "ua", &f.u, "src/page.ts", "fetch('/api/users/list');\n");
    edit(&f, "ab", &f.a, "src/users.ts", &router("/list"));
    edit(&f, "ab", &f.a, "src/app.ts", &app("/v2/users"));
    assert!(heard("API of src/app.ts").iter().any(|n| n.0 == "warn" && n.1.contains("removed `route MOUNT /api/users/** = default from src/users.ts`")), "{:?}", told(&f, "ua"));
    assert_eq!(problems(&f), 1);
    edit(&f, "ua", &f.u, "src/page.ts", "fetch('/v2/users/list');\n");
    assert_eq!(problems(&f), 0);
}

/// Another router at the path of one: a break for whoever calls what only the old one serves, also
/// when a middleware is all that is left there. What is mounted and serves nothing is no news.
#[test]
fn another_router_at_the_same_path_is_a_break_when_it_lacks_the_route() {
    let router = |path: &str| format!("import {{ Router }} from 'express';\nconst router = Router();\nrouter.get('{path}', h);\nexport default router;\n");
    let app = |mounts: &str| format!("import express from 'express';\nimport users from './users';\nimport same from './same';\nimport other from './other';\nimport {{ limit }} from './limit';\nconst app = express();\n{mounts}");
    for (name, now, breaks) in [("lacks", "app.use('/api/users', other);\n", true), ("moved", "app.use('/api/users', limit);\napp.use('/v2/users', users);\n", true), ("same", "app.use('/api/users', same);\n", false), ("limit", "app.use('/api/users', limit);\napp.use('/api/users', users);\n", false)] {
        let f = shop(&format!("mount-{name}"));
        for (sid, wt) in [("ab", &f.a), ("ua", &f.u)] {
            edit(&f, sid, wt, "src/users.ts", &router("/list"));
            edit(&f, sid, wt, "src/same.ts", &router("/list"));
            edit(&f, sid, wt, "src/other.ts", &router("/all"));
            edit(&f, sid, wt, "src/limit.ts", "export function limit(req, res, next) {}\n");
            edit(&f, sid, wt, "src/app.ts", &app("app.use('/api/users', users);\n"));
        }
        edit(&f, "ua", &f.u, "src/page.ts", "fetch('/api/users/list');\n");
        hook(&f.engine, "claude", "uo", &f.u, json!({"hook_event_name": "SessionStart"}));
        edit(&f, "uo", &f.u, "src/app.ts", &app("app.use('/api/users', users);\n// more\n"));
        let before = told(&f, "uo").len();
        edit(&f, "ab", &f.a, "src/app.ts", &app(now));
        let n = told(&f, "ua").into_iter().filter(|n| n.0 == "warn" && n.1.contains("Your src/page.ts calls /api/users/list")).count();
        assert_eq!((n, problems(&f)), if breaks { (1, 1) } else { (0, 0) }, "{name}: {:?}", told(&f, "ua"));
        if name == "limit" {
            assert_eq!(told(&f, "uo").len(), before, "{:?}", told(&f, "uo"));
        }
        edit(&f, "ua", &f.u, "src/page.ts", "fetch('/v2/users/list');\n");
        assert_eq!(problems(&f), 0, "{name}");
    }
}

/// Go: a file takes from a package, whichever of its files has the function.
#[test]
fn a_break_in_a_go_package_stays_open_until_its_user_is_adapted() {
    let f = shop("go-package");
    let page = |call: &str| format!("package web\n\nimport \"example.com/shop/user\"\n\nvar name = user.{call}\n");
    for (sid, wt) in [("ab", &f.a), ("ua", &f.u)] {
        for dir in ["user", "web"] {
            std::fs::create_dir_all(Path::new(wt).join(dir)).unwrap();
        }
        std::fs::write(Path::new(wt).join("go.mod"), "module example.com/shop\n").unwrap();
        edit(&f, sid, wt, "user/user.go", "package user\n\nfunc Load(id string) string { return id }\n");
        edit(&f, sid, wt, "web/page.go", &page("Load(\"1\")"));
    }
    edit(&f, "ab", &f.a, "user/user.go", "package user\n\nfunc Fetch(id string) string { return id }\n");
    let n = told(&f, "ua");
    assert!(n.len() == 1 && n[0].0 == "warn" && n[0].1.contains("removed `func Load(id string) string`") && n[0].1.contains("Your web/page.go imports the package of that file"), "{n:?}");
    edit(&f, "ua", &f.u, "web/page.go", &format!("{}// more\n", page("Load(\"1\")")));
    assert_eq!(problems(&f), 1);
    edit(&f, "ua", &f.u, "web/page.go", &page("Fetch(\"1\")"));
    assert_eq!(problems(&f), 0);
}

/// Two agents share a folder and a plan: one uses a file the other has yet to write.
#[test]
fn whoever_imported_a_file_before_it_was_there_hears_of_its_changes() {
    for (name, user, import, file, was, is) in [
        ("later-ts", "src/page.ts", "import { late } from './late';\nlate(1);\n", "src/late.ts", "export function late(a) {}\n", "export function late(a, b) {}\n"),
        ("later-py", "app/page.py", "from app import late\nlate.go(1)\n", "app/late.py", "def go(a): pass\n", "def go(a, b): pass\n"),
        ("later-rs", "src/page.rs", "fn f() { crate::late::go(1) }\n", "src/late.rs", "pub fn go(a: u8) {}\n", "pub fn go(a: u8, b: u8) {}\n"),
    ] {
        let f = shop(name);
        std::fs::create_dir_all(Path::new(&f.a).join("app")).unwrap();
        edit(&f, "ab", &f.a, "app/__init__.py", "");
        edit(&f, "ab", &f.a, "src/main.rs", "mod late;\nmod page;\n");
        edit(&f, "cc", &f.a, user, import);
        edit(&f, "ab", &f.a, file, was);
        edit(&f, "ab", &f.a, file, is);
        let n = told(&f, "cc");
        assert!(n.len() == 1 && n[0].0 == "high" && n[0].1.contains(user), "{name}: {n:?}");
    }
}

/// Another answer of a route is no more than that from a machine that withholds its API.
#[test]
fn a_withheld_answer_is_news_for_callers_only() {
    use crate::model::Body;
    let f = shop("withheld-answer");
    let res = f.engine.read(|s| crate::index::file_res(s.agents[&id("ab")].repo.as_deref().unwrap(), "src/api.ts"));
    let api = |answer: &str| format!("{BASE}app.get('/api/users', (req, res) => res.json({answer}));\n");
    for wt in [&f.a, &f.u] {
        std::fs::write(Path::new(wt).join("src/api.ts"), api("[]")).unwrap();
    }
    for (sid, wt) in [("ab", &f.a), ("ua", &f.u)] {
        step(&f, sid, wt, "Edit", json!({"file_path": Path::new(wt).join("src/api.ts")}));
    }
    hook(&f.engine, "claude", "uo", &f.u, json!({"hook_event_name": "SessionStart"}));
    hook(&f.engine, "claude", "up", &f.u, json!({"hook_event_name": "SessionStart"}));
    edit(&f, "uo", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    edit(&f, "up", &f.u, "src/page.ts", "fetch('/api/users');\n");
    let hide = |l: &str| vec![crate::analyze::api_line(l)];
    let (old, new) = ("answer GET /api/users: []", "answer GET /api/users: { items: [] }");
    assert!(!hide(new)[0].contains("users") && !hide(new)[0].contains("items"));
    f.engine.commit(&id("ab"), None, vec![Body::ContractChanged { agent: Some(id("ab")), resource: res, worktree: Some("elsewhere".into()), removed: hide(old), added: hide(new), contract: Some("t2:x".into()), exports: hide(new) }]).unwrap();
    assert_eq!(told(&f, "uo"), vec![], "it imports the file and calls nothing");
    let n: Vec<_> = told(&f, "up").into_iter().filter(|n| n.0 != "info").collect(); // (the route is new)
    assert!(n.len() == 1 && n[0].0 == "warn" && n[0].1.contains("check what it reads from the answer"), "{n:?}");
    assert_eq!(problems(&f), 0);
}

fn git(wt: &str, args: &[&str]) -> bool {
    std::process::Command::new("git").arg("-C").arg(wt).args(["-c", "user.email=t@t", "-c", "user.name=t", "-c", "core.editor=true"]).args(args).output().unwrap().status.success()
}

/// Another worktree beside the two, on a branch of its name.
fn worktree(f: &Fixture, name: &str) -> String {
    let wt = Path::new(&f.a).parent().unwrap().join(name).to_string_lossy().to_string();
    assert!(git(&f.a, &["worktree", "add", "-q", "-b", name, &wt]));
    wt
}

/// The changes of an API logged after `before`: who, what went and what came.
fn changes(f: &Fixture, before: u64) -> Vec<(Option<String>, Vec<String>, Vec<String>)> {
    let of = |b: &crate::model::Body| match b {
        crate::model::Body::ContractChanged { agent, removed, added, .. } => Some((agent.clone(), removed.clone(), added.clone())),
        _ => None,
    };
    f.engine.history_after(before, 1000).iter().filter_map(|e| of(&e.body)).collect()
}

/// `git stash && git pull && git stash pop` in one command: the file has the agent's edits on top of
/// what others changed in it, and only the first are the agent's.
#[test]
fn what_a_pull_brought_below_an_edit_is_not_the_editors() {
    let f = shop("below");
    let api = |login: &str, list: &str| format!("export function {login} {{}}\n\n\n\n\n\n\n\nexport function {list} {{}}\n");
    std::fs::write(Path::new(&f.a).join("src/api.ts"), api("login(a)", "list()")).unwrap();
    commit(&f.a, "room between the two");
    sh(Path::new(&f.u), &["merge", "-q", "a"]);
    let third = worktree(&f, "third");
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    edit(&f, "far", &third, "src/use.ts", "import { login } from './api';\nlogin(3);\n");
    edit(&f, "ua", &f.u, "src/api.ts", &api("login(a)", "list(all)"));
    commit(&f.u, "list takes all");
    edit(&f, "ab", &f.a, "src/api.ts", &api("login(a, b)", "list()"));
    scan.scan(&f.engine, &f.a);
    assert!(git(&f.a, &["stash"]) && git(&f.a, &["merge", "-q", "u"]) && git(&f.a, &["stash", "pop"]));
    assert_eq!(std::fs::read_to_string(Path::new(&f.a).join("src/api.ts")).unwrap(), api("login(a, b)", "list(all)"));
    scan.scan(&f.engine, &f.a);
    f.engine.read(|s| {
        let c = s.contract_changes.values().find(|c| c.agent == Some(id("ab"))).unwrap();
        assert_eq!((&c.removed[..], &c.added[..]), (&["export function login(a)".to_string()][..], &["export function login(a, b)".to_string()][..]));
    });
    let n: Vec<String> = told(&f, "far").into_iter().map(|n| n.1).filter(|t| t.contains("on branch a:")).collect();
    assert!(n.len() == 1 && n[0].contains("login(a, b)") && !n[0].contains("list"), "{n:?}");
}

/// Another branch checked out and a file edited there in one command: what only the last branch had
/// was removed by nobody.
#[test]
fn an_edit_on_another_branch_is_measured_against_that_branch() {
    let f = shop("onto");
    let more = |name: &str| format!("{BASE}export function {name}() {{}}\n");
    let mut scan = crate::scan::TestScanner::new();
    edit(&f, "ab", &f.a, "src/api.ts", &more("extra"));
    commit(&f.a, "extra");
    scan.scan(&f.engine, &f.a);
    let before = f.engine.read(|s| s.version);
    assert!(git(&f.a, &["checkout", "-q", "-b", "other", "HEAD~1"]));
    std::fs::write(Path::new(&f.a).join("src/api.ts"), more("more")).unwrap();
    scan.scan(&f.engine, &f.a);
    assert_eq!(changes(&f, before), [(Some(id("ab")), vec![], vec!["export function more()".to_string()])]);
}

/// Whoever settles a conflict did not remove what the other side of it had removed, also when that
/// was somebody State does not see; what they take out on their own is theirs.
#[test]
fn whoever_settles_a_conflict_did_not_make_the_other_side() {
    for how in ["merge", "rebase"] {
        let f = shop(how);
        let other = worktree(&f, "other");
        std::fs::write(Path::new(&other).join("src/api.ts"), "export function login(a) { return 5 }\nexport function new_there() {}\n").unwrap();
        commit(&other, "no list any more");
        let mut scan = crate::scan::TestScanner::new();
        scan.scan(&f.engine, &f.a);
        edit(&f, "ab", &f.a, "src/api.ts", &BASE.replace("login(a) {}", "login(a) { return 2 }\nexport function mine() {}"));
        commit(&f.a, "mine");
        scan.scan(&f.engine, &f.a);
        let before = f.engine.read(|s| s.version);
        assert!(!git(&f.a, &[how, "other"]), "the two conflict");
        edit(&f, "ab", &f.a, "src/api.ts", "export function login(a) { return 7 }\nexport function mine() {}\nexport function new_there() {}\n");
        assert_eq!(changes(&f, before), [], "{how}");
        edit(&f, "ab", &f.a, "src/api.ts", "export function mine() {}\nexport function new_there() {}\n");
        assert!(git(&f.a, &["add", "-A"]) && git(&f.a, &[how, "--continue"]));
        scan.scan(&f.engine, &f.a);
        assert_eq!(changes(&f, before), [(Some(id("ab")), vec!["export function login(a)".to_string()], vec![])], "{how}");
    }
}

/// Whoever plans to change, claims or edits the changed file itself is told, also when a file of its own depends on
/// it and uses nothing of what changed.
#[test]
fn a_file_that_uses_nothing_of_a_change_does_not_hide_the_changed_file() {
    for how in ["claims", "edits", "plans"] {
        let f = shop(&format!("both-links-{how}"));
        let mut scan = crate::scan::TestScanner::new();
        scan.scan(&f.engine, &f.a);
        scan.scan(&f.engine, &f.u);
        edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
        let res = crate::params::resolve_res(&f.engine, &id("ua"), "src/api.ts");
        match how {
            "edits" => { edit(&f, "ua", &f.u, "src/api.ts", &format!("{BASE}// mine\n")); }
            "claims" => { crate::rpc::call(&f.engine, "claim.acquire", &json!({"agent": id("ua"), "resources": [res], "reason": "x"})).unwrap(); }
            _ => { f.engine.commit(&id("ua"), None, vec![crate::model::Body::Intention { agent: id("ua"), text: "rework the api".into(), resources: vec![res], source: "declared".into(), plan: vec![] }]).unwrap(); }
        }
        edit(&f, "ab", &f.a, "src/api.ts", "export function login(a) {}\nexport function list(page) {}\n");
        let n = told(&f, "ua");
        assert!(n.len() == 1 && n[0].1.contains("list(page)"), "{how}: {n:?}");
    }
}

/// Whoever edits the file in another copy and heard of an export that came and went there never had it.
#[test]
fn an_export_that_came_and_went_elsewhere_is_no_loss_to_another_copy() {
    let f = shop("came-and-went");
    edit(&f, "ua", &f.u, "src/api.ts", &format!("{BASE}// mine\n"));
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a) {}\nexport function all() {}\n");
    assert_eq!((told(&f, "ua").len(), problems(&f)), (1, 1));
    prompt(&f, "ua", &f.u);
    edit(&f, "ab", &f.a, "src/api.ts", BASE);
    let n = news(&f, "ua");
    assert!(n.len() == 1 && n[0].1.contains("was taken back"), "{n:?}");
    assert_eq!(problems(&f), 0);
}

/// A change that is news no more, or the agent's own, is no reason to write every edit down.
#[test]
fn an_edit_is_looked_at_again_only_for_a_change_that_is_news() {
    for (who, hours) in [("ab", 0), ("near", 3)] {
        let f = shop(&format!("no-news-{who}"));
        edit(&f, "ab", &f.a, "src/api.ts", &format!("{BASE}export function send(to) {{}}\n"));
        let mut now = crate::model::now_ms() + hours * 3_600_000;
        let mut change = |n: usize| {
            now += 1000;
            crate::model::TEST_NOW.with(|t| t.set(Some(now)));
            edit(&f, who, &f.a, "src/use.ts", &format!("import {{ login }} from './api';\nlogin(2);\n// {n}\n"));
            f.engine.read(|s| s.version)
        };
        let first = change(0);
        let last = (1..5).map(&mut change).last();
        crate::model::TEST_NOW.with(|t| t.set(None));
        assert_eq!(last, Some(first), "{who}");
    }
}

/// Code that starts to use, with its second edit in ten minutes, what was removed while nobody used it:
/// no file offers that any more, so only the change knows where it was.
#[test]
fn an_edit_that_begins_to_use_what_is_gone_hears_so() {
    let mut f = fixture("begins-to-use");
    let dir = Path::new(&f.a).to_path_buf();
    std::fs::create_dir_all(dir.join("store")).unwrap();
    let write = |rel: &str, text: &str| std::fs::write(dir.join(rel), text).unwrap();
    let route = "app.get('/api/users', (req, res) => res.json([]));\n";
    write("go.mod", "module shop\n");
    write("routes.ts", &format!("{route}app.get('/api/x', (req, res) => res.json([]));\n"));
    write("store/store.go", "package store\n\nfunc Get(id string) int { return 1 }\n\nfunc Put(id string) int { return 1 }\n");
    write("page.ts", "\n");
    write("main.go", "package main\n");
    commit(&f.a, "a shop");
    f.engine = crate::engine::Engine::open(&dir.parent().unwrap().join("data-begins")).unwrap();
    crate::scan::TestScanner::new().scan(&f.engine, &f.a);
    edit(&f, "near", &f.a, "page.ts", "// a page\n");
    edit(&f, "near", &f.a, "main.go", "package main\n\n// a program\n");
    edit(&f, "ab", &f.a, "routes.ts", "app.get('/api/x', (req, res) => res.json([]));\n");
    edit(&f, "ab", &f.a, "store/store.go", "package store\n\nfunc Get(id string) int { return 1 }\n");
    assert_eq!(told(&f, "near"), vec![]);
    let said = edit(&f, "near", &f.a, "page.ts", "fetch('/api/users');\n");
    assert!(said.contains("[act]") && said.contains("removed `route GET /api/users`"), "{said}");
    let said = edit(&f, "near", &f.a, "main.go", "package main\n\nimport \"shop/store\"\n\nfunc main() { store.Put(\"a\") }\n");
    assert!(said.contains("[act]") && said.contains("removed `func Put(id string) int`"), "{said}");
}

/// The scanner may read a new file before the hook of the agent that wrote it says whose it is.
#[test]
fn a_file_the_scanner_saw_first_is_its_writers() {
    let f = shop("scanned-first");
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.u);
    // (of two in one folder the scanner cannot tell who wrote it)
    hook(&f.engine, "claude", "uo", &f.u, json!({"hook_event_name": "SessionStart"}));
    std::fs::write(Path::new(&f.u).join("src/page.ts"), "import { login } from './api';\nlogin(2);\n").unwrap();
    scan.scan(&f.engine, &f.u);
    // (and the other one commits something of its own meanwhile)
    std::fs::write(Path::new(&f.u).join("notes.md"), "x\n").unwrap();
    assert!(git(&f.u, &["add", "notes.md"]) && git(&f.u, &["commit", "-qm", "notes"]));
    step(&f, "ua", &f.u, "Write", json!({"file_path": Path::new(&f.u).join("src/page.ts").to_string_lossy()}));
    // a write that left a file as it is committed is none
    step(&f, "uo", &f.u, "Write", json!({"file_path": Path::new(&f.u).join("src/use.ts").to_string_lossy()}));
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    assert_eq!((told(&f, "ua").len(), told(&f, "uo").len()), (1, 0));
}

/// The form that sends what a route takes, and the page that shows what one answers, import nothing of
/// the server: they hear of the types its handlers name, when their text shows that it matters.
#[test]
fn the_callers_of_a_route_hear_that_the_type_it_speaks_changed() {
    const AUTH: &str = "export interface LoginRequest {\n  email: string;\n  password: string;\n}\nexport interface Session {\n  token: string;\n  until: number;\n}\nexport interface Audit {\n  email: string;\n  at: number;\n}\nexport async function login(req: LoginRequest): Promise<Session> {\n  audit({ email: req.email, at: 1 });\n  return open(req);\n}\napp.post('/api/auth/login', async (req, res) => res.json(await login(req.body)));\napp.get('/api/audit', async (req, res) => {\n  const all: Audit[] = await list();\n  res.json(all);\n});\n";
    let form = "export const send = (email: string, password: string) =>\n  fetch('/api/auth/login', { method: 'POST', body: JSON.stringify({ email, password }) }).then((r) => r.json()).then((s) => keep(s.token));\n";
    let f = shop("route-types");
    std::fs::write(Path::new(&f.a).join("src/auth.ts"), AUTH).unwrap();
    commit(&f.a, "auth");
    sh(Path::new(&f.u), &["merge", "-q", "a"]);
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    edit(&f, "ua", &f.u, "src/form.ts", form);
    let mut n = 0;
    let mut heard = |old: &str, new: &str| {
        n += 1;
        let who = format!("author{n}");
        edit(&f, &who, &f.a, "src/auth.ts", &AUTH.replace(old, new));
        let got = news(&f, "ua").into_iter().map(|(s, t)| format!("[{s}] {t}")).collect::<Vec<_>>().join("\n");
        edit(&f, &who, &f.a, "src/auth.ts", AUTH);
        assert_eq!(problems(&f), 0, "{old} -> {new}");
        got
    };
    let said = heard("  password: string;", "  password: string;\n  tenantId: string;");
    assert!(said.starts_with("[warn] ") && said.contains("LoginRequest gained `tenantId: string`. Your src/form.ts calls /api/auth/login, which that file serves: it has to match when a is merged into yours, not before."), "{said}");
    for (old, new, says) in [("  password: string;", "  secret: string;", "lost `password: string`"), ("  token: string;", "  jwt: string;", "lost `token: string`")] {
        let said = heard(old, new);
        assert!(said.contains(says), "{said}");
    }
    // an optional field, one of the answer the form does not read, and types of other routes or of none
    for (old, new) in [("  password: string;", "  password: string;\n  otp?: string;"), ("  password: string;", "  password?: string;"), ("  until: number;", "  until: number;\n  scope: string;"), ("  until: number;", "  expires: number;"), ("  at: number;", "  at: number;\n  by: string;"), ("interface Audit {\n  email: string;", "interface Audit {\n  mail: string;")] {
        assert_eq!(heard(old, new), "", "{new}");
    }
}

/// The type is declared beside the handler's file, and the router is mounted by a third.
#[test]
fn the_type_a_route_speaks_may_come_from_another_file() {
    let f = shop("route-types-far");
    let types = |more: &str| format!("export interface Login {{ email: string; password: string{more} }}\nexport interface Other {{ email: string{more} }}\n");
    let all = [
        ("src/types.ts", types("")),
        ("src/shared.ts", "export * from './types';\n".into()),
        ("src/auth.ts", "import { Router } from 'express';\nimport type { Login, Other } from './shared';\nconst router = Router();\nrouter.post('/login', (req, res) => {\n  const login: Login = req.body;\n  const other: Other = make();\n  res.json({ ok: true });\n});\nrouter.post('/reset', (req, res) => res.json({}));\nexport default router;\n".into()),
        ("src/app.ts", "import auth from './auth';\napp.use('/api/auth', auth);\n".into()),
    ];
    all.iter().for_each(|(rel, text)| std::fs::write(Path::new(&f.a).join(rel), text).unwrap());
    commit(&f.a, "auth");
    sh(Path::new(&f.u), &["merge", "-q", "a"]);
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    let form = |path: &str| format!("fetch('/api/auth/{path}', {{ method: 'POST', body: JSON.stringify({{ email, password }}) }});\n");
    edit(&f, "ua", &f.u, "src/form.ts", &form("login"));
    hook(&f.engine, "claude", "uo", &f.u, json!({"hook_event_name": "SessionStart"}));
    edit(&f, "uo", &f.u, "src/reset.ts", &form("reset"));
    edit(&f, "ab", &f.a, "src/types.ts", &types("; otp?: string"));
    assert_eq!((told(&f, "ua"), told(&f, "uo")), (vec![], vec![]));
    edit(&f, "ab", &f.a, "src/types.ts", &types("; tenantId: string"));
    let n = told(&f, "ua");
    assert!(n.len() == 1 && n[0].0 == "warn" && n[0].1.contains("Your src/form.ts calls /api/auth/login, whose handler in src/auth.ts uses that type: it has to match when"), "{n:?}");
    // whoever opens the form later hears it too, and a problem whose end State does not see is not opened
    read(&f, "late", &f.u, "src/form.ts");
    assert_eq!((told(&f, "late").len(), told(&f, "uo").len(), problems(&f)), (1, 0, 0));
}

/// The problem closes when the form sends the new field.
#[test]
fn a_form_adapted_to_what_the_route_takes_closes_the_problem() {
    let f = shop("route-types-close");
    let auth = |more: &str| format!("export interface Login {{ email: string; password: string{more} }}\nexport interface Other {{ a: string }}\napp.post('/api/login', (req, res) => {{\n  const login: Login = req.body;\n  res.json({{ ok: true }});\n}});\n");
    let form = |more: &str| format!("export const send = (form) => fetch('/api/login', {{ method: 'POST', body: JSON.stringify({{ email: form.email, password: form.password{more} }}) }});\n");
    edit(&f, "ab", &f.a, "src/auth.ts", &auth(""));
    edit(&f, "near", &f.a, "src/form.ts", &form(""));
    edit(&f, "ab", &f.a, "src/auth.ts", &auth("; tenantId: string").replace("a: string", "b: string"));
    let n = news(&f, "near");
    assert!(n.len() == 1 && n[0].0 == "high" && n[0].1.ends_with("Your src/form.ts calls /api/login, which that file serves — update the call."), "{n:?}");
    assert_eq!(problems(&f), 1);
    edit(&f, "near", &f.a, "src/form.ts", &format!("{}// not yet\n", form("")));
    assert_eq!(problems(&f), 1);
    edit(&f, "near", &f.a, "src/form.ts", &form(", tenantId: form.tenant"));
    assert_eq!(problems(&f), 0);
}

/// A function moved to another file and its user followed: git brings both, and nothing is left to do.
#[test]
fn a_name_taken_from_another_file_now_is_not_still_used() {
    let f = shop("moved-fn");
    let files = |git: &str, look: &str, user: &str| [("src/main.rs", "mod git;\nmod look;\nmod user;\n".to_string()), ("src/git.rs", git.into()), ("src/look.rs", look.into()), ("src/user.rs", user.into())];
    let user = "pub fn go() {\n    crate::git::held(\"a b\".split(' '));\n    crate::git::root();\n}\n";
    let write = |wt: &str, all: &[(&str, String)]| all.iter().for_each(|(rel, text)| std::fs::write(Path::new(wt).join(rel), text).unwrap());
    write(&f.a, &files("pub fn held() {}\npub fn root() {}\npub fn split() {}\n", "", user));
    commit(&f.a, "rust");
    sh(Path::new(&f.u), &["merge", "-q", "a"]);
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    edit(&f, "ua", &f.u, "src/user.rs", &format!("{user}// at work\n"));
    // a word of the text that is not imported is nothing of the file's
    edit(&f, "ab", &f.a, "src/git.rs", "pub fn held() {}\npub fn root() {}\n");
    assert_eq!((told(&f, "ua"), problems(&f)), (vec![], 0));
    edit(&f, "ab", &f.a, "src/git.rs", "pub fn root() {}\n");
    assert_eq!(problems(&f), 1);
    edit(&f, "ab", &f.a, "src/look.rs", "pub fn held() {}\n");
    edit(&f, "ab", &f.a, "src/user.rs", &user.replace("git::held", "look::held"));
    commit(&f.a, "held moved");
    commit(&f.u, "at work");
    sh(Path::new(&f.u), &["-c", "user.email=t@t", "-c", "user.name=t", "merge", "-q", "a"]);
    scan.scan(&f.engine, &f.u);
    let checks = f.engine.read(|s| s.notifications.values().filter(|n| n.kind == "check").map(|n| n.text.clone()).collect::<Vec<_>>());
    assert_eq!((problems(&f), checks), (0, vec![]));
}

/// A file that was adapted while nobody looked (no hook, no scan) ends its problem at the next look;
/// one that was not keeps it, and is not told again.
#[test]
fn an_open_problem_is_looked_at_again() {
    let f = shop("again");
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    assert_eq!(problems(&f), 1);
    let before = f.engine.read(|s| s.version);
    crate::observe::look_again(&f.engine);
    assert_eq!((problems(&f), f.engine.read(|s| s.version)), (1, before));
    std::fs::write(Path::new(&f.u).join("src/use.ts"), "import { login } from './api';\nlogin(2, 3);\n").unwrap();
    crate::observe::look_again(&f.engine);
    assert_eq!(problems(&f), 0);
}

/// Both copies have the change and the same dependent file: only a sure use keeps the problem open.
#[test]
fn a_word_in_a_file_that_both_copies_share_is_no_use() {
    for (user, open) in [("// login and list are gone from here\nimport './api';\n", 0), ("import { login } from './api';\nlogin(1, 1);\n", 1), ("import * as api from './api';\napi.login(1);\n", 1)] {
        let f = shop("shared");
        let mut scan = crate::scan::TestScanner::new();
        for wt in [&f.a, &f.u] {
            std::fs::write(Path::new(wt).join("src/use.ts"), user).unwrap();
        }
        commit(&f.a, "use");
        sh(Path::new(&f.u), &["checkout", "-q", "--", "."]);
        sh(Path::new(&f.u), &["merge", "-q", "a"]);
        scan.scan(&f.engine, &f.a);
        scan.scan(&f.engine, &f.u);
        edit(&f, "ua", &f.u, "src/use.ts", &format!("{user}// mine\n"));
        edit(&f, "ab", &f.a, "src/api.ts", "export function signIn(a) {}\nexport function list() {}\n");
        commit(&f.a, "sign in");
        sh(Path::new(&f.u), &["checkout", "-q", "--", "."]);
        sh(Path::new(&f.u), &["merge", "-q", "a"]);
        scan.scan(&f.engine, &f.a);
        scan.scan(&f.engine, &f.u);
        crate::observe::look_again(&f.engine);
        assert_eq!(problems(&f), open, "{user}");
    }
}

/// Python: a function that moved to another module and is imported back can be taken from the old one as before.
#[test]
fn a_python_name_that_is_imported_back_is_not_gone() {
    let f = shop("py-shim");
    let old = "def tidy(name):\n    return name.strip()\n\ndef scan(rows):\n    return [tidy(r) for r in rows]\n";
    for (sid, wt) in [("ab", &f.a), ("ua", &f.u)] {
        std::fs::create_dir_all(Path::new(wt).join("core")).unwrap();
        edit(&f, sid, wt, "core/__init__.py", "");
        edit(&f, sid, wt, "core/scan.py", old);
    }
    edit(&f, "ua", &f.u, "bench.py", "from core.scan import scan, tidy\n\nprint(tidy(' a '), scan([]))\n");
    edit(&f, "ab", &f.a, "core/text.py", "def tidy(name):\n    return name.strip()\n");
    edit(&f, "ab", &f.a, "core/scan.py", "from core.text import tidy\n\ndef scan(rows):\n    return [tidy(r) for r in rows]\n");
    let news = told(&f, "ua");
    assert!(news.iter().all(|(_, t)| !t.contains("removed")) && problems(&f) == 0, "{news:?}");
}

/// The word is in its text, in a title: the type it does not import.
#[test]
fn a_word_like_a_type_is_no_use_of_it() {
    let f = shop("title");
    let types = "export interface Settings { sound: boolean; theme: string }\nexport type Row = { id: string }\n";
    std::fs::write(Path::new(&f.a).join("src/types.ts"), types).unwrap();
    commit(&f.a, "types");
    sh(Path::new(&f.u), &["merge", "-q", "a"]);
    edit(&f, "ua", &f.u, "src/find.ts", "import { Row } from './types';\nexport const rows: Row[] = [{ id: 'Settings' }];\n");
    edit(&f, "ab", &f.a, "src/types.ts", &types.replace("theme: string", "theme: string; width: number"));
    assert!(told(&f, "ua").iter().all(|(s, _)| s == "info") && problems(&f) == 0, "{:?}", told(&f, "ua"));
    edit(&f, "ua", &f.u, "src/set.ts", "import { Settings } from './types';\nexport const now: Settings = { sound: true, theme: 'dark' };\n");
    assert!(told(&f, "ua").iter().any(|(_, t)| t.contains("width")), "{:?}", told(&f, "ua"));
}

/// A worktree on no branch (`git worktree add --detach`, as some tools make them for their agents): the command State shows
/// works, and nobody is told to wait for `HEAD (no branch)` to be merged.
#[test]
fn a_change_on_no_branch_can_be_looked_at() {
    let f = shop("detached");
    sh(Path::new(&f.a), &["checkout", "-q", "--detach"]);
    f.engine.git_cache.lock().unwrap().clear();
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function list() {}\n");
    commit(&f.a, "login takes b");
    scan.scan(&f.engine, &f.a);
    let n = news(&f, "ua");
    let shown = n[0].1.split("See it: `").nth(1).and_then(|r| r.split('`').next()).unwrap_or_else(|| panic!("no command: {n:?}"));
    let ran = std::process::Command::new("sh").args(["-c", shown]).current_dir(&f.u).output().unwrap();
    assert!(ran.status.success(), "`{shown}`: {}", String::from_utf8_lossy(&ran.stderr));
    assert!(!n[0].1.contains("(no branch)\" is merged"), "{n:?}");
}

/// Agents edit and commit in one command, and one scan finds both.
#[test]
fn a_change_committed_at_once_is_told_as_committed() {
    let f = shop("at-once");
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&f.engine, &f.a);
    scan.scan(&f.engine, &f.u);
    edit(&f, "ua", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    std::fs::write(Path::new(&f.a).join("src/api.ts"), "export function login(a, b) {}\nexport function list() {}\n").unwrap();
    commit(&f.a, "login takes b");
    for _ in 0..3 {
        scan.scan(&f.engine, &f.a);
    }
    let n = news(&f, "ua");
    assert!(n.len() == 1 && n[0].1.contains("See it: `git show a:src/api.ts`"), "{n:?}");
}

/// Whoever heard of a change hears only what came since, and of additions alone nothing: neither who
/// uses the file nor who edits it too. Who has not heard yet gets one message with all of it.
#[test]
fn whoever_heard_of_a_change_hears_only_what_is_new_since() {
    let f = shop("since");
    edit(&f, "ua", &f.u, "src/api.ts", &format!("{BASE}// mine\n"));
    edit(&f, "uo", &f.u, "src/use.ts", "import { login } from './api';\nlogin(2);\n");
    let new = "export function login(a, b) {}\nexport function list() {}\n";
    edit(&f, "ab", &f.a, "src/api.ts", new);
    for sid in ["ua", "uo"] {
        assert!(prompt(&f, sid, &f.u).contains("login(a, b)"));
    }
    edit(&f, "ab", &f.a, "src/api.ts", &format!("{new}export function log(x) {{}}\n"));
    edit(&f, "ab", &f.a, "src/api.ts", &format!("{new}export function log(x) {{}}\nexport const SEP = 1;\n"));
    commit(&f.a, "log");
    crate::scan::TestScanner::new().scan(&f.engine, &f.a);
    assert_eq!((news(&f, "ua"), news(&f, "uo")), (vec![], vec![]));
    edit(&f, "ub", &f.u, "src/late.ts", "import { login } from './api';\nlogin(3);\n");
    let late = told(&f, "ub");
    assert!(late.len() == 1 && ["login(a, b)", "log(x)", "SEP"].iter().all(|w| late[0].1.contains(w)), "{late:?}");
    edit(&f, "ab", &f.a, "src/api.ts", "export function login(a, b) {}\nexport function log(x) {}\nexport const SEP = 1;\n");
    let n = news(&f, "ua");
    assert!(n.len() == 1 && n[0].1.contains("removed `export function list()`") && !n[0].1.contains("login"), "{n:?}");
}
