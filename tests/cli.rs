//! The commands a newcomer runs, as they run them: the built binary, a throwaway home, and fake
//! `systemctl`, `launchctl`, `claude`, `codex` and browser openers in front of the PATH.
#![cfg(unix)]

use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[path = "../src/scratch.rs"]
mod scratch;

struct Home {
    dir: PathBuf,
    port: u16,
}

impl Home {
    fn new(name: &str) -> Home {
        let dir = scratch::dir(&format!("cli-{name}"));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        for fake in ["systemctl", "launchctl", "claude", "codex", "cursor", "agy", "xdg-open", "open"] {
            let p = dir.join("bin").join(fake);
            // a service manager that is not there; everything else notes what it was asked
            let ok = !fake.ends_with("ctl");
            std::fs::write(&p, format!("#!/bin/sh\necho {fake} \"$@\" >> \"$HOME/asked\"\nexit {}\n", if ok { 0 } else { 1 })).unwrap();
            std::fs::set_permissions(&p, PermissionsExt::from_mode(0o755)).unwrap();
        }
        Home { dir, port: scratch::port() }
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
    for _ in 0..1_200 {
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
    }
}

/// (By `cp`: a file this process itself writes can still be open in a child that another test starts
/// at that moment, and is then "busy" when it is run.)
fn copy_of_state(to: &Path) {
    assert!(Command::new("cp").arg(env!("CARGO_BIN_EXE_state")).arg(to).status().unwrap().success());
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
    for (args, rc) in [(&["up", "--help"][..], 0), (&["install", "--help"], 0), (&["help", "serve"], 0), (&["cloud", "--help"], 0), (&[], 0), (&["up", "--bogus"], 2), (&["up", "htp://x"], 2), (&["up", "--local", "http://127.0.0.1:1/w/x"], 2), (&["install", "-x"], 2), (&["open", "foo"], 2), (&["upp"], 2), (&["cloud", "what"], 2)] {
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
    copy_of_state(&newer);
    let o = elsewhere(newer.to_str().unwrap(), &["up", "--no-service"]).output().unwrap();
    let said = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success() && health(&h)["pid"].is_u64() && health(&h)["pid"] != pid, "{said}");
    assert!(said.contains("restart the agents that are open now") && !out.contains("restart the agents"), "{said}");
    let (rc, out, _) = h.run(&["down", "--unwire"]);
    assert!(rc == 0 && out.contains("The daemon is stopped.") && health(&h).is_null(), "{out}");
    for (f, t) in mine {
        assert_eq!(h.read(f), t, "{f}");
    }
}

#[test]
fn a_reader_that_leaves_early_breaks_nothing() {
    // `state up | head -1`: nobody reads the rest, and the command still does all it does
    let h = Home::new("pipe");
    h.write(".claude/settings.json", "{}");
    let to_nobody = |args: &[&str]| {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        said(h.cmd(args).stdout(writer).output().unwrap())
    };
    let (code, _, err) = to_nobody(&["up", "--no-service"]);
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(health(&h)["ok"] == true && h.read(".claude/settings.json").contains("state-hook"), "{}", h.read(".claude/settings.json"));
    for args in [&["status"][..], &["value"], &["version"], &["--help"]] {
        let (code, _, err) = to_nobody(args);
        assert_eq!((code, err.as_str()), (0, ""), "{args:?}");
    }
}

#[test]
fn a_hook_lets_the_agent_go_on_when_no_daemon_answers() {
    // Grok Build refuses a tool call whose hook says nothing, and Antigravity may
    let h = Home::new("nobody");
    let hook = |bin: &str, args: &[&str], payload: &str, off: bool| {
        use std::io::Write;
        let mut c = Command::new(bin);
        c.args(args).env_clear().env("HOME", &h.dir).env("STATE_ADDR", format!("127.0.0.1:{}", h.port)).envs(off.then_some(("STATE_DISABLE", "1")));
        let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
        said(child.wait_with_output().unwrap()).1
    };
    for (kind, payload, answer) in [
        ("grok", r#"{"hook_event_name": "preToolUse"}"#, r#"{"permission":"allow"}"#),
        ("grok", r#"{"hook_event_name":"beforeSubmitPrompt"}"#, r#"{"continue":true}"#),
        ("cursor", r#"{"hook_event_name":"stop"}"#, "{}"),
        ("grok", "not JSON", r#"{"continue":true,"permission":"allow"}"#),
        ("antigravity", r#"{"hookEventName": "PreToolUse"}"#, r#"{"decision":"allow"}"#),
        ("antigravity", r#"{"hookEventName": "Stop"}"#, "{}"),
        ("claude", r#"{"hook_event_name": "PreToolUse"}"#, ""),
    ] {
        for off in [false, true] {
            assert_eq!(hook(env!("CARGO_BIN_EXE_state-hook"), &[kind], payload, off), answer, "state-hook {kind} {payload}");
            assert_eq!(hook(env!("CARGO_BIN_EXE_state"), &["hook", kind], payload, off), answer, "state hook {kind} {payload}");
        }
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

/// A systemctl that starts what the unit says, unless the file `nobus` is there: a shell without the
/// user's session (sudo, cron) cannot reach the service manager.
#[cfg(target_os = "linux")]
fn with_a_service_manager(h: &Home) -> &'static str {
    let unit = ".config/systemd/user/state.service";
    let ctl = format!(
        "#!/bin/sh\n[ -f \"$HOME/nobus\" ] && exit 1\nU=\"$HOME/{unit}\"\nstop() {{ [ -f \"$HOME/svc\" ] && kill $(cat \"$HOME/svc\") 2>/dev/null; rm -f \"$HOME/svc\"; sleep 0.3; }}\n[ \"$2\" = start ] && [ -f \"$HOME/svc\" ] && exit 0\ncase \"$2\" in\n restart|start) stop; cd /; eval \"env -i HOME='$HOME' $(sed -n 's/^Environment=//p' \"$U\" | tr '\\n' ' ') $(sed -n 's/^ExecStart=//p' \"$U\") >/dev/null 2>&1 &\"; echo $! > \"$HOME/svc\";;\n disable) stop;;\nesac\nexit 0\n"
    );
    h.write("bin/systemctl", &ctl);
    unit
}

/// The login service gets the address and the folder.
#[cfg(target_os = "linux")]
#[test]
fn the_service_gets_the_address_and_the_folder() {
    let h = Home::new("service");
    let unit = with_a_service_manager(&h);
    let data = h.dir.join("my data");
    // as a person types it: the service runs in another folder
    let run = |args: &[&str]| said(h.cmd(args).env("STATE_DIR", "my data").output().unwrap());
    let (rc, out, err) = run(&["up"]);
    assert!(rc == 0 && out.contains("starts at login (systemd)"), "{out}{err}\n{}", h.read(unit));
    assert_eq!(health(&h)["started_by"], "service");
    assert!(data.join("state.db").exists() && !h.dir.join(".state/state.db").exists());
    let pid = health(&h)["pid"].clone();
    assert!(run(&["up"]).0 == 0 && health(&h)["pid"] == pid, "a second time restarts nothing");
    // a setting it does not get is not left to be believed in: what was to stay here would go out
    let (_, out, _) = said(h.cmd(&["up"]).env("STATE_DIR", "my data").env("STATE_WITHHOLD", "all").output().unwrap());
    assert!(out.contains("NOT SET") && out.contains("STATE_WITHHOLD: a login service does not see"), "{out}");
    // without the service: the service goes, one daemon stays
    let (rc, out, err) = run(&["up", "--no-service"]);
    assert!(rc == 0 && health(&h)["started_by"] == "up" && h.read(unit).is_empty() && !out.contains("NOT SET"), "{out}{err}");
    let (rc, out, _) = run(&["down"]);
    assert!(rc == 0 && health(&h).is_null(), "{out}");
}

/// One data folder, one daemon: with another address it moves there, it is not started twice.
#[test]
fn another_address_moves_the_daemon() {
    let h = Home::new("moves");
    let old = Home { dir: h.dir.clone(), port: Home::new("moves-from").port };
    #[cfg(target_os = "linux")]
    let ways = {
        with_a_service_manager(&h);
        [&["up", "--no-service"][..], &["up"]]
    };
    #[cfg(not(target_os = "linux"))]
    let ways = [&["up", "--no-service"][..]];
    for up in ways {
        assert_eq!(old.run(up).0, 0);
        let (rc, out, err) = h.run(up);
        assert!(rc == 0 && health(&h)["pid"].is_u64(), "{up:?} {out}{err}");
        assert!(health(&old).is_null(), "{up:?}: two daemons on one folder");
        assert_eq!(h.run(&["down"]).0, 0);
    }
    // one a person started is theirs to stop
    let mut own = old.cmd(&["serve"]).stderr(std::process::Stdio::null()).spawn().unwrap();
    wait_for(|| !health(&old).is_null());
    h.write(".state/addr", &format!("127.0.0.1:{}", old.port));
    let (rc, _, err) = h.run(&["up", "--no-service"]);
    let pid = own.id();
    let _ = own.kill();
    let _ = own.wait();
    assert!(rc == 1 && err.contains(&format!("pid {pid}")) && health(&h).is_null(), "{err}");
    std::mem::forget(old); // the folder is h's
}

/// A shell that cannot reach the service manager neither loses the service nor misnames it.
#[cfg(target_os = "linux")]
#[test]
fn a_service_out_of_reach_is_left_and_named() {
    let h = Home::new("nobus");
    let unit = with_a_service_manager(&h);
    assert_eq!(h.run(&["up"]).0, 0);
    let (was, pid) = (h.read(unit), health(&h)["pid"].clone());
    h.write("nobus", "");
    let (rc, out, err) = h.run(&["up"]);
    assert!(rc == 0 && out.contains("(systemd)") && !h.dir.join(".state/daemon.pid").exists(), "{out}{err}");
    let (rc, _, err) = h.run(&["up", "--no-service"]);
    assert!(rc == 1 && err.contains("login service"), "{err}");
    let (rc, out, _) = h.run(&["down"]);
    assert!(rc == 1 && out.contains("login service") && !out.contains("yourself"), "{out}");
    assert!(h.read(unit) == was && health(&h)["pid"] == pid);
    std::fs::remove_file(h.dir.join("nobus")).unwrap();
}

/// Alpine's `ps` knows none of the options.
#[cfg(target_os = "linux")]
#[test]
fn down_needs_no_ps() {
    let h = Home::new("ps");
    h.write("bin/ps", "#!/bin/sh\nexit 1\n");
    std::fs::set_permissions(h.dir.join("bin/ps"), PermissionsExt::from_mode(0o755)).unwrap();
    assert_eq!(h.run(&["up", "--no-service"]).0, 0);
    let (rc, out, _) = h.run(&["down"]);
    assert!(rc == 0 && out.contains("The daemon is stopped.") && health(&h).is_null(), "{out}");
}

/// An open dashboard listens for ever: whoever stops or replaces the daemon does not wait for that.
#[test]
fn an_open_dashboard_does_not_hold_up_a_stop() {
    use std::io::{Read, Write};
    let h = Home::new("stream");
    assert_eq!(h.run(&["up", "--no-service"]).0, 0);
    let pid = health(&h)["pid"].to_string();
    let mut s = std::net::TcpStream::connect(("127.0.0.1", h.port)).unwrap();
    write!(s, "GET /v1/stream HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut answer = [0; 15];
    s.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"HTTP/1.1 200 OK");
    let t0 = std::time::Instant::now();
    assert_eq!(h.run(&["down"]).0, 0);
    let there = Command::new("kill").args(["-0", &pid]).stderr(std::process::Stdio::null()).status().unwrap().success();
    assert!(!there && t0.elapsed() < std::time::Duration::from_secs(4), "{:?}", t0.elapsed());
}

/// Two that start at once: one daemon runs, and daemon.pid names that one.
#[test]
fn two_ups_at_once_leave_one_daemon_that_down_stops() {
    let h = Home::new("race");
    for _ in 0..4 {
        let ups: Vec<_> = (0..4).map(|_| h.cmd(&["up", "--no-service"]).stdout(std::process::Stdio::null()).spawn().unwrap()).collect();
        for mut u in ups {
            assert!(u.wait().unwrap().success());
        }
        assert_eq!(h.read(".state/daemon.pid"), health(&h)["pid"].to_string());
        let (rc, out, _) = h.run(&["down"]);
        assert!(rc == 0 && health(&h).is_null(), "{out}");
    }
}

/// A disk that fills up while a config is written costs nobody their settings.
#[test]
fn a_config_that_cannot_be_written_stays_what_it_was() {
    let h = Home::new("full");
    let text = format!("{{\"note\": \"{}\"}}\n", "x".repeat(3_900));
    h.write("shop/.claude/settings.json", &text);
    // files of 4096 bytes at most: the copy fits, the new text does not (`ulimit` counts blocks of 512,
    // in the old bash that is a Mac's `sh`, of 1024)
    let blocks = if cfg!(target_os = "macos") { 4 } else { 8 };
    let o = h.cmd(&[]).get_envs().fold(Command::new("/bin/sh"), |mut c, (k, v)| {
        c.env(k, v.unwrap());
        c
    }).arg("-c").arg(format!("trap '' XFSZ; ulimit -f {blocks}; exec \"$0\" install shop")).arg(env!("CARGO_BIN_EXE_state")).current_dir(&h.dir).output().unwrap();
    let (rc, out, err) = said(o);
    assert!(rc == 1 && out.contains("NOT WIRED: cannot write"), "{out}{err}");
    assert!(h.read("shop/.claude/settings.json") == text, "{}", h.read("shop/.claude/settings.json").len());
}

/// A binary under another name knows its own hooks.
#[test]
fn a_renamed_binary_wires_once() {
    let h = Home::new("renamed");
    let bin = h.dir.join("state-0.3");
    copy_of_state(&bin);
    std::fs::create_dir_all(h.dir.join("shop")).unwrap();
    for _ in 0..2 {
        assert!(Command::new(&bin).args(["install", "shop"]).env("HOME", &h.dir).current_dir(&h.dir).output().unwrap().status.success());
    }
    assert_eq!(h.json("shop/.claude/settings.json")["hooks"]["Stop"].as_array().unwrap().len(), 1);
}

/// The options may come first, as in every other command.
#[test]
fn a_link_after_an_option_is_still_the_link() {
    let h = Home::new("link");
    for args in [["join", "--all", "http://127.0.0.1:1/w/x#token=t"], ["login", "--all", "http://127.0.0.1:1"]] {
        let (rc, _, err) = h.run(&args);
        assert!(rc == 1 && err.contains("cannot reach http://127.0.0.1:1"), "{err}");
    }
}

/// `state rpc` in the human's terminal is the human, in the folder they stand in: a path is a file
/// of that project, and no agent appears that nobody started.
#[test]
fn a_freeze_from_the_terminal_is_the_humans_and_of_this_folder() {
    let h = Home::new("freeze");
    for repo in ["shop", "lib"] {
        h.write(&format!("{repo}/src/a.ts"), "export const a = 1;\n");
        for args in [&["init", "-q"][..], &["add", "."], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", repo]] {
            assert!(Command::new("git").args(args).current_dir(h.dir.join(repo)).status().unwrap().success());
        }
    }
    let up = said(h.cmd(&["up", "--no-service"]).current_dir(h.dir.join("shop")).output().unwrap());
    assert_eq!(up.0, 0, "{up:?}");
    let frozen = said(h.cmd(&["rpc", "lock.freeze", r#"{"resources": ["src/a.ts"], "reason": "release"}"#]).current_dir(h.dir.join("lib")).output().unwrap());
    let seen: Value = serde_json::from_str(&h.run(&["rpc", "state.snapshot"]).1).unwrap();
    h.run(&["down"]);
    assert_eq!(frozen.0, 0, "{frozen:?}");
    let lock = &seen["claims"][0];
    assert!(lock["resource"].as_str().unwrap().starts_with("file:lib~"), "{lock}");
    assert_eq!(lock["agent"], "human", "{lock}");
    assert_eq!(seen["agents"], json!([]), "a human at a terminal is no agent");
}

/// `state up` puts the operator server into the user's settings, where an agent State woke finds
/// it as well: it must not get the human's key.
/// `state recall` in the human's terminal is the human's; in an agent's shell it only looks.
#[test]
fn a_recall_from_the_terminal_is_the_humans() {
    let h = Home::new("recall");
    let shop = repository(&h, "shop");
    std::fs::write(shop.join("net.ts"), "export function retry(send: Send, limit = 3) {\n  for (let n = 0; ; n++) {\n    const got = send();\n    if (got.ok || n >= limit) return got;\n    pause(2 ** n);\n  }\n}\n").unwrap();
    std::fs::write(shop.join("order.ts"), "import { retry } from './net';\nexport const add = () => retry(post);\n").unwrap();
    for args in [&["add", "."][..], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "net"]] {
        assert!(Command::new("git").args(args).current_dir(&shop).status().unwrap().success());
    }
    assert_eq!(h.run(&["up", "--no-service"]).0, 0);
    let recall = |args: &[&str], agent: bool| {
        let mut c = h.cmd(&[&["recall"], args].concat());
        c.current_dir(&shop);
        if agent {
            c.env("CLAUDECODE", "1");
        }
        said(c.output().unwrap())
    };
    let (code, out, err) = recall(&["net.ts#retry", "it hides the \"real\" error"], false);
    assert!(code == 0 && out.contains("add in order.ts uses it") && out.contains("Nobody was told") && out.contains("\"it hides the 'real' error\" --tell"), "{out}{err}");
    let (_, out, _) = recall(&["net.ts#retry"], true);
    assert!(out.contains("add in order.ts uses it"), "an agent's shell may look: {out}");
    let (code, _, err) = recall(&["net.ts#retry", "wrong", "--tell"], true);
    assert!(code == 1 && err.contains("state_tell"), "{err}");
    let (code, out, err) = recall(&["net.ts#retry", "it hides the error", "--tell"], false);
    assert!(code == 0 && out.contains("recalled by the human: \"it hides the error\"") && out.contains("No agent at work builds on it."), "{out}{err}");
    let id = out.split(' ').next().unwrap().to_string();
    assert!(recall(&[], false).1.starts_with(&format!("{id} retry in net.ts")));
    let (code, out, _) = recall(&["--close", &id, "repaired"], false);
    assert!(code == 0 && out.contains("is closed"), "{out}");
    assert_eq!(recall(&[], false).1.trim(), "No recall is open.");
    assert_eq!(recall(&["net.ts#retry", "--tell"], false).0, 2, "without a reason nobody is told");
    assert!(recall(&["net.ts#nothing"], false).2.contains("no function nothing in net.ts"));
}

#[test]
fn a_woken_agent_gets_no_operator_server() {
    let h = Home::new("woken");
    for who in ["operator", "supervisor"] {
        let (code, _, err) = said(h.cmd(&["mcp", who]).env("STATE_AGENT", "1").output().unwrap());
        assert!(code == 1 && err.contains("does not act as the human"), "{who}: {code} {err}");
    }
    assert!(!h.dir.join(".state/operator.token").exists());
}

/// A workspace server with a workspace "team", and what a machine needs to join it.
struct Team {
    home: Home,
    server: std::process::Child,
}

impl Team {
    fn new(name: &str) -> Team {
        let home = Home::new(name);
        assert_eq!(home.run(&["cloud", "init", "team"]).0, 0);
        let server = home.cmd(&["serve", "--cloud"]).stderr(std::process::Stdio::null()).spawn().unwrap();
        wait_for(|| std::net::TcpStream::connect(("127.0.0.1", home.port)).is_ok());
        Team { home, server }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/w/team", self.home.port)
    }

    fn token(&self, machine: &str) -> String {
        self.home.run(&["cloud", "token", "team", machine, "operator"]).1.trim().to_string()
    }

    fn link(&self, machine: &str) -> String {
        format!("{}#token={}", self.url(), self.token(machine))
    }
}

impl Drop for Team {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

fn repository(h: &Home, name: &str) -> PathBuf {
    h.write(&format!("{name}/a.ts"), "export const a = 1;\n");
    for args in [&["init", "-q", "-b", "main"][..], &["add", "."], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", name]] {
        assert!(Command::new("git").args(args).current_dir(h.dir.join(name)).status().unwrap().success());
    }
    h.dir.join(name)
}

/// `state join` ends with "Next: state up": a daemon that runs already has to take the workspace up.
#[test]
fn up_after_a_join_connects_the_daemon_that_runs() {
    let (h, team) = (Home::new("join-up"), Team::new("join-up-cloud"));
    let shop = repository(&h, "shop");
    let run = |args: &[&str]| said(h.cmd(args).current_dir(&shop).output().unwrap());
    assert_eq!(run(&["up", "--no-service"]).0, 0);
    let (rc, out, err) = run(&["join", &team.link("laptop")]);
    assert!(rc == 0 && out.contains("Next: state up"), "{out}{err}");
    let (rc, out, err) = run(&["up", "--no-service"]);
    assert!(rc == 0 && out.contains(&format!("shared with {}", team.url())), "{out}{err}");
    let (_, out, _) = run(&["status"]);
    assert!(out.contains(&format!("{} as \"laptop\"", team.url())), "up said it is shared, the daemon knows no team:\n{out}");
}

/// `state logout` says "Restart State to apply: state up": after it nothing goes to the team.
#[test]
fn up_after_a_logout_stops_sharing() {
    let (h, team) = (Home::new("logout-up"), Team::new("logout-up-cloud"));
    let shop = repository(&h, "shop");
    let run = |args: &[&str]| said(h.cmd(args).current_dir(&shop).output().unwrap());
    assert_eq!(run(&["join", &team.link("laptop")]).0, 0);
    assert_eq!(run(&["up", "--no-service"]).0, 0);
    let (rc, out, _) = run(&["logout"]);
    assert!(rc == 0 && out.contains("Restart State to apply: state up"), "{out}");
    let (rc, out, err) = run(&["up", "--no-service"]);
    assert!(rc == 0 && out.contains("stays on this machine"), "{out}{err}");
    use std::io::Write;
    let mut hook = Command::new(env!("CARGO_BIN_EXE_state-hook"));
    hook.arg("claude").env_clear().env("HOME", &h.dir).env("STATE_ADDR", format!("127.0.0.1:{}", h.port));
    let mut hook = hook.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn().unwrap();
    write!(hook.stdin.take().unwrap(), "{}", json!({"hook_event_name": "SessionStart", "session_id": "s1", "cwd": shop})).unwrap();
    hook.wait().unwrap();
    let token = team.token("reader");
    for _ in 0..40 {
        let seen = said(h.cmd(&["rpc", "agents.list"]).env("STATE_URL", team.url()).env("STATE_TOKEN", &token).output().unwrap()).1;
        assert_eq!(seen.trim(), "[]", "the team still sees who works here after the logout");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A machine whose token was revoked comes back with a new link, also when it is given to `state up`.
#[test]
fn up_with_a_new_link_takes_the_new_token() {
    let (h, team) = (Home::new("relink"), Team::new("relink-cloud"));
    let shop = repository(&h, "shop");
    let run = |args: &[&str]| said(h.cmd(args).current_dir(&shop).output().unwrap());
    let new = team.token("laptop");
    assert_eq!(run(&["up", "--no-service", &team.link("laptop")]).0, 0);
    let (rc, out, err) = run(&["up", "--no-service", &format!("{}#token={new}", team.url())]);
    assert_eq!(rc, 0, "{out}{err}");
    assert_eq!(h.json(".state/config.json")["workspaces"][team.url()]["token"], json!(new), "the link's token was dropped without a word:\n{out}");
}

/// The program moved (another folder, a package manager): `state up` puts every entry right, the MCP
/// servers in Claude Code's and Codex's own lists too, and `state status` does not call a dead one wired.
#[test]
fn up_after_a_move_of_the_program_leaves_no_dead_mcp_server() {
    let h = Home::new("moved-mcp");
    h.write(".claude.json", r#"{"mcpServers": {"state": {"type": "stdio", "command": "/gone/state", "args": ["mcp", "claude"]}, "state-operator": {"type": "stdio", "command": "/gone/state", "args": ["mcp", "operator"]}}}"#);
    h.write(".codex/config.toml", "[mcp_servers.state]\ncommand = \"/gone/state\"\nargs = [\"mcp\", \"codex\"]\n");
    let (_, status, _) = h.run(&["status"]);
    let (rc, out, _) = h.run(&["up", "--no-service"]);
    assert_eq!(rc, 0, "{out}");
    let asked = h.read("asked");
    for (cli, args) in [("claude", "mcp add --scope user state "), ("codex", "mcp add state ")] {
        let told = out.contains(&format!("{cli} mcp"));
        assert!(told || asked.contains(&format!("{cli} {args}")), "{cli} keeps a server at /gone/state, and nothing is said:\n{out}\n{status}");
    }
    assert!(asked.contains("claude mcp remove --scope user state-operator\n") && h.run(&["status"]).1.contains("hooks, NOT WIRED"), "{asked}");
    // what a person set stays theirs: a launcher in front of it, a bare name, settings of their own
    let (claude, codex) = (r#"{"mcpServers": {"state": {"command": "doppler", "args": ["run", "--", "/gone/state", "mcp", "claude"]}, "state-operator": {"command": "state", "args": ["mcp", "operator"]}}}"#, "# [mcp_servers.state-operator]\n[mcp_servers.state]\ncommand = '/gone/state'\nstartup_timeout_sec = 20\n");
    h.write(".claude.json", claude);
    h.write(".codex/config.toml", codex);
    h.write("asked", "");
    let (_, out, _) = h.run(&["up", "--no-service"]);
    let asked = h.read("asked");
    assert!(!asked.lines().any(|l| l.starts_with("claude ")) && asked.contains("codex mcp add state-operator ") && !asked.contains("mcp remove"), "{asked}");
    assert!(out.contains("codex mcp: the server state still runs /gone/state"), "{out}");
}

/// 0.1.0's daemon names neither a protocol nor its folder in its health answer; `state up` after an
/// upgrade meets it, and knows it for State's, and by the log it has open for this folder's own.
#[test]
fn up_knows_a_daemon_of_the_first_release() {
    let h = Home::new("first-release");
    let l = std::net::TcpListener::bind(("127.0.0.1", h.port)).unwrap();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for mut s in l.incoming().flatten() {
            let _ = s.read(&mut [0; 1024]);
            let body = r#"{"ok":true,"version":0,"workspaces":0}"#;
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    // another person's: this folder's log is open nowhere
    let (rc, out, err) = h.run(&["up", "--no-service"]);
    assert!(rc == 1 && err.contains("A State daemon with another data folder answers"), "{out}{err}");
    // ours: a process has it open (a daemon of this build stands in for that part of the old one)
    let port = Home::new("first-release-port").port;
    let mut open = h.cmd(&["serve"]).env("STATE_ADDR", format!("127.0.0.1:{port}")).stderr(std::process::Stdio::null()).spawn().unwrap();
    wait_for(|| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    let (up, status) = (h.run(&["up", "--no-service"]), h.run(&["status"]));
    let _ = open.kill();
    let _ = open.wait();
    assert!(up.0 == 0 && up.1.contains(&format!("pid {}. IT IS ANOTHER BUILD", open.id())), "{up:?}");
    assert!(status.0 == 0 && status.1.contains("NOT THE BUILD OF THIS COMMAND"), "{status:?}");
}

/// A folder has one daemon, also when only the shell that started it knows its address (before 0.4.0
/// no daemon said whose folder it has): a second one would write into the same log.
#[test]
fn a_second_daemon_never_opens_the_same_folder() {
    let h = Home::new("one-writer");
    let other = Home { dir: h.dir.clone(), port: Home::new("one-writer-port").port };
    let mut own = other.cmd(&["serve"]).stderr(std::process::Stdio::null()).spawn().unwrap();
    let pid = own.id();
    wait_for(|| !health(&other).is_null());
    let (up, serve) = (h.run(&["up", "--no-service"]), h.cmd(&["serve"]).output().unwrap());
    let (_, status, _) = h.run(&["status"]);
    let two = !health(&h).is_null();
    let _ = own.kill();
    let _ = own.wait();
    assert!(up.0 == 1 && up.2.contains(&format!("pid {pid}")) && !two, "{up:?}");
    assert!(said(serve).2.contains(&format!("pid {pid}")) && status.contains(&format!("pid {pid}")), "{status}");
    // one that `state up` started moves here, and says so to nobody but daemon.pid
    let (rc, out, _) = other.run(&["up", "--no-service"]);
    assert_eq!(rc, 0, "{out}");
    std::fs::remove_file(h.dir.join(".state/addr")).unwrap();
    let (rc, out, err) = h.run(&["up", "--no-service"]);
    assert!(rc == 0 && health(&other).is_null() && health(&h)["pid"].is_u64(), "{out}{err}");
    std::mem::forget(other); // the folder is h's
}

/// `~/.state/config.json` that this user may not read (made by `sudo state up`) is not an empty one:
/// its workspaces are not forgotten without a word, and nothing is written over them.
#[test]
fn a_config_that_cannot_be_read_is_not_taken_for_an_empty_one() {
    let h = Home::new("unreadable");
    let config = r#"{"machine": "laptop", "workspaces": {"http://127.0.0.1:1/w/team": {"token": "st_x", "name": "laptop"}}, "projects": {}, "default": "http://127.0.0.1:1/w/team"}"#;
    h.write(".state/config.json", config);
    let file = h.dir.join(".state/config.json");
    std::fs::set_permissions(&file, PermissionsExt::from_mode(0o000)).unwrap();
    if std::fs::read(&file).is_ok() {
        return; // root reads everything
    }
    let (rc, out, err) = h.run(&["logout", "http://127.0.0.1:1/w/other"]);
    let all = h.run(&["logout"]);
    let _ = std::fs::set_permissions(&file, PermissionsExt::from_mode(0o600));
    assert!(rc == 1 && err.contains("config.json"), "{out}{err}");
    assert_eq!((all.0, h.read(".state/config.json").as_str()), (1, config), "{all:?}");
}

/// Claude Code reads `$CLAUDE_CONFIG_DIR` and Codex `$CODEX_HOME` where they are set, and not the
/// folder in the home: hooks written there are heard by nobody.
#[test]
fn agents_with_a_config_folder_of_their_own_are_wired_there() {
    let h = Home::new("config-dirs");
    let run = |args: &[&str]| said(h.cmd(args).env("CLAUDE_CONFIG_DIR", h.dir.join("cc")).env("CODEX_HOME", h.dir.join("cx")).output().unwrap());
    let (rc, out, _) = run(&["up", "--no-service"]);
    assert_eq!(rc, 0, "{out}");
    for (file, var) in [("cc/settings.json", "CLAUDE_CONFIG_DIR"), ("cx/hooks.json", "CODEX_HOME")] {
        assert!(h.read(file).contains("state-hook") && out.contains(var), "{file} has no hooks, and up says:\n{out}");
    }
    assert!(!h.dir.join(".claude").exists() && !h.dir.join(".codex").exists());
    // agents started from a desktop read the usual folder: where it is, it is wired too
    h.write(".claude/settings.json", "{}\n");
    assert_eq!(run(&["up", "--no-service"]).0, 0);
    assert!(h.read(".claude/settings.json").contains("state-hook"));
    assert_eq!(run(&["down", "--unwire"]).0, 0);
    assert!(!h.read(".claude/settings.json").contains("state-hook") && !h.read("cc/settings.json").contains("state-hook"));
}

/// "state up https://server/w/team" is what docs/connect.md shows and what State itself prints: on a
/// machine that is not connected it starts the login of that server.
#[test]
fn a_workspace_address_leads_to_its_server() {
    let (h, cloud) = (Home::new("ws-address"), Home::new("ws-address-cloud"));
    assert_eq!(cloud.run(&["cloud", "init", "team"]).0, 0);
    let mut server = cloud.cmd(&["serve", "--cloud"]).env("STATE_DEV_LOGIN", "1").env("STATE_FIREBASE_PROJECT", "x").stderr(std::process::Stdio::null()).spawn().unwrap();
    wait_for(|| std::net::TcpStream::connect(("127.0.0.1", cloud.port)).is_ok());
    let said_by = |address: String| {
        let file = h.dir.join("said");
        let out = std::fs::File::create(&file).unwrap();
        let mut up = h.cmd(&["up", "--no-service", &address]).stdout(out.try_clone().unwrap()).stderr(out).spawn().unwrap();
        wait_for(|| up_said(&file) || !h.read("said").is_empty());
        std::thread::sleep(std::time::Duration::from_millis(300));
        let _ = up.kill();
        let _ = up.wait();
        h.read("said")
    };
    let (by_server, by_workspace) = (said_by(format!("http://127.0.0.1:{}", cloud.port)), said_by(format!("http://127.0.0.1:{}/w/team", cloud.port)));
    let _ = server.kill();
    let _ = server.wait();
    assert!(by_server.contains("Confirm this machine in your browser"), "{by_server}");
    assert!(by_workspace.contains("Confirm this machine in your browser") && by_workspace.contains("&ws=team\n"), "{by_workspace}");
}

fn up_said(file: &Path) -> bool {
    std::fs::metadata(file).is_ok_and(|m| m.len() > 0)
}

/// The daemon of the login service is down (it crashed, the machine just started) and `state up` runs
/// where the service manager cannot be reached (cron, sudo, ssh): the service is still there at the
/// next login.
#[cfg(target_os = "linux")]
#[test]
fn a_shell_without_the_session_keeps_the_login_service() {
    let h = Home::new("nobus-down");
    let unit = with_a_service_manager(&h);
    assert_eq!(h.run(&["up"]).0, 0);
    let was = h.read(unit);
    assert!(Command::new("kill").arg(health(&h)["pid"].to_string()).status().unwrap().success());
    wait_for(|| health(&h).is_null());
    h.write("nobus", "");
    let (rc, out, err) = h.run(&["up"]);
    assert_eq!(h.read(unit), was, "the service is gone, and all that is said is ({rc}):\n{out}{err}");
    assert!(rc == 1 && err.contains("login service") && err.contains("--no-service"), "{out}{err}");
    // what it says to do works, and leaves the service for the next login
    let (rc, out, err) = h.run(&["up", "--no-service"]);
    assert!(rc == 0 && health(&h)["started_by"] == "up" && h.read(unit) == was, "{out}{err}");
    let (rc, out, err) = h.run(&["up"]);
    assert!(rc == 0 && health(&h)["started_by"] == "up" && h.read(unit) == was, "{out}{err}");
    std::fs::remove_file(h.dir.join("nobus")).unwrap();
}

/// `state up --dry-run` shows the plan: a repository that is shared stays shared.
#[test]
fn up_dry_run_says_where_a_shared_repository_goes() {
    let h = Home::new("dry-shared");
    let shop = repository(&h, "shop");
    h.write(".state/config.json", r#"{"machine": "laptop", "workspaces": {"http://127.0.0.1:1/w/team": {"token": "st_x", "name": "laptop"}}, "projects": {}, "default": "http://127.0.0.1:1/w/team"}"#);
    let (rc, out, _) = said(h.cmd(&["up", "--dry-run"]).current_dir(&shop).output().unwrap());
    assert!(rc == 0 && out.contains("shared with http://127.0.0.1:1/w/team") && !out.contains("stays on this machine"), "{out}");
    // the plan follows the command, and shows nobody the token
    let (_, out, _) = said(h.cmd(&["up", "--dry-run", "http://127.0.0.1:1/w/new#token=st_secret"]).current_dir(&shop).output().unwrap());
    assert!(out.contains("shared with http://127.0.0.1:1/w/new as") && !out.contains("st_secret"), "{out}");
    let (_, out, _) = said(h.cmd(&["up", "--dry-run", "--local"]).current_dir(&shop).output().unwrap());
    assert!(out.contains("stays on this machine") && h.read(".state/config.json").contains("\"projects\": {}"), "{out}");
}

/// `STATE_DIR=… state up`: Claude Code starts the servers `state up` registered from a desktop or
/// another shell, without that variable. They find the folder all the same: its operator key, its
/// `addr`. (`STATE_ADDR` stands for the usual port here.)
#[test]
fn the_operator_server_finds_a_data_folder_of_its_own() {
    let h = Home::new("own-folder");
    let data = h.dir.join("my-data");
    let (rc, out, _) = said(h.cmd(&["up", "--no-service"]).env("STATE_DIR", &data).output().unwrap());
    assert_eq!(rc, 0, "{out}");
    use std::io::Write;
    let mut mcp = h.cmd(&["mcp", "operator"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut to = mcp.stdin.take().unwrap();
    for m in [json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}), json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "state_freeze", "arguments": {"resources": ["a.sql"], "reason": "release"}}})] {
        writeln!(to, "{m}").unwrap();
    }
    drop(to);
    let (_, answer, _) = said(mcp.wait_with_output().unwrap());
    let (rc, status, _) = h.run(&["status"]);
    // a server for others on the same machine keeps the folder it had
    let _ = h.run(&["cloud", "init", "team"]);
    let (_, down, _) = h.run(&["down"]);
    assert!(answer.contains("Frozen"), "{answer}");
    assert!(rc == 0 && status.contains("my-data") && down.contains("The daemon is stopped."), "{status}{down}");
    assert!(h.dir.join(".state/accounts.db").exists() && !h.dir.join(".state/state.db").exists());
    // back to the usual one
    let usual = |h: &Home| said(h.cmd(&["up", "--no-service"]).env("STATE_DIR", h.dir.join(".state")).output().unwrap());
    assert!(usual(&h).0 == 0 && h.dir.join(".state/state.db").exists() && !h.dir.join(".state/dir").exists());
}

/// `state cloud revoke WS ID|NAME`: "ci" and "mac" are names.
#[test]
fn a_short_token_name_is_a_name() {
    let h = Home::new("short-name");
    assert_eq!(h.run(&["cloud", "init", "team"]).0, 0);
    assert_eq!(h.run(&["cloud", "token", "team", "ci"]).0, 0);
    let (rc, out, err) = h.run(&["cloud", "revoke", "team", "ci"]);
    assert!(rc == 0 && out.contains("revoked 1 token"), "{out}{err}");
}

/// The `.before-state` copies are "from before State first changed" a file (docs/install.md): who
/// puts one back after an uninstall gets no hooks of State.
#[test]
fn the_copy_from_before_state_has_nothing_of_state() {
    let h = Home::new("before");
    assert_eq!(h.run(&["up", "--no-service"]).0, 0);
    assert_eq!(h.run(&["down", "--unwire"]).0, 0);
    let copy = h.read(".claude/settings.json.before-state");
    assert!(!copy.contains("state-hook"), "{copy}");
}

/// `STATE_VERSION=v0.3.0` installs that release or nothing, also from the script a server gives out.
#[test]
fn the_installer_installs_the_release_asked_for() {
    let h = Home::new("installer");
    // no such release on GitHub; the server's own builds are there
    h.write("bin/curl", "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in -o) out=$2; shift;; http*) url=$1;; esac; shift; done\ncase \"$url\" in http://server/dl/*) cp \"$HOME/dl/${url##*/}\" \"$out\";; *) exit 22;; esac\n");
    h.write("bin/uname", "#!/bin/sh\n[ \"$1\" = -m ] && echo x86_64 || echo Linux\n");
    for p in ["bin/curl", "bin/uname"] {
        std::fs::set_permissions(h.dir.join(p), PermissionsExt::from_mode(0o755)).unwrap();
    }
    for b in ["state-linux-x86_64", "state-hook-linux-x86_64"] {
        h.write(&format!("dl/{b}"), "#!/bin/sh\necho the build of the server\n");
    }
    assert!(Command::new("sh").arg("-c").arg("(sha256sum * 2>/dev/null || shasum -a 256 *) > ../sums; mv ../sums SHA256SUMS").current_dir(h.dir.join("dl")).status().unwrap().success());
    let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/web/install.sh")).unwrap().replace("__BASE__", "http://server");
    h.write("install.sh", &script);
    let install = |version: Option<&str>| {
        let mut c = Command::new("sh");
        c.arg(h.dir.join("install.sh")).env_clear().env("HOME", &h.dir).env("PATH", format!("{}:/usr/bin:/bin", h.dir.join("bin").display()));
        said(c.envs(version.map(|v| ("STATE_VERSION", v))).output().unwrap())
    };
    let (rc, out, err) = install(Some("v0.3.0"));
    assert!(rc != 0 && h.read(".local/bin/state").is_empty(), "asked for v0.3.0:\n{out}{err}");
    let (rc, out, err) = install(None);
    assert!(rc == 0 && h.read(".local/bin/state").contains("the build of the server"), "{out}{err}");
}

/// `STATE_UPSTREAM` in the daemon's environment (docs/configuration.md says how a login service gets
/// it) is not in config.json: that is no reason to call the daemon outdated and restart it every time.
#[test]
fn a_daemon_with_an_upstream_from_its_environment_is_left_running() {
    let h = Home::new("env-upstream");
    let run = |args: &[&str]| said(h.cmd(args).env("STATE_UPSTREAM", "http://127.0.0.1:1/w/team").env("STATE_TOKEN", "st_x").output().unwrap());
    assert_eq!(run(&["up", "--no-service"]).0, 0);
    let pid = health(&h)["pid"].clone();
    let (_, status, _) = run(&["status"]);
    let (rc, out, err) = run(&["up", "--no-service"]);
    assert!(rc == 0 && health(&h)["pid"] == pid, "restarted, with nothing changed: {out}{err}");
    assert!(!status.contains("STILL SHARES"), "{status}");
}

/// A daemon in a container whose home has the same path as this one has another folder, and one that
/// sees this folder under another path has this one.
#[cfg(target_os = "linux")]
#[test]
fn a_daemon_in_a_container_is_known_by_the_folder_not_by_its_path() {
    let h = Home::new("container");
    std::fs::create_dir_all(h.dir.join(".state")).unwrap();
    std::fs::create_dir_all(h.dir.join("inside")).unwrap();
    let port = Home::new("container-port").port;
    let start = |script: &str| {
        let mut c = Command::new("unshare");
        c.args(["-rm", "sh", "-c", script, env!("CARGO_BIN_EXE_state")]).env_clear().env("HOME", &h.dir).env("PATH", "/usr/bin:/bin").env("STATE_ADDR", format!("127.0.0.1:{port}"));
        c.stderr(std::process::Stdio::null()).spawn().unwrap()
    };
    let there = || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();
    if !Command::new("unshare").args(["-rm", "true"]).status().is_ok_and(|s| s.success()) {
        return; // not allowed here
    }
    let mut other = start("mount -t tmpfs none \"$HOME/.state\" && exec \"$0\" serve");
    wait_for(there);
    // (left by a daemon that crashed)
    h.write(".state/state.db-shm", "");
    let (rc, out, err) = h.run(&["up", "--no-service"]);
    let _ = other.kill();
    let _ = other.wait();
    assert!(rc == 0 && health(&h)["pid"].is_u64(), "{out}{err}");
    assert_eq!(h.run(&["down"]).0, 0);
    let mut same = start("mount --bind \"$HOME/.state\" \"$HOME/inside\" && STATE_DIR=\"$HOME/inside\" exec \"$0\" serve");
    wait_for(there);
    let (rc, out, err) = h.run(&["up", "--no-service"]);
    let two = !health(&h).is_null();
    let _ = same.kill();
    let _ = same.wait();
    assert!(rc == 1 && !two && err.contains(&format!("pid {}", same.id())), "two daemons write one log: {out}{err}");
}

/// A daemon asks each workspace server who it is there before it answers, up to 5 s each: `state up`
/// waits for it, and does not take it for one on another address.
#[test]
fn up_waits_for_a_daemon_whose_servers_do_not_answer() {
    let h = Home::new("slow-start");
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = |w: &str| format!("http://{}/w/{w}", silent.local_addr().unwrap());
    let conn = json!({"token": "st_x", "name": "laptop"});
    h.write(".state/config.json", &json!({"machine": "laptop", "workspaces": {at("a"): conn, at("b"): conn}, "projects": {}}).to_string());
    let mut own = h.cmd(&["serve"]).stderr(std::process::Stdio::null()).spawn().unwrap();
    wait_for(|| h.dir.join(".state/state.db-shm").exists());
    let (rc, out, err) = h.run(&["up", "--no-service"]);
    let _ = own.kill();
    let _ = own.wait();
    assert!(rc == 0 && out.contains(&format!("you started yourself, pid {}", own.id())), "{out}{err}");
}

/// The login service is set up but stopped, and a person runs `state serve` on an address of its own.
#[cfg(target_os = "linux")]
#[test]
fn a_daemon_started_by_hand_beside_a_stopped_service_is_named() {
    let h = Home::new("hand-service");
    with_a_service_manager(&h);
    assert_eq!(h.run(&["up"]).0, 0);
    let stop = said(Command::new("sh").arg("-c").arg("kill $(cat svc); rm svc").current_dir(&h.dir).output().unwrap());
    assert_eq!(stop.0, 0);
    wait_for(|| health(&h).is_null());
    std::thread::sleep(std::time::Duration::from_millis(500));
    let port = Home::new("hand-service-port").port;
    let mut own = h.cmd(&["serve"]).env("STATE_ADDR", format!("127.0.0.1:{port}")).stderr(std::process::Stdio::null()).spawn().unwrap();
    wait_for(|| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    let (rc, out, err) = h.run(&["up"]);
    let runs = own.try_wait().unwrap().is_none();
    let _ = own.kill();
    let _ = own.wait();
    assert!(rc == 1 && runs && err.contains(&format!("pid {}", own.id())), "{out}{err}");
}

/// What `state up` says to do by hand is what is left to do.
#[test]
fn a_server_taken_out_and_not_put_back_is_told_as_it_is() {
    let h = Home::new("half-moved");
    h.write(".claude.json", r#"{"mcpServers": {"state": {"command": "/gone/state", "args": ["mcp", "claude"]}}}"#);
    h.write("bin/claude", "#!/bin/sh\n[ \"$2\" = remove ] && echo '{}' > \"$HOME/.claude.json\"\n[ \"$2\" = remove ]\n");
    let (_, out, _) = h.run(&["up", "--no-service"]);
    let line = out.lines().find(|l| l.contains("add --scope user state ")).unwrap_or_default();
    assert!(line.contains("add the MCP server with: claude mcp add") && !line.contains("remove"), "a second remove fails, and nothing after it runs:\n{out}");
}

/// A server that a person named `state` and gave arguments of their own is not State's to replace.
#[test]
fn a_server_with_arguments_of_its_own_is_left() {
    let h = Home::new("own-args");
    h.write(".claude.json", r#"{"mcpServers": {"state": {"command": "/opt/fsm/state", "args": ["--diagram", "x.yml"]}}}"#);
    h.write(".codex/config.toml", "[mcp_servers.state]\ncommand = \"/opt/fsm/state\"\nargs = [\"--diagram\", \"x.yml\"]\n");
    let (_, out, _) = h.run(&["up", "--no-service"]);
    let asked = h.read("asked");
    assert!(!asked.contains("mcp remove") && out.matches("still runs /opt/fsm/state").count() == 2, "{asked}\n{out}");
    let (_, out, _) = h.run(&["down", "--unwire"]);
    let asked = h.read("asked");
    assert!(!asked.contains("mcp remove") && out.matches("runs something else than State").count() == 2, "{asked}\n{out}");
}

/// After an upgrade, a move and `state down --unwire` every config is as it was before State.
#[test]
fn unwire_leaves_every_config_as_it_was() {
    let h = Home::new("round-trip");
    let theirs = [
        (".claude/settings.json", "{\n\t\"model\": \"opus\",\n\t\"hooks\": {\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"./done.sh\"}]}]}\n}\n"),
        (".codex/hooks.json", "{\"hooks\": {\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"echo done\"}]}]}}"),
        (".codex/config.toml", "model = \"x\"\n"),
        (".cursor/mcp.json", "{\"mcpServers\": {\"db\": {\"command\": \"db\"}}}\n"),
        (".cursor/hooks.json", "{\"version\": 1, \"hooks\": {\"stop\": [{\"command\": \"./x\"}]}}\n"),
        (".gemini/config/hooks.json", "{\"mine\": {\"Stop\": []}}\n"),
        (".gemini/config/mcp_config.json", "{\"mcpServers\": {\"db\": {\"command\": \"db\"}}}\n"),
    ];
    theirs.iter().for_each(|(f, t)| h.write(f, t));
    let old = h.dir.join("old/state");
    std::fs::create_dir_all(h.dir.join("old")).unwrap();
    copy_of_state(&old);
    let (rc, out, _) = said(Command::new(&old).args(["up", "--no-service"]).env_clear().env("HOME", &h.dir).env("PATH", format!("{}:/usr/bin:/bin", h.dir.join("bin").display())).env("STATE_ADDR", format!("127.0.0.1:{}", h.port)).current_dir(&h.dir).output().unwrap());
    assert_eq!(rc, 0, "{out}");
    assert_eq!(h.run(&["up", "--no-service"]).0, 0);
    assert_eq!(h.run(&["down", "--unwire"]).0, 0);
    for (f, t) in theirs {
        assert_eq!(h.read(f), t, "{f}");
    }
}

/// The remembered data folder is gone (a disk that is not mounted, a folder that was moved): `state
/// up` does not begin a new, empty one in its place.
#[test]
fn a_remembered_folder_that_is_gone_is_not_made_anew() {
    let h = Home::new("gone-folder");
    let data = h.dir.join("disk/state");
    assert_eq!(said(h.cmd(&["up", "--no-service"]).env("STATE_DIR", &data).output().unwrap()).0, 0);
    assert_eq!(h.run(&["down"]).0, 0);
    std::fs::rename(h.dir.join("disk"), h.dir.join("moved")).unwrap();
    let (rc, out, err) = h.run(&["up", "--no-service"]);
    assert!(rc == 1 && !data.join("state.db").exists() && err.contains("disk/state"), "{out}{err}");
    // where it is now is what it wants to hear
    let (rc, out, err) = said(h.cmd(&["up", "--no-service"]).env("STATE_DIR", h.dir.join("moved/state")).output().unwrap());
    assert!(rc == 0 && h.run(&["status"]).1.contains("moved/state"), "{out}{err}");
}

/// A folder that only one shell's CLAUDE_CONFIG_DIR named is unwired from every shell, and put right
/// from every shell when State moves: a hook that is not there any more fails at each step.
#[test]
fn a_config_folder_wired_once_is_not_forgotten() {
    let h = Home::new("config-dir-later");
    let (rc, out, _) = said(h.cmd(&["up", "--no-service"]).env("CLAUDE_CONFIG_DIR", h.dir.join("work")).output().unwrap());
    assert!(rc == 0 && h.read("work/settings.json").contains("state-hook"), "{out}");
    let (_, out, _) = h.run(&["down", "--unwire"]);
    assert!(!h.read("work/settings.json").contains("state-hook"), "hooks stay behind, and all that is said is:\n{out}");
    assert!(h.read("asked").contains("claude mcp add") && !h.dir.join(".state/agent-folders").exists());
}

/// "Each wake is logged (started, finished or failed)", also when the daemon is restarted meanwhile, as
/// `state up` does after an upgrade.
#[test]
fn a_wake_up_that_a_restart_cuts_off_has_an_end() {
    let h = Home::new("wake-restart");
    std::fs::write(h.dir.join("bin/claude"), "#!/bin/sh\necho woken >> \"$HOME/asked\"\nsleep 3\necho done\n").unwrap();
    let at = h.dir.to_string_lossy().to_string();
    assert_eq!(h.run(&["up", "--no-service"]).0, 0);
    for event in ["SessionStart", "Stop"] {
        let payload = json!({"hook_event_name": event, "session_id": "0199a1f0-1c2d-7e3f-8a9b-0123456789ab", "cwd": at}).to_string();
        h.write("payload", &payload);
        let mut hook = h.cmd(&["hook", "claude"]);
        hook.env("STATE_URL", format!("http://127.0.0.1:{}", h.port)).stdin(std::fs::File::open(h.dir.join("payload")).unwrap());
        assert!(hook.output().unwrap().status.success());
    }
    let agents: Value = serde_json::from_str(&h.run(&["rpc", "agents.list"]).1).unwrap();
    let id = agents[0]["id"].as_str().unwrap().to_string();
    let woke = h.run(&["rpc", "agent.wake", &json!({"id": id, "text": "commit your work"}).to_string()]);
    assert_eq!(woke.0, 0, "{woke:?}");
    wait_for(|| h.read("asked").contains("woken"));
    h.run(&["down"]);
    assert_eq!(h.run(&["up", "--no-service"]).0, 0);
    let wakes = || {
        let events: Value = serde_json::from_str(&h.run(&["rpc", "events", r#"{"limit": 50}"#]).1).unwrap();
        events.as_array().unwrap().iter().filter(|e| e["kind"] == "wake").map(|e| e["text"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    wait_for(|| wakes().len() > 1);
    // the CLI outlived the daemon that started it, and is heard to the end; its end is told once
    assert!(wakes().len() == 2 && wakes()[0].contains("reported after waking up") && wakes()[0].contains("done"), "{:?}", wakes());
    h.run(&["down"]);
    assert_eq!(h.run(&["up", "--no-service"]).0, 0);
    assert_eq!(wakes().len(), 2);
}

/// The daemon takes the payload of a big file as it takes a small one's: a lockfile or generated code has megabytes, and
/// Claude Code sends the old text and the new.
#[test]
fn a_big_file_is_frozen_like_a_small_one() {
    use std::io::Write;
    let h = Home::new("big");
    h.write("shop/a.lock", "x\n");
    for args in [&["init", "-q"][..], &["add", "."], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init"]] {
        assert!(Command::new("git").args(args).current_dir(h.dir.join("shop")).status().unwrap().success());
    }
    let mut daemon = h.cmd(&["serve"]).stderr(std::process::Stdio::null()).spawn().unwrap();
    wait_for(|| health(&h)["ok"] == true);
    let shop = std::fs::canonicalize(h.dir.join("shop")).unwrap();
    let froze = said(h.cmd(&["rpc", "lock.freeze", r#"{"resources": ["a.lock"], "reason": "release"}"#]).current_dir(&shop).output().unwrap());
    let write = |size: usize| {
        let payload = json!({"hook_event_name": "PreToolUse", "session_id": "s1", "cwd": shop, "tool_name": "Write", "tool_input": {"file_path": shop.join("a.lock"), "content": "x".repeat(size)}}).to_string();
        let mut c = Command::new(env!("CARGO_BIN_EXE_state-hook"));
        c.arg("claude").env_clear().env("HOME", &h.dir).env("STATE_ADDR", format!("127.0.0.1:{}", h.port));
        let mut hook = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        hook.stdin.take().unwrap().write_all(payload.as_bytes()).unwrap();
        said(hook.wait_with_output().unwrap()).1
    };
    let (small, big) = (write(1_000), write(2_100_000));
    let _ = daemon.kill();
    let _ = daemon.wait();
    assert_eq!(froze.0, 0, "{froze:?}");
    assert!(small.contains("is frozen"), "{small}");
    assert!(big.contains("is frozen"), "2.1 MB: {big:?}");
}

/// A server that refuses the hook itself (a revoked token, a payload it will not take) says nothing about the agent's step:
/// `state hook`, which also speaks for `state-hook` over https, lets it go on (HOOK-2).
#[test]
fn a_refused_hook_lets_the_agent_go_on() {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/w/team", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let _ = s.read(&mut [0; 8192]);
            let body = r#"{"ok":false,"error":"this token was revoked","code":"unauthenticated"}"#;
            let _ = write!(s, "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    let h = Home::new("refused");
    let ask = |bin: &str, args: &[&str]| {
        let mut c = Command::new(bin).args(args).env_clear().env("HOME", &h.dir).env("STATE_URL", &url).env("STATE_TOKEN", "st_x").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(br#"{"hook_event_name": "preToolUse", "conversation_id": "g", "cwd": "/", "tool_name": "Shell", "tool_input": {"command": "ls"}}"#).unwrap();
        said(c.wait_with_output().unwrap()).1
    };
    let allow = r#"{"permission":"allow"}"#;
    assert_eq!(ask(env!("CARGO_BIN_EXE_state-hook"), &["grok"]), allow);
    assert_eq!(ask(env!("CARGO_BIN_EXE_state"), &["hook", "grok"]), allow);
}
