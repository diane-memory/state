//! Fast-path reactions. Pure function of (state after the event, code index, event) -> derived
//! events. No I/O, no LLM: overlap, claim violations, dependency impact, contradictory decisions,
//! invalidation of knowledge, task unblocking and routing of notifications.

use crate::api_news::{self, caught_up, late_arrival, plan_arrival, same_copy, still_waiting, TAKEN_BACK};
use crate::engine::{short, OVERLAP_WINDOW};
use crate::index::Index;
use crate::model::*;
use crate::overlap::{carries, folder, one_folder, one_party, overlap_news, same_branch, unsettled};
use crate::words::{line, name, quote, quote_to};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn notify(agent: &str, kind: &str, severity: &str, text: String, refs: Vec<String>, key: String) -> Body {
    Body::Notified {
        n: Notification { id: String::new(), agent: agent.into(), kind: kind.into(), severity: severity.into(), text, refs, created: now_ms(), acked: false, key, from: None, parts: vec![] },
    }
}

/// The same news, `by` whom: the human's (or the supervisor's they run) is shown first, as theirs.
/// So the only words in it are theirs, not the title some agent gave to what it is about.
pub(crate) fn said(by: &str, b: Body) -> Body {
    match b {
        Body::Notified { n } if is_operator(by) => Body::Notified { n: Notification { from: Some("human".into()), ..n } },
        other => other,
    }
}

/// Why someone locked something, in their words: ` ("schema change")`, or nothing.
pub(crate) fn because(reason: &str) -> String {
    because_to(reason, crate::words::SHORT)
}

pub(crate) fn because_to(reason: &str, max: usize) -> String {
    if reason.trim().is_empty() { String::new() } else { format!(" ({})", quote_to(reason, max)) }
}

pub(crate) fn conflict(key: String, kind: &str, severity: &str, title: String, detail: String, agents: Vec<String>, resources: Vec<String>, refs: Vec<String>) -> Body {
    Body::ConflictOpened {
        conflict: Conflict { id: String::new(), key, kind: kind.into(), severity: severity.into(), title, detail, agents, resources, refs, status: "open".into(), created: now_ms(), resolved_by: None, resolution: None, resolved_at: None, check: None },
    }
}

/// "A, B, C and 4 more": a list of agents that stays one short line however many there are.
pub(crate) fn few(names: &[String]) -> String {
    crate::replies::first(names, 3, ", ")
}

/// The same of files.
pub(crate) fn few_files<'a>(files: impl IntoIterator<Item = &'a String>) -> String {
    few(&files.into_iter().map(|f| short(f)).collect::<Vec<_>>())
}

/// What to tell an agent whose branch no longer merges into its base.
pub fn diverged(wt: &Worktree) -> String {
    let files: Vec<String> = wt.trial.iter().flat_map(|t| &t.files).map(|f| name(f, 200)).collect();
    // the agent may not be the one who decides when to commit or merge: say what is true and what
    // settles it, not "do it now"
    let dirty = if wt.dirty.is_empty() { "" } else { ", once your work is committed" };
    format!("Branch {} does not merge cleanly into {}: both changed the same lines of {}. {} settles it{dirty}, and it is easiest while the change is fresh. If committing or merging is not yours to decide, tell your human; leave others' changes alone.", name(&wt.branch, 100), name(&wt.base, 100), few(&files), code(&format!("git merge {}", wt.base), 120))
}

pub(crate) fn live(s: &State, agent: &str) -> bool {
    // humans and supervisors are not sessions, but their locks and messages are always current
    is_operator(agent) || s.session_open(agent)
}

pub fn is_operator(id: &str) -> bool {
    id == "human" || id.starts_with("human ") || id.starts_with("supervisor")
}

/// A file nobody has committed that is not code (a task note, a scratch file): each worktree has
/// its own, so copies on several branches are not a merge conflict.
fn private_file(s: &State, res: &str) -> bool {
    let Some(rel) = res.strip_prefix("file:").and_then(|r| r.split_once('/')).map(|x| x.1) else { return false };
    if crate::analyze::is_code(rel) {
        return false;
    }
    let mut seen = false;
    for w in s.worktrees.values() {
        if let Some(d) = w.dirty.iter().find(|d| d.path == rel) {
            if d.status != "??" {
                return false;
            }
            seen = true;
        }
    }
    seen
}

pub(crate) fn branch_of(s: &State, wt: Option<&str>) -> String {
    wt.and_then(|w| s.worktrees.get(w).map(|x| format!("on branch {}", name(&x.branch, 100))).or_else(|| Some(wt_name(w)))).unwrap_or_default()
}

fn pair(a: &str, b: &str) -> (String, String) {
    if a < b {
        (a.to_string(), b.to_string())
    } else {
        (b.to_string(), a.to_string())
    }
}

/// Agents whose current work involves `res`, at `now`: they read or edited it since `since`,
/// they hold a live claim on it (not one whose lease ran out, though the tick hasn't freed it
/// yet), or they plan to change it: they said so and it still stands (not replaced), or hold a task
/// that names it, and their session hasn't gone quiet (idle, with no subagent at work, or ended).
pub fn agents_on(s: &State, res: &str, since: Ms, now: Ms) -> BTreeMap<String, &'static str> {
    linked(s, res, since, now, true)
}

/// Those of them who change it or are about to. An agent reads a file before it plans to change it,
/// and `link` names one link, of these two the read: whoever asks about changes would take it for a
/// reader and keep silent.
pub fn changers_on(s: &State, res: &str, since: Ms, now: Ms) -> BTreeMap<String, &'static str> {
    linked(s, res, since, now, false)
}

fn linked(s: &State, res: &str, since: Ms, now: Ms, readers: bool) -> BTreeMap<String, &'static str> {
    use crate::routing::{holds, link, plans, Claimed};
    // who may be on it: who touched it, who holds a claim, a session with a stated plan
    let touches = s.touches.get(res);
    let claims: Vec<Claimed> = s.claims.values().map(|c| Claimed { holder: &c.agent, resource: &c.resource, expires: c.expires }).collect();
    let mut who: BTreeSet<&str> = touches.into_iter().flat_map(|t| t.keys()).map(String::as_str).collect();
    who.extend(claims.iter().map(|c| c.holder));
    who.extend(s.agents.values().filter(|a| a.status != "ended" && a.intention.is_some()).map(|a| a.id.as_str()));
    let held: Vec<(&str, &str)> = s.tasks.values().filter(|t| t.status == "claimed").filter_map(|t| t.holder().map(|h| (h, t))).flat_map(|(h, t)| t.resources.iter().filter(|r| *r == res && by_name(r)).map(move |r| (h, r.as_str()))).collect();
    who.extend(held.iter().map(|(h, _)| *h));
    // a lead that waits for its subagents is still at work
    let waits = |g: &Agent| g.status == "idle" && !g.is_subagent() && s.agents.values().any(|x| x.is_subagent() && x.status == "active" && x.kind == g.kind && x.family() == g.family());
    let mut out = BTreeMap::new();
    for a in who {
        let t = touches.and_then(|t| t.get(a));
        let agent = s.agents.get(a);
        let mut plan: Vec<&str> = agent.and_then(|g| g.intention.as_ref()).map(|i| i.resources.iter().map(String::as_str).collect()).unwrap_or_default();
        plan.extend(held.iter().filter(|(h, _)| *h == a).map(|(_, r)| *r));
        let planned = plans(&plan, res);
        let how = link(
            holds(&claims, a, res, now),
            t.map(|t| t.last_write).unwrap_or(Ms::MIN),
            t.map(|t| t.last_read).filter(|_| readers).unwrap_or(Ms::MIN),
            since,
            agent.map(|g| g.status == "active" || planned && waits(g)).unwrap_or(false),
            planned,
        );
        if !how.is_empty() && live(s, a) {
            out.insert(a.to_string(), how);
        }
    }
    out
}

/// Is what `by` says about no file in particular meant for `a` too? They work in one repository or,
/// outside any, in one folder or a folder inside it. The human speaks to everyone.
pub fn together(s: &State, by: &str, a: &Agent) -> bool {
    if is_operator(by) {
        return true;
    }
    s.agents.get(by).map_or(a.repo.is_none(), |by| crate::company::beside(by, a))
}

/// The same for two authors. Whoever State does not know, or no longer, counts as one of them.
pub fn colleagues(s: &State, one: &str, other: &str) -> bool {
    is_operator(one) || !s.agents.contains_key(one) || s.agents.get(other).is_none_or(|a| together(s, one, a))
}

/// Whom a decision concerns: the agents whose work it governs. One that names no files concerns
/// everyone its author works with; a human's, everyone.
fn audience(s: &State, idx: &Index, d: &Decision, now: Ms) -> BTreeSet<String> {
    let mut who: BTreeSet<String> = BTreeSet::new();
    if d.scope.is_empty() {
        who.extend(s.active_agents().filter(|a| together(s, &d.by, a)).map(|a| a.id.clone()));
    } else {
        for r in &d.scope {
            let mut around: BTreeSet<String> = idx.dependents(r).into_iter().map(|x| x.resource).collect();
            around.extend(idx.dependencies(r).into_iter().map(|x| x.resource));
            around.insert(r.clone());
            for x in around {
                // on the decided file itself anyone counts; around it, only those changing code
                let on = if x == *r { agents_on } else { changers_on };
                who.extend(on(s, &x, now - OVERLAP_WINDOW, now).into_keys());
            }
        }
    }
    who.retain(|a| !is_operator(a));
    who
}

/// What the author of `mine` hears when `other` chose differently on one topic: whose is whose,
/// and what settles it, without saying who is right.
fn disagree(s: &State, mine: &Decision, other: &Decision, topic: &str) -> String {
    let (m, o, topic) = (format!("{} {}", mine.id, quote(&mine.title)), format!("{} {}", other.id, quote(&other.title)), quote(topic));
    if mine.by == other.by {
        format!("Your decisions {o} and {m} disagree on {topic}. If the newer one stands, close the older: state_decide with the same title and supersedes={}.", other.id)
    } else if is_operator(&other.by) && !is_operator(&mine.by) {
        format!("Your human decided {o}; your decision {m} says otherwise on {topic}. Theirs stands until they change it: close yours (state_decide with the title of theirs and supersedes={}), or ask them with state_tell (to: \"human\").", mine.id)
    } else {
        format!("Your decision {m} and {o} by {} disagree on {topic}. Agree with them (state_tell) which one stands, then close the other. Yours: state_decide with its title and supersedes={}. Theirs: with their title and supersedes={}.", s.agent_label(&other.by), other.id, mine.id)
    }
}

/// A task leaves an agent that is gone: anyone can claim it. One it marked blocked stays marked,
/// with the note that says why.
pub(crate) fn given_back(t: &Task, why: String) -> Body {
    let (status, note) = if t.status == "blocked" { (None, format!("nobody holds it now: {why}")) } else { (Some("open".into()), format!("reopened: {why}")) };
    Body::TaskChanged { id: t.id.clone(), status, assignee: Some(String::new()), note: Some(note), edit: None, by: "system".into() }
}

pub(crate) fn by_name(resource: &str) -> bool {
    resource.starts_with("file:") && !resource.ends_with('*')
}

/// So many files of one commit are looked at for what builds on them elsewhere.
const COMMIT_FILES: usize = 50;

pub fn react(s: &State, idx: &Index, ev: &Event) -> Vec<Body> {
    let now = ev.ts;
    let mut out = Vec::new();
    match &ev.body {
        // git brought the file in line with a commit (a pull, a rebase, a checkout): the worktree
        // caught up with others' work, nobody edited anything
        Body::Touched { via, resource, worktree, .. } if via == "sync" => caught_up(s, idx, resource, worktree.as_deref(), &mut out),
        Body::Touched { agent, resource, action, file, worktree, recalled, .. } => {
            touched(s, idx, now, agent, resource, action, file.as_ref(), worktree.as_deref(), &mut out);
            crate::recall::met(s, agent, recalled, &mut out);
        }
        Body::RecallClosed { id, .. } => crate::recall::over(s, id, &mut out),
        Body::ConflictChecked { id, agent, verdict, evidence } => api_news::checked(s, idx, id, agent, verdict, evidence, &mut out),
        Body::ContractChanged { agent, resource, .. } => {
            api_news::changed(s, idx, ev, &mut out);
            if let Some(a) = agent {
                crate::builton::edited(s, idx, now, a, resource, &mut out);
            }
        }
        Body::MemoryStored { memory } => noted(s, now, memory, &mut out),
        Body::ClaimAcquired { claim } => {
            claimed(s, now, claim, &mut out);
            crate::builton::tell(s, idx, now, &claim.agent, &claim.resource, &mut out);
        }
        Body::Intention { agent, text, resources, source, .. } if !resources.is_empty() && !text.is_empty() => planned(s, idx, now, agent, text, resources, source == "declared", &mut out),
        Body::DecisionRecorded { decision } => decided(s, idx, now, decision, &mut out),
        Body::DecisionStatus { id, status, by } if status != "active" => no_longer_holds(s, idx, now, &ev.actor, id, status, by.as_ref(), &mut out),
        Body::TaskCreated { task } => {
            if let Some(a) = &task.assignee {
                if a != &task.created_by {
                    let more = if task.detail.is_empty() && task.note.is_none() { "" } else { " state_task action=get has its full text." };
                    out.push(said(&task.created_by, notify(a, "task", "info", format!("{} assigned you a task: {} ({}).{more}", s.agent_label(&task.created_by), quote(&task.title), task.id), vec![task.id.clone()], format!("task:{}", task.id))));
                }
            }
        }
        Body::TaskChanged { id, status, by, .. } => {
            if let (Some("claimed"), Some(t)) = (status.as_deref(), s.tasks.get(id)) {
                if let Some(h) = t.holder() {
                    plan_arrival(s, idx, h, &t.resources, now, &mut out);
                    t.resources.iter().for_each(|r| crate::builton::tell(s, idx, now, h, r, &mut out));
                }
            }
            told_of_its_task(s, ev, &mut out);
            match status.as_deref() {
                Some("done") => unblocked(s, id, by, &mut out),
                Some("cancelled") => broken_dependencies(s, id, by, &mut out),
                _ => {}
            }
        }
        Body::Note { from, to, text, .. } => written(s, ev, from, to.as_ref(), text, &mut out),
        Body::ClaimReleased { id, by, reason, .. } if reason != "renewed" => released(s, now, id, by, reason, &mut out),
        Body::ClaimBlocked { agent, claim, .. } => refused(s, now, agent, claim, &mut out),
        Body::AgentState { agent, status } if status == "ended" => {
            ended(s, agent, &mut out);
            crate::remains::on_leaving(s, now, agent, &mut out);
            crate::groundwork::on_leaving(s, idx, now, agent, &mut out);
        }
        Body::AgentControl { agent, paused, by, reason } => {
            let from = if is_operator(by) { "your human".to_string() } else { s.agent_label(by) };
            let (kind, text) = if *paused {
                ("paused", format!("Paused by {from}{}. Do not change files until you are resumed: finish your current thought, report where you are, and wait.", because(reason)))
            } else {
                ("resumed", format!("Resumed by {from}{}. You can continue.", because(reason)))
            };
            let n = notify(agent, kind, "high", text, vec![], format!("pause:{agent}"));
            out.push(said(by, n));
        }
        Body::Commit { commit } => {
            crate::groundwork::committed(s, idx, now, commit, &mut out);
            // (each was looked at when it was edited: a commit of a thousand files is none to look at again)
            for (a, f) in commit.agent.iter().flat_map(|a| commit.files.iter().take(COMMIT_FILES).map(move |f| (a, f))) {
                crate::builton::edited(s, idx, now, a, &crate::index::file_res(&commit.repo, f), &mut out);
            }
        }
        Body::WorktreeState { wt } => {
            still_waiting(s, wt, &mut out);
            merges(s, wt, &mut out);
        }
        // (whoever knew of the change hears that it was taken back, which says it all)
        Body::ConflictResolved { id, note, .. } if note == TAKEN_BACK => unchecked(s, id, &mut out),
        Body::ConflictResolved { id, by, note } => closed(s, id, by, note, &mut out),
        _ => {}
    }
    out
}

/// A text of State's, cut to `n` characters. What was cut inside a quotation is closed, or the text
/// after it would read as the quoted words.
pub fn clip(s: &str, n: usize) -> String {
    let mut out = line(s, n);
    if out.ends_with('…') {
        let mut open = None;
        for c in out.chars().filter(|c| matches!(c, '"' | '`')) {
            open = if open == Some(c) { None } else { open.or(Some(c)) };
        }
        out.extend(open);
    }
    out
}

/// A line of code or a command, between backticks, with none inside.
pub(crate) fn code(s: &str, n: usize) -> String {
    format!("`{}`", line(s, n).replace('`', "'"))
}

fn wt_name(p: &str) -> String {
    std::path::Path::new(p).file_name().and_then(|s| s.to_str()).map(|s| format!("in {}", name(s, 100))).unwrap_or_default()
}

/// `agent` read or changed a file: whose work that meets, and what changed lately in what it builds on.
#[allow(clippy::too_many_arguments)]
fn touched(s: &State, idx: &Index, now: Ms, agent: &String, resource: &String, action: &str, file: Option<&FileVer>, worktree: Option<&str>, out: &mut Vec<Body>) {
    if action != "read" {
        caught_up(s, idx, resource, worktree, out);
        api_news::moved_here(s, idx, resource, worktree, out);
        if action == "write" {
            same_migration(s, now, agent, resource, out);
        }
        overlapping(s, now, agent, resource, file, out);
        if !private_file(s, resource) {
            crate::remains::left_in(s, now, agent, resource, out);
        }
        locked_by_another(s, agent, resource, out);
        outdated_readers(s, now, agent, resource, out);
        // (a dependency conflict is not closed by an edit alone: the machine that has the file checks
        // it against the change, `Body::ConflictChecked`)
    }
    // the agent now works on something whose dependency already changed elsewhere: the order of
    // events must not matter
    late_arrival(s, idx, agent, resource, if action == "read" { "read" } else { "edits" }, now, out);
    crate::groundwork::touched(s, idx, now, agent, resource, out);
    match action {
        "read" => crate::builton::read(s, idx, now, agent, resource, out),
        _ => crate::builton::edited(s, idx, now, agent, resource, out),
    }
}

/// Two new migrations with one number: git keeps both files, so nothing conflicts and the numbers
/// collide on main. (An "edit" is of one that is there already, and a file the other has renamed since
/// holds its number no more.)
fn same_migration(s: &State, now: Ms, agent: &String, resource: &String, out: &mut Vec<Body>) {
    let Some((dir, num, name)) = migration(resource) else { return };
    let there = |o: &str, r: &str| s.files.get(r).zip(folder(s, o, r)).map(|(m, w)| m.contains_key(w)).unwrap_or(false);
    let taken: Vec<(String, String)> = s
        .touches
        .range(lock_key(resource).to_string()..)
        .take_while(|(r, _)| r.starts_with(lock_key(resource)))
        .filter(|(r, _)| migration(r).map(|(d, n, other)| d == dir && n == num && other != name).unwrap_or(false))
        .flat_map(|(r, ts)| ts.iter().filter(|(o, t)| !one_party(s, agent, folder(s, agent, resource), o, folder(s, o, r)) && live(s, o) && t.last_write >= now - OVERLAP_WINDOW && there(o, r)).map(move |(o, _)| (o.clone(), r.clone())))
        .collect();
    for (o, r) in taken {
        let theirs = migration(&r).map(|x| x.2).unwrap_or_default();
        out.push(notify(agent, "migration_number", "high", format!("{} also created migration {num} ({theirs}), so two migrations would share that number. Renumber yours ({name}) to the next number that is free on main and in their copy, after pulling.", s.agent_label(&o)), vec![resource.clone(), r.clone()], format!("mig:{dir}:{num}:{agent}")));
        out.push(notify(&o, "migration_number", "info", format!("{} also created migration {num} ({name}); they were told to renumber theirs. Keep yours ({theirs}).", s.agent_label(agent)), vec![resource.clone(), r.clone()], format!("mig:{dir}:{num}:{o}")));
    }
}

/// Two agents edit one file, in one folder or, more often, in worktrees of their own. One problem per
/// file however many agents pile in: pairs would grow quadratically.
fn overlapping(s: &State, now: Ms, agent: &String, resource: &String, file: Option<&FileVer>, out: &mut Vec<Body>) {
    if private_file(s, resource) {
        return;
    }
    // the same text on both branches merges cleanly: not a conflict
    // (in one folder there is no second copy to compare)
    let theirs = |o: &str| s.files.get(resource)?.get(folder(s, o, resource)?);
    let same_text = |o: &str| !one_folder(s, agent, o, resource) && file.zip(theirs(o)).is_some_and(|(f, t)| f.hash == t.hash);
    let mine = folder(s, agent, resource);
    let others: Vec<&String> = s.touches.get(resource).into_iter().flatten().filter(|(o, t)| {
        let recent = *o != agent && t.last_write >= now - OVERLAP_WINDOW && live(s, o);
        let there = || if one_folder(s, agent, o, resource) { unsettled(s, o, resource, now) } else { carries(s, o, resource, now, same_branch(s, agent, &[o])) };
        recent && !one_party(s, agent, mine, o, folder(s, o, resource)) && !same_text(o) && there()
    }).map(|(o, _)| o).collect();
    if others.is_empty() {
        return;
    }
    let key = format!("overlap:{resource}");
    let tell = |to: &String, others: &[&String]| {
        let (sev, text) = overlap_news(s, to, others, resource);
        notify(to, "overlap", sev, text, vec![resource.clone()], format!("c:{key}"))
    };
    match s.open_conflict_by_key(&key) {
        Some(c) if c.agents.contains(agent) => {}
        Some(c) => {
            out.push(Body::ConflictJoined { id: c.id.clone(), agent: agent.clone() });
            out.push(tell(agent, &others));
            // (that one more changes it in a copy of its own is nothing new to those
            // who know that others do; in one folder each edit is)
            let knows = |o: &String| c.agents.iter().any(|x| x != o && !one_folder(s, x, o, resource));
            out.extend(c.agents.iter().filter(|o| live(s, o) && (one_folder(s, agent, o, resource) || !knows(o))).map(|o| tell(o, &[agent])));
        }
        None => {
            let agents: Vec<String> = std::iter::once(agent).chain(others.iter().copied()).cloned().collect();
            let (sev, title, detail) = if others.iter().all(|o| one_folder(s, agent, o, resource)) {
                // one folder, one copy of the file: the risk is overwriting, not merging
                let them: Vec<String> = others.iter().map(|o| s.agent_label(o)).collect();
                ("warn", format!("Two sessions edit {} in the same folder", short(resource)), format!("{} and {} share one copy of this file, so each can overwrite the other's edit or commit it as their own. This clears when only one is still editing.", few(&them), s.agent_label(agent)))
            } else if same_branch(s, agent, &others) {
                // copies of one branch rebase onto each other: news, not a problem
                ("info", format!("Same file changed in several copies of one branch: {}", short(resource)), "Each pulls (git pull --rebase) before pushing; git combines changes to different lines.".to_string())
            } else {
                ("warn", format!("Same file changed on several branches: {}", short(resource)), "Git combines changes to different lines; changes to the same lines will conflict in the merge.".to_string())
            };
            out.push(conflict(key.clone(), "overlap", sev, title, detail, agents, vec![resource.clone()], vec![]));
            out.push(tell(agent, &others));
            out.extend(others.iter().map(|o| tell(o, &[agent])));
        }
    }
}

/// An edit of something that another agent has locked.
fn locked_by_another(s: &State, agent: &String, resource: &String, out: &mut Vec<Body>) {
    let me = s.agent_label(agent);
    for c in s.claims.values() {
        if c.agent == *agent || s.same_family(agent, &c.agent) || !crate::model::lock_binds(c, resource) || !lock_covers(&c.resource, resource) || !live(s, &c.agent) {
            continue;
        }
        let key = format!("claim:{}:{agent}", c.id);
        if s.open_conflict_by_key(&key).is_some() {
            continue;
        }
        let owner = s.agent_label(&c.agent);
        out.push(conflict(key.clone(), "claim_violation", "high", format!("{me} edited {}, which {owner} locked", short(resource)), format!("Locked because: {}", if c.reason.is_empty() { "no reason given".into() } else { quote(&c.reason) }), vec![agent.clone(), c.agent.clone()], vec![resource.clone()], vec![c.id.clone()]));
        if !is_operator(&c.agent) {
            out.push(notify(&c.agent, "claim_violation", "high", format!("{me} edited {}, which you locked{}.", short(resource), because(&c.reason)), vec![resource.clone(), c.id.clone()], format!("c:{key}")));
        }
        out.push(notify(agent, "claim_violation", "high", format!("{} is locked by {owner}{}. Undo your edit or ask them first.", short(resource), because(&c.reason)), vec![resource.clone(), c.id.clone()], format!("c:{key}")));
    }
}

/// Whoever read this file before it changed holds an outdated view (news of its API says so too, and
/// more: `contract_notice` takes this one back). Said once until they read it again, and not to Claude
/// Code, which says so by itself.
fn outdated_readers(s: &State, now: Ms, agent: &String, resource: &String, out: &mut Vec<Body>) {
    let Some(ts) = s.touches.get(resource) else { return };
    let key = format!("file:{resource}");
    // (looked up once, however many readers: a log of weeks holds many notifications)
    let mut told: Option<Vec<&Notification>> = None;
    for (other, t) in ts {
        if other == agent || !live(s, other) || t.last_read == 0 || t.last_read < now - OVERLAP_WINDOW || t.last_write >= t.last_read || s.agents.get(other).is_some_and(|a| a.kind == "claude") {
            continue;
        }
        // an edit in another worktree does not change the reader's copy: that is a
        // merge question, which the overlap and contract notices cover
        let wt = |a: &str| s.agents.get(a).and_then(|x| x.worktree.clone());
        if let (Some(mine), Some(theirs)) = (wt(agent), wt(other)) {
            if mine != theirs {
                continue;
            }
        }
        let told = told.get_or_insert_with(|| s.notifications.values().filter(|n| n.key == key).collect());
        if told.iter().any(|n| n.agent == *other && n.created > t.last_read)
            || s.changes_of(resource).any(|cc| same_copy(s, cc, other) && s.undelivered(other, &cc.key(resource)).is_some())
        {
            continue;
        }
        let place = branch_of(s, s.agents.get(agent).and_then(|a| a.worktree.as_deref()));
        out.push(notify(other, "changed", "info", format!("{} changed since you read it: {} edited it {place}.", short(resource), s.agent_label(agent)), vec![resource.clone()], key.clone()));
    }
}

/// A note was written: whoever works on what it is about hears of it, once.
fn noted(s: &State, now: Ms, m: &Memory, out: &mut Vec<Body>) {
    // a note written against a contract that has since changed elsewhere is born stale
    for a in &m.anchors {
        if let Some(cc) = s.contract_changes.get(&a.resource) {
            if a.contract.is_some() && cc.contract != a.contract && crate::analyze::comparable(&a.contract, &cc.contract) && cc.agent.as_ref() != m.provenance.first() {
                let by = cc.agent.as_deref().map(|x| s.agent_label(x)).unwrap_or("someone".into());
                out.push(Body::MemoryStatus { id: m.id.clone(), status: "stale".into(), reason: format!("{by} changed the public API of {}", short(&a.resource)), anchors: None });
                break;
            }
        }
    }
    // who works on what the note is about hears of it, once
    let Some(by) = m.provenance.first() else { return };
    let mut told: BTreeMap<String, &str> = BTreeMap::new();
    for a in &m.anchors {
        for who in agents_on(s, &a.resource, now - OVERLAP_WINDOW, now).into_keys() {
            if !is_operator(&who) && !s.same_family(by, &who) {
                told.entry(who).or_insert(&a.resource);
            }
        }
    }
    for (a, res) in told {
        let rest = if m.body.is_empty() { String::new() } else { format!(" state_recall {} has the text.", m.id) };
        out.push(notify(&a, "memory", "info", format!("{} noted about {}: {} ({}).{rest}", s.agent_label(by), short(res), quote(&m.title), m.id), vec![m.id.clone(), res.to_string()], format!("memory:{}", m.id)));
    }
}

/// A lock or a claim was taken: whose locks and edits it meets.
fn claimed(s: &State, now: Ms, claim: &Claim, out: &mut Vec<Body>) {
    let me = s.agent_label(&claim.agent);
    // a claim on code says who works there and keeps nobody out: news, not a lock
    let locks = crate::model::locks(claim);
    let mut told = BTreeSet::new();
    // (said once: agents claim the same file again and again while they work)
    let heard = |a: &str, text: &str| s.notifications.values().any(|n| n.kind == "claimed" && n.agent == a && n.text == text && n.created >= now - OVERLAP_WINDOW);
    for o in s.claims.values() {
        if o.id == claim.id || o.agent == claim.agent || !patterns_overlap(lock_key(&o.resource), lock_key(&claim.resource)) || (o.mode != "exclusive" && claim.mode != "exclusive") {
            continue;
        }
        if !locks && !crate::model::locks(o) {
            if !s.same_family(&o.agent, &claim.agent) && told.insert(o.agent.clone()) {
                let text = format!("{me} works on {} too{}.", short(&claim.resource), because(&claim.reason));
                if !heard(&o.agent, &text) {
                    out.push(notify(&o.agent, "claimed", "info", text, vec![claim.id.clone()], format!("claimed:{}", claim.id)));
                }
            }
            continue;
        }
        let (a, b) = pair(&o.id, &claim.id);
        let key = format!("claims:{a}:{b}");
        if s.open_conflict_by_key(&key).is_none() {
            out.push(conflict(key.clone(), "claim_overlap", "warn", format!("Two locks on {}", short(&claim.resource)), format!("{} ({}) vs {} ({})", me, claim.mode, s.agent_label(&o.agent), o.mode), vec![claim.agent.clone(), o.agent.clone()], vec![claim.resource.clone(), o.resource.clone()], vec![claim.id.clone(), o.id.clone()]));
            out.push(notify(&o.agent, "claim_overlap", "warn", format!("{me} locked {} ({}), which overlaps your lock on {}.", short(&claim.resource), claim.mode, short(&o.resource)), vec![claim.id.clone()], format!("c:{key}")));
        }
    }
    if claim.mode == "exclusive" {
        for (res, ts) in &s.touches {
            if !lock_covers(&claim.resource, res) {
                continue;
            }
            for (a, t) in ts {
                // (who knows that others change the file learns nothing from a claim on code)
                let knows = || !locks && s.open_conflict_by_key(&format!("overlap:{res}")).is_some_and(|c| c.agents.contains(a));
                if *a != claim.agent && !knows() && t.last_write >= now - OVERLAP_WINDOW && live(s, a) && told.insert(a.clone()) {
                    let (severity, text) = match locks {
                        true => ("warn", format!("{me} locked {}{}. You edited {} recently — coordinate before you continue.", short(&claim.resource), because(&claim.reason), short(res))),
                        false => ("info", format!("{me} works on {}{}, which you edited recently.", short(res), because(&claim.reason))),
                    };
                    if locks || !heard(a, &text) {
                        out.push(notify(a, "claimed", severity, text, vec![claim.id.clone()], format!("claimed:{}", claim.id)));
                    }
                }
            }
        }
    }
}

/// An agent said what it will change (`declared`), or its prompt names files: who else is on them.
#[allow(clippy::too_many_arguments)]
fn planned(s: &State, idx: &Index, now: Ms, agent: &str, text: &str, resources: &[String], declared: bool, out: &mut Vec<Body>) {
    plan_arrival(s, idx, agent, resources, now, out);
    if declared {
        crate::groundwork::arrives(s, idx, now, agent, out);
    }
    let me = s.agent_label(agent);
    let mut told = BTreeSet::new();
    for r in resources {
        if declared && !private_file(s, r) {
            crate::remains::left_in(s, now, agent, r, out);
        }
        if declared {
            crate::builton::tell(s, idx, now, agent, r, out);
        }
        // who else is on this file, grouped: one line for the announcer, however many
        let mut elsewhere = false;
        // (a claim on code locks nothing)
        let claimed = if crate::model::serial(r) { "locked" } else { "claimed" };
        let claimed_it = format!("{claimed} it");
        let mut on: [(&str, Vec<String>); 3] = [("editing it", vec![]), (&claimed_it, vec![]), ("plan to change it", vec![])];
        // (who only read it is no reason to hold back, and has none)
        for (other, how) in changers_on(s, r, now - OVERLAP_WINDOW, now) {
            if other == *agent || s.same_family(agent, &other) || private_file(s, r) {
                continue;
            }
            let you = match how {
                "edits" => "are editing",
                "claims" => claimed,
                _ => "plan to change",
            };
            // (a prompt that names a file is no plan yet)
            if declared && told.insert(other.clone()) {
                out.push(notify(&other, "intention", "info", format!("{me} is about to work on {} (you {you} it): {}", short(r), quote_to(text, 120)), vec![r.clone()], format!("intent:{agent}:{other}")));
            }
            let slot = match how { "edits" => 0, "claims" => 1, _ => 2 };
            elsewhere |= !one_folder(s, agent, &other, r);
            if !on[slot].1.contains(&s.agent_label(&other)) {
                on[slot].1.push(s.agent_label(&other));
            }
        }
        let parts: Vec<String> = on.iter().filter(|(_, who)| !who.is_empty()).map(|(what, who)| format!("{} {what}", few(who))).collect();
        if !parts.is_empty() {
            out.push(notify(agent, "intention", "info", format!("Others on {}: {}. {}", short(r), parts.join("; "), if elsewhere { "Pull before you push." } else { "They work in this same folder: tell them (state_tell) if you change something they rely on." }), vec![r.clone()], format!("intent-on:{agent}:{r}")));
        }
    }
}

/// The agents that State told a word of the human which says all that this decision says.
fn heard_from_the_human<'a>(s: &'a State, now: Ms, d: &Decision) -> BTreeSet<&'a String> {
    // (many were told the same: each text is read once)
    let mut says: BTreeMap<&str, bool> = BTreeMap::new();
    let words = s.notifications.values().filter(|n| n.from.as_deref() == Some("human") && n.created > now - crate::housekeeping::DAY);
    words.filter(|n| {
        // (State's own words around it are none of the human's: `Your human writes: "…"`, and what
        // follows the quotation is about the one it is told to)
        let word = n.text.rfind('"').map_or(n.text.as_str(), |end| &n.text[..end]);
        let word = word.split_once(" writes: \"").map_or(word, |x| x.1);
        *says.entry(word).or_insert_with(|| crate::agree::says_no_more(&crate::agree::Statement { title: word, choice: "", why: "", scope: &[] }, &d.statement()))
    }).map(|n| &n.agent).collect()
}

/// Whether State told everybody whom this decision would concern the same as a word of the human.
pub(crate) fn all_heard_it(s: &State, idx: &Index, d: &Decision) -> bool {
    let now = now_ms();
    let heard = heard_from_the_human(s, now, d);
    !heard.is_empty() && audience(s, idx, d, now).iter().all(|a| s.same_family(a, &d.by) || heard.contains(a))
}

/// A decision was made: whoever chose otherwise on the topic hears that the two disagree, and the
/// agents it concerns hear of it.
fn decided(s: &State, idx: &Index, now: Ms, d: &Decision, out: &mut Vec<Body>) {
    if let Some(x) = &d.supersedes {
        if s.decisions.get(x).map(|o| o.status == "active").unwrap_or(false) {
            out.push(Body::DecisionStatus { id: x.clone(), status: "superseded".into(), by: Some(d.id.clone()) });
        }
    }
    let mut told: BTreeSet<&String> = BTreeSet::from([&d.by]);
    if let Some(topic) = &d.topic {
        for o in s.decisions.values() {
            if o.id == d.id || o.status != "active" || o.topic.as_ref() != Some(topic) || Some(&o.id) == d.supersedes.as_ref() {
                continue;
            }
            // two projects may choose differently, unless both decide on one thing
            if !colleagues(s, &o.by, &d.by) && !o.scope.iter().any(|r| d.scope.contains(r)) {
                continue;
            }
            let (Some(theirs), Some(choice)) = (&o.choice, &d.choice) else { continue };
            if crate::memory::same(theirs, choice) || crate::agree::go_together(&o.statement(), &d.statement()) {
                continue;
            }
            let key = format!("contra:{}:{}", o.id, d.id);
            out.push(conflict(key.clone(), "contradiction", "high", format!("Decisions disagree on {}", quote_to(topic, 80)), format!("{} vs {}", quote(&o.title), quote(&d.title)), vec![o.by.clone(), d.by.clone()], d.scope.clone(), vec![o.id.clone(), d.id.clone()]));
            for (mine, other) in [(o, d), (d, o)] {
                if live(s, &mine.by) && !(mine.id == o.id && o.by == d.by) {
                    out.push(notify(&mine.by, "contradiction", "high", disagree(s, mine, other, topic), vec![o.id.clone(), d.id.clone()], format!("c:{key}")));
                    // it names the new decision: that is not news a second time
                    told.insert(&mine.by);
                }
            }
        }
    }
    // (nor is what the human told them)
    let heard = if is_operator(&d.by) { BTreeSet::new() } else { heard_from_the_human(s, now, d) };
    told.extend(heard);
    // a human's decision changes work already under way: it goes out on the next step;
    // an agent's waits for the others' next digest
    let sev = if is_operator(&d.by) { "high" } else { "info" };
    // the author of the decision this one replaces hears that instead
    let old = d.supersedes.as_ref().and_then(|x| s.decisions.get(x)).filter(|o| o.status == "active");
    told.extend(old.map(|o| &o.by));
    let instead = old.map(|o| format!(", in place of {} {}", o.id, crate::words::quote_to(&o.title, 80))).unwrap_or_default();
    for a in audience(s, idx, d, now) {
        if !told.contains(&a) {
            let why = if d.rationale.is_empty() { String::new() } else { format!(" (why: {})", crate::words::quote_to(&d.rationale, if is_operator(&d.by) { crate::words::SHORT } else { 160 })) };
            let text = if is_operator(&d.by) { format!("Your human decided: {} ({}){instead}{why}. It applies to work already done and under way, yours included.", quote(&d.title), d.id) } else { format!("New decision by {}: {} ({}){instead}{why}", s.agent_label(&d.by), quote(&d.title), d.id) };
            let n = notify(&a, "decision", sev, text, vec![d.id.clone()], format!("decision:{}", d.id));
            out.push(said(&d.by, n));
        }
    }
}

/// A decision was replaced or withdrawn: so is what rests on it, and whoever followed it hears so.
#[allow(clippy::too_many_arguments)]
fn no_longer_holds(s: &State, idx: &Index, now: Ms, actor: &str, id: &String, status: &str, by: Option<&String>, out: &mut Vec<Body>) {
    for m in s.memories.values() {
        if m.status != "invalid" && m.derived_from.contains(id) {
            out.push(Body::MemoryStatus { id: m.id.clone(), status: "invalid".into(), reason: format!("it rests on a decision that was {status}"), anchors: None });
        }
    }
    // of two decisions that disagreed one is left
    for c in s.conflicts.values().filter(|c| c.status == "open" && c.kind == "contradiction" && c.refs.contains(id)) {
        out.push(Body::ConflictResolved { id: c.id.clone(), by: "system".into(), note: format!("{id} was {status}") });
    }
    let Some(d) = s.decisions.get(id) else { return };
    // who has not heard of it yet need not hear of it any more
    let key = format!("decision:{id}");
    let unheard: BTreeSet<&String> = s.notifications.values().filter(|n| n.key == key && !n.acked).map(|n| &n.agent).collect();
    out.extend(unheard.iter().map(|a| notify(a, "withdrawn", "info", String::new(), vec![], key.clone())));
    let new = by.and_then(|b| s.decisions.get(b));
    // (a decision made to replace this one says so itself to those it concerns: reactions to it, above)
    let told = new.filter(|n| n.supersedes.as_ref() == Some(id)).map(|n| audience(s, idx, n, now)).unwrap_or_default();
    // (who made the same decision after it has none of its own: this one is what it goes by)
    let confirmed: BTreeSet<&str> = d.confirmed_by().collect();
    let mut to = audience(s, idx, d, now);
    to.extend(confirmed.iter().map(|a| a.to_string()));
    to.retain(|a| !told.contains(a));
    to.insert(d.by.clone());
    for a in to.iter().filter(|a| live(s, a) && !is_operator(a) && !unheard.contains(a) && actor != a.as_str() && by != Some(a)) {
        let also = confirmed.contains(a.as_str());
        let mine = *a == d.by || also;
        let title = format!("{}{}", quote(&d.title), if also { ", which you confirmed," } else { "" });
        let text = match new {
            Some(n) if n.by == *a => continue,
            Some(n) => format!("{} {id} {title} was replaced by {}: {} ({}).", if mine && !also { "Your decision" } else { "Decision" }, s.agent_label(&n.by), quote(&n.title), n.id),
            None => format!("Decision {id} {title} no longer holds: {} marked it {status}.", if by.is_some_and(|b| is_operator(b)) { "your human" } else { "the author" }),
        };
        // its author, and whoever the human told, would go on following it
        let severity = if mine || new.is_none() { "high" } else { "info" };
        // (its own key: the news that it was made may be a minute old, and would hold this back)
        out.push(notify(a, "decision", severity, text, new.map(|n| vec![id.clone(), n.id.clone()]).unwrap_or_else(|| vec![id.clone()]), format!("{key}:over")));
    }
}

/// Whoever holds a task hears what another did to it.
fn told_of_its_task(s: &State, ev: &Event, out: &mut Vec<Body>) {
    let Body::TaskChanged { id, status, assignee, note, edit, by } = &ev.body else { return };
    if let Some((t, holder)) = s.tasks.get(id).and_then(|t| t.holder().map(|h| (t, h))).filter(|(_, h)| by != "system" && by != "reactor" && !s.same_family(h, by) && live(s, h)) {
        let ended = status.as_deref().filter(|st| ["done", "cancelled"].contains(st));
        let what = match (ended, assignee.as_deref() == Some(holder), note) {
            (Some(st), ..) => Some(("high", format!("marked your task {id} {st}"))),
            (_, true, _) => Some(("warn", format!("gave you task {id}{}", if is_operator(by) { " (state_task action=get)" } else { "" }))),
            _ if edit.is_some() => Some(("warn", format!("changed what your task {id} says (state_task action=get)"))),
            (_, _, Some(_)) => Some(("warn", format!("left a note on your task {id}"))),
            _ => None,
        };
        if let Some((severity, what)) = what {
            let cut = |n: &str| if n.chars().count() > crate::words::SHORT { " (state_task action=get has all of it)" } else { "" };
            let note = note.as_ref().map(|n| format!(": {}{}", quote(n), cut(n))).unwrap_or_default();
            let title = if is_operator(by) { String::new() } else { format!(" {}", quote(&t.title)) };
            out.push(said(by, notify(holder, "task", severity, format!("{} {what}{title}{note}", s.agent_label(by)), vec![id.clone()], format!("task:{id}:{}", ev.seq))));
        }
    }
}

/// The task `id` is done: those that waited for it and for nothing else can start.
fn unblocked(s: &State, id: &String, by: &str, out: &mut Vec<Body>) {
    let waited = |t: &&Task| t.deps.contains(id) && (t.status == "blocked" || t.status == "open");
    for t in s.tasks.values().filter(waited).filter(|t| crate::backlog::undone(s, &t.deps).is_empty()) {
        if t.status == "blocked" {
            out.push(Body::TaskChanged { id: t.id.clone(), status: Some("open".into()), assignee: None, note: None, edit: None, by: "reactor".into() });
        }
        // whoever it is meant for, else who made it. The agent that finished `id` reads it in its
        // answer, one that waits for work has its wait ended, and the rest see it in the list: telling
        // every free agent, with many of them, was a third of all news, for one of them to win the task
        let who = t.holder().or(Some(t.created_by.as_str())).filter(|a| !s.same_family(a, by) && live(s, a));
        if let Some(a) = who {
            out.push(notify(a, "task", "info", format!("Task {} ({}) can start now: what it waited for is done.", quote(&t.title), t.id), vec![t.id.clone()], format!("task:{}", t.id)));
        }
    }
}

/// The task `id` was cancelled: those that wait for it would wait for good.
fn broken_dependencies(s: &State, id: &String, by: &str, out: &mut Vec<Body>) {
    for t in s.tasks.values() {
        if t.deps.contains(id) && t.status != "done" && t.status != "cancelled" {
            let key = format!("broken:{}:{}", t.id, id);
            let mut agents = vec![by.to_string()];
            // whoever it is meant for, else who made it, as when it can start (`unblocked`)
            let who = t.holder().or(Some(t.created_by.as_str())).filter(|a| t.assignee.is_some() || !s.same_family(a, by) && !is_operator(a) && live(s, a));
            if let Some(a) = who {
                agents.push(a.to_string());
                out.push(notify(a, "broken_dependency", "high", format!("Task {} ({}) waits for {id}, which was cancelled: it cannot start until its deps are changed (state_task action=update) or it is cancelled too.", quote(&t.title), t.id), vec![t.id.clone(), id.clone()], format!("c:{key}")));
            }
            out.push(conflict(key, "broken_dependency", "warn", format!("{} waits for a cancelled task", quote(&t.title)), quote(&t.title), agents, t.resources.clone(), vec![t.id.clone(), id.clone()]));
        }
    }
}

/// A message, to one agent or to all of them. Whose words they are is read off who sent it (the
/// step's actor), never off `from`: that is how the sender is called, and an agent's name comes from
/// its machine.
fn written(s: &State, ev: &Event, from: &str, to: Option<&String>, text: &str, out: &mut Vec<Body>) {
    let who = ev.actor.trim_start_matches("the ");
    let human = is_operator(who);
    // a human's word, or a message addressed to you, is urgent; an agent's word to everyone
    // is news (with many agents, broadcasts would otherwise interrupt everyone constantly)
    let severity = if human || to.is_some() { "high" } else { "info" };
    // (what an agent tells everyone its colleagues pass on to their subagents if it concerns those; a
    // human's "stop" has to reach whoever is at work, and a session that waits for its subagents reads late)
    let told = |a: &&Agent| human || s.lead_of(a).is_none_or(|lead| lead.status == "ended");
    let targets: Vec<String> = match to {
        Some(a) => vec![a.clone()],
        None => s.active_agents().filter(told).filter(|a| a.id != from && s.agent_label(&a.id) != from).map(|a| a.id.clone()).collect(),
    };
    let words = quote_to(text, crate::words::MESSAGE);
    for a in targets.into_iter().filter(|a| !is_operator(a)) {
        let key = format!("note:{}", ev.seq);
        out.push(if human {
            let who = if who.starts_with("supervisor") { "The supervisor your human runs" } else { "Your human" };
            said("human", notify(&a, "directive", severity, format!("{who} writes: {words}"), vec![], key))
        } else {
            notify(&a, "directive", severity, format!("{}, another agent, writes: {words}", line(from, 120)), vec![], key)
        });
    }
}

/// A lock is free: its holder hears it when another took it away, and so does who waits for it.
fn released(s: &State, now: Ms, id: &str, by: &str, reason: &str, out: &mut Vec<Body>) {
    let Some(c) = s.released.get(id) else { return };
    let what = short(&c.resource);
    // a lock taken away (expired, or released by someone else) must not go unnoticed
    if by != c.agent && !is_operator(&c.agent) && live(s, &c.agent) {
        let who = if by == "system" { String::new() } else { format!(" by {}", s.agent_label(by)) };
        // (its own subagent let it go, with a task that is finished: likely that one's own)
        let severity = if s.same_family(by, &c.agent) { "info" } else { "high" };
        out.push(said(by, notify(&c.agent, "lock_lost", severity, format!("Your lock on {what} was released{who}: {}. If you still need it, claim it again (state_claim) before editing; someone else may have taken it.", if by == "system" { line(reason, 200) } else { quote(reason) }), vec![c.resource.clone()], format!("lost:{id}"))));
    }
    // a deadlock is over when none of its sessions waits in a circle any more; the next is a new one
    for d in s.conflicts.values().filter(|d| d.status == "open" && d.kind == "deadlock") {
        let waits = Waits::since(s, Ms::MIN);
        if !d.agents.iter().any(|a| waits.in_a_circle(&family(s, a))) {
            out.push(Body::ConflictResolved { id: d.id.clone(), by: "system".into(), note: format!("the lock on {what} was released") });
        }
    }
    let owner = s.agent_label(&c.agent);
    for (w, _) in crate::claims::waiting(s, c) {
        if let Some(b) = s.blocking_claim(w, &c.resource, now) {
            // (it was told that it hears when it can have it: it waits for the lock that is still there)
            if !b.waiters.contains_key(w) {
                out.push(Body::ClaimBlocked { agent: w.clone(), claim: b.id.clone(), resource: c.resource.clone() });
            }
        } else {
            out.push(notify(w, "lock_free", "info", format!("{what} is free now ({owner} no longer holds it). Claim it before editing."), vec![c.resource.clone()], format!("free:{id}:{w}")));
        }
    }
}

fn family(s: &State, a: &str) -> String {
    s.agents.get(a).map(|x| format!("{}:{}", x.kind, x.family())).unwrap_or_else(|| a.to_string())
}

/// Which session families wait for each other's locks.
struct Waits {
    /// (who waits, for whom)
    pairs: BTreeSet<(String, String)>,
    /// a family -> the agent of it that waits or holds
    who: BTreeMap<String, String>,
}

impl Waits {
    /// The waits that began after `since`.
    fn since(s: &State, since: Ms) -> Waits {
        let mut all = Waits { pairs: BTreeSet::new(), who: BTreeMap::new() };
        for cl in s.claims.values() {
            for (w, _) in crate::claims::waiting(s, cl).filter(|(_, at)| *at >= since) {
                let (waiter, holder) = (family(s, w), family(s, &cl.agent));
                all.who.entry(waiter.clone()).or_insert_with(|| w.clone());
                all.who.entry(holder.clone()).or_insert_with(|| cl.agent.clone());
                all.pairs.insert((waiter, holder));
            }
        }
        all
    }

    fn list(&self) -> Vec<crate::deadlock::Wait<'_>> {
        self.pairs.iter().map(|(w, h)| crate::deadlock::Wait { waiter: w, holder: h }).collect()
    }

    /// Whether the family waits, through others, for itself.
    fn in_a_circle(&self, family: &str) -> bool {
        let waits = self.list();
        waits.iter().any(|w| w.waiter == family && crate::deadlock::told(&waits, family, w.holder, family))
    }
}

/// `agent` was refused what `claim` locks, and waits: the holder hears it, and all who wait for each
/// other hear that.
fn refused(s: &State, now: Ms, agent: &str, claim: &String, out: &mut Vec<Body>) {
    let Some(c) = s.claims.get(claim) else { return };
    // the holder hears that someone waits: its lock is no longer renewed by its activity
    if !is_operator(&c.agent) && live(s, &c.agent) && !s.same_family(agent, &c.agent) {
        let mins = c.minutes_left(now);
        out.push(notify(&c.agent, "lock_wanted", "high", format!("{} is waiting for {}, which you hold. Finish what needs it and release it (state_release); it is no longer renewed and frees itself in about {mins} min.", s.agent_label(agent), short(&c.resource)), vec![c.resource.clone(), c.id.clone()], format!("wanted:{}:{agent}", c.id)));
    }
    // agents waiting for each other's locks wait forever while both keep working: gather
    // the waits between session families (within the last 30 min) and tell those stuck in
    // a cycle with this one (`deadlock::told`)
    let recent = Waits::since(s, now - 30 * 60_000);
    let (waits, who) = (recent.list(), &recent.who);
    let (holder, blocked) = (family(s, &c.agent), family(s, agent));
    let members: Vec<String> = who.keys().filter(|f| crate::deadlock::told(&waits, &blocked, &holder, f)).cloned().collect();
    if !members.is_empty() {
        let ids: Vec<String> = members.iter().filter_map(|f| who.get(f).cloned()).collect();
        let key = format!("deadlock:{}", members.join(","));
        if s.open_conflict_by_key(&key).is_none() && ids.len() > 1 {
            let names: Vec<String> = ids.iter().map(|a| s.agent_label(a)).collect();
            out.push(conflict(key.clone(), "deadlock", "high", format!("{} wait for each other's locks", names.join(" and ")), "Each holds a lock the other needs. One of them must release its lock (state_release) and say so with state_tell.".into(), ids.clone(), vec![c.resource.clone()], vec![claim.clone()]));
            for a in &ids {
                let others: Vec<String> = ids.iter().filter(|x| *x != a).map(|x| s.agent_label(x)).collect();
                out.push(notify(a, "deadlock", "high", format!("You and {} wait for each other's locks: neither can go on. If your work can wait, release the lock the others need (state_release) and tell them (state_tell); otherwise ask the human.", others.join(", ")), vec![claim.clone()], format!("c:{key}")));
            }
        }
    }
}

/// A session is over: its locks, its subagents and its tasks.
fn ended(s: &State, agent: &String, out: &mut Vec<Body>) {
    for c in s.claims.values() {
        if c.agent == *agent {
            out.push(Body::ClaimReleased { id: c.id.clone(), by: agent.clone(), reason: "session ended".into(), resource: c.resource.clone() });
        }
    }
    // its subagents end with it; a subagent's unfinished task stays with the session that
    // started it
    let sub = s.agents.get(agent).map(|a| a.is_subagent()).unwrap_or(false);
    let family = || s.agents.values().filter(|a| a.id != *agent && a.status != "ended" && s.same_family(&a.id, agent));
    if !sub {
        out.extend(family().map(|a| Body::AgentState { agent: a.id.clone(), status: "ended".into() }));
    }
    let lead = family().find(|a| sub && !a.is_subagent());
    // a task taken by a session that ended unfinished goes back to the backlog, or it
    // would block everything that depends on it for good
    for t in s.tasks.values() {
        if (t.status == "claimed" || t.status == "blocked") && t.holder() == Some(agent) {
            if let Some(lead) = lead {
                out.push(Body::TaskChanged { id: t.id.clone(), status: None, assignee: Some(lead.id.clone()), note: None, edit: None, by: "system".into() });
                out.push(notify(&lead.id, "task_yours", "warn", format!("Your subagent {} stopped with task {} ({}) still {}: it is yours now. Mark it done if it is, or finish it.", s.agent_label(agent), t.id, quote(&t.title), t.status), vec![], format!("task-yours:{}", t.id)));
                continue;
            }
            out.push(given_back(t, format!("{} ended before finishing it", s.agent_label(agent))));
        }
    }
}

/// The branch stopped merging into its base, or collides on one more file: the agents in that folder
/// hear it once, and the news is taken back if it merges again before they do.
fn merges(s: &State, wt: &Worktree, out: &mut Vec<Body>) {
    let key = format!("diverged:{}", wt.path);
    let Some(t) = &wt.trial else { return };
    if t.files.is_empty() {
        let unheard = s.notifications.values().filter(|n| n.key == key && !n.acked).map(|n| n.agent.clone());
        out.extend(unheard.map(|a| notify(&a, "withdrawn", "info", String::new(), vec![], key.clone())));
    } else if t.since >= wt.updated {
        let refs: Vec<String> = t.files.iter().map(|f| crate::index::file_res(&wt.repo, f)).collect();
        for a in s.agents.values().filter(|a| a.status != "ended" && !a.is_subagent() && a.worktree.as_deref() == Some(wt.path.as_str())) {
            out.push(notify(&a.id, "diverged", "warn", diverged(wt), refs.clone(), key.clone()));
        }
    }
}

/// That a file does not match a change yet is no longer known to be true: who has not heard it is spared it.
pub(crate) fn unchecked(s: &State, id: &str, out: &mut Vec<Body>) {
    let check = format!("check:{id}");
    let agents = s.conflicts.get(id).into_iter().flat_map(|c| &c.agents);
    out.extend(agents.filter(|a| s.undelivered(a, &check).is_some()).map(|a| notify(a, "withdrawn", "info", String::new(), vec![], check.clone())));
}

/// A problem is over: the others it was about hear so.
fn closed(s: &State, id: &String, by: &str, note: &str, out: &mut Vec<Body>) {
    if let Some(c) = s.conflicts.get(id) {
        unchecked(s, id, out);
        let key = format!("c:{}", c.key);
        for a in &c.agents {
            // (what is over by itself asks nothing of the human)
            if a.as_str() != by && live(s, a) && !(by == "system" && is_operator(a)) {
                // a problem that went away by itself before the agent heard of it: take the
                // warning back instead of sending "it is closed" about something never said
                let unheard = by == "system" && s.notifications.values().any(|n| n.agent == *a && n.key == key && !n.acked);
                if unheard {
                    out.push(notify(a, "withdrawn", "info", String::new(), vec![], key.clone()));
                } else if by != "system" || c.kind != "overlap" {
                    // (an overlap that is over by itself asks nothing of anyone)
                    let what = if is_operator(by) { format!("problem {id}{}", c.resources.first().map(|r| format!(" on {}", short(r))).unwrap_or_default()) } else { quote(&c.title) };
                    out.push(said(by, notify(a, "resolved", "info", format!("{} closed {what}: {}", s.agent_label(by), if by == "system" { clip(note, 120) } else { quote_to(note, 120) }), vec![id.clone()], key.clone())));
                }
            }
        }
    }
}
