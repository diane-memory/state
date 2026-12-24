//! Which agent a session is, and that it is alive: a session becomes an agent with its first step or
//! call, and every later one keeps what it holds.

use crate::engine::Engine;
use crate::git::GitInfo;
use crate::index::parts_of;
use crate::model::*;
use crate::params::{projects_at_work, projects_with};
use crate::words::{line, name};

pub fn agent_id(kind: &str, session: &str) -> String {
    // hash the whole id: time-prefixed session ids (UUIDv7) share their first characters; 10 hex
    // digits keep ids unique across many machines sharing one workspace
    format!("{}-{}", crate::families::kept(kind), &crate::index::hash_hex(session.as_bytes())[..10])
}

/// The name in a teammate's id, `a<name>-<16 hex digits>`. An ordinary subagent's is `a<16 hex digits>`.
pub fn name_in_id(id: &str) -> Option<&str> {
    let (name, digits) = id.strip_prefix('a')?.rsplit_once('-')?;
    (!name.is_empty() && digits.len() == 16 && digits.bytes().all(|b| b.is_ascii_hexdigit())).then_some(name)
}

/// Whether a session `<lead>/<id>` is a teammate that runs in its lead's process, not a subagent. The
/// tool that started it said so (hooks.rs), or its id has its name in it, which its hooks give as its
/// `role`. Where neither is so it is a subagent, and nothing is said of it to its family.
pub fn is_teammate(engine: &Engine, kind: &str, session: &str, role: Option<&str>) -> bool {
    let Some((_, id)) = session.split_once('/').filter(|_| kind == "claude") else { return false };
    if role.is_some() && name_in_id(id) == role {
        return true;
    }
    let said = engine.live.lock().unwrap().teammates.contains(session);
    said || engine.read(|s| s.agents.get(&agent_id(kind, session)).is_some_and(|a| a.teammate))
}

/// The name a session goes by on this machine. A session the workspace knows on another machine
/// (resumed here, or this machine joined again under a new name) is an agent of its own here,
/// `<session>@<machine>`: an edge speaks only for its machine, so under the other one's name nothing
/// it does would reach the team.
pub fn session_here(engine: &Engine, kind: &str, session: &str) -> String {
    let (root, sub) = session.split_once('/').map(|(r, s)| (r, Some(s))).unwrap_or((session, None));
    let away = engine.edge.as_ref().filter(|_| engine.read(|s| s.agents.get(&agent_id(kind, root)).map(|a| !engine.here(&a.cwd)).unwrap_or(false)));
    match (away, sub) {
        (None, _) => session.to_string(),
        (Some(e), None) => format!("{root}@{e}"),
        (Some(e), Some(s)) => format!("{root}@{e}/{s}"),
    }
}

/// How an agent is called: its kind, the folder it works in, and a subagent's role. (A folder's name
/// is someone's words too, and a role's.)
pub fn called(kind: &str, place: &str, role: Option<&str>) -> String {
    let place = std::path::Path::new(place).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut called = line(kind, 40);
    for part in [(place.as_str(), 90), (role.unwrap_or(""), 32)].into_iter().filter(|(p, _)| !p.is_empty()) {
        called = format!("{called} · {}", name(part.0, part.1));
    }
    called
}

/// Whether an agent can be called `name`, which another machine gave it: parts such as `called`
/// makes, each one word or in quotes, and not the human's or the supervisor's name.
pub fn is_name(name: &str) -> bool {
    let outside_quotes = name.split('"').step_by(2).flat_map(|s| s.split(" · "));
    let quotes_close = name.matches('"').count() % 2 == 0;
    !crate::identities::reserved(name) && quotes_close && line(name, 200) == name && outside_quotes.into_iter().all(|w| crate::words::one_word(w.as_bytes()))
}

/// Ensure the agent exists and is current; returns its id and git context.
pub fn ensure_agent(engine: &Engine, kind: &str, session: &str, cwd: &str) -> (String, Option<GitInfo>, Vec<Body>) {
    ensure_agent_as(engine, kind, session, cwd, None, true)
}

/// `role` names a subagent ("Explore", "general-purpose"…): it becomes its own agent, labelled
/// after its parent's place.
/// `may_move`: the call may move a known agent to another worktree. Only the start of a session
/// or of a turn does: an agent that reads or edits files in another worktree (an extra folder it
/// was given) still works where it started.
pub fn ensure_agent_as(engine: &Engine, kind: &str, session: &str, cwd: &str, role: Option<&str>, may_move: bool) -> (String, Option<GitInfo>, Vec<Body>) {
    let id = agent_id(kind, session);
    let info = if cwd.is_empty() { None } else { engine.place(cwd) };
    // (a session stays in its workspace: what it visits elsewhere is not told there)
    let elsewhere = || !cwd.is_empty() && engine.git_info(cwd).is_some_and(|i| engine.kept_elsewhere(&i).is_some());
    if !may_move || info.is_none() && elsewhere() {
        let home = engine.read(|st| st.agents.get(&id).and_then(|a| a.worktree.clone().map(|w| (w, a.cwd.clone(), a.status.clone(), a.last_seen))));
        // a home on another machine says nothing about the file here: the call's own folder counts
        if let Some((w, home_cwd, status, seen)) = home.filter(|(w, ..)| engine.here(w)) {
            if info.as_ref().map(|i| i.toplevel != w).unwrap_or(true) {
                let bodies = sign_of_life(&id, &status, seen);
                return (id, engine.place(&engine.real(&home_cwd)), bodies);
            }
        }
    }
    let cwd = &engine.ns(cwd);
    let wt = info.as_ref().map(|i| i.toplevel.clone());
    let branch = info.as_ref().map(|i| i.branch.clone());
    let called = called(kind, wt.as_deref().unwrap_or(cwd), role);
    let teammate = is_teammate(engine, kind, session, role);
    let mut bodies = Vec::new();
    if let Some(f) = engine.follower.lock().unwrap().clone() {
        if let Some(i) = info.as_ref() {
            f.note_git(cwd, i);
        }
        if !session.starts_with("mcp") {
            f.local_agents.lock().unwrap().insert((kind.to_string(), cwd.to_string()), (id.clone(), engine.now()));
        }
    }
    let (known, status, seen) = engine.read(|st| match st.agents.get(&id) {
        // (no repository here says nothing against the one its files are in: `works_on`)
        Some(a) => (a.cwd == *cwd && a.teammate == teammate && a.worktree == wt && a.branch == branch && info.as_ref().is_none_or(|i| a.repo.as_ref() == Some(&i.repo)), a.status.clone(), a.last_seen),
        None => (false, String::new(), 0),
    });
    if !known {
        bodies.push(Body::AgentSeen { agent: id.clone(), kind: kind.into(), name: called, session: session.into(), cwd: cwd.into(), repo: info.as_ref().map(|i| i.repo.clone()), worktree: wt, branch, teammate });
    } else {
        bodies.extend(sign_of_life(&id, &status, seen));
    }
    (id, info, bodies)
}

/// An agent on no machine (remote MCP, or hooks that go straight to a server) says which files it is
/// on, and nothing else says where it works: in their repository, until it names files of another one.
/// Else it would be nobody to those who work there, and they to it. `named`: as it wrote them, where a
/// path that several projects have says nothing.
pub fn works_on(engine: &Engine, agent: &str, named: &[String], resources: &[String]) {
    if !engine.remote {
        return;
    }
    // (what costs little first: the files of all projects are gone through for `sure`)
    let Some(a) = engine.read(|s| s.agents.get(agent).filter(|a| a.worktree.is_none() && crate::identities::edge_of(&a.cwd).is_none()).cloned()) else { return };
    let sure = |repo: &str, rel: &str| {
        let mut in_ = projects_with(engine, |path| path == rel);
        if in_.is_empty() {
            in_ = projects_at_work(engine);
        }
        in_.len() == 1 && in_.contains(repo)
    };
    let theirs = |(n, r): (&String, &String)| parts_of(r).filter(|(repo, rel)| !repo.is_empty() && (n.starts_with("file:") || sure(repo, rel))).map(|(repo, _)| repo.to_string());
    let Some(repo) = named.iter().zip(resources).find_map(theirs) else { return };
    if a.repo.as_ref() != Some(&repo) && projects_at_work(engine).contains(&repo) {
        let _ = engine.commit(agent, None, vec![Agent { repo: Some(repo), branch: None, ..a }.seen()]);
    }
}

/// A known session takes a step: it is active. One whose steps record nothing (it runs tests, it
/// thinks) says so every 2 minutes: "last step 12 min ago" must be true, and its task's lease
/// lives on it.
fn sign_of_life(id: &str, status: &str, seen: Ms) -> Vec<Body> {
    if status != "active" {
        vec![Body::AgentState { agent: id.into(), status: "active".into() }]
    } else if seen < now_ms() - 2 * 60_000 {
        vec![Body::Acked { agent: id.into(), ids: vec![] }]
    } else {
        vec![]
    }
}

/// An agent this step introduces, on an edge: its replica learns of it only when the cloud has
/// answered, and the briefing goes out now.
pub fn first_met(engine: &Engine, bodies: &[Body]) -> Option<Agent> {
    engine.follower.lock().unwrap().as_ref()?;
    bodies.iter().find_map(|b| match b {
        Body::AgentSeen { agent, kind, name, session, cwd, repo, worktree, branch, teammate } => Some(Agent { id: agent.clone(), kind: kind.clone(), name: name.clone(), session: session.clone(), cwd: cwd.clone(), repo: repo.clone(), worktree: worktree.clone(), branch: branch.clone(), teammate: *teammate, ..Default::default() }),
        _ => None,
    })
}

/// Leases of this agent's family that are past half their time: renewed from now. Asked at most
/// once per 30 s per claim from this machine (an edge sees its own renewal only after a round trip).
pub fn renewals(engine: &Engine, agent: &str, kind: &str, session: &str) -> Vec<Body> {
    let now = engine.now();
    let family = session.split('/').next().unwrap_or(session);
    // a lock someone is waiting for is not renewed: it runs out unless its holder releases it first;
    // nor is one that ran out (`locktable::renews`)
    let lease = crate::engine::lease_ms();
    let due: Vec<(String, Ms)> = engine.read(|st| {
        let mut due: Vec<(String, Ms)> = st.claims.values().filter(|c| st.in_family(&c.agent, kind, family) && crate::locktable::renews(c.lease_ms, c.expires, now, crate::claims::waited_for(st, c))).map(|c| (c.id.clone(), c.lease_ms)).collect();
        // a task is held on a lease too, which runs from the last thing its session did that the
        // log knows of: a step that leaves no other mark there (a test run, a file read again)
        // renews it like a lock
        if due.is_empty() {
            let task = st.tasks.values().find(|t| (t.status == "claimed" || t.status == "blocked") && t.holder().map(|h| st.in_family(h, kind, family)).unwrap_or(false));
            due.extend(task.filter(|_| st.agents.values().filter(|a| st.in_family(&a.id, kind, family)).all(|a| a.last_seen < now - lease / 2)).map(|t| (t.id.clone(), lease)));
        }
        due
    });
    if due.is_empty() {
        return vec![];
    }
    let mut live = engine.live.lock().unwrap();
    live.renewed.retain(|_, t| now - *t < 10 * 60_000);
    due.into_iter()
        .filter(|(id, _)| {
            let fresh = live.renewed.get(id).map(|t| now - t > 30_000).unwrap_or(true);
            if fresh {
                live.renewed.insert(id.clone(), now);
            }
            fresh
        })
        .map(|(id, lease)| Body::ClaimRenewed { id, agent: agent.to_string(), expires: now + lease })
        .collect()
}

/// A tool call is a sign of life as a hook is: agents without hooks have no other.
pub fn alive(engine: &Engine, agent: &str) {
    let me = engine.read(|st| st.agents.get(agent).filter(|a| a.status != "ended").map(|a| (a.kind.clone(), a.session.clone())));
    if let Some((kind, session)) = me {
        let _ = engine.commit(agent, None, renewals(engine, agent, &kind, &session));
    }
}
