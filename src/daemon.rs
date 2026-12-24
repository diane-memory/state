//! The daemon as a process on this machine: who answers on its port, starting it in the
//! background (a login service on macOS and Linux) and stopping it.

use crate::address;
use serde_json::{json, Value};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const LABEL: &str = "dev.state.daemon";

/// What a daemon says of itself in its health answer, so that the CLI can tell its own daemon from
/// another one, an older build from this one, and one it may stop from one a person started.
pub fn identity() -> &'static Value {
    static ME: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    ME.get_or_init(|| json!({"build": build(), "pid": std::process::id(), "data": data_key(), "started_by": std::env::var("STATE_STARTED_BY").unwrap_or_default()}))
}

/// The version and the very file: a rebuilt or reinstalled binary is another build.
fn build() -> String {
    let stamp = std::env::current_exe().and_then(std::fs::metadata).ok().map(|m| {
        let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis()).unwrap_or(0);
        crate::index::hash_hex(format!("{} {t}", m.len()).as_bytes())[..8].to_string()
    });
    format!("{}+{}", env!("CARGO_PKG_VERSION"), stamp.unwrap_or_default())
}

/// Names the data folder without showing its path.
fn data_key() -> String {
    let d = crate::data_dir();
    crate::hub::key(&std::fs::canonicalize(&d).unwrap_or(d).to_string_lossy())
}

pub enum Found {
    Nothing,
    /// something that is not State
    Other,
    State(Health),
}

pub struct Health(pub Value);

impl Health {
    /// The daemon of this data folder. (Before 0.4.0 it did not say whose it is: ours if one has our
    /// log open, and not that of another person on this machine.)
    pub fn mine(&self) -> bool {
        self.0["data"].as_str().map_or_else(|| holder().is_some(), |d| d == data_key())
    }

    pub fn this_build(&self) -> bool {
        self.0["build"] == json!(build())
    }

    /// Whether config.json is still what it was when this daemon started: it reads it once.
    pub fn has_connections(&self, cfg: &crate::hub::Config) -> bool {
        self.0["connections"] == json!(cfg.mark())
    }

    pub fn pid(&self) -> String {
        // (before 0.4.0 it did not say)
        self.0["pid"].as_u64().or_else(|| holder().map(u64::from)).map(|p| p.to_string()).unwrap_or_default()
    }

    /// "service", "up" or "" (a person's own `state serve`).
    fn started_by(&self) -> &str {
        match self.0["started_by"].as_str() {
            Some(by) => by,
            None if service_file().is_some_and(|f| f.exists()) => "service",
            None if detached().is_some() => "up",
            None => "",
        }
    }

    /// Started by a person: theirs to stop.
    pub fn by_hand(&self) -> bool {
        self.started_by().is_empty()
    }
}

/// Who answers on the daemon's address.
pub fn look() -> Found {
    look_at(&format!("http://{}", address::call()))
}

pub fn look_at(url: &str) -> Found {
    let addr = crate::loopback::split(url).0;
    let Some(at) = addr.to_socket_addrs().ok().and_then(|mut a| a.next()) else { return Found::Nothing };
    if TcpStream::connect_timeout(&at, Duration::from_millis(500)).is_err() {
        return Found::Nothing;
    }
    let health = ureq::get(&format!("http://{addr}/v1/health")).timeout(Duration::from_millis(1500)).call().ok().and_then(|r| r.into_json::<Value>().ok());
    // (0.1.0 names no protocol)
    match health.filter(|v| v["ok"] == json!(true) && (v["protocol"].is_string() || v["version"].is_u64() && v["workspaces"].is_u64())) {
        Some(v) => Found::State(Health(v)),
        None => Found::Other,
    }
}

/// Who answers on the daemon's address; when nobody does, this folder's daemon on another one (then
/// true): the address remembered so far, or one that only its own shell knew. A folder has one daemon.
pub fn find() -> (Found, bool) {
    let t0 = Instant::now();
    // (one that is just starting has the log open before it answers: it asks each workspace's server
    // first who it is there, for up to 5 s)
    let patience = Duration::from_secs(5 + 5 * crate::hub::Config::load_checked().map_or(0, |c| c.workspaces.len() as u64));
    loop {
        let here = look();
        if !matches!(here, Found::Nothing) {
            return (here, false);
        }
        match look_at(&format!("http://{}", address::to_call(address::remembered()))) {
            Found::State(h) if h.0["data"] == json!(data_key()) => return (Found::State(h), true),
            _ => {}
        }
        let Some(pid) = holder() else { return (Found::Nothing, false) };
        if t0.elapsed() > patience {
            return (Found::State(Health(json!({"pid": pid}))), true);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The process that has this folder's log open: its daemon, of any version and on any address.
pub fn holder() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let file = std::fs::canonicalize(crate::data_dir().join("state.db-shm")).ok()?;
    let Ok(all) = std::fs::read_dir("/proc") else {
        // macOS (a database browser may have it open too)
        let said = |c: &mut Command| c.output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
        let serves = |pid: &u32| said(Command::new("ps").args(["-ww", "-o", "args=", "-p", &pid.to_string()])).split_whitespace().any(|arg| arg == "serve");
        return said(Command::new("/usr/sbin/lsof").arg("-t").arg(&file)).lines().filter_map(|l| l.parse().ok()).find(serves);
    };
    // (the file itself: in a container the same path may be another file, and this one have another path)
    let id = |f: &Path| std::fs::metadata(f).ok().map(|m| (m.dev(), m.ino()));
    let this = id(&file)?;
    // (/proc/locks would name it at once, but on a busy machine a look at it can miss a line)
    let serves = |pid: &u32| std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.split(|b| *b == 0).any(|arg| arg == b"serve"));
    let has_it = |pid: &u32| std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| fds.flatten().any(|fd| std::fs::read_link(fd.path()).is_ok_and(|f| f.ends_with("state.db-shm")) && id(&fd.path()) == Some(this)));
    all.flatten().filter_map(|p| p.file_name().to_str()?.parse().ok()).find(|pid| serves(pid) && has_it(pid))
}

fn mine_answers() -> bool {
    matches!(look(), Found::State(h) if h.mine())
}

pub fn run(cmd: &mut Command) -> bool {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn service_file() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()));
    if cfg!(target_os = "macos") {
        Some(home.join(format!("Library/LaunchAgents/{LABEL}.plist")))
    } else if cfg!(target_os = "linux") {
        Some(home.join(".config/systemd/user/state.service"))
    } else {
        None
    }
}

/// The data folder, if it is not the usual one.
pub fn own_dir() -> Option<String> {
    let data = crate::data_dir();
    let _ = std::fs::create_dir_all(&data);
    let whole = |d: PathBuf| std::fs::canonicalize(&d).unwrap_or(d);
    Some(whole(data)).filter(|d| *d != whole(address::usual_dir())).map(|d| d.to_string_lossy().to_string())
}

/// Where a service looks for programs: first where this shell finds the agents' CLIs and what they
/// run on (a wake starts them, and `nvm` and its like put them in folders of their own).
fn service_path(shell: &str, home: &str) -> String {
    let usual = format!("{home}/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin");
    let found = |program: &&str| shell.split(':').find(|d| d.starts_with('/') && Path::new(d).join(program).is_file());
    let mut dirs: Vec<&str> = ["claude", "codex", "node"].iter().filter_map(found).filter(|d| !usual.split(':').any(|u| u == *d)).collect();
    dirs.extend(usual.split(':'));
    let mut once = std::collections::HashSet::new();
    dirs.retain(|d| once.insert(*d));
    dirs.join(":")
}

fn uid() -> String {
    Command::new("id").arg("-u").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// Start the daemon in the background and wait until it answers. With a service it also starts at
/// login and restarts if it stops; without one it is a detached process remembered in daemon.pid.
/// `now`: this folder's daemon, if it runs already. It is restarted when `restart` says so (the
/// connections are others now) or when it is another build than this command.
pub fn start(service: bool, now: Option<Health>, restart: bool) -> Result<String, String> {
    let restart = restart || now.as_ref().is_some_and(|h| !h.this_build());
    let was = now.as_ref().filter(|_| restart).map(Health::pid);
    if let Some(h) = now.as_ref().filter(|h| h.by_hand()) {
        let pid = Some(h.pid()).filter(|p| !p.is_empty()).map(|p| format!(", pid {p}")).unwrap_or_default();
        let old = match restart {
            true if h.this_build() => ". IT STILL SHARES WHAT IT DID WHEN IT STARTED: stop it and run `state up` again",
            true => ". IT IS ANOTHER BUILD THAN THIS COMMAND: stop it and run `state up` again",
            false => "",
        };
        return Ok(format!("runs in a `state serve` you started yourself{pid}{old}"));
    }
    let data = crate::data_dir();
    let log = data.join("daemon.log");
    std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
    let mut env = vec![("PATH", service_path(&std::env::var("PATH").unwrap_or_default(), &std::env::var("HOME").unwrap_or_default())), ("STATE_STARTED_BY", "service".to_string())];
    // a service sees neither this shell's environment (the address is in the data folder) nor its folder
    env.extend(own_dir().map(|d| ("STATE_DIR", d)));
    let was_service = now.as_ref().is_some_and(|h| h.started_by() == "service");
    if let Some(f) = service_file().filter(|_| service) {
        let started = if cfg!(target_os = "macos") { launchd(&f, &env, &log, now.is_some(), restart).map(Some) } else { systemd(&f, &env, now.as_ref().map(|h| h.started_by()), restart) };
        if let Some(said) = started? {
            return wait(None, &log, said, was);
        }
    }
    // no service manager, or none wanted: a detached process
    if was_service {
        if !stop_service() {
            return Err(OUT_OF_REACH.into());
        }
    } else if restart {
        stop_detached();
    }
    let mut child = None;
    if now.is_none() || was_service || restart {
        use std::os::unix::process::CommandExt;
        let out = std::fs::OpenOptions::new().create(true).append(true).open(&log).map_err(|e| e.to_string())?;
        let c = Command::new(exe()).arg("serve").env("STATE_STARTED_BY", "up").stdin(Stdio::null()).stdout(out.try_clone().map_err(|e| e.to_string())?).stderr(out).process_group(0).spawn().map_err(|e| e.to_string())?;
        let _ = std::fs::write(pid_file(), c.id().to_string());
        child = Some(c);
    }
    wait(child, &log, "runs in the background until you log out (state down stops it)", was)
}

/// In a shell without the user's session (sudo, cron) `systemctl --user` answers nobody.
pub const OUT_OF_REACH: &str = "it runs as a login service, which this shell cannot reach: try from your own login session";

/// Writes the service's file: what it said before.
fn write_service(f: &Path, text: &str) -> Result<Option<String>, String> {
    let was = std::fs::read_to_string(f).ok();
    std::fs::create_dir_all(f.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(f, text).map_err(|e| e.to_string())?;
    Ok(was)
}

/// macOS. `running`: a daemon of this folder is there.
fn launchd(f: &Path, env: &[(&str, String)], log: &Path, running: bool, restart: bool) -> Result<&'static str, String> {
    let x = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let vars: String = env.iter().map(|(k, v)| format!("<key>{k}</key><string>{}</string>", x(v))).collect();
    let log = x(&log.to_string_lossy());
    let text = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{}</string><string>serve</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
  <key>EnvironmentVariables</key><dict>{vars}</dict>
</dict></plist>
"#,
        x(&exe().to_string_lossy())
    );
    let changed = write_service(f, &text)?.as_ref() != Some(&text);
    let target = format!("gui/{}", uid());
    let ctl = |args: &[&str]| run(Command::new("launchctl").args(args));
    if changed || !running {
        stop_detached();
        boot_out();
        // (launchd may still be busy with the one that went)
        let started = (0..10).any(|i| {
            std::thread::sleep(Duration::from_millis(if i == 0 { 0 } else { 500 }));
            ctl(&["bootstrap", &target, &f.to_string_lossy()])
        });
        if !started {
            return Err("launchctl could not start the service (`state up --no-service` does without it)".into());
        }
    } else if restart {
        ctl(&["kickstart", "-k", &format!("{target}/{LABEL}")]);
    }
    Ok("runs in the background and starts at login (launchd)")
}

/// macOS: end the service and wait until it is gone. launchd takes no service of the same name before
/// that, and kills one that has not ended after 20 s.
fn boot_out() {
    let service = format!("gui/{}/{LABEL}", uid());
    run(Command::new("launchctl").args(["bootout", &service]));
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(25) && run(Command::new("launchctl").args(["print", &service])) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Linux. `Ok(None)`: no service manager here for a user. `running`: who started the daemon that runs.
fn systemd(f: &Path, env: &[(&str, String)], running: Option<&str>, restart: bool) -> Result<Option<&'static str>, String> {
    const SAID: &str = "runs in the background and starts at login (systemd)";
    let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%"));
    let vars: String = env.iter().map(|(k, v)| format!("Environment={}\n", q(&format!("{k}={v}")))).collect();
    let text = format!("[Unit]\nDescription=State daemon\n\n[Service]\nExecStart={} serve\n{vars}Restart=always\n\n[Install]\nWantedBy=default.target\n", q(&exe().to_string_lossy()));
    let was = write_service(f, &text)?;
    let changed = was.as_ref() != Some(&text);
    let ctl = |args: &[&str]| run(Command::new("systemctl").arg("--user").args(args));
    if ctl(&["daemon-reload"]) {
        stop_detached();
        ctl(&["enable", "state.service"]);
        if ctl(&[if restart || changed { "restart" } else { "start" }, "state.service"]) {
            return Ok(Some(SAID));
        }
        ctl(&["disable", "state.service"]);
    } else if let Some(was) = was {
        // it is there again at the next login
        let _ = std::fs::write(f, was);
        return match running {
            Some("service") if !restart => Ok(Some(SAID)),
            Some("service") => Err(OUT_OF_REACH.into()),
            Some(_) => Ok(None),
            None => Err("it is set up as a login service, which this shell cannot reach: run `state up` in your own login session, or `state up --no-service` here for a plain background process".into()),
        };
    }
    let _ = std::fs::remove_file(f);
    Ok(None)
}

/// Until the daemon answers. A big log takes a moment to read; a process that ended will not answer.
/// `was`: the daemon that this one replaces.
fn wait(mut child: Option<Child>, log: &Path, said: &str, was: Option<String>) -> Result<String, String> {
    let (t0, mut told) = (Instant::now(), false);
    while t0.elapsed() < Duration::from_secs(20) {
        let ended = child.as_mut().is_some_and(|c| c.try_wait().ok().flatten().is_some());
        if let Found::State(h) = look() {
            // (an older one that a person started may hold the port)
            if h.mine() && h.this_build() {
                // of two `state up` at once one daemon got the port: that is the one to stop later.
                // (The other, still on its way to it, would take it when that one is stopped)
                if let Some(c) = child.as_mut() {
                    let _ = std::fs::write(pid_file(), h.pid());
                    if h.pid() != c.id().to_string() {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                }
                return Ok(said.to_string());
            }
        }
        // (that other one may still be opening the log)
        if ended && t0.elapsed() > Duration::from_secs(2) {
            let _ = std::fs::remove_file(pid_file());
            break;
        }
        if !told && t0.elapsed() > Duration::from_secs(2) {
            told = true;
            println!("Waiting for the daemon…");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if let Found::State(h) = look() {
        return Err(format!("another build still answers on {} (pid {}): stop it and run `state up` again", address::call(), h.pid()));
    }
    // (one that a person started, where a login service is set up too, looks like the service's)
    if let Some(pid) = holder().map(|p| p.to_string()).filter(|p| was.as_ref() == Some(p)) {
        return Err(format!("the one that runs with this data folder on another address (pid {pid}) did not stop: stop it and run `state up` again"));
    }
    let why = if said.contains("systemd") { "journalctl --user -u state".to_string() } else { log.display().to_string() };
    Err(format!("it does not answer on {}; see {why}", address::call()))
}

pub fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("state"))
}

// ---------------------------------------------------------------- stopping

fn pid_file() -> PathBuf {
    crate::data_dir().join("daemon.pid")
}

/// The process daemon.pid names, if it is still a daemon: after a crash or a restart of the machine
/// the number may belong to anything.
fn detached() -> Option<String> {
    let pid = std::fs::read_to_string(pid_file()).ok()?.trim().to_string();
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // (Alpine's ps does not know these options)
    let args = match std::fs::read_to_string(format!("/proc/{pid}/cmdline")) {
        Ok(a) => a.replace('\0', " "),
        Err(_) => String::from_utf8_lossy(&Command::new("ps").args(["-ww", "-o", "args=", "-p", &pid]).output().ok()?.stdout).to_string(),
    };
    let program = args.trim().strip_suffix(" serve")?.rsplit('/').next()?.to_string();
    let me = exe().file_name().map(|n| n.to_string_lossy().to_string());
    (program == "state" || Some(program) == me).then_some(pid)
}

/// Whether a detached daemon was there and is now stopped.
pub fn stop_detached() -> bool {
    let pid = detached();
    let _ = std::fs::remove_file(pid_file());
    let Some(pid) = pid else { return false };
    run(Command::new("kill").arg(&pid));
    // it saves a snapshot first; the port must be free before another one starts
    for _ in 0..100 {
        if !run(Command::new("kill").args(["-0", &pid])) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// Whether the service was there and is now stopped.
pub fn stop_service() -> bool {
    let Some(f) = service_file().filter(|f| f.exists()) else { return false };
    if cfg!(target_os = "macos") {
        boot_out();
    } else if !run(Command::new("systemctl").args(["--user", "disable", "--now", "state.service"])) && mine_answers() {
        return false;
    }
    let _ = std::fs::remove_file(f);
    true
}

#[cfg(test)]
mod tests {
    /// An old copy of a CLI in a usual folder does not hide the one the shell runs.
    #[test]
    fn a_service_finds_the_clis_this_shell_finds() {
        let tmp = crate::scratch::dir("service-path");
        let bin = |d: &str, p: &str| {
            std::fs::create_dir_all(tmp.join(d)).unwrap();
            std::fs::write(tmp.join(d).join(p), "").unwrap();
            tmp.join(d).to_string_lossy().to_string()
        };
        let (nvm, other) = (bin("nvm/bin", "codex"), bin("other", "tool"));
        bin("nvm/bin", "node");
        let usual = "/h/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin";
        assert_eq!(super::service_path(&format!("{other}:{nvm}:/usr/bin"), "/h"), format!("{nvm}:{usual}"));
        assert_eq!(super::service_path("", "/h"), usual);
    }
}
