//! Minimal blocking HTTP/1.1 client over a loopback TCP socket. The hook command runs on every
//! agent tool call, so it must start in ~1 ms, never block the agent and never fail loudly.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

pub use crate::address::base;

/// `http://host:port/w/ws` → ("host:port", "/w/ws")
pub fn split(url: &str) -> (String, String) {
    let rest = url.trim_start_matches("http://").trim_start_matches("https://").trim_end_matches('/');
    match rest.find('/') {
        Some(i) => (rest[..i].to_string(), rest[i..].to_string()),
        None => (rest.to_string(), String::new()),
    }
}

/// The folder this process works in, as a header: the daemon routes a call to the workspace
/// the repository there is shared with.
fn cwd_header() -> Option<String> {
    let c = std::env::current_dir().ok()?.to_string_lossy().to_string();
    c.chars().all(|ch| (' '..='~').contains(&ch)).then_some(c)
}

static OPERATOR: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Calls from this process carry the human's key to the local daemon (`localauth`): only the
/// human's own terminal and an operator or supervisor MCP server do this.
pub fn act_as_human(key: String) {
    let _ = OPERATOR.set(key);
}

pub fn post(path: &str, body: &[u8], timeout_ms: u64) -> Option<String> {
    let url = base();
    // the key never leaves this machine
    let op = OPERATOR.get().filter(|_| url.starts_with("http://127.0.0.1") || url.starts_with("http://localhost") || url.starts_with("http://[::1]"));
    let token = std::env::var("STATE_TOKEN").ok();
    let cwd = if path == "/v1/rpc" { cwd_header() } else { None };
    // a cloud workspace over TLS: the general client (hooks pay its start-up only in this setup)
    if url.starts_with("https://") {
        let mut r = ureq::AgentBuilder::new().timeout(Duration::from_millis(timeout_ms.max(1500))).build().post(&format!("{}{path}", url.trim_end_matches('/'))).set("Content-Type", "application/json").set("X-State", "1");
        if let Some(t) = &token {
            r = r.set("Authorization", &format!("Bearer {t}"));
        }
        if let Some(c) = &cwd {
            r = r.set("X-State-Cwd", c);
        }
        return match r.send_bytes(body) {
            Ok(resp) => resp.into_string().ok(),
            Err(ureq::Error::Status(c, resp)) if c < 500 => resp.into_string().ok(),
            Err(_) => None,
        };
    }
    let (hostport, prefix) = split(&url);
    let hostport = hostport.as_str();
    let path = format!("{prefix}{path}");
    // the agent's process, on this machine's daemon (`callers.rs`)
    let process = path.strip_prefix("/v1/hook/").and_then(crate::process::agent_process);
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default() + &cwd.map(|c| format!("X-State-Cwd: {c}\r\n")).unwrap_or_default() + &op.map(|k| format!("X-State-Operator: {k}\r\n")).unwrap_or_default() + &process.map(|p| format!("X-State-Process: {p}\r\n")).unwrap_or_default();
    let addr = hostport.to_socket_addrs().ok()?.next()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms.min(300))).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(timeout_ms))).ok()?;
    s.set_write_timeout(Some(Duration::from_millis(timeout_ms))).ok()?;
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {hostport}\r\nContent-Type: application/json\r\nX-State: 1\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).ok()?;
    s.write_all(body).ok()?;
    let mut resp = Vec::new();
    s.read_to_end(&mut resp).ok()?;
    let text = String::from_utf8_lossy(&resp).to_string();
    let (headers, body) = text.split_once("\r\n\r\n")?;
    if !headers.starts_with("HTTP/1.1 2") && !headers.starts_with("HTTP/1.1 4") {
        return None;
    }
    if headers.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        return Some(dechunk(body));
    }
    Some(body.to_string())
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

pub fn rpc(method: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
    rpc_timeout(method, params, 5000)
}

pub fn rpc_timeout(method: &str, params: serde_json::Value, ms: u64) -> Result<serde_json::Value, String> {
    let body = serde_json::json!({"method": method, "params": params}).to_string();
    let out = post("/v1/rpc", body.as_bytes(), ms).ok_or_else(|| {
        // running but silent, or not there at all: what helps differs
        let there = split(&base()).0.to_socket_addrs().ok().and_then(|mut a| a.next()).map(|a| TcpStream::connect_timeout(&a, Duration::from_millis(300)).is_ok()).unwrap_or(false);
        if there {
            format!("State did not answer in {} s, so this may or may not have gone through: look (state_overview, or state_task action=list) before you ask for it again.", ms / 1000)
        } else {
            format!("State does not answer on {} (`state up` starts it, `state status` says more)", base())
        }
    })?;
    let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    if v["ok"].as_bool() == Some(true) {
        Ok(v["result"].clone())
    } else {
        Err(v["error"].as_str().unwrap_or("error").to_string())
    }
}
