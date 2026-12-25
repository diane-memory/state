//! News about several agents changing one file: what it says must fit where they work (one folder,
//! copies of one branch, several branches), hold while it is shown, and be said once.

use crate::engine::Engine;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) struct Shop {
    pub engine: Arc<Engine>,
    pub tmp: PathBuf,
}

pub(crate) fn git(dir: &str, args: &[&str]) {
    let out = std::process::Command::new("git").arg("-C").arg(dir).args(["-c", "user.email=t@t", "-c", "user.name=t"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A repository on main with worktrees `w1` and `w2` on branches of the same names.
pub(crate) fn shop(name: &str) -> Shop {
    let tmp = crate::scratch::dir(&format!("overlap-{name}"));
    std::fs::create_dir_all(tmp.join("shop/src")).unwrap();
    let tmp = std::fs::canonicalize(&tmp).unwrap();
    let repo = tmp.join("shop").to_string_lossy().to_string();
    std::fs::write(tmp.join("shop/src/list.js"), "export const list = [];\n// one\n// two\n// three\n").unwrap();
    std::fs::write(tmp.join("shop/src/app.js"), "import { list } from './list.js';\nlist.push(1);\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "init"]);
    for w in ["w1", "w2"] {
        git(&repo, &["worktree", "add", "-q", &format!("../{w}"), "-b", w]);
    }
    Shop { engine: Engine::open(&tmp.join("data")).unwrap(), tmp }
}

impl Shop {
    pub fn dir(&self, folder: &str) -> String {
        self.tmp.join(folder).to_string_lossy().to_string()
    }
    /// One hook of a Codex session (which has no stale-file check of its own); what State adds.
    pub fn hook(&self, sid: &str, folder: &str, event: &str, mut body: Value) -> String {
        body["hook_event_name"] = json!(event);
        body["session_id"] = json!(sid);
        body["cwd"] = json!(self.dir(folder));
        let out = crate::hooks::handle(&self.engine, "codex", body.to_string().as_bytes());
        serde_json::from_str::<Value>(&out).ok().and_then(|v| v["hookSpecificOutput"]["additionalContext"].as_str().map(|s| s.to_string())).unwrap_or_default()
    }
    pub fn start(&self, sid: &str, folder: &str) {
        self.hook(sid, folder, "SessionStart", json!({}));
    }
    /// Append a line with the edit tool; everything State said before and after it.
    pub fn edit(&self, sid: &str, folder: &str, file: &str, line: &str) -> String {
        let p = Path::new(&self.dir(folder)).join(file);
        let input = json!({"file_path": p.to_string_lossy()});
        let before = self.hook(sid, folder, "PreToolUse", json!({"tool_name": "Edit", "tool_input": input}));
        std::fs::write(&p, format!("{}{line}\n", std::fs::read_to_string(&p).unwrap_or_default())).unwrap();
        before + &self.hook(sid, folder, "PostToolUse", json!({"tool_name": "Edit", "tool_input": input, "tool_response": {}}))
    }
    /// A shell command, run for real; everything State said before and after it.
    pub fn sh(&self, sid: &str, folder: &str, cmd: &str) -> String {
        let input = json!({"command": cmd});
        let before = self.hook(sid, folder, "PreToolUse", json!({"tool_name": "Bash", "tool_input": input}));
        let out = std::process::Command::new("sh").args(["-c", cmd]).current_dir(self.dir(folder)).envs([("GIT_AUTHOR_NAME", "t"), ("GIT_AUTHOR_EMAIL", "t@t"), ("GIT_COMMITTER_NAME", "t"), ("GIT_COMMITTER_EMAIL", "t@t")]).output().unwrap();
        assert!(out.status.success(), "{cmd}: {}", String::from_utf8_lossy(&out.stderr));
        before + &self.hook(sid, folder, "PostToolUse", json!({"tool_name": "Bash", "tool_input": input, "tool_response": {"stdout": ""}}))
    }
    pub fn open(&self) -> usize {
        self.engine.read(|s| s.conflicts.values().filter(|c| c.kind == "overlap" && c.status == "open").count())
    }
    pub fn scan(&self, folder: &str) {
        crate::scan::TestScanner::new().scan(&self.engine, &self.dir(folder));
    }
    /// Everything not delivered yet.
    pub fn pending(&self, sid: &str) -> Vec<String> {
        let me = crate::sessions::agent_id("codex", sid);
        self.engine.read(|s| s.pending_for(&me).iter().map(|n| n.text.clone()).collect())
    }
}

#[test]
fn in_one_folder_there_is_no_copy_to_pull() {
    let s = shop("folder");
    for sid in ["ana", "ben", "cleo"] {
        s.start(sid, "shop");
    }
    s.edit("ana", "shop", "src/list.js", "// ana");
    let ben = s.edit("ben", "shop", "src/list.js", "// ben");
    // the third editor joins a problem that is already open
    let cleo = s.edit("cleo", "shop", "src/list.js", "// cleo") + &s.pending("ana").join(" ");
    for said in [&ben, &cleo] {
        assert!(said.contains("in this same folder"), "{said}");
        assert!(!said.contains("pull") && !said.contains("branch") && !said.contains("their copy"), "{said}");
        assert_eq!(said.matches("also changed src/list.js").count(), if std::ptr::eq(said, &ben) { 1 } else { 2 }, "one fact, once: {said}");
    }
}

#[test]
fn a_folder_and_another_branch_are_both_named() {
    let s = shop("mixed");
    s.start("ana", "shop");
    s.start("ben", "shop");
    s.start("cleo", "w1");
    s.edit("cleo", "w1", "src/list.js", "// cleo");
    s.edit("ana", "shop", "src/list.js", "// ana");
    let said = s.edit("ben", "shop", "src/list.js", "// ben");
    assert!(said.contains("in this same folder") && said.contains("on another branch"), "{said}");
}

#[test]
fn a_change_that_is_gone_or_merged_is_no_warning() {
    let s = shop("gone");
    let mut scan = crate::scan::TestScanner::new();
    s.start("ana", "w1");
    s.start("ben", "w2");
    scan.scan(&s.engine, &s.dir("w1"));
    s.edit("ana", "w1", "src/list.js", "// ana");
    scan.scan(&s.engine, &s.dir("w1"));
    git(&s.dir("w1"), &["checkout", "-q", "--", "src/list.js"]);
    scan.scan(&s.engine, &s.dir("w1"));
    let said = s.edit("ben", "w2", "src/list.js", "// ben");
    assert!(!said.contains("list.js"), "ana took her edit back: {said}");
}

#[test]
fn an_overlap_stands_until_the_scan_has_seen_the_edit() {
    let s = shop("lag");
    let mut scan = crate::scan::TestScanner::new();
    s.start("ana", "w1");
    s.start("ben", "w2");
    scan.scan(&s.engine, &s.dir("w1"));
    scan.scan(&s.engine, &s.dir("w2"));
    s.edit("ana", "w1", "src/list.js", "// ana");
    s.edit("ben", "w2", "src/list.js", "// ben");
    assert_eq!(s.open(), 1);
    // the tick comes before the scanner
    s.engine.tick();
    assert_eq!(s.open(), 1, "both branches still change the file");
    assert!(s.pending("ana").iter().any(|t| t.contains("also changed src/list.js")), "{:?}", s.pending("ana"));
    // ana commits nothing and takes her edit back: over, and nobody needs to be told
    scan.scan(&s.engine, &s.dir("w1"));
    scan.scan(&s.engine, &s.dir("w2"));
    s.engine.tick();
    assert_eq!(s.open(), 1);
    git(&s.dir("w1"), &["checkout", "-q", "--", "src/list.js"]);
    scan.scan(&s.engine, &s.dir("w1"));
    s.engine.tick();
    assert_eq!(s.open(), 0);
    assert!(s.pending("ana").is_empty() && s.pending("ben").is_empty(), "{:?} {:?}", s.pending("ana"), s.pending("ben"));
}

#[test]
fn a_committed_file_is_no_longer_shared_work_in_its_folder() {
    let s = shop("settled");
    let mut scan = crate::scan::TestScanner::new();
    s.start("ana", "shop");
    s.start("ben", "shop");
    scan.scan(&s.engine, &s.dir("shop"));
    s.edit("ana", "shop", "src/list.js", "// ana");
    s.edit("ben", "shop", "src/list.js", "// ben");
    assert_eq!(s.open(), 1);
    scan.scan(&s.engine, &s.dir("shop"));
    s.engine.tick();
    assert_eq!(s.open(), 1, "both still have it changed");
    git(&s.dir("shop"), &["commit", "-qam", "both"]);
    scan.scan(&s.engine, &s.dir("shop"));
    s.engine.tick();
    assert_eq!(s.open(), 0);
}

#[test]
fn an_edit_that_was_committed_is_not_open_because_another_changes_the_file_now() {
    let s = shop("mine");
    let mut scan = crate::scan::TestScanner::new();
    s.start("ana", "shop");
    s.start("ben", "shop");
    scan.scan(&s.engine, &s.dir("shop"));
    s.edit("ana", "shop", "src/list.js", "// ana");
    s.sh("ana", "shop", "git commit -qam ana");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    scan.scan(&s.engine, &s.dir("shop"));
    // the file is changed in ana's folder again, but the change is ben's
    let ben = s.edit("ben", "shop", "src/list.js", "// ben");
    scan.scan(&s.engine, &s.dir("shop"));
    let ben = ben + &s.edit("ben", "shop", "src/list.js", "// ben again");
    assert!(!ben.contains("also changed"), "{ben}");
    assert!(s.pending("ana").is_empty() && s.open() == 0, "{:?}", s.pending("ana"));
}

#[test]
fn others_unfinished_edits_are_named_before_a_commit_takes_them() {
    let s = shop("commit");
    let mut scan = crate::scan::TestScanner::new();
    for (sid, dir) in [("ana", "shop"), ("ben", "shop"), ("cleo", "w1")] {
        s.start(sid, dir);
    }
    s.edit("ana", "shop", "src/app.js", "// ana");
    s.edit("ben", "shop", "src/list.js", "// ben");
    s.edit("cleo", "w1", "src/new.js", "// cleo");
    scan.scan(&s.engine, &s.dir("shop"));
    scan.scan(&s.engine, &s.dir("w1"));
    let ben = s.engine.read(|st| st.agent_label(&crate::sessions::agent_id("codex", "ben")));
    assert!(!s.sh("ana", "shop", "ls src").contains("Uncommitted"));
    let said = s.sh("ana", "shop", "git status --short");
    assert!(said.contains(&format!("Uncommitted in this folder and not yours: src/list.js ({ben}, ")), "{said}");
    assert!(!said.contains("app.js") && !said.contains("new.js"), "only others' edits, only in this folder: {said}");
    assert_eq!(said.matches("Uncommitted").count(), 1, "once: {said}");
    assert!(!s.sh("ana", "shop", "git add src/app.js").contains("Uncommitted"), "nothing new to say");
    // another file of ben's is news
    s.edit("ben", "shop", "src/more.js", "// ben");
    scan.scan(&s.engine, &s.dir("shop"));
    let said = s.sh("ana", "shop", "git commit -qm 'mine'");
    assert!(said.contains("src/more.js") && !said.contains("src/list.js"), "{said}");
    // the folder is the one the command works in
    assert!(!s.sh("cleo", "w1", "git status").contains("src/list.js"));
    let said = s.sh("cleo", "w1", "cd ../shop && git status");
    assert!(said.contains("src/list.js") && said.contains("src/more.js"), "{said}");
    // what is committed is nobody's unfinished work, whoever changes the file next
    std::thread::sleep(std::time::Duration::from_millis(1100));
    git(&s.dir("shop"), &["add", "-A"]);
    git(&s.dir("shop"), &["commit", "-qm", "ben"]);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    s.edit("ana", "shop", "src/list.js", "// ana");
    scan.scan(&s.engine, &s.dir("shop"));
    s.start("dora", "shop");
    let said = s.sh("dora", "shop", "git status");
    assert!(said.contains("src/list.js") && !said.contains(&ben), "{said}");
}

#[test]
fn a_test_that_fails_in_a_shared_folder_names_the_others_edits() {
    let s = shop("fail");
    let mut scan = crate::scan::TestScanner::new();
    s.start("ana", "shop");
    s.start("ben", "shop");
    // (an edit made a moment ago, which no scan has seen, is the likeliest reason)
    scan.scan(&s.engine, &s.dir("shop"));
    s.edit("ben", "shop", "src/list.js", "// ben");
    let failed = |sid: &str, cmd: &str| s.hook(sid, "shop", "PostToolUseFailure", json!({"tool_name": "Bash", "tool_input": {"command": cmd}, "error": "Exit code 1"}));
    assert!(!failed("ana", "grep -q x src/app.js").contains("Uncommitted"), "a search that finds nothing is no failed test");
    let said = failed("ana", "npm test 2>&1 | tail -5");
    assert!(said.contains("not yours: src/list.js") && said.contains("may be why this failed"), "{said}");
    assert!(!failed("ben", "npm test").contains("src/list.js"), "his own edit is not news to him");
    // the folder is the one the tests ran in
    s.start("cleo", "shop");
    let there = format!("cd {} && npm test", s.dir("w1"));
    assert!(!failed("cleo", &there).contains("Uncommitted"), "ben has nothing in w1");
    assert!(!failed("cleo", "cat > run.sh <<'EOF'\nnpm test\nEOF\nfalse").contains("Uncommitted"), "text written to a file is no command");
    assert!(failed("cleo", "CI=1 timeout -k 5 60 npm test").contains("src/list.js"));
}

#[test]
fn a_reader_hears_once_that_its_file_changed_until_it_reads_it_again() {
    let s = shop("reader");
    s.start("ana", "shop");
    s.start("ben", "shop");
    let read = |sid: &str| s.hook(sid, "shop", "PostToolUse", json!({"tool_name": "Read", "tool_input": {"file_path": s.tmp.join("shop/src/app.js").to_string_lossy()}, "tool_response": {}}));
    let made = || {
        let me = crate::sessions::agent_id("codex", "ben");
        s.engine.read(|st| st.notifications.values().filter(|n| n.agent == me && n.kind == "changed").count())
    };
    read("ben");
    std::thread::sleep(std::time::Duration::from_millis(5));
    s.edit("ana", "shop", "src/app.js", "// one");
    assert_eq!(made(), 1);
    assert!(s.hook("ben", "shop", "UserPromptSubmit", json!({"prompt": "go on"})).contains("app.js changed since you read it"));
    // (written to the log directly: hooks fold edits and reads that follow each other within seconds)
    let app = s.engine.read(|st| st.touches.keys().find(|r| r.ends_with("app.js")).cloned()).unwrap();
    let touch = |sid: &str, action: &str| {
        std::thread::sleep(std::time::Duration::from_millis(5));
        let agent = crate::sessions::agent_id("codex", sid);
        s.engine.commit(&agent, None, vec![crate::model::Body::Touched { agent: agent.clone(), resource: app.clone(), action: action.into(), worktree: Some(s.dir("shop")), file: None, via: "hook".into(), recalled: vec![] }]).unwrap();
    };
    touch("ana", "write");
    assert_eq!(made(), 1, "he knows, and has not looked since");
    touch("ben", "read");
    touch("ana", "write");
    assert_eq!(made(), 2, "he read it again, and it changed again");
}

#[test]
fn a_plan_in_one_folder_is_not_told_to_pull_and_an_overlap_says_what_for() {
    let s = shop("plan");
    s.start("ana", "shop");
    s.start("ben", "shop");
    s.start("cleo", "w1");
    let id = |sid: &str| crate::sessions::agent_id("codex", sid);
    let intend = |sid: &str, text: &str| crate::rpc::call(&s.engine, "intent.set", &json!({"agent": id(sid), "text": text, "resources": ["src/list.js"]})).unwrap();
    s.edit("ana", "shop", "src/list.js", "// ana");
    intend("ben", "sort the list");
    let said = s.pending("ben").join(" ");
    assert!(said.contains("Others on src/list.js") && said.contains("in this same folder") && !said.contains("Pull"), "{said}");
    intend("cleo", "drop the list");
    let said = s.pending("cleo").join(" ");
    assert!(said.contains("Others on src/list.js") && said.contains("Pull before you push"), "{said}");
    // the overlap says what the other's change is for
    let said = s.edit("cleo", "w1", "src/list.js", "// cleo") + &s.pending("ana").join(" ");
    assert!(said.contains("(doing \"drop the list\") also changed src/list.js on another branch"), "{said}");
}

/// Two copies that are on no branch have nothing to pull from each other.
#[test]
fn two_copies_on_no_branch_are_not_one_branch() {
    let s = shop("nowhere");
    for w in ["w1", "w2"] {
        git(&s.dir(w), &["checkout", "-q", "--detach"]);
    }
    s.start("ana", "w1");
    s.start("ben", "w2");
    s.edit("ana", "w1", "src/list.js", "// ana");
    let said = s.edit("ben", "w2", "src/list.js", "// ben") + &s.pending("ana").join(" ");
    assert!(said.contains("also changed src/list.js on another branch") && !said.contains("git pull"), "{said}");
}

#[test]
fn subagents_with_worktrees_of_their_own_hear_of_each_other() {
    // a member of the lead's family per folder: `a` and `b` have their own, `c` shares a's
    let s = shop("family");
    std::fs::write(s.tmp.join("w2/src/app.js"), "import { list } from './list.js';\nlist.push(2);\n").unwrap();
    let hook = |sub: &str, folder: &str, event: &str, tool: &str, file: &str| {
        let p = s.tmp.join(folder).join(file);
        s.hook("lead", folder, event, json!({"agent_id": sub, "agent_type": "coder", "tool_name": tool, "tool_input": {"file_path": p.to_string_lossy()}, "tool_response": {}}))
    };
    let told = |sub: &str, kind: &str| {
        let me = crate::sessions::agent_id("codex", &format!("lead/{sub}"));
        s.engine.read(|st| st.notifications.values().filter(|n| n.agent == me && n.kind == kind).map(|n| n.text.clone()).collect::<Vec<_>>())
    };
    s.start("lead", "shop");
    hook("b", "w2", "PostToolUse", "Edit", "src/app.js");
    hook("c", "w1", "PostToolUse", "Read", "src/app.js");
    // a's change of the API breaks what b builds on it, in another worktree
    std::fs::write(s.tmp.join("w1/src/list.js"), "export const items = [];\n").unwrap();
    hook("a", "w1", "PostToolUse", "Edit", "src/list.js");
    assert_eq!(told("b", "contract_changed").len(), 1, "{:?}", told("b", "contract_changed"));
    assert!(told("c", "contract_changed").is_empty(), "one folder, one task: they work together");
    // both create migration 0001
    for (sub, folder, name) in [("a", "w1", "0001_a.sql"), ("b", "w2", "0001_b.sql")] {
        std::fs::create_dir_all(s.tmp.join(folder).join("migrations")).unwrap();
        std::fs::write(s.tmp.join(folder).join("migrations").join(name), "select 1;\n").unwrap();
        hook(sub, folder, "PostToolUse", "Write", &format!("migrations/{name}"));
    }
    assert_eq!(told("b", "migration_number").len(), 1);
    // both change one file; c changes it beside a, in a's folder
    for (sub, folder) in [("c", "w1"), ("b", "w2")] {
        std::fs::write(s.tmp.join(folder).join("src/list.js"), format!("export const items = [];\n// {sub}\n")).unwrap();
        hook(sub, folder, "PostToolUse", "Edit", "src/list.js");
    }
    assert!(told("b", "overlap").iter().any(|t| t.contains("on another branch")), "{:?}", told("b", "overlap"));
    assert!(!told("a", "overlap").iter().chain(told("c", "overlap").iter()).any(|t| t.contains("in this same folder")));
}

#[test]
fn an_edit_that_takes_out_anothers_new_export_is_told_at_once() {
    let s = shop("lost");
    s.start("lead", "shop");
    let mut scan = crate::scan::TestScanner::new();
    scan.scan(&s.engine, &s.dir("shop"));
    let write = |sub: &str, text: &str| {
        let p = s.tmp.join("shop/src/list.js");
        std::fs::write(&p, text).unwrap();
        s.hook("lead", "shop", "PostToolUse", json!({"agent_id": sub, "agent_type": "coder", "tool_name": "Write", "tool_input": {"file_path": p.to_string_lossy()}, "tool_response": {}}))
    };
    let told = |sub: &str| {
        let me = crate::sessions::agent_id("codex", &format!("lead/{sub}"));
        s.engine.read(|st| st.notifications.values().filter(|n| n.agent == me && n.kind == "lost_work").map(|n| n.text.clone()).collect::<Vec<_>>())
    };
    // two subagents write the file from one reading: the second write drops what the first added
    write("a", "export const list = [];\nexport const cents = (d) => d * 100;\n");
    let said = write("b", "export const list = [];\nexport const dollars = (c) => c / 100;\n");
    assert!(said.contains("[act] Your edit of src/list.js took out `const cents`"), "{said}");
    assert!(told("a").iter().any(|t| t.contains("took out `const cents`, which you added there")), "{:?}", told("a"));
    // changing what another added is no loss, and what is committed is in git
    write("a", "export const list = [];\nexport const dollars = (c, d) => c / 100;\n");
    assert_eq!((told("a").len(), told("b").len()), (1, 1));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    git(&s.dir("shop"), &["commit", "-qam", "money"]);
    scan.scan(&s.engine, &s.dir("shop"));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    write("b", "export const list = [];\n");
    assert_eq!((told("a").len(), told("b").len()), (1, 1), "{:?}", told("b"));
}

#[test]
fn whoever_writes_over_anothers_new_file_is_told_at_once() {
    let s = shop("lost-file");
    let mut scan = crate::scan::TestScanner::new();
    s.start("ana", "shop");
    s.start("ben", "shop");
    scan.scan(&s.engine, &s.dir("shop"));
    let write = |sid: &str, text: &str| {
        let p = s.tmp.join("shop/src/money.js");
        std::fs::write(&p, text).unwrap();
        s.hook(sid, "shop", "PostToolUse", json!({"tool_name": "Write", "tool_input": {"file_path": p.to_string_lossy()}, "tool_response": {}}))
    };
    write("ana", "export const cents = (d) => d * 100;\n");
    scan.scan(&s.engine, &s.dir("shop"));
    let said = write("ben", "export const dollars = (c) => c / 100;\n");
    assert!(said.contains("[act] Your edit of src/money.js took out `const cents`"), "{said}");
    assert!(!said.contains("holds their edits"), "it does not: {said}");
    assert!(s.pending("ana").iter().any(|t| t.contains("took out `const cents`, which you added there")), "{:?}", s.pending("ana"));
    // what he takes out later may be his own
    let said = write("ben", "export const euros = 1;\n");
    assert!(!said.contains("took out"), "{said}");
}

#[test]
fn many_files_changed_in_copies_of_one_branch_are_one_line() {
    let s = shop("copies");
    for c in ["c1", "c2"] {
        let out = std::process::Command::new("git").args(["clone", "-q", "shop", c]).current_dir(&s.tmp).output().unwrap();
        assert!(out.status.success());
        s.start(c, c);
    }
    for f in ["src/list.js", "src/app.js", "src/new.js"] {
        s.edit("c1", "c1", f, "// one");
        s.edit("c2", "c2", f, "// two");
    }
    let me = crate::sessions::agent_id("codex", "c1");
    let said = s.hook("c1", "c1", "UserPromptSubmit", json!({"prompt": "go on"}));
    assert_eq!(said.matches("not pushed yet").count(), 1, "{said}");
    assert!(["src/list.js", "src/app.js", "src/new.js"].iter().all(|f| said.contains(f)) && said.contains("git pull --rebase"), "{said}");
    assert!(s.engine.read(|st| st.pending_for(&me).is_empty()), "all of it is delivered");
}

/// Files that others change on other branches matter at the merge: one line names them, each once per
/// quiet period, however many agents come to change them.
#[test]
fn files_changed_on_other_branches_are_one_line_and_once() {
    let s = shop("merges");
    let dir = s.dir("shop");
    git(&dir, &["worktree", "add", "-q", "../w3", "-b", "w3"]);
    for (sid, w) in [("ana", "w1"), ("ben", "w2"), ("cleo", "w3")] {
        s.start(sid, w);
    }
    s.edit("ana", "w1", "src/list.js", "// ana");
    s.edit("ana", "w1", "src/more.js", "// ana");
    s.edit("ben", "w2", "src/list.js", "// ben");
    s.edit("ben", "w2", "src/more.js", "// ben");
    crate::model::TEST_NOW.with(|t| t.set(Some(crate::model::now_ms() + 60_000)));
    let read = s.hook("ana", "w1", "PostToolUse", json!({"tool_name": "Read", "tool_input": {"file_path": s.tmp.join("w1/src/more.js").to_string_lossy()}, "tool_response": {}}));
    crate::model::TEST_NOW.with(|t| t.set(None));
    assert!(!read.contains("more.js"), "it is nothing for a step that only reads: {read}");
    let said = s.hook("ana", "w1", "UserPromptSubmit", json!({"prompt": "go on"}));
    assert_eq!(said.matches("\n[check]").count(), 1, "{said}");
    assert!(said.contains("on other branches: src/list.js (") && said.contains("src/more.js ("), "{said}");
    // one more who changes it is told of the others; to them that is nothing new
    let cleo = s.edit("cleo", "w3", "src/list.js", "// cleo");
    assert!(cleo.contains("also changed src/list.js on another branch"), "{cleo}");
    assert!(s.pending("ana").is_empty() && s.pending("ben").iter().all(|t| !t.contains("cleo")), "{:?} {:?}", s.pending("ana"), s.pending("ben"));
    // a change of its API waits for the next quiet period or prompt, as one line too
    std::fs::write(s.tmp.join("w2/src/list.js"), "export const lists = [];\n").unwrap();
    s.hook("ben", "w2", "PostToolUse", json!({"tool_name": "Edit", "tool_input": {"file_path": s.tmp.join("w2/src/list.js").to_string_lossy()}, "tool_response": {}}));
    assert_eq!(s.pending("ana").len(), 1, "{:?}", s.pending("ana"));
    let said = s.edit("ana", "w1", "src/list.js", "// ana again");
    assert!(!said.contains("list.js"), "{said}");
    let said = crate::rpc::call(&s.engine, "state.sync", &json!({"agent": crate::sessions::agent_id("codex", "ana")})).unwrap();
    assert!(said["text"].as_str().unwrap().contains("removed `export const list`"), "{said}");
}

#[test]
fn what_state_cannot_tell_is_no_news() {
    use crate::model::{Body, Conflict};
    let s = shop("unknown");
    s.start("ana", "w1");
    let me = crate::sessions::agent_id("codex", "ana");
    let c = Conflict { id: String::new(), key: "dep:x".into(), kind: "dependency".into(), severity: "high".into(), title: "x".into(), detail: String::new(), agents: vec![String::new(), me.clone()], resources: vec!["file:r/a.js".into(), "file:r/b.js".into()], refs: vec![], status: "open".into(), created: 0, resolved_by: None, resolution: None, resolved_at: None, check: None };
    s.engine.commit("test", None, vec![Body::ConflictOpened { conflict: c }]).unwrap();
    let id = s.engine.read(|st| st.conflicts.keys().next().cloned()).unwrap();
    let check = |verdict: &str| s.engine.commit("test", None, vec![Body::ConflictChecked { id: id.clone(), agent: me.clone(), verdict: verdict.into(), evidence: "uses `f`, which changed".into() }]).unwrap();
    check("unknown");
    assert!(s.pending("ana").is_empty(), "{:?}", s.pending("ana"));
    assert!(s.engine.read(|st| st.conflicts[&id].check.clone()).is_some_and(|c| c.contains("unknown")), "the problem says so");
    check("missing");
    assert_eq!(s.pending("ana").len(), 1);
}

/// Who shares a file with another in one folder hears too that somebody changes it on another branch.
#[test]
fn whoever_shares_a_folder_hears_of_a_change_on_another_branch() {
    let s = shop("folder-then-branch");
    for (sid, w) in [("ana", "w1"), ("ben", "w1"), ("cleo", "w2")] {
        s.start(sid, w);
    }
    s.edit("ana", "w1", "src/list.js", "// ana");
    s.edit("ben", "w1", "src/list.js", "// ben");
    s.hook("ana", "w1", "UserPromptSubmit", json!({"prompt": "go on"}));
    s.edit("cleo", "w2", "src/list.js", "// cleo");
    let n = s.pending("ana");
    assert!(n.iter().any(|t| t.contains("on another branch")), "{n:?}");
}

/// Everybody pushes to one long branch that is far ahead of main. A file that two copies changed is to
/// know while one of them has not pushed, never something for the human, and over once both have.
#[test]
fn copies_of_one_branch_are_done_when_both_have_pushed() {
    let t = crate::broken_test::team("one-branch", &["ana", "ben"]);
    t.git("ana", &["checkout", "-q", "-b", "wave"]);
    t.commit("ana", "wave");
    t.git("ana", &["push", "-q", "-u", "origin", "wave"]);
    t.git("ben", &["fetch", "-q"]);
    t.git("ben", &["checkout", "-q", "wave"]);
    let edit = |w: &str, text: &str| {
        let file = format!("{}/lib.rs", t.dir(w));
        std::fs::write(&file, text).unwrap();
        t.hook(w, "PostToolUse", serde_json::json!({"tool_name": "Write", "tool_use_id": w, "tool_input": {"file_path": file, "content": ""}, "tool_response": {}}));
        t.look(w);
    };
    let open = || {
        t.engine.tick_at(crate::model::now_ms() + 60_000);
        t.engine.read(|s| s.conflicts.values().filter(|c| c.status == "open" && c.kind == "overlap").count())
    };
    let send = |w: &str| {
        t.git(w, &["add", "-A"]);
        t.git(w, &["commit", "-qm", &format!("lib of {w}")]);
        t.git(w, &["pull", "-q", "--rebase", "-X", "theirs"]);
        t.git(w, &["push", "-q"]);
        t.look(w);
    };
    edit("ana", "pub fn a() {}\n");
    edit("ben", "pub fn b() {}\n");
    assert_eq!(open(), 1);
    assert!(crate::attention::all_items(&t.engine).iter().all(|i| i["kind"] != "Same file on several branches"), "nothing for the human to do");
    send("ana");
    assert_eq!(open(), 0, "only ben still has a change of his own");
    send("ben");
    assert_eq!(open(), 0);
}

/// Agents that never meet: the first has finished, and its change is only in its own copy. It is the
/// change that counts, not whether its author is still there.
#[test]
fn a_change_left_by_a_finished_session_is_told_to_the_next() {
    let s = shop("traces");
    let id = |sid: &str| crate::sessions::agent_id("codex", sid);
    let plan = |sid: &str| crate::rpc::call(&s.engine, "intent.set", &json!({"agent": id(sid), "text": "sort the list", "resources": ["src/list.js"]})).unwrap();
    let news = |sid: &str| crate::rpc::call(&s.engine, "state.sync", &json!({"agent": id(sid)})).unwrap()["text"].as_str().unwrap().to_string();
    let end = |sid: &str, folder: &str| s.hook(sid, folder, "SessionEnd", json!({}));
    s.start("ana", "w1");
    s.edit("ana", "w1", "src/list.js", "// four");
    s.scan("w1");
    end("ana", "w1");
    // the next one hears of it when it says what it will do, with a command that shows it
    s.start("ben", "w2");
    plan("ben");
    let said = news("ben");
    let show = format!("git -C {} diff HEAD -- src/list.js", s.dir("w1"));
    assert!(said.contains("codex · w1 changed src/list.js and has finished") && said.contains("not committed") && said.contains(&show), "{said}");
    let out = std::process::Command::new("sh").args(["-c", &show]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("+// four"));
    // once
    assert!(!s.edit("ben", "w2", "src/list.js", "// five").contains("has finished") && !news("ben").contains("has finished"));
    // committed, it is shown from its branch; to one that only edits, too
    git(&s.dir("w1"), &["commit", "-qam", "four"]);
    s.scan("w1");
    git(&s.dir("shop"), &["worktree", "add", "-q", "../w3", "-b", "w3"]);
    end("ben", "w2");
    git(&s.dir("w2"), &["checkout", "-q", "--", "."]);
    s.scan("w2");
    s.start("cleo", "w3");
    s.scan("w3");
    let said = s.edit("cleo", "w3", "src/list.js", "// six") + &news("cleo");
    assert!(said.contains("codex · w1 changed src/list.js and has finished") && said.contains("on w1 and not merged") && said.contains("`git show w1:src/list.js`"), "{said}");
    assert!(!said.contains("codex · w2 changed"), "that one was taken back: {said}");
    // merged, it is no trace any more
    end("cleo", "w3");
    git(&s.dir("w3"), &["checkout", "-q", "--", "."]);
    git(&s.dir("shop"), &["merge", "-q", "w1"]);
    for w in ["w1", "w3"] {
        s.scan(w);
    }
    git(&s.dir("w2"), &["merge", "-q", "main"]);
    s.scan("w2");
    s.start("dan", "w2");
    plan("dan");
    assert!(!news("dan").contains("has finished"), "{}", news("dan"));
}

/// A branch that is ahead by other commits is no trace in a file whose edit was taken back.
#[test]
fn an_edit_taken_back_leaves_no_trace() {
    let s = shop("taken-back");
    let mut scan = crate::scan::TestScanner::new();
    s.start("ana", "w1");
    scan.scan(&s.engine, &s.dir("w1"));
    s.edit("ana", "w1", "src/app.js", "// kept");
    git(&s.dir("w1"), &["commit", "-qam", "app"]);
    scan.scan(&s.engine, &s.dir("w1"));
    s.edit("ana", "w1", "src/list.js", "// four");
    scan.scan(&s.engine, &s.dir("w1"));
    git(&s.dir("w1"), &["checkout", "-q", "--", "src/list.js"]);
    scan.scan(&s.engine, &s.dir("w1"));
    s.hook("ana", "w1", "SessionEnd", json!({}));
    s.start("ben", "w2");
    let said = s.edit("ben", "w2", "src/list.js", "// five");
    assert!(!said.contains("has finished"), "{said}");
    assert!(s.edit("ben", "w2", "src/app.js", "// six").contains("codex · w1 changed src/app.js and has finished"));
}

/// Whoever plans to change a file and waits hears it when the other leaves with a change to it.
#[test]
fn who_plans_a_file_hears_what_the_other_left_in_it() {
    let s = shop("leaving");
    let id = |sid: &str| crate::sessions::agent_id("codex", sid);
    let news = |sid: &str| crate::rpc::call(&s.engine, "state.sync", &json!({"agent": id(sid)})).unwrap()["text"].as_str().unwrap().to_string();
    s.start("ana", "w1");
    s.start("ben", "w2");
    crate::rpc::call(&s.engine, "intent.set", &json!({"agent": id("ben"), "text": "sort the list", "resources": ["src/list.js"]})).unwrap();
    s.edit("ana", "w1", "src/list.js", "// four");
    s.scan("w1");
    news("ben");
    s.hook("ana", "w1", "SessionEnd", json!({}));
    let said = news("ben");
    assert!(said.contains("codex · w1 changed src/list.js and has finished"), "{said}");
}

impl Shop {
    /// The session reads the file in its own copy, with a command of its shell.
    pub fn reads(&self, sid: &str, folder: &str, file: &str) -> String {
        self.sh(sid, folder, &format!("cat {file}"))
    }
    /// The session commits a new body of `list.js`, which offers what it did before.
    fn rewrites_list(&self, sid: &str, folder: &str, line: &str) {
        self.edit(sid, folder, "src/list.js", line);
        self.sh(sid, folder, "git commit -qam list");
        self.scan(folder);
    }
}

const BUILDS: &str = "Your src/app.js builds on it";

/// Two worktrees; `ben` changes app.js, which imports list.js, and `ana` list.js.
pub(crate) fn neighbours(name: &str) -> Shop {
    let s = shop(name);
    s.start("ana", "w1");
    s.start("ben", "w2");
    s.scan("w1");
    s.scan("w2");
    s
}

#[test]
fn what_an_agent_builds_on_is_told_when_a_neighbour_commits_it() {
    let s = neighbours("ground");
    s.reads("ben", "w2", "src/list.js");
    s.edit("ben", "w2", "src/app.js", "// ben");
    s.edit("ana", "w1", "src/list.js", "// ana is at it");
    s.scan("w1");
    assert!(!s.pending("ben").join(" ").contains(BUILDS), "nothing is committed yet: {:?}", s.pending("ben"));
    s.sh("ana", "w1", "git commit -qam list");
    s.scan("w1");
    let said = s.edit("ben", "w2", "src/app.js", "// next");
    assert!(said.contains("codex · w1 committed src/list.js on w1, not merged into your copy") && said.contains(BUILDS) && said.contains("`git show w1:src/list.js`"), "{said}");
    // once, whatever comes on top; the command shows the last of it
    s.rewrites_list("ana", "w1", "// more");
    let more = s.reads("ben", "w2", "src/list.js") + &s.edit("ben", "w2", "src/app.js", "// again");
    assert!(!more.contains(BUILDS), "{more}");
    // nor of the next branch that changes the same file
    s.start("cleo", "shop");
    s.scan("shop");
    s.sh("cleo", "shop", "git checkout -q -b w3");
    s.rewrites_list("cleo", "shop", "// cleo");
    let more = s.edit("ben", "w2", "src/app.js", "// and again") + &s.pending("ben").join(" ");
    assert!(!more.contains(BUILDS), "{more}");
}

/// The next step is the last: it commits, or turns to State once more, and touches no file.
#[test]
fn what_waits_for_an_agent_goes_with_its_commit_and_its_calls_of_state() {
    for (name, last) in [("commit", "git add -A && git commit -qm app"), ("tell", "")] {
        let s = neighbours(&format!("ground-last-{name}"));
        s.reads("ben", "w2", "src/list.js");
        s.edit("ben", "w2", "src/app.js", "// ben");
        s.rewrites_list("ana", "w1", "// ana");
        assert!(!s.sh("ben", "w2", "true").contains(BUILDS), "a step on nothing waits");
        let said = match last {
            "" => s.hook("ben", "w2", "PostToolUse", json!({"tool_name": "mcp__state__state_tell", "tool_input": {}, "tool_response": {}})),
            cmd => s.sh("ben", "w2", cmd),
        };
        assert!(said.contains(BUILDS), "{name}: {said}");
    }
}

/// That a neighbour is done stands in the log, and those who build on its work hear it without asking.
#[test]
fn whoever_builds_on_a_neighbour_hears_that_it_has_finished() {
    let s = neighbours("ground-left");
    s.start("cleo", "shop");
    s.reads("ben", "w2", "src/list.js");
    s.edit("ben", "w2", "src/app.js", "// ben");
    s.rewrites_list("ana", "w1", "// ana");
    assert!(s.edit("ben", "w2", "src/app.js", "// heard").contains(BUILDS));
    let before = s.engine.version();
    s.hook("ana", "w1", "SessionEnd", json!({}));
    let said = s.edit("ben", "w2", "src/app.js", "// next");
    assert!(said.contains("codex · w1 has finished: src/list.js stays as it is on w1, and your src/app.js builds on it. Nobody is on src/list.js now."), "{said}");
    assert!(s.pending("cleo").is_empty(), "it builds on nothing of it: {:?}", s.pending("cleo"));
    // and when it asks: in the overview, and among the changes
    let ask = |method: &str, more: Value| {
        let mut p = json!({"agent": crate::sessions::agent_id("codex", "ben")});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        crate::rpc::call(&s.engine, method, &p).unwrap()["text"].as_str().unwrap().to_string()
    };
    let all = ask("state.overview", json!({}));
    assert!(all.contains("Finished in the last 2 hours:\n- codex · w1 on w1, ") && all.contains(": changed src/list.js"), "{all}");
    let since = ask("state.sync", json!({"since": before}));
    assert!(since.contains("codex · w1's session ended"), "{since}");
    // one that had not heard of the commit yet hears both in one line
    let s = neighbours("ground-left-both");
    s.reads("ben", "w2", "src/list.js");
    s.edit("ben", "w2", "src/app.js", "// ben");
    s.rewrites_list("ana", "w1", "// ana");
    s.hook("ana", "w1", "SessionEnd", json!({}));
    let said = s.edit("ben", "w2", "src/app.js", "// next");
    assert!(said.contains(BUILDS) && said.contains("Its session is over") && !said.contains("has finished"), "{said}");
}

/// An agent looks at one thing by itself: State cannot guess all it wants to know.
#[test]
fn an_agent_can_look_at_a_file_an_agent_a_branch_or_words() {
    let s = neighbours("look");
    let look = |sid: &str, about: &str| crate::rpc::call(&s.engine, "state.overview", &json!({"agent": crate::sessions::agent_id("codex", sid), "about": about})).unwrap()["text"].as_str().unwrap().to_string();
    assert!(look("ben", "list").contains("no agent changed it that State knows of.\nNobody else is on it now.\nBuilt on it: src/app.js."), "{}", look("ben", "list"));
    crate::rpc::call(&s.engine, "intent.set", &json!({"agent": crate::sessions::agent_id("codex", "ana"), "text": "keep the list sorted", "resources": ["src/list.js"]})).unwrap();
    s.edit("ana", "w1", "src/list.js", "// ana");
    s.scan("w1");
    let said = look("ben", "src/list.js");
    assert!(said.starts_with("src/list.js:\n- changed by codex · w1 on w1, just now, not committed; see it: `git -C ") && said.contains("On it now: codex · w1 (edits)."), "{said}");
    s.sh("ana", "w1", "git commit -qam 'Sort the list'");
    s.scan("w1");
    s.hook("ana", "w1", "SessionEnd", json!({}));
    // who made it, where it is, that nobody will change it, and what stands on it; by any of its names
    for called in ["src/list.js", "list.js", "list"] {
        let said = look("ben", called);
        assert!(said.contains("changed by codex · w1 on w1, just now, has finished, committed and not merged; see it: `git show w1:src/list.js`"), "{said}");
        assert!(said.contains("Nobody else is on it now.") && said.contains("Built on it: src/app.js."), "{said}");
    }
    for called in ["w1", "codex · w1"] {
        let said = look("ben", called);
        assert!(said.starts_with("codex · w1 on w1: finished just now.") && said.contains("- worked on \"keep the list sorted\"") && said.contains("- changed src/list.js") && said.contains("\"Sort the list\""), "{said}");
    }
    crate::rpc::call(&s.engine, "decision.record", &json!({"agent": crate::sessions::agent_id("codex", "ben"), "title": "Prices are in cents", "rationale": "no rounding", "scope": ["src/app.js"]})).unwrap();
    assert!(look("ben", "sort list").contains("commit ") && look("ben", "prices cents").contains("\"Prices are in cents\"") && look("ben", "app.js").contains("\"Prices are in cents\""), "{}", look("ben", "prices cents"));
    assert!(look("ben", "nonsense").starts_with("Nothing here goes by \"nonsense\""));
    // it is a look: nothing is marked as read, and it is short
    assert!(look("ben", "src/list.js").len() < 600, "{}", look("ben", "src/list.js").len());
}

/// Agents read a file before they announce that they change it: they are on it, not its readers.
#[test]
fn who_read_a_file_and_plans_to_change_it_is_on_it() {
    let s = neighbours("read-then-plan");
    let id = |sid: &str| crate::sessions::agent_id("codex", sid);
    let look = || crate::rpc::call(&s.engine, "state.overview", &json!({"agent": id("ben"), "about": "src/list.js"})).unwrap()["text"].as_str().unwrap().to_string();
    s.reads("ana", "w1", "src/list.js");
    assert!(look().contains("Nobody else is on it now."), "{}", look());
    crate::rpc::call(&s.engine, "intent.set", &json!({"agent": id("ana"), "text": "sort the list", "resources": ["src/list.js"]})).unwrap();
    assert!(look().contains("On it now: codex · w1 (plans to change)."), "{}", look());
    // it reads the file again while it works
    s.reads("ana", "w1", "src/list.js");
    assert!(look().contains("On it now: codex · w1 (plans to change)."), "{}", look());
}

/// A decision about a file concerns who is about to change what is built on it, though it read that first.
#[test]
fn a_decision_reaches_who_read_and_plans_to_change_what_builds_on_its_file() {
    let s = neighbours("decided-under-a-plan");
    let id = |sid: &str| crate::sessions::agent_id("codex", sid);
    s.reads("ana", "w1", "src/app.js");
    crate::rpc::call(&s.engine, "intent.set", &json!({"agent": id("ana"), "text": "show the list", "resources": ["src/app.js"]})).unwrap();
    crate::rpc::call(&s.engine, "decision.record", &json!({"agent": id("ben"), "title": "Lists are sorted by name", "rationale": "easy to find", "scope": ["src/list.js"]})).unwrap();
    let heard = s.engine.read(|st| st.notifications.values().any(|n| n.agent == id("ana") && n.text.contains("Lists are sorted by name")));
    assert!(heard, "the decision is not told");
}

/// Another project in the same workspace is none of its business.
#[test]
fn an_agent_looks_at_its_own_project_only() {
    let (s, other) = (shop("look-here"), crate::scratch::dir("look-there"));
    let there = std::fs::canonicalize(&other).unwrap().to_string_lossy().to_string();
    std::fs::write(other.join("secret.js"), "export const secret = 1;\n").unwrap();
    for a in [&["init", "-q", "-b", "main"][..], &["add", "."], &["commit", "-qm", "plan the merger"]] {
        git(&there, a);
    }
    s.start("ben", "w2");
    s.scan("w2");
    crate::hooks::handle(&s.engine, "codex", json!({"hook_event_name": "SessionStart", "session_id": "eve", "cwd": there}).to_string().as_bytes());
    crate::scan::TestScanner::new().scan(&s.engine, &there);
    let eve = crate::sessions::agent_id("codex", "eve");
    crate::rpc::call(&s.engine, "decision.record", &json!({"agent": eve, "title": "The merger is secret", "rationale": "x"})).unwrap();
    let name = s.engine.read(|st| st.agent_label(&eve));
    let look = |about: &str| crate::rpc::call(&s.engine, "state.overview", &json!({"agent": crate::sessions::agent_id("codex", "ben"), "about": about})).unwrap()["text"].as_str().unwrap().to_string();
    for about in ["secret.js", "secret", "merger", &name, &eve] {
        assert!(look(about).starts_with("Nothing here goes by"), "{about}: {}", look(about));
    }
}

/// Agents that split the work by branches call each other by these, also when one is gone.
#[test]
fn a_message_finds_an_agent_by_its_branch() {
    let s = shop("by-branch");
    git(&s.dir("w1"), &["checkout", "-qb", "events_agent"]);
    git(&s.dir("w2"), &["checkout", "-qb", "core_agent"]);
    let (ana, ben) = (crate::sessions::agent_id("codex", "ana"), crate::sessions::agent_id("codex", "ben"));
    s.start("ana", "w1");
    s.start("ben", "w2");
    s.scan("w1");
    s.scan("w2");
    let tell = |to: &str| crate::rpc::call(&s.engine, "note.send", &json!({"agent": ana, "to": to, "text": "until (-1), not (-1.0)"}));
    for to in ["core_agent", "core", &ben] {
        let said = tell(to).unwrap()["text"].as_str().unwrap().to_string();
        assert!(said.starts_with("Sent to codex · w2.") && !said.contains("ended"), "{to}: {said}");
    }
    let none = tell("timer").unwrap_err();
    assert!(none.contains("codex · w2 on core_agent"), "{none}");
    // gone, with a file nobody else is on
    s.edit("ben", "w2", "src/list.js", "// ben");
    s.hook("ben", "w2", "SessionEnd", json!({}));
    let said = tell("core_agent").unwrap()["text"].as_str().unwrap().to_string();
    assert!(said.contains("whose session ended") && said.contains("Nobody is on src/list.js now: if it is yours to change, change it yourself."), "{said}");
    s.edit("ana", "w1", "src/list.js", "// ana");
    let said = tell("core_agent").unwrap()["text"].as_str().unwrap().to_string();
    assert!(!said.contains("Nobody is on"), "{said}");
}

#[test]
fn what_an_agent_comes_to_build_on_was_committed_before() {
    // it reads first, then writes; the neighbour is long gone
    let s = neighbours("ground-late");
    s.rewrites_list("ana", "w1", "// ana");
    s.hook("ana", "w1", "SessionEnd", json!({}));
    assert!(!s.reads("ben", "w2", "src/list.js").contains(BUILDS));
    assert!(s.edit("ben", "w2", "src/app.js", "// ben").contains(BUILDS));
    // it writes first
    let s = neighbours("ground-read");
    s.rewrites_list("ana", "w1", "// ana");
    assert!(!s.edit("ben", "w2", "src/app.js", "// ben").contains(BUILDS));
    assert!(s.reads("ben", "w2", "src/list.js").contains(BUILDS));
}

#[test]
fn what_nobody_builds_on_is_told_to_nobody() {
    // it never looked at the file, or looks at both and changes neither
    let s = neighbours("ground-none");
    s.start("cleo", "shop");
    s.scan("shop");
    s.edit("ben", "w2", "src/app.js", "// ben");
    s.reads("cleo", "shop", "src/list.js src/app.js");
    s.rewrites_list("ana", "w1", "// ana");
    let said = s.edit("ben", "w2", "src/app.js", "// next") + &s.reads("cleo", "shop", "src/app.js") + &s.pending("cleo").join(" ");
    assert!(!said.contains("builds on"), "{said}");
    // it has the new version: merged, and read again
    let s = neighbours("ground-merged");
    s.rewrites_list("ana", "w1", "// ana");
    s.sh("ben", "w2", "git merge -q w1");
    s.scan("w2");
    let said = s.reads("ben", "w2", "src/list.js") + &s.edit("ben", "w2", "src/app.js", "// ben");
    assert!(!said.contains("builds on"), "{said}");
    // its own change of the same file is an overlap, told as one
    let s = neighbours("ground-both");
    s.reads("ben", "w2", "src/list.js");
    s.edit("ben", "w2", "src/app.js", "// ben");
    s.edit("ben", "w2", "src/list.js", "// ben");
    s.rewrites_list("ana", "w1", "// ana");
    let said = s.edit("ben", "w2", "src/app.js", "// next") + &s.pending("ben").join(" ");
    assert!(said.contains("also changed src/list.js") && !said.contains("builds on"), "{said}");
}

/// What the file offers changed: that news says more, and one is enough.
#[test]
fn a_changed_api_is_not_told_twice() {
    let s = neighbours("ground-api");
    s.reads("ben", "w2", "src/list.js");
    s.edit("ben", "w2", "src/app.js", "// ben");
    std::fs::write(Path::new(&s.dir("w1")).join("src/list.js"), "export const items = [];\n").unwrap();
    let input = json!({"file_path": format!("{}/src/list.js", s.dir("w1"))});
    s.hook("ana", "w1", "PostToolUse", json!({"tool_name": "Write", "tool_input": input, "tool_response": {}}));
    s.sh("ana", "w1", "git commit -qam items");
    s.scan("w1");
    let said = s.edit("ben", "w2", "src/app.js", "// next");
    assert!(said.contains("list.js") && !said.contains(BUILDS), "{said}");
}

/// A file the human froze is on hold, and who looks at it hears that and not that it is free.
#[test]
fn a_frozen_file_is_not_called_free() {
    let s = neighbours("frozen-look");
    let look = || crate::rpc::call(&s.engine, "state.overview", &json!({"agent": crate::sessions::agent_id("codex", "ben"), "about": "src/list.js"})).unwrap()["text"].as_str().unwrap().to_string();
    let file = s.engine.read(|st| st.agents[&crate::sessions::agent_id("codex", "ben")].repo.clone()).map(|r| crate::index::file_res(&r, "src/list.js")).unwrap();
    crate::rpc::call(&s.engine, "lock.freeze", &json!({"by": "human", "resources": [file], "reason": "release day"})).unwrap();
    assert!(look().contains("Your human froze it: \"release day\"") && !look().contains("Nobody else is on it"), "{}", look());
    // somebody at work on it all the same is named, too
    s.reads("ana", "w1", "src/list.js");
    crate::rpc::call(&s.engine, "intent.set", &json!({"agent": crate::sessions::agent_id("codex", "ana"), "text": "sort the list", "resources": ["src/list.js"]})).unwrap();
    assert!(look().contains("froze it") && look().contains("On it now: codex · w1 (plans to change)."), "{}", look());
}

/// A message by branch finds the agent that said it is on it, also before State has scanned its folder.
#[test]
fn an_agent_is_found_by_its_branch_before_the_first_scan() {
    let s = shop("early-branch");
    s.start("ben", "w2");
    s.engine.commit("test", None, vec![crate::model::Body::AgentSeen { agent: "codex-early".into(), kind: "codex".into(), name: "early".into(), session: "early".into(), cwd: "/elsewhere/copy".into(), worktree: Some("/elsewhere/copy".into()), repo: None, branch: Some("feature/pages".into()) }]).unwrap();
    assert_eq!(crate::rpc::resolve_agents(&s.engine, "feature/pages"), ["codex-early"]);
}

/// Who writes to an agent that is gone hears how many of its files are free, all of them counted.
#[test]
fn all_free_files_are_counted() {
    let s = neighbours("many-free");
    for i in 0..15 {
        s.edit("ana", "w1", &format!("src/part{i}.js"), "export const part = 1;");
    }
    s.hook("ana", "w1", "SessionEnd", json!({}));
    let sent = crate::rpc::call(&s.engine, "note.send", &json!({"agent": crate::sessions::agent_id("codex", "ben"), "to": crate::sessions::agent_id("codex", "ana"), "text": "is part3 done?"})).unwrap()["text"].to_string();
    assert!(sent.contains("and 12 more now"), "{sent}");
}

/// A stated plan stands "until the agent states another or its session goes quiet": a step in its own
/// to-do list, or a "go on" of its human, does not end it.
#[test]
fn a_stated_plan_outlives_a_to_do_list_and_a_go_on() {
    let steps = [("PostToolUse", json!({"tool_name": "update_plan", "tool_use_id": "p", "tool_input": {"plan": [{"step": "sort", "status": "pending"}]}})), ("UserPromptSubmit", json!({"prompt": "yes, go on"}))];
    let mut silent = vec![];
    for (event, step) in steps {
        let s = shop(&format!("plan-{event}"));
        let id = |sid: &str| crate::sessions::agent_id("codex", sid);
        let news = |sid: &str| crate::rpc::call(&s.engine, "state.sync", &json!({"agent": id(sid)})).unwrap()["text"].as_str().unwrap().to_string();
        s.start("ana", "w1");
        s.start("ben", "w2");
        crate::rpc::call(&s.engine, "intent.set", &json!({"agent": id("ben"), "text": "sort the list", "resources": ["src/list.js"]})).unwrap();
        s.hook("ben", "w2", event, step);
        s.edit("ana", "w1", "src/list.js", "// four");
        s.scan("w1");
        news("ben");
        s.hook("ana", "w1", "SessionEnd", json!({}));
        if !news("ben").contains("codex · w1 changed src/list.js and has finished") {
            silent.push(event);
        }
    }
    assert!(silent.is_empty(), "ben plans to change what ana left, and was not told after: {silent:?}");
}
