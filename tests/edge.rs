//! A machine of a team, as the built binary runs it: a cloud server, `state join`, a daemon.
#![cfg(unix)]

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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
        assert!(t.elapsed() < Duration::from_secs(20), "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn post(url: &str, token: &str, body: Value) -> String {
    ureq::post(url).set("Authorization", &format!("Bearer {token}")).set("X-State", "1").send_json(body).unwrap().into_string().unwrap()
}

fn folder(name: &str) -> (PathBuf, u16) {
    let d = std::env::temp_dir().join(format!("state-team-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    (std::fs::canonicalize(d).unwrap(), port)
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
    for d in [cloud, home] {
        let _ = std::fs::remove_dir_all(d);
    }
}
