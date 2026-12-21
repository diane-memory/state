//! Which agent process started this one. An agent's CLI starts both its hooks and its MCP server,
//! so the two name the same process: that is how State knows whose tools a call comes from when
//! several sessions of one agent work in one folder (`callers.rs`). Shared by `state` and the tiny
//! `state-hook` binary: standard library only.

/// The agent's process as an opaque name, or None when it can't be told. `STATE_PROCESS` names it
/// outright, for a wrapper that starts the hooks and the MCP server from different processes.
pub fn agent_process(kind: &str) -> Option<String> {
    let clean = |s: String| Some(s.trim().to_string()).filter(|s| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)));
    if let Some(p) = std::env::var("STATE_PROCESS").ok().and_then(clean) {
        return Some(p);
    }
    // Claude Code tells its hooks its own pid (it runs them through a shell)
    if kind == "claude" {
        if let Some(p) = std::env::var("CLAUDE_PID").ok().and_then(clean) {
            return Some(p);
        }
    }
    parent()
}

/// The MCP server's side: Claude Code starts it directly and does not set `CLAUDE_PID` for it (one
/// seen there would be an outer session's).
pub fn server_process() -> Option<String> {
    std::env::var("STATE_PROCESS").ok().filter(|s| !s.is_empty()).map(|_| agent_process("")).unwrap_or_else(parent)
}

/// Whether that process still runs (true when it can't be told): a client that crashed never said
/// it closed.
pub fn alive(process: &str) -> bool {
    if process.is_empty() || !process.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if std::path::Path::new("/proc/self").exists() {
        return std::path::Path::new("/proc").join(process).exists();
    }
    std::process::Command::new("kill").args(["-0", process]).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(true)
}

#[cfg(unix)]
fn parent() -> Option<String> {
    let mut pid = std::os::unix::process::parent_id();
    // through the shells a command line may run in (Linux; elsewhere `sh -c` replaces itself with
    // the one command it runs)
    for _ in 0..3 {
        let Some((name, up)) = stat(pid) else { break };
        if !matches!(name.as_str(), "sh" | "bash" | "dash" | "zsh" | "ash" | "busybox") || up <= 1 {
            break;
        }
        pid = up;
    }
    (pid > 1).then(|| pid.to_string())
}

#[cfg(not(unix))]
fn parent() -> Option<String> {
    None
}

/// (command name, parent pid) from `/proc/<pid>/stat`: `pid (name) state ppid …`.
#[cfg(unix)]
fn stat(pid: u32) -> Option<(String, u32)> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (open, close) = (s.find('(')?, s.rfind(')')?);
    let ppid = s[close + 1..].split_whitespace().nth(1)?.parse().ok()?;
    Some((s[open + 1..close].to_string(), ppid))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn the_process_tree_is_read() {
        let me = std::process::id();
        let (_, up) = super::stat(me).unwrap();
        assert_eq!(up, std::os::unix::process::parent_id());
        assert!(super::alive(&me.to_string()) && super::alive("a-name") && !super::alive("999999999"));
    }
}
