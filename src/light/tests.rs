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

/// The check that `state land` takes without being told is run again by itself: it is the widest that was
/// seen, and none that does more than check.
#[test]
fn what_state_takes_for_the_check() {
    let t = Team::new("which", &["ana"]);
    let seat = crate::light::seat(&t.engine, &t.tmp.join("ana").to_string_lossy());
    for (ran, takes) in [
        (&["npm test", "npm run test:unit"][..], Some("npm test")),
        (&["npm run test:unit", "npm test"], Some("npm test")),
        (&["pytest tests", "pytest -k cart"], Some("pytest tests")),
        (&["cargo test", "cargo test -p cart --lib"], Some("cargo test")),
        (&["pytest tests/test_push.py"], Some("pytest tests/test_push.py")),
        (&["cargo test --release"], Some("cargo test --release")),
        (&["pytest", "make test-and-deploy"], Some("pytest")),
        (&["npm publish --tag test"], None),
        (&["npm run build -- --publish"], None),
        (&["python manage.py flush --test"], None),
        (&["cargo publish --package check"], None),
        (&["pytest --snapshot-update"], None),
    ] {
        *seat.lock().unwrap() = Default::default();
        // (only told of, not run)
        for c in ran {
            t.hook("ana", "PostToolUse", json!({"tool_name": "Bash", "tool_use_id": *c, "tool_input": {"command": c}, "tool_response": {"stdout": "3 passed in 1 s", "stderr": "", "interrupted": false}}));
        }
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while seat.lock().unwrap().passed.len() < ran.len() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let is = seat.lock().unwrap().check.as_ref().map(|c| c.run.clone());
        assert_eq!(is.as_deref(), takes, "{ran:?}");
    }
}

#[test]
fn a_check_that_failed_since_takes_back_the_one_that_passed() {
    let t = Team::new("since", &["ben"]);
    t.put("ben", "report.py", "def report(orders):\n    return 0\n");
    t.run("ben", "git add -A && git commit -qm report");
    t.run("ben", "pytest -q");
    t.run("ben", "touch fail");
    t.run("ben", "pytest -q");
    let why = t.land("ben").0.unwrap_err();
    assert!(why.starts_with("The check fails on your branch"), "{why}");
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

/// Too much to be read, on either side, or a lock file of the branch's own.
#[test]
fn what_was_not_read_is_not_green() {
    use super::judge::{judge, Change, Verdict};
    let t = Team::new("unread", &["many", "large", "locks", "ben"]);
    (0..401).for_each(|i| t.put("many", &format!("m{i}.py"), "x = 1\n"));
    (0..15).for_each(|i| t.put("large", &format!("l{i}.py"), &format!("y{i} = 1\n").repeat(65_000)));
    t.put("locks", "uv.lock", "a\n");
    t.put("ben", "report.py", "def report(orders):\n    return 1\n");
    for w in ["many", "large", "locks", "ben"] {
        assert!(t.sh(w, "git add . && git commit -qm all").0);
    }
    let root = t.tmp.join("main").to_string_lossy().to_string();
    let of = |theirs: &str, mine: &str| judge(&root, Change { from: "main", to: Some(theirs) }, Change { from: "main", to: Some(mine) });
    for w in ["many", "large"] {
        assert_eq!((of(w, "ben"), of("ben", w)), (Verdict::Unsure(None), Verdict::Unsure(None)), "{w}");
    }
    let lock = |theirs: bool| Verdict::Unsure(Some(("uv.lock".into(), "a lock file", theirs)));
    assert_eq!((of("locks", "ben"), of("ben", "locks")), (lock(true), lock(false)));
}

/// More commits than are read one by one: their number is not made up, and none is blamed that may not be it.
#[test]
fn of_very_many_commits_it_says_what_it_knows() {
    let t = Team::new("very-many", &["ana", "ben"]);
    t.put("ben", "report.py", "from shop import total\n\n\ndef report(orders):\n    return total(orders)\n");
    t.run("ben", "git add -A && git commit -qm report");
    t.put("ana", "shop.py", &SHOP.replace("sum(items)", "0"));
    t.sh("ana", "git commit -qam zero; h=$(git rev-parse HEAD); for i in $(seq 210); do h=$(git commit-tree -p $h -m $i HEAD^{tree}); done; git reset -q --hard $h");
    t.put("ana", "shop.py", &SHOP.replace("sum(items)", "0").replace("items[0]", "items[-1]"));
    t.sh("ana", "git commit -qam last && git push -q . HEAD:main");
    let said = t.run("ben", "git merge -q --no-edit main");
    assert!(said.starts_with("[check] main brought 200 commits or more. It changes total(); your report() uses it."), "{said}");
}

/// What a link leads to and which commit a submodule is at are no text that could be read for names.
#[test]
fn a_link_or_a_submodule_that_changed_is_not_green() {
    use super::judge::{judge, Change, Verdict};
    let t = Team::new("links", &["ana", "ben", "cleo"]);
    t.sh("main", "git checkout -q --detach && ln -s shop.py now.py && git init -q sub && git -C sub commit -q --allow-empty -m 1 && git add now.py sub && git commit -qm links && git push -q . HEAD:main");
    for w in ["ana", "ben", "cleo"] {
        t.sh(w, "git reset -q --hard main");
    }
    t.sh("ana", "ln -sf more.py now.py && git commit -qam link");
    t.sh("cleo", "git update-index --cacheinfo 160000,$(git rev-parse HEAD),sub && git commit -qm newer");
    t.put("ben", "report.py", "def report(orders):\n    return 1\n");
    t.sh("ben", "git add report.py && git commit -qm report");
    let root = t.tmp.join("main").to_string_lossy().to_string();
    for theirs in ["ana", "cleo"] {
        assert_eq!(judge(&root, Change { from: "main", to: Some(theirs) }, Change { from: "main", to: Some("ben") }), Verdict::Unsure(None), "{theirs}");
    }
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

impl Team {
    /// `w` commits something: what it hears of the way onto main.
    fn commits(&self, w: &str) -> String {
        let n = self.engine.metrics.hooks.load(std::sync::atomic::Ordering::Relaxed);
        self.put(w, &format!("{w}{n}.py"), "x = 1\n");
        self.step(w, "git add -A && git commit -qm work").lines().filter(|l| l.contains("When this is ready")).collect()
    }

    /// The moves of main that State saw agents make: whether each was the remote's.
    fn ways(&self) -> Vec<bool> {
        let kept = super::ways::load(&self.engine.dir);
        kept.values().flat_map(|w| &w.moved).map(|m| m.remote).collect()
    }

    /// A remote `origin`, whose main is where main is here.
    fn remote(&self) {
        let (ok, said) = self.sh("main", "git init -q --bare -b main ../origin.git && git remote add origin ../origin.git && git push -q origin main && git fetch -q && git remote set-head origin main");
        assert!(ok, "{said}");
    }
}

/// Agents that all land on `main` here: from the second landing agent on each hears of `state land` before it has
/// merged and checked for nothing.
#[test]
fn a_commit_where_agents_land_says_how() {
    let t = Team::new("way", &["ana", "ben", "cleo", "dora"]);
    assert_eq!(t.commits("ben"), "", "three others are at work, and nobody knows how work gets onto main here");
    t.commits("ana");
    t.step("ana", "git merge -q --no-edit main; git push . HEAD:main 2>&1 | tail -1");
    assert_eq!(t.ways(), [false], "a daemon that starts anew has it, too");
    let said = t.commits("ben");
    assert!(said.starts_with("[fyi] When this is ready for main: `") && said.ends_with(WAY), "{said}");
    assert_eq!(t.commits("ben"), "", "once");
    // who has used it knows; and it is a landing, too
    let (done, _) = t.lands_by_command("ben", Some("true"));
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(t.ways(), [false, false]);
    t.hook("cleo", "PostToolUse", json!({"tool_name": "Bash", "tool_input": {"command": "state land --help"}, "tool_response": {"stdout": ""}}));
    assert_eq!(t.commits("cleo"), "");
    // a commit on main itself is none on a branch of its own, and uses nothing up
    t.sh("dora", "git checkout -q --ignore-other-worktrees main");
    assert_eq!(t.commits("dora"), "");
    t.sh("dora", "git checkout -q dora");
    assert!(t.commits("dora").ends_with(WAY));

    // two: when the other has just landed. Alone, or a day later, not
    let ago = |t: &Team, minutes: i64| t.engine.live.lock().unwrap().ways.values_mut().flat_map(|w| &mut w.moved).for_each(|m| m.ts -= minutes * 60_000);
    for (minutes, told) in [(0, true), (20, false)] {
        let two = Team::new("way-two", &["ana", "ben"]);
        two.lands("ana", "a.py", "x = 1\n");
        ago(&two, minutes);
        assert_eq!(two.commits("ben").is_empty(), !told, "{minutes}");
        assert_eq!(two.commits("ana"), "", "it was the only one");
    }
    let old = Team::new("way-old", &["ana", "ben", "cleo", "dora"]);
    old.lands("ana", "a.py", "x = 1\n");
    ago(&old, 25 * 60);
    assert_eq!(old.commits("ben"), "");
    let off = Team::new("way-off", &["ana", "ben", "cleo"]);
    off.lands("ana", "a.py", "x = 1\n");
    off.sh("main", "git config state.light off");
    assert_eq!(off.commits("ben"), "");
}

/// A project that goes by pull requests: agents push their branches, the server or a human merges.
#[test]
fn where_work_goes_by_pull_requests_nothing_is_named() {
    let t = Team::new("way-pull", &["ana", "ben", "cleo", "dora"]);
    t.remote();
    for w in ["ana", "ben", "cleo"] {
        assert_eq!(t.commits(w), "");
        t.step(w, &format!("git push -q -u origin {w} 2>&1; git push origin HEAD:refs/heads/{w}-again 2>&1"));
        // the server merges it, and the next fetch has that; or the human does it in the main folder, and pushes
        let (ok, said) = match w {
            "ana" => t.sh("main", "git clone -q ../origin.git ../server && cd ../server && git merge -q --no-edit origin/ana && git push -q"),
            "ben" => t.sh("main", "git checkout -q main && git pull -q --no-edit origin main && git merge -q --no-edit ben && git push -q origin main && git checkout -q --detach"),
            _ => (true, String::new()),
        };
        assert!(ok, "{said}");
        // (nothing to push any more: also with main's name in it)
        t.step(w, "git fetch -q; git push origin HEAD:main 2>&1 | tail -1".replace("HEAD:main", if w == "ana" { "origin/main:main" } else { w }).as_str());
        assert_eq!(t.commits("dora"), "");
    }
    assert!(t.ways().is_empty());
}

/// The server keeps pushes off main: once it said so, `state land` is named here no more, and it does not try twice.
#[test]
fn a_protected_branch_is_none_to_land_on() {
    let t = Team::new("way-rule", &["ana", "ben", "cleo", "dora", "emil"]);
    t.remote();
    t.commits("ana");
    t.step("ana", "git push origin HEAD:main 2>&1");
    assert_eq!(t.ways(), [true]);
    let said = t.commits("ben");
    assert!(said.ends_with(&WAY.replace("land`", "land --push`")), "it was the remote's: {said}");
    // from here on it takes none
    let hook = t.tmp.join("origin.git/hooks/pre-receive");
    std::fs::write(&hook, "#!/bin/sh\necho x >> tries\nwhile read old new ref; do [ $ref = refs/heads/main ] && { echo 'Changes must be made through a pull request.' >&2; exit 1; }; done\nexit 0\n").unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&hook).status().unwrap();
    let call = json!({"tool_name": "Bash", "tool_use_id": "l", "tool_input": {"command": "state land --push"}});
    t.hook("ben", "PreToolUse", call.clone());
    let why = crate::land::land(&t.tmp.join("ben").to_string_lossy(), Some("true".into()), None, true, false).unwrap_err();
    assert!(why.starts_with("origin has a rule against pushes to main: ") && why.contains("Changes must be made through a pull request.") && why.contains("Nothing was moved"), "{why}");
    assert_eq!(std::fs::read_to_string(t.tmp.join("origin.git/tries")).unwrap(), "x\n", "once");
    let mut call = call;
    call["error"] = json!(format!("Exit code 1\n{why}"));
    assert_eq!(t.hook("ben", "PostToolUseFailure", call), "");
    assert_eq!(t.commits("cleo"), "", "never again");
    t.sh("ana", "rm ../origin.git/hooks/pre-receive; git commit -q --allow-empty -m on; git push -q origin HEAD:main");
    assert_eq!(t.run("cleo", "git push origin HEAD:main 2>&1"), "", "nor at a push that is behind");

    // the same where an agent's own push says it
    let own = Team::new("way-rule-push", &["ana", "ben", "cleo", "dora"]);
    own.remote();
    own.commits("ana");
    own.step("ana", "git push -q origin HEAD:main 2>&1");
    std::fs::write(own.tmp.join("origin.git/hooks/pre-receive"), "#!/bin/sh\nexit 1\n").unwrap();
    std::process::Command::new("chmod").arg("+x").arg(own.tmp.join("origin.git/hooks/pre-receive")).status().unwrap();
    own.sh("ben", "git merge -q origin/main && git commit -q --allow-empty -m b");
    assert_eq!(own.run("ben", "git push origin HEAD:main 2>&1"), "");
    assert_eq!(own.commits("cleo"), "");
}

/// Subagents with a worktree of their own each bring a branch; those in one folder are one party.
#[test]
fn subagents_that_land_hear_of_it_too() {
    let t = Team::new("way-subs", &["one", "two"]);
    let step = |w: &str, sub: &str, command: &str| {
        let mut v = json!({"hook_event_name": "PreToolUse", "session_id": "lead", "cwd": t.tmp.join(w), "agent_id": sub, "agent_type": "worker", "tool_name": "Bash", "tool_use_id": command, "tool_input": {"command": command}});
        crate::hooks::handle(&t.engine, "claude", v.to_string().as_bytes());
        let (_, out) = t.sh(w, command);
        (v["hook_event_name"], v["tool_response"]) = (json!("PostToolUse"), json!({"stdout": out, "stderr": ""}));
        let said = crate::hooks::handle(&t.engine, "claude", v.to_string().as_bytes());
        t.look(w);
        said
    };
    for w in ["one", "two"] {
        t.hook(w, "SessionEnd", json!({}));
    }
    let commit = "git commit -q --allow-empty -m work";
    step("one", "a", commit);
    step("one", "a", "git push -q . HEAD:main");
    assert_eq!(t.ways(), [false]);
    assert!(!step("one", "b", commit).contains(WAY), "beside the one that landed");
    assert!(step("two", "c", commit).contains(WAY));
}
