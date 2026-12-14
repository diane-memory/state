//! One daemon, several workspaces. A machine can belong to a team workspace for one repository,
//! another workspace for a second one, and keep everything else to itself. The daemon holds the
//! local engine plus one edge engine per connected workspace, and routes every hook, MCP call and
//! dashboard request by repository: cwd → project id → the workspace that project is shared with
//! (`~/.state/config.json`), or the local engine when it is shared with none.

use crate::engine::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// `~/.state/config.json`.
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Config {
    /// this machine's name in the workspaces it joined
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub machine: String,
    /// workspace URL (`https://server/w/<ws>`) → its token
    #[serde(default)]
    pub workspaces: BTreeMap<String, Conn>,
    /// project id (`shop~3fa2c1`) → the workspace URL it is shared with
    #[serde(default)]
    pub projects: BTreeMap<String, String>,
    /// repositories not listed above go here (absent: they stay on this machine)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Conn {
    pub token: String,
    /// the name the workspace knows this machine by (the token's name)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
}

pub fn config_path() -> PathBuf {
    crate::data_dir().join("config.json")
}

impl Config {
    pub fn load() -> Config {
        let Some(v) = std::fs::read_to_string(config_path()).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
            return Config::default();
        };
        // the first format: one connection for everything, {upstream, token, machine}
        if let (Some(up), Some(tok)) = (v["upstream"].as_str(), v["token"].as_str()) {
            let up = up.trim_end_matches('/').to_string();
            let machine = v["machine"].as_str().unwrap_or("").to_string();
            let mut c = Config { machine: machine.clone(), default: Some(up.clone()), ..Default::default() };
            c.workspaces.insert(up, Conn { token: tok.to_string(), name: machine });
            return c;
        }
        serde_json::from_value(v).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let p = config_path();
        std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        // tokens: readable only by this user, written whole or not at all
        let tmp = p.with_extension("json.new");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap() + "\n").map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
    }

    /// Where a project's agents coordinate: a workspace URL, or None for this machine.
    pub fn workspace_for(&self, project: Option<&str>) -> Option<&str> {
        let url = project.and_then(|p| self.projects.get(p)).or(self.default.as_ref())?;
        self.workspaces.contains_key(url).then_some(url.as_str())
    }

    /// Share the repository at `cwd` with a workspace (`all`: every repository); `None` for the
    /// URL keeps it on this machine even when everything else is shared. Says what changed.
    pub fn share(&mut self, url: Option<&str>, cwd: &str, all: bool) -> Option<String> {
        let target = url.map(|u| u.trim_end_matches('/').to_string()).unwrap_or_else(|| "local".into());
        if all {
            self.default = url.map(|_| target);
            return Some("every repository on this machine".into());
        }
        let p = project_here(cwd)?;
        if url.is_none() && self.default.is_none() {
            self.projects.remove(&p);
        } else {
            self.projects.insert(p.clone(), target);
        }
        Some(p)
    }

    /// Forget a workspace and everything shared with it.
    pub fn remove(&mut self, url: &str) {
        self.workspaces.remove(url);
        self.projects.retain(|_, u| u != url);
        if self.default.as_deref() == Some(url) {
            self.default = None;
        }
    }
}

/// A short stable key for a workspace URL (also the name of its data folder).
pub fn key(url: &str) -> String {
    crate::index::hash_hex(url.as_bytes())[..12].to_string()
}

/// The project id of the repository a folder belongs to.
pub fn project_here(cwd: &str) -> Option<String> {
    crate::git::resolve(cwd).map(|i| i.repo).filter(|r| !r.is_empty())
}

pub struct Space {
    pub key: String,
    pub url: String,
    pub machine: String,
    pub engine: Arc<Engine>,
    pub follower: Arc<crate::edge::Follower>,
}

pub struct Hub {
    pub local: Arc<Engine>,
    pub spaces: Vec<Space>,
    pub cfg: Config,
}

impl Hub {
    fn space(&self, url: &str) -> Option<&Space> {
        self.spaces.iter().find(|s| s.url == url)
    }

    /// The engine for a folder: the workspace its repository is shared with, or this machine.
    pub fn for_cwd(&self, cwd: &str) -> Arc<Engine> {
        if self.spaces.is_empty() {
            return self.local.clone();
        }
        let project = if cwd.is_empty() { None } else { self.local.git_info(cwd).map(|i| i.repo) };
        self.cfg.workspace_for(project.as_deref()).and_then(|u| self.space(u)).map(|s| s.engine.clone()).unwrap_or_else(|| self.local.clone())
    }

    /// The engine a dashboard or CLI request means: by workspace key, else by folder, else the
    /// default workspace (a machine that shares everything), else this machine.
    pub fn pick(&self, ws: Option<&str>, cwd: Option<&str>) -> Arc<Engine> {
        match ws.filter(|k| !k.is_empty()) {
            Some("local") => return self.local.clone(),
            Some(k) => {
                if let Some(s) = self.spaces.iter().find(|s| s.key == k || s.url == k) {
                    return s.engine.clone();
                }
            }
            None => {}
        }
        if let Some(c) = cwd.filter(|c| !c.is_empty()) {
            return self.for_cwd(c);
        }
        self.cfg.default.as_deref().and_then(|u| self.space(u)).map(|s| s.engine.clone()).unwrap_or_else(|| self.local.clone())
    }

    /// For the dashboard's switcher and `state up`: every workspace and what goes where.
    pub fn list(&self) -> Value {
        let default = self.cfg.default.clone();
        let mut out = vec![json!({"key": "local", "name": "This machine", "url": null, "version": self.local.version(), "default": default.is_none() || self.space(default.as_deref().unwrap_or("")).is_none()})];
        for s in &self.spaces {
            let projects: Vec<&String> = self.cfg.projects.iter().filter(|(_, u)| **u == s.url).map(|(p, _)| p).collect();
            let name = s.url.rsplit("/w/").next().unwrap_or(&s.url).to_string();
            out.push(json!({"key": s.key, "name": name, "url": s.url, "machine": s.machine, "version": s.engine.version(), "projects": projects, "default": default.as_deref() == Some(s.url.as_str()), "queued": s.follower.queued()}));
        }
        Value::Array(out)
    }
}

/// The working folder named in a hook payload, whatever the agent's format.
pub fn payload_cwd(raw: &[u8]) -> String {
    let Ok(v) = serde_json::from_slice::<Value>(raw) else { return String::new() };
    v["cwd"].as_str().filter(|c| !c.is_empty()).or_else(|| v["workspacePaths"][0].as_str()).or_else(|| v["workspace_roots"][0].as_str()).unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_configs_share_everything_and_new_ones_only_listed_repos() {
        let old: Value = json!({"upstream": "https://s/w/team/", "token": "st_1", "machine": "mbp"});
        let dir = std::env::temp_dir().join(format!("state-hub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // parse the way load() does, without touching the real data dir
        let c = {
            let up = old["upstream"].as_str().unwrap().trim_end_matches('/').to_string();
            let mut c = Config { machine: "mbp".into(), default: Some(up.clone()), ..Default::default() };
            c.workspaces.insert(up, Conn { token: "st_1".into(), name: "mbp".into() });
            c
        };
        assert_eq!(c.workspace_for(Some("anything~1")), Some("https://s/w/team"));
        assert_eq!(c.workspace_for(None), Some("https://s/w/team"));
        let mut c2 = Config::default();
        c2.workspaces.insert("https://s/w/team".into(), Conn { token: "t".into(), name: "mbp".into() });
        c2.workspaces.insert("https://s/w/oss".into(), Conn { token: "u".into(), name: "mbp".into() });
        c2.projects.insert("shop~1".into(), "https://s/w/team".into());
        c2.projects.insert("lib~2".into(), "https://s/w/oss".into());
        assert_eq!(c2.workspace_for(Some("shop~1")), Some("https://s/w/team"));
        assert_eq!(c2.workspace_for(Some("lib~2")), Some("https://s/w/oss"));
        assert_eq!(c2.workspace_for(Some("private~3")), None);
        c2.remove("https://s/w/team");
        assert_eq!(c2.workspace_for(Some("shop~1")), None);
        assert!(!c2.projects.contains_key("shop~1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hook_payloads_name_their_folder() {
        assert_eq!(payload_cwd(br#"{"cwd":"/a"}"#), "/a");
        assert_eq!(payload_cwd(br#"{"workspacePaths":["/b"]}"#), "/b");
        assert_eq!(payload_cwd(br#"{"workspace_roots":["/c"]}"#), "/c");
        assert_eq!(payload_cwd(b"nope"), "");
    }
}
