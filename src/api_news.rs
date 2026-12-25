//! News of a change to a file's public API: who hears of it, what of it is news to each of them, how it
//! is told, and when it is over. What a change is, `changes.rs` says; what it asks of code,
//! `contracts.rs`; who depends on what, `index.rs`.

use crate::api_diff::{diff_for, first_lines};
use crate::contracts::Ask;
use crate::engine::{short, OVERLAP_WINDOW};
use crate::index::{Index, SPEAKS, TYPE_BETWEEN};
use crate::model::*;
use crate::overlap::{ago, agent_branch, one_party, taken_out};
use crate::reactor::{agents_on, branch_of, by_name, clip, code, conflict, few, live, notify};
use crate::words::{name, quote};
use std::collections::{BTreeMap, BTreeSet};

/// A file offers something else now: everyone linked to it hears what that asks of them, notes about
/// it may be outdated, and what it takes back of a change is taken back for who heard of it.
pub fn changed(s: &State, idx: &Index, ev: &Event, out: &mut Vec<Body>) {
    let Body::ContractChanged { agent, resource, contract, worktree, removed, added, exports } = &ev.body else { return };
    moved_here(s, idx, resource, worktree.as_deref(), out);
    let Some(cc) = s.contract_changes.get(resource) else { return };
    if let Some(w) = worktree {
        lost_work(s, ev.ts, agent.as_deref(), resource, w, removed, exports, out);
    }
    let taken = cc.taken_back();
    let gone: Vec<String> = cc.removed.iter().chain(taken.iter().map(|(_, l)| l)).cloned().collect();
    let deps = dependents(s, idx, resource, &gone, &cc.added);
    let linked = linked(s, idx, ev.ts, resource, cc, &deps);
    let mut told = Vec::new();
    for (a, l) in &linked {
        let before = out.len();
        contract_notice(s, idx, resource, cc, &Link { agent: a, dep: l.dep, vias: &l.vias, how: l.how }, out);
        if out[before..].iter().any(|b| matches!(b, Body::Notified { n } if n.kind == "contract_changed" && n.severity != "info")) {
            told.push(s.agent_label(a));
        }
    }
    taken_back(s, idx, resource, cc, taken, exports, out);
    // it may also take back what someone else had changed in this copy
    let now: BTreeSet<String> = exports.iter().cloned().collect();
    for c in s.changes_of(resource).filter(|c| c.first != cc.first && c.worktree.is_some() && c.worktree == cc.worktree && c.branch == cc.branch) {
        let (gone, back) = c.undone_by(&now);
        let taken = gone.into_iter().filter(|l| removed.contains(l)).chain(back.into_iter().filter(|l| added.contains(l)));
        let came = |l: &String| c.since.get(l).copied().unwrap_or(0);
        taken_back(s, idx, resource, c, taken.map(|l| (came(&l), l)).collect(), exports, out);
    }
    if let Some(by) = agent.as_ref().filter(|_| !told.is_empty()) {
        out.push(notify(by, "impact", "info", format!("Your change to {} affects {}: they will be told.", short(resource), few(&told)), vec![resource.clone()], format!("impact:{resource}")));
    }
    outdated_notes(s, agent.as_deref(), resource, contract, linked.keys(), out);
}

/// An edit that took out what someone else had just added there: whoever made it can put it back at
/// once (a family is no exception: nobody meant to lose the work).
#[allow(clippy::too_many_arguments)]
fn lost_work(s: &State, now: Ms, agent: Option<&str>, resource: &String, place: &str, removed: &[String], exports: &[String], out: &mut Vec<Body>) {
    let by = agent.unwrap_or("someone");
    for (who, what, at) in taken_out(s, by, resource, place, removed, exports) {
        let what: Vec<String> = what.iter().map(|w| code(w, 90)).collect();
        let (what, file, refs, key) = (few(&what), short(resource), vec![resource.clone()], format!("lost:{resource}"));
        if agent.is_some() {
            out.push(notify(by, "lost_work", "high", format!("Your edit of {file} took out {what}, which {} added there {} and nobody has committed. If that was not meant, put it back.", s.agent_label(&who), ago(now - at)), refs.clone(), key.clone()));
        }
        if live(s, &who) {
            out.push(notify(&who, "lost_work", "warn", format!("{}'s edit of {file} took out {what}, which you added there and had not committed.{}", s.agent_label(by), if agent.is_some() { " They were told." } else { "" }), refs, key));
        }
    }
}

/// What depends on `resource` through the lines `gone` and `added` of its API, and how: files, and the
/// API paths it serves, which agents may have said they will work on.
fn dependents(s: &State, idx: &Index, resource: &str, gone: &[String], added: &[String]) -> BTreeSet<(String, String)> {
    let mut deps: BTreeSet<(String, String)> = idx.dependents_of_change(resource, gone, added).into_iter().map(|d| (d.resource, d.via)).collect();
    let declared = s.edges.iter().filter(|e| e.to == *resource && (e.rel == "depends_on" || e.rel == "uses"));
    deps.extend(declared.map(|e| (e.from.clone(), "declared".into())));
    let at = idx.mounted_at(resource);
    for p in gone.iter().chain(added).filter_map(|l| crate::contracts::route_path(l)) {
        for api in at.iter().map(|q| crate::syntax::join_route(q, p)) {
            deps.insert((crate::index::api_res(&api), format!("serves {api}")));
        }
    }
    deps
}

/// The strongest link of an agent to a change, and all the ways it is linked, that one first.
struct Strongest<'a> {
    dep: &'a str,
    how: &'static str,
    vias: Vec<&'a str>,
}

/// The agents that the change `cc` of `resource` concerns (`routing::reaches`), each with its strongest
/// link through one of `deps` or through the file itself: a file they edit beats a claim, a plan, a
/// read; a concrete file beats an API they only mentioned, and of two files they only read the changed
/// one says more.
fn linked<'a>(s: &State, idx: &Index, now: Ms, resource: &'a str, cc: &ContractChange, deps: &'a BTreeSet<(String, String)>) -> BTreeMap<String, Strongest<'a>> {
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
    // (dependent, via, how) for each dependent an agent is on, and how it is on the file itself
    type Links<'a> = (Vec<(&'a str, &'a str, &'static str)>, &'static str);
    let mut links: BTreeMap<String, Links> = BTreeMap::new();
    for (d, via) in deps {
        for (a, how) in agents_on(s, d, now - OVERLAP_WINDOW, now) {
            links.entry(a).or_default().0.push((d, via, how));
        }
    }
    for (a, how) in agents_on(s, resource, now - OVERLAP_WINDOW, now) {
        links.entry(a).or_default().1 = how;
    }
    let mut out = BTreeMap::new();
    for (a, (mut through, file_how)) in links {
        let same = same_copy(s, cc, &a);
        let dep_hows: Vec<&str> = through.iter().map(|(_, _, how)| *how).collect();
        // the author's session and its subagents made the change (those in the same copy)
        let place = s.agents.get(&a).and_then(|x| x.worktree.as_ref());
        let its_own = cc.agent.as_deref().is_some_and(|b| one_party(s, b, cc.worktree.as_ref(), &a, place));
        if its_own || !crate::routing::reaches(&dep_hows, file_how, same) {
            continue;
        }
        let vias: Vec<&str> = through.iter().map(|(_, via, _)| *via).chain((!file_how.is_empty()).then_some("self")).collect();
        let own = (!file_how.is_empty() && crate::routing::offered_for_the_file(file_how, same) && !keeps(s, &a, resource, file_how, same)).then_some((resource, "self", file_how));
        let asks = if through.len() + own.iter().len() > 1 {
            let (removed, added) = news_to(s, idx, resource, cc, &a, cc.heard_up_to(&a));
            crate::contracts::asks(&removed, &added, &cc.exports)
        } else {
            vec![]
        };
        // of the files that depend on it, the strongest link that uses what changed, if any (one that
        // uses nothing of it says nothing to whoever works on the changed file too)
        through.sort_by_key(|(d, _, how)| rank(d, how));
        let uses = |(d, via, _): &&(&str, &str, &str)| !asked_of(s, idx, resource, d, via, &a, asks.clone(), cc, &cc.exports).is_empty();
        let dep = through.iter().find(uses).or(through.first().filter(|_| own.is_none() || asks.is_empty())).copied();
        if let Some((dep, via, how)) = dep.into_iter().chain(own).min_by_key(|(d, _, how)| rank(d, how)) {
            out.insert(a, Strongest { dep, how, vias: std::iter::once(via).chain(vias).collect() });
        }
    }
    out
}

/// Notes anchored to the API as it was may be wrong now: who wrote one, and who is `linked` to the
/// change, hears so.
fn outdated_notes<'a>(s: &'a State, by: Option<&str>, resource: &str, contract: &Option<String>, linked: impl Iterator<Item = &'a String> + Clone, out: &mut Vec<Body>) {
    let me = s.agent_label(by.unwrap_or("someone"));
    let hit = |m: &&Memory| m.status == "active" && m.anchors.iter().any(|a| a.resource == resource && a.contract.is_some() && a.contract != *contract);
    for m in s.memories.values().filter(hit) {
        out.push(Body::MemoryStatus { id: m.id.clone(), status: "stale".into(), reason: format!("{me} changed the public API of {}", short(resource)), anchors: None });
        let to: BTreeSet<&String> = m.provenance.iter().chain(linked.clone()).collect();
        for p in to.into_iter().filter(|p| live(s, p) && Some(p.as_str()) != by) {
            out.push(notify(p, "memory_stale", "info", format!("Note {} may be outdated: {me} changed {}. Check it before relying on it.", quote(&m.title), short(resource)), vec![m.id.clone()], format!("mstale:{}", m.id)));
        }
    }
}

/// How an agent comes to a change of a file.
struct Link<'a> {
    agent: &'a str,
    /// the file of its own that depends on the changed one, or the changed file itself
    dep: &'a str,
    /// how what it works on depends on the changed file; the news names the first
    vias: &'a [&'a str],
    /// what it does with `dep`: "edits", "read", "claims", "plans to change"
    how: &'a str,
}

/// Tell an agent what an author changed in the public API of `res`, as far as its own copy does not
/// have it: once, and again when a later edit of the same change asks something more. Opens a
/// dependency conflict when it builds on it.
fn contract_notice(s: &State, idx: &Index, res: &str, cc: &ContractChange, to: &Link, out: &mut Vec<Body>) {
    let (itself, same_copy, key) = (to.dep == res, same_copy(s, cc, to.agent), cc.key(res));
    // (of several files of theirs, the first that uses what changed)
    let said = out.iter().any(|b| matches!(b, Body::Notified { n } if n.agent == to.agent && n.key == key && n.kind == "contract_changed"));
    if said || !may_hear(s, res, cc, to) {
        return;
    }
    // news that still waits is replaced, so it is told whole; what was delivered is not repeated
    let waiting = s.undelivered(to.agent, &key);
    let (removed, added) = lines_for(s, idx, res, cc, to);
    // nothing left (the agent has all of it, or it was taken back), or what another's news said. And a
    // route is news for those who call it, the rest for those who import the file
    if removed.is_empty() && added.is_empty() || !to.vias.iter().any(|v| idx.concerns(res, v, removed.iter().chain(&added))) || known_by_another(s, res, cc, to, &removed, &added) {
        return;
    }
    // more to use and nothing to change, or a change of what this file does not use, is no news: with
    // many agents that was most of it, and it hid the rest. Who comes to use what changed hears then
    let all = crate::contracts::asks(&removed, &added, &cc.exports);
    let additive = all.is_empty();
    // (whoever edits the file that mounts routers does not call them)
    let asks = if itself { all.into_iter().filter(|a| a.mounted().is_none()).collect() } else { asked_of(s, idx, res, to.dep, to.vias[0], to.agent, all, cc, &cc.exports) };
    let far = [TYPE_BETWEEN, SPEAKS].iter().any(|w| to.vias[0].starts_with(w));
    if far && asks.is_empty() {
        return; // (it does not depend on the file: only what it uses of the type counts)
    }
    // how a handler makes its answer is read off its code: a reason to look, not a break for sure
    let answers = removed.iter().chain(&added).all(|l| l.starts_with("answer "));
    let ready = asks.is_empty() && !itself && uses_ahead(s, idx, res, cc, to, &removed, &added);
    if asks.is_empty() && !ready && !(additive && answers && cc.heard_up_to(to.agent).is_some()) {
        // (what was asked of them and still waits is no longer true)
        if waiting.is_some_and(|n| additive || n.refs.get(1).is_some_and(|d| d == to.dep)) {
            out.push(notify(to.agent, "withdrawn", "info", String::new(), vec![], key));
        }
        return;
    }
    let diff = match moved_to(idx, res, cc) {
        Some(to) => format!("the file is gone, and {} exports all it did", short(&to)),
        None => diff_for(&removed, &added, if itself { &[] } else { &asks }),
    };
    let by = cc.agent.as_deref().map(|a| s.agent_label(a)).unwrap_or("someone".into());
    let branch = branch_now(s, res, cc);
    let place = if branch.is_empty() { branch_of(s, cc.worktree.as_deref()) } else { format!("on branch {}", name(&branch, 100)) };
    // urgent only once it is in the agent's own copy and in what it works on; from another branch it is a
    // merge to prepare for, and it arrives when they next touch the file or the code that depends on it
    let severity = if ready { "info" } else if same_copy && !answers && (itself || to.how != "read") { "high" } else { "warn" };
    let todo = if ready { " and uses what was added".to_string() } else { what_to_do(s, res, cc, to, answers) };
    let text = format!("{by} changed the public API of {} {place}{}: {diff}. {}{todo}.", short(res), if same_copy || !ready { "" } else { " (not merged into yours)" }, link_in_words(res, to));
    if waiting.is_some_and(|n| n.text == text) {
        return;
    }
    // it says more than "changed since you read it", which this step may be about to send
    if same_copy && last_read(s, res, to.agent) > 0 {
        out.push(notify(to.agent, "withdrawn", "info", String::new(), vec![], format!("file:{res}")));
    }
    out.push(notify(to.agent, "contract_changed", severity, text, vec![res.to_string(), to.dep.to_string()], key));
    // a problem is opened where State will see it solved: in the text of the dependent file, or, for
    // the file itself, when the change comes to the other copy
    // (a file that never imported the type shows no end; the new type of a field ends where the two meet)
    let ends = if itself { !same_copy } else { !far && (crate::contracts::can_check(&asks) || !same_copy && crate::contracts::retyped(&asks)) };
    let key = format!("dep:{res}:{}", to.agent);
    if ready || !ends || !matches!(to.how, "edits" | "claims" | "plans to change") || s.open_conflict_by_key(&key).is_some() {
        return;
    }
    let title = format!("{by}'s change to {} may break {}'s {}", short(res), s.agent_label(to.agent), short(to.dep));
    let detail = if itself { format!("{} changed {place}: {diff}", short(res)) } else { format!("{} {}, served by {} ({place}). Change: {diff}", short(to.dep), crate::replies::via(to.vias[0]), short(res)) };
    out.push(conflict(key, "dependency", "high", title, detail, vec![cc.agent.clone().unwrap_or_default(), to.agent.to_string()], vec![res.to_string(), to.dep.to_string()], vec![]));
}

/// When `agent` last read `res`; 0: never, as far as State knows.
fn last_read(s: &State, res: &str, agent: &str) -> Ms {
    s.touches.get(res).and_then(|t| t.get(agent)).map(|t| t.last_read).unwrap_or(0)
}

/// Whether the change may be news to an agent at all, whatever it says: not to the author's session
/// family, not twice, only to live sessions, and not to who has the new version before their eyes.
fn may_hear(s: &State, res: &str, cc: &ContractChange, to: &Link) -> bool {
    let (itself, same_copy) = (to.dep == res, same_copy(s, cc, to.agent));
    // (a member of the family with a worktree of its own counts by itself: `one_party`)
    let place = s.agents.get(to.agent).and_then(|a| a.worktree.as_ref());
    let apart = cc.agent.as_deref().is_some_and(|a| s.same_family(a, to.agent) && !one_party(s, a, cc.worktree.as_ref(), to.agent, place));
    let party = |a: &str| if apart { a.to_string() } else { s.family_key(a) };
    let told = cc.told_up_to(to.agent).is_some_and(|t| t >= cc.seq);
    // (one folder holds one copy of the file: whoever edits it there edits the changed version, and who
    // read it after the change has read that)
    let tells = crate::routing::tells(cc.agent.as_deref().map(party).as_deref(), &party(to.agent), told, live(s, to.agent), same_copy, itself, to.how);
    tells && !(itself && keeps(s, to.agent, res, to.how, same_copy)) && !(same_copy && itself && last_read(s, res, to.agent) > cc.ts)
}

/// The lines of the change that are news to an agent, as (removed, added): what it does not have
/// (`news_to`), without what goes without saying.
fn lines_for(s: &State, idx: &Index, res: &str, cc: &ContractChange, to: &Link) -> (Vec<String>, Vec<String>) {
    let heard = cc.heard_up_to(to.agent);
    let (mut removed, mut added) = news_to(s, idx, res, cc, to.agent, heard);
    // what a route answers, when the route itself came or went, or for who never heard of another answer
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
    if to.dep == res && !same_copy(s, cc, to.agent) {
        let (same, hidden) = (crate::changes::subject, crate::analyze::withheld);
        let mine = view_of(s, idx, res, to.agent);
        removed.retain(|l| hidden(l) || mine.as_ref().is_none_or(|m| m.iter().any(|x| hidden(x) || same(x) == same(l))));
    }
    (removed, added)
}

/// Whether an agent was told of these lines as another's change: the same work by another hand
/// (squashed, or checked out onto another branch). That it is in the agent's own copy now is news.
fn known_by_another(s: &State, res: &str, cc: &ContractChange, to: &Link, removed: &[String], added: &[String]) -> bool {
    let here = same_copy(s, cc, to.agent);
    let others = s.changes_of(res).filter(|c| c.first != cc.first && (!here || same_copy(s, c, to.agent)));
    let knows = |c: &ContractChange, l: &String| (c.removed.contains(l) || c.added.contains(l)) && c.told_up_to(to.agent).is_some_and(|t| t >= c.since.get(l).copied().unwrap_or(0));
    removed.iter().chain(added).all(|l| others.clone().any(|c| knows(c, l)))
}

/// Whether the agent's file already takes something from `res` that is new there. (That the name is
/// among its words says too little.)
fn uses_ahead(s: &State, idx: &Index, res: &str, cc: &ContractChange, to: &Link, removed: &[String], added: &[String]) -> bool {
    use crate::changes::subject;
    let Some(f) = s.agents.get(to.agent).and_then(|a| idx.get(to.dep, a.worktree.as_deref()?)) else { return false };
    let takes = |n: &str| f.uses.iter().any(|(p, names)| names.contains(n) || names.contains("*") && res.ends_with(&format!("/{p}")));
    let known = |a: &String| removed.iter().any(|r| subject(r) == subject(a));
    // (what it has from another place already is not what it waited for)
    let wt = s.agents.get(to.agent).and_then(|a| a.worktree.as_deref()).unwrap_or("");
    let brought: Vec<String> = added.iter().filter(|a| !known(a) && !idx.still_there(res, wt, a) && crate::analyze::exported_name(a).is_none_or(takes)).cloned().collect();
    // (what taking it away again would ask)
    !asked_of(s, idx, res, to.dep, to.vias[0], to.agent, crate::contracts::asks(&brought, &[], &[]), cc, &cc.exports).is_empty()
}

/// What an agent has to do with a change of `res`, as its news says it.
fn link_in_words(res: &str, to: &Link) -> String {
    let (dep, via) = (to.dep, to.vias[0]);
    if dep == res {
        return match to.how {
            "plans to change" => "You plan to change this file",
            "claims" => "You claimed this file",
            "edits" => "You edit this file too",
            _ => "You read the version before it",
        }
        .to_string();
    }
    let whose = if to.how == "read" { format!("{}, which you read,", short(dep)) } else { format!("Your {}", short(dep)) };
    if let Some(api) = via.strip_prefix("calls ") {
        format!("{whose} calls {}, which that file serves", name(api, 200))
    } else if let Some(api) = via.strip_prefix("serves ") {
        format!("You plan to work on {}, which that file serves", name(api, 200))
    } else if let Some(m) = via.strip_prefix(TYPE_BETWEEN) {
        format!("{whose} has that type from {}", name(m, 200))
    } else if let Some((api, by)) = via.strip_prefix(SPEAKS).and_then(|v| v.rsplit_once(" of ")) {
        format!("{whose} calls {}, whose handler in {} uses that type", name(api, 200), name(by, 200))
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
}

/// What follows from a change for an agent, and when: an API that its copy does not have yet cannot be
/// matched there before the merge. `answers`: only what a route answers changed.
fn what_to_do(s: &State, res: &str, cc: &ContractChange, to: &Link, answers: bool) -> String {
    let (itself, via) = (to.dep == res, to.vias[0]);
    if !same_copy(s, cc, to.agent) {
        let (meets, shown) = where_it_is(s, cc, res, to.agent);
        return match itself {
            true => format!(": the two versions meet when {meets}. {shown}"),
            _ if via.starts_with("serves ") => format!(": your copy has the old version until {meets}. {shown}"),
            _ if answers => format!(": check what it reads from the answer, for when {meets}. {shown}"),
            _ => format!(": it has to match when {meets}, not before. {shown}"),
        };
    }
    match (itself, to.how) {
        (true, "read") => " — re-read it",
        (true, "edits") => "",
        (true, _) => " — start from the new version",
        (_, "read") => "",
        _ if via.starts_with("serves ") => "",
        _ if answers => " — check what it reads from the answer",
        _ if via.starts_with("calls ") || via.starts_with(SPEAKS) => " — update the call",
        _ => " — update it to match",
    }
    .to_string()
}

/// What of `asks`, by a change of `res`, is asked of the file `dep`, as `recipient` has it. In doubt
/// (a file this machine does not have the text of) all. `cc`: that change; `now`: the surface of `res`.
#[allow(clippy::too_many_arguments)]
fn asked_of(s: &State, idx: &Index, res: &str, dep: &str, via: &str, recipient: &str, asks: Vec<Ask>, cc: &ContractChange, now: &[String]) -> Vec<Ask> {
    let wt = s.agents.get(recipient).and_then(|a| a.worktree.as_deref()).unwrap_or_default();
    asked_in(idx, res, dep, via, wt, asks, cc, now)
}

/// The same of the file as the copy `wt` has it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn asked_in(idx: &Index, res: &str, dep: &str, via: &str, wt: &str, asks: Vec<Ask>, cc: &ContractChange, now: &[String]) -> Vec<Ask> {
    let file = idx.get(dep, wt);
    if let Some(m) = via.strip_prefix(TYPE_BETWEEN) {
        // (the text of a file on another machine shows nothing)
        let Some(f) = file.filter(|f| !f.names.is_empty()) else { return vec![] };
        let between = res.split_once('/').and_then(|(repo, _)| idx.get(&format!("{repo}/{m}"), wt));
        // (`view::snapshot`: a name it takes from a file is no member of the type)
        let taken = |n: &str| n.strip_prefix('.').is_some_and(|n| f.uses.values().any(|u| u.contains(n)));
        return crate::contracts::of_type_between(asks, now, &between.iter().flat_map(|f| &f.exports).collect::<Vec<_>>(), &|n| f.has(n) && !taken(n));
    }
    let Some(f) = file else { return asks };
    let mut asks = idx.without_replaced(res, f, asks, now);
    // (a barrel has it from another file now: there it asks what differs)
    let elsewhere = |n: &str| idx.from_elsewhere(res, f, n, cc.worktree.as_deref()?).map(|new| {
        let old: Vec<String> = cc.removed.iter().filter(|l| crate::analyze::exported_name(l) == Some(n)).cloned().collect();
        let (gone, come): (Vec<_>, Vec<_>) = (old.iter().filter(|l| !new.contains(l)).cloned().collect(), new.iter().filter(|l| !old.contains(l)).cloned().collect());
        !gone.is_empty() && !crate::contracts::asks(&gone, &come, &new).is_empty()
    });
    asks.retain(|a| match &a.what {
        crate::contracts::What::Drop(n) if a.exports => elsewhere(n) != Some(false),
        _ => true,
    });
    let imports = via.starts_with("imports") || f.imports.iter().any(|i| res.split_once('/').is_some_and(|(_, p)| p == i));
    let by_route = via.strip_prefix(SPEAKS).and_then(|v| v.rsplit_once(" of "));
    if by_route.is_some() || via.starts_with("calls ") && !imports {
        // (the text of a file on another machine shows nothing)
        let has = |n: &str| !f.names.is_empty() && f.has(n);
        let given = |a: &Ask| matches!(&a.what, crate::contracts::What::Give(n) if has(n));
        let asks = match by_route.zip(res.split_once('/')) {
            Some(((api, by), (repo, _))) => {
                let types = idx.spoken_at(&format!("{repo}/{by}"), api);
                asks.into_iter().filter(|a| crate::contracts::of_route(a, &types.takes, &types.gives, now, &has)).collect()
            }
            None => idx.asked_of_caller(res, f, asks, now, &has),
        };
        return asks.into_iter().filter(|a| !given(a)).collect();
    }
    crate::contracts::concerning(asks, &crate::contracts::Uses { has: &|n| idx.uses_name(res, Some(f), n, &|n| f.has(n)), takes: &|n| idx.takes_in(res, f, n, cc.worktree.as_deref()), imports })
}

/// The exports of `res` in `agent`'s own copy; none if that copy has no such file, None if the
/// copy is not known.
fn view_of(s: &State, idx: &Index, res: &str, agent: &str) -> Option<BTreeSet<String>> {
    let wt = s.agents.get(agent)?.worktree.clone()?;
    let indexed = idx.get(res, &wt);
    // (not as an older State wrote it down)
    let as_now = |f: &&crate::model::FileVer| !f.exports.is_empty() && indexed.is_none_or(|i| crate::analyze::comparable(&f.contract, &i.contract));
    if let Some(f) = s.files.get(res).and_then(|m| m.get(&wt)).filter(as_now) {
        return Some(f.exports.iter().cloned().collect());
    }
    indexed.map(|f| f.exports.clone()).or_else(|| idx.scanned.contains(&wt).then(BTreeSet::new))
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
    // (what is still to be had as before did not go)
    removed.retain(|l| !cc.worktree.as_deref().is_some_and(|wt| idx.still_there(res, wt, l)));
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

/// Who only read `res` in its own copy, with no plan to change it, and it changed in another: what
/// was read still holds there. The change is news once code of theirs uses the file.
fn keeps(s: &State, agent: &str, res: &str, how: &str, same_copy: bool) -> bool {
    let plan = || s.agents.get(agent).and_then(|a| a.intention.as_ref()).into_iter().flat_map(|i| &i.resources);
    let tasks = || s.tasks.values().filter(|t| t.status == "claimed" && t.holder() == Some(agent)).flat_map(|t| &t.resources);
    how == "read" && !same_copy && !plan().chain(tasks()).any(|r| patterns_overlap(r, res))
}

/// Whether `recipient` works in the very copy (worktree) where the change was made.
pub(crate) fn same_copy(s: &State, cc: &ContractChange, recipient: &str) -> bool {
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

/// For a change made in another copy: what brings it into the recipient's, and where to see it.
fn where_it_is(s: &State, cc: &ContractChange, res: &str, recipient: &str) -> (String, String) {
    let rel = res.strip_prefix("file:").and_then(|r| r.split_once('/')).map(|(_, p)| p).unwrap_or(res);
    let theirs = cc.worktree.as_ref().and_then(|w| s.worktrees.get(w));
    let branch = branch_now(s, res, cc);
    // a clone of its own does not have the other's branches before they are pushed
    let mine = s.agents.get(recipient).and_then(|a| s.worktrees.get(a.worktree.as_ref()?));
    let apart = theirs.zip(mine).is_some_and(|(t, m)| t.store != m.store && !t.store.is_empty() && !m.store.is_empty());
    let named = !branch.is_empty() && !on_no_branch(&branch);
    let one_branch = named && agent_branch(s, recipient).as_ref() == Some(&branch);
    let meets = if one_branch {
        "you pull it".to_string()
    } else if !named {
        "the two are merged".to_string()
    } else {
        format!("{} is merged into yours", name(&branch, 100))
    };
    let shown = match theirs {
        Some(w) if w.branch != branch && !named => "It is on no branch, and no longer checked out there".to_string(),
        Some(w) if w.branch != branch && apart => format!("It is in another clone, on {}", name(&branch, 100)),
        Some(w) if w.branch != branch => format!("See it: {}", git_show(&branch, rel)),
        Some(w) if w.updated >= cc.ts && !w.dirty.iter().any(|d| d.path == rel) => {
            if !w.upstream.is_empty() && w.unpushed == 0 {
                format!("See it: `git fetch`, then {}", git_show(&w.upstream, rel))
            } else if one_branch || apart {
                "It is committed there and not pushed yet".to_string()
            } else {
                format!("See it: {}", git_show(w.rev(), rel))
            }
        }
        _ => "It is not committed there yet".to_string(),
    };
    (meets, shown)
}

/// The command that shows a file as a branch has it, or words for it where a name in it is not safe.
pub(crate) fn git_show(branch: &str, rel: &str) -> String {
    match crate::shell::safe(&format!("{branch}:{rel}")) {
        Some(what) => format!("`git show {what}`"),
        None => format!("git show of {} on {}", name(rel, 200), name(branch, 100)),
    }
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
    // the types that the handlers of the routes it calls have from other files
    let calls: Vec<(String, String)> = deps.iter().filter_map(|(r, via)| Some((r.clone(), via.strip_prefix("calls ")?.to_string()))).collect();
    for (by, api) in calls {
        let via = format!("{SPEAKS}{api} of {}", by.split_once('/').map(|x| x.1).unwrap_or(&by));
        deps.extend(idx.spoken_from(&by, &api).into_iter().map(|r| (r, via.clone())));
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
pub fn late_arrival(s: &State, idx: &Index, agent: &str, resource: &String, how: &str, now: Ms, out: &mut Vec<Body>) {
    for (r, via) in builds_on(s, idx, resource, now - OVERLAP_WINDOW) {
        for cc in s.changes_of(&r).filter(|cc| cc.ts >= now - OVERLAP_WINDOW) {
            contract_notice(s, idx, &r, cc, &Link { agent, dep: resource, vias: &[&via], how }, out);
        }
    }
}

/// The files `agent` says it will change, by name: a pattern (`src/*`) says too little to look for
/// news about each file it covers.
pub fn plan_arrival(s: &State, idx: &Index, agent: &str, files: &[String], now: Ms, out: &mut Vec<Body>) {
    for r in files.iter().filter(|r| by_name(r)).take(10) {
        late_arrival(s, idx, agent, r, "plans to change", now, out);
    }
}

/// The copy `wt` was committed, pushed or put on another branch: news of its changes that still waits
/// says where they are now.
pub fn still_waiting(s: &State, wt: &Worktree, out: &mut Vec<Body>) {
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

/// The copy `wt` of `res` has a new version (a pull, an edit): news about changes elsewhere that
/// its agents have not seen yet, and that this version already has, is taken back.
pub fn caught_up(s: &State, idx: &Index, res: &str, wt: Option<&str>, out: &mut Vec<Body>) {
    let Some(wt) = wt else { return };
    for cc in s.changes_of(res).filter(|cc| cc.worktree.as_deref() != Some(wt)) {
        for a in cc.told.keys().filter(|a| s.agents.get(*a).and_then(|a| a.worktree.as_deref()) == Some(wt)) {
            if s.undelivered(a, &cc.key(res)).is_some() && news_to(s, idx, res, cc, a, None) == (vec![], vec![]) {
                out.push(notify(a, "withdrawn", "info", String::new(), vec![], cc.key(res)));
            }
        }
    }
}

/// The copy `wt` of `res` has a new version: what a change took out of another file there may be here
/// now, and for whoever uses it be where it was (`Index::still_there`). News of that change that still
/// waits is taken back when it asks nothing more, and the problem it made is closed.
pub fn moved_here(s: &State, idx: &Index, res: &str, wt: Option<&str>, out: &mut Vec<Body>) {
    let Some((wt, now)) = wt.and_then(|wt| Some((wt, idx.get(res, wt)?))) else { return };
    let serves = now.exports.iter().any(|l| l.starts_with("route "));
    let here = |l: &String| if crate::contracts::route_path(l).is_some() { serves } else { now.exports.contains(l) };
    let others = s.contract_changes.keys().filter(|r| r.as_str() != res && crate::index::same_repo(r, res));
    for (r, cc) in others.flat_map(|r| s.changes_of(r).map(move |cc| (r, cc))).filter(|(_, cc)| cc.worktree.as_deref() == Some(wt) && !cc.notified.is_empty()) {
        if !cc.removed.iter().any(|l| here(l) && idx.still_there(r, wt, l)) {
            continue;
        }
        for a in cc.notified.iter().filter(|a| live(s, a)) {
            let (waits, problem) = (s.undelivered(a, &cc.key(r)).is_some(), s.open_conflict_by_key(&format!("dep:{r}:{a}")).filter(|c| c.agents.first() == cc.agent.as_ref()));
            if !waits && problem.is_none() {
                continue;
            }
            let (removed, added) = news_to(s, idx, r, cc, a, None);
            let asks = crate::contracts::asks(&removed, &added, &cc.exports);
            let dep = problem.and_then(|c| c.resources.get(1));
            let asks = match dep.filter(|d| *d != r) {
                Some(dep) => asked_of(s, idx, r, dep, "imports", a, asks, cc, &cc.exports),
                None => asks,
            };
            if asks.is_empty() {
                out.extend(waits.then(|| notify(a, "withdrawn", "info", String::new(), vec![], cc.key(r))));
                out.extend(problem.map(|c| Body::ConflictResolved { id: c.id.clone(), by: "system".into(), note: format!("what went from {} is where its users find it again", short(r)) }));
            }
        }
    }
}

/// How a dependency problem ends whose change is no longer there.
pub const TAKEN_BACK: &str = "the change was taken back";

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
            let asks = if dep == res { asks } else { asked_of(s, idx, res, dep, "imports", a, asks, cc, now) };
            // a file nobody has edited there since fits what is there again
            let place = s.agents.get(a).and_then(|a| a.worktree.as_ref());
            let adapted = s.touches.get(dep).is_some_and(|t| t.values().any(|t| t.last_write > c.created && t.worktree.as_ref() == place));
            if nothing || asks.is_empty() || !cc.stands() && !adapted {
                out.push(Body::ConflictResolved { id: c.id.clone(), by: "system".into(), note: TAKEN_BACK.into() });
            }
        }
    }
}

/// The dependent file of the problem `id` was compared with the change: the problem ends, or its agent
/// hears what is still missing.
pub fn checked(s: &State, idx: &Index, id: &String, agent: &str, verdict: &str, evidence: &str, out: &mut Vec<Body>) {
    let Some(c) = s.conflicts.get(id).filter(|c| c.status == "open" && c.kind == "dependency") else { return };
    let (res, dep) = (c.resources.first().cloned().unwrap_or_default(), c.resources.get(1).cloned().unwrap_or_default());
    // the problem is `agent`'s, the edit that solved it may be another's in the same folder
    let place = |a: &str| s.agents.get(a).and_then(|a| a.worktree.as_deref());
    let writers = s.touches.get(&dep).into_iter().flatten().filter(|(a, t)| t.last_write > 0 && place(a) == place(agent));
    let by = writers.max_by_key(|(_, t)| t.last_write).map(|(a, _)| a.as_str()).unwrap_or(agent);
    match verdict {
        "ok" => out.push(Body::ConflictResolved { id: id.clone(), by: by.to_string(), note: format!("{} adapted {}: {evidence}", s.agent_label(by), short(&dep)) }),
        "missing" => {
            // a change that is not in its copy: what is missing is for the merge
            let elsewhere = s.changes_of(&res).find(|cc| cc.agent.as_ref() == c.agents.first()).filter(|cc| !same_copy(s, cc, agent) && news_to(s, idx, &res, cc, agent, None) != (vec![], vec![]));
            let when = elsewhere.map(|cc| format!(" It has to match when {}, not before.", where_it_is(s, cc, &res, agent).0)).unwrap_or_default();
            out.push(notify(agent, "check", "warn", format!("{} still does not match the new API of {}: {evidence}.{when}", short(&dep), short(&res)), vec![res.clone(), dep.clone(), id.clone()], format!("check:{id}")));
        }
        // the verdict is on the problem; the agent has heard of the change itself, and a line
        // about what State cannot tell asked for nothing (48 of them in one run, no reaction)
        _ => crate::reactor::unchecked(s, id, out),
    }
}
