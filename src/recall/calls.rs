//! The calls about recalls: what one would mean (`show`), making it (`open`), how the open ones stand
//! (`list`) and ending one (`close`).

use super::*;
use crate::callers::caller;
use crate::git::{command, git};
use crate::observe::analyze_text;
use crate::params::{list as texts, ps, req, res_names, R};
use crate::replies::{plural, some};
use serde_json::{json, Value};

/// So many branches that no folder has are looked into.
const BRANCHES: usize = 300;

/// Who calls: the human (or the supervisor they run) by their own name for the log, or an agent.
fn who(engine: &Engine, p: &Value) -> Result<String, String> {
    if let Some(by) = ps(p, "by").filter(|b| is_operator(b)) {
        return Ok(by.to_string());
    }
    let me = caller(engine, p)?;
    if is_operator(&me) { crate::rpc::operator(engine, p) } else { Ok(me) }
}

/// `src/net.ts#Client.send@feat/x`: the file, the function, and the branch whose version is meant.
fn read_target(target: &str) -> (&str, Option<&str>, Option<&str>) {
    let Some((path, rest)) = target.split_once('#') else { return (target.trim(), None, None) };
    let (func, branch) = rest.split_once('@').map_or((rest, None), |(f, b)| (f, Some(b.trim())));
    let func = func.trim().trim_end_matches("()");
    (path.trim(), Some(func).filter(|f| !f.is_empty()), branch.filter(|b| !b.is_empty()))
}

/// The call as a server that sees no folders can read it: the file by its id, and the worktree whose version
/// comes first (`worktree`).
pub fn named_here(engine: &Engine, p: &Value) -> Value {
    let mut q = if p.is_object() { p.clone() } else { json!({}) };
    let Some(target) = ps(p, "resource").map(str::to_string) else { return q };
    let me = caller(engine, p).unwrap_or_default();
    let cwd = ps(p, "cwd").unwrap_or("");
    let (path, func, branch) = read_target(&target);
    let known = |id: &str| engine.read(|s| s.decisions.contains_key(id) || s.memories.contains_key(id) || s.recalls.contains_key(id));
    if !known(path) {
        let res = res_names(engine, &me, cwd, &[path.to_string()]).pop().unwrap_or_default();
        let branch = branch.map(|b| format!("@{b}")).unwrap_or_default();
        q["resource"] = json!(format!("{}#{}{branch}", res.trim_end_matches("/*"), func.unwrap_or("")));
    }
    if ps(p, "worktree").is_none() {
        let place = engine.git_info(cwd).map(|i| i.toplevel).or_else(|| engine.read(|s| s.agents.get(&me)?.worktree.clone()));
        q["worktree"] = json!(place);
    }
    q
}

/// The function that is meant, as a recall of it that nobody made yet.
pub(super) fn target(engine: &Engine, p: &Value) -> Result<Recall, String> {
    let q = named_here(engine, p);
    let said = req(&q, "resource")?;
    let (res, func, branch) = read_target(said);
    if engine.read(|s| s.decisions.contains_key(res)) {
        return Err(format!("{res} is a decision. State recalls code only: who was shown a decision is not in its log. When the human revokes it (`state rpc decision.status '{{\"id\":\"{res}\",\"status\":\"revoked\"}}'`), those whose work it governs are told at their next step."));
    }
    if engine.read(|s| s.memories.contains_key(res)) {
        return Err(format!("{res} is a note. State recalls code only: who was shown a note is not in its log. state_resolve with status=invalid marks it wrong."));
    }
    let at = ps(&q, "worktree").unwrap_or("").to_string();
    look_here(engine, res, &at);
    let versions = engine.index.read().unwrap().versions(res);
    let file = short(res);
    if versions.is_empty() {
        return Err(format!("State knows no code file {file} here. Name it from the top of the project, with the function: src/net.ts#retry"));
    }
    if versions.iter().all(|v| v.file.functions().is_none()) {
        return Err(format!("the functions of {file} are not known: the machine that has it runs a State older than recalls, or keeps its API to itself"));
    }
    let Some(func) = func else {
        let mut names: Vec<String> = versions.iter().filter_map(|v| v.file.functions()).flatten().map(|f| name(&f.name, 100)).collect();
        names.sort();
        names.dedup();
        return Err(format!("which function of {file}? Name it as {file}#name. There are: {}", some(&names, 30)));
    };
    let named = |f: &FileInfo| f.function(func).or_else(|| {
        let all: Vec<&Func> = f.functions()?.iter().filter(|f| f.last_name() == func).collect();
        if let [one] = all[..] { Some(one) } else { None }
    }).cloned();
    // (each form with the worktrees that have it)
    let mut forms: Vec<(Func, Vec<String>)> = Vec::new();
    for v in &versions {
        let Some(f) = named(&v.file) else { continue };
        match forms.iter_mut().find(|(o, _)| o.shape == f.shape && o.name == f.name) {
            Some((_, places)) => places.extend(v.places.iter().cloned()),
            None => forms.push((f, v.places.clone())),
        }
    }
    if forms.is_empty() {
        let several: BTreeSet<String> = versions.iter().filter_map(|v| v.file.functions()).flatten().filter(|f| f.last_name() == func).map(|f| f.name.clone()).collect();
        let hint = if several.is_empty() { "State knows functions and methods, not types or values".to_string() } else { format!("which one? {}", some(&several.into_iter().collect::<Vec<_>>(), 8)) };
        return Err(format!("no function {} in {file}: {hint}", name(func, 100)));
    }
    let branch_of = |place: &String| engine.read(|s| s.worktrees.get(place).map(|w| w.rev().to_string())).or_else(|| engine.git_info(&engine.real(place)).map(|i| i.branch)).unwrap_or_default();
    let chosen = match branch {
        Some(b) => forms.iter().find(|(_, places)| places.iter().any(|p| branch_of(p) == b)).ok_or_else(|| format!("no copy that State knows is on the branch {} and has that function", name(b, 100)))?,
        None => match forms.iter().find(|(_, places)| places.contains(&at)) {
            Some(here) => here,
            None if forms.len() == 1 => &forms[0],
            None => {
                let each: Vec<String> = forms.iter().map(|(f, places)| format!("one on {} (line {})", some(&places.iter().map(|p| name(&branch_of(p), 100)).collect::<Vec<_>>(), 3), f.line)).collect();
                return Err(format!("{} has several forms: {}. Say whose is wrong: {file}#{func}@branch", name(func, 100), some(&each, 5)));
            }
        },
    };
    Ok(Recall::of(res, &chosen.0))
}

/// Who asks about a file here means it as it is on the disk now, also in a folder where no agent worked yet.
fn look_here(engine: &Engine, res: &str, at: &str) {
    if engine.remote || at.is_empty() || !engine.here(at) {
        return;
    }
    let Some(info) = engine.git_info(&engine.real(at)).filter(|i| parts_of(res).is_some_and(|(repo, _)| repo == i.repo)) else { return };
    // (what is not committed there, and which branch it is on)
    engine.request_scan(&info.toplevel);
    let missed = crate::observe::index_worktree(engine, &info);
    let rel = path_of(res);
    let now = std::fs::read_to_string(Path::new(&info.root).join(rel)).ok().map(|t| crate::index::hash_hex(t.as_bytes()));
    let known = engine.index.read().unwrap().get(res, &info.toplevel).map(|f| f.hash.clone());
    let mut bodies = missed;
    if now.is_some() && now != known {
        bodies.extend(crate::observe::observe_write(engine, None, &info, rel, "git"));
    }
    if !bodies.is_empty() {
        let _ = engine.commit("git", None, bodies);
    }
}

/// `recall.show`: what a recall of a function would find, or how an open one (`r12`) stands.
pub fn show(engine: &Arc<Engine>, p: &Value) -> R {
    if let Some(r) = ps(p, "resource").and_then(|id| engine.read(|s| s.recalls.get(id).cloned())) {
        return Ok(answer(engine, &r, &survey(engine, &r, false, ASK_GIT), None));
    }
    // (who asks would be the one who recalls it)
    let r = Recall { by: who(engine, p).unwrap_or_default(), ..target(engine, p)? };
    // (one that is open already is asked about as that)
    let open = engine.read(|s| s.open_recalls(&r.resource).find(|o| same_code(o, &r)).cloned());
    let r = open.unwrap_or(r);
    Ok(answer(engine, &r, &survey(engine, &r, false, ASK_GIT), None))
}

fn same_code(a: &Recall, b: &Recall) -> bool {
    (a.print.scheme, &a.print.shape, &a.resource, &a.name) == (b.print.scheme, &b.print.shape, &b.resource, &b.name)
}

/// `recall.open`: calls it back and tells those concerned.
pub fn open(engine: &Arc<Engine>, p: &Value) -> R {
    let by = who(engine, p)?;
    let why = req(p, "text").map_err(|_| "say why, in a sentence: those concerned read it".to_string())?.trim().to_string();
    if why.chars().count() > WHY {
        return Err(format!("the reason has {} characters and at most {WHY} are told: say what is wrong with it in a sentence or two", why.chars().count()));
    }
    let r = Recall { by: by.clone(), why, created: engine.now(), ..target(engine, p)? };
    let (mut standing, mut full) = (None, None);
    let events = engine.commit_if(&by, |s| {
        standing = s.open_recalls(&r.resource).find(|o| same_code(o, &r)).cloned();
        let open = || s.recalls.values().filter(|r| r.is_open());
        full = if open().count() >= MOST_OPEN { Some(MOST_OPEN) } else { Some(MOST_OF_ONE).filter(|_| !is_operator(&by) && open().filter(|o| s.same_family(&o.by, &by)).count() >= MOST_OF_ONE) };
        if standing.is_some() || full.is_some() { vec![] } else { vec![Body::Recalled { recall: r }] }
    })?;
    if let (None, Some(n)) = (&standing, full) {
        return Err(format!("{n} recalls are open already. Close what is over first: `state recall` lists them"));
    }
    let new = events.into_iter().find_map(|e| if let Body::Recalled { recall } = e.body { Some(recall) } else { None });
    let r = standing.clone().or(new).ok_or("the recall was not recorded")?;
    // (each edit is held against it from here on, so nobody slips through while the rest is looked over)
    let found = survey(engine, &r, false, ASK_GIT);
    let told = tell(engine, &by, &r.id, &found)?;
    let r = engine.read(|s| s.recalls.get(&r.id).cloned()).unwrap_or(r);
    let mut out = answer(engine, &r, &found, Some(&told));
    out["duplicate"] = json!(standing.is_some());
    Ok(out)
}

/// `recall.close`: the human ends any, an agent its own.
pub fn close(engine: &Engine, p: &Value) -> R {
    let by = who(engine, p)?;
    let id = req(p, "id")?.to_string();
    let r = engine.read(|s| s.recalls.get(&id).cloned()).ok_or(format!("no recall {id}"))?;
    if !r.is_open() {
        return Ok(json!({"ok": true, "already": true, "text": format!("{id} was closed already.")}));
    }
    if !is_operator(&by) && !engine.read(|s| s.same_family(&r.by, &by)) {
        let label = engine.read(|s| s.agent_label(&r.by));
        let whose = if is_operator(&r.by) { "your human's recall: only they close it".to_string() } else { format!("a recall by {label}: only that session closes it, or the human") };
        return Err(format!("{id} is {whose}. If you think that it is wrong, say so with state_tell"));
    }
    let note = ps(p, "note").unwrap_or("").to_string();
    engine.commit(&by, None, vec![Body::RecallClosed { id: id.clone(), by: by.clone(), note }])?;
    Ok(json!({"ok": true, "text": format!("{id} is closed: nobody hears of {} any more.", name(&r.name, 100))}))
}

/// How it stands with those who were told.
struct Progress {
    /// their work has it no more
    clean: Vec<String>,
    left: Vec<String>,
    /// their machine does not say what is in their files now
    unknown: Vec<String>,
    unread: Vec<String>,
}

impl Progress {
    fn told(&self) -> usize {
        self.clean.len() + self.left.len() + self.unknown.len()
    }
}

fn progress(s: &State, r: &Recall, found: &Survey) -> Progress {
    let mut out = Progress { clean: vec![], left: vec![], unknown: vec![], unread: vec![] };
    for (a, parts) in r.told.iter().filter(|(a, _)| live(s, a)) {
        // (a changed copy is seen to once it was changed again)
        let stands = |p: &Part| found.all.iter().any(|f| f.is(p) && f.of == p.of && f.shape == p.shape);
        let label = s.agent_label(a);
        let hidden = |p: &Part| found.unknown.contains(&p.worktree);
        let of = if parts.iter().any(stands) { &mut out.left } else if parts.iter().any(hidden) { &mut out.unknown } else { &mut out.clean };
        of.push(label.clone());
        if !r.heard.contains(a) {
            out.unread.push(label);
        }
    }
    out
}

/// `recall.list`: the open recalls and how far each is.
pub fn list(engine: &Arc<Engine>, p: &Value) -> R {
    let repo = texts(p, "repo").pop();
    let open: Vec<Recall> = engine.read(|s| s.recalls.values().filter(|r| r.is_open() && repo.as_ref().is_none_or(|x| parts_of(&r.resource).is_some_and(|(o, _)| o == x))).cloned().collect());
    let mut lines = Vec::new();
    let mut all = Vec::new();
    // (each looks over the whole repository, mostly waiting for git)
    let looked: Vec<Survey> = std::thread::scope(|sc| {
        let part = open.len().div_ceil(4).max(1);
        let all: Vec<_> = open.chunks(part).map(|some| sc.spawn(|| some.iter().map(|r| survey(engine, r, true, ASK_GIT)).collect::<Vec<_>>())).collect();
        all.into_iter().flat_map(|t| t.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    });
    for (r, found) in open.iter().zip(looked) {
        let (line, v) = engine.read(|s| {
            let at = progress(s, r, &found);
            let ended = found.left.len();
            let mut line = format!("{} {}: {}, by {} {}", r.id, r.label(), quote(&r.why), s.agent_label(&r.by), crate::overlap::ago(engine.now() - r.created));
            if r.print.scheme != SCHEME {
                line.push_str("\n   made by another version of State, which read code in another way: recall it again");
                return (line, json!({"id": r.id, "other_scheme": true}));
            }
            line.push_str(&format!("\n   told {}, clean now {}, left {}{}", at.told(), at.clean.len(), at.left.len(), if at.left.is_empty() { String::new() } else { format!(" ({})", some(&at.left, 5)) }));
            if !at.unknown.is_empty() {
                line.push_str(&format!(", not known {} ({}): a State older than recalls runs there, or its API is kept on its machine", at.unknown.len(), some(&at.unknown, 5)));
            }
            if !at.unread.is_empty() {
                line.push_str(&format!("\n   not read yet by {}: they hear it with their next step", some(&at.unread, 5)));
            }
            let here = for_the_human(s, &found, 3);
            if !here.is_empty() {
                line.push_str(&format!("\n   nobody is there to be told of this, so it is for the human:\n     {}", here.join("\n     ")));
            }
            let over = at.left.is_empty() && here.is_empty() && found.concerned.is_empty() && !found.forms.values().any(|f| *f) && found.unknown.is_empty() && found.late.is_empty();
            if over {
                line.push_str(&format!("\n   nothing of it is left that State sees. Close it: state recall --close {}", r.id));
            }
            let v = json!({"id": r.id, "resource": r.resource, "name": r.name, "why": r.why, "by": r.by, "created": r.created, "told": at.told(), "clean": at.clean.len(), "left": at.left, "unknown": at.unknown, "unread": at.unread, "ended": ended, "main": found.main.len(), "over": over});
            (line, v)
        });
        lines.push(line);
        all.push(v);
    }
    let text = if lines.is_empty() { "No recall is open.".to_string() } else { lines.join("\n") };
    Ok(json!({"text": text, "recalls": all}))
}

/// The branches that have the function and that no folder is on: (those with this form, those with another).
fn branches_apart(engine: &Engine, r: &Recall, trees: &BTreeMap<String, Worktree>) -> (Vec<String>, Vec<String>) {
    let Some(root) = trees.values().filter(|w| !engine.remote && engine.here(&w.path)).map(|w| engine.real(&w.path)).find(|r| Path::new(r).is_dir()) else { return Default::default() };
    let there: BTreeSet<&str> = trees.values().map(|w| w.branch.as_str()).collect();
    let refs = git(&root, &["for-each-ref", "--sort=-committerdate", "--format=%(refname:short)", "refs/heads"]).unwrap_or_default();
    let apart: Vec<&str> = refs.lines().filter(|b| !there.contains(b)).take(BRANCHES).collect();
    // (one call of git for all of them)
    let ask: String = apart.iter().map(|b| format!("refs/heads/{b}:{}\n", path_of(&r.resource))).collect();
    let mut blobs: HashMap<String, Option<bool>> = HashMap::new();
    let (mut same, mut other) = (vec![], vec![]);
    for (b, line) in apart.iter().zip(fed(&root, &["cat-file", "--batch-check"], &ask).lines()) {
        let Some(blob) = line.strip_suffix(" missing").map_or_else(|| line.split(' ').next(), |_| None) else { continue };
        if blobs.len() > 60 && !blobs.contains_key(blob) {
            continue;
        }
        let has = *blobs.entry(blob.to_string()).or_insert_with(|| {
            let text = git(&root, &["cat-file", "blob", blob])?;
            let said = analyze_text(Path::new(&root), path_of(&r.resource), &text);
            let found = said.function(&r.name).map(|f| hex(f.shape) == r.print.shape);
            found
        });
        match has {
            Some(true) => same.push(b.to_string()),
            Some(false) => other.push(b.to_string()),
            None => {}
        }
    }
    (same, other)
}

/// What git says to a list it reads.
fn fed(root: &str, args: &[&str], input: &str) -> String {
    use std::io::Write;
    use std::process::Stdio;
    let Ok(mut c) = command(root).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return String::new() };
    let (stdin, input) = (c.stdin.take(), input.to_string());
    // (git answers while it reads: both pipes at once, or a long list blocks them)
    let feed = std::thread::spawn(move || stdin.map(|mut i| i.write_all(input.as_bytes())));
    let out = c.wait_with_output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    let _ = feed.join();
    out
}

impl Survey {
    fn branch(&self, place: &str) -> String {
        self.trees.get(place).map(|w| name(w.rev(), 100)).unwrap_or_else(|| name(place.rsplit('/').next().unwrap_or(place), 100))
    }
}

/// What lies where nobody is there to be told: on the base branch, and in the work of sessions that are over.
fn for_the_human(s: &State, found: &Survey, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if !found.main.is_empty() {
        let at = if found.no_base { "not written by an agent that State saw" } else { "on the main branch" };
        out.push(format!("{at}: {}", some(&found.main.iter().map(Part::says).collect::<Vec<_>>(), max)));
    }
    let mut left: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (a, p) in &found.left {
        let whose = a.as_ref().map(|a| format!("left by {}, which has ended,", s.agent_label(a))).unwrap_or_else(|| "by somebody State did not see,".into());
        left.entry((whose, found.branch(&p.worktree))).or_default().push(p.says());
    }
    out.extend(left.into_iter().map(|((whose, on), what)| format!("{whose} on {on}: {}", some(&what, max))));
    let more = out.len().saturating_sub(12);
    out.truncate(12);
    if more > 0 {
        out.push(format!("… and {more} more"));
    }
    out
}

/// What was found, for a person to read, and as data. `told`: whom the call told just now; None: it only looked.
fn answer(engine: &Engine, r: &Recall, found: &Survey, told: Option<&[String]>) -> Value {
    let (same_apart, other_apart) = branches_apart(engine, r, &found.trees);
    engine.read(|s| {
        let label = |a: &String| s.agent_label(a);
        let uncommitted = |a: &String, p: &Part| crate::overlap::unsettled(s, a, &p.file, engine.now());
        let mut t: Vec<String> = Vec::new();
        let opened = if r.id.is_empty() { String::new() } else { format!("{} ", r.id) };
        t.push(format!("{opened}{}, line {}{}", r.label(), r.line, if r.id.is_empty() { String::new() } else { format!(", recalled by {}: {}", s.agent_label(&r.by), quote(&r.why)) }));
        if let Some(c) = &r.closed {
            t.push(format!("Closed by {}.", s.agent_label(&c.by)));
        }
        if r.print.tokens < MIN_COPY {
            t.push(format!("It is short ({} tokens, under {MIN_COPY}): the same few words elsewhere are not taken for a copy of it, unless they go by its name.", r.print.tokens));
        }
        let on = |same: bool, apart: &[String]| {
            // (the main branch first)
            let base = |w: &String| found.trees.get(w).is_some_and(on_base);
            let mut all: BTreeSet<(bool, String)> = found.forms.iter().filter(|(_, f)| **f == same).map(|(w, _)| (!base(w), found.branch(w))).collect();
            all.extend(apart.iter().map(|b| (true, format!("{} (no folder)", name(b, 100)))));
            all.into_iter().map(|(_, b)| b).collect::<Vec<_>>()
        };
        let (same, other) = (on(true, &same_apart), on(false, &other_apart));
        t.push(format!("In this form on {}: {}", if same.len() == 1 { "1 branch".to_string() } else { format!("{} branches", same.len()) }, if same.is_empty() { "none that State sees".into() } else { some(&same, 8) }));
        if !other.is_empty() {
            t.push(format!("In another form (changed, or older) on {}", some(&other, 8)));
        }
        // what the caller's own have, in its folder: State leaves it to them; and all the others
        let some_of = |own: bool| -> Vec<(&String, Vec<&Part>)> {
            let all = found.concerned.iter().map(|(a, parts)| (a, parts.iter().filter(|p| made_it(s, r, a, &p.worktree) == own).collect::<Vec<_>>()));
            all.filter(|(_, parts)| !parts.is_empty()).collect()
        };
        let (mine, concerned) = (some_of(true), some_of(false));
        let row = |a: &String, parts: &Vec<&Part>| {
            let what: Vec<String> = parts.iter().map(|p| format!("{}{}", p.says(), if uncommitted(a, p) { " (not committed)" } else { "" })).collect();
            let idle = if s.agents.get(a).is_some_and(|a| a.status == "idle") { ", idle" } else { "" };
            format!("  {} on {}{idle}: {}", label(a), found.branch(&parts[0].worktree), some(&what, 4))
        };
        match (concerned.is_empty(), told) {
            (true, _) => t.push("No agent at work builds on it.".into()),
            (false, None) if r.id.is_empty() => t.push(format!("{} on it, and would be told:", if concerned.len() == 1 { "1 agent builds".into() } else { format!("{} agents build", concerned.len()) })),
            (false, None) => t.push("Has it in its work now:".into()),
            (false, Some([])) => t.push("Those concerned were told before:".into()),
            (false, Some(new)) => t.push(format!("Told {} (at the next step of each){}:", plural(new.len(), "agent"), if new.len() < concerned.len() { ", the others knew" } else { "" })),
        }
        t.extend(concerned.iter().take(40).map(|(a, parts)| row(a, parts)));
        if concerned.len() > 40 {
            t.push(format!("  … and {} more", concerned.len() - 40));
        }
        if !mine.is_empty() {
            t.push("Yours too, and State tells none of these:".into());
            t.extend(mine.iter().map(|(a, parts)| row(a, parts)));
        }
        if !found.readers.is_empty() {
            let who: Vec<String> = found.readers.iter().map(label).collect();
            t.push(format!("Read it and has nothing of it: {}. Not told; State tells one when an edit of its begins to use or copy it.", some(&who, 6)));
        }
        if !found.alike.is_empty() {
            let rows: Vec<String> = found.alike.iter().map(|(a, p, much)| format!("{} in {} on {} ({}% the same{})", name(&p.name, 100), short(&p.file), found.branch(&p.worktree), (much * 100.0) as u32, a.as_ref().map(|a| format!(", {} had not read it", label(a))).unwrap_or_default())).collect();
            t.push(format!("Looks alike, and nobody is told: {}", some(&rows, 5)));
        }
        let here = for_the_human(s, found, 6);
        if !here.is_empty() {
            t.push(format!("Nobody is there to be told of this, so it is for the human:\n  {}", here.join("\n  ")));
        }
        if !found.behind.is_empty() {
            t.push(format!("Still there from before on branches where the main one has it no more, or has it in another file: {}", some(&found.behind.iter().map(|w| found.branch(w)).collect::<Vec<_>>(), 6)));
        }
        if !found.unknown.is_empty() {
            t.push(format!("Not all is known of {}: a State older than recalls runs there, or its API is kept on its machine ({})", plural(found.unknown.len(), "folder"), some(&found.unknown.iter().map(|w| found.branch(w)).collect::<Vec<_>>(), 4)));
        }
        if !found.late.is_empty() {
            t.push(format!("Not looked at in time: whether what {} has of it is its own work. State looks again within some minutes and tells who builds on it.", some(&found.late.iter().map(label).collect::<Vec<_>>(), 6)));
        }
        t.push(match found.others {
            0 => "No other agent works here.".into(),
            1 => "1 other agent has nothing to do with it.".into(),
            n => format!("{n} other agents have nothing to do with it."),
        });
        let parts = |all: &Vec<Part>| all.iter().map(|p| json!({"file": p.file, "name": p.name, "how": p.how, "worktree": p.worktree, "says": p.says()})).collect::<Vec<_>>();
        json!({
            "text": t.join("\n"),
            "id": (!r.id.is_empty()).then_some(&r.id),
            "resource": r.resource,
            "name": r.name,
            "line": r.line,
            "tokens": r.print.tokens,
            "concerned": found.concerned.iter().map(|(a, p)| json!({"agent": a, "label": label(a), "parts": parts(p)})).collect::<Vec<_>>(),
            "told": told,
            "readers": found.readers,
            "alike": found.alike.iter().map(|(a, p, much)| json!({"agent": a, "file": p.file, "name": p.name, "worktree": p.worktree, "likeness": (much * 100.0).round() / 100.0})).collect::<Vec<_>>(),
            "main": parts(&found.main),
            "left": found.left.iter().map(|(a, p)| json!({"agent": a, "file": p.file, "name": p.name, "how": p.how, "worktree": p.worktree})).collect::<Vec<_>>(),
            "same_on": same,
            "other_on": other,
            "unknown": found.unknown,
            "late": found.late,
            "others": found.others,
        })
    })
}
