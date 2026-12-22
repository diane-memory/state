//! Fast-path reactions. Pure function of (state after the event, code index, event) -> derived
//! events. No I/O, no LLM: overlap, claim violations, dependency impact, contradictory decisions,
//! invalidation of knowledge, task unblocking and routing of notifications.

use crate::engine::{short, OVERLAP_WINDOW};
use crate::index::Index;
use crate::model::*;
use crate::overlap::{ago, agent_branch, carries, folder, one_folder, one_party, overlap_news, same_branch, taken_out, unsettled};
use crate::words::{line, name, quote, quote_to};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn notify(agent: &str, kind: &str, severity: &str, text: String, refs: Vec<String>, key: String) -> Body {
    Body::Notified {
        n: Notification { id: String::new(), agent: agent.into(), kind: kind.into(), severity: severity.into(), text, refs, created: now_ms(), acked: false, key, from: None },
    }
}

/// The same news, `by` whom: the human's (or the supervisor's they run) is shown first, as theirs.
/// So the only words in it are theirs, not the title some agent gave to what it is about.
fn said(by: &str, b: Body) -> Body {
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

fn conflict(key: String, kind: &str, severity: &str, title: String, detail: String, agents: Vec<String>, resources: Vec<String>, refs: Vec<String>) -> Body {
    Body::ConflictOpened {
        conflict: Conflict { id: String::new(), key, kind: kind.into(), severity: severity.into(), title, detail, agents, resources, refs, status: "open".into(), created: now_ms(), resolved_by: None, resolution: None, resolved_at: None, check: None },
    }
}

/// "A, B, C and 4 more": a list of agents that stays one short line however many there are.
pub(crate) fn few(names: &[String]) -> String {
    if names.len() <= 3 {
        return names.join(", ");
    }
    format!("{} and {} more", names[..3].join(", "), names.len() - 3)
}

/// What to tell an agent whose branch no longer merges into its base.
pub fn diverged(wt: &Worktree) -> String {
    let files: Vec<String> = wt.trial.iter().flat_map(|t| &t.files).map(|f| name(f, 200)).collect();
    // the agent may not be the one who decides when to commit or merge: say what is true and what
    // settles it, not "do it now"
    let dirty = if wt.dirty.is_empty() { "" } else { ", once your work is committed" };
    format!("Branch {} does not merge cleanly into {}: both changed the same lines of {}. {} settles it{dirty}, and it is easiest while the change is fresh. If committing or merging is not yours to decide, tell your human; leave others' changes alone.", name(&wt.branch, 100), name(&wt.base, 100), few(&files), code(&format!("git merge {}", wt.base), 120))
}

fn live(s: &State, agent: &str) -> bool {
    // humans and supervisors are not sessions, but their locks and messages are always current
    is_operator(agent) || s.agents.get(agent).map(|a| a.status != "ended").unwrap_or(false)
}

pub fn is_operator(id: &str) -> bool {
    id == "human" || id.starts_with("human ") || id.starts_with("supervisor")
}

/// A session and its own subagents share a working copy and a task: never a conflict.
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

fn same_family(s: &State, a: &str, b: &str) -> bool {
    s.same_family(a, b)
}

fn branch_of(s: &State, wt: Option<&str>) -> String {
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
            t.map(|t| t.last_read).unwrap_or(Ms::MIN),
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
    let by = s.agents.get(by);
    let (repo, cwd) = (by.and_then(|b| b.repo.as_ref()), by.map(|b| b.cwd.as_str()).unwrap_or(""));
    let inside = |a: &str, b: &str| std::path::Path::new(a).starts_with(b);
    a.repo.as_ref() == repo && (repo.is_some() || inside(&a.cwd, cwd) || inside(cwd, &a.cwd))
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
                who.extend(agents_on(s, &x, now - OVERLAP_WINDOW, now).into_iter().filter(|(_, how)| x == *r || *how != "read").map(|(a, _)| a));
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

/// The files `resource` builds on, itself among them, and how: also those that lost since `since`
/// what it uses.
pub(crate) fn builds_on(s: &State, idx: &Index, resource: &str, since: Ms) -> BTreeSet<(String, String)> {
    let mut deps: BTreeSet<(String, String)> = idx.dependencies(resource).into_iter().map(|d| (d.resource, d.via)).collect();
    for e in &s.edges {
        if e.from == *resource && (e.rel == "depends_on" || e.rel == "uses") {
            deps.insert((e.to.clone(), "declared".into()));
        }
    }
    deps.insert((resource.to_string(), "self".into()));
    // a route or a name it uses that nobody offers any more: only the change that took it away knows
    let far = idx.two_away(resource);
    for r in s.contract_changes.keys().filter(|r| crate::index::same_repo(r, resource)) {
        for cc in s.changes_of(r).filter(|cc| cc.ts >= since) {
            deps.extend(idx.used_removed(resource, &far, r, &cc.removed).map(|via| (r.clone(), via)));
        }
    }
    deps
}

/// `agent` starts to work on `resource` (`how`: "read", "edits", "plans to change"): what changed
/// lately in the API it builds on, as if it had been there when it changed.
fn late_arrival(s: &State, idx: &Index, agent: &str, resource: &String, how: &str, now: Ms, out: &mut Vec<Body>) {
    for (r, via) in builds_on(s, idx, resource, now - OVERLAP_WINDOW) {
        for cc in s.changes_of(&r).filter(|cc| cc.ts >= now - OVERLAP_WINDOW) {
            let dep = if r == *resource { r.clone() } else { resource.clone() };
            contract_notice(s, idx, &r, cc, agent, &dep, &[&via], how, out);
        }
    }
}

/// The files `agent` says it will change, by name: a pattern (`src/*`) says too little to look for
/// news about each file it covers.
fn plan_arrival(s: &State, idx: &Index, agent: &str, files: &[String], now: Ms, out: &mut Vec<Body>) {
    for r in files.iter().filter(|r| by_name(r)).take(10) {
        late_arrival(s, idx, agent, r, "plans to change", now, out);
    }
}

fn by_name(resource: &str) -> bool {
    resource.starts_with("file:") && !resource.ends_with('*')
}

pub fn react(s: &State, idx: &Index, ev: &Event) -> Vec<Body> {
    let now = ev.ts;
    let mut out = Vec::new();
    match &ev.body {
        // git brought the file in line with a commit (a pull, a rebase, a checkout): the worktree
        // caught up with others' work, nobody edited anything
        Body::Touched { via, resource, worktree, .. } if via == "sync" => caught_up(s, idx, resource, worktree.as_deref(), &mut out),
        Body::Touched { agent, resource, action, file, worktree, .. } => {
            let me = s.agent_label(agent);
            let write = action != "read";
            if write {
                caught_up(s, idx, resource, worktree.as_deref(), &mut out);
                // 0. two migrations with one number: git keeps both files, so nothing conflicts
                //    and the numbers collide on main. (An "edit" is of one that is there already, and
                //    a file the other has renamed since holds its number no more.)
                if let Some((dir, num, name)) = migration(resource).filter(|_| action == "write") {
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
                        out.push(notify(&o, "migration_number", "info", format!("{me} also created migration {num} ({name}); they were told to renumber theirs. Keep yours ({theirs})."), vec![resource.clone(), r.clone()], format!("mig:{dir}:{num}:{o}")));
                    }
                }
                // the same text on both branches merges cleanly: not a conflict
                let mine = file.as_ref().map(|f| f.hash.as_str());
                let same_text = |o: &str| -> bool {
                    let Some(h) = mine else { return false };
                    // in the same checkout the copy is the writer's own: that is not a second copy
                    if one_folder(s, agent, o, resource) {
                        return false;
                    }
                    folder(s, o, resource).and_then(|w| s.files.get(resource).and_then(|m| m.get(w)).map(|f| f.hash == h)).unwrap_or(false)
                };
                // 1. two agents editing the same resource (typically in different worktrees)
                // one problem per file however many agents pile in (pairs would grow quadratically)
                let others: Vec<&String> = if private_file(s, resource) {
                    vec![]
                } else {
                    s.touches
                        .get(resource)
                        .map(|ts| ts.iter().filter(|(o, t)| *o != agent && t.last_write >= now - OVERLAP_WINDOW && live(s, o) && !one_party(s, agent, folder(s, agent, resource), o, folder(s, o, resource)) && !same_text(o) && if one_folder(s, agent, o, resource) { unsettled(s, o, resource, now) } else { carries(s, o, resource, now) }).map(|(o, _)| o).collect())
                        .unwrap_or_default()
                };
                if !others.is_empty() {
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
                                ("warn", format!("Two sessions edit {} in the same folder", short(resource)), format!("{} and {me} share one copy of this file, so each can overwrite the other's edit or commit it as their own. This clears when only one is still editing.", few(&them)))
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
                // 2. editing something another agent claimed exclusively
                for c in s.claims.values() {
                    if c.agent == *agent || same_family(s, agent, &c.agent) || !crate::model::lock_binds(c, resource) || !lock_covers(&c.resource, resource) || !live(s, &c.agent) {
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
                // 3. agents who read this file before it changed hold an outdated view (news of its
                //    API says so too, and more: `contract_notice` takes this one back). Said once
                //    until they read it again, and not to Claude Code, which says so by itself
                if let Some(ts) = s.touches.get(resource) {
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
                        out.push(notify(other, "changed", "info", format!("{} changed since you read it: {me} edited it {place}.", short(resource)), vec![resource.clone()], key.clone()));
                    }
                }
                // 4. a dependency conflict is not closed by an edit alone: the machine that has the
                //    file checks it against the change (Body::ConflictChecked, below)
            }
            // 5. late arrival: the agent now works on something whose dependency already changed
            //    elsewhere. Order of events must not matter.
            late_arrival(s, idx, agent, resource, if write { "edits" } else { "read" }, now, &mut out);
        }
        Body::ConflictChecked { id, agent, verdict, evidence } => {
            let Some(c) = s.conflicts.get(id).filter(|c| c.status == "open" && c.kind == "dependency") else { return out };
            let (res, dep) = (c.resources.first().cloned().unwrap_or_default(), c.resources.get(1).cloned().unwrap_or_default());
            // the problem is `agent`'s, the edit that solved it may be another's in the same folder
            let place = |a: &str| s.agents.get(a).and_then(|a| a.worktree.as_deref());
            let writers = s.touches.get(&dep).into_iter().flatten().filter(|(a, t)| t.last_write > 0 && place(a) == place(agent));
            let by = writers.max_by_key(|(_, t)| t.last_write).map(|(a, _)| a).unwrap_or(agent);
            match verdict.as_str() {
                "ok" => out.push(Body::ConflictResolved { id: id.clone(), by: by.clone(), note: format!("{} adapted {}: {evidence}", s.agent_label(by), short(&dep)) }),
                "missing" => {
                    // a change that is not in its copy: what is missing is for the merge
                    let elsewhere = s.changes_of(&res).find(|cc| cc.agent.as_ref() == c.agents.first()).filter(|cc| !same_copy(s, cc, agent) && news_to(s, idx, &res, cc, agent, None) != (vec![], vec![]));
                    let when = elsewhere.map(|cc| format!(" It has to match when {}, not before.", where_it_is(s, cc, &res, agent).0)).unwrap_or_default();
                    out.push(notify(agent, "check", "warn", format!("{} still does not match the new API of {}: {evidence}.{when}", short(&dep), short(&res)), vec![res.clone(), dep.clone(), id.clone()], format!("check:{id}")));
                }
                // the verdict is on the problem; the agent has heard of the change itself, and a line
                // about what State cannot tell asked for nothing (48 of them in one run, no reaction)
                _ => {}
            }
        }
        Body::ContractChanged { agent, resource, contract, worktree, removed, added, exports } => {
            let Some(cc) = s.contract_changes.get(resource) else { return out };
            let by = agent.as_deref().unwrap_or("someone");
            let me = s.agent_label(by);
            // an edit that took out what someone else had just added there: whoever made it can put
            // it back at once (a family is no exception: nobody meant to lose the work)
            for (who, what, at) in worktree.as_ref().map(|w| taken_out(s, by, resource, w, removed, exports)).unwrap_or_default() {
                let what: Vec<String> = what.iter().map(|w| code(w, 90)).collect();
                let (what, file, refs, key) = (few(&what), short(resource), vec![resource.clone()], format!("lost:{resource}"));
                if agent.is_some() {
                    out.push(notify(by, "lost_work", "high", format!("Your edit of {file} took out {what}, which {} added there {} and nobody has committed. If that was not meant, put it back.", s.agent_label(&who), ago(now - at)), refs.clone(), key.clone()));
                }
                if live(s, &who) {
                    out.push(notify(&who, "lost_work", "warn", format!("{me}'s edit of {file} took out {what}, which you added there and had not committed.{}", if agent.is_some() { " They were told." } else { "" }), refs, key));
                }
            }
            let mut affected: BTreeMap<String, (String, String, &'static str)> = BTreeMap::new(); // agent -> (dependent, via, how)
            let taken = cc.taken_back();
            let gone: Vec<String> = cc.removed.iter().chain(taken.iter().map(|(_, l)| l)).cloned().collect();
            let mut deps: BTreeSet<(String, String)> = idx.dependents_of_change(resource, &gone, &cc.added).into_iter().map(|d| (d.resource, d.via)).collect();
            for e in &s.edges {
                if e.to == *resource && (e.rel == "depends_on" || e.rel == "uses") {
                    deps.insert((e.from.clone(), "declared".into()));
                }
            }
            // agents who said they will work on an API this change is about
            let at = idx.mounted_at(resource);
            for p in gone.iter().chain(&cc.added).filter_map(|l| crate::contracts::route_path(l)) {
                for api in at.iter().map(|q| crate::syntax::join_route(q, p)) {
                    deps.insert((crate::index::api_res(&api), format!("serves {api}")));
                }
            }
            // per agent keep the strongest link: a file they edit beats a claim, a plan, a read;
            // a concrete file beats an API they only mentioned, and of two files they only read the
            // changed one says more
            let rank = |d: &str, how: &str| -> u8 {
                let h = match how {
                    "edits" => 0,
                    "claims" => 1,
                    "plans to change" => 2,
                    _ if d == resource => 3,
                    _ => 4,
                };
                h * 2 + if d.starts_with("file:") { 0 } else { 1 }
            };
            // every agent's link through each dependent and through the file itself; it is linked
            // to the change when `routing::reaches` says so, through its strongest link
            let mut links: BTreeMap<String, (Vec<(&String, &String, &'static str)>, &'static str)> = BTreeMap::new();
            for (d, via) in &deps {
                for (a, how) in agents_on(s, d, now - OVERLAP_WINDOW, now) {
                    links.entry(a).or_default().0.push((d, via, how));
                }
            }
            for (a, how) in agents_on(s, resource, now - OVERLAP_WINDOW, now) {
                links.entry(a).or_default().1 = how;
            }
            let itself = "self".to_string();
            let mut vias: BTreeMap<String, Vec<&str>> = BTreeMap::new();
            for (a, (through, file_how)) in &links {
                vias.insert(a.clone(), through.iter().map(|(_, via, _)| via.as_str()).chain((!file_how.is_empty()).then_some("self")).collect());
            }
            for (a, (through, file_how)) in links {
                let same = same_copy(s, cc, &a);
                let dep_hows: Vec<&str> = through.iter().map(|(_, _, how)| *how).collect();
                if !crate::routing::reaches(&dep_hows, file_how, same) {
                    continue;
                }
                // the author's session and its subagents made the change (those in the same copy)
                let place = s.agents.get(&a).and_then(|x| x.worktree.as_ref());
                if agent.as_deref().is_some_and(|b| one_party(s, b, cc.worktree.as_ref(), &a, place)) {
                    continue;
                }
                // of the files that depend on it, the strongest link that uses what changed, if any
                let mut through = through;
                through.sort_by_key(|(d, _, how)| rank(d, how));
                let own = (!file_how.is_empty() && crate::routing::offered_for_the_file(file_how, same) && !keeps(s, &a, resource, file_how, same)).then_some((resource, &itself, file_how));
                let asks = if through.len() + own.iter().len() > 1 {
                    let (removed, added) = news_to(s, idx, resource, cc, &a, cc.heard_up_to(&a));
                    crate::contracts::asks(&removed, &added, &cc.exports)
                } else {
                    vec![]
                };
                let uses = |(d, via, _): &&(&String, &String, &str)| !asked_of(s, idx, resource, d, via, &a, asks.clone(), &cc.exports).is_empty();
                // (one that uses nothing of it says nothing to whoever works on the changed file too)
                let dep = through.iter().find(uses).or(through.first().filter(|_| own.is_none() || asks.is_empty())).copied();
                if let Some((d, via, how)) = dep.into_iter().chain(own).min_by_key(|(d, _, how)| rank(d, how)) {
                    affected.insert(a, (d.clone(), via.clone(), how));
                }
            }
            let mut told = Vec::new();
            for (a, (d, via, how)) in &affected {
                let before = out.len();
                let vias: Vec<&str> = std::iter::once(via.as_str()).chain(vias.remove(a).unwrap_or_default()).collect();
                contract_notice(s, idx, resource, cc, a, d, &vias, how, &mut out);
                if out[before..].iter().any(|b| matches!(b, Body::Notified { n } if n.kind == "contract_changed" && n.severity != "info")) {
                    told.push(s.agent_label(a));
                }
            }
            taken_back(s, idx, resource, cc, taken, exports, &mut out);
            // it may also take back what someone else had changed in this copy
            let now: BTreeSet<String> = exports.iter().cloned().collect();
            for c in s.changes_of(resource).filter(|c| c.first != cc.first && c.worktree.is_some() && c.worktree == cc.worktree && c.branch == cc.branch) {
                let (gone, back) = c.undone_by(&now);
                let taken = gone.into_iter().filter(|l| removed.contains(l)).chain(back.into_iter().filter(|l| added.contains(l)));
                let came = |l: &String| c.since.get(l).copied().unwrap_or(0);
                taken_back(s, idx, resource, c, taken.map(|l| (came(&l), l)).collect(), exports, &mut out);
            }
            if let Some(by) = agent {
                if !told.is_empty() {
                    out.push(notify(by, "impact", "info", format!("Your change to {} affects {}: they will be told.", short(resource), few(&told)), vec![resource.clone()], format!("impact:{resource}")));
                }
            }
            // knowledge anchored to the old contract is now an outdated assumption
            for m in s.memories.values() {
                if m.status != "active" {
                    continue;
                }
                let hit = m.anchors.iter().any(|a| a.resource == *resource && a.contract.is_some() && a.contract != *contract);
                if hit {
                    out.push(Body::MemoryStatus { id: m.id.clone(), status: "stale".into(), reason: format!("{me} changed the public API of {}", short(resource)), anchors: None });
                    let mut to: BTreeSet<&String> = m.provenance.iter().collect();
                    to.extend(affected.keys());
                    for p in to {
                        if live(s, p) && Some(p) != agent.as_ref() {
                            out.push(notify(p, "memory_stale", "info", format!("Note {} may be outdated: {me} changed {}. Check it before relying on it.", quote(&m.title), short(resource)), vec![m.id.clone()], format!("mstale:{}", m.id)));
                        }
                    }
                }
            }
        }
        Body::MemoryStored { memory: m } => {
            // a note written against a contract that has since changed elsewhere is born stale
            for a in &m.anchors {
                if let Some(cc) = s.contract_changes.get(&a.resource) {
                    if a.contract.is_some() && cc.contract != a.contract && cc.agent.as_ref() != m.provenance.first() {
                        let by = cc.agent.as_deref().map(|x| s.agent_label(x)).unwrap_or("someone".into());
                        out.push(Body::MemoryStatus { id: m.id.clone(), status: "stale".into(), reason: format!("{by} changed the public API of {}", short(&a.resource)), anchors: None });
                        break;
                    }
                }
            }
            // who works on what the note is about hears of it, once
            let Some(by) = m.provenance.first() else { return out };
            let mut told: BTreeMap<String, &str> = BTreeMap::new();
            for a in &m.anchors {
                for who in agents_on(s, &a.resource, now - OVERLAP_WINDOW, now).into_keys() {
                    if !is_operator(&who) && !same_family(s, by, &who) {
                        told.entry(who).or_insert(&a.resource);
                    }
                }
            }
            for (a, res) in told {
                let rest = if m.body.is_empty() { String::new() } else { format!(" state_recall {} has the text.", m.id) };
                out.push(notify(&a, "memory", "info", format!("{} noted about {}: {} ({}).{rest}", s.agent_label(by), short(res), quote(&m.title), m.id), vec![m.id.clone(), res.to_string()], format!("memory:{}", m.id)));
            }
        }
        Body::ClaimAcquired { claim } => {
            let me = s.agent_label(&claim.agent);
            // a claim on code says who works there and keeps nobody out: news, not a lock
            let locks = crate::model::locks(claim);
            let mut told = BTreeSet::new();
            // (said once: agents claim the same file again and again while they work)
            let heard = |a: &str, text: &str| s.notifications.values().any(|n| n.kind == "claimed" && n.agent == a && n.text == text && n.created >= ev.ts - OVERLAP_WINDOW);
            for o in s.claims.values() {
                if o.id == claim.id || o.agent == claim.agent || !patterns_overlap(lock_key(&o.resource), lock_key(&claim.resource)) || (o.mode != "exclusive" && claim.mode != "exclusive") {
                    continue;
                }
                if !locks && !crate::model::locks(o) {
                    if !same_family(s, &o.agent, &claim.agent) && told.insert(o.agent.clone()) {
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
                        if *a != claim.agent && !knows() && t.last_write >= ev.ts - OVERLAP_WINDOW && live(s, a) && told.insert(a.clone()) {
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
        Body::Intention { agent, text, resources, source, .. } if !resources.is_empty() && !text.is_empty() => {
            plan_arrival(s, idx, agent, resources, now, &mut out);
            let me = s.agent_label(agent);
            let mut told = BTreeSet::new();
            for r in resources {
                // who else is on this file, grouped: one line for the announcer, however many
                let mut elsewhere = false;
                // (a claim on code locks nothing)
                let claimed = if crate::model::serial(r) { "locked" } else { "claimed" };
                let claimed_it = format!("{claimed} it");
                let mut on: [(&str, Vec<String>); 3] = [("editing it", vec![]), (&claimed_it, vec![]), ("plan to change it", vec![])];
                for (other, how) in agents_on(s, r, now - OVERLAP_WINDOW, now) {
                    // (who only read it is no reason to hold back, and has none)
                    if how == "read" || other == *agent || same_family(s, agent, &other) || private_file(s, r) {
                        continue;
                    }
                    let you = match how {
                        "edits" => "are editing",
                        "claims" => claimed,
                        _ => "plan to change",
                    };
                    // (a prompt that names a file is no plan yet)
                    if source == "declared" && told.insert(other.clone()) {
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
        Body::DecisionRecorded { decision: d } => {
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
                    if crate::memory::same(theirs, choice) {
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
        Body::DecisionStatus { id, status, by } if status != "active" => {
            for m in s.memories.values() {
                if m.status != "invalid" && m.derived_from.contains(id) {
                    out.push(Body::MemoryStatus { id: m.id.clone(), status: "invalid".into(), reason: format!("it rests on a decision that was {status}"), anchors: None });
                }
            }
            // of two decisions that disagreed one is left
            for c in s.conflicts.values().filter(|c| c.status == "open" && c.kind == "contradiction" && c.refs.contains(id)) {
                out.push(Body::ConflictResolved { id: c.id.clone(), by: "system".into(), note: format!("{id} was {status}") });
            }
            let Some(d) = s.decisions.get(id) else { return out };
            // who has not heard of it yet need not hear of it any more
            let key = format!("decision:{id}");
            let unheard: BTreeSet<&String> = s.notifications.values().filter(|n| n.key == key && !n.acked).map(|n| &n.agent).collect();
            out.extend(unheard.iter().map(|a| notify(a, "withdrawn", "info", String::new(), vec![], key.clone())));
            let new = by.as_ref().and_then(|b| s.decisions.get(b));
            let mut to = BTreeSet::from([d.by.clone()]);
            // (a decision made to replace this one says so itself: reactions to it, above)
            if new.is_none_or(|n| n.supersedes.as_ref() != Some(id)) {
                to.extend(audience(s, idx, d, now));
            }
            for a in to.iter().filter(|a| live(s, a) && !is_operator(a) && !unheard.contains(a) && ev.actor != **a && by.as_ref() != Some(a)) {
                let mine = *a == d.by;
                let title = quote(&d.title);
                let text = match new {
                    Some(n) if n.by == *a => continue,
                    Some(n) => format!("{} {id} {title} was replaced by {}: {} ({}).", if mine { "Your decision" } else { "Decision" }, s.agent_label(&n.by), quote(&n.title), n.id),
                    None => format!("Decision {id} {title} no longer holds: {} marked it {status}.", if by.as_deref().is_some_and(is_operator) { "your human" } else { "the author" }),
                };
                // its author, and whoever the human told, would go on following it
                let severity = if mine || new.is_none() { "high" } else { "info" };
                // (its own key: the news that it was made may be a minute old, and would hold this back)
                out.push(notify(a, "decision", severity, text, new.map(|n| vec![id.clone(), n.id.clone()]).unwrap_or_else(|| vec![id.clone()]), format!("{key}:over")));
            }
        }
        Body::TaskCreated { task } => {
            if let Some(a) = &task.assignee {
                if a != &task.created_by {
                    let more = if task.detail.is_empty() && task.note.is_none() { "" } else { " state_task action=get has its full text." };
                    out.push(said(&task.created_by, notify(a, "task", "info", format!("{} assigned you a task: {} ({}).{more}", s.agent_label(&task.created_by), quote(&task.title), task.id), vec![task.id.clone()], format!("task:{}", task.id))));
                }
            }
        }
        Body::TaskChanged { id, status, assignee, note, edit, by } => {
            if let (Some("claimed"), Some(t)) = (status.as_deref(), s.tasks.get(id)) {
                if let Some(h) = t.holder() {
                    plan_arrival(s, idx, h, &t.resources, now, &mut out);
                }
            }
            // whoever holds the task hears what another did to it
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
            let st = status.as_deref().unwrap_or_default();
            if st == "done" {
                for t in s.tasks.values() {
                    if t.deps.contains(id) && (t.status == "blocked" || t.status == "open") {
                        if crate::backlog::undone(s, &t.deps).is_empty() {
                            if t.status == "blocked" {
                                out.push(Body::TaskChanged { id: t.id.clone(), status: Some("open".into()), assignee: None, note: None, edit: None, by: "reactor".into() });
                            }
                            // whoever it is meant for, else who made it. The agent that finished `id`
                            // reads it in its answer, one that waits for work has its wait ended, and
                            // the rest see it in the list: telling every free agent, with many of
                            // them, was a third of all news, for one of them to win the task
                            let who = t.holder().or(Some(t.created_by.as_str())).filter(|a| !s.same_family(a, by) && live(s, a));
                            if let Some(a) = who {
                                out.push(notify(a, "task", "info", format!("Task {} ({}) can start now: what it waited for is done.", quote(&t.title), t.id), vec![t.id.clone()], format!("task:{}", t.id)));
                            }
                        }
                    }
                }
            } else if st == "cancelled" {
                for t in s.tasks.values() {
                    if t.deps.contains(id) && t.status != "done" && t.status != "cancelled" {
                        let key = format!("broken:{}:{}", t.id, id);
                        let mut agents = vec![by.clone()];
                        if let Some(a) = &t.assignee {
                            agents.push(a.clone());
                            out.push(notify(a, "broken_dependency", "high", format!("Task {} ({}) waited for {id}, which was cancelled.", quote(&t.title), t.id), vec![t.id.clone(), id.clone()], format!("c:{key}")));
                        }
                        out.push(conflict(key, "broken_dependency", "warn", format!("{} waits for a cancelled task", quote(&t.title)), quote(&t.title), agents, t.resources.clone(), vec![t.id.clone(), id.clone()]));
                    }
                }
            }
        }
        Body::Note { from, to, text } => {
            let human = is_operator(from) || from == "human" || from.starts_with("the human") || from == "the supervisor";
            // a human's word, or a message addressed to you, is urgent; an agent's word to everyone
            // is news (with many agents, broadcasts would otherwise interrupt everyone constantly)
            let severity = if human || to.is_some() { "high" } else { "info" };
            let targets: Vec<String> = match to {
                Some(a) => vec![a.clone()],
                None => s.active_agents().filter(|a| a.id != *from && s.agent_label(&a.id) != *from).map(|a| a.id.clone()).collect(),
            };
            let words = quote_to(text, crate::words::MESSAGE);
            for a in targets.into_iter().filter(|a| !is_operator(a)) {
                let key = format!("note:{}", ev.seq);
                out.push(if human {
                    let who = if from.trim_start_matches("the ").starts_with("supervisor") { "The supervisor your human runs" } else { "Your human" };
                    said("human", notify(&a, "directive", severity, format!("{who} writes: {words}"), vec![], key))
                } else {
                    notify(&a, "directive", severity, format!("{}, another agent, writes: {words}", line(from, 120)), vec![], key)
                });
            }
        }
        Body::ClaimReleased { id, by, reason, .. } if reason != "renewed" => {
            let Some(c) = s.released.get(id) else { return out };
            let what = short(&c.resource);
            // a lock taken away (expired, or released by someone else) must not go unnoticed
            if by != &c.agent && !is_operator(&c.agent) && live(s, &c.agent) {
                let who = if by == "system" { String::new() } else { format!(" by {}", s.agent_label(by)) };
                out.push(said(by, notify(&c.agent, "lock_lost", "high", format!("Your lock on {what} was released{who}: {}. If you still need it, claim it again (state_claim) before editing; someone else may have taken it.", if by == "system" { line(reason, 200) } else { quote(reason) }), vec![c.resource.clone()], format!("lost:{id}"))));
            }
            let owner = s.agent_label(&c.agent);
            for w in c.waiters.keys() {
                if !s.same_family(w, &c.agent) && live(s, w) && s.blocking_claim(w, &c.resource, now).is_none() {
                    out.push(notify(w, "lock_free", "info", format!("{what} is free now ({owner} no longer holds it). Claim it before editing."), vec![c.resource.clone()], format!("free:{id}:{w}")));
                }
            }
        }
        Body::ClaimBlocked { agent, claim, .. } => {
            let Some(c) = s.claims.get(claim) else { return out };
            // the holder hears that someone waits: its lock is no longer renewed by its activity
            if !is_operator(&c.agent) && live(s, &c.agent) && !s.same_family(agent, &c.agent) {
                let mins = ((c.expires - now) / 60_000).max(1);
                out.push(notify(&c.agent, "lock_wanted", "high", format!("{} is waiting for {}, which you hold. Finish what needs it and release it (state_release); it is no longer renewed and frees itself in about {mins} min.", s.agent_label(agent), short(&c.resource)), vec![c.resource.clone(), c.id.clone()], format!("wanted:{}:{agent}", c.id)));
            }
            // agents waiting for each other's locks wait forever while both keep working: gather
            // the waits between session families (within the last 30 min) and tell those stuck in
            // a cycle with this one (`deadlock::told`)
            let fam = |a: &str| s.agents.get(a).map(|x| format!("{}:{}", x.kind, x.family())).unwrap_or_else(|| a.to_string());
            let mut pairs: BTreeSet<(String, String)> = BTreeSet::new();
            let mut who: BTreeMap<String, String> = BTreeMap::new();
            for cl in s.claims.values() {
                for (w, t) in &cl.waiters {
                    if *t >= now - 30 * 60_000 && live(s, w) && !s.same_family(w, &cl.agent) {
                        pairs.insert((fam(w), fam(&cl.agent)));
                        who.entry(fam(w)).or_insert_with(|| w.clone());
                        who.entry(fam(&cl.agent)).or_insert_with(|| cl.agent.clone());
                    }
                }
            }
            let waits: Vec<crate::deadlock::Wait> = pairs.iter().map(|(w, h)| crate::deadlock::Wait { waiter: w, holder: h }).collect();
            let (holder, blocked) = (fam(&c.agent), fam(agent));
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
        Body::AgentState { agent, status } if status == "ended" => {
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
        // the branch stopped merging into its base, or collides on one more file: the agents in
        // that folder hear it once, and the news is taken back if it merges again before they do
        Body::WorktreeState { wt } => {
            still_waiting(s, wt, &mut out);
            let key = format!("diverged:{}", wt.path);
            let Some(t) = &wt.trial else { return out };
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
        // (whoever knew of the change hears that it was taken back, which says it all)
        Body::ConflictResolved { note, .. } if note == TAKEN_BACK => {}
        Body::ConflictResolved { id, by, note } => {
            if let Some(c) = s.conflicts.get(id) {
                let key = format!("c:{}", c.key);
                for a in &c.agents {
                    if a != by && live(s, a) {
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
        _ => {}
    }
    out
}

/// The exports of `res` in `agent`'s own copy; none if that copy has no such file, None if the
/// copy is not known.
fn view_of(s: &State, idx: &Index, res: &str, agent: &str) -> Option<BTreeSet<String>> {
    let wt = s.agents.get(agent)?.worktree.clone()?;
    if let Some(f) = s.files.get(res).and_then(|m| m.get(&wt)) {
        if !f.exports.is_empty() {
            return Some(f.exports.iter().cloned().collect());
        }
    }
    idx.get(res, &wt).map(|f| f.exports.clone()).or_else(|| idx.scanned.contains(&wt).then(BTreeSet::new))
}

/// Who only read `res` in its own copy, with no plan to change it, and it changed in another: what
/// was read still holds there. The change is news once code of theirs uses the file.
fn keeps(s: &State, agent: &str, res: &str, how: &str, same_copy: bool) -> bool {
    let plan = || s.agents.get(agent).and_then(|a| a.intention.as_ref()).into_iter().flat_map(|i| &i.resources);
    let tasks = || s.tasks.values().filter(|t| t.status == "claimed" && t.holder() == Some(agent)).flat_map(|t| &t.resources);
    how == "read" && !same_copy && !plan().chain(tasks()).any(|r| patterns_overlap(r, res))
}

/// Whether `recipient` works in the very copy (worktree) where the change was made.
fn same_copy(s: &State, cc: &ContractChange, recipient: &str) -> bool {
    cc.worktree.is_some() && s.agents.get(recipient).and_then(|a| a.worktree.as_ref()) == cc.worktree.as_ref()
}

/// The branch a change is on: the one it was made on, or the one checked out there since if the
/// change came along (`git checkout -b` before the commit).
pub(crate) fn branch_now(s: &State, res: &str, cc: &ContractChange) -> String {
    let there = cc.worktree.as_ref().and_then(|w| s.worktrees.get(w)).filter(|w| !w.branch.is_empty());
    let came_along = |w: &&Worktree| s.files.get(res).and_then(|m| m.get(&w.path)).is_some_and(|f| cc.added.iter().all(|l| f.exports.contains(l)) && !cc.removed.iter().any(|l| f.exports.contains(l)));
    there.filter(|w| cc.branch.is_empty() || w.branch == cc.branch || came_along(w)).map(|w| w.branch.clone()).unwrap_or(cc.branch.clone())
}

/// The exports of the changed copy today, unless another branch is checked out there now: the
/// change is still on the one it was made on.
pub(crate) fn changed_copy(s: &State, res: &str, cc: &ContractChange) -> Option<BTreeSet<String>> {
    let w = cc.worktree.as_ref().filter(|w| cc.branch.is_empty() || s.worktrees.get(*w).map(|w| w.branch == branch_now(s, res, cc)).unwrap_or(true))?;
    let f = s.files.get(res)?.get(w).filter(|f| f.contract.is_none() || !f.exports.is_empty())?;
    Some(f.exports.iter().cloned().collect())
}

/// What of the change `recipient` does not have (`ContractChange::news`), as (removed, added).
fn news_to(s: &State, idx: &Index, res: &str, cc: &ContractChange, recipient: &str, after: Option<Seq>) -> (Vec<String>, Vec<String>) {
    let now = changed_copy(s, res, cc);
    // a machine that withholds its API sends fingerprints of the lines: compare like with like
    let hidden = |l: &String| crate::analyze::withheld(l);
    let withheld = cc.removed.iter().chain(&cc.added).any(hidden);
    let mine = if same_copy(s, cc, recipient) { None } else { view_of(s, idx, res, recipient) };
    let mine: Option<BTreeSet<String>> = match mine {
        Some(m) if withheld => Some(m.iter().map(|l| if hidden(l) { l.clone() } else { crate::analyze::api_line(l) }).collect()),
        Some(m) if m.iter().any(hidden) => None,
        m => m,
    };
    let past = mine.as_ref().map(|m| crate::changes::past(m, s.changes_of(res))).unwrap_or_default();
    let (mut removed, added) = cc.news(mine.as_ref(), &past, now.as_ref(), after);
    // (what the file still offers through a re-export did not go)
    removed.retain(|l| !cc.worktree.as_deref().is_some_and(|wt| idx.hands_on(res, wt, l)));
    (removed, added)
}

/// Where a file that is gone went: the one file of that copy that exports what it did.
fn moved_to(idx: &Index, res: &str, cc: &ContractChange) -> Option<String> {
    let wt = cc.worktree.as_deref()?;
    if cc.removed.is_empty() || !cc.exports.is_empty() || idx.get(res, wt).is_some() {
        return None;
    }
    let mut to = idx.files.iter().filter(|(r, m)| r.as_str() != res && m.get(wt).map(|f| cc.removed.iter().all(|x| f.exports.contains(x))).unwrap_or(false));
    to.next().filter(|_| to.next().is_none()).map(|(r, _)| r.clone())
}

/// Tell `recipient` what an author changed in the public API of `res`, as far as its own copy does
/// not have it: once, and again when a later edit of the same change asks something more. Opens a
/// dependency conflict when they build on it. `vias`: how what they work on depends on `res`, the
/// link the news names first.
#[allow(clippy::too_many_arguments)]
fn contract_notice(s: &State, idx: &Index, res: &str, cc: &ContractChange, recipient: &str, dep: &str, vias: &[&str], how: &str, out: &mut Vec<Body>) {
    let via = vias[0];
    let same_copy = same_copy(s, cc, recipient);
    // not the author's session family, not twice, only live sessions; and one folder holds one
    // copy of the file: whoever edits it there edits the changed version
    // (a member of the family with a worktree of its own counts by itself: `one_party`)
    let place = s.agents.get(recipient).and_then(|a| a.worktree.as_ref());
    let apart = cc.agent.as_deref().is_some_and(|a| s.same_family(a, recipient) && !one_party(s, a, cc.worktree.as_ref(), recipient, place));
    let party = |a: &str| if apart { a.to_string() } else { s.family_key(a) };
    let told = cc.told_up_to(recipient);
    if !crate::routing::tells(cc.agent.as_deref().map(party).as_deref(), &party(recipient), told.map(|t| t >= cc.seq).unwrap_or(false), live(s, recipient), same_copy, dep == res, how) {
        return;
    }
    if dep == res && keeps(s, recipient, res, how, same_copy) {
        return;
    }
    let key = cc.key(res);
    // (of several files of theirs, the first that uses what changed)
    if out.iter().any(|b| matches!(b, Body::Notified { n } if n.agent == recipient && n.key == key && n.kind == "contract_changed")) {
        return;
    }
    // who read the file in this folder after it changed has the new version
    let last_read = s.touches.get(res).and_then(|t| t.get(recipient)).map(|t| t.last_read).unwrap_or(0);
    if same_copy && dep == res && last_read > cc.ts {
        return;
    }
    // news that still waits is replaced, so it is told whole; what was delivered is not repeated
    let waiting = s.undelivered(recipient, &key);
    let heard = cc.heard_up_to(recipient);
    let (mut removed, mut added) = news_to(s, idx, res, cc, recipient, heard);
    // what a route answers goes without saying when the route itself came or went, and is no
    // news to who never heard of another answer
    let route_of = |l: &String| l.strip_prefix("answer ").map(|a| a.split(": ").next().unwrap_or(a).to_string());
    let routes: Vec<String> = removed.iter().chain(&added).filter_map(|l| l.strip_prefix("route ")).map(String::from).collect();
    let answered: Vec<String> = removed.iter().filter_map(route_of).collect();
    removed.retain(|l| route_of(l).is_none_or(|r| !routes.contains(&r)));
    added.retain(|l| route_of(l).is_none_or(|r| !routes.contains(&r) && (heard.is_some() || answered.contains(&r))));
    // what is mounted and serves nothing (a middleware, a plugin of Vue) is no API
    let api = |l: &String| crate::contracts::route_path(l).and_then(crate::contracts::mount).is_none_or(|m| idx.is_router(res, m));
    removed.retain(api);
    added.retain(api);
    // what whoever edits the file in another copy heard of and never had there is no loss to that copy
    if dep == res && !same_copy {
        let (same, hidden) = (crate::changes::subject, crate::analyze::withheld);
        let mine = view_of(s, idx, res, recipient);
        removed.retain(|l| hidden(l) || mine.as_ref().is_none_or(|m| m.iter().any(|x| hidden(x) || same(x) == same(l))));
    }
    if removed.is_empty() && added.is_empty() {
        return; // the recipient has all of it, or nothing of it is left
    }
    // a route is news for those who call it, the rest for those who import the file
    if !vias.iter().any(|v| idx.concerns(res, v, removed.iter().chain(&added))) {
        return;
    }
    // the same change by another hand (squashed or checked out onto another branch): one is enough,
    // but that it is in the recipient's own copy now is news
    let known = s.changes_of(res).filter(|c| c.first != cc.first && (!same_copy || self::same_copy(s, c, recipient)));
    let knows = |c: &ContractChange, l: &String| (c.removed.contains(l) || c.added.contains(l)) && c.told_up_to(recipient).is_some_and(|t| t >= c.since.get(l).copied().unwrap_or(0));
    if removed.iter().chain(&added).all(|l| known.clone().any(|c| knows(c, l))) {
        return;
    }
    // more to use and nothing to change, or a change of what this file does not use, is no news: with
    // many agents that was most of it, and it hid the rest. Who comes to use what changed hears then
    let all = crate::contracts::asks(&removed, &added, &cc.exports);
    let additive = all.is_empty();
    // (whoever edits the file that mounts routers does not call them)
    let asks = if dep == res { all.into_iter().filter(|a| a.mounted().is_none()).collect() } else { asked_of(s, idx, res, dep, via, recipient, all, &cc.exports) };
    let between = via.strip_prefix(crate::index::TYPE_BETWEEN);
    if between.is_some() && asks.is_empty() {
        return; // (it does not depend on the file: only what it uses of the type counts)
    }
    // how a handler makes its answer is read off its code: a reason to look, not a break for sure
    let answers = !(removed.is_empty() && added.is_empty()) && removed.iter().chain(&added).all(|l| l.starts_with("answer "));
    // (what is new there and their file already takes from it: that the name is among its words says
    // too little)
    let ahead = || {
        let Some(f) = s.agents.get(recipient).and_then(|a| idx.get(dep, a.worktree.as_deref()?)) else { return false };
        let takes = |n: &str| f.uses.iter().any(|(p, names)| names.contains(n) || names.contains("*") && res.ends_with(&format!("/{p}")));
        let known = |a: &String| removed.iter().any(|r| crate::changes::subject(r) == crate::changes::subject(a));
        let brought: Vec<String> = added.iter().filter(|a| !known(a) && crate::analyze::exported_name(a).is_none_or(takes)).cloned().collect();
        !asked_of(s, idx, res, dep, via, recipient, crate::contracts::asks(&brought, &[], &[]), &cc.exports).is_empty()
    };
    let ready = asks.is_empty() && dep != res && ahead();
    if asks.is_empty() && !ready && !(additive && answers && heard.is_some()) {
        // (what was asked of them and still waits is no longer true)
        if waiting.is_some_and(|n| additive || n.refs.get(1).is_some_and(|d| d == dep)) {
            out.push(notify(recipient, "withdrawn", "info", String::new(), vec![], key));
        }
        return;
    }
    let diff = match moved_to(idx, res, cc) {
        Some(to) => format!("the file is gone, and {} exports all it did", short(&to)),
        None => {
            let asked: &[crate::contracts::Ask] = if dep == res { &[] } else { &asks };
            diff_for(&removed, &added, asked)
        }
    };
    let by = cc.agent.as_deref().map(|a| s.agent_label(a)).unwrap_or("someone".into());
    let branch = branch_now(s, res, cc);
    let place = if branch.is_empty() { branch_of(s, cc.worktree.as_deref()) } else { format!("on branch {}", name(&branch, 100)) };
    let read = how == "read";
    let link = if dep == res {
        match how {
            "plans to change" => "You plan to change this file",
            "claims" => "You claimed this file",
            "edits" => "You edit this file too",
            _ => "You read the version before it",
        }
        .to_string()
    } else {
        let whose = if read { format!("{}, which you read,", short(dep)) } else { format!("Your {}", short(dep)) };
        if let Some(api) = via.strip_prefix("calls ") {
            format!("{whose} calls {}, which that file serves", name(api, 200))
        } else if let Some(api) = via.strip_prefix("serves ") {
            format!("You plan to work on {}, which that file serves", name(api, 200))
        } else if let Some(m) = between {
            format!("{whose} has that type from {}", name(m, 200))
        } else if via.starts_with("imports through ") && via.ends_with('/') {
            // a Go package: another file of it, or one that imports it
            let folder = |r: &str| r.rfind('/').map(|i| r[..i].to_string());
            format!("{whose} {} that file", if folder(dep) == folder(res) { "is in one package with" } else { "imports the package of" })
        } else if via.starts_with("imports") {
            // "imports", or "imports through src/lib/index.ts"
            format!("{whose} {}", crate::replies::via(via).replacen("imports", "imports that file", 1))
        } else {
            format!("{whose} depends on that file")
        }
    };
    // what follows from it, and when: an API the recipient's copy does not have yet cannot be
    // matched there before the merge
    let todo = if ready {
        " and uses what was added".to_string()
    } else if !same_copy {
        let (meets, shown) = where_it_is(s, cc, res, recipient);
        match (dep == res, how) {
            (true, _) => format!(": the two versions meet when {meets}. {shown}"),
            _ if via.starts_with("serves ") => format!(": your copy has the old version until {meets}. {shown}"),
            _ if answers => format!(": check what it reads from the answer, for when {meets}. {shown}"),
            _ => format!(": it has to match when {meets}, not before. {shown}"),
        }
    } else {
        match (dep == res, how) {
            (true, "read") => " — re-read it".to_string(),
            (true, "edits") => String::new(),
            (true, _) => " — start from the new version".to_string(),
            _ if via.starts_with("serves ") || read => String::new(),
            _ if answers => " — check what it reads from the answer".to_string(),
            _ if via.starts_with("calls ") => " — update the call".to_string(),
            _ => " — update it to match".to_string(),
        }
    };
    // urgent only once it is in the recipient's own copy and in what it works on; from another
    // branch it is a merge to prepare for, and it arrives when they next touch the file or the
    // code that depends on it
    let severity = if ready { "info" } else if same_copy && !answers && (dep == res || !read) { "high" } else { "warn" };
    let text = format!("{by} changed the public API of {} {place}{}: {diff}. {link}{todo}.", short(res), if same_copy || !ready { "" } else { " (not merged into yours)" });
    if waiting.map(|n| n.text == text).unwrap_or(false) {
        return;
    }
    // it says more than "changed since you read it", which this step may be about to send
    if same_copy && last_read > 0 {
        out.push(notify(recipient, "withdrawn", "info", String::new(), vec![], format!("file:{res}")));
    }
    out.push(notify(recipient, "contract_changed", severity, text, vec![res.to_string(), dep.to_string()], key));
    // a problem is opened where State will see it solved: in the text of the dependent file, or, for
    // the file itself, when the change comes to the other copy
    // (a file that never imported the type shows no end)
    let ends = if dep == res { !same_copy } else if between.is_some() { false } else { crate::contracts::can_check(&asks) };
    if !ready && ends && (how == "edits" || how == "claims" || how == "plans to change") {
        let key = format!("dep:{res}:{recipient}");
        if s.open_conflict_by_key(&key).is_none() {
            let author = cc.agent.clone().unwrap_or_default();
            out.push(conflict(
                key,
                "dependency",
                "high",
                format!("{by}'s change to {} may break {}'s {}", short(res), s.agent_label(recipient), short(dep)),
                if dep == res { format!("{} changed {place}: {diff}", short(res)) } else { format!("{} {}, served by {} ({place}). Change: {diff}", short(dep), crate::replies::via(via), short(res)) },
                vec![author, recipient.to_string()],
                vec![res.to_string(), dep.to_string()],
                vec![],
            ));
        }
    }
}

/// What of `asks`, by a change of `res`, is asked of the file `dep`, as `recipient` has it. In doubt
/// (a file this machine does not have the text of) all. `now`: the surface of `res`.
#[allow(clippy::too_many_arguments)]
fn asked_of(s: &State, idx: &Index, res: &str, dep: &str, via: &str, recipient: &str, asks: Vec<crate::contracts::Ask>, now: &[String]) -> Vec<crate::contracts::Ask> {
    let wt = s.agents.get(recipient).and_then(|a| a.worktree.clone()).unwrap_or_default();
    let file = idx.get(dep, &wt);
    if let Some(m) = via.strip_prefix(crate::index::TYPE_BETWEEN) {
        // (the text of a file on another machine shows nothing)
        let Some(f) = file.filter(|f| !f.names.is_empty()) else { return vec![] };
        let between = res.split_once('/').and_then(|(repo, _)| idx.get(&format!("{repo}/{m}"), &wt));
        // (`view::snapshot`: a name it takes from a file is no member of the type)
        let taken = |n: &str| n.strip_prefix('.').is_some_and(|n| f.uses.values().any(|u| u.contains(n)));
        return crate::contracts::of_type_between(asks, now, &between.iter().flat_map(|f| &f.exports).collect::<Vec<_>>(), &|n| f.has(n) && !taken(n));
    }
    let Some(f) = file else { return asks };
    let asks = idx.without_replaced(res, f, asks, now);
    let imports = via.starts_with("imports") || f.imports.iter().any(|i| res.split_once('/').is_some_and(|(_, p)| p == i));
    if via.starts_with("calls ") && !imports {
        // (the text of a file on another machine shows nothing)
        let has = |n: &str| !f.names.is_empty() && f.has(n);
        let given = |a: &crate::contracts::Ask| matches!(&a.what, crate::contracts::What::Give(n) if has(n));
        return idx.asked_of_caller(res, f, asks, now, &has).into_iter().filter(|a| !given(a)).collect();
    }
    crate::contracts::concerning(asks, &crate::contracts::Uses { has: &|n| idx.uses_name(res, Some(f), n, &|n| f.has(n)), takes: &|n| idx.takes(res, f, n), imports })
}

/// For a change made in another copy: what brings it into the recipient's, and where to see it.
fn where_it_is(s: &State, cc: &ContractChange, res: &str, recipient: &str) -> (String, String) {
    let rel = res.strip_prefix("file:").and_then(|r| r.split_once('/')).map(|(_, p)| p).unwrap_or(res);
    let theirs = cc.worktree.as_ref().and_then(|w| s.worktrees.get(w));
    let branch = branch_now(s, res, cc);
    // a clone of its own does not have the other's branches before they are pushed
    let mine = s.agents.get(recipient).and_then(|a| s.worktrees.get(a.worktree.as_ref()?));
    let apart = theirs.zip(mine).is_some_and(|(t, m)| t.store != m.store && !t.store.is_empty() && !m.store.is_empty());
    let one_branch = !branch.is_empty() && agent_branch(s, recipient).as_ref() == Some(&branch);
    let meets = if one_branch {
        "you pull it".to_string()
    } else if branch.is_empty() {
        "the two are merged".to_string()
    } else {
        format!("{} is merged into yours", name(&branch, 100))
    };
    let shown = match theirs {
        Some(w) if w.branch != branch && apart => format!("It is in another clone, on {}", name(&branch, 100)),
        Some(w) if w.branch != branch => format!("See it: {}", git_show(&branch, rel)),
        Some(w) if w.updated >= cc.ts && !w.dirty.iter().any(|d| d.path == rel) => {
            if !w.upstream.is_empty() && w.unpushed == 0 {
                format!("See it: `git fetch`, then {}", git_show(&w.upstream, rel))
            } else if one_branch || apart {
                "It is committed there and not pushed yet".to_string()
            } else {
                format!("See it: {}", git_show(&branch, rel))
            }
        }
        _ => "It is not committed there yet".to_string(),
    };
    (meets, shown)
}

/// The copy `wt` was committed, pushed or put on another branch: news of its changes that still waits
/// says where they are now.
fn still_waiting(s: &State, wt: &Worktree, out: &mut Vec<Body>) {
    let of = |r: &str| s.changes_of(r).filter(|cc| cc.worktree.as_ref() == Some(&wt.path)).collect::<Vec<_>>();
    for (res, cc) in s.contract_changes.keys().flat_map(|r| of(r).into_iter().map(move |cc| (r, cc))) {
        // (who was told before the last edit of the change stays so)
        for a in cc.told.iter().filter(|(_, t)| **t == cc.seq).map(|(a, _)| a) {
            let Some(n) = s.undelivered(a, &cc.key(res)).filter(|n| n.kind == "contract_changed") else { continue };
            let Some(at) = [". It is ", ". See it: "].iter().filter_map(|w| n.text.rfind(w)).max() else { continue };
            let text = format!("{}. {}.", &n.text[..at], where_it_is(s, cc, res, a).1);
            if text != n.text {
                out.push(Body::Notified { n: Notification { id: String::new(), text, ..n.clone() } });
            }
        }
    }
}

/// The command that shows a file as a branch has it. An agent may run it as it is, so a name that a
/// shell would read as more than a name is not put into one.
fn git_show(branch: &str, rel: &str) -> String {
    let what = format!("{branch}:{rel}");
    match what.contains(|c: char| c == '\'' || c == '`' || c.is_control()) {
        true => format!("git show of {} on {}", name(rel, 200), name(branch, 100)),
        false if what.contains(|c: char| !(c.is_alphanumeric() || "/._-@+:".contains(c))) => format!("`git show '{what}'`"),
        false => format!("`git show {what}`"),
    }
}

/// The copy `wt` of `res` has a new version (a pull, an edit): news about changes elsewhere that
/// its agents have not seen yet, and that this version already has, is taken back.
fn caught_up(s: &State, idx: &Index, res: &str, wt: Option<&str>, out: &mut Vec<Body>) {
    let Some(wt) = wt else { return };
    for cc in s.changes_of(res).filter(|cc| cc.worktree.as_deref() != Some(wt)) {
        for a in cc.told.keys().filter(|a| s.agents.get(*a).and_then(|a| a.worktree.as_deref()) == Some(wt)) {
            if s.undelivered(a, &cc.key(res)).is_some() && news_to(s, idx, res, cc, a, None) == (vec![], vec![]) {
                out.push(notify(a, "withdrawn", "info", String::new(), vec![], cc.key(res)));
            }
        }
    }
}

/// How a dependency problem ends whose change is no longer there.
const TAKEN_BACK: &str = "the change was taken back";

/// An edit may undo part of a change, or all: the lines `taken`, each after the event it had come
/// with; the file has the exports `now`. Who has not seen the news of that part is spared it, who
/// has is told that it is gone, and a problem it made is closed.
fn taken_back(s: &State, idx: &Index, res: &str, cc: &ContractChange, taken: Vec<(u64, String)>, now: &[String], out: &mut Vec<Body>) {
    use crate::changes::subject;
    if taken.is_empty() {
        return;
    }
    let by = cc.agent.as_deref().map(|a| s.agent_label(a)).unwrap_or("someone".into());
    for a in cc.notified.iter().filter(|a| live(s, a)) {
        let left = news_to(s, idx, res, cc, a, cc.heard_up_to(a));
        let nothing = left.0.is_empty() && left.1.is_empty();
        if nothing && s.undelivered(a, &cc.key(res)).is_some() {
            out.push(notify(a, "withdrawn", "info", String::new(), vec![], cc.key(res)));
        }
        // what this step tells it of the file already says so
        let said = out.iter().any(|b| matches!(b, Body::Notified { n } if n.agent == *a && n.kind == "contract_changed" && n.refs.first().is_some_and(|r| r == res)));
        let told = |l: &str| said && (same_copy(s, cc, a) || left.0.iter().chain(&left.1).any(|x| subject(x) == subject(l)));
        let knew = |l: &str, came: u64| cc.heard_up_to(a).is_some_and(|t| came <= t) && !told(l);
        let (mut back, mut gone) = (Vec::new(), Vec::new());
        // (what a route answers goes without saying: it comes and goes with the route)
        for (_, l) in taken.iter().filter(|(came, l)| knew(l, *came) && !l.starts_with("answer ")) {
            if now.contains(l) {
                back.push(format!("`{}` is as it was", clip(l, 90)));
            } else if !now.iter().any(|x| subject(x) == subject(l)) {
                gone.push(format!("`{}` is gone again", clip(l, 90)));
            }
        }
        if !back.is_empty() || !gone.is_empty() {
            // in the same folder, code adapted to the change is broken now
            let severity = if !back.is_empty() && same_copy(s, cc, a) { "high" } else { "info" };
            back.extend(gone);
            out.push(notify(a, "contract_undone", severity, format!("{by}'s change to the public API of {} {} was taken back: {}. If you adapted code to it, adapt it back.", short(res), branch_of(s, cc.worktree.as_deref()), first_lines(back)), vec![res.to_string()], format!("undone:{}", cc.key(res))));
        }
        if let Some(c) = s.open_conflict_by_key(&format!("dep:{res}:{a}")).filter(|c| c.agents.first() == cc.agent.as_ref()) {
            let dep = c.resources.get(1).unwrap_or(&c.resources[0]);
            let asks = crate::contracts::asks(&left.0, &left.1, now);
            let asks = if dep == res { asks } else { asked_of(s, idx, res, dep, "imports", a, asks, now) };
            // a file nobody has edited there since fits what is there again
            let place = s.agents.get(a).and_then(|a| a.worktree.as_ref());
            let adapted = s.touches.get(dep).is_some_and(|t| t.values().any(|t| t.last_write > c.created && t.worktree.as_ref() == place));
            if nothing || asks.is_empty() || !cc.stands() && !adapted {
                out.push(Body::ConflictResolved { id: c.id.clone(), by: "system".into(), note: TAKEN_BACK.into() });
            }
        }
    }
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

/// `GET /api/orders`: the method as it is, the path as a name.
fn route_name(route: &str) -> String {
    route.split_once(' ').map(|(method, path)| format!("{} {}", name(method, 20), name(path, 200))).unwrap_or_else(|| name(route, 200))
}

/// A line of code or a command, between backticks, with none inside.
pub(crate) fn code(s: &str, n: usize) -> String {
    format!("`{}`", line(s, n).replace('`', "'"))
}

fn wt_name(p: &str) -> String {
    std::path::Path::new(p).file_name().and_then(|s| s.to_str()).map(|s| format!("in {}", name(s, 100))).unwrap_or_default()
}

/// Compact human/agent-readable diff of two export surfaces: lines about the same thing are paired,
/// and of a type only the fields that changed are shown.
pub fn summarize_diff(removed: &[String], added: &[String]) -> String {
    let parts = diff_lines(removed, added);
    if parts.is_empty() { "export surface changed".into() } else { parts.join("; ") }
}

/// How many lines of a change its news names.
const MAX_LINES: usize = 6;

/// The change for whoever is asked `asks` by it: of many lines those come first, and of the rest it
/// says how many there are and what went away or changed, by name.
fn diff_for(removed: &[String], added: &[String], asks: &[crate::contracts::Ask]) -> String {
    let mut parts = diff_lines(removed, added);
    if parts.len() <= MAX_LINES {
        return first_lines(parts);
    }
    let names: Vec<&str> = asks.iter().flat_map(|a| &a.users).map(|u| u.trim_start_matches("impl ").trim_end_matches(['(', '{'])).collect();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    parts.sort_by_key(|p| !names.iter().any(|n| if n.starts_with('/') { p.contains(n) } else { p.split(|c| !word(c)).any(|w| w == *n) }));
    let subject = crate::changes::subject;
    let unsaid = removed.iter().map(|l| subject(l)).filter(|s| !parts[..MAX_LINES].iter().any(|p| p.contains(s)));
    let unsaid: Vec<String> = unsaid.take(MAX_LINES).map(|s| code(s, 60)).collect();
    let among = if unsaid.is_empty() { String::new() } else { format!(", {} among them", unsaid.join(", ")) };
    first_lines(parts) + &among
}

fn first_lines(mut parts: Vec<String>) -> String {
    let more = parts.len().saturating_sub(MAX_LINES);
    if more > 0 {
        parts.truncate(MAX_LINES);
        parts.push(format!("and {more} more"));
    }
    parts.join("; ")
}

fn diff_lines(removed: &[String], added: &[String]) -> Vec<String> {
    use crate::contracts::{same_thing, shape};
    let mut parts = Vec::new();
    let mut used = BTreeSet::new();
    for r in removed {
        let Some((i, a)) = added.iter().enumerate().find(|(i, a)| !used.contains(i) && same_thing(a, r)) else {
            parts.push(format!("removed {}", code(r, 90)));
            continue;
        };
        used.insert(i);
        let fields = match (shape(r), shape(a)) {
            (Some((of, before, b)), Some((_, after, a))) if before == after => {
                let lost = b.iter().filter(|x| !a.contains(x)).map(|x| format!("lost {}", code(x, 90)));
                let gained = a.iter().filter(|x| !b.contains(x)).map(|x| format!("gained {}", code(x, 90)));
                Some((of, lost.chain(gained).collect::<Vec<_>>().join(", "))).filter(|(_, f)| !f.is_empty())
            }
            _ => None,
        };
        // `answer GET /api/orders: orders`
        if let Some(((route, was), (_, is))) = r.strip_prefix("answer ").and_then(|r| r.split_once(": ")).zip(a.split_once(": ")) {
            parts.push(format!("{} answers {} now, not {}", route_name(route), code(is, 90), code(was, 90)));
            continue;
        }
        parts.push(match fields {
            Some((of, f)) => format!("{} {}", name(of, 90), clip(&f, 100)),
            None => format!("{} is now {}", code(r, 90), code(a, 90)),
        });
    }
    parts.extend(added.iter().enumerate().filter(|(i, _)| !used.contains(i)).map(|(_, a)| match a.strip_prefix("answer ").and_then(|a| a.split_once(": ")) {
        Some((route, is)) => format!("{} answers {} now", route_name(route), code(is, 90)),
        None => format!("added {}", code(a, 90)),
    }));
    parts
}


