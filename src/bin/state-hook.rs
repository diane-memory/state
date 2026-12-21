//! The hook command, as its own tiny binary. Agents spawn it on every tool call, so its whole
//! cost is process start-up: no async runtime, no SQLite, no file-system watcher frameworks —
//! just stdin → one loopback HTTP request → stdout. Never blocks or fails the agent.

#[allow(dead_code)] // the MCP server's half
#[path = "../process.rs"]
mod process;
#[allow(dead_code)] // `state up`'s half
#[path = "../address.rs"]
mod address;

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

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
        let Some(exe) = std::env::current_exe().ok().map(|p| p.with_file_name("state")).filter(|p| p.exists()) else { return None };
        let Ok(mut child) = std::process::Command::new(exe).args(["hook", kind]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn() else { return None };
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(&body);
        }
        return child.wait_with_output().ok().map(|o| String::from_utf8_lossy(&o.stdout).to_string());
    }
    let rest = url.trim_start_matches("http://").trim_end_matches('/');
    let (hostport, prefix) = match rest.find('/') {
        Some(i) => (rest[..i].to_string(), rest[i..].to_string()),
        None => (rest.to_string(), String::new()),
    };
    let auth = std::env::var("STATE_TOKEN").map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    // whose session this is: the agent's MCP server names the same process
    let auth = auth + &process::agent_process(kind).map(|p| format!("X-State-Process: {p}\r\n")).unwrap_or_default();
    let Some(addr) = hostport.to_socket_addrs().ok().and_then(|mut a| a.next()) else { return None };
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else { return None };
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = s.set_nodelay(true);
    let head = format!("POST {prefix}/v1/hook/{kind} HTTP/1.1\r\nHost: {hostport}\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    let mut req = head.into_bytes();
    req.extend_from_slice(&body);
    if s.write_all(&req).is_err() {
        return None;
    }
    let mut resp = Vec::new();
    let _ = s.read_to_end(&mut resp);
    let text = String::from_utf8_lossy(&resp);
    let Some((headers, body)) = text.split_once("\r\n\r\n") else { return None };
    if !headers.starts_with("HTTP/1.1 2") {
        return None;
    }
    Some(if headers.to_ascii_lowercase().contains("transfer-encoding: chunked") { dechunk(body) } else { body.to_string() })
}

fn dechunk(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some((size, after)) = rest.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 || after.len() < n {
            break;
        }
        out.push_str(&after[..n]);
        rest = after[n..].trim_start_matches("\r\n");
    }
    out
}
