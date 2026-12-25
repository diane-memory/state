//! The light as agents meet it: real git, real hooks, worktrees of one repository that all land on `main`.

use crate::engine::Engine;
use crate::scan::TestScanner;
use serde_json::json;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

const SHOP: &str = "def grouper(items, n):\n    return [items[i:i + n] for i in range(0, len(items), n)]\n\n\ndef total(items):\n    return sum(items)\n\n\ndef first(items):\n    return items[0]\n";

pub(crate) struct Team {
    pub engine: Arc<Engine>,
    scan: RefCell<TestScanner>,
    pub tmp: PathBuf,
}

impl Team {
    /// Each of `who` has a worktree on a branch of its name.
    pub fn new(name: &str, who: &[&str]) -> Team {
        Team::with(name, who, |data| Engine::open(data).unwrap())
    }

    fn with(name: &str, who: &[&str], open: impl Fn(&std::path::Path) -> Arc<Engine>) -> Team {
        let tmp = std::fs::canonicalize(crate::scratch::dir(&format!("light-{name}"))).unwrap();
        let t = Team { engine: open(&tmp.join("data")), scan: TestScanner::new().into(), tmp };
        std::fs::create_dir_all(t.tmp.join("bin")).unwrap();
        // (what the project's tests say is not what is tested here)
        std::fs::write(t.tmp.join("bin/pytest"), "#!/bin/sh\n[ -e fail ] && { cat fail; echo '1 failed, 2 passed in 0.01s'; exit 1; }\necho '3 passed in 0.01s'\n").unwrap();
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

    pub fn put(&self, w: &str, file: &str, text: &str) {
        let f = self.tmp.join(w).join(file);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    }

    pub fn look(&self, w: &str) {
        self.scan.borrow_mut().scan(&self.engine, &self.tmp.join(w).to_string_lossy());
    }

    pub fn sh(&self, w: &str, command: &str) -> (bool, String) {
        let path = format!("{}:{}", self.tmp.join("bin").display(), std::env::var("PATH").unwrap());
        let mut bash = std::process::Command::new("bash");
        bash.arg("-c").arg(command).current_dir(self.tmp.join(w)).env("PATH", path);
        let out = bash.envs([("GIT_AUTHOR_NAME", w), ("GIT_AUTHOR_EMAIL", "t@t"), ("GIT_COMMITTER_NAME", w), ("GIT_COMMITTER_EMAIL", "t@t")]).output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }

    pub fn hook(&self, w: &str, event: &str, mut body: serde_json::Value) -> String {
        body["hook_event_name"] = json!(event);
        body["session_id"] = json!(w);
        body["cwd"] = json!(self.tmp.join(w));
        let out = crate::hooks::handle(&self.engine, "claude", body.to_string().as_bytes());
        serde_json::from_str::<serde_json::Value>(&out).ok().and_then(|v| v["hookSpecificOutput"]["additionalContext"].as_str().map(str::to_string)).unwrap_or_default()
    }

    /// The agent `w` runs a command: what the light says to it.
    pub fn run(&self, w: &str, command: &str) -> String {
        self.step(w, command).lines().filter(|l| l.contains(" brought ") || l.contains(" meanwhile, so your push")).collect::<Vec<_>>().join("\n")
    }

    /// The same, and all that State says to it after the command.
    pub fn step(&self, w: &str, command: &str) -> String {
        self.calls(w, command).1
    }

    /// All that State says to it, before the command and after it.
    pub fn both(&self, w: &str, command: &str) -> String {
        let (before, after) = self.calls(w, command);
        [before, after].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n")
    }

    fn calls(&self, w: &str, command: &str) -> (String, String) {
        let id = format!("{w}-{}", self.engine.metrics.hooks.load(std::sync::atomic::Ordering::Relaxed));
        let call = json!({"tool_name": "Bash", "tool_use_id": id, "tool_input": {"command": command}});
        let before = self.hook(w, "PreToolUse", call.clone());
        let (ok, out) = self.sh(w, command);
        let mut call = call;
        let (event, key) = if ok { ("PostToolUse", "tool_response") } else { ("PostToolUseFailure", "error") };
        call[key] = if ok { json!({"stdout": out, "stderr": "", "interrupted": false}) } else { json!(format!("Exit code 1\n{out}")) };
        let said = self.hook(w, event, call);
        self.look(w);
        (before, said)
    }

    /// `w` runs `state land`: what that says, and what the light says of the step.
    fn land(&self, w: &str) -> (Result<String, String>, String) {
        let (done, said) = self.lands_by_command(w, None);
        (done, said.lines().filter(|l| l.contains(" brought ")).collect())
    }

    /// The same, and all that State says to it after the command.
    pub fn lands_by_command(&self, w: &str, check: Option<&str>) -> (Result<String, String>, String) {
        let call = json!({"tool_name": "Bash", "tool_use_id": format!("land-{w}-{}", self.engine.metrics.hooks.load(std::sync::atomic::Ordering::Relaxed)), "tool_input": {"command": "/opt/state/bin/state land"}});
        self.hook(w, "PreToolUse", call.clone());
        let done = crate::land::land(&self.tmp.join(w).to_string_lossy(), check.map(String::from), None, false, false);
        let mut call = call;
        let event = match &done {
            Ok(out) => {
                call["tool_response"] = json!({"stdout": out, "stderr": "", "interrupted": false});
                "PostToolUse"
            }
            Err(why) => {
                call["error"] = json!(format!("Exit code 1\n{why}"));
                "PostToolUseFailure"
            }
        };
        let said = self.hook(w, event, call);
        self.look(w);
        (done, said)
    }

    /// `w` changes a file and lands it.
    pub fn lands(&self, w: &str, file: &str, text: &str) {
        self.put(w, file, text);
        self.run(w, "git add -A && git commit -qm change");
        self.run(w, "git merge -q --no-edit main; git push -q . HEAD:main");
    }
}

const LAND: &str = "in one step: it merges, checks again only if what landed concerns your branch, and moves main at once. (State has not seen your check pass here: add --check 'its command'.)";

#[test]
fn what_came_meets_the_branch() {
    let t = Team::new("meets", &["ana", "ben"]);
    t.put("ben", "report.py", "from shop import grouper\n\n\ndef columns(orders):\n    return grouper(orders, 3)\n");
    t.run("ben", "git add -A && git commit -qm report && pytest -q");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 2\n");
    assert_eq!(t.run("ben", "git merge --no-edit main 2>&1 | tail -3"), "", "it does not concern ben: nothing to say");
    t.lands("ana", "shop.py", &SHOP.replace("items, n)", "items, n, strict)"));
    assert_eq!(t.run("ben", "git merge --no-edit main"), "[check] main brought 1 commit (ana). ana changed grouper(); your columns() uses it. Run the check on the merged state before you push.");
    assert_eq!(t.run("ben", "git status"), "");
}

/// The other way round: what came uses what the branch changed. Merged and pushed in one go, main has it.
#[test]
fn the_branch_meets_what_came() {
    let t = Team::new("other-way", &["ana", "ben"]);
    t.put("ben", "shop.py", &SHOP.replace("def total(items)", "def sum_of(items)"));
    t.run("ben", "git add -A && git commit -qm rename");
    t.lands("ana", "report.py", "from shop import total\n\n\ndef report(orders):\n    return total(orders)\n");
    assert_eq!(t.run("ben", "git merge -q --no-edit main && git push . HEAD:main"), "[check] main brought 1 commit (ana). report() of ana uses total(), which you removed. Your push went through: run the check on it now.");
}

#[test]
fn a_refused_push_is_told_of_the_way_in_one_step() {
    let t = Team::new("refused", &["ana", "ben"]);
    t.put("ben", "report.py", "def report(orders):\n    return len(orders)\n");
    t.run("ben", "git add -A && git commit -qm report");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 2\n");
    let said = t.run("ben", "git push . HEAD:main 2>/dev/null || true");
    assert!(said.starts_with("[act] main moved by 1 commit (ana) meanwhile, so your push was refused. `") && said.contains(" land` does it ") && said.ends_with(LAND), "{said}");
    // a loop is one step, and what git printed need not be there
    let moves = "(cd ../ana && git commit -q --allow-empty -m again && git push -q . HEAD:main)";
    let said = t.run("ben", &format!("for i in 1 2; do\n  git merge --no-edit main >/dev/null 2>&1 || break\n  pytest -q || break\n  {moves}\n  if git push . HEAD:main 2>/dev/null; then echo pushed; break; fi\ndone"));
    assert!(said.starts_with("[act] main moved by 1 commit meanwhile") && said.contains("checks again (`pytest -q`) only if"), "{said}");
    // a branch of its own that others push to is no matter of landing
    t.run("ana", "git branch -f ben2 HEAD && git commit -q --allow-empty -m x && git push -q . HEAD:ben2");
    assert_eq!(t.run("ben", "git push . HEAD:ben2 2>&1 || true"), "");
    assert_eq!(t.run("ben", "git merge -q --no-edit main; git push . HEAD:main"), "");
}

/// A remote that moved since the last fetch: only git knows, and says so.
#[test]
fn a_push_that_a_remote_refuses() {
    let t = Team::new("remote", &["ana", "ben"]);
    t.sh("main", "git init -q --bare -b main ../origin.git && git remote add origin ../origin.git && git push -q origin main && git fetch -q && git remote set-head origin main");
    t.put("ben", "report.py", "def report(orders):\n    return len(orders)\n");
    t.run("ben", "git add -A && git commit -qm report");
    // (from another clone)
    t.sh("main", "git clone -q ../origin.git ../far && cd ../far && git commit -q --allow-empty -m far && git push -q");
    let said = t.run("ben", "git push origin HEAD:main 2>&1 || true");
    assert!(said.starts_with("[act] main moved meanwhile, so your push was refused. `") && said.contains(" land --push` does it in one step"), "{said}");
}

/// What the daemon saw pass is known to `state land`, whose shell may not reach the daemon.
#[test]
fn land_knows_what_state_saw_pass() {
    let t = Team::new("land", &["ana", "ben", "cleo"]);
    t.put("ben", "report.py", "from shop import total\n\n\ndef report(orders):\n    return total(orders)\n");
    t.run("ben", "A='b c' pytest -q tests; true");
    t.run("ben", "git add -A && git commit -qm report");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 2\n");
    let (done, said) = t.land("ben");
    let done = done.unwrap();
    assert!(done.starts_with("Landed: main is now ") && done.ends_with("1 commit landed on main since your check. None of it alters what your branch changed or uses, so it was not checked again."), "{done}");
    assert_eq!(said, "", "it said itself what there was to say");
    // (the check that was seen, with what stood before it)
    let seen = std::fs::read_to_string(t.tmp.join("main/.git/worktrees/ben/state-seen.json")).unwrap();
    assert!(seen.contains("A='b c' pytest -q tests"), "{seen}");
    // work that nobody saw pass is checked, with the check that passed before
    t.put("ben", "report.py", "def report(orders):\n    return 0\n");
    t.run("ben", "git commit -qam zero");
    t.sh("ben", "touch fail");
    let why = t.land("ben").0.unwrap_err();
    assert!(why.starts_with("The check fails on your branch merged with main. Nothing was moved.") || why.contains("pytest"), "{why}");
}

/// Conflicts that somebody solved by hand.
#[test]
fn a_conflict_solved_by_hand_meets() {
    let t = Team::new("conflict", &["ana", "ben"]);
    t.put("ben", "more.py", "import os\n\n\ndef other():\n    return 5\n");
    t.run("ben", "git commit -qam five && pytest -q");
    t.lands("ana", "more.py", "import os\n\n\ndef other():\n    return 2\n");
    assert_eq!(t.run("ben", "git merge --no-edit main"), "", "the conflict is open");
    t.put("ben", "more.py", "import os\n\n\ndef other():\n    return 7\n");
    assert_eq!(t.run("ben", "git commit -qam merged"), "[check] main brought 1 commit (ana). ana changed other(), and so did you. Run the check on the merged state before you push.");
}

#[test]
fn a_rebase_and_a_pull_bring_it_too() {
    let t = Team::new("rebase", &["ana", "ben"]);
    t.put("ben", "report.py", "from shop import first\n\n\ndef report(orders):\n    return first(orders)\n");
    t.run("ben", "git add -A && git commit -qm report && pytest -q");
    let check = "[check] main brought 1 commit (ana). ana changed first(); your report() uses it. Run the check on the merged state before you push.";
    for (n, bring) in ["git rebase main", "git pull -q --no-rebase --no-edit . main", "git pull -q --rebase . main"].into_iter().enumerate() {
        t.lands("ana", "shop.py", &SHOP.replace("items[0]", &format!("items[-{}]", n + 1)));
        assert_eq!(t.run("ben", bring), check, "{bring}");
        t.run("ben", "pytest -q");
    }
}

#[test]
fn what_state_cannot_tell_is_not_green() {
    let t = Team::new("unsure", &["ana", "ben"]);
    t.put("ben", "report.py", "def report(orders):\n    return len(orders)\n");
    t.run("ben", "git add -A && git commit -qm report && pytest -q");
    t.lands("ana", "requirements.txt", "attrs==25.1\n");
    assert_eq!(t.run("ben", "git merge -q --no-edit main"), "[check] main brought 1 commit (ana). Among it is requirements.txt (dependencies), which can matter to any code. Run the check on the merged state before you push.");
}

/// A machine of a team: its folders go by its name there, and what others hear of a command is a
/// fingerprint, but `state land` gets the command as it was. Nothing of it is in the log.
#[test]
fn on_a_machine_of_a_team() {
    let t = Team::with("edge", &["ana", "ben"], |data| Engine::open_edge(data, "laptop").unwrap());
    t.put("ben", "report.py", "from shop import total\n\n\ndef report(orders):\n    return total(orders)\n");
    t.run("ben", "git add -A && git commit -qm report && pytest -q tests/one.py");
    t.lands("ana", "shop.py", &SHOP.replace("sum(items)", "0"));
    assert_eq!(t.run("ben", "git merge -q --no-edit main"), "[check] main brought 1 commit (ana). ana changed total(); your report() uses it. Run the check on the merged state before you push.");
    t.hook("ben", "PreToolUse", json!({"tool_name": "Bash", "tool_use_id": "l", "tool_input": {"command": "cd . && timeout 60 state land"}}));
    assert!(std::fs::read_to_string(t.tmp.join("main/.git/worktrees/ben/state-seen.json")).unwrap().contains("pytest -q tests/one.py"));
    let log = t.engine.history_after(0, 10_000).iter().map(|e| serde_json::to_string(&**e).unwrap()).collect::<String>();
    assert!(!log.contains("main brought") && !log.contains("tests/one.py"));
}

#[test]
fn a_project_may_switch_it_off() {
    let t = Team::new("off", &["ana", "ben"]);
    t.sh("main", "git config state.light off");
    t.put("ben", "report.py", "from shop import total\n\n\ndef report(orders):\n    return total(orders)\n");
    t.run("ben", "git add -A && git commit -qm report");
    t.lands("ana", "shop.py", &SHOP.replace("sum(items)", "0"));
    assert_eq!(t.run("ben", "git push . HEAD:main 2>&1 || true"), "");
    assert_eq!(t.run("ben", "git merge -q --no-edit main"), "");
}

const WAY: &str = " land` merges, checks again only if what landed concerns your branch, and moves main in one step.";

/// Where others land too, an agent hears of `state land` before it has merged and checked for nothing.
#[test]
fn a_first_commit_where_others_land_says_how() {
    let commit = |t: &Team, w: &str| {
        let n = t.engine.metrics.hooks.load(std::sync::atomic::Ordering::Relaxed);
        t.put(w, &format!("{w}{n}.py"), "x = 1\n");
        t.step(w, "git add -A && git commit -qm work").lines().filter(|l| l.contains(WAY)).map(String::from).collect::<Vec<_>>()
    };
    // three on branches of their own: each once
    let t = Team::new("way", &["ana", "ben", "cleo"]);
    let said = commit(&t, "ben");
    assert!(said.len() == 1 && said[0].starts_with("[fyi] When this is ready for main: `"), "{said:?}");
    assert!(commit(&t, "ben").is_empty(), "once");
    // who has used it knows
    t.hook("cleo", "PostToolUse", json!({"tool_name": "Bash", "tool_input": {"command": "state land --help"}, "tool_response": {"stdout": ""}}));
    assert!(commit(&t, "cleo").is_empty());
    // a commit on main itself is none on a branch of its own, and uses nothing up
    t.sh("ana", "git checkout -q --ignore-other-worktrees main");
    assert!(commit(&t, "ana").is_empty());
    t.sh("ana", "git checkout -q ana");
    assert_eq!(commit(&t, "ana").len(), 1);
    // a daemon that starts anew has not said it, but it is not the first commit
    t.engine.live.lock().unwrap().warned.clear();
    assert!(commit(&t, "ben").is_empty());

    // two: only when the other has landed, and not long ago
    let two = Team::new("way-two", &["ana", "ben"]);
    assert!(commit(&two, "ana").is_empty(), "nobody has landed, and one other is at work");
    two.sh("ana", "GIT_COMMITTER_DATE=\"$(( $(date +%s) - 1200 )) +0000\" git push -q . HEAD:main");
    assert!(commit(&two, "ben").is_empty(), "20 minutes ago");
    for landed in ["git push -q . HEAD:main", "git init -q --bare -b main ../o.git; git remote add origin ../o.git; git push -q origin HEAD:main; git remote set-head origin main"] {
        let two = Team::new("way-landed", &["ana", "ben"]);
        commit(&two, "ana");
        two.step("ana", landed);
        two.put("ben", "ben.py", "x = 1\n");
        let said = two.step("ben", "git add -A && git commit -qm work");
        let way = if landed.contains("origin") { WAY.replace("land`", "land --push`") } else { WAY.to_string() };
        assert!(said.contains("[fyi] When this is ready for main: `") && said.contains(&way), "{landed}: {said}");
    }

    // alone: what it landed itself, and its human's commits, are no others
    let one = Team::new("way-alone", &["ana"]);
    one.sh("ana", "git commit -q --allow-empty -m human && git push -q . HEAD:main");
    assert!(commit(&one, "ana").is_empty());
    let off = Team::new("way-off", &["ana", "ben", "cleo"]);
    off.sh("main", "git config state.light off");
    assert!(commit(&off, "ana").is_empty());
}

/// Subagents with a worktree of their own each bring a branch; those in one folder are one party.
#[test]
fn subagents_that_land_hear_of_it_too() {
    let t = Team::new("way-subs", &["one", "two", "three"]);
    let of_lead = |w: &str, sub: Option<&str>, event: &str, tool: serde_json::Value| {
        let mut v = json!({"hook_event_name": event, "session_id": "lead", "cwd": t.tmp.join(w), "tool_name": "Bash", "tool_input": tool, "tool_response": {"stdout": "", "stderr": ""}});
        if let Some(sub) = sub {
            (v["agent_id"], v["agent_type"]) = (json!(sub), json!("worker"));
        }
        crate::hooks::handle(&t.engine, "claude", v.to_string().as_bytes())
    };
    for w in ["one", "two", "three"] {
        t.hook(w, "SessionEnd", json!({}));
        of_lead(w, Some(w), "PreToolUse", json!({"command": "ls"}));
    }
    let commit = json!({"command": "git commit -q --allow-empty -m work"});
    let first = |w: &str, sub: Option<&str>| {
        of_lead(w, sub, "PreToolUse", commit.clone());
        t.sh(w, "git commit -q --allow-empty -m work");
        of_lead(w, sub, "PostToolUse", commit.clone())
    };
    assert!(first("one", Some("one")).contains(WAY));
    // two of a session in one folder, and nobody else at work
    for w in ["two", "three"] {
        of_lead(w, Some(w), "SubagentStop", json!({}));
    }
    assert!(!first("one", Some("four")).contains(WAY));
}
