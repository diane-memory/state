//! A machine of a team, as the built binary runs it: a cloud server, `state join`, a daemon.
#![cfg(unix)]

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[path = "../src/scratch.rs"]
mod scratch;

struct Run(Child);

impl Run {
    /// Stop as a person or a service manager does.
    fn stop(mut self) {
        Command::new("kill").arg(self.0.id().to_string()).status().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn state(dir: &Path, port: u16, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_state"));
    c.args(args).current_dir(dir).env_clear().env("HOME", dir).env("PATH", "/usr/bin:/bin").env("STATE_DIR", dir.join(".state")).env("STATE_ADDR", format!("127.0.0.1:{port}")).env("STATE_PUBLIC_URL", format!("http://127.0.0.1:{port}"));
    c
}

fn serve(dir: &Path, port: u16, args: &[&str]) -> Run {
    let r = Run(state(dir, port, args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    until("the port to answer", || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    r
}

fn until(what: &str, ok: impl Fn() -> bool) {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed() < Duration::from_secs(60), "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn post(url: &str, token: &str, body: Value) -> String {
    ureq::post(url).set("Authorization", &format!("Bearer {token}")).set("X-State", "1").send_json(body).unwrap().into_string().unwrap()
}

fn folder(name: &str) -> (PathBuf, u16) {
    let d = scratch::dir(&format!("team-{name}"));
    (std::fs::canonicalize(d).unwrap(), scratch::port())
}

#[test]
fn a_machine_that_starts_without_the_server_keeps_the_teams_freezes() {
    let ((cloud, cport), (home, port)) = (folder("cloud"), folder("laptop"));
    let out = String::from_utf8(state(&cloud, cport, &["cloud", "init", "team"]).output().unwrap().stdout).unwrap();
    let admin = out.lines().find_map(|l| l.strip_prefix("admin")).unwrap().trim().to_string();
    let token = String::from_utf8(state(&cloud, cport, &["cloud", "token", "team", "laptop", "operator"]).output().unwrap().stdout).unwrap().trim().to_string();
    let server = serve(&cloud, cport, &["serve", "--cloud"]);
    let ws = format!("http://127.0.0.1:{cport}/w/team");

    let shop = home.join("shop");
    std::fs::create_dir_all(&shop).unwrap();
    std::fs::write(shop.join("price.ts"), "export const price = 1;\n").unwrap();
    for a in [&["init", "-q", "-b", "main"][..], &["add", "."], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init"]] {
        assert!(Command::new("git").arg("-C").arg(&shop).args(a).status().unwrap().success());
    }
    assert!(state(&shop, port, &["join", &format!("{ws}#token={token}")]).env("STATE_DIR", home.join(".state")).output().unwrap().status.success());
    let daemon = serve(&home, port, &["serve"]);
    let hook = |event: &str| post(&format!("http://127.0.0.1:{port}/v1/hook/claude"), "", json!({"hook_event_name": event, "session_id": "s1", "cwd": shop, "prompt": "raise the price", "tool_name": "Write", "tool_input": {"file_path": shop.join("price.ts")}}));
    hook("UserPromptSubmit");
    let agents = || post(&format!("{ws}/v1/rpc"), &admin, json!({"method": "agents.list", "params": {}}));
    until("the team to know the session", || agents().contains("laptop:/"));
    let agents: Value = serde_json::from_str(&agents()).unwrap();
    let repo = agents["result"][0]["repo"].as_str().unwrap().to_string();
    post(&format!("{ws}/v1/rpc"), &admin, json!({"method": "lock.freeze", "params": {"resources": [format!("file:{repo}/price.ts")], "reason": "release day", "kind": "human"}}));
    until("the freeze to bind", || hook("PreToolUse").contains("deny"));

    daemon.stop();
    server.stop();
    let _daemon = serve(&home, port, &["serve"]);
    assert!(hook("PreToolUse").contains("release day"), "the freeze is gone after a restart without the server");
}

/// `STATE_WITHHOLD=api`: the signatures stay on the machine from the first moment, when the index of
/// a worktree goes to the cloud as a whole.
#[test]
fn a_withheld_api_stays_on_its_machine() {
    let ((cloud, cport), (home, port)) = (folder("withhold-cloud"), folder("withhold"));
    let out = String::from_utf8(state(&cloud, cport, &["cloud", "init", "team"]).output().unwrap().stdout).unwrap();
    let admin = out.lines().find_map(|l| l.strip_prefix("admin")).unwrap().trim().to_string();
    let token = String::from_utf8(state(&cloud, cport, &["cloud", "token", "team", "laptop", "operator"]).output().unwrap().stdout).unwrap().trim().to_string();
    let _server = serve(&cloud, cport, &["serve", "--cloud"]);
    let ws = format!("http://127.0.0.1:{cport}/w/team");
    let shop = home.join("shop");
    std::fs::create_dir_all(&shop).unwrap();
    std::fs::write(shop.join("price.ts"), "export function margin(ofAcme: number): number { return ofAcme }\n").unwrap();
    for a in [&["init", "-q", "-b", "main"][..], &["add", "."], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init"]] {
        assert!(Command::new("git").arg("-C").arg(&shop).args(a).status().unwrap().success());
    }
    let _daemon = Run(state(&home, port, &["serve", "--upstream", &ws, "--token", &token]).env("STATE_WITHHOLD", "api").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    until("the port to answer", || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    post(&format!("http://127.0.0.1:{port}/v1/hook/claude"), "", json!({"hook_event_name": "SessionStart", "session_id": "s1", "cwd": shop}));
    let ask = |method: &str, params: Value| serde_json::from_str::<Value>(&post(&format!("{ws}/v1/rpc"), &admin, json!({"method": method, "params": params}))).unwrap()["result"].take();
    until("the team to know the session", || ask("agents.list", json!({}))[0]["repo"].is_string());
    let file = format!("file:{}/price.ts", ask("agents.list", json!({}))[0]["repo"].as_str().unwrap());
    let api = || ask("view.file", json!({"resource": file}))["api"].to_string();
    until("the index to arrive", || api().len() > 4);
    assert!(!api().contains("ofAcme"), "the cloud has the signature: {}", api());
}

/// Without the operator key a program on a connected machine speaks for this machine's agents. The
/// machine's own token is an operator's, and does not make it the voice of another machine's agent.
#[test]
fn without_the_key_nobody_speaks_for_another_machines_agent() {
    let ((cloud, cport), (home, port)) = (folder("voice-cloud"), folder("voice"));
    state(&cloud, cport, &["cloud", "init", "team"]).output().unwrap();
    let token = |name: &str, role: &str| String::from_utf8(state(&cloud, cport, &["cloud", "token", "team", name, role]).output().unwrap().stdout).unwrap().trim().to_string();
    let (laptop, ci) = (token("laptop", "operator"), token("ci", "agent"));
    let _server = serve(&cloud, cport, &["serve", "--cloud"]);
    let ws = format!("http://127.0.0.1:{cport}/w/team");
    post(&format!("{ws}/v1/hook/claude"), &ci, json!({"hook_event_name": "SessionStart", "session_id": "s-ci", "cwd": "/work/shop"}));
    let me: Value = serde_json::from_str(&post(&format!("{ws}/v1/rpc"), &ci, json!({"method": "agents.list"}))).unwrap();
    let me = me["result"][0]["id"].as_str().unwrap().to_string();
    let granted = post(&format!("{ws}/v1/rpc"), &ci, json!({"method": "claim.acquire", "params": {"agent": me, "resources": ["db:orders"]}}));
    assert!(granted.contains("\"granted\":true"), "{granted}");
    let _daemon = serve(&home, port, &["serve", "--upstream", &ws, "--token", &laptop]);
    let local = |body: Value| match ureq::post(&format!("http://127.0.0.1:{port}/v1/rpc")).set("X-State", "1").send_json(body) {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r.into_string().unwrap(),
        Err(e) => panic!("{e}"),
    };
    until("the link to be up", || local(json!({"method": "agents.list"})).contains(&me));
    let said = local(json!({"method": "claim.release", "params": {"agent": me, "resources": ["db:orders"]}}));
    assert!(!said.contains("\"released\":1"), "a program on the laptop, without the key, gave back the lock of {me}, which works for ci: {said}");
}

/// `others` without the operator key: on a connected machine an agent gives back the locks of that
/// machine's agents, not a colleague's and no freeze, though the machine's token is an operator's.
#[test]
fn without_the_key_a_machine_gives_back_its_own_agents_locks_only() {
    let ((cloud, cport), (home, port)) = (folder("others-cloud"), folder("others"));
    state(&cloud, cport, &["cloud", "init", "team"]).output().unwrap();
    let token = |name: &str, role: &str| String::from_utf8(state(&cloud, cport, &["cloud", "token", "team", name, role]).output().unwrap().stdout).unwrap().trim().to_string();
    let (laptop, devbox, boss) = (token("laptop", "operator"), token("devbox", "agent"), token("boss", "operator"));
    let _server = serve(&cloud, cport, &["serve", "--cloud"]);
    let ws = format!("http://127.0.0.1:{cport}/w/team");
    let team = |token: &str, method: &str, params: Value| post(&format!("{ws}/v1/rpc"), token, json!({"method": method, "params": params}));
    post(&format!("{ws}/v1/hook/claude"), &devbox, json!({"hook_event_name": "SessionStart", "session_id": "s-dev", "cwd": "devbox:/work"}));
    let agents: Value = serde_json::from_str(&team(&boss, "agents.list", json!({}))).unwrap();
    let theirs = agents["result"][0]["id"].as_str().unwrap().to_string();
    assert!(team(&devbox, "claim.acquire", json!({"agent": theirs, "resources": ["db:theirs"]})).contains("\"granted\":true"));
    assert!(team(&boss, "lock.freeze", json!({"resources": ["db:frozen"], "reason": "release day"})).contains("\"granted\":true"));

    let _daemon = serve(&home, port, &["serve", "--upstream", &ws, "--token", &laptop]);
    let key = std::fs::read_to_string(home.join(".state/operator.token")).unwrap();
    let ask = |key: &str, params: Value| match ureq::post(&format!("http://127.0.0.1:{port}/v1/rpc")).set("X-State", "1").set("X-State-Operator", key.trim()).send_json(json!({"method": params["m"], "params": params["p"]})) {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r.into_string().unwrap(),
        Err(e) => panic!("{e}"),
    };
    let (one, two) = (home.join("one"), home.join("two"));
    for (d, s) in [(&one, "s1"), (&two, "s2")] {
        std::fs::create_dir_all(d).unwrap();
        post(&format!("http://127.0.0.1:{port}/v1/hook/codex"), "", json!({"hook_event_name": "SessionStart", "session_id": s, "cwd": d}));
    }
    until("the team to know both sessions", || team(&boss, "agents.list", json!({})).matches("laptop:/").count() >= 2);
    assert!(ask("", json!({"m": "claim.acquire", "p": {"kind": "codex", "cwd": one, "resources": ["db:mine", "db:script"]}})).contains("\"granted\":true"));

    let give_back = |key: &str, r: &str| ask(key, json!({"m": "claim.release", "p": {"kind": "codex", "cwd": two, "resources": [r], "others": true, "reason": "it is in my way"}}));
    for r in ["db:theirs", "db:frozen"] {
        let said = give_back("", r);
        assert!(!said.contains("\"released\":1") && said.contains("human") && said.contains("wait_s"), "{r}: {said}");
    }
    assert!(give_back("", "db:mine").contains("\"released\":1"), "an agent of the same machine");
    // a script that does not say who it is, is this machine's too
    let script = |r: &str| ask("", json!({"m": "claim.release", "p": {"resources": [r], "others": true, "reason": "clean up"}}));
    assert!(script("db:script").contains("\"released\":1") && !script("db:theirs").contains("\"released\":1"));
    // the human of this machine, with the key
    for r in ["db:theirs", "db:frozen"] {
        let said = ask(&key, json!({"m": "claim.release", "p": {"resources": [r], "others": true, "reason": "asked"}}));
        assert!(said.contains("\"released\":1"), "{r}: {said}");
    }
}

/// A cloud with the workspace "team", and one machine of it with a session at work.
struct Team {
    cloud: PathBuf,
    cport: u16,
    admin: String,
    home: PathBuf,
    port: u16,
    shop: PathBuf,
    server: Option<Run>,
    daemon: Option<Run>,
}

impl Team {
    fn new(name: &str) -> Team {
        let ((cloud, cport), (home, port)) = (folder(&format!("{name}-cloud")), folder(&format!("{name}-laptop")));
        let said = |args: &[&str]| String::from_utf8(state(&cloud, cport, args).output().unwrap().stdout).unwrap();
        let admin = said(&["cloud", "init", "team"]).lines().find_map(|l| l.strip_prefix("admin")).unwrap().trim().to_string();
        let token = said(&["cloud", "token", "team", "laptop", "operator"]).trim().to_string();
        let server = serve(&cloud, cport, &["serve", "--cloud"]);
        let shop = home.join("shop");
        std::fs::create_dir_all(&shop).unwrap();
        std::fs::write(shop.join("price.ts"), "export const price = 1;\n").unwrap();
        for a in [&["init", "-q", "-b", "main"][..], &["add", "."], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init"]] {
            assert!(Command::new("git").arg("-C").arg(&shop).args(a).status().unwrap().success());
        }
        assert!(state(&shop, port, &["join", &format!("http://127.0.0.1:{cport}/w/team#token={token}")]).env("STATE_DIR", home.join(".state")).output().unwrap().status.success());
        let daemon = serve(&home, port, &["serve"]);
        let t = Team { cloud, cport, admin, home, port, shop, server: Some(server), daemon: Some(daemon) };
        t.hook("s1", "UserPromptSubmit");
        until("the team to know the session", || t.log().contains("\"intention\""));
        t
    }

    fn hook(&self, session: &str, event: &str) -> String {
        post(&format!("http://127.0.0.1:{}/v1/hook/claude", self.port), "", json!({"hook_event_name": event, "session_id": session, "cwd": self.shop, "prompt": "raise the price", "tool_name": "Write", "tool_input": {"file_path": self.shop.join("price.ts")}, "tool_response": {"success": true}}))
    }

    fn ask(&self, method: &str, params: Value) -> Value {
        serde_json::from_str(&post(&format!("http://127.0.0.1:{}/w/team/v1/rpc", self.cport), &self.admin, json!({"method": method, "params": params}))).unwrap()
    }

    fn log(&self) -> String {
        self.ask("log.after", json!({"since": 0, "limit": 9999}))["result"]["events"].to_string()
    }

    fn agent(&self) -> String {
        self.ask("agents.list", json!({}))["result"][0]["id"].as_str().unwrap().to_string()
    }

    /// The human writes to an agent.
    fn say(&self, agent: &str, text: &str) {
        assert_eq!(self.ask("note.send", json!({"to": agent, "text": text, "kind": "human"}))["ok"], true);
    }

    /// How far the machine's copy of the log is.
    fn copy_version(&self) -> u64 {
        let v: Value = serde_json::from_str(&post(&format!("http://127.0.0.1:{}/v1/rpc", self.port), "", json!({"method": "log.after", "params": {"since": 0, "cwd": self.shop}}))).unwrap();
        v["result"]["version"].as_u64().unwrap()
    }

    fn stop_server(&mut self) {
        self.server.take().unwrap().stop();
    }

    fn start_server(&mut self) {
        self.server = Some(serve(&self.cloud, self.cport, &["serve", "--cloud"]));
    }

    /// `docs/self-host.md`, Backups: "Copy the directory with the server stopped".
    fn copy(&self, from: &str, to: &str) {
        let _ = std::fs::remove_dir_all(self.cloud.join(to));
        assert!(Command::new("cp").arg("-a").arg(self.cloud.join(from)).arg(self.cloud.join(to)).status().unwrap().success());
    }
}

/// The copy of the team's state on a machine can be made again from the server: a damaged one does not
/// take the machine out of the team.
#[test]
fn a_damaged_copy_does_not_take_the_machine_out_of_the_team() {
    let mut t = Team::new("copy");
    t.daemon.take().unwrap().stop();
    let edge = std::fs::read_dir(t.home.join(".state/edge")).unwrap().next().unwrap().unwrap().path();
    for f in ["state.db-wal", "state.db-shm"] {
        let _ = std::fs::remove_file(edge.join(f));
    }
    std::fs::write(edge.join("state.db"), "not a database ".repeat(400)).unwrap();
    t.daemon = Some(serve(&t.home, t.port, &["serve"]));
    t.hook("s2", "UserPromptSubmit");
    let told = Instant::now();
    while !t.log().contains("\"s2\"") {
        let status = String::from_utf8(state(&t.shop, t.port, &["status"]).env("STATE_DIR", t.home.join(".state")).output().unwrap().stdout).unwrap();
        assert!(told.elapsed() < Duration::from_secs(10), "the team does not see the session, and `state status` says:\n{status}");
        std::thread::sleep(Duration::from_millis(200));
    }
    let status = String::from_utf8(state(&t.shop, t.port, &["status"]).env("STATE_DIR", t.home.join(".state")).output().unwrap().stdout).unwrap();
    assert!(status.contains("PROBLEM") && status.contains("made again from the server"), "{status}");
    assert!(std::fs::read_dir(&edge).unwrap().flatten().any(|f| f.file_name().to_string_lossy().starts_with("state.db.damaged-")), "the damaged file is not kept");
}

/// What people tell a session after such a return reaches it. Ids are made of places in the log, so the
/// messages the machine heard before have the ids of new ones now.
#[test]
fn a_message_from_a_server_with_an_older_log_is_heard() {
    let mut t = Team::new("ids");
    let agent = t.agent();
    let say = |t: &Team, what: &str| (0..10).for_each(|i| {
        t.say(&agent, &format!("{what} {i}."));
        if i == 4 {
            t.ask("attention.snooze", json!({"id": "x", "minutes": 1})); // (one event more: the ids meet at any start)
        }
    });
    t.stop_server();
    t.copy(".state", "backup");
    t.start_server();
    say(&t, "before");
    let knew = t.log().matches("\"notified\"").count();
    assert_eq!(knew, 10);
    until("the machine to have them", || t.copy_version() >= 20);
    t.stop_server();
    t.copy("backup", ".state");
    t.start_server();
    say(&t, "after");
    let (mut heard, since) = (String::new(), Instant::now());
    let missed = |heard: &str| (0..10).filter(|i| !heard.contains(&format!("after {i}."))).collect::<Vec<_>>();
    while !missed(&heard).is_empty() && since.elapsed() < Duration::from_secs(40) {
        heard += &t.hook("s1", "UserPromptSubmit");
        std::thread::sleep(Duration::from_millis(250));
    }
    let unread = t.ask("notify.list", json!({"agent": agent}))["result"].as_array().unwrap().len();
    assert_eq!(missed(&heard), Vec::<i32>::new(), "messages of the human that the session never got ({unread} count as unread)");
}

/// A server that comes back from its backup (or after a power cut) has an older log than its machines
/// knew: a wake-up asked then is seen to like any other.
#[test]
fn a_machine_answers_a_wake_up_from_a_server_with_an_older_log() {
    let mut t = Team::new("wake");
    let agent = t.agent();
    let answered = |t: &Team| t.log().contains("\"phase\":\"failed\"");
    let wake = |t: &Team| assert_eq!(t.ask("agent.wake", json!({"id": agent, "text": "go on", "by": "human"}))["ok"], true);
    t.stop_server();
    t.copy(".state", "backup");
    t.start_server();
    (0..20).for_each(|i| t.say(&agent, &format!("note {i}")));
    wake(&t);
    until("the machine to answer (the session is at work)", || answered(&t));
    let knew = t.copy_version();
    t.stop_server();
    t.copy("backup", ".state");
    t.start_server();
    assert!(!answered(&t));
    until("the machine to follow the server again", || t.copy_version() < knew);
    wake(&t);
    let asked = Instant::now();
    while !answered(&t) {
        assert!(asked.elapsed() < Duration::from_secs(15), "nobody answers the wake-up");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// What a session did while the server was away reaches the team also when the server that comes back
/// has never heard of the session.
#[test]
fn work_of_an_outage_reaches_a_server_with_an_older_log() {
    let mut t = Team::new("younger");
    t.stop_server();
    t.copy(".state", "backup");
    t.start_server();
    until("the machine to be back", || {
        t.hook("s2", "UserPromptSubmit");
        t.log().contains("\"s2\"")
    });
    let known = Instant::now();
    while known.elapsed() < Duration::from_secs(3) {
        t.hook("s2", "UserPromptSubmit"); // (until the machine's copy has the session too)
        std::thread::sleep(Duration::from_millis(100));
    }
    t.stop_server();
    std::fs::write(t.shop.join("price.ts"), "export const price = 2;\n").unwrap();
    t.hook("s2", "PostToolUse");
    t.copy("backup", ".state");
    t.start_server();
    until("the session to be back", || {
        t.hook("s2", "UserPromptSubmit");
        t.log().contains("\"s2\"")
    });
    let back = Instant::now();
    while !t.log().contains("\"touched\"") {
        assert!(back.elapsed() < Duration::from_secs(15), "the edit made while the server was away is lost");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The server's log is longer again than what a machine knew before the machine asks: the numbers go
/// on without a gap, but they are other events.
#[test]
fn a_server_whose_new_log_is_longer_is_told_apart_too() {
    let mut t = Team::new("longer");
    let agent = t.agent();
    t.stop_server();
    t.copy(".state", "backup");
    t.start_server();
    (0..5).for_each(|i| t.say(&agent, &format!("before {i}.")));
    until("the machine to have them", || t.copy_version() >= 10);
    // (its daemon is away meanwhile, with steps that name them in its outbox)
    t.stop_server();
    assert!(t.hook("s1", "UserPromptSubmit").contains("before 0."));
    t.daemon.take().unwrap().stop();
    t.copy("backup", ".state");
    t.start_server();
    (0..40).for_each(|i| t.say(&agent, &format!("after {i}.")));
    t.daemon = Some(serve(&t.home, t.port, &["serve"]));
    let (mut heard, since) = (String::new(), Instant::now());
    let missed = |heard: &str| (0..40).filter(|i| !heard.contains(&format!("after {i}."))).collect::<Vec<_>>();
    while !missed(&heard).is_empty() && since.elapsed() < Duration::from_secs(20) {
        heard += &t.hook("s1", "UserPromptSubmit");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(missed(&heard), Vec::<i32>::new(), "messages of the human that the session never got");
}
