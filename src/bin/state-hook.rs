//! The hook command, as its own tiny binary. Agents spawn it on every tool call, so its whole
//! cost is process start-up: no async runtime, no SQLite, no file-system watcher frameworks —
//! just stdin → one loopback HTTP request → stdout. Never blocks or fails the agent.

#[allow(dead_code)] // the MCP server's half
#[path = "../process.rs"]
mod process;
#[allow(dead_code)] // `state up`'s half
#[path = "../address.rs"]
mod address;
#[path = "../loopback.rs"]
mod loopback;

use std::io::{Read, Write};

/// The value of a top-level string field, found without a JSON parser (`"key": "value"`).
fn field<'a>(body: &'a str, key: &str) -> &'a str {
    let pat = format!("\"{key}\"");
    let Some(i) = body.find(&pat) else { return "" };
    let rest = body[i + pat.len()..].trim_start();
    let Some(rest) = rest.strip_prefix(':') else { return "" };
    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix('"') else { return "" };
    rest.split('"').next().unwrap_or("")
}

/// Antigravity and Grok Build treat a missing answer to a permission hook as a refusal: when
/// State cannot answer, say "allow" (and nothing else) so the agent is never stopped by State
/// being down. Claude Code and Codex need no answer at all.
fn fallback(kind: &str, body: &[u8]) -> &'static str {
    let b = String::from_utf8_lossy(body);
    match kind {
        "antigravity" => match field(&b, "hookEventName") {
            "PreToolUse" => "{\"decision\":\"allow\"}",
            _ => "{}",
        },
        "grok" | "cursor" => match field(&b, "hook_event_name") {
            "preToolUse" | "beforeShellExecution" | "beforeMCPExecution" | "beforeReadFile" => "{\"permission\":\"allow\"}",
            "beforeSubmitPrompt" => "{\"continue\":true}",
            _ => "{}",
        },
        _ => "",
    }
}

fn main() {
    let kind = std::env::args().nth(1).unwrap_or_else(|| "claude".into());
    let mut body = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut body);
    let fb = fallback(&kind, &body);
    let out = if std::env::var("STATE_DISABLE").map(|v| v == "1").unwrap_or(false) || body.is_empty() { None } else { run(&kind, body) };
    match out {
        Some(o) if !o.trim().is_empty() => print!("{o}"),
        _ => print!("{fb}"),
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
