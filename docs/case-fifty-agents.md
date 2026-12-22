# Field test: fifty agents, one shop

**TL;DR.** Can a whole team of AI agents build one service together, at the same time, on one
branch, without stepping on each other? We gave fifty Claude Code agents a small online shop to
build, a backlog of 113 tasks, and State as their only way to coordinate. In the third run they
got 74 tasks done in four minutes, for 88 cents in all. Up to fifty agents rebased onto `main` and
pushed at once, and `main` passed all its tests at the end of every run. State kept them from
taking the same task, held shared files for whoever was editing them, told each agent when
someone changed code it depends on, and handed abandoned work to someone else. Three runs cost
$2.91 together.

Every transcript, every event State recorded, and every commit the agents made are in one
repository: **[github.com/diane-memory/fifty-shades-of-agents](https://github.com/diane-memory/fifty-shades-of-agents)**.
The daemon's own numbers (latency, memory, 100 agents) are in
[100 agents at once](scale.md).

## The setup

The service is a Node shop with twenty resources: users, products, orders, carts, payments,
refunds, inventory and so on, each with a store, routes and tests. Some files belong to everyone:
the router and response helpers, money helpers, record shapes, the server, and an API client that
nearly every task changes.

The backlog holds 113 tasks with dependencies. Five of them change the whole codebase: prices in
cents, one error format, timestamps, logging, a renamed field. Each resource gets five more
(pagination, delete, validation, partial update, a feature of its own), and eight are larger
flows, such as checkout, refunds, a sales report, a retrying client and an end-to-end test.

Each agent is Claude Code 2.1.311 running headless (`claude -p`) on Haiku 5.5, in its own clone of
the repository, with State's hooks and MCP server, a tool allowlist and a budget cap. The prompt
is a work loop: claim a task, pull, do it, test, commit, rebase, push, mark it done, take the next.

One State daemon runs on the same machine. The agents share no folder, no chat and no
orchestrator; everything they know about each other comes from State.

## What State did for them

Every tool call goes through State's hook, so an agent hears news on the step where it matters.
From run 2:

- Fifty agents reached for the same 113 tasks. State decides each claim once: in runs 2 and 3 no
  task was ever held by two agents at once. When a task's dependency was done, the waiting task
  opened up for whoever was free.
- `src/client/api.js` was the hot file, since almost every task adds a function to it. An agent
  that locked it kept the others' edits out until it pushed. The others were told who held it and
  why, waited for it with `wait_s` (105 times in run 2), and heard when it was free:
  > src/client/api.js is free now (claude · r8 no longer holds it). Claim it before editing.

  These runs used the old lock policy. A lock on a code file no longer keeps anyone out, because
  git merges code; locks now bind only on what git cannot merge. A harder case showed the old
  policy costing the team work: see [State against no State](scale.md#state-against-no-state).
- When one agent changed what a shared file exports, the agents whose files import it heard
  about it, with the change itself:
  > claude · r1 changed the public API of src/shipments/store.js on branch main (not merged into
  > yours): added `export function remove(id)`. Your src/shipments/routes.js imports that file.
- Two agents each holding a lock the other waited for were both told they were deadlocked, and
  what to do about it.
- A task whose agent ended, or went quiet for 15 minutes, went back to the backlog, and someone
  else picked it up.

## How the runs went

| | Run 1 | Run 2 | Run 3 |
|---|---|---|---|
| Budget cap per agent | $0.10 | $0.08 | $0.05 |
| Cost of all 50 agents | $1.00 | $1.03 | $0.88 |
| Tasks done, of 113 | 67 | 74 | 74 |
| Agents that finished at least one task | 41 | 44 | 45 |
| `main` at the end | 86 commits, 160/160 tests pass | 98 commits, 158/158 pass | 80 commits, 153/153 pass |
| A task done by two agents | 0 | 1 | 0 |
| Tasks left with an agent that was gone | 1, blocking 42 others | 0 (11 handed back) | 0 (3 handed back) |
| "Edited a file someone locked" | 12, nearly all false | 12, some real | 0 |
| State's share of fresh context, median (max) | 11.5% (24%) | 9% (20%) | 10% (19.5%) |
| Last task done | after 26 min | after 26 min | after 4 min |

A task done cost about a cent and a half. The same agents without State, at run 2's cap, did 89
tasks for $1.51: on a job this simple, State did not make the team faster. Where it did make a
difference is in [State against no State](scale.md#state-against-no-state).

No run emptied the backlog. The agents stopped on their own, most after spending one to three
cents, and in their last messages they name the budget ("I'm also near my $0.05 budget") or the
contention on shared files ("I'd rather hand back a clean state than start another task that may
conflict"). How long an agent keeps going is up to the prompt and the model. With the cap at
$0.05, run 3 was over in four minutes.

## What the runs changed in State

Each run turned up problems that a handful of agents never shows, and the next run had them fixed.

- In run 1 one agent claimed the error-format task and ended without finishing it. The 42 tasks
  that depend on it stayed blocked to the end. A claimed task is now a lease, like a lock: it goes
  back to the backlog when its agent ends or has shown no sign of life for 15 minutes, and the
  agent is told.
- Agents stopped when every task left was waiting on tasks others were doing. `state_task list`
  now takes `wait_s`, and the list tells the agent when nothing can be claimed yet.
- Git's own writes looked like edits. A pull, a rebase in progress, a `git stash` or a
  `git checkout --` changes files an agent had edited. State took that for the agent editing them
  again, so it reported agents as editing files someone else had locked and as changing APIs they
  had not touched. A file that git brings back in line with a commit, or writes in the middle of
  a rebase, now only moves State's baseline. Real violations still show up: in run 2 one agent
  rewrote every `routes.js` with `perl -pi`, other agents' locked files included, and State
  flagged it right after.
- The overlap warning told clones of `main` to negotiate a merge ("Expect a merge conflict; agree
  who keeps which part"), and agents grew wary of shared files. For copies of one branch it now
  tells them to pull before pushing, since git combines changes to different lines. A change
  that is already pushed no longer counts as a second copy.
- Two agents finished the same task: one had handed it back and finished it anyway. State now
  refuses a second "done" and names who finished first.
- "Task X can start now" went to every agent, 1,180 notices in run 2. It now goes to
  the agent the task is meant for or the one that made it. The agent that finished the task before
  it reads it in the answer, and one that waits for work has its wait ended. This came after run 3.
- One agent assigned a task by its label ("claude · r37"), which matched no agent id. Labels and
  "me" now resolve to the agent.

One thing that looked like a problem was the test's own doing: the tool allowlist refused
compound shell commands such as `git add . && git rebase --continue`, and agents ran them one at a
time instead.

## Run it yourself

[The repository's README](https://github.com/diane-memory/fifty-shades-of-agents#running-it-again)
has the details. With Claude Code, Node, an Anthropic API key and State on the `PATH`:

```bash
ANTHROPIC_API_KEY=... harness/swarm-team.sh 50 0.08 40   # agents, budget cap each in USD, minutes
```

The spend is capped at agents × cap, and everything happens in a scratch folder.
