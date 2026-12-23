//! The hook command, as its own tiny binary. Agents spawn it on every tool call, so its whole
//! cost is process start-up: no async runtime, no SQLite, no file-system watcher frameworks —
//! just stdin → one loopback HTTP request → stdout. Never blocks or fails the agent.

#[allow(dead_code)] // the MCP server's half
#[path = "../process.rs"]
mod process;
#[allow(dead_code)] // `state up`'s half
#[path = "../address.rs"]
mod address;
#[path = "../fallback.rs"]
mod fallback;
#[path = "../loopback.rs"]
mod loopback;

use std::io::{Read, Write};

fn main() {
    let kind = std::env::args().nth(1).unwrap_or_else(|| "claude".into());
    let mut body = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut body);
    let fallback = fallback::answer_to(&kind, &body);
    let out = if std::env::var("STATE_DISABLE").is_ok_and(|v| v == "1") || body.is_empty() { None } else { run(&kind, body) };
    match out {
        Some(o) if !o.trim().is_empty() => print!("{o}"),
        _ => print!("{fallback}"),
    }
}

fn run(kind: &str, body: Vec<u8>) -> Option<String> {
    let url = address::base();
    // TLS needs the full client: hand over to `state hook` next to this binary
    if url.starts_with("https://") {
        let exe = std::env::current_exe().ok()?.with_file_name("state");
        let mut child = std::process::Command::new(exe).args(["hook", kind]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().ok()?;
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(&body);
        }
        return child.wait_with_output().ok().map(|o| String::from_utf8_lossy(&o.stdout).to_string());
    }
    let mut headers = std::env::var("STATE_TOKEN").map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    // whose session this is: the agent's MCP server names the same process
    if let Some(p) = process::agent_process(kind) {
        headers += &format!("X-State-Process: {p}\r\n");
    }
    loopback::post(&url, &format!("/v1/hook/{kind}"), &headers, &body, 1500).filter(|a| a.status / 100 == 2).map(|a| a.body)
}
