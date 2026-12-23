//! Where this machine's daemon is, for everything that talks to it: the CLI, the MCP servers and
//! the hooks. Shared by `state` and the tiny `state-hook` binary: standard library only.

use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    std::env::var("STATE_DIR").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".state"))
}

/// Remembers an address that is not the usual one. Agents do not have the environment `state up`
/// ran in, so their hooks and MCP servers find the daemon by this file.
pub fn file() -> PathBuf {
    data_dir().join("addr")
}

fn set(s: String) -> Option<String> {
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

/// The address `state up` last used, else port 7777.
pub fn remembered() -> String {
    std::fs::read_to_string(file()).ok().and_then(set).unwrap_or_else(|| "127.0.0.1:7777".into())
}

/// The address to listen on: `STATE_ADDR`, else the remembered one.
pub fn listen() -> String {
    std::env::var("STATE_ADDR").ok().and_then(set).unwrap_or_else(remembered)
}

/// The address to call: a daemon that listens on every interface is called on this machine.
pub fn call() -> String {
    to_call(listen())
}

pub fn to_call(listen: String) -> String {
    listen.replacen("0.0.0.0:", "127.0.0.1:", 1).replacen("[::]:", "[::1]:", 1)
}

/// The server to talk to: `STATE_URL` (it may be a cloud workspace), else this machine's daemon.
pub fn base() -> String {
    std::env::var("STATE_URL").unwrap_or_else(|_| format!("http://{}", call()))
}
