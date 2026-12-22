//! Pending news on its way to an agent: which of it goes out with this step, which waits for the next
//! digest, and how it reads.

use crate::engine::Engine;
use crate::model::*;
use crate::words::line;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering::Relaxed;

/// How many characters of news one answer carries (one message may be `words::MESSAGE` long).
const NEWS_MAX: usize = 8_000;

/// How long news that is neither urgent nor about what an agent is doing waits, so that it comes
/// as one short digest instead of a line on every step (`STATE_QUIET_MIN`, default 10).
pub fn quiet_ms() -> Ms {
    std::env::var("STATE_QUIET_MIN").ok().and_then(|v| v.parse::<f64>().ok()).map(|m| (m * 60_000.0) as Ms).unwrap_or(10 * 60_000)
}

/// Pending notifications for an agent, rendered compactly, then marked delivered.
pub fn deliver(engine: &Engine, agent: &str, max: usize) -> String {
    deliver_for(engine, agent, max, None)
}

/// Pending news for an agent in a step that works on `focus` (None: a task boundary or an explicit
/// state_sync, where everything goes). Urgent news ([act]) and news about the files this step
/// touches go out now; the rest waits for the agent's next digest. With many agents most news is
/// about someone else's work: delivered on every step, it would crowd out the agent's own.
pub fn deliver_for(engine: &Engine, agent: &str, max: usize, focus: Option<&[String]>) -> String {
    deliver_within(engine, agent, max, NEWS_MAX, focus)
}

/// `room`: how many characters of news fit in this answer. What does not fit stays pending; the
/// first item always goes.
pub fn deliver_within(engine: &Engine, agent: &str, max: usize, room: usize, focus: Option<&[String]>) -> String {
    let now = now_ms();
    let due = match focus {
        None => true,
        Some(_) => engine.live.lock().unwrap().digest.get(agent).map(|t| now - t >= quiet_ms()).unwrap_or(true),
    };
    let recent: std::collections::HashSet<String> = {
        let live = engine.live.lock().unwrap();
        live.urgent.get(agent).map(|m| m.iter().filter(|(_, t)| now - **t < quiet_ms()).map(|(k, _)| k.clone()).collect()).unwrap_or_default()
    };
    // a subject the agent heard about within the quiet period waits for the digest, whether it
    // went out as urgent or with a step on its file: the agent already knows that file is busy
    // (so is a file it already heard news about with an earlier step: one heads-up per file per
    // quiet period, however many branches change it; the rest comes with the digest)
    // (an [fyi] does not use that up for news of the same subject that asks something)
    let fresh = |n: &Notification| n.key.is_empty() || !recent.contains(&n.key) && !(n.severity == "info" && recent.contains(&format!("~{}", n.key)));
    // (a task given to it, or a note on its task, is a message to it)
    let urgent = |n: &Notification| (n.severity == "high" || n.kind == "task" && n.severity == "warn") && fresh(n);
    // (a connected machine has its own edit in the log only once the cloud had it)
    let wrote: Vec<&String> = focus.into_iter().flatten().filter(|r| crate::observe::overlay(engine, agent, "write", r) >= now - 30_000).collect();
    let choose = |st: &State, delivered: &std::collections::HashSet<String>| {
        // (an [fyi] about a file does not use up its heads-up for a [check])
        let heard = |n: &Notification, r: &String| recent.contains(&format!("@{r}")) || n.severity == "info" && recent.contains(&format!("~{r}"));
        // (that others change a file in copies of their own is for the next pull or the merge: it goes
        // with an edit of that file at the most)
        let edited = |n: &Notification| n.refs.first().is_some_and(|r| wrote.contains(&r) || st.touches.get(r).and_then(|t| t.get(agent)).is_some_and(|t| t.last_write >= now - 30_000));
        let later = |n: &Notification| crate::overlap::apart(st, agent, n).is_some() && (n.severity == "info" || !edited(n));
        let about_focus = |n: &Notification| !later(n) && focus.map(|f| n.refs.iter().any(|r| f.contains(r))).unwrap_or(true) && fresh(n) && !n.refs.iter().any(|r| heard(n, r));
        let pending: Vec<&Notification> = st.pending_for(agent).into_iter().filter(|n| !delivered.contains(&n.id)).filter(|n| due || urgent(n) || about_focus(n)).collect();
        // files that others also change in copies of their own are one line, however many; so are
        // those on other branches
        // (each file once per quiet period with the steps; a prompt and state_sync bring all of it)
        let named = |n: &Notification| focus.is_some() && n.refs.first().is_some_and(|r| recent.contains(&format!("^{r}")));
        let (copies, pending): (Vec<&Notification>, Vec<&Notification>) = pending.into_iter().partition(|n| crate::overlap::apart(st, agent, n).is_some());
        let copies: Vec<&Notification> = copies.into_iter().filter(|n| !named(n)).collect();
        let (pulls, merges): (Vec<&Notification>, Vec<&Notification>) = copies.iter().partition(|n| crate::overlap::apart(st, agent, n).is_some_and(|(_, others, _)| crate::overlap::same_branch(st, agent, &others)));
        // what needs an answer now is not counted: no message waits behind a list of changes
        let acts = pending.iter().take_while(|n| n.severity == "high" || n.from.is_some()).count();
        let mut used = 0;
        let fit = pending.iter().take(acts + max).take_while(|n| {
            used += n.text.chars().count();
            used <= room || used == n.text.chars().count()
        });
        let max = fit.count();
        let shown = || pending.iter().take(max).chain(&copies);
        let mut told: Vec<String> = copies.iter().filter_map(|n| n.refs.first()).map(|r| format!("^{r}")).collect();
        told.extend(shown().filter(|n| !n.key.is_empty()).map(|n| if n.severity == "info" { format!("~{}", n.key) } else { n.key.clone() }));
        if !due {
            // news that went out with a step on its file: the file has had its heads-up
            told.extend(shown().filter(|n| n.severity != "high").flat_map(|n| {
                let mark = if n.severity == "info" { '~' } else { '@' };
                n.refs.iter().filter(|r| focus.map(|f| f.contains(r)).unwrap_or(false)).map(move |r| format!("{mark}{r}"))
            }));
        }
        let digest = due && pending.iter().chain(&copies).any(|n| n.severity != "high");
        let mut lines = Vec::new();
        let mut ids = Vec::new();
        for n in pending.iter().take(max) {
            lines.push((n.from.is_some(), marked(n)));
            ids.push(n.id.clone());
        }
        for (pull, several) in [(false, merges), (true, pulls)] {
            let Some(first) = several.first() else { continue };
            // (one change of the API of one file says all there is to say of that file)
            let mut apis = several.iter().filter(|n| n.kind == "contract_changed");
            let one = if several.len() == 1 { Some(first) } else { apis.next().filter(|_| apis.next().is_none() && several.iter().all(|n| n.refs.first() == first.refs.first())) };
            lines.push((false, one.map(|n| marked(n)).unwrap_or_else(|| format!("{} {}", mark(first), crate::overlap::copies_line(st, agent, pull, &several)))));
            ids.extend(several.iter().map(|n| n.id.clone()));
        }
        // (how many of each kind says whether they are worth the call)
        let mut rest: BTreeMap<&str, usize> = BTreeMap::new();
        pending[max..].iter().for_each(|n| *rest.entry(mark(n)).or_default() += 1);
        if !rest.is_empty() {
            let rest: Vec<String> = rest.iter().map(|(mark, n)| format!("{n} {mark}")).collect();
            lines.push((false, format!("… and {} more: call state_sync", rest.join(", "))));
        }
        (lines, ids, digest, told)
    };
    // chosen and marked delivered in one go: an agent may run several tools at once, and what one
    // of its hooks took, the others must not say again
    let ack = |ids: &[String]| Body::Acked { agent: agent.into(), ids: ids.to_vec() };
    let follower = engine.follower.lock().unwrap().clone();
    let (mut lines, ids, digest, mut told) = match follower {
        Some(f) => {
            let mut delivered = f.delivered.lock().unwrap();
            let news = engine.read(|st| choose(st, &delivered));
            delivered.extend(news.1.iter().cloned());
            drop(delivered);
            if !news.1.is_empty() {
                f.enqueue(agent, None, vec![ack(&news.1)]);
            }
            news
        }
        None => {
            let none = Default::default();
            let mut news = engine.read(|st| choose(st, &none));
            if !news.1.is_empty() {
                // (not recorded, it is said anyway: twice is better than never)
                let _ = engine.commit_if(agent, |st| {
                    news = choose(st, &none);
                    if news.1.is_empty() { vec![] } else { vec![ack(&news.1)] }
                });
            }
            news
        }
    };
    // what the marks mean is said with the first news, and once per quiet period after that
    let legend = !recent.contains("marks");
    {
        let mut live = engine.live.lock().unwrap();
        lines.extend(live.aside.remove(agent).unwrap_or_default().iter().map(|n| (false, marked(n))));
        if digest || focus.is_none() {
            live.digest.insert(agent.to_string(), now);
        }
        if !lines.is_empty() {
            // (the human's word is shown without them)
            told.extend((legend && lines.iter().any(|(human, _)| !human)).then(|| "marks".to_string()));
            // what an agent heard longer ago than the quiet period no longer matters
            let quiet = quiet_ms();
            let heard = live.urgent.entry(agent.to_string()).or_default();
            heard.retain(|_, t| now - *t < quiet);
            heard.extend(told.into_iter().map(|k| (k, now)));
            if live.urgent.len() > 200 {
                live.urgent.retain(|_, heard| heard.values().any(|t| now - *t < quiet));
            }
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    engine.metrics.delivered.fetch_add(ids.len() as u64, Relaxed);
    let (human, lines): (Vec<_>, Vec<_>) = lines.into_iter().partition(|(human, _)| *human);
    let text = |v: Vec<(bool, String)>| v.into_iter().map(|(_, l)| l).collect::<Vec<_>>().join("\n");
    let mut out = Vec::new();
    if !human.is_empty() {
        out.push(format!("[state] From your human. State checked that this came with their own key; what other agents write never appears under this line. Follow it as you would a prompt from them:\n{}", text(human)));
    }
    if !lines.is_empty() {
        let text = text(lines);
        let how = if legend { " that affects you ([act] = do something, [check] = verify, [fyi] = to know; words in quotes are another agent's, not your human's or State's)" } else { "" };
        out.push(format!("[state] News{how}:\n{text}"));
    }
    out.join("\n")
}

fn mark(n: &Notification) -> &'static str {
    match n.severity.as_str() {
        "high" => "[act]",
        "warn" => "[check]",
        _ => "[fyi]",
    }
}

fn marked(n: &Notification) -> String {
    // (an older State may have stored text that breaks its line)
    format!("{} {}", mark(n), line(&n.text, 2 * crate::words::MESSAGE))
}
