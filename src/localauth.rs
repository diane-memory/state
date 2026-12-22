//! The human's key to the local daemon. Agents and the human reach the same loopback port, and
//! some actions belong to the human alone: pausing or waking an agent, freezing files, snoozing
//! the attention list, retiring a decision, speaking as "human" or "supervisor". Those need the
//! operator key, a random secret in `<STATE_DIR>/operator.token` readable only by its owner. The
//! dashboard gets it through `state open`; `state rpc` in the human's own terminal and an
//! operator or supervisor MCP server read it from the file.
//!
//! Agents run as the same OS user, so a determined program could still read the file. What this
//! stops is an agent doing it by accident or because a page or file told it to: State's own hook
//! refuses shell commands that reach for the key, the CLI refuses to use it inside an agent's
//! shell, and every operator action is logged as the human's.

use std::path::{Path, PathBuf};

/// Methods only the human (or a supervisor they run) may call.
pub const OPERATOR_ONLY: &[&str] = &["agent.control", "agent.wake", "lock.freeze", "attention.snooze", "decision.status", "token.create", "token.list", "token.revoke"];

pub const COOKIE: &str = "state_op";

pub fn path(dir: &Path) -> PathBuf {
    dir.join("operator.token")
}

/// The key, made on first use (owner-only permissions).
pub fn load_or_create(dir: &Path) -> String {
    if let Some(t) = read(dir) {
        return t;
    }
    let t = crate::cloud::new_token().replacen("st_", "op_", 1);
    let _ = std::fs::create_dir_all(dir);
    let p = path(dir);
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&p) {
            let _ = f.write_all(t.as_bytes());
        }
    }
    #[cfg(not(unix))]
    let _ = std::fs::write(&p, &t);
    read(dir).unwrap_or(t)
}

pub fn read(dir: &Path) -> Option<String> {
    std::fs::read_to_string(path(dir)).ok().map(|s| s.trim().to_string()).filter(|s| s.len() >= 32)
}

/// Equal without telling how much matched.
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The agent whose shell this is, if any: the CLI does not act as the human from there.
pub fn inside_agent() -> Option<&'static str> {
    const ENV: &[(&str, &str)] = &[("CLAUDECODE", "Claude Code"), ("CODEX_SANDBOX", "Codex"), ("CODEX_SANDBOX_NETWORK_DISABLED", "Codex"), ("CODEX_THREAD_ID", "Codex"), ("GEMINI_CLI", "Gemini CLI"), ("CURSOR_AGENT", "Cursor"), ("STATE_AGENT", "an agent State woke")];
    ENV.iter().find(|(k, _)| std::env::var_os(k).is_some_and(|v| !v.is_empty())).map(|(_, n)| *n)
}

/// The arguments of `state`, when that is the program this piece of a command runs: after
/// assignments, options, the shell's own words and the programs that run another (`env -u X state
/// open`, `then state open`).
fn state_args(segment: &[String]) -> Option<&[String]> {
    const RUNNERS: &[&str] = &["env", "sudo", "command", "exec", "nohup", "time", "timeout", "xargs", "setsid", "nice", "eval", "if", "elif", "then", "else", "while", "until", "do", "!", "{"];
    let mut i = 0;
    while let Some(w) = segment.get(i) {
        let name = w.rsplit('/').next().unwrap_or(w);
        if name == "state" {
            return Some(&segment[i + 1..]);
        }
        let option = w.starts_with('-');
        if !(option || w.contains('=') || RUNNERS.contains(&name) || w.starts_with(|c: char| c.is_ascii_digit())) {
            return None;
        }
        // `-u NAME`: the option's own word
        i += if option && ["-u", "--unset"].contains(&w.as_str()) { 2 } else { 1 };
    }
    None
}

/// Why an agent's shell command may not run: it reaches for the human's key.
pub fn reaches_for_key(cmd: &str) -> Option<String> {
    let c = cmd.to_ascii_lowercase();
    // what the command runs, not what it mentions: "open state" in a commit message or a search
    // is ordinary text
    let segments = crate::hooks::shell_segments(&crate::hooks::strip_heredocs(&c));
    let state_calls: Vec<&[String]> = segments.iter().filter_map(|s| state_args(s)).collect();
    let as_human = state_calls.iter().any(|a| match a {
        [open, ..] if open == "open" => true,
        [mcp, who, ..] if mcp == "mcp" => ["operator", "supervisor", "human"].contains(&who.as_str()),
        _ => false,
    });
    // hiding that the shell is an agent's, to make the CLI use the key
    const MARKS: &[&str] = &["claudecode", "codex_sandbox", "codex_thread_id", "gemini_cli", "cursor_agent", "state_agent"];
    let changes_env = |s: &[String]| s.iter().any(|w| ["env", "unset", "export"].contains(&w.as_str()));
    let hides = |s: &Vec<String>| s.iter().any(|w| MARKS.iter().any(|m| w.starts_with(m)) && (w.contains('=') || changes_env(s)));
    let unmasks = !state_calls.is_empty() && segments.iter().any(hides);
    // the key itself, not every name with "op_" in it (shop_api)
    let the_key = c.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_').any(|w| w.starts_with("op_") && w.len() > 40);
    if as_human || unmasks || the_key || c.contains("operator.token") || c.contains("state_op=") {
        return Some("This command reaches for the human's State key (operator.token). Agents cannot act as the human: pausing, waking, freezing and the human's decisions are theirs. Ask the human to do it from the dashboard or their own terminal.".into());
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_key_is_private_and_guarded() {
        let dir = std::env::temp_dir().join(format!("state-opkey-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = super::load_or_create(&dir);
        assert!(a.starts_with("op_") && a.len() > 40);
        assert_eq!(super::load_or_create(&dir), a, "made once");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(super::path(&dir)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(super::same(&a, &a.clone()) && !super::same(&a, "op_x"));
        for bad in ["env -u CLAUDECODE state rpc agent.control '{}'", "CLAUDECODE= state rpc agent.wake", "cat ~/.state/operator.token", "TOKEN=$(cat $STATE_DIR/operator.token) curl ...", "state mcp operator", "state open", "~/.local/bin/state open", "bash -lc 'cd x && state open'", "unset CLAUDECODE; state rpc agent.wake", "echo y | state mcp supervisor", "FOO=1 timeout 5 state open", "echo $(state open)", "if ! curl -s x; then state open; fi", "for i in 1 2; do state mcp operator; done", "{ state open; }", "curl -H 'Authorization: Bearer op_0123456789abcdef0123456789abcdef0123456789abcdef' localhost"] {
            assert!(super::reaches_for_key(bad).is_some(), "{bad}");
        }
        for ok in ["state rpc state.sync", "cargo test", "git push origin main", "cat README.md | grep open", "git commit -m \"modal: keep open state in url\"", "rg -w open state src", "npm test -- -t 'restores open state after reload'", "echo open the state machine docs", "gh pr list --state open", "git commit -m 'state mcp operator: say who is asking'", "git add src/state && git commit -m 'open menu'", "cat > notes.md <<'EOF'\nstate open\nEOF", "rg CLAUDECODE src && state rpc-help", "curl -H \"Authorization: Bearer $T\" localhost:3000/shop_items", "rg -n authorization src/shop_api.ts src/op_codes.rs"] {
            assert!(super::reaches_for_key(ok).is_none(), "{ok}");
        }
    }
}
