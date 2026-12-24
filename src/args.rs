//! What a model meant by a tool call. Agents often call State's tools without having seen their
//! schemas (Claude Code loads them on demand), so they guess: `message` for `text`, `file` for
//! `resources`, action `release` for a task. A guess with one meaning gets through under the right
//! name; anything else is named in the answer, never dropped in silence, and a call that cannot
//! run is answered with one that can.

use serde_json::{json, Map, Value};

/// A call as State will run it.
pub struct Call {
    pub tool: String,
    pub args: Value,
    /// what the agent sent and the tool does not take
    pub unused: Vec<String>,
    /// `format: "json"`: the daemon's reply as it is, for scripts
    pub json: bool,
}

/// (tool, the parameter, the names agents guess for it), the likeliest first.
const GUESSES: &[(&str, &str, &[&str])] = &[
    ("state_sync", "since", &["version", "since_version"]),
    ("state_sync", "wait_s", &["wait", "timeout_s", "timeout", "seconds"]),
    ("state_sync", "resources", FILES),
    ("state_digest", "agent", &["id", "name", "who"]),
    ("state_digest", "period", &["since", "when", "range"]),
    ("state_tell", "text", &["message", "msg", "body", "content", "question", "note"]),
    ("state_tell", "to", &["recipient", "recipients", "receiver", "target", "agent", "agents", "agent_id", "id", "name"]),
    ("state_intend", "text", &["intent", "task", "goal", "intention", "message", "description", "summary", "detail", "what", "plan", "title", "note"]),
    ("state_intend", "resources", FILES),
    ("state_claim", "resources", FILES),
    ("state_claim", "reason", &["why", "detail", "description", "note", "message", "text", "intent", "purpose"]),
    ("state_release", "ids", &["id", "claims", "claim_ids", "claim_id", "claim"]),
    ("state_release", "resources", FILES),
    ("state_release", "reason", &["why", "note", "message", "text"]),
    ("state_task", "id", &["task_id", "task", "ids"]),
    ("state_task", "title", &["name", "subject", "text"]),
    ("state_task", "detail", &["details", "description", "body"]),
    ("state_task", "deps", &["depends_on", "dependencies", "after", "blocked_by"]),
    ("state_task", "resources", FILES),
    ("state_task", "assignee", &["assign_to", "assigned_to", "owner", "agent", "to"]),
    ("state_task", "note", &["notes", "reason", "message", "summary", "comment", "result", "why", "text", "description", "body", "details"]),
    ("state_decide", "title", &["decision", "summary", "name"]),
    ("state_decide", "rationale", &["reason", "why", "because", "detail", "details", "text", "description", "body", "context", "decision", "summary"]),
    ("state_decide", "scope", FILES),
    ("state_remember", "body", &["text", "content", "note", "fact", "detail", "details", "description"]),
    ("state_remember", "title", &["summary", "name"]),
    ("state_remember", "anchors", FILES),
    ("state_remember", "keywords", &["tags"]),
    ("state_recall", "query", &["q", "text", "question", "search", "keywords", "topic", "id"]),
    ("state_deps", "resource", FILE),
    ("state_link", "from", &["dependent", "source"]),
    ("state_link", "to", &["dependency", "target", "depends_on", "on"]),
    ("state_resolve", "id", &["ids", "conflict", "conflict_id", "note_id", "decision_id"]),
    ("state_resolve", "note", &["reason", "resolution", "message", "text", "summary", "how", "why"]),
    ("state_search", "query", &["q", "text", "words"]),
    ("state_branch", "branch", &["name", "id"]),
    ("state_agent", "id", &["agent", "name", "agent_id"]),
    ("state_file", "resource", FILE),
    ("state_watch", "since", &["version"]),
    ("state_pause", "id", &["agent", "name", "agent_id"]),
    ("state_pause", "reason", &["why", "text", "message", "note"]),
    ("state_resume", "id", &["agent", "name", "agent_id"]),
    ("state_resume", "reason", &["why", "text", "message", "note"]),
    ("state_wake", "id", &["agent", "name", "agent_id", "to"]),
    ("state_wake", "text", &["message", "reason", "prompt"]),
    ("state_freeze", "resources", FILES),
    ("state_freeze", "reason", &["why", "text", "message", "note"]),
];
const FILES: &[&str] = &["files", "paths", "resource", "file", "path", "file_path", "target", "targets"];
const FILE: &[&str] = &["file", "path", "file_path", "resources", "files", "target", "id"];

/// Parameters the server takes without listing them: rarely needed, so not worth every agent's
/// context.
const UNLISTED: &[(&str, &[&str])] = &[("state_recall", &["limit", "all"]), ("state_remember", &["importance", "note_kind"]), ("state_task", &["idem"])];

/// A call that works, for each tool that needs something.
const EXAMPLES: &[(&str, &str)] = &[
    ("state_tell", r#"{"to":"codex","text":"money() now takes a currency"}"#),
    ("state_intend", r#"{"text":"Add retries to payments","resources":["src/pay.ts"]}"#),
    ("state_claim", r#"{"resources":["migrations/0007_users.sql"],"reason":"users table"}"#),
    ("state_task", r#"{"action":"update","id":"t4","status":"done","note":"tests pass"}"#),
    ("state_decide", r#"{"title":"Amounts are integer cents","rationale":"floats lose money","scope":["src/pay.ts"]}"#),
    ("state_remember", r#"{"title":"Login tokens live an hour","body":"The refresh job runs every 50 minutes.","anchors":["src/auth.ts"]}"#),
    ("state_recall", r#"{"query":"login tokens"}"#),
    ("state_deps", r#"{"resource":"src/pay.ts"}"#),
    ("state_link", r#"{"from":"docs/api.md","to":"src/api.ts"}"#),
    ("state_resolve", r#"{"id":"x12","note":"callers updated"}"#),
    ("state_agent", r#"{"id":"codex"}"#),
    ("state_file", r#"{"resource":"src/pay.ts"}"#),
    ("state_watch", r#"{"since":1200}"#),
    ("state_pause", r#"{"id":"codex","reason":"wrong branch"}"#),
    ("state_resume", r#"{"id":"codex"}"#),
    ("state_wake", r#"{"id":"codex","text":"Commit what you have and report."}"#),
    ("state_freeze", r#"{"resources":["migrations/*"],"reason":"release"}"#),
];

/// What the caller meant, or how to say it. `offered` is the tools this caller has, `all` every
/// tool there is.
pub fn read(offered: &Value, all: &Value, name: &str, args: &Value) -> Result<Call, String> {
    if find(offered, name).is_none() {
        return Err(if find(all, name).is_some() {
            format!("{name} is a tool of the human's assistant (`state mcp operator`), not of a working agent. To reach the human: state_tell to=\"human\".")
        } else {
            let names: Vec<&str> = offered.as_array().into_iter().flatten().filter_map(|t| t["name"].as_str()).collect();
            format!("there is no tool {name}. The tools are: {}.", names.join(", "))
        });
    }
    let mut o: Map<String, Value> = args.as_object().cloned().unwrap_or_default();
    // some models fill in every parameter there is: what is empty was not given. (An empty list in a
    // call without other blanks is meant: it clears.)
    let blanks = o.values().any(|v| v == "");
    o.retain(|_, v| !(v.is_null() || v == "" || blanks && v.as_array().is_some_and(|a| a.is_empty())));
    let json = o.get("format").and_then(|f| f.as_str()) == Some("json");
    o.remove("format");
    let tool = redirect(name, &mut o);
    guess(&tool, &mut o);
    if tool == "state_task" {
        task(&mut o)?;
    }
    // a problem can only be closed: whatever `status` says about it, that is what is meant
    if tool == "state_resolve" && o.get("id").and_then(|i| i.as_str().or_else(|| i[0].as_str())).is_some_and(|i| i.starts_with('x')) {
        o.remove("status");
    }
    if let (false, Some(title)) = (o.contains_key("title"), first_sentence(&tool, &o)) {
        o.insert("title".into(), json!(title));
    }

    let schema = find(offered, &tool).map(|t| &t["inputSchema"]).unwrap_or(&Value::Null);
    let unlisted = UNLISTED.iter().find(|(t, _)| *t == tool).map(|x| x.1).unwrap_or(&[]);
    let mut unused = Vec::new();
    let mut out = Map::new();
    for (k, v) in o {
        if let Some(p) = schema["properties"].get(&k) {
            let v = fit(&tool, &k, p, v)?;
            out.insert(k, v);
        } else if unlisted.contains(&k.as_str()) {
            out.insert(k, v);
        } else {
            unused.push(k);
        }
    }
    let empty = |k: &str| match out.get(k) {
        None => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        Some(_) => false,
    };
    let missing: Vec<&str> = schema["required"].as_array().into_iter().flatten().filter_map(|k| k.as_str()).filter(|k| empty(k)).collect();
    if !missing.is_empty() {
        let got = if unused.is_empty() { String::new() } else { format!(" (it does not take {})", unused.join(", ")) };
        return Err(format!("{tool} needs {}{got}. {}", missing.join(" and "), example(&tool)));
    }
    // without a name it releases all: a name under a word it does not know must not mean that
    if tool == "state_release" && !unused.is_empty() && empty("ids") && empty("resources") {
        return Err(format!("state_release does not take {}, and without ids or resources it would release all you hold: nothing was released. For example: state_release {{\"resources\":[\"package-lock.json\"]}}", crate::words::line(&unused.join(", "), 200)));
    }
    Ok(Call { tool, args: Value::Object(out), unused, json })
}

fn find<'a>(tools: &'a Value, name: &str) -> Option<&'a Value> {
    tools.as_array().into_iter().flatten().find(|t| t["name"] == name)
}

/// The title of a note or a decision that came without one.
fn first_sentence(tool: &str, o: &Map<String, Value>) -> Option<String> {
    let text = match tool {
        "state_remember" => o.get("body"),
        "state_decide" => o.get("rationale"),
        _ => None,
    }?;
    let text = text.as_str()?;
    let first = text.split(". ").next().unwrap_or(text).lines().next().unwrap_or(text).trim().trim_end_matches('.');
    Some(crate::reactor::clip(first, 100))
}

fn example(tool: &str) -> String {
    EXAMPLES.iter().find(|(t, _)| *t == tool).map(|(_, e)| format!("For example: {tool} {e}")).unwrap_or_default()
}

fn guess(tool: &str, o: &mut Map<String, Value>) {
    // words about a task that exists are a note on it: they must not replace what the task says
    let exists = tool == "state_task" && ["id", "task_id", "task", "ids"].iter().any(|k| o.contains_key(*k));
    for (_, to, from) in GUESSES.iter().filter(|(t, to, _)| *t == tool && !(exists && ["title", "detail"].contains(to))) {
        if !o.contains_key(*to) {
            if let Some(v) = from.iter().find_map(|k| o.remove(*k)) {
                o.insert(to.to_string(), v);
            }
        }
    }
}

/// "t4": how a task's id looks (`te1` too: the number is in base 36).
fn task_id(v: Option<&Value>) -> Option<String> {
    let v = v?;
    let id = v.as_str().or_else(|| v.as_array().filter(|a| a.len() == 1).and_then(|a| a[0].as_str()))?.trim();
    (id.len() > 1 && id.len() < 9 && id.starts_with('t') && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())).then(|| id.to_string())
}

/// The tool the call is for, when it names another one's work: a claim or a release of a task, a
/// release sent to `state_claim`, a report of what the caller itself did.
fn redirect(name: &str, o: &mut Map<String, Value>) -> String {
    let action = o.get("action").and_then(|a| a.as_str()).unwrap_or("").to_lowercase();
    match name {
        "state_claim" | "state_release" => {
            let releases = name == "state_release" || ["release", "free", "unlock", "unclaim"].contains(&action.as_str());
            let files = FILES.iter().chain(&["resources"]).any(|k| o.contains_key(*k));
            let task = ["id", "ids", "task", "task_id"].iter().find_map(|k| task_id(o.get(*k))).filter(|_| !files);
            o.remove("action");
            if let Some(id) = task {
                o.retain(|k, _| !["id", "ids", "task", "task_id"].contains(&k.as_str()));
                o.insert("id".into(), json!(id));
                o.insert("action".into(), json!(if releases { "release" } else { "claim" }));
                return "state_task".into();
            }
            if releases { "state_release" } else { "state_claim" }.into()
        }
        // a worker that "reports" what it did is saying what it is doing: it is recorded as that,
        // instead of being answered with the whole project's state
        "state_report" if ["text", "message", "summary", "report"].iter().any(|k| o.get(*k).is_some_and(|v| v.is_string())) => {
            if let Some(v) = o.remove("report") {
                o.entry("text").or_insert(v);
            }
            "state_intend".into()
        }
        _ => name.into(),
    }
}

/// `state_task`'s action as one of the five there are; finishing a task or giving it back is an
/// update.
fn task(o: &mut Map<String, Value>) -> Result<(), String> {
    if let Some(s) = o.get("status").and_then(|s| s.as_str()).map(|s| s.trim().to_lowercase()) {
        let s = match s.as_str() {
            "in_progress" | "in progress" | "doing" | "started" | "taken" => "claimed",
            "completed" | "complete" | "finished" | "closed" => "done",
            "todo" | "pending" | "released" | "abandoned" => "open",
            "canceled" => "cancelled",
            other => other,
        };
        o.insert("status".into(), json!(s));
    }
    let has = |k: &str| o.contains_key(k);
    let given = o.get("action").and_then(|a| a.as_str()).unwrap_or("").trim().to_lowercase();
    let (action, status) = match given.as_str() {
        "create" | "add" | "new" => ("create", None),
        "claim" | "take" | "start" => ("claim", None),
        "get" | "show" | "read" | "view" if has("id") => ("get", None),
        "list" | "show" | "get" => ("list", None),
        "release" | "abandon" | "unclaim" | "drop" | "return" | "give_back" | "reopen" | "open" => ("update", Some("open")),
        "done" | "complete" | "finish" | "close" => ("update", Some("done")),
        "cancel" | "delete" => ("update", Some("cancelled")),
        "update" | "edit" | "note" | "comment" | "assign" => ("update", None),
        "" if has("id") && (has("status") || has("note") || has("assignee")) => ("update", None),
        "" if has("title") && !has("id") => ("create", None),
        "" if !has("id") => ("list", None),
        _ => {
            let what = if given.is_empty() { "state_task needs an action".to_string() } else { format!("state_task has no action {}", crate::words::quote_to(&given, 40)) };
            return Err(format!("{what}: create | claim | update | list | get. To finish a task: action=update id=t4 status=done; to give one back: action=update id=t4 status=open."));
        }
    };
    let (needs, example) = match action {
        "create" => ("title", r#"{"action":"create","title":"Add retries to payments","resources":["src/pay.ts"]}"#),
        "claim" => ("id", r#"{"action":"claim","id":"t4"}"#),
        "update" => ("id", r#"{"action":"update","id":"t4","status":"done"}"#),
        _ => ("action", ""),
    };
    o.insert("action".into(), json!(action));
    if !o.contains_key(needs) {
        return Err(format!("state_task action={action} needs {needs}. For example: state_task {example}"));
    }
    if let (Some(s), false) = (status, o.contains_key("status")) {
        o.insert("status".into(), json!(s));
    }
    Ok(())
}

/// The value in the type the schema asks for: a list sent as a string, a number in quotes.
fn fit(tool: &str, k: &str, p: &Value, v: Value) -> Result<Value, String> {
    let words = |v: &Value| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
    let v = match (p["type"].as_str().unwrap_or(""), v) {
        ("array", Value::String(s)) => match serde_json::from_str::<Value>(&s) {
            Ok(Value::Array(a)) => json!(a.iter().map(words).collect::<Vec<_>>()),
            _ => json!(s.split([',', '\n']).map(str::trim).filter(|x| !x.is_empty()).collect::<Vec<_>>()),
        },
        ("array", Value::Array(a)) => json!(a.iter().map(words).collect::<Vec<_>>()),
        ("string", Value::Array(a)) => json!(a.iter().map(words).collect::<Vec<_>>().join(", ")),
        ("string", v) if !v.is_string() => json!(words(&v)),
        ("integer", v) => {
            let n = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()));
            json!(n.ok_or_else(|| format!("{tool}: {k} is a whole number, not {v}"))?)
        }
        ("boolean", v) => match v.as_bool().or_else(|| v.as_str().and_then(|s| s.trim().to_lowercase().parse().ok())) {
            Some(b) => json!(b),
            None => return Err(format!("{tool}: {k} is true or false, not {v}")),
        },
        (_, v) => v,
    };
    if let Some(options) = p["enum"].as_array() {
        let given = v.as_str().unwrap_or("").trim().to_lowercase();
        let given = if given == "day" { "today" } else { &given };
        if !options.iter().any(|o| o == given) {
            return Err(format!("{tool}: {k} is one of {}, not {v}", options.iter().filter_map(|o| o.as_str()).collect::<Vec<_>>().join(" | ")));
        }
        return Ok(json!(given));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, args: Value) -> Result<Call, String> {
        let (offered, all) = (crate::mcp::offered(false), crate::mcp::offered(true));
        read(&offered, &all, name, &args)
    }
    fn ok(name: &str, args: Value) -> (String, Value) {
        let c = call(name, args).unwrap_or_else(|e| panic!("{e}"));
        assert!(c.unused.is_empty(), "{:?}", c.unused);
        (c.tool, c.args)
    }
    fn err(name: &str, args: Value) -> String {
        call(name, args).err().expect("an error")
    }

    #[test]
    fn guessed_parameter_names_get_through() {
        assert_eq!(ok("state_tell", json!({"to": "r4", "message": "release m20 please"})).1, json!({"to": "r4", "text": "release m20 please"}));
        assert_eq!(ok("state_claim", json!({"file": "src/m21.ts", "intent": "rename f"})).1, json!({"resources": ["src/m21.ts"], "reason": "rename f"}));
        assert_eq!(ok("state_claim", json!({"action": "claim", "files": "[\"a.lock\"]", "detail": "bump"})).1, json!({"resources": ["a.lock"], "reason": "bump"}));
        assert_eq!(ok("state_claim", json!({"paths": "a.lock, b.lock", "wait_s": "60"})).1, json!({"resources": ["a.lock", "b.lock"], "wait_s": 60}));
        assert_eq!(ok("state_release", json!({"claims": "[\"c1xf\"]"})).1["ids"], json!(["c1xf"]));
        assert_eq!(ok("state_claim", json!({"action": "release", "id": "c1o"})), ("state_release".into(), json!({"ids": ["c1o"]})));
        assert_eq!(ok("state_intend", json!({"what": "rename f10", "file": "src/m10.ts"})).1, json!({"text": "rename f10", "resources": ["src/m10.ts"]}));
        assert_eq!(ok("state_intend", json!({"target": "src/m10.ts", "note": "rename f10"})).1, json!({"text": "rename f10", "resources": ["src/m10.ts"]}));
        assert_eq!(ok("state_recall", json!({"q": "tokens", "limit": 3})).1, json!({"query": "tokens", "limit": 3}));
        assert_eq!(ok("state_deps", json!({"file": "src/a.ts"})).1, json!({"resource": "src/a.ts"}));
        assert_eq!(ok("state_resolve", json!({"id": "x1", "status": "resolved", "reason": "done"})).1, json!({"id": "x1", "note": "done"}));
        assert_eq!(ok("state_resolve", json!({"ids": ["x1", "x2"], "status": "resolved"})).1, json!({"id": "x1, x2"}));
        // a message for one must not go to all because its recipient has another name
        assert_eq!(ok("state_tell", json!({"recipients": ["r4"], "text": "yours"})).1, json!({"to": "r4", "text": "yours"}));
    }

    #[test]
    fn what_is_empty_was_not_given() {
        assert_eq!(ok("state_digest", json!({"period": "", "agent": "codex"})).1, json!({"agent": "codex"}));
        assert_eq!(ok("state_tell", json!({"to": "r4", "text": "", "message": "hi"})).1, json!({"to": "r4", "text": "hi"}));
        let filled = |action: &str, id: &str, title: &str| json!({"action": action, "id": id, "title": title, "detail": "", "deps": [], "resources": [], "assignee": "", "status": "", "note": ""});
        assert_eq!(ok("state_task", filled("create", "", "Add retries")).1, json!({"action": "create", "title": "Add retries"}));
        assert_eq!(ok("state_task", filled("release", "t4", "")).1, json!({"action": "update", "id": "t4", "status": "open"}));
        assert_eq!(ok("state_task", json!({"action": "update", "id": "t4", "deps": []})).1["deps"], json!([]), "this clears them");
    }

    #[test]
    fn notes_and_decisions_keep_their_text() {
        assert_eq!(ok("state_remember", json!({"text": "f10 is now computeTen. Importers updated.", "files": ["src/m10.ts"]})).1, json!({"title": "f10 is now computeTen", "body": "f10 is now computeTen. Importers updated.", "anchors": ["src/m10.ts"]}));
        assert_eq!(ok("state_decide", json!({"decision": "Use cents", "text": "floats lose money"})).1, json!({"title": "Use cents", "rationale": "floats lose money"}));
        assert_eq!(ok("state_decide", json!({"title": "Timestamps", "decision": "ISO 8601 on every record"})).1, json!({"title": "Timestamps", "rationale": "ISO 8601 on every record"}));
        assert_eq!(ok("state_decide", json!({"text": "Errors are problem+json. Clients parse one shape."})).1["title"], "Errors are problem+json");
        let e = err("state_decide", json!({"title": "Timestamps"}));
        assert!(e.contains("needs rationale") && e.contains("For example: state_decide {"), "{e}");
    }

    #[test]
    fn a_worker_that_reports_says_what_it_does() {
        assert_eq!(ok("state_report", json!({"message": "t3 done"})), ("state_intend".into(), json!({"text": "t3 done"})));
        assert_eq!(ok("state_report", json!({})).0, "state_report");
    }

    #[test]
    fn a_task_can_be_taken_finished_and_given_back_in_the_words_agents_use() {
        let back = json!({"action": "update", "id": "t4", "status": "open", "note": "out of time"});
        assert_eq!(ok("state_task", json!({"action": "release", "id": "t4", "reason": "out of time"})).1, back);
        assert_eq!(ok("state_release", json!({"ids": ["t4"], "reason": "out of time"})), ("state_task".into(), back));
        assert_eq!(ok("state_claim", json!({"task": "te1"})), ("state_task".into(), json!({"action": "claim", "id": "te1"})));
        assert_eq!(ok("state_task", json!({"action": "complete", "task_id": "t4"})).1, json!({"action": "update", "id": "t4", "status": "done"}));
        assert_eq!(ok("state_task", json!({"id": "t4", "status": "completed"})).1, json!({"action": "update", "id": "t4", "status": "done"}));
        // what is said about a task leaves its title and text alone
        assert_eq!(ok("state_task", json!({"action": "update", "id": "t4", "text": "lexer done"})).1, json!({"action": "update", "id": "t4", "note": "lexer done"}));
        assert_eq!(ok("state_task", json!({"action": "done", "id": "t4", "description": "tests pass"})).1, json!({"action": "update", "id": "t4", "status": "done", "note": "tests pass"}));
        assert_eq!(ok("state_task", json!({"action": "create", "text": "Add retries", "description": "to payments"})).1, json!({"action": "create", "title": "Add retries", "detail": "to payments"}));
        assert_eq!(ok("state_task", json!({"title": "Add retries"})).1, json!({"action": "create", "title": "Add retries"}));
        assert_eq!(ok("state_task", json!({})).1, json!({"action": "list"}));
        for (args, says) in [
            (json!({"action": "assess", "id": "t4"}), "create | claim | update | list"),
            (json!({"action": "claim"}), "needs id"),
            (json!({"action": "create", "detail": "d"}), "needs title"),
            (json!({"id": "t4"}), "needs an action"),
            (json!({"action": "update", "id": "t4", "status": "blue"}), "open | claimed | done"),
        ] {
            let e = err("state_task", args);
            assert!(e.contains(says), "{e}");
        }
    }

    #[test]
    fn what_a_tool_does_not_take_is_named_and_never_reaches_the_daemon() {
        let c = call("state_tell", json!({"to": "codex", "text": "x", "agent": "claude-1", "by": "human", "kind": "human", "cwd": "/x"})).unwrap();
        assert_eq!(c.args, json!({"to": "codex", "text": "x"}));
        assert_eq!(c.unused, ["agent", "by", "cwd", "kind"]);
        let e = err("state_claim", json!({"colour": "red"}));
        assert!(e.contains("needs resources (it does not take colour)") && e.contains("For example: state_claim"), "{e}");
        let e = err("state_claim", json!({"resources": ["a.lock"], "mode": "write"}));
        assert!(e.contains("exclusive | shared"), "{e}");
        assert!(err("state_claim", json!({"resources": ["a.lock"], "ttl_s": "long"})).contains("whole number"));
        // a release that names something this way must not let go of everything
        let e = err("state_release", json!({"lock": "package-lock.json"}));
        assert!(e.contains("does not take lock") && e.contains("nothing was released"), "{e}");
        assert!(call("state_sync", json!({"format": "json"})).unwrap().json);
    }

    #[test]
    fn only_the_tools_that_are_offered_can_be_called() {
        for name in ["state.snapshot", "conflict.open", "state_status", ""] {
            let e = err(name, json!({"title": "x"}));
            assert!(e.contains("there is no tool") && e.contains("state_sync"), "{e}");
        }
        assert!(err("state_pause", json!({"id": "codex"})).contains("human's assistant"));
    }

    #[test]
    fn every_guess_and_example_names_a_real_parameter() {
        let all = crate::mcp::offered(true);
        let tool = |n: &str| all.as_array().unwrap().iter().find(|t| t["name"] == n).unwrap_or_else(|| panic!("{n}"))["inputSchema"].clone();
        for (t, to, from) in GUESSES {
            assert!(tool(t)["properties"].get(*to).is_some(), "{t}.{to}");
            assert!(!from.contains(to), "{t}.{to}");
        }
        for (t, e) in EXAMPLES {
            let args: Value = serde_json::from_str(e).unwrap();
            assert!(read(&all, &all, t, &args).is_ok_and(|c| c.unused.is_empty() && c.tool == *t), "{t} {e}");
        }
        for t in all.as_array().unwrap() {
            let needs = !t["inputSchema"]["required"].as_array().is_none_or(|r| r.is_empty());
            assert_eq!(needs, EXAMPLES.iter().any(|(n, _)| t["name"] == *n), "{}", t["name"]);
        }
    }
}
