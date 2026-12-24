//! Whoever changes what a file offers hears that code on a branch nobody merged builds on it, though
//! whoever wrote that code is gone; and hears nothing when the two have nothing to do with each other.

use crate::overlap_test::{git, neighbours, Shop};
use serde_json::{json, Value};
use std::path::Path;

/// What every such line says.
const USED: &str = "not merged into your copy. It uses";

const TWO: &str = "export function total(list) {\n  return list.length;\n}\nexport function first(list) {\n  return list[0];\n}\n";
const SUM: &str = "import { total } from './count.js';\nexport const sum = total([1, 2]);\n";

/// `ana` works in w1, `ben` in w2; both have count.js, which offers `total` and `first`.
fn shop(name: &str) -> Shop {
    let s = neighbours(&format!("builton-{name}"));
    for w in ["shop", "w1", "w2"] {
        if w == "shop" {
            put(&s, w, "src/count.js", TWO);
            git(&s.dir(w), &["add", "."]);
            git(&s.dir(w), &["commit", "-qm", "count"]);
        } else {
            git(&s.dir(w), &["merge", "-q", "main"]);
        }
        s.scan(w);
    }
    s
}

fn put(s: &Shop, folder: &str, file: &str, text: &str) {
    std::fs::write(Path::new(&s.dir(folder)).join(file), text).unwrap();
}

/// The session writes the whole file with its tool; what State says to that.
fn write(s: &Shop, sid: &str, folder: &str, file: &str, text: &str) -> String {
    let input = json!({"file_path": format!("{}/{file}", s.dir(folder))});
    let before = s.hook(sid, folder, "PreToolUse", json!({"tool_name": "Write", "tool_input": input}));
    put(s, folder, file, text);
    before + &s.hook(sid, folder, "PostToolUse", json!({"tool_name": "Write", "tool_input": input, "tool_response": {}}))
}

/// The session writes the file, commits all it has and is gone.
fn leaves(s: &Shop, sid: &str, folder: &str, file: &str, text: &str) {
    write(s, sid, folder, file, text);
    s.sh(sid, folder, "git add -A && git commit -qm work");
    s.scan(folder);
    s.hook(sid, folder, "SessionEnd", json!({}));
}

fn asks(s: &Shop, sid: &str, folder: &str, prompt: &str) -> String {
    s.hook(sid, folder, "UserPromptSubmit", json!({"prompt": prompt}))
}

fn id(sid: &str) -> String {
    crate::sessions::agent_id("codex", sid)
}

/// The recorded case: the first look at the file, half a minute before the end, is early enough.
#[test]
fn whoever_reads_a_file_to_change_it_hears_what_is_built_on_it() {
    let s = shop("read");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    asks(&s, "ben", "w2", "Rename `count.total` to `count.size`. Remove the old name completely.");
    let said = s.reads("ben", "w2", "src/count.js");
    assert!(said.contains("[fyi] codex · w1, which has finished, committed src/sum.js on w1, not merged into your copy. It uses `total` of src/count.js.") && said.contains("`git show w1:src/sum.js`") && said.contains("nobody will change it there. So bring that branch into yours"), "{said}");
    // it knows, and is not told again when it does what it was asked to
    let more = write(&s, "ben", "w2", "src/count.js", &TWO.replace("total", "size")) + &s.sh("ben", "w2", "git commit -qam rename");
    s.scan("w2");
    let more = more + &s.sh("ben", "w2", "true") + &s.pending("ben").join(" ");
    assert!(!more.contains(USED), "{more}");
}

#[test]
fn whoever_removes_a_name_hears_what_uses_it_elsewhere() {
    let s = shop("rename");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    let said = write(&s, "ben", "w2", "src/count.js", &TWO.replace("total", "size"));
    assert!(said.contains("[check] codex · w1, which has finished, committed src/sum.js on w1, not merged into your copy. It uses `total` of src/count.js, which you removed") && said.contains("`git show w1:src/sum.js`"), "{said}");
    let more = s.edit("ben", "w2", "src/count.js", "// more") + &s.pending("ben").join(" ");
    assert!(!more.contains(USED), "once: {more}");
}

/// Recorded in the history of a real project: of two new files the line showed the one the change is
/// nothing to.
#[test]
fn of_several_files_the_line_names_those_that_break() {
    let s = shop("which-file");
    put(&s, "w1", "src/head.js", "import { first } from './count.js';\nexport const head = first([1]);\n");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    let said = write(&s, "ben", "w2", "src/count.js", &TWO.replace("total", "size"));
    assert!(said.contains("committed src/sum.js on w1") && said.contains("`git show w1:src/sum.js`") && !said.contains("head.js"), "{said}");
}

/// A Python test that puts a stand-in in the place of a function names it in a text: it breaks when the name goes, and
/// is nothing to a function that only changes.
#[test]
fn whoever_removes_a_name_hears_of_a_test_that_patches_it() {
    let mail = "def send(to: str) -> None:\n    pass\n\ndef other() -> int:\n    return 1\n";
    for (case, new, told) in [("gone", mail.replace("def send(", "def deliver("), true), ("changed", mail.replace("to: str)", "to: str, copy: str)"), false)] {
        let s = shop(&format!("patched-{case}"));
        for (file, text) in [("shop/__init__.py", ""), ("shop/mail.py", mail)] {
            std::fs::create_dir_all(Path::new(&s.dir("shop")).join("shop")).unwrap();
            put(&s, "shop", file, text);
        }
        git(&s.dir("shop"), &["add", "."]);
        git(&s.dir("shop"), &["commit", "-qm", "mail"]);
        for w in ["w1", "w2"] {
            git(&s.dir(w), &["merge", "-q", "main"]);
            s.scan(w);
        }
        leaves(&s, "ana", "w1", "test_mail.py", "from unittest.mock import patch\n\ndef test_other():\n    with patch(\"shop.mail.send\"):\n        pass\n");
        let said = write(&s, "ben", "w2", "shop/mail.py", &new);
        assert_eq!(said.contains("It uses `send` of shop/mail.py, which you removed: merged, the two break."), told, "{case}: {said}");
        assert_eq!(said.contains(USED), told, "{case}: {said}");
    }
}

/// Another parameter may be one that the caller can leave out, or need not mind.
#[test]
fn whoever_changes_a_name_is_not_told_that_it_is_gone() {
    let s = shop("signature");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    let said = write(&s, "ben", "w2", "src/count.js", &TWO.replace("total(list)", "total(list, by)"));
    assert!(said.contains("[check]") && said.contains("It uses `total` of src/count.js, which you changed: merged, the two may not fit."), "{said}");
}

/// Nor of a member: the type is there, with another shape.
#[test]
fn a_changed_member_is_not_called_removed() {
    let s = shop("member");
    let plan = "export interface Plan {\n  open(id: string): number;\n}\n";
    put(&s, "shop", "src/plan.ts", plan);
    git(&s.dir("shop"), &["add", "."]);
    git(&s.dir("shop"), &["commit", "-qm", "plan"]);
    for w in ["w1", "w2"] {
        git(&s.dir(w), &["merge", "-q", "main"]);
        s.scan(w);
    }
    leaves(&s, "ana", "w1", "src/use.ts", "import { Plan } from './plan';\nexport const use = (p: Plan) => p.open('a');\n");
    let said = write(&s, "ben", "w2", "src/plan.ts", &plan.replace("id: string", "id: number"));
    assert!(said.contains("[check]") && said.contains("which you changed: merged, the two may not fit."), "{said}");
}

/// A Go file imports a package, not a file, and takes what is in its own without a word.
#[test]
fn a_go_package_is_what_its_files_offer() {
    let s = shop("go");
    let store = "package store\n\nfunc Open(name string) int { return len(name) }\n\nfunc Size() int { return 0 }\n";
    for d in ["store", "cmd"] {
        std::fs::create_dir_all(Path::new(&s.dir("shop")).join(d)).unwrap();
    }
    put(&s, "shop", "go.mod", "module example.com/shop\n\ngo 1.22\n");
    put(&s, "shop", "store/store.go", store);
    put(&s, "shop", "cmd/main.go", "package main\n\nfunc main() {}\n");
    git(&s.dir("shop"), &["add", "."]);
    git(&s.dir("shop"), &["commit", "-qm", "store"]);
    for w in ["w1", "w2"] {
        git(&s.dir(w), &["merge", "-q", "main"]);
        s.scan(w);
    }
    leaves(&s, "ana", "w1", "cmd/open.go", "package main\n\nimport \"example.com/shop/store\"\n\nvar n = store.Open(\"a\")\n");
    let said = write(&s, "ben", "w2", "store/store.go", &store.replace("Open", "Load"));
    assert!(said.contains("committed cmd/open.go on w1") && said.contains("It uses `Open` of store/store.go, which you removed"), "{said}");
}

/// A shell writes the file, and State sees it a moment after the step: the next one brings it,
/// whatever it is about.
#[test]
fn a_rename_by_the_shell_is_answered_at_the_next_step() {
    let s = shop("shell");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    s.sh("ben", "w2", "sed -i.bak s/total/size/ src/count.js && rm src/count.js.bak");
    s.scan("w2");
    let said = s.sh("ben", "w2", "true");
    assert!(said.contains(USED) && said.contains("which you removed"), "{said}");
}

/// What a function does changed, and nothing in its declaration shows it.
#[test]
fn a_change_the_declaration_does_not_show_is_to_know() {
    let s = shop("body");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    let said = write(&s, "ben", "w2", "src/count.js", &TWO.replace("list.length", "list ? list.length : null"));
    assert!(said.contains("[fyi] codex · w1, which has finished,") && said.contains("It uses `total` of src/count.js."), "{said}");
    assert!(!said.contains("which you"), "{said}");
    // the name goes after that: it was told what uses it
    let more = write(&s, "ben", "w2", "src/count.js", &TWO.replace("total", "size"));
    assert!(!more.contains(USED), "{more}");
    // what it was not told is another matter
    let s = shop("body-then-name");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    write(&s, "ben", "w2", "src/count.js", &TWO.replace("list.length", "0"));
    s.start("cleo", "shop");
    git(&s.dir("shop"), &["checkout", "-qb", "w3"]);
    leaves(&s, "cleo", "shop", "src/head.js", "import { first } from './count.js';\nexport const head = first([1]);\n");
    let said = write(&s, "ben", "w2", "src/count.js", &TWO.replace("first", "head"));
    assert!(said.contains("src/head.js on w3") && said.contains("It uses `first`") && !said.contains("src/sum.js"), "{said}");
}

#[test]
fn whoever_plans_to_change_a_file_or_claims_it_hears_it() {
    for how in ["intent.set", "claim.acquire"] {
        let s = shop(how);
        leaves(&s, "ana", "w1", "src/sum.js", SUM);
        let mine = json!({"agent": id("ben"), "text": "count better", "reason": "count better", "resources": ["src/count.js"], "resource": "src/count.js"});
        crate::rpc::call(&s.engine, how, &mine).unwrap();
        let said = s.hook("ben", "w2", "PostToolUse", json!({"tool_name": "mcp__state__state_intend", "tool_input": {}, "tool_response": {}}));
        assert!(said.contains("[fyi]") && said.contains(USED), "{how}: {said}");
    }
}

/// The neighbour is there and at work: it is said, and the change is not told of twice.
#[test]
fn an_author_who_is_still_there_is_said_to_be_at_work() {
    let s = shop("live");
    write(&s, "ana", "w1", "src/sum.js", SUM);
    s.sh("ana", "w1", "git add -A && git commit -qm work");
    s.scan("w1");
    let said = write(&s, "ben", "w2", "src/count.js", &TWO.replace("total", "size"));
    assert!(said.contains("codex · w1, which is at work, committed src/sum.js on w1") && said.contains("They will be told."), "{said}");
    assert!(!said.contains("Your change to src/count.js affects"), "one line says it: {said}");
    assert!(s.pending("ana").join(" ").contains("changed the public API of src/count.js"), "{:?}", s.pending("ana"));
}

/// It has waited for its human for three hours, and no news of a change reaches it any more.
#[test]
fn an_author_who_is_not_told_is_not_said_to_be() {
    let s = shop("idle");
    let now = crate::model::now_ms();
    crate::model::TEST_NOW.with(|t| t.set(Some(now - 3 * 3_600_000)));
    write(&s, "ana", "w1", "src/sum.js", SUM);
    s.sh("ana", "w1", "git add -A && git commit -qm work");
    s.scan("w1");
    s.hook("ana", "w1", "Stop", json!({}));
    crate::model::TEST_NOW.with(|t| t.set(None));
    let said = write(&s, "ben", "w2", "src/count.js", &TWO.replace("total", "size"));
    assert!(said.contains(USED) && s.pending("ana").is_empty(), "{said} {:?}", s.pending("ana"));
    assert!(!said.contains("is at work") && !said.contains("They will be told."), "{said}");
    assert!(said.contains("which has stopped for now,") && said.contains("They are not told of it: tell them with state_tell."), "{said}");
}

/// The neighbour committed after the change, and left: the commit is the last chance to say it.
#[test]
fn whoever_commits_a_change_hears_what_came_to_use_it_since() {
    let s = shop("since");
    write(&s, "ben", "w2", "src/count.js", &TWO.replace("total", "size"));
    s.scan("w2");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    s.sh("ben", "w2", "git commit -qam rename");
    s.scan("w2");
    let said = s.sh("ben", "w2", "true");
    assert!(said.contains(USED), "{said}");
}

// ---------------------------------------------------------------- the harmless twins

/// Everything `ben` hears when he renames `total`, then edits and commits.
fn renames(s: &Shop) -> String {
    asks(s, "ben", "w2", "Rename `count.total` to `count.size`.");
    let said = s.reads("ben", "w2", "src/count.js") + &write(s, "ben", "w2", "src/count.js", &TWO.replace("total", "size"));
    s.scan("w2");
    let said = said + &s.sh("ben", "w2", "git commit -qam rename");
    s.scan("w2");
    said + &s.sh("ben", "w2", "true") + &s.pending("ben").join(" ")
}

#[test]
fn code_that_does_not_use_the_name_is_no_news() {
    // another file altogether, one that has a word like it, and one that uses the other name
    for (name, text) in [("none", "export const sum = 1;\n"), ("word", "const total = 1;\nexport const sum = total;\n"), ("other", "import { first } from './count.js';\nexport const sum = first([1]);\n")] {
        let s = shop(&format!("not-{name}"));
        leaves(&s, "ana", "w1", "src/sum.js", text);
        let said = renames(&s);
        assert!(!said.contains(USED), "{name}: {said}");
    }
}

#[test]
fn code_that_is_in_the_copy_already_is_no_news() {
    // a file that used it before, changed on the branch in something else
    let s = shop("known");
    let input = "import { total } from './count.js';\nexport const page = total([]);\n";
    put(&s, "w2", "src/page.js", input);
    git(&s.dir("w2"), &["add", "."]);
    git(&s.dir("w2"), &["commit", "-qm", "page"]);
    git(&s.dir("w1"), &["merge", "-q", "w2"]);
    s.scan("w1");
    s.scan("w2");
    leaves(&s, "ana", "w1", "src/page.js", &format!("{input}// ana\n"));
    let said = renames(&s);
    assert!(!said.contains(USED), "{said}");
    // nor when he adapts it in the same command that renames
    let s = shop("known-adapted");
    put(&s, "shop", "src/page.js", input);
    git(&s.dir("shop"), &["add", "."]);
    git(&s.dir("shop"), &["commit", "-qm", "page"]);
    for w in ["w1", "w2"] {
        git(&s.dir(w), &["merge", "-q", "main"]);
        s.scan(w);
    }
    leaves(&s, "ana", "w1", "src/page.js", &format!("{input}// ana\n"));
    s.sh("ben", "w2", "sed -i.bak s/total/size/ src/count.js src/page.js && rm src/*.bak");
    s.scan("w2");
    let said = s.sh("ben", "w2", "git commit -qam rename");
    s.scan("w2");
    let said = said + &s.sh("ben", "w2", "true");
    assert!(!said.contains(USED), "{said}");
    // nor what he merged
    let s = shop("has-it");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    s.sh("ben", "w2", "git merge -q w1");
    s.scan("w2");
    let said = renames(&s);
    assert!(!said.contains(USED), "{said}");
}

#[test]
fn what_was_merged_or_is_old_or_not_committed_is_no_news() {
    let s = shop("landed");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    git(&s.dir("shop"), &["merge", "-q", "--no-ff", "-m", "land", "w1"]);
    s.scan("w1");
    s.scan("shop");
    let said = renames(&s);
    assert!(!said.contains(USED), "merged: {said}");
    let s = shop("old");
    write(&s, "ana", "w1", "src/sum.js", SUM);
    s.sh("ana", "w1", "git add -A && git commit -qm work --date='2 days ago'");
    s.scan("w1");
    s.hook("ana", "w1", "SessionEnd", json!({}));
    let said = renames(&s);
    assert!(!said.contains(USED), "old: {said}");
    let s = shop("dirty");
    write(&s, "ana", "w1", "src/sum.js", SUM);
    s.scan("w1");
    s.hook("ana", "w1", "SessionEnd", json!({}));
    let said = renames(&s);
    assert!(!said.contains(USED), "not committed: {said}");
}

#[test]
fn who_only_looks_and_the_authors_own_family_hear_nothing() {
    let s = shop("looks");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    asks(&s, "ben", "w2", "Explain how the shop counts.");
    let said = s.reads("ben", "w2", "src/count.js") + &s.edit("ben", "w2", "src/app.js", "// ben") + &s.pending("ben").join(" ");
    assert!(!said.contains(USED), "{said}");
    // a subagent of ben's own session wrote it, in a copy of its own
    let s = shop("family");
    s.hook("ana", "w1", "SessionEnd", json!({}));
    let sub = |event: &str, v: Value| {
        let mut v = v;
        v["agent_id"] = json!("helper");
        s.hook("ben", "w1", event, v)
    };
    put(&s, "w1", "src/sum.js", SUM);
    sub("PostToolUse", json!({"tool_name": "Write", "tool_input": {"file_path": format!("{}/src/sum.js", s.dir("w1"))}, "tool_response": {}}));
    let commit = json!({"command": "git add -A && git commit -qm work"});
    sub("PreToolUse", json!({"tool_name": "Bash", "tool_input": commit}));
    git(&s.dir("w1"), &["add", "-A"]);
    git(&s.dir("w1"), &["commit", "-qm", "work"]);
    sub("PostToolUse", json!({"tool_name": "Bash", "tool_input": commit, "tool_response": {}}));
    s.scan("w1");
    assert!(s.engine.read(|st| st.commits.iter().any(|c| c.agent.as_deref().is_some_and(|a| st.same_family(a, &id("ben"))))));
    sub("SubagentStop", json!({}));
    let said = renames(&s);
    assert!(!said.contains(USED), "{said}");
}

/// Many branches build on one file: that is one line, and a short one.
#[test]
fn many_branches_are_one_line() {
    let s = shop("many");
    for i in 0..12 {
        let w = format!("b{i}");
        git(&s.dir("shop"), &["worktree", "add", "-q", &format!("../{w}"), "-b", &w]);
        s.start(&w, &w);
        s.scan(&w);
        leaves(&s, &w, &w, &format!("src/sum{i}.js"), SUM);
    }
    let said = write(&s, "ben", "w2", "src/count.js", &TWO.replace("total", "size"));
    assert_eq!(said.matches(USED).count(), 1, "{said}");
    assert!(said.contains("So does code on 11 more branches: ") && said.contains(" and 8 more."), "{said}");
    assert!(said.len() < 1_200, "{} {said}", said.len());
    let more = s.edit("ben", "w2", "src/count.js", "// more") + &s.pending("ben").join(" ");
    assert!(!more.contains(USED), "{more}");
}

/// Found by a replay of the recorded runs: whoever only uses a function that a neighbour changed, with
/// its tests, hears of the change, and not that those tests use it.
#[test]
fn a_branch_that_changed_the_file_itself_fits_its_own_version() {
    let s = shop("own-version");
    write(&s, "ana", "w1", "src/count.js", &TWO.replace("list.length", "list ? list.length : null"));
    leaves(&s, "ana", "w1", "src/count.test.js", SUM);
    asks(&s, "ben", "w2", "Add src/page.js. Take the number from the existing `count.total`.");
    let said = s.reads("ben", "w2", "src/count.js");
    assert!(!said.contains(USED), "{said}");
    let said = write(&s, "ben", "w2", "src/page.js", SUM);
    assert!(said.contains("committed src/count.js on w1") && said.contains("Your src/page.js builds on it"), "{said}");
}

/// And one line about a file does not use up the other.
#[test]
fn that_something_builds_on_a_file_does_not_hide_that_it_changed() {
    let s = shop("both");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    s.start("cleo", "shop");
    git(&s.dir("shop"), &["checkout", "-qb", "w3"]);
    leaves(&s, "cleo", "shop", "src/count.js", &TWO.replace("list.length", "list ? list.length : null"));
    asks(&s, "ben", "w2", "Add src/page.js. Take the number from the existing `count.total`.");
    assert!(s.reads("ben", "w2", "src/count.js").contains(USED));
    let said = write(&s, "ben", "w2", "src/page.js", SUM) + &s.reads("ben", "w2", "src/count.js");
    assert!(said.contains("committed src/count.js on w3") && said.contains("Your src/page.js builds on it"), "{said}");
}

/// Of many files only the first are worth a line; what breaks always is.
#[test]
fn an_agent_that_changes_many_files_hears_of_the_first_and_of_each_break() {
    let s = shop("cap");
    let part = |i: usize| format!("export function part{i}() {{\n  return {i};\n}}\n");
    for i in 0..4 {
        put(&s, "shop", &format!("src/part{i}.js"), &part(i));
        put(&s, "w1", &format!("src/use{i}.js"), &format!("import {{ part{i} }} from './part{i}.js';\npart{i}();\n"));
    }
    git(&s.dir("shop"), &["add", "."]);
    git(&s.dir("shop"), &["commit", "-qm", "parts"]);
    for w in ["w1", "w2"] {
        git(&s.dir(w), &["merge", "-q", "main"]);
        s.scan(w);
    }
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    let said: String = (0..4).map(|i| s.edit("ben", "w2", &format!("src/part{i}.js"), "// faster")).collect();
    assert_eq!(said.matches(USED).count(), 2, "{said}");
    let said = write(&s, "ben", "w2", "src/part3.js", &part(3).replace("part3", "last"));
    assert!(said.contains("[check]") && said.contains("It uses `part3`"), "{said}");
}

/// Recorded, too: the new module takes what it counts from an object it is given and imports nothing.
/// What shows is its test, which makes the object; the line names both.
#[test]
fn a_module_that_only_its_test_ties_to_the_file_is_named_with_the_test() {
    let s = shop("by-test");
    let cache = "export class Cache {\n  constructor() {\n    this.hit_count = 0;\n  }\n}\n";
    put(&s, "shop", "src/cache.js", cache);
    git(&s.dir("shop"), &["add", "."]);
    git(&s.dir("shop"), &["commit", "-qm", "cache"]);
    for w in ["w1", "w2"] {
        git(&s.dir(w), &["merge", "-q", "main"]);
        s.scan(w);
    }
    put(&s, "w1", "src/rate.js", "export const rate = (cache) => cache.hit_count / 2;\n");
    leaves(&s, "ana", "w1", "src/rate.test.js", "import { Cache } from './cache.js';\nimport { rate } from './rate.js';\nrate(new Cache());\n");
    let said = write(&s, "ben", "w2", "src/cache.js", &cache.replace("hit_count", "hits"));
    assert!(said.contains("[fyi]") && said.contains("committed src/rate.test.js (with src/rate.js, which it imports) on w1") && said.contains("It uses `Cache` of src/cache.js"), "{said}");
}

/// Claude looks at a function with its search tool and reads no file: it has seen it all the same.
#[test]
fn a_search_that_shows_the_lines_of_one_file_has_read_it() {
    for (mode, seen) in [("content", true), ("files_with_matches", false)] {
        let s = shop(&format!("grep-{mode}"));
        leaves(&s, "ana", "w1", "src/count.js", &TWO.replace("list.length", "list ? list.length : null"));
        let input = json!({"pattern": "function total", "path": "src/count.js", "output_mode": mode, "-A": 40});
        s.hook("ben", "w2", "PostToolUse", json!({"tool_name": "Grep", "tool_input": input, "tool_response": {}}));
        let said = write(&s, "ben", "w2", "src/sum.js", SUM);
        assert_eq!(said.contains("codex · w1 committed src/count.js on w1") && said.contains("Your src/sum.js builds on it"), seen, "{mode}: {said}");
    }
}

/// Nobody is there, and work is: the briefing says so.
#[test]
fn a_briefing_names_the_branches_that_wait_to_be_merged() {
    let s = shop("briefing");
    let start = |sid: &str| s.hook(sid, "w2", "SessionStart", json!({}));
    s.hook("ana", "w1", "SessionEnd", json!({}));
    s.hook("ben", "w2", "SessionEnd", json!({}));
    let said = start("cleo");
    assert!(said.contains("No other agent works in this repository now: nothing to sync or announce") && !said.contains("not merged"), "{said}");
    s.hook("cleo", "w2", "SessionEnd", json!({}));
    s.start("dan", "w1");
    leaves(&s, "dan", "w1", "src/sum.js", SUM);
    let said = start("eve");
    assert!(said.contains("No other agent works in this repository now") && !said.contains("nothing to sync"), "{said}");
    assert!(said.contains("Committed in the last day and not merged: w1 (codex · w1 #2: src/sum.js)."), "{said}");
    s.hook("eve", "w2", "SessionEnd", json!({}));
    git(&s.dir("shop"), &["merge", "-q", "--no-ff", "-m", "land", "w1"]);
    s.scan("w1");
    let said = start("fay");
    assert!(!said.contains("not merged"), "{said}");
}

#[test]
fn a_branch_that_landed_as_one_commit_does_not_wait_to_be_merged() {
    let s = shop("briefing-squash");
    s.hook("ben", "w2", "SessionEnd", json!({}));
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    let start = |sid: &str| s.hook(sid, "w2", "SessionStart", json!({}));
    assert!(start("cleo").contains("not merged: w1"));
    s.hook("cleo", "w2", "SessionEnd", json!({}));
    git(&s.dir("shop"), &["merge", "-q", "--squash", "w1"]);
    git(&s.dir("shop"), &["commit", "-qm", "sum (#1)"]);
    put(&s, "shop", "src/other.js", "export const other = 1;\n");
    git(&s.dir("shop"), &["add", "-A"]);
    git(&s.dir("shop"), &["commit", "-qm", "other (#2)"]);
    s.scan("w1");
    let said = start("dan");
    assert!(!said.contains("not merged") && said.contains("nothing to sync"), "{said}");
}

/// Codex gives each session a worktree on no branch at all: two of them are two copies, and `git show
/// HEAD:…` in one's own shows one's own.
#[test]
fn worktrees_on_no_branch_are_told_apart() {
    for (theirs, mine) in [(true, true), (true, false), (false, true)] {
        let s = shop(&format!("detached-{theirs}-{mine}"));
        for (w, off) in [("w1", theirs), ("w2", mine)] {
            if off {
                git(&s.dir(w), &["checkout", "-q", "--detach"]);
                s.scan(w);
            }
        }
        leaves(&s, "ana", "w1", "src/sum.js", SUM);
        let said = write(&s, "ben", "w2", "src/count.js", &TWO.replace("total", "size"));
        let head = s.engine.read(|st| st.worktrees[&s.dir("w1")].head[..9].to_string());
        let (place, see) = if theirs { ("in w1 (on no branch)", format!("`git show {head}:src/sum.js`")) } else { ("on w1", "`git show w1:src/sum.js`".into()) };
        assert!(said.contains(&format!("committed src/sum.js {place}, not merged into your copy")) && said.contains(&see), "{theirs} {mine}: {said}");
    }
}

/// The agent on the branch that all is merged into, whatever its name, is as blind to the others'.
#[test]
fn an_agent_on_the_base_itself_hears_it() {
    let s = shop("on-base");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    s.start("cleo", "shop");
    let said = write(&s, "cleo", "shop", "src/count.js", &TWO.replace("total", "size"));
    assert!(said.contains(USED) && said.contains("which you removed"), "{said}");
}

/// Landed as one new commit (squashed, or rebased), it still counts as ahead of the base for git.
#[test]
fn what_was_squashed_into_the_copy_is_no_news() {
    let s = shop("squashed");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    git(&s.dir("w2"), &["merge", "-q", "--squash", "w1"]);
    git(&s.dir("w2"), &["commit", "-qm", "sum (#1)"]);
    s.scan("w2");
    let said = renames(&s);
    assert!(!said.contains(USED), "{said}");
}

/// Two in one folder: the one who did not make the change is not told that it did.
#[test]
fn a_change_somebody_else_made_in_the_folder_is_not_called_yours() {
    let s = shop("shared");
    s.start("dan", "w2");
    write(&s, "dan", "w2", "src/count.js", &TWO.replace("total", "size"));
    s.scan("w2");
    leaves(&s, "ana", "w1", "src/sum.js", SUM);
    let said = s.edit("ben", "w2", "src/count.js", "// ben");
    assert!(!said.contains("which you removed"), "{said}");
}

/// A search that found nothing has shown nothing.
#[test]
fn a_search_without_a_match_has_not_read_the_file() {
    let s = shop("grep-none");
    leaves(&s, "ana", "w1", "src/count.js", &TWO.replace("list.length", "list ? list.length : null"));
    let input = json!({"pattern": "nothing", "path": "src/count.js", "output_mode": "content"});
    s.hook("ben", "w2", "PostToolUse", json!({"tool_name": "Grep", "tool_input": input, "tool_response": {"mode": "content", "numFiles": 0, "filenames": [], "content": "", "numLines": 0}}));
    let said = write(&s, "ben", "w2", "src/sum.js", SUM);
    assert!(!said.contains("where you read an older version"), "{said}");
}

const COUNT: &str = "def total(rows):\n    return len(rows)\n";
const SHOP: &str = "from shop import count\n\n__all__ = [\"count\"]\n\n\ndef report(rows):\n    return count.total(rows)\n";
const SAY: &str = "import shop\n\n\ndef say(rows):\n    return str(shop.report(rows))\n";

/// A Python package on main, whose front uses `shop/count.py`.
fn package(name: &str) -> Shop {
    let s = shop(name);
    std::fs::create_dir(std::path::Path::new(&s.dir("shop")).join("shop")).unwrap();
    put(&s, "shop", "shop/count.py", COUNT);
    put(&s, "shop", "shop/__init__.py", SHOP);
    git(&s.dir("shop"), &["add", "."]);
    git(&s.dir("shop"), &["commit", "-qm", "package"]);
    for w in ["w1", "w2"] {
        git(&s.dir(w), &["merge", "-q", "main"]);
    }
    ["shop", "w1", "w2"].iter().for_each(|w| s.scan(w));
    s
}

fn reads(s: &Shop, sid: &str, folder: &str, file: &str) -> String {
    s.hook(sid, folder, "PostToolUse", json!({"tool_name": "Read", "tool_input": {"file_path": format!("{}/{file}", s.dir(folder))}, "tool_response": {}}))
}

/// The new code says `import shop` and not the file it was written for: who read that file hears that it
/// is another one next door, and who changes it that this code is there.
#[test]
fn code_that_builds_on_a_file_by_way_of_its_package_is_told_of() {
    let s = package("front-first");
    leaves(&s, "ana", "w1", "shop/count.py", &COUNT.replace("len(rows)", "len(rows) or None"));
    s.start("ben", "w2");
    let said = reads(&s, "ben", "w2", "shop/count.py") + &write(&s, "ben", "w2", "shop/words.py", SAY);
    assert!(said.contains("codex · w1 committed shop/count.py on w1") && said.contains("Your shop/words.py builds on it by way of shop/__init__.py."), "{said}");

    let s = package("front-after");
    s.start("ana", "w1");
    reads(&s, "ana", "w1", "shop/count.py");
    // (that its text has a word such as a name of the file does not make it that name)
    leaves(&s, "ana", "w1", "shop/words.py", &SAY.replace("def say(rows)", "def say(rows, total=None)"));
    s.start("ben", "w2");
    let said = write(&s, "ben", "w2", "shop/count.py", &COUNT.replace("len(rows)", "len(rows) or None"));
    assert!(said.contains("committed shop/words.py on w1, not merged into your copy. It uses shop/__init__.py, which builds on shop/count.py."), "{said}");
}

/// The front of a package imports most of it: whoever did not read the file, or takes only a module
/// that is had there, is not told.
#[test]
fn a_package_is_no_link_to_all_that_is_in_it() {
    let s = package("front-unread");
    leaves(&s, "ana", "w1", "shop/count.py", &COUNT.replace("len(rows)", "len(rows) or None"));
    s.start("ben", "w2");
    let said = write(&s, "ben", "w2", "shop/words.py", SAY);
    assert!(!said.contains("builds on"), "{said}");

    let s = package("front-module");
    put(&s, "w2", "shop/tax.py", "RATE = 2\n");
    leaves(&s, "ana", "w1", "shop/count.py", &COUNT.replace("len(rows)", "len(rows) or None"));
    s.start("ben", "w2");
    let said = reads(&s, "ben", "w2", "shop/count.py") + &write(&s, "ben", "w2", "shop/words.py", "from shop import tax\n\nprint(tax.RATE)\n");
    assert!(!said.contains("builds on"), "{said}");
}
