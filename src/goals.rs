//! What a session is after: the goal its human gave it, taken from the prompt, and its plan, taken
//! from its own task list.

use crate::engine::Engine;
use crate::git::GitInfo;
use crate::hooks::text;
use crate::model::*;
use crate::reactor::clip;
use serde_json::Value;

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

pub fn mentioned_resources(engine: &Engine, info: &GitInfo, text: &str) -> Vec<String> {
    let text = &without_the_forbidden(text);
    let mut out = Vec::new();
    for tok in text.split(|c: char| c.is_whitespace() || c == '`' || c == '"' || c == '\'' || c == ',' || c == '(' || c == ')') {
        let tok = tok.trim_end_matches(['.', ':', ';']);
        if tok.len() < 4 || !tok.contains('.') && !tok.contains('/') {
            continue;
        }
        if !engine.remote && std::path::Path::new(&info.root).join(tok).is_file() {
            out.push(crate::index::file_res(&info.repo, tok));
        } else if tok.starts_with("/api/") {
            out.push(crate::index::api_res(tok));
        }
    }
    // match bare file names against the index (e.g. "update LoginForm.tsx")
    if out.is_empty() {
        let idx = engine.index.read().unwrap();
        for tok in text.split(|c: char| !(c.is_alphanumeric() || c == '.' || c == '_' || c == '-')) {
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
