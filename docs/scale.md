# Field test: 100 agents at once

**TL;DR.** We wanted to know two things: can one State keep up when a hundred agents work in
one project at the same time, and does it still help them then, or does it bury them in messages?
So we ran 100 agents against it, simulated and real. One State on one ordinary machine answered
every step of every agent in under 10 ms (p99), never once timed out, and used about 60 MB. At
five times the pace, which is roughly what a thousand real agents would send, it still answered
under 10 ms, on 107 MB. In later runs with real agents State took about 3,300 tokens of an agent's
context, 1.7% of a window of 200,000
([How much context State takes](#how-much-context-state-takes)). And when we gave 50 real agents one
service to build together, they did 74 tasks in
four minutes for 88 cents, with every test on `main` passing: that story is in
[Fifty agents, one shop](case-fifty-agents.md). And on a job with hidden acceptance checks, shared
conventions and a decision by the human halfway through, a team with State passed all 64 checks
twice, where the same team without it passed 55 both times: that one is in
[Twelve agents, one set of rules](case-twelve-agents.md).

Measured on 2026-12-15, just before release 0.1.0, on one Linux machine (24 cores, 125 GB RAM);
a number from a later build says so. The commands below run each test again.

## What we wanted to know

First, whether the daemon keeps up. A hook runs on every tool call of every agent, so if State
answers slowly, every agent slows down. If it takes over 1.5 s, the hook gives up and the agent
goes on without State ("fails open").

Second, whether it stays useful. With 100 agents, most of what happens is about someone else's
work, and every line State puts into an agent's context costs tokens and attention.

## How we measured

Level 1 uses simulated agents. `state bench swarm` starts a real daemon (or a cloud server and
several edges) and generates a repository of 400 TypeScript files, 12 of them shared by everyone,
with types, an HTTP router and `fetch` calls. Each simulated agent gets its own git worktree and
branch, then makes a tool call every few seconds over the same HTTP path and with the same
timeouts as `state-hook`. The calls follow a mix taken from real sessions: 40% reads, searches,
18% edits (one in eight changes an exported API), test runs, `sed -i`, plan updates, commits, and
now and then a lock, a task, a decision, a note or a message. Every 60 steps comes a new prompt.
The bench records the latency of each call, the hooks that would have failed open, and everything
State returned to each agent.

```bash
state bench swarm --agents 100 --minutes 6 --pace 5             # one daemon
state bench swarm --agents 100 --minutes 6 --pace 5 --edges 4   # cloud server + 4 edges
state bench swarm --agents 100 --minutes 3 --pace 1             # five times the pace
```

Level 2 puts real agents among them. `tools/swarm-mixed.sh` runs 10 real Claude Code agents among
90 simulated ones, against one daemon. The real ones run Haiku 5.5 headless, each in its own
worktree with its own config folder, a tool allowlist and a $1 cap. Their tasks overlap on
purpose: two agents change the same shared type, one renames a function another is editing, one
locks a file another needs, and one records a decision the others must follow. The report shows
what each real agent was told, what it did about it, and what it cost.

```bash
ANTHROPIC_API_KEY=... tools/swarm-mixed.sh 10 90 15
```

Level 3 is a team of 50 real agents building one service, described in
[Fifty agents, one shop](case-fifty-agents.md).

## The daemon

| Run | Calls/s | p50 | p99 | Max | Failed open | Memory |
|---|---|---|---|---|---|---|
| 50 agents, one daemon | 13 | 1.0 ms | 8.8 ms | 27 ms | 0 | 37 MB |
| 100 agents, one daemon | 27 | 0.8 to 1.4 ms | 7.4 to 9.3 ms | 33 ms | 0 | 60 MB |
| 100 agents, cloud + 4 edges | 27 | 0.5 ms | 7.8 ms | 26 ms | 0 | cloud 106 MB, each edge 63 MB |
| 100 agents at 5× the pace | 137 | 1.0 ms | 7.0 ms | 34 ms | 0 | 107 MB |

These runs and the two mixed runs below made over 70,000 hook and RPC calls. None failed open
and none returned an error. Locks and task grabs through the cloud took 2.6 ms at the median,
since the cloud decides them, not the edge. A real agent makes a tool call every 5 to 15 seconds,
so the 5× run's 137 calls per second is about what a thousand agents would send.

We did not measure network latency between machines (the edges ran on the same machine as the
cloud), or Postgres as the cloud store (the runs used SQLite).

## What reaches the agents

At 100 agents, each changing shared code every few minutes, the first runs put about 520 lines
per agent per hour into context, 90 of them marked `[act]` (do something now). Most of it was
about other agents' branches. That led to the delivery policy State uses now
([How news reaches an agent](architecture.md#how-news-reaches-an-agent)):

- urgent news (a human's message, a lock taken away, a deadlock, an API change already in the
  agent's own copy) goes out on the next step, once per subject per quiet period;
- news about a file goes out when the agent touches that file, once per file per quiet period;
- the rest waits for a digest: the next prompt, `state_sync`, or every 10 minutes.

| 100 simulated agents | Before | After |
|---|---|---|
| `[act]` per agent per hour | 90 | 1.8 |
| Lines per agent per hour | 520 | 180 |
| Tokens State adds per agent per hour | ~40,000 | ~22,000 |

Later rounds made the news richer and the text grew again, until agents in a real team of fourteen said
they had stopped reading it. Since then a change that asks nothing of an agent is not sent to it, and
files that others change too are one line. At a pace of one call a second (`--minutes 2 --pace 1`),
version 0.3.0 added about 114,000 tokens per agent-hour, the build after it 144,000, and now it is
about 60,000, with the same breaks told (124 of 125 in the labelled corpus,
`tools/lab/cases/git_news.py`).

At 50 agents the same mix gives 100 lines and about 16,000 tokens per agent per hour, 1.3 of them
`[act]`.

Most of what is left is a heads-up, when an agent opens a shared file, that another branch
changed its API. In this test 100 agents keep changing the API of the same 12 files, so that is
real news about a coming merge. The simulated agents also make 920 tool calls an hour each, three
to five times a real agent's pace, so a real hour gets less. The real agents give a better measure
of State's share of context.

## Real agents

Ten Haiku agents, each with a few minutes of work, among 90 simulated agents:

| | First run | After the fixes it exposed |
|---|---|---|
| Tasks completed | 6 of 10 | 10 of 10 |
| Cost of all ten agents | $0.05 | $0.05 |
| State's text, in percent of what each agent's tools returned | 3 to 30% | 6 to 11% (one 24%: it asked for the full project report) |

What the real agents ran into, all fixed:

- With 100 agents, the session-start briefing went over Claude Code's 10,000-character limit,
  so Claude Code moved it to a file and showed the agent a preview. The briefing now names the
  agents that matter to this one (same folder, same files, same branch), counts the rest, and
  stops at 6,000 characters.
- Four agents gave up when someone else held a lock they needed, because they had nothing else to
  do and no way to wait. `state_claim` now takes `wait_s`. In the second run the same agents
  waited for the lock and finished.
- One worker broadcast its progress as "a message from the human", marked urgent for all 100
  agents. Agents now speak as themselves. Only the dashboard and operator tokens speak for the
  human, and an agent's message to everyone arrives as news.
- One worker reported its progress with `state_report` and got 72,000 characters back. The report
  now lists the 25 busiest agents, and `state_report` with text records progress.
- Agents guess parameter names: `message` for `text`, `file` for `resources`, a list passed as a
  JSON string. The MCP server accepts the common guesses.
- "X also plans to change h0.ts" arrived once for every other agent. It is one line per file now.

## How much context State takes

About 3,300 tokens in a session of some minutes, or 1.7% of a window of 200,000. That is the median of
232 sessions of Claude Code (Sonnet 5.6) on two real Python libraries, 12 to 24 agents at once, on
2026-12-25:

| | Tasks that have little to do with each other (72 sessions) | Small tasks made to collide (160 sessions) |
|---|---|---|
| State's tokens in a session, median (max) | 3,400 (5,400) | 3,300 (6,200) |
| The session's whole context at its largest, median | 52,800 | 30,400 |
| State's part of that, median (max) | 6% (10%) | 11% (16%) |
| Of a window of 200,000 tokens, median | 1.7% | 1.6% |
| Length of a session, median (max) | 7 min (26) | 1.4 min (5) |

This counts the briefing and the list of tools at the start (about 1,200 tokens, from the first call
with and without State), the descriptions of the State tools an agent then loads, its calls of them
with the answers, and all news. All but the start is counted in characters, 3.6 to a token. A longer
session hears more news. The sessions had the tools for agents, not the operator's, which `state up`
adds for your own sessions (`--no-operator` leaves them out).

The percentages elsewhere on this page, and the one `state value` prints, are another measure: State's
text against what the agent's tools returned (files, command output). They are not a part of the
context window.

## Fifty real agents on one service

Fifty Haiku agents, each in its own clone, built a small Node shop together from a backlog of 113
tasks, all pushing to `main`. Over three runs they spent $2.91. In the best runs they did 74 tasks,
`main` passed all its tests at the end of every run. The setup, what State did for
them, what each run changed, and every transcript are in
[Fifty agents, one shop](case-fifty-agents.md).

## State against no State

Every run above had State. What it adds is measured against the same team without it in
[Twelve agents, one set of rules](case-twelve-agents.md): on a job with shared conventions, a
sequence of migrations and a decision by the human halfway through, the team with State passed 64 of
64 hidden checks in both runs, the team without it 55 in both.

## When something breaks

`state bench chaos` breaks things on purpose while simulated agents keep working, and checks what
State promises. It costs nothing to run and takes about three minutes.

```bash
state bench chaos            # all three; --only a|b|c for one
```

- **The daemon is killed** (SIGKILL) under 30 agents and started again 10 s later. While it was
  down, the agents' real `state-hook` answered in 3 ms at most with an empty answer, so Claude
  Code went on with every edit. 51 ms after the restart the daemon answered again; the lock taken
  before the crash was still held (another agent was refused), the claimed task still had its
  agent, and p99 was back under 10 ms.
- **The cloud goes away for 15 s** with two edges and 20 agents. The edges answered every hook
  meanwhile, p99 7.2 ms, none failed open. A lock asked for during the outage was refused in 2 ms
  with an explanation the agent can act on (the server cannot be reached, go on with work that
  needs no lock, try again in a minute). 15 ms after the cloud came back, a lock was granted
  through an edge again, and a file written during the outage was in the cloud's log exactly
  once.
- **An agent vanishes** while holding a lock and a task (lease set to 30 s). Its lock went to the
  agent waiting for it after 30 s and its task back to the backlog after 35 s. An agent that ends
  its session properly frees its lock at once.

## What the numbers show

- One State daemon serves 100 agents at once with p99 hook latency under 10 ms, and none of their
  hooks time out. At five times the pace it still does, on about 100 MB.
- A team of machines (a cloud server and edges) gives the same latency, and the cloud decides
  locks in a few milliseconds.
- State takes about 3,300 tokens of a real agent's context in a session of some minutes, and with 100
  simulated agents urgent interruptions come about twice an hour.
- Ten real agents with overlapping tasks all finished, coordinating through locks, messages and
  decisions, for five cents.
- Fifty real agents building one service on one branch did 74 of 113 tasks for about a dollar, and
  `main` passed its tests at the end of every run.
- On a job with cross-cutting conventions, a migration sequence and a mid-run decision, twelve
  agents with State passed 64 of 64 hidden checks in both runs, and the same agents without it
  55 in both.

They do not show how State does with thousands of agents in one workspace: what grows is the
state, not the call rate, and we measured up to 100 agents. They say nothing about agents other
than Claude Code in the mixed runs, or about cloud deployments with real network latency between
machines.
