//! The hook command, as its own tiny binary. Agents spawn it on every tool call, so its whole
//! cost is process start-up: no async runtime, no SQLite, no file-system watcher frameworks —
//! just stdin → one loopback HTTP request → stdout. Never blocks or fails the agent.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

fn main() {
    let kind = std::env::args().nth(1).unwrap_or_else(|| "claude".into());
    if std::env::var("STATE_DISABLE").map(|v| v == "1").unwrap_or(false) {
        return;
    }
    let mut body = Vec::new();
    if std::io::stdin().read_to_end(&mut body).is_err() || body.is_empty() {
        return;
    }
    let url = std::env::var("STATE_URL").unwrap_or_else(|_| "http://127.0.0.1:7777".into());
    // TLS needs the full client: hand over to `state hook` next to this binary
    if url.starts_with("https://") {
        let Some(exe) = std::env::current_exe().ok().map(|p| p.with_file_name("state")).filter(|p| p.exists()) else { return };
        let Ok(mut child) = std::process::Command::new(exe).args(["hook", &kind]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn() else { return };
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(&body);
        }
        if let Ok(out) = child.wait_with_output() {
            let _ = std::io::stdout().write_all(&out.stdout);
        }
        return;
    }
    let rest = url.trim_start_matches("http://").trim_end_matches('/');
    let (hostport, prefix) = match rest.find('/') {
        Some(i) => (rest[..i].to_string(), rest[i..].to_string()),
        None => (rest.to_string(), String::new()),
    };
    let auth = std::env::var("STATE_TOKEN").map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let Some(addr) = hostport.to_socket_addrs().ok().and_then(|mut a| a.next()) else { return };
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else { return };
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = s.set_nodelay(true);
    let head = format!("POST {prefix}/v1/hook/{kind} HTTP/1.1\r\nHost: {hostport}\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    let mut req = head.into_bytes();
    req.extend_from_slice(&body);
    if s.write_all(&req).is_err() {
        return;
    }
    let mut resp = Vec::new();
    let _ = s.read_to_end(&mut resp);
    let text = String::from_utf8_lossy(&resp);
    let Some((headers, body)) = text.split_once("\r\n\r\n") else { return };
    if !headers.starts_with("HTTP/1.1 2") {
        return;
    }
    let out = if headers.to_ascii_lowercase().contains("transfer-encoding: chunked") { dechunk(body) } else { body.to_string() };
    if !out.trim().is_empty() {
        print!("{out}");
    }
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
