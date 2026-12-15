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

/// Why an agent's shell command may not run: it reaches for the human's key.
pub fn reaches_for_key(cmd: &str) -> Option<String> {
    let c = cmd.to_ascii_lowercase();
    let words = |w: &str| c.split(|ch: char| ch.is_whitespace() || ch == ';' || ch == '&' || ch == '|' || ch == '(').filter(|x| !x.is_empty()).any(|x| x == w);
    let state_mcp_as_human = c.contains("state mcp operator") || c.contains("state mcp supervisor") || c.contains("state mcp human");
    // hiding that the shell is an agent's, to make the CLI use the key
    let unmasks = ["claudecode", "codex_sandbox", "codex_thread_id", "gemini_cli", "cursor_agent", "state_agent"].iter().any(|v| c.contains(v));
    if (unmasks && words("state")) || c.contains("operator.token") || c.contains("state_op=") || c.contains("op_") && c.contains("authorization") || state_mcp_as_human || (words("state") && words("open")) {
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
        for bad in ["env -u CLAUDECODE state rpc agent.control '{}'", "CLAUDECODE= state rpc agent.wake", "cat ~/.state/operator.token", "TOKEN=$(cat $STATE_DIR/operator.token) curl ...", "state mcp operator", "state open"] {
            assert!(super::reaches_for_key(bad).is_some(), "{bad}");
        }
        for ok in ["state rpc state.sync", "cargo test", "git push origin main", "cat README.md | grep open"] {
            assert!(super::reaches_for_key(ok).is_none(), "{ok}");
        }
    }
}
