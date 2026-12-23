//! Calls from this program to a State server: this machine's daemon, or a cloud workspace.

use serde_json::{json, Value};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

pub use crate::address::base;
use crate::loopback;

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

/// The body of the answer, a refusal's too. None: no answer.
pub fn post(path: &str, body: &[u8], timeout_ms: u64) -> Option<String> {
    send(path, body, timeout_ms).filter(|a| matches!(a.status, 200..=299 | 400..=499)).map(|a| a.body)
}

/// What State answers a hook with. That a server refused the hook itself (a token that was revoked)
/// says nothing of the agent's step: some agents take an answer they do not know for a no.
pub fn hook(kind: &str, payload: &[u8]) -> Option<String> {
    send(&format!("/v1/hook/{kind}"), payload, 1500).filter(|a| a.status / 100 == 2).map(|a| a.body)
}

fn send(path: &str, body: &[u8], timeout_ms: u64) -> Option<loopback::Answer> {
    let url = base();
    // the key never leaves this machine
    let here = ["http://127.0.0.1", "http://localhost", "http://[::1]"].iter().any(|h| url.starts_with(h));
    let headers = [
        ("X-State", Some("1".to_string())),
        ("Authorization", std::env::var("STATE_TOKEN").ok().map(|t| format!("Bearer {t}"))),
        ("X-State-Cwd", if path == "/v1/rpc" { cwd_header() } else { None }),
        ("X-State-Operator", OPERATOR.get().filter(|_| here).cloned()),
    ];
    let mut headers: Vec<(&str, String)> = headers.into_iter().filter_map(|(k, v)| Some((k, v?))).collect();
    // a cloud workspace over TLS: the general client (hooks pay its start-up only in this setup)
    if url.starts_with("https://") {
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_millis(timeout_ms.max(1500))).build();
        let request = agent.post(&format!("{}{path}", url.trim_end_matches('/'))).set("Content-Type", "application/json");
        let answer = match headers.iter().fold(request, |r, (k, v)| r.set(k, v)).send_bytes(body) {
            Ok(answer) | Err(ureq::Error::Status(_, answer)) => answer,
            Err(_) => return None,
        };
        return Some(loopback::Answer { status: answer.status(), body: answer.into_string().ok()? });
    }
    // the agent's process, on this machine's daemon (`callers.rs`)
    headers.extend(path.strip_prefix("/v1/hook/").and_then(crate::process::agent_process).map(|p| ("X-State-Process", p)));
    let headers: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    loopback::post(&url, path, &headers, body, timeout_ms)
}

pub fn rpc(method: &str, params: Value) -> Result<Value, String> {
    rpc_timeout(method, params, 5000)
}

pub fn rpc_timeout(method: &str, params: Value, ms: u64) -> Result<Value, String> {
    let body = json!({"method": method, "params": params}).to_string();
    let out = post("/v1/rpc", body.as_bytes(), ms).ok_or_else(|| {
        // running but silent, or not there at all: what helps differs
        let addr = loopback::split(&base()).0.to_socket_addrs().ok().and_then(|mut a| a.next());
        if addr.is_some_and(|a| TcpStream::connect_timeout(&a, Duration::from_millis(300)).is_ok()) {
            format!("State did not answer in {} s, so this may or may not have gone through: look (state_overview, or state_task action=list) before you ask for it again.", ms / 1000)
        } else {
            format!("State does not answer on {} (`state up` starts it, `state status` says more)", base())
        }
    })?;
    let v: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    if v["ok"] == true { Ok(v["result"].clone()) } else { Err(v["error"].as_str().unwrap_or("error").to_string()) }
}
