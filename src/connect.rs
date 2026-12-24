//! Connecting this machine to a workspace server: `state login`, `state join`, `state logout`.

use crate::hub;
use crate::usage::fail;
use serde_json::{json, Value};
use std::time::Duration;

/// A call to a workspace server with a token of this machine.
fn post(url: &str, path: &str, token: &str) -> ureq::Request {
    ureq::post(&format!("{url}{path}")).set("Authorization", &format!("Bearer {token}")).set("X-State", "1")
}

/// Whom the server takes the holder of `token` for: `name` is this machine's name there.
pub fn session(url: &str, token: &str, timeout: Duration) -> Result<Value, ureq::Error> {
    Ok(post(url, "/v1/session", token).timeout(timeout).call()?.into_json().unwrap_or_default())
}

const PATIENCE: Duration = Duration::from_secs(60);

pub fn open_in_browser(url: &str) -> bool {
    use std::process::{Command, Stdio};
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    Command::new(opener).arg(url).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn hostname() -> String {
    let said = std::process::Command::new("hostname").arg("-s").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    if said.is_empty() { "machine".into() } else { said }
}

/// `state login URL`: the machine shows a code, the person confirms it in the browser. A workspace's
/// own address (`https://server/w/team`) leads to its server, whose page has that one picked.
pub fn login(url: &str, all: bool) {
    let (base, team) = url.split_once("/w/").unwrap_or((url, ""));
    let (base, team) = (base.trim_end_matches('/'), team.trim_end_matches('/'));
    let name = hostname();
    let start: Value = match ureq::post(&format!("{base}/v1/device/start")).send_json(json!({"name": name})) {
        Ok(r) => r.into_json().unwrap_or_default(),
        Err(ureq::Error::Status(_, r)) => fail(r.into_json::<Value>().unwrap_or_default()["error"].as_str().unwrap_or("the server refused")),
        Err(e) => fail(format!("cannot reach {base}: {e}")),
    };
    let said = |k: &str| start[k].as_str().unwrap_or("").to_string();
    let (device, code, mut verify) = (said("device_code"), said("user_code"), said("verify_url"));
    if !team.is_empty() && team.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        verify += &format!("&ws={team}");
    }
    println!("Confirm this machine in your browser:\n\n    {verify}\n\nCode: {code}   (machine \"{name}\")\nWaiting…");
    // (an opener may stay until its browser is closed)
    std::thread::spawn(move || open_in_browser(&verify));
    for _ in 0..300 {
        std::thread::sleep(Duration::from_secs(2));
        let answer: Value = match ureq::post(&format!("{base}/v1/device/poll")).send_json(json!({"device_code": device})) {
            Ok(r) => r.into_json().unwrap_or_default(),
            Err(ureq::Error::Status(410, _)) => fail(format!("The code expired. Run `state login {base}` again.")),
            Err(_) => continue,
        };
        if answer["status"] == "approved" {
            let (url, token) = (answer["upstream"].as_str().unwrap_or(""), answer["token"].as_str().unwrap_or(""));
            // the server may know it by another name than its own ("laptop-2")
            let who = session(url, token, PATIENCE).unwrap_or_default();
            return connect(url, token, who["name"].as_str().unwrap_or(&name), all);
        }
    }
    fail("Timed out waiting for the browser.")
}

/// `state join https://host/w/<ws>#token=st_…`: connect with a link from the dashboard.
pub fn join(link: &str, all: bool) {
    let Some((url, token)) = link.split_once("#token=") else {
        eprintln!("expected a workspace link like https://host/w/my-team#token=st_…");
        std::process::exit(2)
    };
    let (url, token) = (url.trim_end_matches('/'), token.trim());
    let who = match session(url, token, PATIENCE) {
        Ok(who) => who,
        Err(ureq::Error::Status(..)) => fail("This link is not valid (any more). Ask for a new one."),
        Err(e) => fail(format!("cannot reach {url}: {e}")),
    };
    connect(url, token, who["name"].as_str().unwrap_or("machine"), all);
}

/// Remember a workspace connection. Inside a repository, share that repository with it; with
/// `all`, share every repository on this machine. Anything else stays on this machine.
fn connect(url: &str, token: &str, name: &str, all: bool) {
    let url = url.trim_end_matches('/');
    let mut cfg = hub::Config::load_checked().unwrap_or_else(|e| fail(e));
    let name = name_again(&cfg, url, token).unwrap_or(name.to_string());
    cfg.machine = name.clone();
    cfg.workspaces.insert(url.to_string(), hub::Conn { token: token.to_string(), name: name.clone() });
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let shared = cfg.share(Some(url), &cwd, all);
    if let Err(e) = cfg.save() {
        fail(format!("cannot save {}: {e}", hub::config_path().display()))
    }
    println!("Connected as \"{name}\" to {url}");
    match shared {
        Some(p) => println!("Shared with it: {p}"),
        None => println!("Nothing is shared yet: run `state up {url}` inside a repository to share it (or add --all to share every repository)."),
    }
}

/// A machine that was connected already goes on under the name it had (`Accounts::continue_token`),
/// so that its open sessions and unsent work stay its own. None: it was not, or the server can't.
fn name_again(cfg: &hub::Config, url: &str, token: &str) -> Option<String> {
    let was = cfg.workspaces.get(url).map(|w| &w.token).filter(|t| *t != token)?;
    let answer: Value = post(url, "/v1/edge/continue", token).send_json(json!({"token": was})).ok()?.into_json().ok()?;
    answer["result"]["name"].as_str().map(str::to_string)
}

/// `state logout [URL]`: forget one workspace (or all of them).
pub fn logout(url: Option<&str>) {
    let mut cfg = hub::Config::load_checked().unwrap_or_else(|e| fail(e));
    let gone: Vec<String> = match url.map(|u| u.trim_end_matches('/')) {
        Some(u) if !cfg.workspaces.contains_key(u) => fail(format!("not connected to {u}")),
        Some(u) => vec![u.to_string()],
        None => cfg.workspaces.keys().cloned().collect(),
    };
    for u in &gone {
        cfg.remove(u);
    }
    cfg.save().unwrap_or_else(|e| fail(format!("cannot save {}: {e}", hub::config_path().display())));
    gone.iter().for_each(|u| println!("Disconnected from {u}"));
    println!("Restart State to apply: state up");
}
