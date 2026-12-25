//! What a model reads. The daemon answers with JSON for programs; here each tool's answer becomes
//! the few lines an agent needs: names instead of internal ids, one line per cause instead of one
//! per agent it touches, lists cut to a size with the number left out, and what to do next.

use crate::engine::{short, short_to};
use crate::words::{line, name, quote, quote_to};
use serde_json::Value;

/// Rows of a list before the rest is counted.
const ROWS: usize = 10;

pub(crate) fn str<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
pub(crate) fn arr<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map(|a| a.as_slice()).unwrap_or(&[])
}
fn strs(v: &Value, k: &str) -> Vec<String> {
    arr(v, k).iter().filter_map(|x| x.as_str().map(|s| line(s, 300))).collect()
}
/// Files and ids, as names in a text.
fn files(v: &Value, k: &str) -> Vec<String> {
    arr(v, k).iter().filter_map(|x| x.as_str().map(short)).collect()
}
pub fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// `say` of a text, when there is one.
fn given(text: &str, say: impl Fn(&str) -> String) -> String {
    if text.is_empty() { String::new() } else { say(text) }
}

/// " (why)", in the words of whoever gave a reason.
fn because(reason: &str) -> String {
    given(reason, |r| format!(" ({})", quote(r)))
}

/// What has the same key, together, in the order the keys came.
pub fn gathered<K: PartialEq, V>(items: impl IntoIterator<Item = (K, V)>) -> Vec<(K, Vec<V>)> {
    let mut out: Vec<(K, Vec<V>)> = Vec::new();
    for (key, item) in items {
        match out.iter_mut().find(|g| g.0 == key) {
            Some(g) => g.1.push(item),
            None => out.push((key, vec![item])),
        }
    }
    out
}

/// "a, b, c and 7 more"
pub fn some(items: &[String], max: usize) -> String {
    if items.len() <= max + 1 {
        return items.join(", ");
    }
    format!("{} and {} more", items[..max].join(", "), items.len() - max)
}

/// "a, b, c and 4 more": never more than `max` of them, where `some` shows one more rather than
/// count one.
pub fn first<S: std::borrow::Borrow<str>>(items: &[S], max: usize, sep: &str) -> String {
    if items.len() <= max {
        return items.join(sep);
    }
    format!("{} and {} more", items[..max].join(sep), items.len() - max)
}

/// The first `max` lines, and a line that counts the rest.
pub fn rows(lines: Vec<String>, max: usize) -> Vec<String> {
    let n = lines.len();
    if n <= max + 1 {
        return lines;
    }
    let dash = if lines[0].starts_with("- ") { "- " } else { "" };
    lines.into_iter().take(max).chain([format!("{dash}… and {} more", n - max)]).collect()
}

/// Problems with one cause told as one: a change that may break 29 agents' files is one change.
/// Each group holds the indexes of its problems; the text names the cause once and then whom it
/// may break.
pub fn by_cause(titles: &[&str]) -> Vec<(Vec<usize>, String)> {
    let parts = titles.iter().enumerate().map(|(i, t)| {
        // (a file may have these words in its name: then they stand in quotes)
        let breaks = t.match_indices(" may break ").find(|(at, _)| t[..*at].matches('"').count() % 2 == 0);
        match breaks {
            Some((at, words)) if at + words.len() < t.len() => ((&t[..at], None), (i, t[at + words.len()..].to_string())),
            // of another form: its place in the key keeps it apart from all others
            _ => ((*t, Some(i)), (i, String::new())),
        }
    });
    let text = |cause: &str, of: &[(usize, String)]| match of {
        [(one, _)] => titles[*one].to_string(),
        _ => format!("{cause} may break {} files: {}", of.len(), some(&of.iter().map(|x| x.1.clone()).collect::<Vec<_>>(), 6)),
    };
    gathered(parts).into_iter().map(|((cause, _), of)| (of.iter().map(|x| x.0).collect(), text(cause, &of))).collect()
}

/// What changed, from the detail of a problem that a change caused: the rest repeats the title.
fn change(detail: &str) -> Option<&str> {
    detail.split_once("Change: ").map(|x| x.1)
}

/// Problems by cause, a line each. The same change is spelled out once: `said` is what the text
/// around it has told already.
pub fn problems(list: &[(&str, &str, &str)], said: &mut Vec<String>) -> Vec<String> {
    let titles: Vec<&str> = list.iter().map(|x| x.1).collect();
    let mut groups = by_cause(&titles);
    // what touches the most comes first: it must not fall under "and 3 more"
    groups.sort_by_key(|g| std::cmp::Reverse(g.0.len()));
    groups
        .into_iter()
        .map(|(at, text)| {
            let ids: Vec<&str> = at.iter().map(|i| list[*i].0).collect();
            // one author can have changed the file more than once, each time for others
            let mut more: Vec<String> = Vec::new();
            let details: Vec<&str> = at.iter().map(|i| list[*i].2).filter(|d| !d.is_empty()).collect();
            let changes: Vec<&str> = details.iter().filter_map(|d| change(d)).collect();
            for c in &changes {
                if !said.iter().any(|s| s == c) {
                    said.push(c.to_string());
                    more.push(format!(". Change: {c}"));
                }
            }
            // a problem in other words, unless the changes say it all: "m.ts changed on branch red: …"
            let told = |d: &str| d.split_once(": ").map_or(d, |x| x.1).split("; ").all(|part| changes.iter().any(|c| c.contains(part)));
            if let Some(detail) = details.iter().find(|d| change(d).is_none() && !told(d)) {
                more.push(format!(" — {detail}"));
            }
            if more.len() > 3 {
                let left = plural(more.len() - 3, "more change");
                more.truncate(3);
                more.push(format!(". And {left}"));
            }
            format!("{text}{} ({})", more.concat(), ids.join(","))
        })
        .collect()
}

/// The text of a tool's answer; `args` is the call.
pub fn text(tool: &str, args: &Value, v: &Value) -> Result<String, String> {
    let about = strs(v, "about");
    let said = answer(tool, args, v)?;
    Ok(if about.is_empty() { said } else { format!("{said}\nOn record about these files:\n{}", about.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n")) })
}

fn answer(tool: &str, args: &Value, v: &Value) -> Result<String, String> {
    if let Some(t) = v["text"].as_str() {
        return Ok(t.to_string());
    }
    Ok(match tool {
        "state_intend" if v["alone"] == true => "Recorded. No other agent works here now; one that comes will see it.".into(),
        "state_intend" => "Recorded: the others see that you are on this.".into(),
        "state_claim" => claim(args, v),
        "state_freeze" => format!("Frozen: {}, for {}. To end it sooner: state_release ids={} others=true reason=…{}", held(args, v).join(", "), minutes((v["expires_in_s"].as_i64().unwrap_or(0) / 60).max(1)), strs(v, "claims").join(","), no_such(v)),
        "state_release" => release(args, v),
        "state_task" => return task(args, v),
        "state_decide" => {
            let id = str(v, "id");
            if v["said"] == "human" {
                return Ok("Nothing recorded: this is what your human said, and State told it to everybody it concerns. If you decide more than that, record it again with separate=true.".into());
            }
            if let (Some(_), "") = (v["first"].as_object(), str(v, "superseded")) {
                let choice = given(str(&v["first"], "choice"), |c| format!(" ({})", quote(c)));
                return Ok(format!("Already decided, as {id} by {}: {}{choice}. Yours counts as a confirmation of it and is not recorded beside it. If yours decides more, record it again with separate=true.", str(&v["first"], "by"), quote(str(&v["first"], "title"))));
            }
            if v["duplicate"] == true {
                return Ok(match str(v, "superseded") {
                    "" => format!("Already decided: this is {id}."),
                    old => format!("{id} says this already and stands; {old} is closed."),
                });
            }
            let against = strs(v, "conflicts");
            match against.is_empty() {
                true => format!("Recorded as {id}."),
                false => format!("Recorded as {id}, but it disagrees with another decision: {}. Both stand until one of them is closed.", against.join("; ")),
            }
        }
        "state_remember" if v["first"].is_object() => {
            let (first, id) = (&v["first"], str(v, "id"));
            let text = [str(first, "title"), str(first, "body")].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(": ");
            format!("Already known, as note {id} by {}: {} Yours counts as a confirmation of it and is not saved beside it. If yours says more, save it again with separate=true.", str(first, "by"), quote_to(&text, 600))
        }
        "state_remember" if v["merged"] == true => format!("Already known as {}: your confirmation was added to it.", str(v, "id")),
        "state_remember" => format!("Saved as {}.", str(v, "id")),
        "state_recall" => recall(args, v),
        "state_deps" => deps(v),
        "state_link" => format!("Recorded: {} {} {}.", short_to(str(args, "from"), 200), if str(args, "rel").is_empty() { "depends on".into() } else { rel(str(args, "rel")) }, short_to(str(args, "to"), 200)),
        "state_resolve" => {
            let id = str(args, "id");
            match id.as_bytes().first() {
                Some(b'm') => format!("{id} is marked {}.", if str(args, "status").is_empty() { "active: still true" } else { str(args, "status") }),
                Some(b'd') => format!("{id} is {}.", if str(args, "status").is_empty() { "revoked" } else { str(args, "status") }),
                _ if v["already"] == true => format!("{id} was closed already."),
                _ => format!("{id} is closed."),
            }
        }
        "state_agent" => agent(v),
        "state_file" => file(v),
        "state_watch" => {
            // State's own lines, whole: a message in one may be long
            let lines: Vec<String> = arr(v, "changes").iter().filter_map(|l| l.as_str().map(str::to_string)).collect();
            let left = (v["total"].as_u64().unwrap_or(0) as usize).saturating_sub(lines.len());
            let head = format!("Version {}: {}, {} need attention.", v["version"], plural(v["total"].as_u64().unwrap_or(0) as usize, "change"), v["attention"]);
            std::iter::once(head).chain((left > 0).then(|| format!("({left} earlier ones are left out)"))).chain(lines).collect::<Vec<_>>().join("\n")
        }
        _ => v.to_string(),
    })
}

fn minutes(m: i64) -> String {
    if m >= 120 { format!("{} hours", m / 60) } else { format!("{m} min") }
}

/// What a claim or a freeze holds: a folder is all that is in it, however it was written.
fn held(args: &Value, v: &Value) -> Vec<String> {
    let held = strs(v, "resources");
    if held.is_empty() { strs(args, "resources") } else { held }
}

fn no_such(v: &Value) -> String {
    let names = strs(v, "no_such");
    match &names[..] {
        [] => String::new(),
        [one, ..] => format!("\nNothing is called {} yet, so it is taken for a file. If you mean a folder, write {}.", names.iter().map(|n| short(n)).collect::<Vec<_>>().join(" or "), short(&format!("{one}/"))),
    }
}

fn claim(args: &Value, v: &Value) -> String {
    let asked = held(args, v);
    if v["granted"] != true {
        let mut held: Vec<String> = arr(v, "denied").iter().map(|d| {
            let longer = if d["renewed_while_active"] == true { " and longer while it works" } else { "" };
            format!("{} is held by {}{}, for {} more{longer}", short_to(str(d, "resource"), 200), str(d, "held_by"), because(str(d, "reason")), minutes(d["expires_in_min"].as_i64().unwrap_or(0)))
        }).collect();
        held.dedup();
        let holder = arr(v, "denied").first().map(|d| str(d, "held_by")).unwrap_or("");
        // (after a wait the MCP server has said what to do next)
        let next = match str(v, "next") {
            waited if waited.starts_with("Still locked") => waited.to_string(),
            _ => format!("You will be told when it is free; do something else until then. Nothing else to do: state_claim again with wait_s=600. To ask for it: state_tell to={}.", quote_to(holder, 120)),
        };
        return format!("Not granted{}: {}. {next}", if asked.len() > 1 { " (all or nothing)" } else { "" }, held.join("; "));
    }
    let ids = strs(v, "claims").join(",");
    let code = strs(v, "advisory");
    let kept: Vec<String> = asked.iter().filter(|r| !code.iter().any(|c| r.trim_start_matches("./").ends_with(c.as_str()))).cloned().collect();
    let mut out = Vec::new();
    if !kept.is_empty() || code.is_empty() {
        // an operator's claim is no lease that ends with its work: it runs its time
        let until = if v["waited_for"] == true {
            format!("for {} more: somebody waits for it, so it is not renewed. Call state_release as soon as you can", minutes((v["expires_in_s"].as_i64().unwrap_or(0) / 60).max(1)))
        } else if v["lease"] == false { format!("for {}, or until state_release", minutes(v["expires_in_s"].as_i64().unwrap_or(0) / 60)) } else { "until you finish your task, stop working or call state_release".into() };
        out.push(format!("Yours: {} ({ids}), {until}.", kept.iter().map(|r| short(r)).collect::<Vec<_>>().join(", ")));
    }
    if !code.is_empty() {
        out.push(format!("Noted that you work on {}{}. Git merges code, so this keeps nobody out and you need no lock: pull before you push.", code.iter().map(|r| short(r)).collect::<Vec<_>>().join(", "), if kept.is_empty() { format!(" ({ids})") } else { String::new() }));
    }
    out.join("\n") + &no_such(v)
}

fn release(args: &Value, v: &Value) -> String {
    let n = v["released"].as_u64().unwrap_or(0) as usize;
    let named: Vec<String> = strs(args, "ids").into_iter().chain(files(args, "resources")).collect();
    match (n, named.is_empty()) {
        (0, true) => "You hold no claims.".into(),
        (0, false) if !strs(v, "held_by").is_empty() => format!("Nothing released: {} is held by {}. Ask them with state_tell, or your human, or wait for it: state_claim with wait_s.", named.join(", "), strs(v, "held_by").join(", ")),
        (0, false) => format!("Nothing released: {} {} not claimed{}.", named.join(", "), if named.len() == 1 { "is" } else { "are" }, if args["others"] == true { "" } else { " by you" }),
        _ => format!("Released {}.", plural(n, "claim")),
    }
}

/// Tasks that can be claimed, one a line, under a title; nothing when there are none.
fn offers(title: &str, tasks: &[Value]) -> String {
    if tasks.is_empty() {
        return String::new();
    }
    let lines = tasks.iter().map(|t| format!("- {} {}{}", str(t, "id"), quote(str(t, "title")), given(str(t, "meant_for"), |w| format!(" (meant for {w})")))).collect();
    format!("\n{title}:\n{}", rows(lines, ROWS).join("\n"))
}

fn task(args: &Value, v: &Value) -> Result<String, String> {
    let id = str(args, "id");
    Ok(match str(args, "action") {
        "create" if v["duplicate"] == true => format!("That task exists already: {}.", str(v, "id")),
        "create" => format!("Created {}.", str(v, "id")),
        "claim" if v["claimed"] != true => {
            let why = str(v, "reason");
            if why.starts_with("no task") {
                return Err(format!("{why}. state_task action=list shows the tasks there are."));
            }
            format!("Not claimed: {id} {}.{}", why.trim_start_matches("task ").trim_end_matches('.'), offers("You can claim", arr(v, "open")))
        }
        "claim" => format!("{id} is yours: {}\nWhen it is finished: state_task action=update id={id} status=done, with a note if someone continues from it.", in_full(v)),
        "get" => format!("{id} [{}]{}: {}", str(v, "status"), given(str(v, "holder"), |h| format!(" {h}")), in_full(v)),
        "update" => {
            let status = if str(args, "status").is_empty() { "updated".into() } else { str(args, "status").replace("open", "open again") };
            let freed = match v["locks_released"].as_u64().unwrap_or(0) {
                0 => String::new(),
                n => format!(" {} released with it.", plural(n as usize, "claim")),
            };
            format!("{id} is {status}.{freed}{}", offers("What waited for it can start now", arr(v, "can_start")))
        }
        // the list by status (without one the daemon writes the text: what can be claimed now)
        _ => {
            let tasks = v.as_array().map(|a| a.as_slice()).unwrap_or(&[]);
            let lines = tasks.iter().map(|t| format!("- {} {}{}", str(t, "id"), quote(str(t, "title")), given(str(t, "holder"), |a| format!(" → {a}")))).collect();
            match tasks.len() {
                0 => format!("No task is {}.", str(args, "status")),
                n => format!("{} {}:\n{}", plural(n, "task"), str(args, "status"), rows(lines, 40).join("\n")),
            }
        }
    })
}

/// A task's title and all that was said about it. Whole: this is the hand-over, and the daemon cut
/// what is too long, saying how to read the rest.
fn in_full(v: &Value) -> String {
    let notes = |t: &Value| -> Vec<String> { arr(t, "notes").iter().map(|n| format!("{} ({} ago) {}", str(n, "by"), minutes(n["ago_min"].as_i64().unwrap_or(0)), quote_to(str(n, "text"), usize::MAX))).collect() };
    let mut out = vec![quote(str(v, "title"))];
    if !str(v, "detail").is_empty() {
        out.push(quote_to(str(v, "detail"), usize::MAX));
    }
    let files = files(v, "resources");
    if !files.is_empty() {
        out.push(format!("Files: {}", some(&files, 12)));
    }
    out.extend(notes(v).into_iter().map(|n| format!("- note of {n}")));
    // (State's own lines, with others' words quoted in them)
    out.extend(arr(v, "work").iter().filter_map(|l| Some(format!("- {}", line(l.as_str()?, 2_000)))));
    for t in arr(v, "after") {
        out.push(format!("After {} [{}] {}", str(t, "id"), str(t, "status"), quote(str(t, "title"))));
        out.extend(notes(t).into_iter().map(|n| format!("- {n}")));
    }
    out.join("\n")
}

fn recall(args: &Value, v: &Value) -> String {
    let (notes, decisions) = (arr(v, "memories"), arr(v, "decisions"));
    if notes.is_empty() && decisions.is_empty() {
        return format!("No notes or decisions match {}. What you find out, save with state_remember.", quote(str(args, "query")));
    }
    let by = |x: &Value| {
        // (a decision has one author, a note everyone who confirmed it)
        let who = some(&strs(x, "by_names"), 2);
        given(if who.is_empty() { str(x, "by_name") } else { &who }, |w| format!(", {w}"))
    };
    let seen = |x: &Value| if x["seen"] == true { " (you have read it; ask for its id to see it again)" } else { "" };
    let on = |files: &[String]| given(&some(files, 3), |f| format!(" on {f}"));
    let mut out = Vec::new();
    for d in decisions {
        let topic = given(str(d, "topic"), |t| format!(", topic {}", quote_to(t, 80)));
        let status = if ["", "active"].contains(&str(d, "status")) { String::new() } else { format!(", {}", str(d, "status").to_uppercase()) };
        let choice = given(str(d, "choice"), |c| format!(", chosen {}", quote(c)));
        let why = given(str(d, "rationale"), |r| format!(", because {}", quote_to(r, 1_200)));
        out.push(format!("{} decision{}{topic}{}{status}: {}{choice}{why}{}", str(d, "id"), on(&files(d, "scope")), by(d), quote(str(d, "title")), seen(d)));
    }
    for m in notes {
        let status = match str(m, "status") {
            "" | "active" => String::new(),
            "stale" => format!(", STALE, check it first ({}): state_resolve id={} status=active if still true, invalid if not", line(str(m, "why_stale"), 200), str(m, "id")),
            s => format!(", {}", s.to_uppercase()),
        };
        let words = match (str(m, "title"), str(m, "body")) {
            (title, "") => quote_to(title, 1_500),
            // a long title is the beginning of the text
            (title, body) if body.starts_with(title.trim_end_matches('…')) => quote_to(body, 1_500),
            (title, body) => format!("{} {}", quote(title), quote_to(body, 1_500)),
        };
        out.push(format!("{} note{}{}{status}: {words}{}", str(m, "id"), on(&files(m, "anchors")), by(m), seen(m)));
    }
    let more: u64 = v["more"].as_object().into_iter().flat_map(|o| o.values()).filter_map(|n| n.as_u64()).sum();
    if more > 0 {
        out.push(format!("… and {more} more that fit less well."));
    }
    out.join("\n")
}

/// How two files are linked, as somebody declared it (`rpc.rs` takes one word) or as the code shows
/// it: `imports through src/lib/index.ts`, `calls /api/orders`.
fn rel(s: &str) -> String {
    match name(s, 40) {
        word if word == s => word.replace('_', " "),
        quoted => quoted,
    }
}

pub(crate) fn via(s: &str) -> String {
    match s.split_once(' ') {
        Some(("calls" | "serves", api)) => format!("{} {}", &s[..s.len() - api.len() - 1], name(api, 200)),
        Some(_) if s.starts_with("imports through ") => format!("imports through {}", short(&s[16..])),
        _ => name(s, 200),
    }
}

/// The files of a dependency list, gathered by how they are linked.
fn linked(list: &[Value]) -> String {
    let links = list.iter().map(|d| {
        let via = match str(d, "by") {
            "" => via(str(d, "via")),
            who => format!("{}, says {who}", rel(str(d, "via"))),
        };
        (via, short_to(str(d, "resource"), 200))
    });
    gathered(links).into_iter().map(|(via, files)| format!("{} ({via})", some(&files, 30))).collect::<Vec<_>>().join("; ")
}

fn deps(v: &Value) -> String {
    let file = short_to(str(v, "resource"), 200);
    let (uses, used) = (arr(v, "depends_on"), arr(v, "dependents"));
    if uses.is_empty() && used.is_empty() {
        return format!("State sees nothing that {file} depends on or that depends on it. A link the code does not show: state_link.");
    }
    let used = if used.is_empty() { format!("Nothing State sees depends on {file}.") } else { format!("Used by {}: {}.", plural(used.len(), "file"), linked(used)) };
    let uses = if uses.is_empty() { "It depends on nothing State sees.".into() } else { format!("It depends on: {}.", linked(uses)) };
    format!("{file}\n{used}\n{uses}")
}

/// A block of an agent's or a file's page, when it has anything.
fn block(out: &mut Vec<String>, title: &str, lines: Vec<String>, max: usize) {
    if !lines.is_empty() {
        out.push(format!("{title}{}:", if lines.len() > max { format!(" ({})", lines.len()) } else { String::new() }));
        out.extend(rows(lines.into_iter().map(|l| format!("- {l}")).collect(), max));
    }
}

/// One agent's page.
fn agent(v: &Value) -> String {
    let st = &v["stats"];
    let min = |k: &str| st[k].as_i64().unwrap_or(0) / 60_000;
    let mut out = vec![format!("{} [{}] on {}: session {} min, active {} min, quiet for {} min{}", str(v, "label"), str(v, "status"), v["branch"].as_str().map(|b| name(b, 100)).unwrap_or("-".into()), min("session_ms"), min("active_ms"), min("quiet_for_ms"), if v["paused"].is_null() { "" } else { ", PAUSED" })];
    if let Some(t) = v["intention"]["text"].as_str().filter(|t| !t.is_empty()) {
        out.push(format!("Working on: {}", quote(t)));
    }
    for p in arr(&v["intention"], "plan").iter().take(8) {
        out.push(format!("  [{}] {}", match str(p, "status") { "completed" => "x", "in_progress" => ">", _ => " " }, quote_to(str(p, "text"), 200)));
    }
    let texts = |k: &str| -> Vec<String> { arr(v, k).iter().map(|e| str(e, "text").to_string()).collect() };
    block(&mut out, "Waiting for it", texts("waiting"), 5);
    let attention: Vec<&str> = arr(v, "attention").iter().map(|a| str(a, "title")).collect();
    block(&mut out, "Needs attention", by_cause(&attention).into_iter().map(|(at, t)| format!("{}: {t}", str(&arr(v, "attention")[at[0]], "kind"))).collect(), 8);
    // one line per file and direction, however many agents are on the other side
    let met = arr(v, "coupled").iter().map(|c| ((str(c, "direction"), str(c, "file"), str(c, "state")), format!("{} ({})", str(c, "agent"), short(str(c, "dependent")))));
    let met = gathered(met).into_iter().map(|((dir, file, state), who)| format!("{dir} {} through {}: {state}", some(&who, 6), short(file)));
    block(&mut out, "Shares code with", met.collect(), 8);
    block(&mut out, "Files changed", arr(v, "files").iter().map(|f| format!("{}{}", short(str(f, "file")), if f["uncommitted"] == true { " (uncommitted)" } else { "" })).collect(), 15);
    block(&mut out, "Commits", arr(v, "commits").iter().map(|c| quote(str(c, "subject"))).collect(), 8);
    block(&mut out, "Claims", arr(v, "locks").iter().map(|c| format!("{} {}{}", str(c, "id"), short(str(c, "resource")), because(str(c, "reason")))).collect(), ROWS);
    block(&mut out, "Tasks", arr(v, "tasks").iter().filter(|t| str(t, "status") == "claimed" && t["assignee"] == v["id"]).map(|t| format!("{} {}", str(t, "id"), quote(str(t, "title")))).collect(), ROWS);
    block(&mut out, "Told, and what it did next", arr(v, "told").iter().map(|t| format!("{} → {}", str(t, "text"), t["then"]["text"].as_str().unwrap_or(if t["sent"] == true { "no action yet" } else { "not delivered yet" }))).collect(), 6);
    block(&mut out, "Recent", texts("timeline"), 10);
    if let Some(r) = v["wake"]["report"].as_str().filter(|r| !r.is_empty()) {
        out.push(format!("What it said after its last wake-up: {}", quote_to(r, 1_000)));
    }
    out.push(format!("Stats: {} commits, {} uncommitted, problems caused {} / received {} / closed itself {}, {} failed of {} tool calls", st["commits"], st["uncommitted"], st["problems_caused"], st["problems_received"], st["self_resolved"], st["failed_calls"], st["calls"]));
    if !str(v, "url").is_empty() {
        out.push(format!("Dashboard: {}", str(v, "url")));
    }
    out.join("\n")
}

/// One file's page.
fn file(v: &Value) -> String {
    let s = &v["sheet"];
    let mut out = vec![short(str(v, "res"))];
    let mut say = |what: &str, items: Vec<String>, max: usize| {
        if !items.is_empty() {
            out.push(format!("{what}: {}", some(&items, max)));
        }
    };
    say("Edited by", strs(s, "editors"), 8);
    say("Read by", strs(s, "readers"), 8);
    say("About to be changed by", strs(s, "planners"), 8);
    say("Claimed by", arr(s, "claims").iter().map(|c| format!("{}{}", str(c, "agent"), because(str(c, "reason")))).collect(), 5);
    if !s["change"].is_null() {
        say("API last changed", vec![format!("{}{}", str(&s["change"], "diff"), s["change"]["by"].as_str().map(|b| format!(", by {b}")).unwrap_or_default())], 1);
    }
    say("Public API", strs(v, "api").into_iter().map(|a| crate::reactor::code(&a, 300)).collect(), 20);
    // the same API on several branches is one version
    let on = |x: &Value| name(if str(x, "branch").is_empty() { str(x, "worktree") } else { str(x, "branch") }, 100);
    let mut versions = gathered(arr(v, "versions").iter().map(|x| (&x["api"], on(x))));
    if versions.len() > 1 {
        versions.sort_by_key(|g| g.1.len());
        say("Its API differs between branches", vec![versions.iter().map(|g| some(&g.1, 4)).collect::<Vec<_>>().join(" | ")], 1);
    }
    let users: Vec<String> = arr(s, "dependents").iter().map(|d| format!("{}{}", short(str(d, "res")), given(&some(&strs(d, "agents"), 2), |a| format!(" [{a}]")))).collect();
    say(&format!("Used by {}", plural(users.len(), "file")), users, 12);
    say("Depends on", arr(s, "dependencies").iter().map(|d| short(str(d, "res"))).collect(), 20);
    say("Decisions", arr(s, "decisions").iter().map(|d| format!("{} {}", str(d, "id"), quote(str(d, "title")))).collect(), 6);
    say("Notes", arr(s, "notes").iter().map(|m| format!("{} {}{}", str(m, "id"), quote(str(m, "title")), if str(m, "status") == "stale" { " (STALE)" } else { "" })).collect(), 6);
    let open: Vec<(&str, &str, &str)> = arr(s, "conflicts").iter().filter(|c| str(c, "status") == "open").map(|c| (str(c, "id"), str(c, "title"), "")).collect();
    block(&mut out, "Open problems", problems(&open, &mut vec![]), 5);
    let history: Vec<&str> = arr(v, "history").iter().map(|h| str(h, "text")).collect();
    block(&mut out, "History, newest first", by_cause(&history).into_iter().map(|x| x.1).collect(), 12);
    if s.is_null() && arr(v, "history").is_empty() && arr(v, "versions").is_empty() {
        return format!("State knows nothing about {}: no agent has touched it.", short(str(v, "res")));
    }
    out.join("\n")
}

/// What needs a person or a supervisor, gathered by kind and cause: what to look at first, the
/// ids to act on, and once at the end the calls that settle each kind.
pub fn attention(items: &[Value], all: bool, url: &str) -> String {
    if items.is_empty() {
        return "Nothing needs attention.".into();
    }
    let mut out = vec![match items.len() {
        1 => "One thing needs attention:".to_string(),
        n => format!("{n} things need attention, most urgent first:"),
    }];
    let mut how: Vec<&str> = Vec::new();
    let mut said = Vec::new();
    let mut hidden = false;
    for (kind, list) in gathered(items.iter().map(|i| (str(i, "kind"), i))) {
        let ids: Vec<String> = list.iter().map(|i| to_act_on(i)).collect();
        let lines: Vec<String> = if list.iter().any(|i| str(i, "id").starts_with("problem:")) {
            let ps: Vec<(&str, &str, &str)> = list.iter().zip(&ids).map(|(i, id)| (id.as_str(), str(i, "title"), str(i, "detail"))).collect();
            problems(&ps, &mut said)
        } else {
            let detail = |i: &Value| given(str(i, "detail"), |d| format!(" — {}", if kind == crate::attention::TO_YOU { d.to_string() } else { crate::reactor::clip(d, 300) }));
            list.iter().zip(&ids).map(|(i, id)| format!("{}{}{}", str(i, "title"), detail(i), given(id, |id| format!(" ({id})")))).collect()
        };
        let max = if all { usize::MAX - 1 } else if list[0]["severity"] == "info" { 5 } else { 8 };
        hidden |= lines.len() > max.saturating_add(1);
        out.push(format!("[{}] {kind}{}:", str(list[0], "severity"), if list.len() > 1 { format!(" ({})", list.len()) } else { String::new() }));
        out.extend(rows(lines.into_iter().map(|l| format!("- {l}")).collect(), max));
        for call in that_settle(&list) {
            if !how.contains(&call) {
                how.push(call);
            }
        }
    }
    if !how.is_empty() {
        out.push("What settles it, if your human wants it settled:".into());
        out.extend(how.into_iter().map(|h| format!("- {h}")));
    }
    if hidden {
        out.push("state_attention all=true lists every item.".into());
    }
    out.push(format!("Dashboard: {url}/#home"));
    out.join("\n")
}

/// The id a call takes: of the problem, note or task, or the claims to release.
fn to_act_on(item: &Value) -> String {
    let claims: Vec<String> = arr(item, "actions").iter().filter(|a| a["method"] == "claim.release").flat_map(|a| strs(&a["params"], "ids")).collect();
    match str(item, "id").split_once(':') {
        _ if !claims.is_empty() => claims.join(","),
        Some(("problem" | "note" | "blocked" | "task" | "asks" | "report", id)) => id.to_string(),
        _ => String::new(),
    }
}

/// The calls that settle items of one kind.
fn that_settle(list: &[&Value]) -> Vec<&'static str> {
    let any = |what: &str| list.iter().any(|i| str(i, "id").split(':').next() == Some(what));
    let quiet = list.iter().any(|i| arr(i, "actions").iter().any(|a| a["method"] == "agent.wake"));
    [
        (any("asks"), "a message to them (q…): state_tell the agent their answer (one that has ended: state_wake with it, then state_resolve), or state_resolve id=q1 if it needs none"),
        (any("report"), "a report to them (q…): state_resolve id=q1,q2 once they have read it"),
        (any("problem"), "a problem (x…): state_tell one of its agents, or state_resolve id=x1,x2 note=… once it is handled"),
        (any("note"), "a note (m…): state_resolve id=m1 status=active if it is still true, status=invalid if not"),
        (any("blocked") || any("task"), "a task (t…): state_task action=update id=t1 status=open or cancelled"),
        (any("locks"), "a claim (c…): state_release ids=c1 others=true reason=…"),
        (any("paused"), "a paused agent: state_resume id=<agent>"),
        (quiet, "a quiet agent: state_wake id=<agent> text=<what to do> (starts it again, spends tokens)"),
    ]
    .into_iter()
    .filter(|(applies, _)| *applies)
    .map(|(_, call)| call)
    .collect()
}

/// The whole project, from the dashboard's snapshot.
pub fn report(snap: &Value, recent: Vec<String>, url: &str) -> String {
    let label = |id: &Value| str(&snap["labels"], id.as_str().unwrap_or("")).to_string();
    let mut out = vec![format!("Workspace v{}", snap["version"])];
    let mut section = |title: &str, lines: Vec<String>, max: usize| {
        if !lines.is_empty() {
            out.push(format!("\n{title} ({}):", lines.len()));
            out.extend(rows(lines.into_iter().map(|l| format!("- {l}")).collect(), max));
        }
    };

    // the busiest first: with many agents the rest is counted, the report must fit a context
    let mut agents: Vec<&Value> = arr(snap, "agents").iter().filter(|a| a["status"] != "ended").collect();
    agents.sort_by_key(|a| (a["status"] != "active", std::cmp::Reverse(arr(a, "editing").len())));
    let agents = agents.into_iter().map(|a| {
        let plan = arr(&a["intention"], "plan");
        let done = plan.iter().filter(|p| p["status"] == "completed").count();
        let now = plan.iter().find(|p| p["status"] == "in_progress").map(|p| format!(", now: {}", quote_to(str(p, "text"), 100))).unwrap_or_default();
        let plan = if plan.is_empty() { String::new() } else { format!(" | plan {done}/{}{now}", plan.len()) };
        let editing = files(a, "editing");
        let editing = if editing.is_empty() { String::new() } else { format!(" | editing {}", some(&editing, 4)) };
        let goal = a["intention"]["text"].as_str().filter(|t| !t.is_empty()).map(|t| quote_to(t, 120)).unwrap_or("no stated intention".into());
        format!("{} [{}] on {}: {goal}{plan}{editing}", label(&a["id"]), str(a, "status"), a["branch"].as_str().map(|b| name(b, 100)).unwrap_or("-".into()))
    });
    section("Agents", agents.collect(), 16);

    // where work meets: one line per file and who changes it, with the others gathered behind it
    let mut said: Vec<String> = Vec::new();
    let links = arr(&snap["impact"], "links").iter().map(|l| {
        let head = format!("{} {} {}", str(l, "a"), str(l, "how_a"), short(str(l, "r")));
        let other = match l["same"] == true {
            true => format!("{} {}", str(l, "b"), if str(l, "via") == "read" { "has read it" } else { "edits it too" }),
            false => format!("{} {} {} ({})", str(l, "b"), str(l, "how_b"), short(str(l, "d")), via(str(l, "via"))),
        };
        (head, (l, other))
    });
    let met = gathered(links).into_iter().map(|(head, links)| {
        let (l, others) = (links[0].0, links.into_iter().map(|x| x.1).collect::<Vec<_>>());
        let changed = l["change"]["diff"].as_str().map(|d| {
            said.push(d.to_string());
            format!(", its API changed: {d}")
        });
        format!("{head}{}; {}", changed.unwrap_or_default(), some(&others, 5))
    });
    section("Where work meets", met.collect(), 8);

    let open: Vec<(&str, &str, &str)> = arr(snap, "conflicts").iter().filter(|c| c["status"] == "open").map(|c| (str(c, "id"), str(c, "title"), str(c, "detail"))).collect();
    section("Open problems, by cause", problems(&open, &mut said), ROWS);
    section("Claims", arr(snap, "claims").iter().map(|c| format!("{} {} by {}{}", str(c, "id"), short(str(c, "resource")), label(&c["agent"]), because(str(c, "reason")))).collect(), ROWS);
    // the work under way first, then what can be taken, then what waits
    let rank = |t: &Value| ["claimed", "open", "blocked"].iter().position(|s| t["status"] == *s);
    let mut tasks: Vec<&Value> = arr(snap, "tasks").iter().filter(|t| rank(t).is_some()).collect();
    tasks.sort_by_key(|t| rank(t));
    section("Tasks not done", tasks.into_iter().map(|t| format!("{} [{}] {}{}", str(t, "id"), str(t, "status"), quote(str(t, "title")), given(str(t, "assignee"), |_| format!(" → {}", label(&t["assignee"]))))).collect(), ROWS);
    section("Decisions", arr(snap, "decisions").iter().filter(|d| d["status"] == "active").map(|d| format!("{} {}", str(d, "id"), quote(str(d, "title")))).collect(), ROWS);
    section("Notes to verify", arr(snap, "memories").iter().filter(|m| m["status"] == "stale").map(|m| format!("{} {} ({})", str(m, "id"), quote(str(m, "title")), line(str(m, "status_reason"), 200))).collect(), 6);
    section("Uncommitted work", arr(snap, "worktrees").iter().filter(|w| !arr(w, "dirty").is_empty()).map(|w| format!("{} ({}): {}", name(str(w, "name"), 100), name(str(w, "branch"), 100), plural(arr(w, "dirty").len(), "file"))).collect(), ROWS);
    section("Recent", recent, 10);
    out.push(format!("\nDashboard: {url}/"));
    out.join("\n")
}

#[cfg(test)]
mod tests {
    /// Which of two problems of one moment comes first is chance: the text must not depend on it.
    #[test]
    fn a_change_is_told_once_whichever_problem_comes_first() {
        let (told, seen) = (("x1", "a's change to m.ts may break b's n.ts", "It uses m.ts. Change: f() is now g()"), ("x2", "a's change to m.ts may break c's m.ts", "m.ts changed on branch red: f() is now g()"));
        for list in [[told, seen], [seen, told]] {
            let lines = super::problems(&list, &mut vec![]);
            assert_eq!(lines.len(), 1);
            assert_eq!(lines[0].matches("f() is now g()").count(), 1, "{lines:?}");
        }
        // it can say more: a problem is opened with what had changed by then
        let more = ("x3", "a's change to m.ts may break d's m.ts", "m.ts changed on branch red: removed h(); f() is now g()");
        for list in [[told, more], [more, told]] {
            let lines = super::problems(&list, &mut vec![]);
            assert_eq!(lines.len(), 1);
            assert!(lines[0].contains("removed h()"), "{lines:?}");
        }
        assert_eq!(super::problems(&[seen], &mut vec![]), ["a's change to m.ts may break c's m.ts — m.ts changed on branch red: f() is now g() (x2)"]);
    }
}
