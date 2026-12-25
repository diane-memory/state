# Field test: 100 agents at once

**TL;DR.** We wanted to know two things: can one State keep up when a hundred agents work in
one project at the same time, and does it still help them then, or does it bury them in messages?
So we ran 100 agents against it, simulated and real. One State on one ordinary machine answered
every step of every agent in under 10 ms (p99), never once timed out, and used about 60 MB. At
five times the pace, which is roughly what a thousand real agents would send, it still answered
under 10 ms, on 107 MB. What State adds to an agent's context came to about a tenth of what the
agent reads. And when we gave 50 real agents one service to build together, they did 74 tasks in
four minutes for 88 cents, with every test on `main` passing: that story is in
[Fifty agents, one shop](case-fifty-agents.md). Then we ran the same agents without State. On
that simple shop State did not help. On a harder job, with hidden acceptance checks, shared
conventions and a decision by the human halfway through, the team with State passed all 64
checks twice, where the team without it passed 55 both times. That comparison is in
[State against no State](#state-against-no-state).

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
- news about a file goes out when the agent touches that file, once per file per quiet period; a
  changed or removed API that its code uses, once per change, also when it runs or commits its work;
- an agent's message to everyone waits two minutes at the most, with the others that came meanwhile;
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
| Share of each agent's fresh context that came from State | 3 to 30% | 6 to 11% (one 24%: it asked for the full project report) |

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

## Fifty real agents on one service

Fifty Haiku agents, each in its own clone, built a small Node shop together from a backlog of 113
tasks, all pushing to `main`. Over three runs they spent $2.91. In the best runs they did 74 tasks,
`main` passed all its tests at the end of every run, and State's share of their context stayed
around 10%. The setup, what State did for them, what each run changed, and every transcript are in
[Fifty agents, one shop](case-fifty-agents.md).

## State against no State

Every run above had State. To see what it adds, we ran the same agents without it: the same
model, app, backlog, budget and prompt, except that the backlog is a `BACKLOG.md` in the
repository and agents take and finish tasks by editing it and pushing, the way a team
coordinates without a tool (`STATE_TEAM_MODE=none` in `tools/swarm-team.sh`).

**The shop: no gain.** With fifty agents and a cap of $0.08 each, the team without State did 89
of 113 tasks for $1.51, against 74 for $1.03 with State (run 2 in
[the case](case-fifty-agents.md#how-the-runs-went)). `main` passed its tests in both. Agents
editing `BACKLOG.md` raced on it (170 of its 265 commits were backlog edits), but git sorted
that out, and no task was done twice. When tasks are independent and spelled out, a plain swarm
does fine.

**Contracts: where coordination matters.** `tools/team_contracts.py` is a harder job for 12
agents, with $0.20 each:

- 32 tasks on an eight-resource API, none of their dependencies declared. Some are
  cross-cutting (one error shape everywhere, money in cents, paged lists) and touch every
  resource another task is changing.
- Migrations numbered in sequence, which git cannot merge: two new files with one number both
  survive a merge.
- At 90 seconds the human decides that DELETE answers 200 with the deleted record, not 204. That
  applies to code already written.
- 64 checks the agents never see, run on `main` at the end.

| 12 agents, contracts | Hidden checks passed | Cost | Time |
|---|---|---|---|
| Without State, run 1 | 55 of 64 | $1.19 | 6 min |
| Without State, run 2 | 55 of 64 | $1.16 | 3 min; one agent then waited out the 30-min limit on a task it had taken |
| State, file locks that block (old policy) | 42 of 64 | about $0.60 | stopped at 30 min |
| State, locks only where git cannot merge | **64 of 64** | $0.69 | 5 min |
| Same, second run | **64 of 64** | $0.75 | 3 min |

Both runs without State failed the same nine checks: no resource's list was paged, and two
agents gave migrations the same number. In both runs with State, an agent recorded how to
number migrations as a team decision in the first minute (in one run another recorded how
lists page), and State passed it to the rest of the team. In the first run two pairs of agents
still picked one number (0002 and 0004); State told the second agent of each pair to renumber
before anything reached `main`. The human's DELETE decision reached all twelve agents,
including those whose resources were already done (24 of 33 tasks were), and they fixed them. A run where the
decision came at 300 s, after the team had finished, failed exactly those 8 DELETE checks: 56 of
64.

The old policy lost because of its locks. The agent on the error-shape task locked each
`routes.js` while it worked through them, its activity kept renewing the locks, and the
agents who needed those files gave up or waited until their caps ran out. That is why locks now
keep others out only of what git cannot merge, and why a lock someone waits for stops renewing
([How locks are enforced](agents.md#how-pause-freeze-and-locks-are-enforced)).

What these runs do not show: they are two runs of each arm, with one model (Haiku 5.5) and one
kind of agent (Claude Code), on an app small enough to build in minutes. State's share of what
the agents read averaged 11 to 12% in these runs, slightly over the 10% we aim for; the task
list now says "unchanged" instead of repeating itself, which is not measured yet. To run it:

```bash
STATE_TEAM_CASE=team_contracts STATE_TEAM_MODE=state STATE_TEAM_DECIDE_S=90 tools/swarm-team.sh 12 0.20 30
STATE_TEAM_CASE=team_contracts STATE_TEAM_MODE=none  STATE_TEAM_DECIDE_S=90 tools/swarm-team.sh 12 0.20 30
```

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
- With 100 agents, State is about a tenth of an agent's fresh context, and urgent interruptions
  come about twice an hour.
- Ten real agents with overlapping tasks all finished, coordinating through locks, messages and
  decisions, for five cents.
- Fifty real agents building one service on one branch did 74 of 113 tasks for about a dollar, and
  `main` passed its tests at the end of every run. Without State, the same agents did more on
  that simple job.
- On a job with cross-cutting conventions, a migration sequence and a mid-run decision, twelve
  agents with State passed 64 of 64 hidden checks in both runs, and the same agents without it
  55 in both.

They do not show how State does with thousands of agents in one workspace: what grows is the
state, not the call rate, and we measured up to 100 agents. They say nothing about agents other
than Claude Code in the mixed runs, or about cloud deployments with real network latency between
machines.
