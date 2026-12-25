//! The light as agents meet it: real git, real hooks, worktrees of one repository that all land on `main`.

use crate::engine::Engine;
use crate::scan::TestScanner;
use serde_json::json;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

const SHOP: &str = "def grouper(items, n):\n    return [items[i:i + n] for i in range(0, len(items), n)]\n\n\ndef total(items):\n    return sum(items)\n\n\ndef first(items):\n    return items[0]\n";

struct Team {
    engine: Arc<Engine>,
    scan: RefCell<TestScanner>,
    tmp: PathBuf,
}

impl Team {
    /// Each of `who` has a worktree on a branch of its name.
    fn new(name: &str, who: &[&str]) -> Team {
        Team::with(name, who, |data| Engine::open(data).unwrap())
    }

    fn with(name: &str, who: &[&str], open: impl Fn(&std::path::Path) -> Arc<Engine>) -> Team {
        let tmp = std::fs::canonicalize(crate::scratch::dir(&format!("light-{name}"))).unwrap();
        let t = Team { engine: open(&tmp.join("data")), scan: TestScanner::new().into(), tmp };
        std::fs::create_dir_all(t.tmp.join("bin")).unwrap();
        // (what the project's tests say is not what is tested here)
        std::fs::write(t.tmp.join("bin/pytest"), "#!/bin/sh\n[ -e fail ] && { echo '1 failed, 2 passed in 0.01s'; exit 1; }\necho '3 passed in 0.01s'\n").unwrap();
        std::process::Command::new("chmod").arg("+x").arg(t.tmp.join("bin/pytest")).status().unwrap();
        std::fs::create_dir_all(t.tmp.join("main")).unwrap();
        t.put("main", "shop.py", SHOP);
        t.put("main", "more.py", "import os\n\n\ndef other():\n    return 1\n");
        t.sh("main", "git init -q -b main && git add . && git commit -qm init && git checkout -q --detach");
        for w in who {
            t.sh("main", &format!("git worktree add -q ../{w} -b {w} main"));
            t.hook(w, "SessionStart", json!({}));
            t.look(w);
        }
        t
    }

    fn put(&self, w: &str, file: &str, text: &str) {
        let f = self.tmp.join(w).join(file);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    }

    fn look(&self, w: &str) {
        self.scan.borrow_mut().scan(&self.engine, &self.tmp.join(w).to_string_lossy());
    }

    fn sh(&self, w: &str, command: &str) -> (bool, String) {
        let path = format!("{}:{}", self.tmp.join("bin").display(), std::env::var("PATH").unwrap());
        let mut bash = std::process::Command::new("bash");
        bash.arg("-c").arg(command).current_dir(self.tmp.join(w)).env("PATH", path);
        let out = bash.envs([("GIT_AUTHOR_NAME", w), ("GIT_AUTHOR_EMAIL", "t@t"), ("GIT_COMMITTER_NAME", w), ("GIT_COMMITTER_EMAIL", "t@t")]).output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }

    fn hook(&self, w: &str, event: &str, mut body: serde_json::Value) -> String {
        body["hook_event_name"] = json!(event);
        body["session_id"] = json!(w);
        body["cwd"] = json!(self.tmp.join(w));
        let out = crate::hooks::handle(&self.engine, "claude", body.to_string().as_bytes());
        serde_json::from_str::<serde_json::Value>(&out).ok().and_then(|v| v["hookSpecificOutput"]["additionalContext"].as_str().map(str::to_string)).unwrap_or_default()
    }

    /// The agent `w` runs a command: what the light says to it.
    fn run(&self, w: &str, command: &str) -> String {
        let id = format!("{w}-{}", self.engine.metrics.hooks.load(std::sync::atomic::Ordering::Relaxed));
        let call = json!({"tool_name": "Bash", "tool_use_id": id, "tool_input": {"command": command}});
        self.hook(w, "PreToolUse", call.clone());
        let (ok, out) = self.sh(w, command);
        let mut call = call;
        let (event, key) = if ok { ("PostToolUse", "tool_response") } else { ("PostToolUseFailure", "error") };
        call[key] = if ok { json!({"stdout": out, "stderr": "", "interrupted": false}) } else { json!(format!("Exit code 1\n{out}")) };
        let said = self.hook(w, event, call);
        self.look(w);
        said.lines().filter(|l| l.contains(" brought ") || l.contains(" moved by ")).collect::<Vec<_>>().join("\n")
    }

    /// `w` changes a file and lands it.
    fn lands(&self, w: &str, file: &str, text: &str) {
        self.put(w, file, text);
        self.run(w, "git add -A && git commit -qm change");
        self.run(w, "git merge -q --no-edit main; git push -q . HEAD:main");
    }
}

/// The line without how long ago the check was.
fn timeless(said: &str) -> String {
    let mut out = String::new();
    for (i, part) in said.split(" of ").enumerate() {
        let rest = part.split_once(" ago").filter(|(t, _)| t.starts_with(|c: char| c.is_ascii_digit())).map(|(_, r)| format!("NOW{r}"));
        out += &format!("{}{}", if i > 0 { " of " } else { "" }, rest.unwrap_or(part.to_string()));
    }
    out
}

#[test]
fn what_came_does_not_concern_the_branch() {
    let t = Team::new("green", &["ana", "ben"]);
    t.put("ben", "report.py", "from shop import total\n\n\ndef report(orders):\n    return total(orders)\n");
    assert_eq!(t.run("ben", "git add -A && git commit -qm report && pytest -q"), "");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 2\n");
    assert_eq!(timeless(&t.run("ben", "git merge --no-edit main 2>&1 | tail -3")), "[fyi] main brought 1 commit (ana). None alters what your branch changed or uses: your `pytest -q` of NOW still holds, so push now, before main moves again.");
    assert_eq!(t.run("ben", "git push . HEAD:main"), "", "it landed: nothing more to say");
    assert_eq!(t.run("ben", "git status"), "");
}

#[test]
fn what_came_meets_the_branch() {
    let t = Team::new("meets", &["ana", "ben"]);
    t.put("ben", "report.py", "from shop import grouper\n\n\ndef columns(orders):\n    return grouper(orders, 3)\n");
    t.run("ben", "git add -A && git commit -qm report && pytest -q");
    t.lands("ana", "shop.py", &SHOP.replace("items, n)", "items, n, strict)"));
    assert_eq!(t.run("ben", "git merge --no-edit main"), "[check] main brought 1 commit (ana). ana changed grouper(); your columns() uses it. Run the check on the merged state before you push.");
    // the check passed on the merged state: a refused push asks only about what came after it
    t.run("ben", "pytest -q");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 3\n");
    assert_eq!(timeless(&t.run("ben", "git push . HEAD:main 2>/dev/null || true")), "[fyi] main moved by 1 commit (ana). None alters what your branch changed or uses: your `pytest -q` of NOW still holds. No second check is needed for them: merge and push in one command, before main moves again. If you want to check once more, do it after the push.");
}

/// The other way round: what came uses what the branch changed, or both changed one thing.
#[test]
fn the_branch_meets_what_came() {
    let t = Team::new("other-way", &["ana", "ben"]);
    t.put("ben", "shop.py", &SHOP.replace("def total(items)", "def sum_of(items)"));
    t.run("ben", "git add -A && git commit -qm rename");
    t.lands("ana", "report.py", "from shop import total\n\n\ndef report(orders):\n    return total(orders)\n");
    assert_eq!(t.run("ben", "git push . HEAD:main"), "[check] main moved by 1 commit (ana). report() of ana uses total(), which you removed. Merge it, and run the check on the merged state before you push.");
    // merged and pushed in one go: main has it now
    assert_eq!(t.run("ben", "git merge -q --no-edit main && git push . HEAD:main"), "[check] main brought 1 commit (ana). report() of ana uses total(), which you removed. Your push went through: run the check on it now.");
}

#[test]
fn a_loop_that_merges_checks_and_pushes_is_one_step() {
    let t = Team::new("loop", &["ana", "ben", "cleo"]);
    t.put("ben", "report.py", "def report(orders):\n    return len(orders)\n");
    t.run("ben", "git add -A && git commit -qm report");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 2\n");
    // main moves each time that ben has merged it
    t.put("cleo", "one.py", "def one():\n    return 1\n");
    t.run("cleo", "git add -A && git commit -qm one");
    let moves = "(cd ../cleo && git merge -q --no-edit main && git commit -q --allow-empty -m again && git push -q . HEAD:main)";
    let said = t.run("ben", &format!("for i in 1 2; do\n  git merge --no-edit main >/dev/null 2>&1 || break\n  pytest -q || break\n  {moves}\n  if git push . HEAD:main 2>/dev/null; then echo pushed; break; fi\ndone"));
    assert!(said.starts_with("[fyi] main moved by ") && said.contains("None alters") && said.contains("still holds. No second check"), "{said}");
    assert_eq!(t.run("ben", "for i in 1 2; do git merge -q --no-edit main; pytest -q; git push -q . HEAD:main && break; done"), "", "checked after the merge, and landed");
}

#[test]
fn a_rebase_and_a_pull_bring_it_too() {
    let t = Team::new("rebase", &["ana", "ben"]);
    t.put("ben", "report.py", "from shop import first\n\n\ndef report(orders):\n    return first(orders)\n");
    t.run("ben", "git add -A && git commit -qm report && pytest -q");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 2\n");
    let green = "[fyi] main brought 1 commit (ana). None alters what your branch changed or uses: your `pytest -q` of NOW still holds, so push now, before main moves again.";
    assert_eq!(timeless(&t.run("ben", "git rebase main")), green);
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 3\n");
    assert_eq!(timeless(&t.run("ben", "git pull -q --no-rebase --no-edit . main")), green);
    t.lands("ana", "shop.py", &SHOP.replace("items[0]", "items[-1]"));
    assert_eq!(t.run("ben", "git pull -q --rebase . main"), "[check] main brought 1 commit (ana). ana changed first(); your report() uses it. Run the check on the merged state before you push.");
}

#[test]
fn a_check_that_no_longer_speaks_for_the_branch_is_not_named() {
    let t = Team::new("no-check", &["ana", "ben"]);
    t.put("ben", "report.py", "def report(orders):\n    return len(orders)\n");
    t.run("ben", "git add -A && git commit -qm report && pytest -q");
    t.put("ben", "report.py", "def report(orders):\n    return len(orders) + 1\n");
    t.run("ben", "git commit -qam more");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 2\n");
    assert_eq!(t.run("ben", "git merge -q --no-edit main"), "[fyi] main brought 1 commit (ana). None alters what your branch changed or uses.");
    // nor one that failed the last time
    t.run("ben", "pytest -q");
    t.run("ben", "touch fail; pytest -q");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 3\n");
    assert_eq!(t.run("ben", "rm fail; git merge -q --no-edit main"), "[fyi] main brought 1 commit (ana). None alters what your branch changed or uses.");
}

#[test]
fn what_state_cannot_tell_is_not_green() {
    let t = Team::new("unsure", &["ana", "ben"]);
    t.put("ben", "report.py", "def report(orders):\n    return len(orders)\n");
    t.run("ben", "git add -A && git commit -qm report && pytest -q");
    t.lands("ana", "requirements.txt", "attrs==25.1\n");
    assert_eq!(t.run("ben", "git merge -q --no-edit main"), "[check] main brought 1 commit (ana). Among it is requirements.txt (dependencies), which can matter to any code. Run the check on the merged state before you push.");
    t.run("ben", "pytest -q");
    t.lands("ana", "data/orders.json", "[1, 2]\n");
    assert_eq!(t.run("ben", "git merge -q --no-edit main"), "", "data: State cannot tell, and says nothing");
    // a picture and a text matter to no code
    t.run("ben", "pytest -q");
    t.lands("ana", "docs/logo.svg", "<svg/>\n");
    assert!(t.run("ben", "git merge -q --no-edit main").contains("None alters"));
}

/// The check of the merged state takes its time, and main moves: said at the end of the check, before a
/// push is refused for it.
#[test]
fn main_moved_while_the_branch_was_checked() {
    let t = Team::new("moved", &["ana", "ben"]);
    let ana = "(cd ../ana && printf 'def other():\\n    return 9\\n' > more.py && git commit -qam nine && git merge -q --no-edit main && git push -q . HEAD:main)";
    t.put("ben", "report.py", "def report(orders):\n    return len(orders)\n");
    t.run("ben", "git add -A && git commit -qm report");
    assert_eq!(t.run("ben", &format!("pytest -q; {ana}")), "", "it has merged nothing yet: main is no matter of this step");
    t.run("ben", "git merge -q --no-edit main");
    let said = t.run("ben", &format!("pytest -q; {}", ana.replace("return 9", "return 8")));
    assert!(said.starts_with("[fyi] While you checked, main moved by 1 commit") && said.contains("still holds. No second check"), "{said}");
    assert_eq!(t.run("ben", "git merge -q --no-edit main && git push -q . HEAD:main"), "");
    assert_eq!(t.run("ben", &format!("pytest -q; {}", ana.replace("return 9", "return 7"))), "", "it is on main: what comes there now is others' affair");
}

/// Conflicts that somebody solved by hand: the check from before says nothing about that.
#[test]
fn a_conflict_solved_by_hand_is_not_green() {
    let t = Team::new("conflict", &["ana", "ben"]);
    t.put("ben", "more.py", "import os\n\n\ndef other():\n    return 5\n");
    t.run("ben", "git commit -qam five && pytest -q");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 2\n");
    assert_eq!(t.run("ben", "git merge --no-edit main"), "", "the conflict is open");
    t.put("ben", "more.py", "import os\n\n\ndef other():\n    return 7\n");
    let said = t.run("ben", "git commit -qam merged");
    assert_eq!(said, "[check] main brought 1 commit (ana). ana changed other(), and so did you. Run the check on the merged state before you push.");
    // checked since: what comes now is held against that
    t.run("ben", "pytest -q");
    t.lands("ana", "one.py", "def one():\n    return 1\n");
    assert!(t.run("ben", "git push . HEAD:main").contains("still holds. No second check"));
}

/// A machine of a team: its folders go by its name there, and what others hear of a command is a
/// fingerprint, but its own agent reads what it ran. Nothing of it is in the log.
#[test]
fn on_a_machine_of_a_team() {
    let t = Team::with("edge", &["ana", "ben"], |data| Engine::open_edge(data, "laptop").unwrap());
    t.put("ben", "report.py", "def report(orders):\n    return len(orders)\n");
    t.run("ben", "git add -A && git commit -qm report && pytest -q tests/one.py");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 2\n");
    assert_eq!(timeless(&t.run("ben", "git merge -q --no-edit main")), "[fyi] main brought 1 commit (ana). None alters what your branch changed or uses: your `pytest -q tests/one.py` of NOW still holds, so push now, before main moves again.");
    let log = t.engine.history_after(0, 10_000).iter().map(|e| serde_json::to_string(&**e).unwrap()).collect::<String>();
    assert!(!log.contains("still holds") && !log.contains("None alters"));
}

#[test]
fn a_project_may_switch_it_off() {
    let t = Team::new("off", &["ana", "ben"]);
    t.sh("main", "git config state.light off");
    t.put("ben", "report.py", "def report(orders):\n    return len(orders)\n");
    t.run("ben", "git add -A && git commit -qm report");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 2\n");
    assert_eq!(t.run("ben", "git merge -q --no-edit main"), "");
}
