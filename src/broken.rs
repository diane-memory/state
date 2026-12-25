//! A commit whose build or tests fail. Tests that fail in a folder with nothing uncommitted say
//! something about the commit it is at, and everyone who has that commit meets the same failure.
//! What such runs gave is kept with the worktree (`Worktree::runs`); who hears of it is decided on
//! the machine of the one who hears, where git knows what its HEAD contains. A command that also
//! passed at the commit where it failed says nothing about the commit: a flaky test, or a machine
//! that lacks something.

use crate::engine::{Engine, OVERLAP_WINDOW};
use crate::git::{changed_at, git, head_moved, GitInfo};
use crate::model::*;
use crate::overlap::ago;
use crate::reactor::{clip, few};
use crate::shell::{base, commands_in, runs_code, Command};
use crate::words::quote_to;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

/// How many runs a worktree keeps.
const KEPT: usize = 8;

/// One command that tests or builds the code, as it just went.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub agent: String,
    /// where it ran
    pub at: GitInfo,
    pub command: String,
    /// the same without fingerprints: it does not leave the machine
    pub here: String,
    /// and as a shell in the worktree's root would run it again, if that can be told
    pub run: Option<String>,
    pub ok: bool,
    pub error: String,
    pub ts: Ms,
}

/// Words that say a command tests or builds the code.
const CHECKS: &[&str] = &["test", "tests", "check", "build", "lint", "spec", "e2e", "conformance", "clippy", "compile", "typecheck", "tsc", "vet", "verify", "vitest", "jest", "pytest", "unittest", "mypy", "ruff", "rspec", "phpunit", "ctest", "tox"];
/// Arguments that do not change what passes.
const QUIET: &[&str] = &["-q", "--quiet", "-v", "--verbose", "--no-fail-fast"];
/// Arguments that ask for more than the command does without them; others choose a part of it.
const WIDER: &[&str] = &["--workspace", "--all", "--all-targets", "--all-features", "--features", "--release", "-race", "./..."];

/// The machine's own trouble, which says nothing of the code.
pub(crate) const OWN: &[&str] = &["Address already in use", "EADDRINUSE", "ECONNREFUSED", "Connection refused", "Permission denied", "command not found", ": not found", "Could not resolve host"];

/// The command, if it tests or builds the code, without what does not change its result.
pub fn check(command: &Command) -> Option<String> {
    let words: Vec<&str> = runs_code(&command.words)?.iter().map(String::as_str).collect();
    let says = |w: &&str| w.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|t| CHECKS.contains(&t));
    // (code given on the command line is not the project's, nor is a package that is fetched)
    let runs = |w: &str| ["python", "node", "deno", "bun"].iter().any(|p| base(w).starts_with(p));
    let inline = words.windows(2).any(|w| runs(w[0]) && matches!(w[1], "-c" | "-e" | "-" | "-p"));
    let fetches = matches!(words.get(1), Some(&("install" | "i" | "add" | "pip")));
    (!inline && !fetches && words.iter().any(says)).then(|| crate::secrets::redact(&words.join(" ")))
}

/// Whether a command does more than to check, by its words (`npm publish --tag test`, `make test-and-deploy`,
/// `pytest --snapshot-update`): whoever ran it wanted that once. (The name of a test file says nothing.)
fn does_more(words: &[String]) -> bool {
    const DOES: &[&str] = &["publish", "deploy", "push", "upload", "apply", "destroy", "delete", "drop", "flush", "reset", "migrate", "seed", "rollout", "ship", "send", "sync", "fix", "update"];
    let file = |i: usize, w: &str| i > 0 && !w.starts_with('-') && (w.contains(['/', '.']) || w.contains("::"));
    let tells = |w: &str| w.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|t| DOES.contains(&t));
    // (what stands behind `-k` is a test's name)
    words.iter().enumerate().any(|(i, w)| !file(i, w) && tells(w) && !(i > 0 && matches!(words[i - 1].as_str(), "-k" | "-t" | "-run" | "--grep" | "-g")))
}

/// A command as a line of shell, for `state land` to run it again. None: what is in it is not all there is (a
/// variable, a pattern that the shell filled in, a secret), or it does more than to check.
fn as_line(command: &Command) -> Option<String> {
    const BEFORE: &[&str] = &["if", "elif", "then", "else", "while", "until", "do", "!", "{"];
    let words = || command.words.iter().skip_while(|w| BEFORE.contains(&w.as_str()));
    if words().any(|w| w.contains(['$', '`', '*', '?'])) || does_more(&command.words) {
        return None;
    }
    // (`A="b c"` is an assignment only with its name outside the quotes)
    let mut front = true;
    let line: Vec<String> = words().map(|w| {
        let name = w.split_once('=').filter(|(n, _)| front && !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        front &= name.is_some();
        name.map_or_else(|| crate::shell::quoted(w), |(n, v)| format!("{n}={}", if v.is_empty() { String::new() } else { crate::shell::quoted(v) }))
    }).collect();
    let line = line.join(" ");
    (crate::secrets::redact(&line) == line).then_some(line)
}

/// What a line of shell checks, as `Outcome::here` has it; the line itself, when it is no check that State
/// knows, or several, or when more than the check decides how it ends (`pytest || true`, `SLOW=1 pytest`).
pub fn as_check(line: &str) -> String {
    let all = crate::shell::commands(line);
    let plain = line.replace("&&", " ").replace(">&", " ").replace("&>", " ");
    let set = |c: &Command| c.words.first().is_some_and(|w| w.split_once('=').is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')));
    if plain.contains([';', '&', '\n', '!']) || plain.contains("||") || all.iter().any(set) {
        return line.trim().to_string();
    }
    let mut checks = all.iter().filter_map(|c| Some((c, check(c)?)));
    match (checks.next(), checks.next()) {
        (Some((c, what)), None) if c.dir.as_os_str().is_empty() => what,
        (Some((c, what)), None) => format!("cd {} && {what}", crate::shell::quoted(&c.dir.to_string_lossy())),
        _ => line.trim().to_string(),
    }
}

/// Whether a command after a check may have put back the code that was checked, or moved HEAD.
fn moves_on(command: &Command, ok: bool) -> bool {
    let has = |w: &str| command.words.iter().any(|s| s == w);
    match command.program() {
        "git" => ["checkout", "switch", "restore", "stash", "reset"].iter().any(|v| has(v)) || !ok && ["pull", "merge", "rebase"].iter().any(|v| has(v)),
        "sed" => command.words.iter().any(|s| s.starts_with("-i")),
        first => matches!(first, "cp" | "mv" | "patch"),
    }
}

/// Whether a command names another folder to run in.
fn elsewhere(command: &Command, dir: &std::path::Path, root: &str) -> bool {
    let real = |p: std::path::PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    command.words.windows(2).any(|w| matches!(w[0].as_str(), "-C" | "--prefix" | "--cwd" | "--manifest-path") && !real(dir.join(&w[1])).starts_with(root))
}

/// Whether a line counts something that is not zero: `3 failed, 1 passed`. The title of a test may
/// say `after 3 failed attempts`, and a log `2 errors`.
fn counts(l: &str, what: &[&str]) -> bool {
    let words: Vec<&str> = l.split_whitespace().collect();
    let bare = |w: &str| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string();
    (1..words.len()).any(|i| {
        let next = words.get(i + 1).copied().unwrap_or("");
        let timed = matches!(next, "in" | "during");
        let ends = timed || !words[i].starts_with("error") && (words[i].ends_with([',', ';', '.', ')']) || !next.starts_with(char::is_alphabetic));
        ends && what.contains(&bare(words[i]).as_str()) && bare(words[i - 1]).parse::<u32>().is_ok_and(|n| n > 0)
    })
}

/// Whether a line sums a failed run up: many failures have the same.
pub(crate) fn sums_up(l: &str) -> bool {
    const FAILED: &[&str] = &["error: could not compile", "error: test failed", "test result: FAILED", "FAILED (", "npm ERR!", "npm error", "BUILD FAILED", "make: ***", "SyntaxError:"];
    FAILED.iter().any(|f| l.starts_with(f)) || counts(l, &["failed", "failure", "failures", "error", "errors"])
}

fn fails(l: &str) -> bool {
    sums_up(l) || ["--- FAIL", "FAIL\t", "FAIL "].iter().any(|f| l.starts_with(f)) || l.contains("error TS")
}

/// What the output says of the result, where the exit code is another command's (`npm test | tail`).
fn verdict(command: &str, out: &str) -> Option<bool> {
    let builds = !command.contains("test");
    let passes = |l: &str| l == "OK" || l.starts_with("ok  ") || l.starts_with("test result: ok") || builds && l.starts_with("Finished ") || counts(l, &["passed"]);
    if out.lines().any(|l| fails(l.trim())) {
        return Some(false);
    }
    out.lines().any(|l| passes(l.trim())).then_some(true)
}

/// The line that says what went wrong, the same on every machine.
fn error_line(out: &str, root: &str) -> String {
    let tells = |l: &&str| !l.starts_with("warning") && (l.starts_with("error") || l.contains("Error:") || l.contains("error:") || l.contains("error[") || l.ends_with("FAILED") || l.contains("panicked at") || fails(l));
    let lines = || out.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("Exit code "));
    let line = lines().find(tells).or_else(|| lines().last()).unwrap_or("");
    clip(&crate::secrets::redact(&line.replace(&format!("{root}/"), "")), 160)
}

/// What a shell step says about the code in the folder it ran in. None when it ran no test or
/// build, or several, or when its result cannot be told.
pub fn outcome(engine: &Engine, agent: &str, cmd: &str, cwd: &str, input: &Value, resp: &Value) -> Option<Outcome> {
    let ran = commands_in(cmd, cwd);
    let mut checks = ran.iter().enumerate().filter_map(|(i, (dir, c))| Some((i, dir, check(c)?)));
    let (i, dir, command) = checks.next().filter(|_| checks.next().is_none())?;
    let background = input["run_in_background"] == true || !resp["backgroundTaskId"].is_null() || cmd.trim_end().ends_with('&');
    if background || resp["interrupted"] == true {
        return None;
    }
    let text = |k: &str| resp[k].as_str().unwrap_or("");
    let out = output(resp);
    let exit = exit_code(resp).or_else(|| text("error").strip_prefix("Exit code ")?.lines().next()?.trim().parse().ok());
    // (Claude Code tells of a command that failed in a hook of its own)
    let exit = exit.or((resp["stdout"].is_string() && resp["error"].is_null()).then_some(0));
    let last = i + 1 == ran.len();
    let alone = ran.iter().enumerate().all(|(j, (_, c))| i == j || matches!(c.program(), "export" | "source" | "." | "set" | "echo" | ""));
    let ok = match exit {
        // killed, timed out, not found: nothing the code did
        Some(n) if !(0..124).contains(&n) => return None,
        Some(0) if last => true,
        Some(n) if n != 0 && last && alone => false,
        _ => verdict(&command, &out)?,
    };
    if ran[i + 1..].iter().any(|(_, c)| moves_on(c, ok)) {
        return None;
    }
    let at = engine.place(&dir.to_string_lossy()).filter(|i| !i.root.is_empty())?;
    let below = std::fs::canonicalize(dir).ok()?.strip_prefix(&at.root).ok()?.to_string_lossy().to_string();
    if elsewhere(&ran[i].1, dir, &at.root) {
        return None;
    }
    let command = command.replace(&format!("{}/", at.root), "");
    let error = if ok { String::new() } else { error_line(&out, &at.root) };
    // (and a command that asks for what is not there)
    const ASKED: &[&str] = &["no tests ran", "file or directory not found", "unexpected argument", "no test target", "did not match any packages", "Missing script"];
    if OWN.iter().chain(ASKED).any(|o| error.contains(o)) || error.contains(" deselected") && !fails(&error) || !ok && ["No space left on device", "signal: 9"].iter().any(|o| out.contains(o)) {
        return None;
    }
    if !ok && not_installed(Path::new(&at.root), dir, &out) {
        return None;
    }
    let from_root = |c: &str| if below.is_empty() { c.to_string() } else { format!("cd {} && {c}", crate::shell::quoted(&below)) };
    let here = from_root(&clip(&command, 200));
    let run = as_line(&ran[i].1).map(|c| from_root(&c));
    let (command, error) = if engine.edge.is_some() { sealed(&command, &error) } else { (command, error) };
    let command = if below.is_empty() { command } else { format!("cd {below} && {command}") };
    Some(Outcome { agent: agent.into(), at, command: clip(&command, 200), here, run, ok, error, ts: now_ms() })
}

/// Whether a check failed for a package that this copy has not installed: a new worktree or clone has
/// none. It says something about the commit when the packages are there and the project does not ask
/// for the one that is missing.
fn not_installed(root: &Path, dir: &Path, out: &str) -> bool {
    // (`./cart` and `/w/src/cart.js` are the project's own)
    let after = |said: &str| out.split_once(said).and_then(|(_, r)| r.split('\'').next()).filter(|m| !m.is_empty() && !m.starts_with(['.', '/', '~', '#']) && !m.starts_with("@/"));
    // the project's folders, from where it ran up to the root
    let dirs = || dir.ancestors().take_while(|d| d.starts_with(root)).chain([root]);
    let asks = |files: &[&str], package: &str| {
        let asks = |text: String| text.to_lowercase().contains(&package.to_lowercase());
        dirs().flat_map(|d| files.iter().map(move |f| d.join(f))).filter_map(|f| std::fs::read_to_string(f).ok()).any(asks)
    };
    if let Some(module) = ["Cannot find module '", "Cannot find package '"].iter().find_map(|s| after(s)) {
        let parts = if module.starts_with('@') { 2 } else { 1 };
        let package = module.split('/').take(parts).collect::<Vec<_>>().join("/");
        return !dirs().any(|d| d.join("node_modules").is_dir()) || asks(&["package.json"], &format!("\"{package}\""));
    }
    let Some(module) = after("No module named '").and_then(|m| m.split('.').next()) else { return false };
    let ours = dirs().flat_map(|d| [d.to_path_buf(), d.join("src")]).any(|d| d.join(module).is_dir() || d.join(format!("{module}.py")).is_file());
    const ASKED: &[&str] = &["pyproject.toml", "requirements.txt", "requirements-dev.txt", "setup.py", "setup.cfg", "Pipfile", "environment.yml"];
    !ours && (asks(ASKED, module) || !dirs().any(|d| ASKED.iter().any(|f| d.join(f).is_file())))
}

/// What a machine tells its team of a command and its error: shell commands and errors stay on the
/// machine (docs/security.md), so all but the program and the words State knows go as fingerprints,
/// by which two reports of one failure are still known as one.
fn sealed(command: &str, error: &str) -> (String, String) {
    let known = |w: &str| CHECKS.contains(&w) || QUIET.contains(&w) || WIDER.contains(&w) || w == "run";
    let words: Vec<String> = command.split(' ').enumerate().map(|(i, w)| if i == 0 { base(w).to_string() } else if known(w) { w.to_string() } else { print(w) }).collect();
    (words.join(" "), if error.is_empty() || sums_up(error) { String::new() } else { print(error) })
}

/// The exit status that a tool's answer names.
pub(crate) fn exit_code(resp: &Value) -> Option<i64> {
    ["exit_code", "exitCode"].iter().find_map(|k| resp[*k].as_i64().or(resp["metadata"][*k].as_i64()))
}

/// All that a command printed, as a tool's answer has it.
pub(crate) fn output(resp: &Value) -> String {
    let text = |k: &str| resp[k].as_str().unwrap_or("");
    let all = [resp.as_str().unwrap_or(""), text("error"), text("stdout"), text("stderr"), text("output")].join("\n");
    if all.contains('\u{1b}') { strip_colours(&all) } else { all }
}

/// What a text is known by on other machines.
pub(crate) fn print(text: &str) -> String {
    format!("#{}", &crate::index::hash_hex(text.as_bytes())[..8])
}

/// Terminal colours (`ESC [ … m`) would hide what a line starts with.
fn strip_colours(text: &str) -> String {
    let mut parts = text.split("\u{1b}[");
    let first = parts.next().unwrap_or("").to_string();
    parts.fold(first, |out, p| out + p.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';').strip_prefix(['m', 'K']).unwrap_or(p))
}

/// The folder and the program, without its arguments.
fn program(command: &str) -> &str {
    let run = command.rfind("&& ").map(|i| i + 3).unwrap_or(0);
    &command[..run + command[run..].find(' ').unwrap_or(command.len() - run)]
}

/// Whether `failed` passes too when `passed` does: the same command, or a wider one (`cargo test`
/// for `cargo test cart`, not for `cargo test --workspace`). Tests of a compiled language that pass
/// were built.
pub(crate) fn covers(passed: &str, failed: &str) -> bool {
    if passed == failed || program(passed) != program(failed) {
        return passed == failed;
    }
    let args = |c: &str| c[program(c).len()..].split_whitespace().map(str::to_string).collect::<Vec<_>>();
    let (ours, theirs) = (args(passed), args(failed));
    let more = theirs.iter().any(|w| WIDER.contains(&w.split('=').next().unwrap_or(w)) && !ours.contains(w));
    let built = matches!(program(failed).rsplit(' ').next(), Some("cargo" | "go" | "swift" | "zig" | "dotnet")) && theirs.iter().any(|w| w == "build" || w == "check");
    // (`tests` has `tests/cart.py::test_total`)
    let below = |w: &str| theirs.iter().any(|t| t.strip_prefix(w.trim_end_matches('/')).is_some_and(|r| r.starts_with('/')) && !w.starts_with('-'));
    !more && ours.iter().all(|w| theirs.contains(w) || QUIET.contains(&w.as_str()) || built && w == "test" || below(w))
}

/// Whether a check that passed stands for another one that was asked for, so that it need not run. That one
/// may name a part of it, but have no option of its own: what those ask for (`clippy -- -D warnings`,
/// `pytest --runslow`) nobody saw pass.
pub fn speaks_for(passed: &str, asked: &str) -> bool {
    let own = |w: &str| w.starts_with('-') && !QUIET.contains(&w) && !passed.split(' ').any(|p| p == w);
    covers(passed, asked) && !asked.split(' ').any(own)
}

/// Which of two checks says more: the one that has the other in it; tests before others; one of everything
/// before one that names a file or picks some (`-k cart`, `npm run test:unit`).
pub fn wider<'a>(a: &'a str, b: &'a str) -> &'a str {
    if covers(a, b) {
        return a;
    }
    const PICKS: &[&str] = &["-k", "-t", "-p", "-g", "-run", "--package", "--lib", "--bin", "--bins", "--doc", "--test", "--grep", "--filter", "--lf", "--last-failed"];
    let script = |w: &str| w.split_once(':').is_some_and(|(of, which)| of == "test" && !matches!(which, "all" | "ci" | "full"));
    let part = |c: &str| c.split(' ').any(|w| PICKS.contains(&w.split('=').next().unwrap_or(w)) || script(w) || w.contains("::") || w.rsplit('/').next().is_some_and(|f| !w.starts_with('-') && f.contains('.') && f.len() > 2));
    let rank = |c: &str| (c.contains("test"), !part(c));
    if covers(b, a) || rank(b) >= rank(a) { b } else { a }
}

fn known<'a>(s: &'a State, repo: &'a str) -> impl Iterator<Item = (&'a Worktree, &'a Run)> {
    s.worktrees.values().filter(move |w| w.repo == repo).flat_map(|w| w.runs.iter().map(move |r| (w, r)))
}

/// Two reports of one break.
fn same(a: &Run, b: &Run) -> bool {
    let alike = !a.error.is_empty() && a.error == b.error;
    if a.commit == b.commit { alike || a.command == b.command } else { alike && !sums_up(&a.error) }
}

/// Two breaks: the errors say so, and so does the commit (what fails with another may follow from it).
fn apart(a: &Run, b: &Run) -> bool {
    let tells = |r: &Run| !r.error.is_empty() && !sums_up(&r.error);
    a.commit != b.commit && tells(a) && tells(b) && a.error != b.error
}

/// Whether the same command passed at the very commit where it failed, there or anywhere.
fn either_way(s: &State, repo: &str, f: &Run) -> bool {
    known(s, repo).any(|(_, r)| r.ok && !r.open && r.commit == f.commit && covers(&r.command, &f.command))
}

/// Where what failed has passed since, at a commit that has the one where it failed.
fn mended<'a>(s: &'a State, repo: &'a str, f: &Run) -> Option<(&'a Worktree, &'a Run)> {
    known(s, repo).find(|(_, r)| r.ok && !r.open && r.ts >= f.ts && covers(&r.command, &f.command) && known(s, repo).any(|(_, o)| !o.ok && same(o, f) && r.mends.contains(&o.commit)))
}

/// Which of `commits` the history of `head` has. Asked of git once, HEAD's again when it moved.
pub(crate) fn reached(engine: &Engine, root: &str, head: &str, commits: BTreeSet<&str>) -> BTreeSet<String> {
    let (key, moved) = (format!("{root}\u{1}{head}"), if head == "HEAD" { head_moved(root) } else { Some(0) });
    let (_, mut known) = engine.live.lock().unwrap().reach.get(&key).filter(|(at, _)| Some(*at) == moved).cloned().unwrap_or_default();
    // (a commit's id comes from other machines, too)
    let ask: Vec<&str> = commits.iter().copied().filter(|c| !known.contains_key(*c) && c.len() >= 40 && c.bytes().all(|b| b.is_ascii_hexdigit())).collect();
    if !ask.is_empty() {
        let list = |how: &[&str], of: &[&str]| git(root, &[&["rev-list"], how, of].concat());
        let here = list(&["--ignore-missing", "--no-walk"], &ask).unwrap_or_default();
        let here: Vec<&str> = here.lines().collect();
        // (None: `head` itself is not here)
        let beyond = if here.is_empty() { None } else { list(&[&format!("^{head}")], &here) };
        known.extend(ask.iter().map(|c| (c.to_string(), here.contains(c) && beyond.as_ref().is_some_and(|b| b.lines().all(|x| x != *c)))));
        if let Some(at) = moved {
            let mut live = engine.live.lock().unwrap();
            if live.reach.len() > 1000 {
                live.reach.clear();
            }
            live.reach.insert(key, (at, known.clone()));
        }
    }
    commits.into_iter().filter(|c| known.get(*c) == Some(&true)).map(str::to_string).collect()
}

/// The runs a worktree keeps after a scan that found it at `head`: those it had, and what ran there
/// since. `clean`: nothing was uncommitted at `seen`; `committed`: the commit last made here.
pub fn runs(engine: &Engine, at: &GitInfo, had: &[Run], head: &str, clean: bool, seen: Ms, committed: Option<&str>) -> Vec<Run> {
    let mut runs = had.to_vec();
    // what passed before it was committed is in this commit, if nobody edited it in between (after
    // a pull on top of it the files do not tell)
    if let Some(made) = committed.filter(|_| clean) {
        let edited = |r: &Run| made == head && git(&at.root, &["diff", "--name-only", "-z", "--no-renames", &r.commit, made]).is_some_and(|l| l.split('\0').any(|f| !f.is_empty() && changed_at(&at.root, f) > r.ts));
        runs.retain(|r| !r.open || !edited(r));
        for r in runs.iter_mut().filter(|r| r.open) {
            (r.open, r.commit) = (false, made.to_string());
        }
    }
    let ran = engine.live.lock().unwrap().checks.remove(&at.toplevel).unwrap_or_default();
    // (one that ended after git was asked is for the next scan, which it has asked for)
    let (ran, later): (Vec<Outcome>, Vec<Outcome>) = ran.into_iter().partition(|o| o.ts <= seen);
    if !later.is_empty() {
        engine.live.lock().unwrap().checks.entry(at.toplevel.clone()).or_default().extend(later);
    }
    for o in ran {
        // (HEAD has left the commit it ran at)
        if head.is_empty() || !clean && !o.ok || head_moved(&at.root).is_some_and(|t| t > o.ts) {
            continue;
        }
        let mut run = Run { command: o.command, commit: head.to_string(), ok: o.ok, open: !clean, error: o.error, by: o.agent, ts: o.ts, mends: vec![] };
        if run.ok {
            let failed: BTreeSet<String> = engine.read(|s| known(s, &at.repo).filter(|(_, f)| !f.ok && covers(&run.command, &f.command) && mended(s, &at.repo, f).is_none()).map(|(_, f)| f.commit.clone()).collect());
            run.mends = reached(engine, &at.root, head, failed.iter().map(String::as_str).collect()).into_iter().collect();
            // (changes that mend nothing are nobody's news)
            if run.open && run.mends.is_empty() {
                continue;
            }
        }
        if runs.iter().any(|r| engine.read(|s| again(s, &at.repo, r, &run))) {
            continue;
        }
        runs.retain(|r| r.ts > run.ts - OVERLAP_WINDOW && !(r.ok && run.ok && r.command == run.command && (r.open || r.mends.is_empty())));
        runs.push(run);
        keep_last(&mut runs);
    }
    runs
}

/// Whether `run` went as `before` did, which is no news: the first time says since when.
fn again(s: &State, repo: &str, before: &Run, run: &Run) -> bool {
    if before.ok != run.ok || before.command != run.command {
        return false;
    }
    if run.ok { !run.open && !before.open && before.commit == run.commit && before.mends == run.mends } else { same(before, run) && mended(s, repo, before).is_none() }
}

fn keep_last(runs: &mut Vec<Run>) {
    let more = runs.len().saturating_sub(KEPT);
    runs.drain(..more);
}

/// Take over what a worktree that is gone knew: where a break was met, and where it was mended.
pub fn inherit(runs: &mut Vec<Run>, theirs: Vec<Run>) {
    runs.extend(theirs.into_iter().filter(|r| !r.open));
    runs.sort_by_key(|r| r.ts);
    keep_last(runs);
}

/// A failure as one agent sees it.
struct Broken {
    run: Run,
    /// its own family saw it
    mine: bool,
    /// the others who did, and since when
    by: Vec<String>,
    since: Ms,
    /// where it passed again, and that in words
    passed: Option<(String, String)>,
    /// where the same command passed, perhaps at a commit that has this one
    maybe: Vec<String>,
    /// who has it in hand
    hand: String,
}

/// The failures at the commits an agent has (`have`), the first one first.
fn seen_by(s: &State, repo: &str, agent: &str, now: Ms, have: &BTreeSet<String>) -> Vec<Broken> {
    let mut failed: Vec<&Run> = known(s, repo).map(|(_, r)| r).filter(|r| !r.ok && r.ts > now - OVERLAP_WINDOW).collect();
    failed.sort_by_key(|r| r.ts);
    let mut out = Vec::new();
    for f in failed.iter().filter(|f| have.contains(&f.commit)) {
        if failed.iter().any(|d| same(d, f) && either_way(s, repo, d)) {
            continue;
        }
        let (mine, others): (Vec<&Run>, Vec<&Run>) = failed.iter().filter(|o| same(o, f)).partition(|o| s.same_family(&o.by, agent));
        let mut by: Vec<String> = Vec::new();
        for o in &others {
            let label = s.agent_label(&o.by);
            if !by.contains(&label) {
                by.push(label);
            }
        }
        let passed = mended(s, repo, f);
        if passed.is_some_and(|(_, r)| s.same_family(&r.by, agent)) {
            continue;
        }
        let passed = passed.map(|(w, r)| {
            let pushed = if w.head == r.commit && w.unpushed > 0 { ", not pushed yet" } else { "" };
            (r.commit.clone(), format!("passed again for {} {}, at {}{pushed}", s.agent_label(&r.by), ago(now - r.ts), short(&r.commit)))
        });
        let maybe = known(s, repo).filter(|(_, r)| r.ok && !r.open && covers(&r.command, &f.command)).map(|(_, r)| r.commit.clone()).collect();
        let fix = known(s, repo).find(|(w, r)| r.open && r.commit == w.head && r.mends.contains(&f.commit) && !s.same_family(&r.by, agent));
        let fix = fix.map(|(_, r)| format!(" It passes for {} with changes not committed yet.", s.agent_label(&r.by)));
        let hand = fix.or_else(|| on_it(s, agent, &f.commit).map(|w| format!(" {w}"))).unwrap_or_default();
        out.push(Broken { run: (*f).clone(), mine: !mine.is_empty(), since: others.first().map(|o| o.ts).unwrap_or(f.ts), by, passed, maybe, hand });
    }
    out
}

fn short(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

/// Who else says it is on a broken commit: it names it in what it announced, or in its task.
fn on_it(s: &State, agent: &str, commit: &str) -> Option<String> {
    let names = |t: &str| t.contains(short(commit));
    let said = s.agents.values().filter(|a| a.status != "ended" && !s.same_family(&a.id, agent)).find_map(|a| {
        let plan = a.intention.as_ref().and_then(|i| i.said()).filter(|(t, _)| names(t)).map(|(t, ts)| (ts, t));
        let task = || s.tasks.values().find(|t| t.status == "claimed" && t.holder() == Some(&a.id) && (names(&t.title) || names(&t.detail))).map(|t| (t.taken.unwrap_or(t.updated), t.title.as_str()));
        plan.or_else(task).map(|(ts, text)| (a, ts, text))
    })?;
    let (a, ts, text) = said;
    Some(format!("{} said {} that it is on it: {}.", s.agent_label(&a.id), ago(now_ms() - ts), quote_to(text, 100)))
}

/// For an agent that announces it is on a broken commit: who already is.
pub fn also_on_it(s: &State, agent: &str, text: &str) -> Vec<String> {
    let commits: BTreeSet<&str> = s.worktrees.values().flat_map(|w| &w.runs).filter(|r| !r.ok && text.contains(short(&r.commit))).map(|r| r.commit.as_str()).collect();
    commits.into_iter().filter_map(|c| Some(format!("commit {}: {}", short(c), on_it(s, agent, c)?))).collect()
}

/// What an agent was told of a break already: "told" that it is there, "met" it itself, "passed".
struct Heard<'a> {
    engine: &'a Engine,
    agent: &'a str,
}

impl Heard<'_> {
    fn key(&self, what: &str, f: &Run) -> String {
        format!("{}\u{1}{what}\u{1}{}\u{1}{}", self.agent, f.commit, program(&f.command))
    }

    fn was(&self, what: &str, f: &Run) -> bool {
        self.engine.live.lock().unwrap().warned.contains_key(&self.key(what, f))
    }

    fn now(&self, what: &str, f: &Run) {
        self.engine.live.lock().unwrap().warned.insert(self.key(what, f), now_ms());
    }
}

/// A failed command as it may stand in a text. (What stayed on its machine is a fingerprint: `sealed`.)
fn spoken(command: &str) -> String {
    let words: Vec<&str> = command.split(' ').map(|w| if w.starts_with('#') { "…" } else { w }).collect();
    quote_to(&words.join(" "), 100)
}

impl Broken {
    /// "`cargo test` failed at commit 1a2b3c4, which you have, for ben 5 min ago, …"
    fn told(&self) -> String {
        let f = &self.run;
        let error = if f.error.is_empty() || f.error.starts_with('#') { String::new() } else { format!(": {}", quote_to(&f.error, 160)) };
        format!("{} failed at commit {}, which you have, for {} {}, with nothing uncommitted{error}.", spoken(&f.command), short(&f.commit), few(&self.by), ago(now_ms() - self.since))
    }
}

/// What an agent whose folder is `at` has not heard yet of the broken commits its HEAD has: one
/// line for a break, and one when it passed again if the agent met it itself. `ran`: the test or
/// build that this step was. `noted`: the agent hears a note on what failed in it, and needs no second line
/// on that.
pub fn news(engine: &Engine, agent: &str, at: &GitInfo, ran: Option<&Outcome>, noted: bool) -> Option<String> {
    let failures: BTreeSet<String> = engine.read(|s| known(s, &at.repo).filter(|(_, r)| !r.ok).map(|(_, r)| r.commit.clone()).collect());
    let have = |commits: BTreeSet<&str>| if commits.is_empty() { BTreeSet::new() } else { reached(engine, &at.root, "HEAD", commits) };
    let broken = have(failures.iter().map(String::as_str).collect());
    if broken.is_empty() {
        return None;
    }
    let all = engine.read(|s| seen_by(s, &at.repo, agent, now_ms(), &broken));
    let heard = Heard { engine, agent };
    let failed = ran.filter(|o| !o.ok);
    let mut open: Vec<&Run> = Vec::new();
    let mut said = Vec::new();
    for b in &all {
        let f = &b.run;
        if let Some((there, passed)) = &b.passed {
            let again = failed.is_some_and(|o| !o.error.is_empty() && o.error == f.error);
            let met = b.mine || heard.was("met", f) || again;
            if met && !heard.was("passed", f) && have([there.as_str()].into()).is_empty() {
                heard.now("passed", f);
                let known = b.mine || heard.was("told", f);
                said.push(if known { format!("{}, which failed at commit {}, {passed}.", spoken(&f.command), short(&f.commit)) } else { format!("{} It {passed}.", b.told()) });
            }
            continue;
        }
        // one break at a time for a program, unless it is another one: what fails after it may
        // follow from it
        if open.iter().any(|o| program(&o.command) == program(&f.command) && !apart(o, f)) {
            continue;
        }
        // (it fails without this commit too: whoever meets it hears so then, `known.rs`. It still
        // stands before what may follow from it)
        if !b.mine && crate::known::elsewhere(engine, at, f) {
            open.push(f);
            continue;
        }
        let alike = |o: &&Outcome| program(&o.command) == program(&f.command) && (o.error.is_empty() || f.error.is_empty() || crate::failed::masked(&o.error) == crate::failed::masked(&f.error));
        if noted && failed.as_ref().is_some_and(alike) {
            heard.now("told", f);
        }
        if !b.mine && !heard.was("told", f) {
            if b.maybe.iter().any(|c| !reached(engine, &at.root, c, [f.commit.as_str()].into()).is_empty()) {
                continue;
            }
            heard.now("told", f);
            let nobody = || format!(" Nobody has said they are on it; naming {} in state_intend says that you are.", short(&f.commit));
            said.push(format!("{}{}", b.told(), if b.hand.is_empty() { nobody() } else { b.hand.clone() }));
        }
        if failed.is_some_and(|o| program(&o.command) == program(&f.command)) {
            heard.now("met", f);
        }
        open.push(f);
    }
    (!said.is_empty()).then(|| said.join(" "))
}
