//! Where this machine's daemon is, for everything that talks to it: the CLI, the MCP servers and
//! the hooks. Shared by `state` and the tiny `state-hook` binary: standard library only.

use std::path::PathBuf;

/// The data folder: `STATE_DIR`, else the one the last `state up` was given, else `~/.state`.
/// (Agents and other shells do not have that shell's environment.)
pub fn data_dir() -> PathBuf {
    let given = std::env::var("STATE_DIR").ok().and_then(set);
    given.or_else(|| std::fs::read_to_string(dir_file()).ok().and_then(set)).map(PathBuf::from).unwrap_or_else(usual_dir)
}

pub fn usual_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".state")
}

/// Remembers a data folder that is not the usual one.
pub fn dir_file() -> PathBuf {
    usual_dir().join("dir")
}

/// Remembers an address that is not the usual one. Agents do not have the environment `state up`
/// ran in, so their hooks and MCP servers find the daemon by this file.
pub fn file() -> PathBuf {
    data_dir().join("addr")
}

/// The remembered data folder, when it is not there any more and this shell names no other.
#[allow(dead_code)] // (`state up` asks)
pub fn gone() -> Option<PathBuf> {
    let named = std::env::var("STATE_DIR").ok().and_then(set).is_some();
    Some(data_dir()).filter(|d| !named && *d != usual_dir() && !d.join("state.db").exists())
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
