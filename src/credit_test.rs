//! Who made a change: real git repositories, sessions with hooks, and the scanner run by hand.

use crate::engine::Engine;
use crate::scan::TestScanner;
use crate::model::{Body, Ms};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct Lab {
    engine: Arc<Engine>,
    scan: TestScanner,
    tmp: PathBuf,
}

const API: &str = "export function price(cents) {}\nexport function tax(cents) {}\n";

/// A bare origin and a clone of it for each name.
fn lab(name: &str, clones: &[&str]) -> Lab {
    let tmp = crate::scratch::dir(&format!("credit-{name}"));
    std::fs::create_dir_all(tmp.join("seed/src")).unwrap();
    let tmp = std::fs::canonicalize(tmp).unwrap();
    std::fs::write(tmp.join("seed/src/api.js"), API).unwrap();
    std::fs::write(tmp.join("seed/src/page.js"), "import { price } from './api.js';\nexport const page = price(1);\n").unwrap();
    std::fs::write(tmp.join("seed/notes.txt"), "one\n").unwrap();
    run(&tmp.join("seed"), "git init -qb main && git add . && git -c user.name=seed -c user.email=s@x commit -qm init");
    run(&tmp, "git clone -q --bare seed origin.git");
    for c in clones {
        run(&tmp, &format!("git clone -q origin.git {c} && cd {c} && git config user.name {c} && git config user.email {c}@x"));
    }
    Lab { engine: Engine::open(&tmp.join("data")).unwrap(), scan: TestScanner::new(), tmp }
}

fn run(dir: &Path, cmd: &str) {
    let out = std::process::Command::new("sh").args(["-c", cmd]).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "{cmd}: {}", String::from_utf8_lossy(&out.stderr));
}

fn id(sid: &str) -> String {
    crate::sessions::agent_id("claude", sid)
}

impl Lab {
    fn dir(&self, clone: &str) -> String {
        self.tmp.join(clone).to_string_lossy().to_string()
    }

    fn hook(&self, sid: &str, clone: &str, body: serde_json::Value) -> String {
        let mut body = body;
        body["session_id"] = json!(sid);
        body["cwd"] = json!(self.dir(clone));
        crate::hooks::handle(&self.engine, "claude", body.to_string().as_bytes())
    }

    fn start(&mut self, sid: &str, clone: &str) {
        self.hook(sid, clone, json!({"hook_event_name": "SessionStart"}));
        self.look(clone);
    }

    fn look(&mut self, clone: &str) {
        let dir = self.dir(clone);
        self.scan.scan(&self.engine, &dir);
    }

    fn pre(&self, sid: &str, clone: &str, cmd: &str) {
        self.hook(sid, clone, json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": cmd, "tool_input": {"command": cmd}}));
    }

    fn post(&self, sid: &str, clone: &str, cmd: &str) {
        self.hook(sid, clone, json!({"hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_use_id": cmd, "tool_input": {"command": cmd}}));
    }

    /// The command as an agent runs it, and the scan its end asks for.
    fn sh(&mut self, sid: &str, clone: &str, cmd: &str) {
        self.pre(sid, clone, cmd);
        run(Path::new(&self.dir(clone)), cmd);
        self.post(sid, clone, cmd);
        self.look(clone);
    }

    fn read(&self, sid: &str, clone: &str, file: &str) {
        self.hook(sid, clone, json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_use_id": format!("r{file}"), "tool_input": {"file_path": format!("{}/{file}", self.dir(clone))}}));
    }

    fn events(&self) -> Vec<Body> {
        self.engine.history_before(u64::MAX / 2, 5000).iter().map(|e| e.body.clone()).collect()
    }

    /// (subject, by whom) of every commit event, oldest first
    fn commits(&self) -> Vec<(String, Option<String>)> {
        let mut e = self.engine.history_before(u64::MAX / 2, 5000);
        e.sort_by_key(|e| e.seq);
        e.iter().filter_map(|e| if let Body::Commit { commit } = &e.body { Some((commit.subject.clone(), commit.agent.clone())) } else { None }).collect()
    }

    /// who wrote this file, by the log (what git brought in is nobody's writing)
    fn writers(&self, file: &str) -> Vec<String> {
        let mut w: Vec<String> = self.events().iter().filter_map(|b| match b {
            Body::Touched { agent, resource, action, via, .. } if action != "read" && via != "sync" && resource.ends_with(file) => Some(agent.clone()),
            _ => None,
        }).collect();
        w.sort();
        w.dedup();
        w
    }

    /// who changed this file's API, by the log
    fn api(&self, file: &str) -> Vec<Option<String>> {
        self.events().iter().filter_map(|b| match b {
            Body::ContractChanged { agent, resource, .. } if resource.ends_with(file) => Some(agent.clone()),
            _ => None,
        }).collect()
    }

    fn told(&self, sid: &str) -> Vec<String> {
        self.engine.read(|s| s.notifications.values().filter(|n| n.agent == id(sid) && n.kind == "contract_changed").map(|n| n.text.clone()).collect())
    }
}

const RENAME: &str = "sed -i.bak 's/price(cents)/price(amount)/' src/api.js && rm src/api.js.bak";

#[test]
fn a_shell_edit_belongs_to_the_session_that_ran_it() {
    let mut l = lab("shell", &["w"]);
    for s in ["ana", "ben", "cleo", "dan"] {
        l.start(s, "w");
    }
    l.read("ana", "w", "src/api.js");
    // ben wrote the file last, ana changes it with a script while cleo runs the tests
    l.sh("ben", "w", "echo '// ben' >> src/api.js");
    l.read("dan", "w", "src/api.js");
    l.pre("cleo", "w", "npm test 2>&1 | tail -20");
    let script = "python3 - <<'E'\np='src/api.js'\nt=open(p).read().replace('tax(cents)','tax(cents, rate)')\nopen(p,'w').write(t)\nE";
    l.sh("ana", "w", script);
    l.post("cleo", "w", "npm test 2>&1 | tail -20");
    assert_eq!(l.writers("api.js"), { let mut w = vec![id("ana"), id("ben")]; w.sort(); w });
    assert_eq!(l.api("api.js"), vec![Some(id("ana"))]);
    // the other reader hears who it was; ana is not told of her own change
    assert!(l.told("dan").iter().any(|t| !t.contains("someone")), "{:?}", l.told("dan"));
    assert_eq!(l.told("ana"), Vec::<String>::new());
    // two scripts at once: nobody rather than a guess
    l.pre("cleo", "w", "node gen.js");
    l.sh("ben", "w", "python3 -c \"open('notes.txt','a').write('two')\"");
    assert_eq!(l.writers("notes.txt"), Vec::<String>::new());
}

#[test]
fn a_commit_belongs_to_the_session_that_made_it() {
    let mut l = lab("commit", &["w"]);
    l.start("ana", "w");
    l.start("ben", "w");
    l.sh("ben", "w", "echo ben >> notes.txt");
    l.sh("ana", "w", "git add -A && git commit -qm 'Notes'");
    assert_eq!(l.commits(), vec![("Notes".to_string(), Some(id("ana")))]);
    // a person commits in that folder: no session is blamed that wrote none of it
    std::thread::sleep(std::time::Duration::from_millis(1100)); // git dates commits to the second
    run(Path::new(&l.dir("w")), "echo x > new.txt && git add -A && git commit -qm 'By hand'");
    l.look("w");
    assert_eq!(l.commits()[1], ("By hand".to_string(), None));
}

#[test]
fn a_pulled_commit_stays_its_makers() {
    let mut l = lab("pull", &["a", "b", "c"]);
    for s in ["a", "b", "c"] {
        l.start(s, s);
    }
    l.sh("a", "a", "echo a >> notes.txt && git commit -qam 'By a' && git push -q");
    // b has work of its own and rebases it over a's
    l.sh("b", "b", "echo b > b.txt && git add -A && git commit -qm 'By b'");
    l.sh("b", "b", "git pull -q --rebase && git push -q");
    // c pulls both; so does a clone whose scan comes before the maker's
    l.sh("c", "c", "git pull -q");
    assert_eq!(l.commits(), vec![("By a".to_string(), Some(id("a"))), ("By b".to_string(), Some(id("b")))]);
    assert_eq!((l.writers("notes.txt"), l.writers("b.txt")), (vec![id("a")], vec![id("b")]));
    // seen first where it was pulled: it is nobody's there, and its maker's as soon as his folder is looked at
    let late = "echo late >> notes.txt && git commit -qam 'Late' && git push -q";
    l.sh("a", "a", "git pull -q");
    l.pre("a", "a", late);
    run(Path::new(&l.dir("a")), late);
    l.post("a", "a", late);
    let (b, dir) = (TestScanner::new(), l.dir("c"));
    let mut only_c = b;
    only_c.scan(&l.engine, &dir);
    run(Path::new(&dir), "git pull -q");
    only_c.scan(&l.engine, &dir);
    assert_eq!(l.commits().last().unwrap(), &("Late".to_string(), None));
    l.look("a");
    let who = l.engine.read(|s| s.commits.iter().filter(|c| c.subject == "Late").map(|c| c.agent.clone()).collect::<Vec<_>>());
    assert_eq!(who, vec![Some(id("a"))]);
}

#[test]
fn an_edit_committed_in_the_same_command_is_an_edit() {
    let mut l = lab("one", &["a", "b"]);
    l.start("a", "a");
    l.start("b", "b");
    l.read("b", "b", "src/page.js");
    l.sh("a", "a", &format!("{RENAME} && git commit -qam 'Rename' && git push -q"));
    assert_eq!((l.writers("api.js"), l.api("api.js")), (vec![id("a")], vec![Some(id("a"))]));
    assert_eq!(l.told("b").len(), 1);
    // b pulls it: neither its edit nor its change of the API
    l.sh("b", "b", "git pull -q");
    assert_eq!((l.writers("api.js"), l.api("api.js").len()), (vec![id("a")], 1));
    // a revert is a change as well; with a rebase in the same command too
    l.sh("a", "a", "git revert --no-edit HEAD && git push -q");
    assert_eq!(l.api("api.js").len(), 2);
    l.sh("b", "b", "git pull -q && sed -i.bak 's/tax(cents)/tax(net)/' src/api.js && rm src/api.js.bak && git commit -qam 'Net' && git pull -q --rebase && git push -q");
    assert_eq!(l.api("api.js").iter().filter(|a| **a == Some(id("b"))).count(), 1, "{:?}", l.api("api.js"));
}

/// What others made of a file is read with the repository's own import paths, like the file on disk:
/// else a router that was there all along would look like one that whoever pulls it has mounted.
#[test]
fn a_pull_and_a_commit_in_one_command_mount_no_router() {
    let mut l = lab("mount", &["a", "b"]);
    l.start("a", "a");
    l.start("b", "b");
    let app = "import express from 'express';\nimport users from '~/users';\nconst app = express();\napp.use('/api/users', users);\nexport const one = 1;\n";
    for (file, text) in [("tsconfig.json", r#"{ "compilerOptions": { "paths": { "~/*": ["./src/*"] } } }"#), ("src/users.ts", "import { Router } from 'express';\nconst r = Router();\nr.get('/', h);\nexport default r;\n"), ("src/app.ts", app)] {
        std::fs::write(Path::new(&l.dir("a")).join(file), text).unwrap();
    }
    l.sh("a", "a", "git add -A && git commit -qm 'App' && git push -q");
    l.sh("b", "b", "git pull -q");
    l.sh("a", "a", "echo 'export const two = 2;' >> src/app.ts && git commit -qam 'Two' && git push -q");
    let before = l.api("app.ts").len();
    l.sh("b", "b", "git pull -q && echo '// a remark' >> src/app.ts && git commit -qam 'Remark'");
    assert_eq!(l.writers("app.ts").len(), 2, "b has edited it");
    assert_eq!(l.api("app.ts").len(), before, "and changed nothing of what it offers");
}

#[test]
fn work_that_was_there_before_the_session_is_not_its_own() {
    let mut l = lab("before", &["w"]);
    run(Path::new(&l.dir("w")), "mkdir out && for i in 1 2 3; do echo $i > out/$i.txt; done");
    std::thread::sleep(std::time::Duration::from_millis(30));
    l.start("ana", "w");
    assert_eq!(l.writers(".txt"), Vec::<String>::new());
    // without hooks State sees no command, only that she is the one at work here
    run(Path::new(&l.dir("w")), "echo 4 > out/4.txt");
    l.look("w");
    assert_eq!((l.writers("4.txt"), l.writers("1.txt")), (vec![id("ana")], vec![]));
}

#[test]
fn a_deleted_file_is_heard_of_by_who_edits_what_imports_it() {
    let mut l = lab("gone", &["w"]);
    l.start("ana", "w");
    l.start("ben", "w");
    l.sh("ben", "w", "echo '// ben' >> src/page.js");
    l.sh("ana", "w", "rm src/api.js");
    assert_eq!((l.told("ben").len(), l.told("ana").len()), (1, 0), "{:?}", l.told("ben"));
}

#[test]
fn a_checkout_seen_halfway_is_nobodys_edit() {
    let mut l = lab("half", &["w"]);
    l.start("ana", "w");
    // git has written the files, and moves HEAD in a moment
    let w = l.dir("w");
    run(Path::new(&w), &format!("touch .git/index.lock && {RENAME}"));
    l.look("w");
    assert_eq!(l.api("api.js"), vec![]);
    run(Path::new(&w), "rm .git/index.lock");
    l.look("w");
    assert_eq!(l.api("api.js").len(), 1);
}

#[test]
fn who_shares_the_folder_hears_what_a_pull_replaced() {
    let mut l = lab("under", &["w", "far"]);
    for s in ["ana", "ben", "cleo", "dan"] {
        l.start(s, "w");
    }
    l.sh("ben", "w", "echo '// ben' >> src/page.js");
    l.read("cleo", "w", "src/api.js");
    // somebody without State changes the API; ana pulls it
    run(Path::new(&l.dir("far")), "sed -i.bak 's/price(cents)/price(cents, rate)/' src/api.js && git commit -qam 'Rate' && git push -q");
    l.sh("ana", "w", "git pull -q");
    let told = |sid: &str| l.engine.read(|s| s.notifications.values().filter(|n| n.agent == id(sid) && n.kind == "replaced").map(|n| (n.severity.clone(), n.text.clone())).collect::<Vec<_>>());
    let (ben, cleo) = (told("ben"), told("cleo"));
    assert!(ben.len() == 1 && ben[0].0 == "high" && ben[0].1.contains("ran git pull") && ben[0].1.contains("src/api.js: `export function price(cents)`") && ben[0].1.contains("your src/page.js uses it"), "{ben:?}");
    assert!(cleo.len() == 1 && cleo[0].1.contains("re-read it"), "{cleo:?}");
    assert_eq!((told("ana"), told("dan")), (vec![], vec![]), "who did it, and who is not concerned");
    assert_eq!(l.api("api.js"), vec![], "it is no change of ana's");
}

#[test]
fn a_repaired_file_is_credited_to_who_repaired_it() {
    let mut l = lab("adapt", &["a", "b"]);
    l.start("a", "a");
    l.start("ben", "b");
    l.start("cleo", "b");
    // ben works on the page, a renames what it imports; cleo repairs ben's page
    l.sh("ben", "b", "echo '// ben' >> src/page.js");
    l.sh("a", "a", "sed -i.bak 's/price/cost/' src/api.js && rm src/api.js.bak");
    let open = |l: &Lab| l.engine.read(|s| s.conflicts.values().filter(|c| c.kind == "dependency").map(|c| (c.status.clone(), c.resolved_by.clone())).collect::<Vec<_>>());
    assert_eq!(open(&l), vec![("open".to_string(), None)]);
    l.sh("cleo", "b", "sed -i.bak 's/price/cost/g' src/page.js && rm src/page.js.bak");
    assert_eq!(open(&l), vec![("resolved".to_string(), Some(id("cleo")))]);
}

#[test]
fn a_folder_full_of_build_output_does_not_fill_the_log() {
    let mut l = lab("output", &["w"]);
    run(Path::new(&l.dir("w")), "mkdir out && for i in $(seq 300); do echo $i > out/$i.txt; done");
    std::thread::sleep(std::time::Duration::from_millis(30));
    l.start("ana", "w");
    for i in 0..5 {
        l.sh("ana", "w", &format!("echo {i} >> src/page.js && echo {i} > zz.txt"));
    }
    let wts: Vec<_> = l.events().into_iter().filter_map(|b| if let Body::WorktreeState { wt } = b { Some(wt) } else { None }).collect();
    let last = l.engine.read(|s| s.worktrees[&l.dir("w")].clone());
    // what agents touch is always listed, the rest up to a limit; the count is whole
    assert!(["src/page.js", "zz.txt"].iter().all(|f| last.dirty.iter().any(|d| d.path == *f)));
    assert!(last.dirty.len() <= 102 && last.dirty.len() + last.more as usize == 302, "{} and {}", last.dirty.len(), last.more);
    // five edits of the same two files: one state when they appeared, not one for every line
    assert!(wts.len() <= 3, "{}", wts.len());
}

#[test]
fn an_agent_quiet_for_long_still_owns_its_edits() {
    let mut l = lab("quiet", &["w"]);
    l.start("ana", "w");
    let old: Ms = crate::model::now_ms() - 30 * 60_000;
    l.engine.inner.lock().unwrap().state.agents.get_mut(&id("ana")).unwrap().last_seen = old;
    run(Path::new(&l.dir("w")), "echo 2 >> notes.txt");
    l.look("w");
    assert_eq!(l.writers("notes.txt"), vec![id("ana")]);
}

#[test]
fn a_renamed_file_is_gone_from_its_old_path() {
    let mut l = lab("move", &["a", "b"]);
    l.start("a", "a");
    l.start("b", "b");
    l.read("b", "b", "src/page.js");
    l.sh("a", "a", "git mv src/api.js src/prices.js");
    assert_eq!((l.api("api.js"), l.told("b").len()), (vec![Some(id("a"))], 1), "{:?}", l.told("b"));
    assert!(l.told("b")[0].contains("src/prices.js exports all it did") && !l.told("b")[0].contains("removed"), "{:?}", l.told("b"));
    l.sh("a", "a", "git commit -qam 'Move'");
    assert_eq!(l.api("api.js").len(), 1);
}

/// Committed and pushed in the step that made it, a migration is on main when State first sees it.
/// It takes its number all the same.
#[test]
fn a_migration_made_and_pushed_in_one_step_takes_its_number() {
    let mut l = lab("mig", &["ann", "bob", "cid"]);
    for s in ["ann", "bob", "cid"] {
        l.start(s, s);
    }
    l.sh("bob", "bob", "mkdir -p migrations && echo b > migrations/0004_b.sql");
    l.sh("ann", "ann", "mkdir -p migrations && echo a > migrations/0004_a.sql && git add . && git commit -qm a && git push -q");
    let told = |l: &Lab| l.engine.read(|s| s.notifications.values().filter(|n| n.kind == "migration_number").count());
    assert_eq!(told(&l), 2);
    // an edit of it creates nothing, also when it was pulled so lately that no scan has seen it
    let cid = l.dir("cid");
    run(Path::new(&cid), "git pull -q && echo more >> migrations/0004_a.sql");
    l.hook("cid", "cid", json!({"hook_event_name": "PostToolUse", "tool_name": "Edit", "tool_use_id": "e1", "tool_input": {"file_path": format!("{cid}/migrations/0004_a.sql")}}));
    assert_eq!(told(&l), 2);
    l.sh("bob", "bob", "rm migrations/0004_b.sql && echo b > migrations/0005_b.sql && git pull -q");
    l.sh("bob", "bob", "echo more >> migrations/0004_a.sql");
    assert_eq!(told(&l), 2);
}

const NET: &str = "python3 -c \"p='src/api.js'; t=open(p).read().replace('tax(cents)','tax(net)'); open(p,'w').write(t)\"";

#[test]
fn a_command_that_was_stopped_is_no_suspect() {
    for (i, over) in [json!({"hook_event_name": "UserPromptSubmit", "prompt": "no, wait"}), json!({"hook_event_name": "SessionEnd"})].into_iter().enumerate() {
        let mut l = lab(&format!("stopped{i}"), &["w"]);
        l.start("ana", "w");
        l.start("ben", "w");
        // ben's human stops the build: no hook says that it ended
        l.pre("ben", "w", "npm run build");
        l.hook("ben", "w", over);
        std::thread::sleep(std::time::Duration::from_millis(40));
        l.sh("ana", "w", NET);
        assert_eq!(l.api("api.js"), vec![Some(id("ana"))]);
    }
}

#[test]
fn what_subagents_do_at_once_is_their_sessions() {
    let mut l = lab("family", &["w"]);
    l.start("ana", "w");
    l.start("ben", "w");
    let step = |sub: &str, event: &str, cmd: &str| json!({"hook_event_name": event, "agent_id": sub, "agent_type": "general-purpose", "tool_name": "Bash", "tool_use_id": sub, "tool_input": {"command": cmd}});
    l.hook("ana", "w", step("s1", "PreToolUse", "node gen.js"));
    l.hook("ana", "w", step("s2", "PreToolUse", NET));
    run(Path::new(&l.dir("w")), NET);
    l.hook("ana", "w", step("s2", "PostToolUse", NET));
    l.look("w");
    assert_eq!(l.api("api.js"), vec![Some(id("ana"))]);
}

#[test]
fn a_second_pull_does_not_take_back_the_news_of_the_first() {
    let mut l = lab("pulls", &["w", "far"]);
    run(Path::new(&l.dir("far")), "echo 'export function other(a) {}' > src/other.js && git add -A && git commit -qm Other && git push -q");
    l.start("ana", "w");
    l.sh("ana", "w", "git pull -q");
    l.start("ben", "w");
    l.read("ben", "w", "src/api.js");
    l.read("ben", "w", "src/other.js");
    for (file, change) in [("api", "s/price(cents)/price(cents, rate)/"), ("other", "s/other(a)/other(a, b)/")] {
        run(Path::new(&l.dir("far")), &format!("sed -i.bak '{change}' src/{file}.js && git commit -qam x && git push -q"));
        l.sh("ana", "w", "git pull -q");
    }
    let told: Vec<String> = l.engine.read(|s| s.notifications.values().filter(|n| n.agent == id("ben") && n.kind == "replaced").map(|n| n.text.clone()).collect());
    assert_eq!(told.len(), 2, "{told:?}");
}

#[test]
fn a_build_does_not_fill_the_log_with_what_it_writes() {
    let mut l = lab("build", &["w"]);
    l.start("ana", "w");
    for i in 0..3 {
        l.sh("ana", "w", &format!("mkdir -p out && for i in $(seq 300); do echo $i {i} > out/$i.txt; done"));
    }
    l.sh("ana", "w", "echo 1 > new.txt");
    let touched = l.events().iter().filter(|b| matches!(b, Body::Touched { .. })).count();
    let last = l.engine.read(|s| s.worktrees[&l.dir("w")].clone());
    assert!(touched <= 310, "{touched}");
    assert!(last.dirty.len() <= 210 && last.dirty.len() + last.more as usize == 301, "{} and {}", last.dirty.len(), last.more);
    assert_eq!(l.writers("new.txt"), vec![id("ana")]);
}

#[test]
fn a_branch_made_and_merged_in_one_command_is_work_done_here() {
    let mut l = lab("branch", &["w"]);
    l.start("ana", "w");
    l.start("ben", "w");
    std::thread::sleep(std::time::Duration::from_millis(1100)); // the reflog counts in seconds
    l.sh("ana", "w", &format!("git checkout -q -b net && {NET} && git commit -qam Net && git checkout -q main && git merge -q --no-ff net -m Merge"));
    assert_eq!(l.commits(), vec![("Net".to_string(), Some(id("ana"))), ("Merge".to_string(), Some(id("ana")))]);
    assert_eq!(l.api("api.js"), vec![Some(id("ana"))]);
}

#[test]
fn a_rebase_is_no_new_work_where_commits_are_withheld() {
    let mut l = lab("withheld", &["a", "b"]);
    l.start("a", "a");
    l.start("b", "b");
    l.sh("b", "b", &format!("{NET} && git commit -qam Net"));
    for c in l.engine.inner.lock().unwrap().state.commits.iter_mut() {
        (c.author, c.subject) = Default::default(); // as it comes back from the cloud
    }
    l.sh("a", "a", "echo a >> notes.txt && git commit -qam 'By a' && git push -q");
    l.sh("b", "b", "git pull -q --rebase");
    assert_eq!((l.commits().len(), l.api("api.js").len()), (2, 1), "{:?}", l.commits());
}

/// ana names a file in the folder where ben works: her command ran when it changed, his did nothing.
#[test]
fn a_change_made_from_another_folder_is_not_of_who_sits_there() {
    let mut l = lab("across", &["w", "v"]);
    l.start("ana", "w");
    l.start("ben", "v");
    l.sh("ana", "w", "sed -i.bak 's/price(cents)/price(amount)/' ../v/src/api.js && rm ../v/src/api.js.bak");
    assert!(!l.writers("api.js").contains(&id("ben")) && !l.api("api.js").contains(&Some(id("ben"))), "ben did nothing: {:?} {:?}", l.writers("api.js"), l.api("api.js"));
    assert_eq!(l.api("api.js"), vec![Some(id("ana"))]);
}

/// `sed -Ei` is `sed -E -i`: it writes. The change is of who ran it, not of who edited the file before, and she does not
/// hear of it as somebody else's.
#[test]
fn an_in_place_edit_with_joined_options_is_an_edit() {
    let mut l = lab("joined", &["w"]);
    l.start("ana", "w");
    l.start("ben", "w");
    l.read("ana", "w", "src/api.js");
    l.sh("ben", "w", "echo '// ben' >> src/api.js");
    l.sh("ana", "w", "sed -Ei.bak 's/price\\(cents\\)/price(amount)/' src/api.js && rm src/api.js.bak");
    let edits: Vec<String> = ["-Ei", "-ri", "-n -i", "-ni", "-i -E"].iter().filter(|o| crate::shell::writes(&format!("sed {o} 's/a/b/' a.ts")) != ["a.ts"]).map(|o| o.to_string()).collect();
    assert_eq!((l.api("api.js"), l.told("ana"), edits), (vec![Some(id("ana"))], vec![], vec![]));
}

/// `npm test > log` writes the log, and looks at the rest like `npm test`.
#[test]
fn a_test_run_into_a_log_is_no_suspect() {
    let mut l = lab("log", &["w"]);
    l.start("ana", "w");
    l.start("ben", "w");
    let tests = "npm test > /tmp/test.log 2>&1";
    l.pre("ben", "w", tests);
    l.sh("ana", "w", "python3 -c \"p='src/api.js'; t=open(p).read().replace('price(cents)','price(amount)'); open(p,'w').write(t)\"");
    l.post("ben", "w", tests);
    assert_eq!((l.api("api.js"), l.writers("api.js")), (vec![Some(id("ana"))], vec![id("ana")]));
}

/// Git writes such a name in quotes and with backslashes also with `core.quotePath=false`.
#[test]
fn a_name_that_git_escapes_is_one_file() {
    let mut l = lab("escaped", &["w"]);
    l.start("ana", "w");
    let missed: Vec<&str> = ["say \"hi\".js", "back\\slash.js", "new\nline.js"].into_iter().filter(|name| {
        std::fs::write(l.tmp.join("w/src").join(name), "export const a = 1;\n").unwrap();
        l.pre("ana", "w", "node gen.js");
        l.post("ana", "w", "node gen.js");
        l.look("w");
        l.writers(name).is_empty()
    }).collect();
    assert!(missed.is_empty(), "{missed:?}");
}

/// The file a loop writes has no name that can be read: who ran it is a suspect as before.
#[test]
fn a_loop_that_writes_its_variable_is_no_look() {
    let mut l = lab("loop", &["w"]);
    l.start("ana", "w");
    l.start("ben", "w");
    l.sh("ana", "w", "for f in src/api.js; do echo 'export function price(amount) { return amount }' > \"$f\"; done");
    assert_eq!((l.api("api.js"), l.writers("api.js")), (vec![Some(id("ana"))], vec![id("ana")]));
}
