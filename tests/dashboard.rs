//! The dashboard's script against a real daemon, run by node (`tests/dashboard.js` stands in for the
//! browser). Without node there is nothing to run it with, and these tests pass.
#![cfg(unix)]

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[path = "../src/scratch.rs"]
mod scratch;

/// A daemon with a session in each of two projects, `shop` and `blog`.
struct Daemon {
    dir: PathBuf,
    port: u16,
    child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn new(name: &str) -> Daemon {
        let dir = std::fs::canonicalize(scratch::dir(&format!("dash-{name}"))).unwrap();
        let port = scratch::port();
        let child = Command::new(env!("CARGO_BIN_EXE_state")).args(["serve", "--local"]).current_dir(&dir).env_clear().env("HOME", &dir).env("PATH", "/usr/bin:/bin").env("STATE_DIR", dir.join(".state")).env("STATE_ADDR", format!("127.0.0.1:{port}")).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let d = Daemon { dir, port, child };
        for _ in 0..1_200 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        for (repo, file) in [("shop", "server/auth.ts"), ("blog", "server/post.ts")] {
            let at = d.dir.join(repo);
            std::fs::create_dir_all(at.join("server")).unwrap();
            std::fs::write(at.join(file), "export const a = 1;\n").unwrap();
            for args in [&["init", "-q", "-b", "main"][..], &["add", "."], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", repo]] {
                assert!(Command::new("git").args(args).current_dir(&at).status().unwrap().success());
            }
        }
        d.hook("claude", "s-blog", "blog", json!({"hook_event_name": "SessionStart"}));
        // (the page lists the agents by id, the last one first: this one comes first)
        d.hook("codex", "s-shop", "shop", json!({"hook_event_name": "SessionStart"}));
        d
    }

    fn hook(&self, kind: &str, session: &str, repo: &str, mut body: Value) -> String {
        body["session_id"] = json!(session);
        body["cwd"] = json!(self.dir.join(repo));
        ureq::post(&format!("http://127.0.0.1:{}/v1/hook/{kind}", self.port)).send_json(body).unwrap().into_string().unwrap()
    }

    fn key(&self) -> String {
        std::fs::read_to_string(self.dir.join(".state/operator.token")).unwrap().trim().to_string()
    }

    fn rpc(&self, method: &str, params: Value) -> Value {
        let r = ureq::post(&format!("http://127.0.0.1:{}/v1/rpc", self.port)).set("X-State", "1").set("X-State-Operator", &self.key()).send_json(json!({"method": method, "params": params}));
        r.unwrap().into_json::<Value>().unwrap()["result"].clone()
    }

    /// What the page shows or does in a scene of `dashboard.js`; None without node.
    fn page(&self, scene: &str) -> Option<Value> {
        let js = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/dashboard.js");
        let o = Command::new("node").arg(js).args([scene, &format!("http://127.0.0.1:{}", self.port), &self.key()]).output().ok()?;
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        Some(serde_json::from_slice(&o.stdout).unwrap())
    }
}

/// "Freeze a file…" while the page shows one project is about that project.
#[test]
fn a_freeze_from_the_page_is_of_the_project_it_shows() {
    let d = Daemon::new("freeze");
    let Some(page) = d.page("freeze") else { return };
    assert_eq!(page["toast"], "Frozen");
    let edit = d.hook("claude", "s-blog", "blog", json!({"hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": {"file_path": d.dir.join("blog/server/post.ts")}}));
    assert!(edit.contains("\"deny\""), "the page shows the blog and said Frozen; frozen is {}, and the blog's file can be edited", page["claims"]);
}

/// What happened while the connection was away is on the page once it says "Live" again; and a stream the
/// browser gave up (a proxy's 502 during a restart) is opened anew.
#[test]
fn the_page_catches_up_after_a_lost_connection() {
    let d = Daemon::new("reconnect");
    let Some(page) = d.page("reconnect") else { return };
    let closed = d.page("closed").unwrap();
    assert!(page["live"] == true && page["tasks"] == json!(["While you were away"]) && closed["streams"].as_u64() > Some(1), "after it came back: {page}; after the browser closed the stream: {closed}");
}

/// The banner counts what happened since the human looked, however much came after it.
#[test]
fn since_you_last_looked_is_all_of_it() {
    let d = Daemon::new("since");
    let Some(page) = d.page("since") else { return };
    assert!(page["banner"].as_str().unwrap().contains("30 decisions"), "30 decisions and 320 tasks later the banner is: {page}");
}

#[test]
fn the_page_says_who_paused_and_what_is_not_pushed() {
    let d = Daemon::new("words");
    let agents = d.rpc("agents.list", json!({}));
    d.rpc("agent.control", json!({"by": "supervisor", "id": agents[0]["id"], "paused": true}));
    let Some(page) = d.page("words") else { return };
    assert!(!page["card"].as_str().unwrap().contains("by you") && page["remote"] != "in sync", "paused by the supervisor; main has 3 commits nobody pushed: {page}");
}
