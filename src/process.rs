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

/// The processes above that one, nearest first: a launcher that stays between the agent and its MCP
/// server (`doppler run --`, `npx`) is not the agent, but the agent is above it.
pub fn server_ancestors() -> Vec<String> {
    #[cfg(unix)]
    if let Some(mut pid) = std::env::var("STATE_PROCESS").map(|s| s.is_empty()).unwrap_or(true).then(parent).flatten().and_then(|p| p.parse::<u32>().ok()) {
        let mut out = Vec::new();
        while let Some(up) = parent_of(pid).filter(|up| *up > 1 && out.len() < 8) {
            out.push(up.to_string());
            pid = up;
        }
        return out;
    }
    vec![]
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

/// When that process started, as an opaque word: a process number is used again, the number and
/// the start together are not. None when there is no such process here, or it can't be told (a name
/// from `STATE_PROCESS`, a container with process numbers of its own).
pub fn birth(process: &str) -> Option<String> {
    if process.is_empty() || !process.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if std::path::Path::new("/proc/self").exists() {
        return started(&std::fs::read_to_string(format!("/proc/{process}/stat")).ok()?);
    }
    begun(&[process]).ok()?.remove(process)
}

/// Which of these processes, each with when it was `born`, have ended. One that State cannot look at
/// right now (no file handle is left, `ps` does not start) has not: its session would lose its task
/// for nothing.
pub fn over(all: &[(&str, &str)]) -> Vec<bool> {
    if all.is_empty() || std::path::Path::new("/proc/self").exists() {
        let ended = |process: &str, born: &str| match std::fs::read_to_string(format!("/proc/{process}/stat")) {
            Ok(stat) => started(&stat).as_deref() != Some(born),
            // (3, ESRCH: it ended while it was read)
            Err(e) => e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(3),
        };
        return all.iter().map(|(process, born)| ended(process, born)).collect();
    }
    match begun(&all.iter().map(|(process, _)| *process).collect::<Vec<_>>()) {
        Ok(now) => all.iter().map(|(process, born)| now.get(*process).map(String::as_str) != Some(born)).collect(),
        Err(_) => vec![false; all.len()],
    }
}

/// When each of these processes started, from one `ps` (a hook waits for it), where there is no
/// `/proc`. Not in it: those that ended, also when nobody has taken notice. This process is asked
/// about too: an answer without it says nothing of the others (a Mac's `ps` gives none at all when
/// one number is too large for it).
fn begun(processes: &[&str]) -> std::io::Result<std::collections::HashMap<String, String>> {
    let me = std::process::id().to_string();
    let said = ps(&["pid=", "stat=", "lstart="], &[&[me.as_str()], processes].concat().join(","))?;
    let line = |l: &str| {
        let mut words = l.split_whitespace();
        let (pid, state) = (words.next()?, words.next()?);
        (!state.starts_with('Z')).then(|| (pid.to_string(), words.collect::<Vec<_>>().join(" ")))
    };
    let all: std::collections::HashMap<String, String> = said.lines().filter_map(line).collect();
    if all.contains_key(&me) { Ok(all) } else { Err(std::io::ErrorKind::InvalidData.into()) }
}

/// The start time in `/proc/<pid>/stat`. None for a process that ended and that its parent has not
/// taken notice of (a zombie).
fn started(stat: &str) -> Option<String> {
    let mut words = stat[stat.rfind(')')? + 1..].split_whitespace();
    words.next().filter(|state| !matches!(*state, "Z" | "X"))?;
    words.nth(18).map(str::to_string)
}

/// Of several, by commas, or one; empty when there is none of them. (The same words in every locale and time zone: a start time
/// is compared with one taken before a restart of the daemon, or a journey.)
fn ps(what: &[&str], process: &str) -> std::io::Result<String> {
    let out = std::process::Command::new("ps").args(what.iter().flat_map(|w| ["-o", w])).args(["-p", process]).envs([("LC_ALL", "C"), ("TZ", "UTC0")]).stderr(std::process::Stdio::null()).output()?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(unix)]
fn parent() -> Option<String> {
    let mut pid = std::os::unix::process::parent_id();
    // through the shells a command line may run in (Linux; elsewhere `sh -c` replaces itself with
    // the one command it runs)
    for _ in 0..3 {
        let Some((name, up)) = stat(pid) else { break };
        if !matches!(name.as_str(), "sh" | "bash" | "dash" | "zsh" | "ash" | "ksh" | "fish" | "busybox") || up <= 1 {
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

#[cfg(unix)]
fn parent_of(pid: u32) -> Option<u32> {
    if std::path::Path::new("/proc/self").exists() {
        return stat(pid).map(|(_, up)| up);
    }
    ps(&["ppid="], &pid.to_string()).ok()?.parse().ok()
}

/// (command name, parent pid) from `/proc/<pid>/stat`: `pid (name) state ppid …`.
#[cfg(unix)]
fn stat(pid: u32) -> Option<(String, u32)> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (open, close) = (s.find('(')?, s.rfind(')')?);
    let ppid = s[close + 1..].split_whitespace().nth(1)?.parse().ok()?;
    Some((s[open + 1..close].to_string(), ppid))
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn the_process_tree_is_read() {
        let me = std::process::id();
        let up = std::os::unix::process::parent_id();
        assert!(!cfg!(target_os = "linux") || super::stat(me).unwrap().1 == up);
        assert!(super::alive(&me.to_string()) && super::alive("a-name") && !super::alive("999999999"));
        let born = super::birth(&me.to_string());
        assert!(born.is_some() && born == super::birth(&me.to_string()));
        assert_eq!((super::birth("999999999"), super::birth("a-name")), (None, None));
        assert_eq!(super::parent_of(me), Some(up));
        let born = born.unwrap();
        let me = me.to_string();
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        let dead = child.id().to_string();
        assert_eq!(super::over(&[(&me, &born), (&me, "1"), (&dead, &born), (&me, &born)]), [false, true, true, false]);
        assert_eq!(super::over(&[("1\0", &born)]), [false], "what cannot be read proves nothing");
        // (what is done where there is no /proc, wherever this runs)
        let now = super::begun(&[&dead]).unwrap();
        assert!(now.len() == 1 && now[&me].split(' ').count() == 5, "{now:?}");
        assert!(!super::begun(&["999999999"]).is_ok_and(|now| !now.contains_key(&me)), "no answer is no end");
    }
}
