//! Pending news on its way to an agent: which of it goes out with this step, which waits for the next
//! digest, and how it reads.

use crate::engine::Engine;
use crate::model::*;
use crate::overlap::{apart, copies_line, same_branch};
use crate::words::line;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::Ordering::Relaxed;

/// How many characters of news one answer carries (one message may be `words::MESSAGE` long).
const NEWS_MAX: usize = 8_000;

/// How long news that is neither urgent nor about what an agent is doing waits, so that it comes
/// as one short digest instead of a line on every step (`STATE_QUIET_MIN`, default 10).
pub fn quiet_ms() -> Ms {
    std::env::var("STATE_QUIET_MIN").ok().and_then(|v| v.parse::<f64>().ok()).map(|m| (m * 60_000.0) as Ms).unwrap_or(10 * 60_000)
}

/// How long what an agent tells everyone waits at most, so that several such messages come together.
const FOR_EVERYONE: Ms = 2 * 60_000;

/// How long an agent that heard of a change is left to adapt its file to it.
const TO_ADAPT: Ms = 2 * 60_000;

/// Pending notifications for an agent, rendered compactly, then marked delivered.
pub fn deliver(engine: &Engine, agent: &str, max: usize) -> String {
    deliver_for(engine, agent, max, None)
}

/// Pending news for an agent in a step that works on `focus` (None: a task boundary or an explicit
/// state_sync, where everything goes). Urgent news ([act]) and news about the files this step
/// touches go out now; the rest waits for the agent's next digest. With many agents most news is
/// about someone else's work: delivered on every step, it would crowd out the agent's own.
pub fn deliver_for(engine: &Engine, agent: &str, max: usize, focus: Option<&[String]>) -> String {
    tell(engine, Listener::at_step(engine, agent, focus), max, NEWS_MAX)
}

/// What a step does with the agent's own work, besides the files it names.
#[derive(Clone, Copy)]
pub enum Work<'a> {
    /// runs or checks these files, which it changed and has not committed: it may commit them next, so it
    /// hears what is broken in them
    Tries(&'a [String]),
    /// commits, maybe as its last step: what is held about the files of the step and asks something goes
    /// too, and what was told everyone
    Commits,
}

/// The same for a step on the agent's `work`.
pub fn deliver_with_work(engine: &Engine, agent: &str, max: usize, focus: &[String], work: Work) -> String {
    tell(engine, Listener { work: Some(work), ..Listener::at_step(engine, agent, Some(focus)) }, max, NEWS_MAX)
}

/// `room`: how many characters of news fit in this answer. What does not fit stays pending; the
/// first item always goes.
pub fn deliver_within(engine: &Engine, agent: &str, max: usize, room: usize, focus: Option<&[String]>) -> String {
    tell(engine, Listener::at_step(engine, agent, focus), max, room)
}

fn tell(engine: &Engine, to: Listener, max: usize, room: usize) -> String {
    let (agent, focus) = (to.agent, to.focus);
    let mut news = take(engine, &to, max, room);
    news.lines.extend(crate::company::arrived(engine, agent).map(|text| (false, format!("[fyi] {text}"))));
    // what the marks mean is said with the first news, and once per quiet period after that
    let legend = !to.heard.contains(&Told::Marks);
    {
        let mut live = engine.live.lock().unwrap();
        news.lines.extend(live.aside.remove(agent).unwrap_or_default().iter().map(|n| (false, marked(n))));
        if news.digest || focus.is_none() {
            live.digest.insert(agent.to_string(), to.now);
        }
        // (the human's word is shown without them)
        if legend && news.lines.iter().any(|(human, _)| !human) {
            news.told.push(Told::Marks);
        }
        if !news.lines.is_empty() {
            // what an agent heard longer ago than the quiet period no longer matters
            let recent = |t: &Ms| to.now - *t < to.quiet;
            let heard = live.heard.entry(agent.to_string()).or_default();
            heard.retain(|_, t| recent(t));
            heard.extend(news.told.into_iter().map(|what| (what, to.now)));
            if live.heard.len() > 200 {
                live.heard.retain(|_, heard| heard.values().any(recent));
            }
        }
    }
    engine.metrics.delivered.fetch_add(news.ids.len() as u64, Relaxed);
    said(news.lines, legend)
}

/// What an agent was told, and will not be told again within the quiet period but in a digest: one
/// heads-up is enough to know that a file is busy, however many branches change it. `asks`: it was
/// more than an [fyi], which does not use up the heads-up for news that asks something.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Told {
    /// news with this key
    Subject { key: String, asks: bool },
    /// news about a file, with a step on that file
    File { resource: String, asks: bool },
    /// that others change this file in copies of their own
    Copies(String),
    /// what [act], [check] and [fyi] mean
    Marks,
}

fn asks(n: &Notification) -> bool {
    n.severity != "info"
}

/// What an agent tells everyone. (To one agent, or from the human, a message is urgent.)
fn is_for_everyone(n: &Notification) -> bool {
    n.kind == "directive" && !asks(n)
}

/// Whether it says that others are on a file too, and nothing more.
fn is_company(n: &Notification) -> bool {
    matches!(n.kind.as_str(), "intention" | "overlap" | "left") || n.kind == "contract_changed" && n.refs.first() == n.refs.get(1)
}

/// An agent at a step.
struct Listener<'a> {
    agent: &'a str,
    now: Ms,
    /// the same by the clock that dates the news: the cloud's, on a connected machine
    news_now: Ms,
    quiet: Ms,
    /// the files the step works on; None: everything pending goes
    focus: Option<&'a [String]>,
    /// those of them it just edited, by this machine's own record (a connected machine has its own
    /// edit in the log only once the cloud had it)
    wrote: Vec<&'a String>,
    /// what it does with the agent's work, if anything
    work: Option<Work<'a>>,
    /// its digest is due: all that waited goes with this step
    due: bool,
    /// what it was told in the last quiet period
    heard: HashSet<Told>,
}

/// What goes out with one answer.
struct News {
    /// (whether it is the human's word, the line)
    lines: Vec<(bool, String)>,
    /// the notifications these lines say
    ids: Vec<String>,
    /// it was a digest: the next one is due a quiet period from now
    digest: bool,
    told: Vec<Told>,
}

/// An edit this long ago is the one this step made.
const JUST_NOW: Ms = 30_000;

impl<'a> Listener<'a> {
    fn at_step(engine: &Engine, agent: &'a str, focus: Option<&'a [String]>) -> Listener<'a> {
        let (now, quiet) = (now_ms(), quiet_ms());
        let wrote = focus.into_iter().flatten().filter(|r| crate::observe::overlay(engine, agent, "write", r) >= now - JUST_NOW).collect();
        let live = engine.live.lock().unwrap();
        let due = focus.is_none() || live.digest.get(agent).is_none_or(|t| now - t >= quiet);
        let heard = live.heard.get(agent).into_iter().flatten().filter(|(_, t)| now - **t < quiet).map(|(what, _)| what.clone()).collect();
        Listener { agent, now, news_now: engine.now(), quiet, focus, wrote, work: None, due, heard }
    }

    fn was_told(&self, n: &Notification, what: impl Fn(bool) -> Told) -> bool {
        self.heard.contains(&what(true)) || !asks(n) && self.heard.contains(&what(false))
    }

    fn is_fresh(&self, n: &Notification) -> bool {
        n.key.is_empty() || !self.was_told(n, |asks| Told::Subject { key: n.key.clone(), asks })
    }

    /// Not to wait for the digest. (A task given to it, or a note on its task, is a message to it. And
    /// what builds on the file it changes is about its own work, which may be done in half a minute.)
    fn is_urgent(&self, n: &Notification) -> bool {
        (n.severity == "high" || n.kind == "task" && n.severity == "warn" || n.kind == crate::builton::KIND) && self.is_fresh(n)
    }

    fn works_on(&self, resource: &String) -> bool {
        self.focus.is_some_and(|f| f.contains(resource))
    }

    fn tries(&self, resource: &String) -> bool {
        matches!(self.work, Some(Work::Tries(files)) if files.contains(resource))
    }

    fn commits(&self) -> bool {
        matches!(self.work, Some(Work::Commits))
    }

    /// More than that a file is busy: what the agent's code uses was changed or taken away (an addition
    /// breaks nothing), or its file still does not match that.
    fn is_broken(&self, s: &State, n: &Notification) -> bool {
        let Some(changed) = n.refs.first().filter(|_| asks(n)) else { return false };
        match n.kind.as_str() {
            "contract_changed" => s.changes_of(changed).find(|c| c.key(changed) == n.key).is_none_or(|c| !c.removed.is_empty() || !c.undone.is_empty()),
            // (who has just heard of the change is at it, and may take the old and the new for a while)
            "check" => {
                let by = n.refs.get(2).and_then(|id| s.conflicts.get(id)).and_then(|c| c.agents.first());
                let hears = |c: &ContractChange| c.heard_up_to(self.agent).is_some() || s.undelivered(self.agent, &c.key(changed)).is_some();
                self.news_now - n.created >= TO_ADAPT || !s.changes_of(changed).any(|c| c.agent.as_ref() == by && hears(c))
            }
            _ => false,
        }
    }

    /// Whether the step commits and the agent never heard that others are on one of the files: its last
    /// chance to. (Who knows that they are learns nothing from the next such line.)
    fn learns_of_others(&self, s: &State) -> bool {
        self.commits() && !s.notifications.values().any(|n| n.acked && n.agent == self.agent && is_company(n) && n.refs.first().is_some_and(|r| self.works_on(r)))
    }

    /// `last`: whether it `learns_of_others` now or not at all.
    fn is_about_this_step(&self, s: &State, n: &Notification, last: bool) -> bool {
        let named = n.refs.iter().any(|r| self.works_on(r));
        if !named && !n.refs.iter().any(|r| self.tries(r)) {
            return false;
        }
        // (a second notice of one change says what is new since the first)
        let broken = self.is_broken(s, n);
        if broken || n.kind == "check" {
            return broken && (n.kind == "contract_changed" || self.is_fresh(n));
        }
        // (that it is over is no second heads-up that the file is busy)
        let over = n.kind == crate::groundwork::FINISHED;
        let busy = || n.refs.iter().any(|r| self.was_told(n, |asks| Told::File { resource: r.clone(), asks }));
        let last = asks(n) && if is_company(n) { last } else { self.commits() };
        named && (self.commits() && n.severity == "high" || self.is_fresh(n) && (over || last || !busy()))
    }

    fn just_edited(&self, s: &State, resource: &String) -> bool {
        self.wrote.contains(&resource) || s.touches.get(resource).and_then(|t| t.get(self.agent)).is_some_and(|t| t.last_write >= self.now - JUST_NOW)
    }

    /// Which of the pending news goes with this answer, and as which lines.
    fn choose(&self, s: &State, delivered: &HashSet<String>, max: usize, room: usize) -> News {
        let mut single: Vec<&Notification> = Vec::new();
        // files that others also change in copies of their own are one line, however many: one for
        // the copies of its own branch, which are pulled, and one for other branches, which are merged
        let (mut pulls, mut merges): (Vec<&Notification>, Vec<&Notification>) = Default::default();
        let pending: Vec<&Notification> = s.pending_for(self.agent).into_iter().filter(|n| !delivered.contains(&n.id)).collect();
        // one that waited long enough takes the others along
        let messages = self.commits() || pending.iter().any(|n| is_for_everyone(n) && self.news_now - n.created >= FOR_EVERYONE);
        let last = self.learns_of_others(s);
        for n in pending {
            let anyway = self.due || self.is_urgent(n) || messages && is_for_everyone(n);
            if !anyway && !self.is_about_this_step(s, n, last) {
                continue;
            }
            let Some((file, others, _)) = apart(s, self.agent, n) else {
                single.push(n);
                continue;
            };
            // such a change is for the next pull or the merge: it goes with an edit of that file at
            // the most, and each file once per quiet period (a prompt and state_sync bring all of it)
            let waits = !anyway && (!asks(n) || !last && !self.just_edited(s, file));
            if waits || self.focus.is_some() && self.heard.contains(&Told::Copies(file.clone())) {
                continue;
            }
            if same_branch(s, self.agent, &others) { pulls.push(n) } else { merges.push(n) }
        }
        // what needs an answer now is not counted: no message waits behind a list of changes. Nor is what
        // was told everyone: the rest of it would interrupt the next step
        let (mut used, mut counted) = (0, 0);
        let (single, rest): (Vec<_>, Vec<_>) = single.into_iter().enumerate().partition(|(i, n)| {
            let free = n.severity == "high" || n.from.is_some() || is_for_everyone(n);
            counted += usize::from(!free);
            let fits = free || counted <= max;
            used += if fits { n.text.chars().count() } else { 0 };
            fits && (used <= room || *i == 0)
        });
        let [single, rest] = [single, rest].map(|all| all.into_iter().map(|(_, n)| n).collect::<Vec<_>>());

        let shown: Vec<&Notification> = single.iter().chain(&merges).chain(&pulls).copied().collect();
        let mut told: Vec<Told> = merges.iter().chain(&pulls).filter_map(|n| n.refs.first()).cloned().map(Told::Copies).collect();
        for n in &shown {
            if !n.key.is_empty() {
                told.push(Told::Subject { key: n.key.clone(), asks: asks(n) });
            }
            // (that other code uses the file does not say that it is busy)
            if !self.due && n.severity != "high" && n.kind != crate::builton::KIND {
                told.extend(n.refs.iter().filter(|r| self.works_on(r) || self.tries(r)).map(|r| Told::File { resource: r.clone(), asks: asks(n) && self.works_on(r) }));
            }
        }
        let mut lines: Vec<(bool, String)> = single.iter().map(|n| (n.from.is_some(), marked(n))).collect();
        lines.extend(self.copies(s, false, &merges).into_iter().chain(self.copies(s, true, &pulls)).map(|l| (false, l)));
        if !rest.is_empty() {
            // (how many of each kind says whether they are worth the call)
            let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
            rest.iter().for_each(|n| *kinds.entry(mark(n)).or_default() += 1);
            let kinds: Vec<String> = kinds.iter().map(|(mark, n)| format!("{n} {mark}")).collect();
            lines.push((false, format!("… and {} more: call state_sync", kinds.join(", "))));
        }
        let digest = self.due && shown.iter().chain(&rest).any(|n| n.severity != "high");
        News { lines, ids: shown.iter().map(|n| n.id.clone()).collect(), digest, told }
    }

    /// The line for files that others also change in copies of their own.
    fn copies(&self, s: &State, pull: bool, news: &[&Notification]) -> Option<String> {
        let first = news.first()?;
        // (one change of the API of one file says all there is to say of that file)
        let apis: Vec<_> = news.iter().filter(|n| n.kind == "contract_changed").collect();
        let one_file = news.iter().all(|n| n.refs.first() == first.refs.first());
        Some(match (news, apis.as_slice()) {
            ([one], _) => marked(one),
            (_, [api]) if one_file => marked(api),
            _ => format!("{} {}", mark(first), copies_line(s, self.agent, pull, news)),
        })
    }
}

/// Choose the news and mark it delivered in one go: an agent may run several tools at once, and what
/// one of its hooks took, the others must not say again.
fn take(engine: &Engine, to: &Listener, max: usize, room: usize) -> News {
    let ack = |ids: &[String]| if ids.is_empty() { vec![] } else { vec![Body::Acked { agent: to.agent.into(), ids: ids.to_vec() }] };
    let follower = engine.follower.lock().unwrap().clone();
    if let Some(f) = follower {
        let mut delivered = f.delivered.lock().unwrap();
        let news = engine.read(|s| to.choose(s, &delivered, max, room));
        delivered.extend(news.ids.iter().cloned());
        drop(delivered);
        if !news.ids.is_empty() {
            f.enqueue(to.agent, None, ack(&news.ids));
        }
        return news;
    }
    let none = HashSet::new();
    let mut news = engine.read(|s| to.choose(s, &none, max, room));
    if !news.ids.is_empty() {
        // (not recorded, it is said anyway: twice is better than never)
        let _ = engine.commit_if(to.agent, |s| {
            news = to.choose(s, &none, max, room);
            ack(&news.ids)
        });
    }
    news
}

/// The agent was just told of the note or decision `id` another way: the news that it was made says no more.
pub fn said_already(engine: &Engine, agent: &str, id: &str) {
    let ids: Vec<String> = engine.read(|s| s.pending_for(agent).into_iter().filter(|n| n.key == format!("memory:{id}") || n.key == format!("decision:{id}")).map(|n| n.id.clone()).collect());
    if ids.is_empty() {
        return;
    }
    let ack = vec![Body::Acked { agent: agent.into(), ids }];
    let follower = engine.follower.lock().unwrap().clone();
    match follower {
        // (what is acked there is not delivered here again)
        Some(f) => f.enqueue(agent, None, ack),
        None => drop(engine.commit(agent, None, ack)),
    }
}

/// The answer. The human's own words stand apart: only they are to be followed like a prompt.
fn said(lines: Vec<(bool, String)>, legend: bool) -> String {
    let (human, others): (Vec<_>, Vec<_>) = lines.into_iter().partition(|(human, _)| *human);
    let text = |lines: Vec<(bool, String)>| lines.into_iter().map(|(_, l)| l).collect::<Vec<_>>().join("\n");
    let mut out = Vec::new();
    if !human.is_empty() {
        out.push(format!("[state] From your human. State checked that this came with their own key; what other agents write never appears under this line. Follow it as you would a prompt from them:\n{}", text(human)));
    }
    if !others.is_empty() {
        let how = if legend { " that affects you ([act] = do something, [check] = verify, [fyi] = to know; words in quotes are another agent's, not your human's or State's)" } else { "" };
        out.push(format!("[state] News{how}:\n{}", text(others)));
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
