//! The commands a newcomer runs, as they run them: the built binary, a throwaway home, and fake
//! `systemctl`, `launchctl`, `claude`, `codex` and browser openers in front of the PATH.
#![cfg(unix)]

use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Home {
    dir: PathBuf,
    port: u16,
}

impl Home {
    fn new(name: &str) -> Home {
        let dir = std::env::temp_dir().join(format!("state-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        for fake in ["systemctl", "launchctl", "claude", "codex", "cursor", "agy", "xdg-open", "open"] {
            let p = dir.join("bin").join(fake);
            // a service manager that is not there; everything else notes what it was asked
            let ok = !fake.ends_with("ctl");
            std::fs::write(&p, format!("#!/bin/sh\necho {fake} \"$@\" >> \"$HOME/asked\"\nexit {}\n", if ok { 0 } else { 1 })).unwrap();
            std::fs::set_permissions(&p, PermissionsExt::from_mode(0o755)).unwrap();
        }
        // below the ports the system hands out, so that nothing else gets it meanwhile
        static N: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
        let port = 20_000 + (std::process::id() % 600) as u16 * 20 + N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Home { dir, port }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_state"));
        c.args(args).current_dir(&self.dir).env_clear().env("HOME", &self.dir).env("PATH", format!("{}:/usr/bin:/bin", self.dir.join("bin").display()));
        c.env("STATE_ADDR", format!("127.0.0.1:{}", self.port));
        c
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        said(self.cmd(args).output().unwrap())
    }

    fn write(&self, file: &str, text: &str) {
        let p = self.dir.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.dir.join(file)).unwrap_or_default()
    }

    fn json(&self, file: &str) -> Value {
        serde_json::from_str(&self.read(file)).unwrap_or_else(|e| panic!("{file}: {e}\n{}", self.read(file)))
    }
}

/// What answers on this home's port, or null.
fn health(h: &Home) -> Value {
    use std::io::{Read, Write};
    let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", h.port)) else { return Value::Null };
    let _ = write!(s, "GET /v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    let mut text = String::new();
    let _ = s.read_to_string(&mut text);
    text.split_once("\r\n\r\n").and_then(|(_, b)| serde_json::from_str(b).ok()).unwrap_or(Value::Null)
}

fn wait_for(what: impl Fn() -> bool) {
    for _ in 0..200 {
        if what() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("it did not happen");
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = self.cmd(&["down"]).output();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn said(o: Output) -> (i32, String, String) {
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).to_string(), String::from_utf8_lossy(&o.stderr).to_string())
}

/// Every file under a folder, with its contents.
fn files(d: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(d).unwrap().flatten() {
        if e.path().is_dir() {
            out.push((e.path(), vec![]));
            out.extend(files(&e.path()));
        } else {
            out.push((e.path(), std::fs::read(e.path()).unwrap()));
        }
    }
    out.sort();
    out
}

#[test]
fn install_keeps_what_a_repository_has() {
    let h = Home::new("install");
    // tabs, own order, someone else's hooks (one in a group with State's old one)
    let settings = "{\n\t\"permissions\": {\"deny\": [\"Read(.env)\"]},\n\t\"hooks\": {\n\t\t\"PreToolUse\": [{\"matcher\": \"Bash\", \"hooks\": [{\"type\": \"command\", \"command\": \"./scripts/my-state-hook.sh\"}]}],\n\t\t\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"./done.sh\"}, {\"type\": \"command\", \"command\": \"'/old/state-hook' claude\"}]}]\n\t},\n\t\"env\": {\"А\": \"б\"}\n}\n";
    h.write("shop/.claude/settings.json", settings);
    h.write("shop/.codex/hooks.json", r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "echo done"}]}]}}"#);
    h.write("shop/.mcp.json", r#"{"mcpServers": {"db": {"command": "db"}, "state": {"command": "/old/state", "env": {"STATE_CHANNEL": "1"}}}}"#);
    let (rc, out, err) = h.run(&["install", "shop"]);
    assert_eq!(rc, 0, "{out}{err}");
    let c = h.json("shop/.claude/settings.json");
    assert_eq!(c["permissions"], json!({"deny": ["Read(.env)"]}));
    assert_eq!(c["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "./scripts/my-state-hook.sh");
    assert_eq!(c["hooks"]["PreToolUse"].as_array().unwrap().len(), 2, "{c:#}");
    assert_eq!(c["hooks"]["Stop"][0]["hooks"], json!([{"type": "command", "command": "./done.sh"}]));
    assert_eq!(c["hooks"]["Stop"].as_array().unwrap().len(), 2, "{c:#}");
    // Claude Code says which subagent works, and calls State's tools; Codex knows no such events
    for (file, has) in [("shop/.claude/settings.json", true), ("shop/.codex/hooks.json", false)] {
        assert_eq!(["SubagentStart", "SubagentStop"].map(|e| h.json(file)["hooks"][e].is_array()), [has; 2], "{file}");
    }
    assert!(c["hooks"]["PreToolUse"][1]["matcher"].as_str().unwrap().contains("|mcp__state__.*)"), "{c:#}");
    let text = h.read("shop/.claude/settings.json");
    assert!(text.starts_with("{\n\t\"permissions\": {\"deny\": [\"Read(.env)\"]},\n") && text.ends_with("\n\t\"env\": {\"А\": \"б\"}\n}\n"), "{text}");
    assert_eq!(h.read("shop/.claude/settings.json.before-state"), settings);
    assert_eq!(h.json("shop/.codex/hooks.json")["hooks"]["Stop"][0]["hooks"][0]["command"], "echo done");
    assert_eq!(h.json("shop/.mcp.json")["mcpServers"]["db"]["command"], "db");
    let ours = &h.json("shop/.mcp.json")["mcpServers"]["state"];
    assert!(ours["args"] == json!(["mcp", "claude"]) && ours["command"] != "/old/state" && ours["env"] == json!({"STATE_CHANNEL": "1"}), "{ours}");
    // a second time changes nothing
    let before = files(&h.dir.join("shop"));
    assert_eq!(h.run(&["install", "shop"]).0, 0);
    assert_eq!(files(&h.dir.join("shop")), before);
}

#[test]
fn install_leaves_what_it_cannot_read_and_says_so() {
    let h = Home::new("install-odd");
    let odd = [(".claude/settings.json", "{\n  // mine\n  \"permissions\": {\"deny\": [\"Read(.env)\"]},\n}\n"), (".mcp.json", "{\"mcpServers\": {\"db\": {}},}"), (".codex/hooks.json", "{\"hooks\": [1]}")];
    for (f, text) in odd {
        h.write(&format!("shop/{f}"), text);
    }
    let (rc, out, _) = h.run(&["install", "shop"]);
    assert_eq!(rc, 1, "{out}");
    assert_eq!(out.matches("NOT WIRED").count(), 3, "{out}");
    for (f, text) in odd {
        assert_eq!(h.read(&format!("shop/{f}")), text);
    }
    let (rc, _, err) = h.run(&["install", "nowhere"]);
    assert!(rc == 1 && err.contains("no such folder") && !h.dir.join("nowhere").exists(), "{err}");
}

#[test]
fn a_question_or_a_mistake_changes_nothing() {
    let h = Home::new("words");
    let before = files(&h.dir);
    for (args, rc) in [(&["up", "--help"][..], 0), (&["install", "--help"], 0), (&["help", "serve"], 0), (&["cloud", "--help"], 0), (&[], 0), (&["up", "--bogus"], 2), (&["up", "htp://x"], 2), (&["install", "-x"], 2), (&["open", "foo"], 2), (&["upp"], 2), (&["cloud", "what"], 2)] {
        let (code, out, err) = h.run(args);
        assert_eq!(code, rc, "{args:?} {out}{err}");
        assert!(if rc == 0 { out.contains("usage: state") && err.is_empty() } else { err.contains("usage: state") && out.is_empty() }, "{args:?} {out}{err}");
    }
    assert_eq!(files(&h.dir), before);
}

#[test]
fn up_leaves_a_port_that_is_taken_and_every_config() {
    let h = Home::new("taken");
    h.write(".claude/settings.json", "{}\n");
    let l = std::net::TcpListener::bind(("127.0.0.1", h.port)).unwrap();
    let before = files(&h.dir);
    // it accepts and never answers; then it answers as a web server does
    let (rc, _, err) = h.run(&["up", "--no-service"]);
    assert!(rc == 1 && err.contains("Another program answers on 127.0.0.1:") && err.contains("STATE_ADDR="), "{err}");
    let (rc, _, err) = h.run(&["open"]);
    assert!(rc == 1 && err.contains("not the State daemon"), "{err}");
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for mut s in l.incoming().flatten() {
            let _ = s.read(&mut [0; 1024]);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi");
        }
    });
    assert_eq!(h.run(&["up", "--no-service"]).0, 1);
    assert_eq!(h.run(&["status"]).0, 1);
    assert_eq!(files(&h.dir), before, "no agent is wired to a daemon that is not there");
}

#[test]
fn up_works_from_every_shell_and_down_takes_it_all_back() {
    let h = Home::new("up");
    let mine = [
        (".claude/settings.json", "{\n\t\"model\": \"x\",\n\t\"hooks\": {\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"echo\"}]}]},\n\t\"env\": {}\n}"),
        (".codex/hooks.json", "{ \"note\": 1 }\n"),
        (".cursor/hooks.json", "{\"version\": 1, \"hooks\": {\"stop\": [{\"command\": \"echo\"}]}}\n"),
        (".cursor/mcp.json", "{ \"mcpServers\": {\"db\": {\"command\": \"db\"}} }\n"),
    ];
    for (f, t) in mine {
        h.write(f, t);
    }
    let sh = |args: &[&str]| assert!(Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).current_dir(h.dir.join("shop")).output().unwrap().status.success());
    h.write("shop/a.ts", "export const a = 1;\n");
    sh(&["init", "-q", "-b", "main"]);
    sh(&["add", "."]);
    sh(&["commit", "-qm", "a"]);
    let up = || said(h.cmd(&["up", "--no-service"]).current_dir(h.dir.join("shop")).output().unwrap());
    let (rc, out, err) = up();
    assert!(rc == 0 && out.starts_with("State is up.") && out.contains("1 worktree(s), 1 files"), "{out}{err}");
    assert!(out.contains("Claude Code  hooks + MCP + operator MCP") && out.contains("Start your agents as usual"), "{out}");
    let (pid, wired) = (health(&h)["pid"].clone(), h.read(".claude/settings.json"));
    assert!(pid.is_u64());
    // a shell, and an agent, that never heard of STATE_ADDR
    let elsewhere = |bin: &str, args: &[&str]| {
        let mut c = Command::new(bin);
        c.args(args).env_clear().env("HOME", &h.dir).env("PATH", format!("{}:/usr/bin:/bin", h.dir.join("bin").display())).current_dir(h.dir.join("shop"));
        c
    };
    let mut hook = elsewhere(env!("CARGO_BIN_EXE_state-hook"), &["claude"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    use std::io::Write;
    write!(hook.stdin.take().unwrap(), "{}", json!({"hook_event_name": "SessionStart", "session_id": "s1", "cwd": h.dir.join("shop")})).unwrap();
    let (_, brief, _) = said(hook.wait_with_output().unwrap());
    assert!(brief.contains("[state]"), "{brief}");
    let (rc, out, _) = said(elsewhere(env!("CARGO_BIN_EXE_state"), &["status"]).output().unwrap());
    assert!(rc == 0 && out.contains("State is up.") && out.contains(&format!(":{}", h.port)) && out.contains("heard from 1 agent, last"), "{out}");
    // the repository is on the Branches page
    wait_for(|| h.run(&["rpc", "state.snapshot"]).1.contains("\"branch\": \"main\""));
    // again: the same daemon, the same files
    let (rc, out, _) = up();
    assert!(rc == 0 && health(&h)["pid"] == pid && h.read(".claude/settings.json") == wired, "{out}");
    // another build of the command replaces its own daemon
    let newer = h.dir.join("newer/state");
    std::fs::create_dir_all(newer.parent().unwrap()).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_state"), &newer).unwrap();
    let o = elsewhere(newer.to_str().unwrap(), &["up", "--no-service"]).output().unwrap();
    assert!(o.status.success() && health(&h)["pid"].is_u64() && health(&h)["pid"] != pid, "{}", String::from_utf8_lossy(&o.stdout));
    let (rc, out, _) = h.run(&["down", "--unwire"]);
    assert!(rc == 0 && out.contains("The daemon is stopped.") && health(&h).is_null(), "{out}");
    for (f, t) in mine {
        assert_eq!(h.read(f), t, "{f}");
    }
}

#[test]
fn up_says_which_agent_stays_deaf() {
    let h = Home::new("deaf");
    let odd = "{\n  // mine\n  \"model\": \"x\"\n}\n";
    h.write(".claude/settings.json", odd);
    let (rc, out, _) = h.run(&["up", "--no-service"]);
    assert!(rc == 0 && out.contains("NO HOOKS") && out.contains("Not Claude Code: without hooks it hears nothing"), "{out}");
    assert!(h.run(&["status"]).1.contains("NO HOOKS"));
    // wired, then a comment by hand: nothing is claimed that was not done
    let (_, out, _) = h.run(&["down", "--unwire"]);
    assert!(out.contains("settings.json is not plain JSON") && h.read(".claude/settings.json") == odd, "{out}");
}

#[test]
fn down_stops_only_a_daemon_of_its_own() {
    let h = Home::new("down");
    // the number in an old daemon.pid now belongs to something else
    let mut other = Command::new("sleep").arg("60").spawn().unwrap();
    h.write(".state/daemon.pid", &other.id().to_string());
    let (rc, out, _) = h.run(&["down"]);
    assert!(rc == 0 && out.contains("No daemon was running"), "{out}");
    assert!(other.try_wait().unwrap().is_none(), "it was killed");
    let _ = other.kill();
    let _ = other.wait();
    // one a person runs in a terminal
    let mut own = h.cmd(&["serve"]).stderr(std::process::Stdio::null()).spawn().unwrap();
    wait_for(|| !health(&h).is_null());
    let (rc, out, _) = h.run(&["up", "--no-service"]);
    assert!(rc == 0 && out.contains("you started yourself"), "{out}");
    let (rc, out, _) = h.run(&["down"]);
    assert!(rc == 1 && out.contains(&format!("pid {}) still runs", own.id())), "{out}");
    assert!(!health(&h).is_null());
    let _ = own.kill();
    let _ = own.wait();
}

/// The login service, with a systemctl that starts what the unit says.
#[cfg(target_os = "linux")]
#[test]
fn the_service_gets_the_address_and_the_folder() {
    let h = Home::new("service");
    let unit = ".config/systemd/user/state.service";
    let ctl = format!(
        "#!/bin/sh\nU=\"$HOME/{unit}\"\nstop() {{ [ -f \"$HOME/svc\" ] && kill $(cat \"$HOME/svc\") 2>/dev/null; rm -f \"$HOME/svc\"; sleep 0.3; }}\n[ \"$2\" = start ] && [ -f \"$HOME/svc\" ] && exit 0\ncase \"$2\" in\n restart|start) stop; eval \"env -i HOME='$HOME' $(sed -n 's/^Environment=//p' \"$U\" | tr '\\n' ' ') $(sed -n 's/^ExecStart=//p' \"$U\") >/dev/null 2>&1 &\"; echo $! > \"$HOME/svc\";;\n disable) stop;;\nesac\nexit 0\n"
    );
    h.write("bin/systemctl", &ctl);
    let data = h.dir.join("my data");
    let run = |args: &[&str]| said(h.cmd(args).env("STATE_DIR", &data).output().unwrap());
    let (rc, out, err) = run(&["up"]);
    assert!(rc == 0 && out.contains("starts at login (systemd)"), "{out}{err}\n{}", h.read(unit));
    assert_eq!(health(&h)["started_by"], "service");
    assert!(data.join("state.db").exists() && !h.dir.join(".state/state.db").exists());
    let pid = health(&h)["pid"].clone();
    assert!(run(&["up"]).0 == 0 && health(&h)["pid"] == pid, "a second time restarts nothing");
    // without the service: the service goes, one daemon stays
    let (rc, out, err) = run(&["up", "--no-service"]);
    assert!(rc == 0 && health(&h)["started_by"] == "up" && h.read(unit).is_empty(), "{out}{err}");
    let (rc, out, _) = run(&["down"]);
    assert!(rc == 0 && health(&h).is_null(), "{out}");
}

/// A disk that fills up while a config is written costs nobody their settings.
#[test]
fn a_config_that_cannot_be_written_stays_what_it_was() {
    let h = Home::new("full");
    let text = format!("{{\"note\": \"{}\"}}\n", "x".repeat(3_900));
    h.write("shop/.claude/settings.json", &text);
    // files of 4096 bytes at most (ulimit counts blocks of 512): the copy fits, the new text does not
    let o = h.cmd(&[]).get_envs().fold(Command::new("/bin/sh"), |mut c, (k, v)| {
        c.env(k, v.unwrap());
        c
    }).arg("-c").arg("trap '' XFSZ; ulimit -f 8; exec \"$0\" install shop").arg(env!("CARGO_BIN_EXE_state")).current_dir(&h.dir).output().unwrap();
    let (rc, out, err) = said(o);
    assert!(rc == 1 && out.contains("NOT WIRED: cannot write"), "{out}{err}");
    assert!(h.read("shop/.claude/settings.json") == text, "{}", h.read("shop/.claude/settings.json").len());
}

/// A binary under another name knows its own hooks.
#[test]
fn a_renamed_binary_wires_once() {
    let h = Home::new("renamed");
    let bin = h.dir.join("state-0.3");
    std::fs::copy(env!("CARGO_BIN_EXE_state"), &bin).unwrap();
    std::fs::create_dir_all(h.dir.join("shop")).unwrap();
    for _ in 0..2 {
        assert!(Command::new(&bin).args(["install", "shop"]).env("HOME", &h.dir).current_dir(&h.dir).output().unwrap().status.success());
    }
    assert_eq!(h.json("shop/.claude/settings.json")["hooks"]["Stop"].as_array().unwrap().len(), 1);
}

/// `state up` puts the operator server into the user's settings, where an agent State woke finds
/// it as well: it must not get the human's key.
#[test]
fn a_woken_agent_gets_no_operator_server() {
    let h = Home::new("woken");
    for who in ["operator", "supervisor"] {
        let (code, _, err) = said(h.cmd(&["mcp", who]).env("STATE_AGENT", "1").output().unwrap());
        assert!(code == 1 && err.contains("does not act as the human"), "{who}: {code} {err}");
    }
    assert!(!h.dir.join(".state/operator.token").exists());
}
