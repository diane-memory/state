//! Waking an agent: actually run its CLI again with a message, instead of leaving the message for
//! a session that may never come back. Claude Code resumes its session (`claude -p --resume`),
//! Codex resumes its thread (`codex exec resume`); when there is no session to resume (it was
//! never recorded, or it is gone) a fresh session starts in the same worktree with a hand-over.
//!
//! Only ever started by an explicit human or supervisor action. Every wake is in the log
//! (started / finished / failed, by whom, with what message) and its output goes to a file.

use crate::engine::Engine;
use crate::model::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct WakeRun {
    pub agent: String,
    pub by: String,
    pub text: String,
    pub how: String,
    pub started: Ms,
    pub status: String,
    pub log: String,
    pub finished: Option<Ms>,
    #[serde(default)]
    pub report: String,
    /// the CLI's process, and when that started: a daemon that starts again looks for it
    #[serde(default)]
    process: Option<(String, String)>,
}

#[derive(Default)]
pub struct Wakes {
    pub runs: HashMap<String, WakeRun>,
}

/// The runs under way, in a file beside the log: a restart of the daemon must not lose them.
const TABLE: &str = "wakes.json";

/// Change an agent's run, and keep those under way.
fn change(engine: &Engine, agent: &str, how: impl FnOnce(&mut WakeRun)) {
    let mut w = engine.wakes.lock().unwrap();
    w.runs.get_mut(agent).map(how);
    let under_way: Vec<&WakeRun> = w.runs.values().filter(|r| r.status == "running").collect();
    crate::callers::keep(&engine.dir.join(TABLE), &under_way);
}

/// Take up the runs an earlier daemon left under way: each gets its end in the log, when its CLI is
/// done, or now if that went with the daemon.
pub fn take_up(engine: &Arc<Engine>) {
    let left: Vec<WakeRun> = std::fs::read(engine.dir.join(TABLE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    for run in left {
        engine.wakes.lock().unwrap().runs.insert(run.agent.clone(), run.clone());
        let e = engine.clone();
        std::thread::spawn(move || {
            let runs = || run.process.as_ref().is_some_and(|(process, born)| !crate::process::over(&[(process, born)])[0]);
            let outlived = runs();
            while runs() {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            // (how it ended, only the daemon that started it could have heard: its words say it)
            let said = final_report(&std::fs::read_to_string(&run.log).unwrap_or_default());
            let (phase, detail) = if outlived && !said.is_empty() { ("finished", "State restarted meanwhile") } else { ("failed", "State restarted, and it stopped") };
            end(&e, &run.agent, &run.by, phase, detail, said);
        });
    }
}

/// The end of a run: on the agent's page, and in the log with the agent's own closing words, so
/// everyone sees what came of the wake-up.
fn end(engine: &Engine, agent: &str, by: &str, phase: &str, how: &str, report: String) {
    let _ = engine.commit(agent, None, vec![Body::Wake { agent: agent.into(), by: by.into(), text: report.clone(), phase: phase.into(), detail: how.into() }]);
    change(engine, agent, |r| {
        r.status = phase.into();
        r.how = how.into();
        r.finished = Some(now_ms());
        r.report = report;
    });
}

/// Why a wake-up failed, from its event: how it was tried and what the CLI said. (Without a try the
/// reason is all in `detail`, and in a log or from an edge of 0.4.0 `text` is the human's own message.)
pub fn why(detail: &str, text: &str) -> String {
    let said = text.lines().rev().find(|l| !l.trim().is_empty()).filter(|_| ["resumed ", "continued ", "started ", "State restarted"].iter().any(|tried| detail.starts_with(tried)));
    [crate::words::line(detail, crate::words::SHORT), said.map(|l| format!("it said {}", crate::words::quote_to(l.trim(), 200))).unwrap_or_default()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("; ")
}

/// Whom a wake-up starts, and with what words: a subagent has no conversation of its own to go on
/// with, it was part of its session's.
pub fn aim(s: &State, agent: &str, text: &str) -> Result<(Agent, String), String> {
    let a = s.agents.get(agent).ok_or(format!("no agent {agent}"))?;
    let (target, text) = match s.lead_of(a) {
        Some(lead) => (lead, format!("About your subagent {}: {text}", crate::words::quote(&s.agent_label(agent)))),
        None if a.is_subagent() => return Err(format!("{} was a subagent, and State does not know its session", s.agent_label(agent))),
        None => (a, text.to_string()),
    };
    Ok((target.clone(), text))
}

fn looks_like_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5 && [8, 4, 4, 4, 12].iter().zip(&parts).all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// A session's id as its CLI knows it, without the machine it is on.
fn own_session(session: &str) -> &str {
    session.split('@').next().unwrap_or("")
}

/// What whoever asked for a wake-up reads at once.
fn starting(session: &str) -> &'static str {
    if looks_like_uuid(own_session(session)) {
        "Waking it up — this starts the agent again and spends tokens."
    } else {
        "State does not know its session, so a new one starts in its folder, with its goal, plan and uncommitted files as a hand-over. It does not have the old conversation. This spends tokens."
    }
}

fn state_bin() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| "state".into())
}

/// The prompt a woken agent receives. A resumed session already has its context; a fresh one
/// gets a short hand-over from the shared state.
pub(crate) fn prompt(s: &State, a: &Agent, text: &str, fresh: bool) -> String {
    let msg = format!("Message from the human (via state): {text}");
    if !fresh {
        return format!("{msg}\n\nCall state_sync first to see what changed while you were away.");
    }
    let goal = a.intention.as_ref().map(|i| i.text.clone()).filter(|t| !t.is_empty()).map(|t| crate::words::quote(&t)).unwrap_or_else(|| "(not recorded)".into());
    let plan: Vec<String> = a.intention.as_ref().map(|i| i.plan.iter().map(|p| format!("- [{}] {}", if p.status == "completed" { "x" } else { " " }, crate::words::quote(&p.text))).collect()).unwrap_or_default();
    let dirty = a.worktree.as_ref().and_then(|w| s.worktrees.get(w)).map(|w| crate::replies::some(&w.dirty.iter().map(|d| crate::words::name(&d.path, 200)).collect::<Vec<_>>(), 40)).unwrap_or_default();
    format!(
        "You are taking over the work of an earlier agent session in this worktree (branch {}). Other agents work in parallel in other worktrees; coordinate through the state_* MCP tools.\n\
It was working on: {goal}\n{}{}\n{msg}\n\nStart with state_sync.",
        a.branch.as_deref().map(|b| crate::words::name(b, 100)).unwrap_or_default(),
        if plan.is_empty() { String::new() } else { format!("Its plan:\n{}\n", plan.join("\n")) },
        if dirty.is_empty() { String::new() } else { format!("Uncommitted files it left: {dirty}\n") },
    )
}

/// `fresh`: a new session, also where the agent's own cannot be named. (`claude --continue` and `codex
/// resume --last` take whichever was last in the folder: another agent's, or one that is at work.)
fn command(kind: &str, session: &str, cwd: &str, git_dir: Option<&str>, text: String, fresh: bool) -> Option<(tokio::process::Command, String)> {
    let fresh = fresh || !looks_like_uuid(session);
    let bin = state_bin();
    let mut c;
    let how;
    match kind {
        "claude" => {
            c = tokio::process::Command::new("claude");
            c.arg("-p");
            if !fresh {
                c.args(["--resume", session]);
                how = "resumed its session".to_string();
            } else {
                how = "started a new session".to_string();
            }
            if let Ok(m) = std::env::var("STATE_WAKE_CLAUDE_MODEL") {
                c.args(["--model", &m]);
            }
            let mcp = json!({"mcpServers": {"state": {"command": bin, "args": ["mcp", "claude"]}}}).to_string();
            c.args(["--mcp-config", &mcp]);
            // edits and committing are allowed; anything else follows the project's own settings
            let tools = std::env::var("STATE_WAKE_CLAUDE_TOOLS").unwrap_or_else(|_| "Read,Edit,Write,Glob,Grep,Bash(git status:*),Bash(git diff:*),Bash(git add:*),Bash(git commit:*),mcp__state__*".into());
            c.args(["--permission-mode", "acceptEdits", "--allowedTools", &tools]);
            // `--` keeps the message from being read as another tool name
            c.arg("--").arg(text);
        }
        "codex" => {
            c = tokio::process::Command::new("codex");
            c.arg("exec");
            if !fresh {
                c.args(["resume", session]);
                how = "resumed its thread".to_string();
            } else {
                c.args(["--sandbox", "workspace-write", "--skip-git-repo-check"]);
                how = "started a new session".to_string();
            }
            if let Ok(m) = std::env::var("STATE_WAKE_CODEX_MODEL") {
                c.args(["-m", &m]);
            }
            c.args(["-c", &format!("mcp_servers.state.command=\"{bin}\""), "-c", "mcp_servers.state.args=[\"mcp\",\"codex\"]"]);
            if !fresh {
                c.args(["-c", "sandbox_mode=\"workspace-write\""]);
            }
            // a worktree's git data lives in the main repository's .git: let it commit
            if let Some(g) = git_dir {
                c.args(["-c", &format!("sandbox_workspace_write.writable_roots=[\"{g}\"]")]);
            }
            c.arg(text);
        }
        _ => return None,
    }
    // the woken agent is an agent: its shell never acts as the human (`localauth`)
    c.current_dir(cwd).env("STATE_AGENT", "1").stdin(std::process::Stdio::null()).kill_on_drop(false);
    Some((c, how))
}

const RESUME: &str = "resume";
const NEW: &str = "new session";

/// The agent's closing message from its run output: Codex prints it after "tokens used <n>",
/// Claude's print mode outputs only the answer.
fn final_report(out: &str) -> String {
    let lines: Vec<&str> = out.trim().lines().collect();
    // (the line State wrote above each try; the agent's own words may have such rules, too)
    let head = |l: &&str| l.starts_with("=== ") && [RESUME, NEW].iter().any(|what| l.ends_with(&format!(" ({what}) ===")));
    let own = &lines[lines.iter().rposition(head).map_or(0, |i| i + 1)..];
    let own = match own.iter().rposition(|l| l.starts_with("tokens used")) {
        Some(i) => own.get(i + 2..).unwrap_or(&[]),
        None => own,
    };
    let tail = own.iter().copied().filter(|l| !l.contains("rmcp::transport") && !l.starts_with("warning:")).collect::<Vec<_>>().join("\n");
    let t = tail.trim();
    if t.chars().count() > 1200 { format!("{}…", t.chars().take(1200).collect::<String>()) } else { t.to_string() }
}

/// Start waking `agent`, as `by` asked. Returns immediately; the run is tracked and logged. Only an
/// operator may ask (`wakes::Operator`).
pub fn wake(engine: &Arc<Engine>, agent: &str, text: &str, by: &crate::wakes::Operator) -> Result<Value, String> {
    let by = by.as_str();
    let text = if text.trim().is_empty() { "Continue where you left off." } else { text.trim() };
    let (a, text) = engine.read(|s| aim(s, agent, text))?;
    if a.status == "active" {
        let label = |id: &str| engine.read(|s| s.agent_label(id));
        let whose = if a.id == agent { String::new() } else { format!(" ({} was its subagent)", label(agent)) };
        return Err(format!("{}{whose} is working right now — send it a message instead", label(&a.id)));
    }
    let agent = a.id.as_str();
    if a.kind != "claude" && a.kind != "codex" {
        return Err(format!("don't know how to start a {} agent", a.kind));
    }
    let cwd = engine.real(&a.cwd);
    if !std::path::Path::new(&cwd).is_dir() {
        return Err(format!("its folder {} no longer exists", a.cwd));
    }
    {
        let w = engine.wakes.lock().unwrap();
        if w.runs.get(agent).map(|r| r.status == "running").unwrap_or(false) {
            return Err("it is already being woken".into());
        }
    }
    let dir: PathBuf = engine.dir.join("wake");
    let _ = std::fs::create_dir_all(&dir);
    let log = dir.join(format!("{agent}-{}.log", now_ms()));
    let run = WakeRun { agent: agent.into(), by: by.into(), text: text.clone(), how: String::new(), started: now_ms(), status: "running".into(), log: log.to_string_lossy().to_string(), finished: None, report: String::new(), process: None };
    engine.wakes.lock().unwrap().runs.insert(agent.to_string(), run);
    change(engine, agent, |_| ());
    engine.commit(by, None, vec![Body::Wake { agent: agent.into(), by: by.into(), text: text.clone(), phase: "started".into(), detail: String::new() }])?;
    let says = starting(&a.session);
    let e = engine.clone();
    let agent = agent.to_string();
    let by = by.to_string();
    let log_path = log.to_string_lossy().to_string();
    tokio::spawn(async move {
        let (resume_prompt, fresh_prompt) = e.read(|s| (prompt(s, &a, &text, false), prompt(s, &a, &text, true)));
        let git_dir = e.git_info(&a.cwd).map(|i| i.common);
        let cwd = e.real(&a.cwd);
        let mut how = String::new();
        let mut ok = false;
        // try to continue the agent's own session first, then fall back to a new one
        let session = own_session(&a.session);
        for fresh in [false, true].into_iter().filter(|fresh| *fresh || looks_like_uuid(session)) {
            let Some((mut cmd, h)) = command(&a.kind, session, &cwd, git_dir.as_deref(), if fresh { fresh_prompt.clone() } else { resume_prompt.clone() }, fresh) else { break };
            how = h;
            let out = std::fs::OpenOptions::new().create(true).append(true).open(&log);
            if let Ok(f) = out {
                use std::io::Write;
                let mut f2 = f.try_clone().ok();
                if let Some(f2) = f2.as_mut() {
                    let _ = writeln!(f2, "\n=== {} ({}) ===", how, if fresh { NEW } else { RESUME });
                }
                cmd.stdout(f.try_clone().map(std::process::Stdio::from).unwrap_or(std::process::Stdio::null()));
                cmd.stderr(f.try_clone().map(std::process::Stdio::from).unwrap_or(std::process::Stdio::null()));
            }
            let t0 = std::time::Instant::now();
            let status = match cmd.spawn() {
                Ok(mut child) => {
                    let pid = child.id().map(|p| p.to_string()).unwrap_or_default();
                    change(&e, &agent, |r| r.process = crate::process::birth(&pid).map(|born| (pid, born)));
                    child.wait().await.ok()
                }
                Err(_) => None,
            };
            ok = status.map(|s| s.success()).unwrap_or(false);
            // a resume that fails quickly means there was nothing to resume
            if ok || fresh || t0.elapsed().as_secs() > 20 {
                break;
            }
        }
        let phase = if ok { "finished" } else { "failed" };
        let report = final_report(&std::fs::read_to_string(&log).unwrap_or_default());
        let _ = tokio::task::spawn_blocking(move || end(&e, &agent, &by, phase, &how, report)).await;
    });
    Ok(json!({"ok": true, "text": says, "log": log_path}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_from_codex_and_claude_output() {
        let codex = "=== started a new session (new session) ===\ncodex\nworking...\nmcp: state/state_sync (completed)\ntokens used\n50.442\nI reviewed the changes and did not commit them.\n- LoginForm renders null\n";
        assert_eq!(final_report(codex), "I reviewed the changes and did not commit them.\n- LoginForm renders null");
        let claude = "\n=== resumed its session (resume) ===\nNo conversation found\n\n=== started a new session (new session) ===\nCommitted as abc123. Nothing left.\n";
        assert_eq!(final_report(claude), "Committed as abc123. Nothing left.");
        assert!(looks_like_uuid("0199a1f0-1c2d-7e3f-8a9b-0123456789ab"));
        assert!(!looks_like_uuid("0199a1f0-codex-session-1"));
    }

    /// "Wake … to fix it" is offered for a subagent that ended. Its conversation is its session's; `--continue`
    /// takes whichever was last in the folder, another agent's or the lead's own while it works.
    #[test]
    fn a_subagent_is_not_woken_as_whoever_was_last_in_the_folder() {
        let lead = "0199a1f0-1c2d-7e3f-8a9b-0123456789ab";
        let (cmd, how) = command("claude", &format!("{lead}/ab12"), "/tmp", None, "fix it".into(), false).unwrap();
        let args: Vec<String> = cmd.as_std().get_args().map(|a| a.to_string_lossy().to_string()).collect();
        assert!(!args.contains(&"--continue".to_string()), "{how}: {args:?}");
    }

    /// The wake-up of a subagent is its session's, and says whom it is about; what cannot be started is said.
    #[test]
    fn a_wake_up_of_a_subagent_goes_to_its_session() {
        let uuid = "0199a1f0-1c2d-7e3f-8a9b-0123456789ab";
        let of = |session: &str| Agent { id: crate::sessions::agent_id("claude", session), kind: "claude".into(), name: "claude · shop".into(), session: session.into(), status: "ended".into(), ..Default::default() };
        let (lead, sub) = (of(uuid), of(&format!("{uuid}/ab12")));
        let mut s = State { agents: [(lead.id.clone(), lead.clone()), (sub.id.clone(), sub.clone())].into(), ..Default::default() };
        let (target, text) = aim(&s, &sub.id, "fix it").unwrap();
        assert!(target.id == lead.id && text.starts_with("About your subagent") && text.ends_with(": fix it"), "{} {text}", target.id);
        assert_eq!(aim(&s, &lead.id, "fix it").unwrap().1, "fix it");
        s.agents.remove(&lead.id);
        assert!(aim(&s, &sub.id, "fix it").is_err());
        // a session State cannot name (known through its MCP server only) starts anew
        for kind in ["claude", "codex"] {
            let (cmd, how) = command(kind, "mcp-4711", "/tmp", None, "go on".into(), false).unwrap();
            let args: Vec<String> = cmd.as_std().get_args().map(|a| a.to_string_lossy().to_string()).collect();
            assert!(starting("mcp-4711").contains("a new one starts") && starting(&format!("{uuid}@devbox")).starts_with("Waking it up"));
            assert!(how == "started a new session" && !args.iter().any(|a| a == "--continue" || a == "--last"), "{how}: {args:?}");
        }
    }

    /// An agent that quotes its test run (pytest rules its lines with "=") is heard from its first word.
    #[test]
    fn a_report_that_quotes_a_test_run_is_whole() {
        let out = "\n=== resumed its session (resume) ===\nI repaired the parser.\n\n=== 5 passed in 0.12s ===\nOne thing is left: the migration.\n";
        assert!(final_report(out).starts_with("I repaired the parser."), "{:?}", final_report(out));
    }
}
