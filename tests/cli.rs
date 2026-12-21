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
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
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
    h.write("shop/.mcp.json", r#"{"mcpServers": {"db": {"command": "db"}}}"#);
    let (rc, out, err) = h.run(&["install", "shop"]);
    assert_eq!(rc, 0, "{out}{err}");
    let c = h.json("shop/.claude/settings.json");
    assert_eq!(c["permissions"], json!({"deny": ["Read(.env)"]}));
    assert_eq!(c["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "./scripts/my-state-hook.sh");
    assert_eq!(c["hooks"]["PreToolUse"].as_array().unwrap().len(), 2, "{c:#}");
    assert_eq!(c["hooks"]["Stop"][0]["hooks"], json!([{"type": "command", "command": "./done.sh"}]));
    assert_eq!(c["hooks"]["Stop"].as_array().unwrap().len(), 2, "{c:#}");
    let text = h.read("shop/.claude/settings.json");
    assert!(text.starts_with("{\n\t\"permissions\": {\"deny\": [\"Read(.env)\"]},\n") && text.ends_with("\n\t\"env\": {\"А\": \"б\"}\n}\n"), "{text}");
    assert_eq!(h.read("shop/.claude/settings.json.before-state"), settings);
    assert_eq!(h.json("shop/.codex/hooks.json")["hooks"]["Stop"][0]["hooks"][0]["command"], "echo done");
    assert_eq!(h.json("shop/.mcp.json")["mcpServers"]["db"]["command"], "db");
    assert_eq!(h.json("shop/.mcp.json")["mcpServers"]["state"]["args"], json!(["mcp", "claude"]));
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
