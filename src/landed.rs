//! What others have ready for an agent that waits. An agent that asked a neighbour to push would
//! sleep blindly: git tells it nothing before it asks, and State sees the neighbour's copy, so it
//! can say when the work is there. (State makes no network call for this: it knows what the copies
//! on its machines have pushed.)

use crate::engine::Engine;
use crate::git::{git, short_sha};
use crate::index::{hash_hex, path_of};
use crate::model::{now_ms, CommitRec, Ms, State, Worktree};
use crate::words::quote;
use std::path::Path;

/// `news`: the work itself, in one line each. `seen`: heads that need not be looked at again in
/// this wait.
pub struct Landed {
    pub news: Vec<String>,
    pub seen: Vec<String>,
}

/// Another copy of the project whose commit this agent can have now: `shared` when both are
/// worktrees of one repository, else it is pushed.
struct Copy {
    at: Worktree,
    who: String,
    shared: bool,
}

/// What is there for `me` and not in its copy. `wanted`: only work on these files. `seen`: from the
/// last look of the same wait; None on the first, when the commits on others' branches are what
/// there was, not what came, except for files asked for by name: those are what it waits for.
pub fn landed(engine: &Engine, me: &str, wanted: &[String], seen: Option<&[String]>) -> Landed {
    let known = seen.unwrap_or_default();
    let mut out = Landed { news: vec![], seen: known.to_vec() };
    let Some((mine, copies)) = copies(engine, me) else { return out };
    for c in copies {
        let head = &c.at.head;
        if out.seen.contains(head) {
            continue;
        }
        if c.shared && seen.is_none() && wanted.is_empty() || has(engine, &mine, head) {
            out.seen.push(head.clone());
        } else if wanted.is_empty() || wanted.iter().any(|res| differs(engine, &mine, &c.at, res)) {
            out.news.push(line(&c));
            out.seen.push(head.clone());
        }
    }
    out
}

fn copies(engine: &Engine, me: &str) -> Option<(Worktree, Vec<Copy>)> {
    engine.read(|s| {
        let mine = s.worktrees.get(s.agents.get(me)?.worktree.as_ref()?)?;
        let ready = |o: &&Worktree| {
            let pushed = !o.upstream.is_empty() && o.upstream == mine.upstream && o.unpushed == 0;
            o.path != mine.path && o.repo == mine.repo && !o.head.is_empty() && o.head != mine.head && (o.one_store(mine) || pushed) && !o.agent.as_ref().is_some_and(|a| s.same_family(a, me))
        };
        let copy = |o: &Worktree| Copy { at: o.clone(), who: o.agent.as_ref().map_or_else(|| o.name.clone(), |a| owner(s, a)), shared: o.one_store(mine) };
        Some((mine.clone(), s.worktrees.values().filter(ready).map(copy).collect()))
    })
}

/// Whose copy it is, and whether anybody will still change it there.
fn owner(s: &State, a: &str) -> String {
    let over = s.session_over(a);
    format!("{}{}", s.agent_label(a), if over { ", whose session is over" } else { "" })
}

/// Whether the commit is part of what this copy is on. (One that was never fetched is not.)
fn has(engine: &Engine, mine: &Worktree, commit: &str) -> bool {
    !engine.remote && git(&engine.real(&mine.path), &["merge-base", "--is-ancestor", commit, "HEAD"]).is_some()
}

/// Whether the other copy has committed another version of the file than the one this copy started
/// from: what its agent changed itself is no news to it.
fn differs(engine: &Engine, mine: &Worktree, other: &Worktree, res: &str) -> bool {
    if res.ends_with('*') {
        return true; // a folder: any work may be the one it waits for
    }
    let rel = path_of(res);
    if other.dirty.iter().any(|d| d.path == rel) {
        return false;
    }
    let Some(theirs) = committed(engine, other, rel).unwrap_or_else(|| version(engine, &other.path, res)) else { return changed(engine, other, rel) };
    let root = engine.real(&mine.path);
    let base = |with: &str| git(&root, &["merge-base", "HEAD", with]).map(|b| b.trim().to_string());
    let started = (!engine.remote).then(|| base(&other.head).or_else(|| base("@{upstream}"))).flatten();
    let ours = match started {
        Some(b) => git(&root, &["show", &format!("{b}:{rel}")]).map(|t| hash_hex(t.as_bytes())),
        None => version(engine, &mine.path, res),
    };
    ours != Some(theirs)
}

/// A copy on another machine, whose files are not known here: whether what it committed of late
/// changed the file. Rather yes than no when its commit was not told: a wait that ends too early
/// can go on, one that misses the push it was for cannot.
fn changed(engine: &Engine, other: &Worktree, rel: &str) -> bool {
    const LATELY: Ms = 3_600_000;
    if !engine.remote && Path::new(&engine.real(&other.path)).is_dir() {
        return false; // it is on this machine, and the file is not in it
    }
    engine.read(|s| {
        // (a rebase gives the commit another name, and nobody tells of it again)
        let named = |c: &CommitRec| c.worktree == other.path && c.subject == other.subject;
        let told = s.commits.iter().position(|c| c.sha == other.head).or_else(|| s.commits.iter().position(named));
        let on_file = |c: &CommitRec| c.worktree == other.path && now_ms() - c.ts < LATELY && c.files.iter().any(|f| f == rel);
        // (the newest are first: one made after the commit that is there is told of already, and not there yet)
        told.is_none_or(|at| s.commits.iter().skip(at).any(on_file))
    })
}

/// The version in the commit that is there to pull, when the copy is on this machine (None: it is not;
/// Some(None): the commit has no such file). Not the one on the disk: its agent may be writing the
/// next one this moment, and the scan does not know yet.
fn committed(engine: &Engine, other: &Worktree, rel: &str) -> Option<Option<String>> {
    let dir = engine.real(&other.path);
    let here = !engine.remote && Path::new(&dir).is_dir();
    here.then(|| git(&dir, &["show", &format!("{}:{rel}", other.head)]).map(|t| hash_hex(t.as_bytes())))
}

/// The version of a file in a copy: read there when it is on this machine, else as its machine
/// told it.
fn version(engine: &Engine, wt: &str, res: &str) -> Option<String> {
    let here = (!engine.remote).then(|| std::fs::read(Path::new(&engine.real(wt)).join(path_of(res))).ok()).flatten();
    here.map(|t| hash_hex(&t)).or_else(|| engine.index.read().unwrap().get(res, wt).map(|f| f.hash.clone()))
}

fn line(c: &Copy) -> String {
    let (w, who) = (&c.at, &c.who);
    let commit = format!("{} {}", short_sha(&w.head), quote(&w.subject));
    if c.shared {
        format!("There now: {commit}, on {} in the copy of {who}.", w.branch)
    } else {
        format!("On {} now, and not in your copy: {commit}, as in the copy of {who}. git pull --rebase brings it.", w.upstream)
    }
}
