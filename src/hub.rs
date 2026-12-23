//! One daemon, several workspaces. A machine can belong to a team workspace for one repository,
//! another workspace for a second one, and keep everything else to itself. The daemon holds the
//! local engine plus one edge engine per connected workspace, and routes every hook, MCP call and
//! dashboard request by repository: cwd → project id → the workspace that project is shared with
//! (`~/.state/config.json`), or the local engine when it is shared with none.

use crate::engine::Engine;
use crate::sync::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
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
    /// For the daemon: an unreadable file means "nothing shared" (it never writes the file).
    pub fn load() -> Config {
        Config::load_checked().unwrap_or_else(|e| {
            eprintln!("state: {e}; running with no shared workspaces");
            Config::default()
        })
    }

    /// For commands that save the file afterwards: an unreadable file is an error, so the tokens
    /// in it are never written over by an empty config.
    pub fn load_checked() -> Result<Config, String> {
        match std::fs::read_to_string(config_path()) {
            Err(_) => Ok(Config::default()),
            Ok(s) if s.trim().is_empty() => Ok(Config::default()),
            Ok(s) => {
                let v: Value = serde_json::from_str(&s).map_err(|e| format!("{} is not valid JSON ({e}); fix or remove it", config_path().display()))?;
                Config::from_value(v).map_err(|e| format!("{} could not be read ({e})", config_path().display()))
            }
        }
    }

    pub fn from_value(v: Value) -> Result<Config, String> {
        // the first format: one connection for everything, {upstream, token, machine}
        if let (Some(up), Some(tok)) = (v["upstream"].as_str(), v["token"].as_str()) {
            let up = up.trim_end_matches('/').to_string();
            let machine = v["machine"].as_str().unwrap_or("").to_string();
            let mut c = Config { machine: machine.clone(), default: Some(up.clone()), ..Default::default() };
            c.workspaces.insert(up, Conn { token: tok.to_string(), name: machine });
            return Ok(c);
        }
        serde_json::from_value(v).map_err(|e| e.to_string())
    }

    /// A saved workspace for a URL: the workspace itself, or the only one saved on that server.
    pub fn find_workspace(&self, url: &str) -> Option<String> {
        let base = url.split('#').next().unwrap_or(url).trim_end_matches('/');
        if self.workspaces.contains_key(base) {
            return Some(base.to_string());
        }
        let on_server: Vec<&String> = self.workspaces.keys().filter(|k| k.starts_with(&format!("{base}/w/"))).collect();
        (on_server.len() == 1).then(|| on_server[0].clone())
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

    /// The id a repository is listed under here: its own, or one it had before (`project::former_id`).
    pub fn project(&self, i: &crate::git::GitInfo) -> String {
        if self.projects.is_empty() || self.projects.contains_key(&i.repo) {
            return i.repo.clone();
        }
        crate::project::former_id(i, |f| self.projects.contains_key(f)).unwrap_or_else(|| i.repo.clone())
    }

    /// Share the repository at `cwd` with a workspace (`all`: every repository); `None` for the
    /// URL keeps it on this machine even when everything else is shared. Says what changed.
    pub fn share(&mut self, url: Option<&str>, cwd: &str, all: bool) -> Option<String> {
        let target = url.map(|u| u.trim_end_matches('/').to_string()).unwrap_or_else(|| "local".into());
        if all {
            self.default = url.map(|_| target);
            return Some("every repository on this machine".into());
        }
        let i = crate::git::resolve(cwd).filter(|i| !i.repo.is_empty())?;
        self.projects.remove(&self.project(&i));
        let p = i.repo;
        if url.is_some() || self.default.is_some() {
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
    /// session → the engine its first hook went to: a session never changes workspace midway
    pub sessions: Mutex<HashMap<String, Arc<Engine>>>,
    /// the human's key to this daemon (`localauth`)
    pub operator_key: String,
}

impl Hub {
    fn space(&self, url: &str) -> Option<&Space> {
        self.spaces.iter().find(|s| s.url == url)
    }

    /// The engine for a folder: the workspace its repository is shared with, or this machine.
    fn for_cwd(&self, cwd: &str) -> Arc<Engine> {
        if self.spaces.is_empty() {
            return self.local.clone();
        }
        let project = if cwd.is_empty() { None } else { self.local.git_info(cwd).map(|i| self.cfg.project(&i)) };
        self.cfg.workspace_for(project.as_deref()).and_then(|u| self.space(u)).map(|s| s.engine.clone()).unwrap_or_else(|| self.local.clone())
    }

    fn engines(&self) -> impl Iterator<Item = &Arc<Engine>> {
        std::iter::once(&self.local).chain(self.spaces.iter().map(|s| &s.engine))
    }

    /// The engine for a hook: where its session started, so an agent whose folder moves to
    /// another repository keeps reporting (Stop, SessionEnd) to the same workspace.
    pub fn for_hook(&self, raw: &[u8]) -> Arc<Engine> {
        if self.spaces.is_empty() {
            return self.local.clone();
        }
        let v: Value = serde_json::from_slice(raw).unwrap_or(Value::Null);
        let session = ["session_id", "conversationId", "conversation_id"].iter().find_map(|k| v[*k].as_str()).unwrap_or("").to_string();
        if !session.is_empty() {
            if let Some(e) = self.sessions.lock().unwrap().get(&session) {
                return e.clone();
            }
        }
        let e = self.for_cwd(folders(&v).next().unwrap_or(""));
        if !session.is_empty() {
            let mut m = self.sessions.lock().unwrap();
            if m.len() > 10_000 {
                m.clear();
            }
            m.insert(session, e.clone());
        }
        e
    }

    /// An MCP server started outside any repository (Antigravity starts it in "/") belongs to
    /// this machine's live agent of its kind, in whichever workspace that agent works.
    fn for_mcp(&self, kind: &str, cwd: &str) -> Option<Arc<Engine>> {
        if self.spaces.is_empty() || kind.is_empty() || kind == "human" || kind == "supervisor" || self.local.git_info(cwd).is_some() {
            return None;
        }
        self.engines()
            .filter_map(|e| {
                let here = e.ns("/");
                let seen = e.read(|s| {
                    s.agents.values().filter(|a| a.kind == kind && a.status != "ended" && a.worktree.is_some() && a.cwd.starts_with(&here) && !a.session.starts_with("mcp")).map(|a| a.last_seen).max()
                })?;
                Some((seen, e.clone()))
            })
            .max_by_key(|(seen, _)| *seen)
            .map(|(_, e)| e)
    }

    /// The engine a dashboard or CLI request means: by workspace key, else by folder, else the
    /// default workspace (a machine that shares everything), else this machine.
    /// `kind`: of the agent whose MCP server asks (`for_mcp`).
    pub fn pick(&self, ws: Option<&str>, cwd: Option<&str>, kind: Option<&str>) -> Arc<Engine> {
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
            if let Some(e) = kind.and_then(|k| self.for_mcp(k, c)) {
                return e;
            }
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
            out.push(json!({"key": s.key, "name": name, "url": s.url, "machine": s.machine, "version": s.engine.version(), "projects": projects, "default": default.as_deref() == Some(s.url.as_str()), "queued": s.follower.queued(), "cut_off": s.follower.cut_off()}));
        }
        Value::Array(out)
    }
}

/// The working folders a hook payload names, whatever the agent's format; the first is the one it
/// works in.
pub fn folders(payload: &Value) -> impl Iterator<Item = &str> {
    let fields = [&payload["cwd"], &payload["workspacePaths"][0], &payload["workspace_roots"][0]];
    fields.into_iter().filter_map(|v| v.as_str()).filter(|f| !f.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_configs_share_everything_and_new_ones_only_listed_repos() {
        let c = Config::from_value(json!({"upstream": "https://s/w/team/", "token": "st_1", "machine": "mbp"})).unwrap();
        assert_eq!(c.workspaces["https://s/w/team"].token, "st_1");
        assert_eq!(c.find_workspace("https://s"), Some("https://s/w/team".to_string()), "the server URL finds its one workspace");
        assert_eq!(c.find_workspace("https://s/w/team#token=x"), Some("https://s/w/team".to_string()));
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
        assert!(Config::from_value(json!({"workspaces": 3})).is_err(), "a broken file is an error, not an empty config");
    }

    #[test]
    fn hook_payloads_name_their_folder() {
        let folder = |payload: Value| folders(&payload).next().unwrap_or("").to_string();
        assert_eq!(folder(json!({"cwd": "/a"})), "/a");
        assert_eq!(folder(json!({"workspacePaths": ["/b"]})), "/b");
        assert_eq!(folder(json!({"workspace_roots": ["/c"]})), "/c");
        assert_eq!(folder(json!("nope")), "");
    }

    /// A clone made through a host alias is the same project as everyone's, and a config that
    /// shares it under the name it had goes on sharing it.
    #[test]
    fn a_clone_is_the_same_project_however_it_was_cloned() {
        let d = crate::scratch::dir("hub-forms");
        let clone = |name: &str, remote: &str, url: &str| {
            let at = d.join(name);
            std::fs::create_dir_all(&at).unwrap();
            for a in [&["init", "-q"][..], &["config", "url.git@github.com:.insteadOf", "gh:"], &["remote", "add", remote, url]] {
                assert!(std::process::Command::new("git").arg("-C").arg(&at).args(a).status().unwrap().success());
            }
            crate::git::resolve(at.to_str().unwrap()).unwrap()
        };
        let plain = clone("a", "origin", "https://github.com/acme/shop");
        assert_eq!((plain.origin.as_str(), crate::project::former_id(&plain, |_| true)), ("github.com/acme/shop", Some(plain.repo.clone())));
        for (i, (remote, url)) in [("origin", "gh:acme/shop.git"), ("origin", "ssh://git@ssh.github.com:443/acme/shop.git"), ("origin", "https://www.github.com/acme/shop"), ("github", "git@github.com:acme/shop.git")].into_iter().enumerate() {
            assert_eq!(clone(&format!("b{i}"), remote, url).repo, plain.repo, "{remote} {url}");
        }
        let short = crate::git::resolve(d.join("b0").to_str().unwrap()).unwrap();
        let was = crate::project::former_id(&short, |_| true).unwrap();
        assert_ne!(was, short.repo);
        let mut c = Config::default();
        c.workspaces.insert("https://s/w/team".into(), Conn { token: "t".into(), name: "mbp".into() });
        c.projects.insert(was.clone(), "https://s/w/team".into());
        assert_eq!(c.workspace_for(Some(&c.project(&short))), Some("https://s/w/team"));
        c.share(Some("https://s/w/team"), d.join("b0").to_str().unwrap(), false);
        assert_eq!(c.projects.keys().collect::<Vec<_>>(), vec![&short.repo], "listed once, under its name now");
    }

    /// Shared before it had a remote, or even a commit: it goes on in that workspace.
    #[test]
    fn a_shared_project_stays_shared_when_it_gets_a_remote() {
        let at = crate::scratch::dir("hub-young");
        let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(&at).args(["-c", "user.email=t@t", "-c", "user.name=t"]).args(args).status().unwrap().success());
        git(&["init", "-q"]);
        let mut c = Config::default();
        c.workspaces.insert("https://s/w/team".into(), Conn { token: "t".into(), name: "mbp".into() });
        c.share(Some("https://s/w/team"), at.to_str().unwrap(), false).unwrap();
        for step in [&["commit", "-qm", "first", "--allow-empty"][..], &["remote", "add", "origin", "https://github.com/acme/shop"]] {
            git(step);
            let i = crate::git::resolve(at.to_str().unwrap()).unwrap();
            assert!(!c.projects.contains_key(&i.repo));
            assert_eq!(c.workspace_for(Some(&c.project(&i))), Some("https://s/w/team"), "{step:?}");
        }
    }
}
