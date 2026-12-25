//! What a session is after: the goal its human gave it, taken from the prompt, and its plan, taken
//! from its own task list.

use crate::engine::Engine;
use crate::git::GitInfo;
use crate::hooks::text;
use crate::model::*;
use crate::reactor::clip;
use crate::shell::runs_code;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// What a prompt asks for, as one line: the first line a person wrote. None when the whole message
/// is the harness talking, so the agent's goal stays as it was.
pub fn prompt_goal(prompt: &str) -> Option<String> {
    prompt_lines(prompt).first().map(|l| l.to_string())
}

/// The lines of a prompt that a person wrote, skipping what the harness wraps around or injects
/// (agent reports, task notifications, reminders, slash commands).
pub fn prompt_lines(prompt: &str) -> Vec<&str> {
    const HARNESS: &[&str] = &["agent-message", "task-notification", "system-reminder", "command-name", "command-message", "command-args", "local-command-stdout", "local-command-stderr", "user-prompt-submit-hook", "bash-input", "bash-stdout", "bash-stderr", "ide_opened_file", "ide_selection"];
    let t = prompt.trim();
    if t.is_empty() || t.starts_with('/') {
        return vec![];
    }
    let mut out = Vec::new();
    let mut inside: Vec<&str> = Vec::new();
    for line in t.lines() {
        let l = line.trim();
        // opening or closing tags of harness blocks
        if let Some(rest) = l.strip_prefix("</") {
            let name = rest.trim_end_matches('>').split(|c: char| c.is_whitespace()).next().unwrap_or("");
            if inside.last() == Some(&name) {
                inside.pop();
            }
            continue;
        }
        if let Some(rest) = l.strip_prefix('<') {
            let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
            if let Some(h) = HARNESS.iter().find(|h| **h == name) {
                let closes_here = l.contains(&format!("</{h}>"));
                if !closes_here {
                    inside.push(h);
                }
                continue;
            }
        }
        if inside.is_empty() && !l.is_empty() {
            out.push(l);
        }
    }
    out
}

/// "Do the task described in TASK.md" says nothing: when a short prompt only points at a file in
/// the agent's folder, its first line (a heading, usually) is the goal.
pub fn goal_from_file(goal: &str, cwd: &str) -> String {
    if goal.len() > 160 || cwd.is_empty() {
        return goal.to_string();
    }
    let Some(name) = goal.split(|c: char| c.is_whitespace() || c == '`' || c == '"' || c == '\'').map(|w| w.trim_end_matches(['.', ',', ':', ';'])).find(|w| w.ends_with(".md") || w.ends_with(".txt")) else {
        return goal.to_string();
    };
    // only a file inside the agent's own folder: a path elsewhere must not leak into the
    // shared goal (which a cloud workspace sees)
    if name.starts_with('/') || name.starts_with('~') || name.split('/').any(|p| p == "..") {
        return goal.to_string();
    }
    let path = std::path::Path::new(cwd).join(name);
    let inside = std::fs::canonicalize(&path).ok().zip(std::fs::canonicalize(cwd).ok()).map(|(p, c)| p.starts_with(c)).unwrap_or(false);
    if !inside {
        return goal.to_string();
    }
    let first = std::fs::read_to_string(&path).ok().and_then(|t| t.lines().map(|l| l.trim().trim_start_matches('#').trim().to_string()).find(|l| !l.is_empty()));
    match first {
        Some(line) => format!("{} (from {name})", clip(&line, 180)),
        None => goal.to_string(),
    }
}

/// The text without the files it says to leave alone: "do not edit `CHANGELOG.md`" is no plan for that
/// file. Only what the denied verb itself is about: any other word ends that ("do not change the API,
/// fix src/a.ts", "do not edit anything but src/a.ts"), and what is left in is a plan, as it was.
fn without_the_forbidden(text: &str) -> String {
    const VERBS: &[&str] = &["edit", "change", "touch", "modify", "update", "write", "editing", "changing", "touching", "modifying", "updating", "writing"];
    const NOT: &[&str] = &["not", "don't", "don’t", "never", "cannot", "can't", "mustn't"];
    // (what may stand between the verb and the files)
    const LINKS: &[&str] = &["or", "nor", "and", "either", "the", "a", "any", "anything", "all", "existing", "generated", "file", "files", "folder", "code", "test", "tests", "in", "under", "inside", "within", "to"];
    let (mut out, mut denied, mut named, mut negated) = (String::new(), false, false, false);
    let (mut earlier, mut before) = (String::new(), String::new());
    for piece in text.split_inclusive(char::is_whitespace) {
        let word = piece.trim();
        let plain = word.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        let file = word.trim_end_matches(['.', '!', '?', ';', ':']).contains(['.', '/']);
        if VERBS.contains(&plain.as_str()) {
            // ("do not touch a.ts and update b.ts": the second is asked for)
            let goes_on = denied && (matches!(before.as_str(), "or" | "nor") || before == "and" && !named);
            if !goes_on {
                named = false;
                denied = match before.as_str() {
                    // ("the script does not update a.ts" is what is wrong with it)
                    "not" => !matches!(earlier.as_str(), "does" | "did"),
                    // ("never change it without updating a.md")
                    "without" => !negated,
                    w => NOT.contains(&w),
                };
            }
        } else if !file && !plain.is_empty() && !LINKS.contains(&plain.as_str()) {
            denied = false;
        }
        if denied && file {
            named = true;
        } else {
            out.push_str(piece);
        }
        negated |= NOT.contains(&plain.as_str());
        if word.ends_with(['.', '!', '?', ';']) || piece.ends_with('\n') {
            (denied, negated) = (false, false);
        }
        // ("if not, update a.ts")
        let stops = word.ends_with(['.', '!', '?', ';', ':', ',']);
        earlier = std::mem::replace(&mut before, if stops { String::new() } else { plain });
    }
    out
}

/// The text without the commands in it: a file that a command only names (`pytest tests --ignore=tests/a.py`)
/// is no plan for that file. What a command writes stays (`tools/gen.py > docs/api.md`).
fn without_commands(text: &str) -> String {
    let text = text.replace("\\\n", " ");
    let (mut out, mut rest) = (String::with_capacity(text.len()), &text[..]);
    // between backticks stands code: a word, or a block of lines
    while let Some(at) = rest.find('`') {
        let ticks = &rest[at..at + rest[at..].bytes().take_while(|b| *b == b'`').count()];
        let code = &rest[at + ticks.len()..];
        let Some(end) = code.find(ticks) else { break };
        prose(&rest[..at], &mut out);
        out.push_str(ticks);
        for line in code[..end].split_inclusive('\n') {
            if is_command(line) { keep_written(line, &mut out) } else { out.push_str(line) }
        }
        out.push_str(ticks);
        rest = &code[end + ticks.len()..];
    }
    prose(rest, &mut out);
    out
}

/// Whether what stands between backticks is a command: a program with its arguments.
fn is_command(code: &str) -> bool {
    const TOOLS: &[&str] = &["git", "cat", "grep", "rg", "sed", "awk", "ls", "head", "tail", "find", "diff", "wc", "cp", "mv", "rm", "touch", "bash", "sh", "zsh", "docker", "curl", "cmake", "ninja", "java", "ruby", "php", "perl", "eslint", "prettier", "biome", "black", "flake8", "pylint", "pyright", "clang", "gcc"];
    let line = code.trim().trim_start_matches("$ ");
    let words: Vec<String> = line.split_whitespace().map(str::to_string).collect();
    let program = crate::shell::run(&words).first().map(|w| crate::shell::base(w)).unwrap_or("");
    let script = words.first().is_some_and(|w| w.starts_with("./") || w.ends_with(".sh"));
    words.len() > 1 && (runs_code(&words).is_some() || TOOLS.contains(&program) || script || words[1..].iter().any(|w| w.len() > 1 && w.starts_with('-') && !w.starts_with("->")))
}

fn keep_written(command: &str, out: &mut String) {
    for path in crate::shell::writes(command) {
        out.push_str(&path);
        out.push(' ');
    }
    out.push('\n');
}

/// The same for text without backticks. Its words may be English ("make src/a.ts faster"), so a command is
/// what follows the name of a program that is no word, where one can begin: "run pytest tests/a.py".
fn prose(text: &str, out: &mut String) {
    const PROGRAMS: &[&str] = &["pytest", "npm", "npx", "pnpm", "yarn", "cargo", "python", "python3", "tsc", "jest", "vitest", "eslint", "git", "bash", "dotnet", "mypy", "ruff"];
    const BEFORE: &[&str] = &["", "$", ">", "-", "*", "run", "runs", "running", "with", "using", "via", "by", "execute", "&&"];
    for line in text.split_inclusive('\n') {
        let (mut before, mut command) = (String::new(), None::<String>);
        for piece in line.split_inclusive(char::is_whitespace) {
            let word = piece.trim_end();
            // (`--ignore=tests/a.py`)
            let option = word.starts_with('-') && word.contains(['.', '/']);
            if command.is_none() && PROGRAMS.contains(&word) && (BEFORE.contains(&before.as_str()) || before.ends_with(':')) {
                command = Some(String::new());
            }
            match &mut command {
                Some(c) => c.push_str(piece),
                None if option => out.push(' '),
                None => out.push_str(piece),
            }
            if word.ends_with(['.', ',', ';']) {
                command.take().into_iter().for_each(|c| keep_written(&c, out));
            }
            before = word.to_lowercase();
        }
        command.into_iter().for_each(|c| keep_written(&c, out));
    }
}

/// Where a path in a prompt leads.
enum Place {
    /// to a file of the project, by its path there
    Here(String),
    /// out of the project: a brief beside the worktrees, a note in the home folder
    Elsewhere,
}

/// Where the word `tok` of a prompt to an agent in `cwd` leads, on this machine's disk; None: it does not show.
fn leads_to(engine: &Engine, info: &GitInfo, cwd: &str, tok: &str) -> Option<Place> {
    let root = Path::new(&info.root);
    // (`@/home/me/brief.md`, `**../brief.md**`)
    let path = tok.trim_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '/' | '.' | '~' | '_'));
    // (`/home/me/a.ts:12`, `../a.ts#L12`: where in the file is no part of its name)
    let path = path.rfind('/').and_then(|i| Some(&path[..i + path[i..].find([':', '#'])?])).unwrap_or(path);
    let at = match path.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").ok()?).join(rest),
        // (`..` is up from where the agent stands, which may be a folder of the project)
        None => root.join(engine.real(cwd)).join(path),
    };
    if !path.starts_with(['/', '~']) && !path.split('/').any(|p| p == "..") {
        return root.join(tok).is_file().then(|| Place::Here(tok.to_string()));
    }
    // (another worktree of the project holds the same files)
    // (by the `.git` above it: to ask git about each folder that a long prompt names holds the agent up)
    let folder = at.ancestors().skip(1).find(|d| d.is_dir()).and_then(|d| std::fs::canonicalize(d).ok());
    let top = folder.as_ref().and_then(|d| d.ancestors().find(|d| d.join(".git").exists()));
    let ours = top.and_then(|d| engine.git_info(&d.to_string_lossy())).filter(|i| i.repo == info.repo);
    if let Some(i) = ours {
        // (a link in the project that leads out of it goes by its name there)
        let rel = crate::git::rel_path(&i, &at.to_string_lossy(), "").or_else(|| Some(at.strip_prefix(&i.root).ok()?.to_string_lossy().to_string()));
        return rel.filter(|r| at.is_file() && !Path::new(r).starts_with(".git")).map(Place::Here);
    }
    // a file that is there, or one to be made in a folder that is, unless the project has one that
    // could be meant (`/lib/a.ts` for `src/lib/a.ts`) or it is an API's (`/api` may be a folder too)
    let end = format!("/{}", path.trim_start_matches("../").trim_start_matches('/'));
    let to_make = || at.parent().is_some_and(|d| d.parent().is_some() && d.is_dir());
    let meant = || path.starts_with("/api/") || engine.index.read().unwrap().files.keys().any(|r| r.ends_with(&end) && r.starts_with(&format!("file:{}/", info.repo)));
    (at.is_file() || to_make() && !meant()).then_some(Place::Elsewhere)
}

/// The files of the project, and the API paths, that a prompt names and does not say to leave alone:
/// taken for what the agent will change. That it says "read" before one tells nothing ("read a.ts and
/// fix it"); a file outside the project is none of the project's work, and one in a command is there to
/// be run or left out.
pub fn mentioned_resources(engine: &Engine, info: &GitInfo, cwd: &str, text: &str) -> Vec<String> {
    let text = &without_the_forbidden(&without_commands(text));
    let mut out = Vec::new();
    // the text without the files that are found by a longer path, and whether to look there for bare names
    let (mut rest, mut bare) = (String::new(), true);
    for word in text.split_inclusive(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | ',' | '(' | ')')) {
        let tok = word.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | ',' | '(' | ')')).trim_end_matches(['.', ':', ';']);
        let named = tok.len() >= 4 && (tok.contains('.') || tok.contains('/'));
        match Some(tok).filter(|_| named && !engine.remote).and_then(|t| leads_to(engine, info, cwd, t)) {
            Some(Place::Elsewhere) => {
                rest.push(' ');
                continue;
            }
            Some(Place::Here(rel)) => {
                out.push(crate::index::file_res(&info.repo, &rel));
                // (one in a dress, `@/home/me/shop/a.ts` or `/home/me/shop/a.ts:12`, says nothing of the others)
                if !Path::new(&info.root).join(tok).is_file() {
                    rest.push(' ');
                    continue;
                }
                bare = false;
            }
            None if named && tok.starts_with("/api/") => {
                out.push(crate::index::api_res(tok));
                bare = false;
            }
            None => {}
        }
        rest.push_str(word);
    }
    // match bare file names against the index (e.g. "update LoginForm.tsx")
    if bare {
        let idx = engine.index.read().unwrap();
        for tok in rest.split(|c: char| !(c.is_alphanumeric() || c == '.' || c == '_' || c == '-')) {
            if tok.len() < 5 || !tok.contains('.') {
                continue;
            }
            for res in idx.files.keys() {
                if res.ends_with(&format!("/{tok}")) && res.starts_with(&format!("file:{}/", info.repo)) {
                    out.push(res.clone());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out.truncate(10);
    out
}

pub fn plan_items(input: &Value) -> Option<Vec<PlanItem>> {
    // Claude TodoWrite: {todos:[{content,status,activeForm}]}; Codex update_plan: {plan:[{step,status}]}
    let arr = input.get("todos").or_else(|| input.get("plan")).and_then(|v| v.as_array())?;
    Some(
        arr.iter()
            .map(|t| PlanItem { text: clip(&crate::secrets::redact(t.get("content").or_else(|| t.get("step")).and_then(|v| v.as_str()).unwrap_or("")), 140), status: text(t, "status").to_string(), ..Default::default() })
            .filter(|p| !p.text.is_empty())
            .collect(),
    )
}

/// Claude Code's own task list, one step a call: TaskCreate `{subject}` answers `{task: {id}}`,
/// TaskUpdate gives `{taskId, status}`. The steps make up the session's plan (its subagents share
/// the list).
pub fn plan_step(engine: &Engine, agent: &str, tool: &str, input: &Value, resp: &Value) {
    // several come at once: each builds on the one before, also on an edge, whose replica lags
    static ONE: crate::sync::Mutex<()> = crate::sync::Mutex::new(());
    let _one = ONE.lock().unwrap();
    let known = engine.live.lock().unwrap().plans.get(agent).cloned();
    let mut plan = known.unwrap_or_else(|| engine.read(|s| s.agents.get(agent).and_then(|a| a.intention.as_ref()).map(|i| i.plan.clone()).unwrap_or_default()));
    let keep = |plan: Vec<PlanItem>| {
        engine.live.lock().unwrap().plans.insert(agent.to_string(), plan.clone());
        let _ = engine.commit(agent, None, vec![Body::Intention { agent: agent.to_string(), text: String::new(), resources: vec![], source: "plan".into(), plan }]);
    };
    let subject = clip(&crate::secrets::redact(text(input, "subject")), 140);
    if tool == "TaskCreate" {
        let id = text(&resp["task"], "id").to_string();
        if subject.is_empty() || (!id.is_empty() && plan.iter().any(|p| p.id == id)) {
            return;
        }
        // a new list begins when the last one is done
        if plan.iter().all(|p| p.status == "completed") {
            plan.clear();
        }
        plan.push(PlanItem { text: subject, status: "pending".into(), id });
    } else {
        let Some(i) = plan.iter().position(|p| !p.id.is_empty() && p.id == text(input, "taskId")) else { return };
        match text(input, "status") {
            "" => {}
            "deleted" => {
                plan.remove(i);
                return keep(plan);
            }
            to => plan[i].status = to.to_string(),
        }
        if let Some(p) = plan.get_mut(i).filter(|_| !subject.is_empty()) {
            p.text = subject;
        }
    }
    keep(plan);
}

#[cfg(test)]
mod tests {
    use super::without_the_forbidden as left;

    #[test]
    fn a_file_a_prompt_says_to_leave_alone_is_not_planned() {
        assert_eq!(left("Fix src/a.ts. Do not edit `CHANGELOG.md` unless the task asks for it. Then see src/b.ts."), "Fix src/a.ts. Do not edit unless the task asks for it. Then see src/b.ts.");
        assert_eq!(left("Don't change or touch a.ts, update b.ts"), "Don't change or touch update b.ts");
        assert_eq!(left("never modify db/0001.sql\nedit db/0002.sql"), "never modify edit db/0002.sql");
        for said in ["Update CHANGELOG.md, not the README.", "Do not stop: change src/a.ts and src/b.ts", "Why does it not work in src/a.ts?"] {
            assert_eq!(left(said), said);
        }
    }

    /// The files a prompt in worktree `a` plans, by their paths there; `{top}`: the folder of the worktrees.
    fn planned(f: &crate::e2e_test::Fixture, said: &str) -> Vec<String> {
        planned_in(f, &f.a, said)
    }

    fn planned_in(f: &crate::e2e_test::Fixture, cwd: &str, said: &str) -> Vec<String> {
        let top = std::path::Path::new(&f.a).parent().unwrap().to_string_lossy().to_string();
        crate::scan::TestScanner::new().scan(&f.engine, &f.a);
        let info = f.engine.git_info(&f.a).unwrap();
        let of = format!("file:{}/", info.repo);
        super::mentioned_resources(&f.engine, &info, cwd, &said.replace("{top}", &top)).into_iter().map(|r| r.strip_prefix(&of).map(String::from).unwrap_or(r)).collect()
    }

    #[test]
    fn a_file_outside_the_project_is_not_planned() {
        let f = crate::e2e_test::fixture("goal-outside");
        let top = std::path::Path::new(&f.a).parent().unwrap();
        // (one is called like a file of the project)
        for name in ["BRIEF.md", "main.tsx"] {
            std::fs::write(top.join(name), "x").unwrap();
        }
        for said in ["Read {top}/BRIEF.md. Your part is `safe`.", "Do what `../BRIEF.md` says", "Fix what @{top}/main.tsx shows", "Write the report to {top}/data/auth.md"] {
            assert_eq!(planned(&f, said), Vec::<String>::new(), "{said}");
        }
        assert_eq!(planned(&f, "Read {top}/main.tsx, then fix server/auth.ts"), ["server/auth.ts"]);
        assert_eq!(planned(&f, "Read {top}/main.tsx, then fix auth.ts"), ["server/auth.ts"]);
    }

    #[test]
    fn a_file_of_the_project_is_planned_however_it_is_named() {
        let f = crate::e2e_test::fixture("goal-inside");
        for said in ["fix server/auth.ts", "fix {top}/a/server/auth.ts", "fix {top}/u/server/auth.ts", "fix ../a/server/auth.ts", "fix /server/auth.ts", "fix auth.ts", "fix /nowhere/auth.ts"] {
            assert_eq!(planned(&f, said), ["server/auth.ts"], "{said}");
        }
        for said in ["read server/auth.ts and fix it", "see server/auth.ts: the total is wrong", "According to server/auth.ts a password is optional: it is not"] {
            assert_eq!(planned(&f, said), ["server/auth.ts"], "{said}");
        }
        assert_eq!(planned(&f, "change what /api/auth/login answers"), ["api:/api/auth/login"]);
        // (there is such a folder beside the project, as there is a `/lib` on most machines)
        std::fs::create_dir(std::path::Path::new(&f.a).parent().unwrap().join("server")).unwrap();
        for said in ["fix ../server/auth.ts:12", "fix `../server/auth.ts#L12-L20`", "fix {top}/a/server/auth.ts:12:5"] {
            assert_eq!(planned(&f, said), ["server/auth.ts"], "{said}");
        }
        for said in ["see @{top}/a/server/auth.ts and fix main.tsx", "It fails at {top}/a/server/auth.ts:12, fix main.tsx"] {
            assert_eq!(planned(&f, said), ["server/auth.ts", "web/src/main.tsx"], "{said}");
        }
        // (seen from the top of the project, this one is outside)
        std::fs::write(std::path::Path::new(&f.a).join("../auth.ts"), "").unwrap();
        assert_eq!(planned_in(&f, &format!("{}/server/db", f.a), "fix `@../auth.ts`"), ["server/auth.ts"]);
        assert_eq!(planned(&f, "look into {top}/shop/.git/config and {top}/a/.git"), Vec::<String>::new());
    }

    /// The check a prompt gives names files that nobody is going to change.
    #[test]
    fn a_file_that_only_a_command_names_is_not_planned() {
        let f = crate::e2e_test::fixture("goal-command");
        for said in [
            "The check: `python -m pytest -q server --ignore=server/auth.ts --deselect server/auth.ts::T::test_y` (what is left out needs packages that are not installed).",
            "Check with `npx vitest run server/auth.ts`.",
            "```sh\nnpm test -- server/auth.ts \\\n  web/src/main.tsx\n```",
            "When done, run pytest server/auth.ts --cov=web/src/main.tsx",
            "$ npx tsc -p web server/auth.ts",
            "Look at `git log -p server/auth.ts` first",
            "It is run with `./tools/check.sh server/auth.ts`",
            "leave out --ignore=server/auth.ts",
        ] {
            assert_eq!(planned(&f, said), Vec::<String>::new(), "{said}");
        }
        for said in [
            "Fix `server/auth.ts`, then run `npx vitest run web/src/main.tsx`",
            "Run pytest web/src/main.tsx, then fix server/auth.ts",
            "Make server/auth.ts faster and check it with `npm test`",
            "go to server/auth.ts and repair it",
            "`npm test server/auth.ts` fails: fix server/auth.ts",
            "Write it anew: `node web/src/main.tsx > server/auth.ts`",
            "see `fn login in server/auth.ts`",
            "`fix server/auth.ts",
            "```\nserver/auth.ts\n```\nis wrong",
        ] {
            assert_eq!(planned(&f, said), ["server/auth.ts"], "{said}");
        }
    }

    /// Git is asked about a project, not about each folder: a prompt may hold a list of a thousand.
    #[test]
    fn a_prompt_that_names_many_folders_costs_no_call_of_git_for_each() {
        let f = crate::e2e_test::fixture("goal-many");
        let mut said = String::new();
        for i in 0..20 {
            for at in ["{top}/a/many", "{top}/beside"] {
                std::fs::create_dir_all(at.replace("{top}", &f._tmp.to_string_lossy()) + &format!("/{i}")).unwrap();
                said += &format!("{at}/{i}/x.ts\n");
            }
        }
        planned(&f, &said);
        let asked = f.engine.git_cache.lock().unwrap().keys().filter(|d| d.contains("many/") || d.contains("beside")).count();
        assert_eq!(asked, 0);
    }

    #[test]
    fn a_file_that_is_to_be_changed_stays_planned_beside_one_that_is_not() {
        for (said, want) in [
            ("Do not edit `CHANGELOG.md`, just add the option to src/args.rs", "Do not edit just add the option to src/args.rs"),
            ("Don't touch src/a.ts and update src/b.ts", "Don't touch and update src/b.ts"),
            ("Without touching src/gen.ts, fix src/a.ts", "Without touching fix src/a.ts"),
            ("Do not edit src/a.ts or change any files in db/, fix src/b.ts", "Do not edit or change any files in fix src/b.ts"),
        ] {
            assert_eq!(left(said), want);
        }
        for said in [
            "Without changing the public API, clean up src/store.rs",
            "Do not change its behaviour but split src/store.rs",
            "Do not edit anything except src/a.ts",
            "Do not modify any files outside src/billing/",
            "Never change the format without updating docs/format.md",
            "The release script does not update CHANGELOG.md",
            "See whether it is there. If not, update src/a.ts",
        ] {
            assert_eq!(left(said), said);
        }
    }
}
