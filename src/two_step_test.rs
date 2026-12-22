//! Should a change reach the sessions two steps away? Measured on a recorded case, without new
//! agent runs: the fifty-agent shop (github.com/diane-memory/fifty-shades-of-agents) has State's
//! event log of each run and the shop's code. This replays a log through State's own fold, builds
//! State's own index from the run's final code, and at every public API change asks who the
//! current rule tells (the files that depend on the changed one directly) and whom a rule two
//! steps deep would add; then whether those added sessions later touched what changed.
//!
//! Run: `STATE_CASE=/path/to/runs cargo test two_step -- --ignored --nocapture`, where the folder
//! holds `run-N/events.jsonl` (the recorded log, unzipped) and the run's code, `run-N/src/...` (`git archive run-N`).

use crate::analyze::analyze_path;
use crate::index::{file_res, Index};
use crate::model::{Body, Event, State};
use crate::reactor::agents_on;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const WINDOW: i64 = 2 * 3600 * 1000;

/// What the reactor treats as depending on `res`: the index's dependents, declared edges, and the
/// APIs the file serves.
fn deps(idx: &Index, s: &State, res: &str) -> BTreeSet<String> {
    let mut d: BTreeSet<String> = idx.dependents(res).into_iter().map(|d| d.resource).collect();
    for e in &s.edges {
        if e.to == *res && (e.rel == "depends_on" || e.rel == "uses") {
            d.insert(e.from.clone());
        }
    }
    if let Some(m) = idx.files.get(res) {
        for f in m.values() {
            for api in &f.api_provided {
                d.insert(crate::index::api_res(api));
            }
        }
    }
    d.remove(res);
    d
}

pub(crate) fn files(root: &std::path::Path, rel: &str, out: &mut Vec<String>) {
    for e in std::fs::read_dir(root.join(rel)).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if e.path().is_dir() {
            if name != "node_modules" && !name.starts_with('.') {
                files(root, &r, out);
            }
        } else if crate::analyze::is_code(&r) {
            out.push(r);
        }
    }
}

/// Counts over one run. A notice is a (session, change) pair; "wrote" means the session edited the
/// changed file, the file it is on or a file between them within the two hours after the change.
#[derive(Default, Debug)]
struct Tally {
    /// public API changes in the log
    changes: usize,
    /// sessions the current rule links to a change (on the file or a direct dependent)
    one_step: usize,
    one_step_wrote: usize,
    /// changes where a two-step rule would add someone
    changes_with_more: usize,
    /// sessions a two-step rule adds
    added: usize,
    added_wrote: usize,
    /// of those, the ones the current rule tells within two hours anyway: they touch the changed
    /// file or the file between, or the file between changes its own public API
    added_told_anyway: usize,
    /// added, not told anyway, and wrote: the notices a two-step rule would add that might be used
    added_new_and_wrote: usize,
}

/// A run's recorded log.
pub(crate) fn case_events(dir: &std::path::Path) -> Vec<Event> {
    let raw = std::fs::read_to_string(dir.join("events.jsonl")).expect("run-N/events.jsonl (gunzip the recorded log)");
    raw.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// State's index of a run's final code, under the repository id its log uses.
pub(crate) fn case_index(dir: &std::path::Path, events: &[Event]) -> Index {
    let repo = events.iter().find_map(|e| match &e.body {
        Body::ContractChanged { resource, .. } => resource.strip_prefix("file:").and_then(|r| r.split_once('/')).map(|(r, _)| r.to_string()),
        _ => None,
    }).unwrap();
    let mut idx = Index::default();
    let mut rels = Vec::new();
    files(dir, "", &mut rels);
    for rel in &rels {
        if let Some(info) = analyze_path(dir, rel) {
            idx.put(file_res(&repo, rel), "final", Arc::new(info));
        }
    }
    idx
}

fn run(dir: &std::path::Path) -> Tally {
    let events = case_events(dir);
    let idx = case_index(dir, &events);
    // who wrote which file when, and which files changed their API when
    let mut touches: Vec<(i64, String, String, bool)> = Vec::new();
    let mut api_changes: Vec<(i64, String)> = Vec::new();
    for e in &events {
        match &e.body {
            Body::Touched { agent, resource, action, .. } => touches.push((e.ts, agent.clone(), resource.clone(), action != "read")),
            Body::ContractChanged { resource, .. } => api_changes.push((e.ts, resource.clone())),
            _ => {}
        }
    }
    let after = |a: &str, files: &BTreeSet<String>, from: i64, write: bool| {
        touches.iter().any(|(t, w, r, wr)| *t > from && *t <= from + WINDOW && w == a && files.contains(r) && (*wr || !write))
    };
    let mut t = Tally::default();
    let mut s = State::default();
    for e in &events {
        s.apply(e);
        let Body::ContractChanged { agent, resource, .. } = &e.body else { continue };
        t.changes += 1;
        let now = e.ts;
        let author = agent.clone().unwrap_or_default();
        let others = |a: &String| !s.same_family(&author, a);
        let d1 = deps(&idx, &s, resource);
        let mut near: BTreeSet<String> = d1.clone();
        near.insert(resource.clone());
        // agents the current rule links: on the file or a direct dependent
        let mut linked1: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for d in &near {
            for (a, _) in agents_on(&s, d, now - WINDOW, now) {
                if others(&a) {
                    linked1.entry(a).or_default().insert(d.clone());
                }
            }
        }
        // two steps: dependents of the dependents, and through which middle file
        let mut d2: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for m in d1.iter().filter(|m| m.starts_with("file:")) {
            for x in deps(&idx, &s, m) {
                if !near.contains(&x) {
                    d2.entry(x).or_default().insert(m.clone());
                }
            }
        }
        for (a, on) in &linked1 {
            t.one_step += 1;
            let mut what = on.clone();
            what.insert(resource.clone());
            t.one_step_wrote += after(a, &what, now, true) as usize;
        }
        // (middle files, files it is on) per added session
        let mut added: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> = BTreeMap::new();
        for (x, middles) in &d2 {
            for (a, _) in agents_on(&s, x, now - WINDOW, now) {
                if others(&a) && !linked1.contains_key(&a) {
                    let e = added.entry(a).or_default();
                    e.0.extend(middles.iter().cloned());
                    e.1.insert(x.clone());
                }
            }
        }
        t.changes_with_more += !added.is_empty() as usize;
        for (a, (middles, on)) in &added {
            t.added += 1;
            let mut near_it = middles.clone();
            near_it.insert(resource.clone());
            let mut all = near_it.clone();
            all.extend(on.iter().cloned());
            let wrote = after(a, &all, now, true);
            let anyway = after(a, &near_it, now, false)
                || api_changes.iter().any(|(ts, r)| *ts > now && *ts <= now + WINDOW && middles.contains(r));
            t.added_wrote += wrote as usize;
            t.added_told_anyway += anyway as usize;
            t.added_new_and_wrote += (wrote && !anyway) as usize;
        }
    }
    t
}

#[test]
#[ignore]
fn two_step() {
    let root = std::path::PathBuf::from(std::env::var("STATE_CASE").expect("STATE_CASE: the folder with run-N/"));
    for r in 1..=3 {
        let dir = root.join(format!("run-{r}"));
        if dir.exists() {
            println!("run-{r}: {:?}", run(&dir));
        }
    }
}
