//! News about several agents changing one file: what it says must fit where they work (one folder,
//! copies of one branch, several branches), hold while it is shown, and be said once.

use crate::engine::Engine;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct Shop {
    engine: Arc<Engine>,
    tmp: PathBuf,
}

fn git(dir: &str, args: &[&str]) {
    let out = std::process::Command::new("git").arg("-C").arg(dir).args(["-c", "user.email=t@t", "-c", "user.name=t"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A repository on main with worktrees `w1` and `w2` on branches of the same names.
fn shop(name: &str) -> Shop {
    let tmp = std::env::temp_dir().join(format!("state-overlap-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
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
    fn dir(&self, folder: &str) -> String {
        self.tmp.join(folder).to_string_lossy().to_string()
    }
    /// One hook of a Codex session (which has no stale-file check of its own); what State adds.
    fn hook(&self, sid: &str, folder: &str, event: &str, mut body: Value) -> String {
        body["hook_event_name"] = json!(event);
        body["session_id"] = json!(sid);
        body["cwd"] = json!(self.dir(folder));
        let out = crate::hooks::handle(&self.engine, "codex", body.to_string().as_bytes());
        serde_json::from_str::<Value>(&out).ok().and_then(|v| v["hookSpecificOutput"]["additionalContext"].as_str().map(|s| s.to_string())).unwrap_or_default()
    }
    fn start(&self, sid: &str, folder: &str) {
        self.hook(sid, folder, "SessionStart", json!({}));
    }
    /// Append a line with the edit tool; everything State said before and after it.
    fn edit(&self, sid: &str, folder: &str, file: &str, line: &str) -> String {
        let p = Path::new(&self.dir(folder)).join(file);
        let input = json!({"file_path": p.to_string_lossy()});
        let before = self.hook(sid, folder, "PreToolUse", json!({"tool_name": "Edit", "tool_input": input}));
        std::fs::write(&p, format!("{}{line}\n", std::fs::read_to_string(&p).unwrap_or_default())).unwrap();
        before + &self.hook(sid, folder, "PostToolUse", json!({"tool_name": "Edit", "tool_input": input, "tool_response": {}}))
    }
    fn open(&self) -> usize {
        self.engine.read(|s| s.conflicts.values().filter(|c| c.kind == "overlap" && c.status == "open").count())
    }
    /// Everything not delivered yet.
    fn pending(&self, sid: &str) -> Vec<String> {
        let me = crate::hooks::agent_id("codex", sid);
        self.engine.read(|s| s.pending_for(&me).iter().map(|n| n.text.clone()).collect())
    }
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp);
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
    let mut scan = crate::git::TestScanner::new();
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
    let mut scan = crate::git::TestScanner::new();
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
    let mut scan = crate::git::TestScanner::new();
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
