//! Which project a repository is, by the same name on every machine: where it lives remotely, as git
//! and ssh understand the URL in its config, or its first commit when it lives nowhere else.

use crate::git::{git, GitInfo};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

/// A remote's URL as (its host and whether ssh goes there, the path), in lowercase; no host for a
/// folder on disk.
fn remote_parts(url: &str) -> (Option<(String, bool)>, String) {
    let u = url.trim();
    let (scheme, u) = u.split_once("://").filter(|(s, _)| ["https", "http", "ssh", "git", "file"].contains(s)).map(|(s, r)| (Some(s), r)).unwrap_or((None, u));
    let u = u.split_once('@').filter(|(user, _)| !user.contains('/')).map(|(_, r)| r).unwrap_or(u);
    let clean = |p: &str| p.trim_end_matches('/').trim_end_matches(".git").to_lowercase();
    let (host, path) = match (u.split_once(':').filter(|(h, _)| !h.contains('/') && scheme != Some("file")), scheme) {
        // "host:22/path" in a URL has a port; "host:2048/path", as scp writes it, a folder
        (Some((h, rest)), Some(_)) => (h, rest.trim_start_matches(|c: char| c.is_ascii_digit())),
        (Some((h, rest)), None) => (h, rest),
        (None, Some(s)) if s != "file" => u.split_once('/').unwrap_or((u, "")),
        _ => return (None, clean(u)),
    };
    (Some((host.to_lowercase(), matches!(scheme, None | Some("ssh")))), clean(path.trim_start_matches('/')))
}

/// `git@github.com:org/shop.git`, `https://user@github.com/org/shop` → `github.com/org/shop`.
/// `real` says where a host name leads (an ssh alias), given whether ssh goes there.
fn normalize(url: &str, real: impl Fn(&str, bool) -> String) -> String {
    let (host, path) = remote_parts(url);
    let Some((host, ssh)) = host else { return path };
    let host = real(&host, ssh).to_lowercase();
    // other doors of the same house: the web name, and ssh over the https port
    let host = match host.strip_prefix("www.").unwrap_or(&host) {
        "ssh.github.com" => "github.com",
        "altssh.gitlab.com" => "gitlab.com",
        "altssh.bitbucket.org" => "bitbucket.org",
        h => h,
    };
    format!("{host}/{path}")
}

/// Hosts everybody calls by the same name.
const HOSTS: &[&str] = &["github.com", "gitlab.com", "bitbucket.org"];

/// Of a remote's URL as it stands (`said`) and as this machine's git and ssh read it, the one the
/// other machines have too. A shorthand or an alias is known here only. A full domain name is what
/// everybody writes, and the address ssh dials for it, or the mirror git reads instead, is this
/// machine's own affair, unless it leads to one of `HOSTS` ("personal.github.com").
fn shared_name(said: String, read: impl Fn() -> String) -> String {
    let host = |o: &str| o.split('/').next().unwrap_or("").to_string();
    let full = host(&said).rsplit_once('.').is_some_and(|(_, top)| !top.is_empty() && top.chars().all(|c| c.is_alphabetic()));
    if HOSTS.contains(&host(&said).as_str()) {
        return said;
    }
    let read = read();
    if full && !HOSTS.contains(&host(&read).as_str()) { said } else { read }
}

/// Where ssh goes for a host name of its config ("github-work" → "github.com"). No network.
fn ssh_host(host: &str, ssh: bool) -> String {
    let plain = || host.to_string();
    if !ssh || host.starts_with('-') || HOSTS.contains(&host) {
        return plain();
    }
    let Ok(o) = Command::new("ssh").args(["-G", host]).stdin(std::process::Stdio::null()).output() else { return plain() };
    String::from_utf8_lossy(&o.stdout).lines().find_map(|l| l.strip_prefix("hostname ").map(|h| h.trim().to_string())).filter(|h| !h.is_empty()).unwrap_or_else(plain)
}

/// The remote a repository is shared through, as its config file has it: "origin", or the only one
/// there is. (its name, its URL)
fn shared_remote(common: &str) -> Option<(String, String)> {
    let cfg = std::fs::read_to_string(Path::new(common).join("config")).ok()?;
    let (mut section, mut remotes) = (None, Vec::<(String, String)>::new());
    for l in cfg.lines().map(str::trim) {
        if l.starts_with('[') {
            section = l.strip_prefix("[remote").and_then(|r| r.trim().strip_prefix('"')).and_then(|r| r.strip_suffix("\"]")).map(str::to_string);
        } else if let (Some(name), Some(("url", url))) = (&section, l.split_once('=').map(|(k, v)| (k.trim(), v.trim()))) {
            if !remotes.iter().any(|(n, _)| n == name) {
                remotes.push((name.clone(), url.to_string()));
            }
        }
    }
    match remotes.iter().position(|(n, _)| n == "origin") {
        Some(i) => Some(remotes.swap_remove(i)),
        None if remotes.len() == 1 => remotes.pop(),
        None => None,
    }
}

/// Where the repository lives remotely, normalized; empty when it has no remote to go by. Git and
/// ssh are asked what the configured URL means (`insteadOf`, host aliases), once per URL.
fn origin_of(common: &str, cwd: &str) -> String {
    static KNOWN: std::sync::OnceLock<crate::sync::Mutex<HashMap<(String, String), String>>> = std::sync::OnceLock::new();
    let Some((name, url)) = shared_remote(common) else { return String::new() };
    let known = KNOWN.get_or_init(Default::default);
    let key = (common.to_string(), url.clone());
    if let Some(o) = known.lock().unwrap().get(&key) {
        return o.clone();
    }
    let origin = shared_name(normalize(&url, |h, _| h.into()), || {
        normalize(&git(cwd, &["ls-remote", "--get-url", &name]).map(|u| u.trim().to_string()).filter(|u| !u.is_empty() && *u != name).unwrap_or(url.clone()), ssh_host)
    });
    known.lock().unwrap().insert(key, origin.clone());
    origin
}

/// A project's id is stable across machines and clone folder names: its name plus a short hash
/// of where it lives (the origin URL, or the first commit when there is no remote). No slashes:
/// file resources are "file:<project>/<path>".
pub fn project_id(common: &str, dir_name: &str, cwd: &str) -> (String, String) {
    let origin = origin_of(common, cwd);
    if !origin.is_empty() {
        return (origin_id(&origin), origin);
    }
    (id(dir_name, &first_commit(cwd).unwrap_or_else(|| common.to_string())), origin)
}

fn first_commit(cwd: &str) -> Option<String> {
    git(cwd, &["rev-list", "--max-parents=0", "HEAD"]).and_then(|o| o.lines().last().map(|l| l.trim().to_string())).filter(|s| !s.is_empty())
}

fn origin_id(origin: &str) -> String {
    id(origin.rsplit('/').next().unwrap_or(origin), origin)
}

fn id(name: &str, key: &str) -> String {
    let name: String = name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' }).collect();
    format!("{name}~{}", &crate::index::hash_hex(key.as_bytes())[..6])
}

/// The id the project of `i` had when the configured URL was taken as it stands:
/// `~/.state/config.json` may still share the project under it.
pub fn former_id(i: &GitInfo) -> Option<String> {
    let (name, url) = shared_remote(&i.common)?;
    if name != "origin" {
        // asked at every call from a repository that is not shared, and git walks the whole history for it
        static FIRST: std::sync::OnceLock<crate::sync::Mutex<HashMap<String, String>>> = std::sync::OnceLock::new();
        let known = FIRST.get_or_init(Default::default);
        let had = known.lock().unwrap().get(&i.common).cloned();
        let first = had.or_else(|| first_commit(&i.root))?;
        known.lock().unwrap().insert(i.common.clone(), first.clone());
        return Some(id(Path::new(&i.common).parent()?.file_name()?.to_str()?, &first));
    }
    Some(origin_id(&match remote_parts(&url) {
        // a number after "host:" was taken for a port in every form
        (Some((host, _)), path) => format!("{host}/{}", path.trim_start_matches(|c: char| c.is_ascii_digit() && !url.contains("://")).trim_start_matches('/')),
        (None, path) => path,
    }))
}

/// "shop~3fa2c1" → "shop"
pub fn project_name(id: &str) -> &str {
    id.split('~').next().unwrap_or(id)
}

#[cfg(test)]
mod tests {
    fn n(u: &str) -> String {
        super::normalize(u, |h, ssh| if ssh && h == "github-work" { "ssh.github.com".into() } else { h.into() })
    }
    #[test]
    fn remotes_normalize_to_one_project() {
        let want = "github.com/org/shop";
        for u in ["git@github.com:org/shop.git", "https://github.com/org/shop.git", "https://user:tok@github.com/org/shop", "ssh://git@github.com/org/shop.git", "ssh://git@github.com:22/org/shop.git", "https://GitHub.com/Org/Shop/", "https://www.github.com/org/shop.git", "ssh://git@ssh.github.com:443/org/shop.git", "git@github-work:org/shop.git", "git@github.com:/org/shop.git"] {
            assert_eq!(n(u), want, "{u}");
        }
        assert_eq!(n("git@gitlab.example.com:team/sub/app.git"), "gitlab.example.com/team/sub/app");
        // a group with a number for a name is not a port
        assert_eq!((n("git@gitlab.com:2048/shop.git"), n("https://gitlab.com/2048/shop.git")), ("gitlab.com/2048/shop".into(), "gitlab.com/2048/shop".into()));
        assert_eq!((n("/srv/git/shop.git"), n("file:///srv/git/shop.git")), ("/srv/git/shop".into(), "/srv/git/shop".into()));
    }

    /// The id from before is looked up at every call from a repository that is not shared: git, which
    /// walks the whole history for it, is asked once.
    #[test]
    fn the_id_from_before_costs_one_walk_of_the_history() {
        let d = crate::scratch::dir("git-former");
        for a in [&["init", "-q"][..], &["remote", "add", "github", "git@github.com:me/other.git"], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init", "--allow-empty"]] {
            assert!(std::process::Command::new("git").arg("-C").arg(&d).args(a).status().unwrap().success());
        }
        let i = crate::git::resolve(d.to_str().unwrap()).unwrap();
        let first = super::former_id(&i);
        std::fs::remove_dir_all(d.join(".git/objects")).unwrap();
        assert!(first.is_some() && super::former_id(&i) == first);
    }

    /// What one machine's ssh or git makes of a name everybody writes does not split the team.
    #[test]
    fn an_address_or_a_mirror_of_one_machine_is_not_the_projects_name() {
        let name = |said: &str, read: &str| super::shared_name(said.into(), || read.into());
        for (said, read, want) in [
            ("git.corp.example/acme/shop", "10.1.2.3/acme/shop", "git.corp.example/acme/shop"),
            ("github.com/acme/shop", "mirror.corp.example/github/acme/shop", "github.com/acme/shop"),
            ("personal.github.com/acme/shop", "github.com/acme/shop", "github.com/acme/shop"),
            ("github.com-work/acme/shop", "github.com/acme/shop", "github.com/acme/shop"),
            ("work/acme/shop", "git.corp.example/acme/shop", "git.corp.example/acme/shop"),
        ] {
            assert_eq!(name(said, read), want, "{said} read as {read}");
        }
    }

    /// Every hook asks which project its folder is, and the answer is kept for 15 seconds: the walk through all commits to the
    /// first one is made once (2 s for a million commits, and a hook waits for 1.5).
    #[test]
    fn the_first_commit_is_looked_for_once() {
        let d = crate::scratch::dir("git-first");
        for a in [&["init", "-q"][..], &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "init", "--allow-empty"]] {
            assert!(std::process::Command::new("git").arg("-C").arg(&d).args(a).status().unwrap().success());
        }
        let first = crate::git::resolve(d.to_str().unwrap()).unwrap().repo;
        std::fs::remove_dir_all(d.join(".git/objects")).unwrap();
        std::fs::create_dir(d.join(".git/objects")).unwrap();
        assert_eq!(crate::git::resolve(d.to_str().unwrap()).unwrap().repo, first, "asked again");
    }
}
