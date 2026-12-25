# Field test: twelve agents, one set of rules

**TL;DR.** Twelve Claude Code agents built one API at the same time. The work crossed: everybody had
to follow the same conventions, migrations had to be numbered in one sequence, and halfway through
the human changed a rule that applied to code already written. The team with State passed all 64
hidden checks, twice. The same team without it passed 55, twice, and paid about 60% more.

| 12 agents | Hidden checks passed | Cost | Time |
|---|---|---|---|
| With State, run 1 | **64 of 64** | $0.69 | 5 min |
| With State, run 2 | **64 of 64** | $0.75 | 3 min |
| Without State, run 1 | 55 of 64 | $1.19 | 6 min |
| Without State, run 2 | 55 of 64 | $1.16 | 3 min; one agent then waited out the 30-min limit on a task it had taken |

## The job

- 32 tasks on an API with eight resources. Nobody had written down which task depends on which. Some
  go across the whole code (one error shape everywhere, money in cents, paged lists) and touch every
  resource that another task is changing.
- Migrations are numbered in sequence, which git cannot merge: two new files with one number both
  survive a merge.
- At 90 seconds the human decides that DELETE answers 200 with the deleted record, not 204. That
  applies to code already written.
- 64 checks that the agents never see run on `main` at the end.

Both teams had the same model (Haiku 5.5), app, tasks, budget cap ($0.20 for each agent) and work
loop. The team without State took its tasks from a `BACKLOG.md` in the repository and read the
human's decisions in a `DECISIONS.md`, the way a team coordinates without a tool.

## What made the difference

Both runs without State failed the same nine checks: no resource's list was paged, and two agents
gave migrations the same number. With State:

- **Conventions spread.** In both runs an agent recorded in the first minute how migrations are
  numbered, in one run another recorded how lists are paged, and State passed it to the rest of the
  team.
- **Clashes were caught before `main`.** In the first run two pairs of agents still picked one
  number (0002 and 0004). State told the second agent of each pair to renumber before anything
  reached `main`.
- **The human was heard by everybody.** The decision about DELETE reached all twelve agents, also
  those whose resources were done, and they went back and repaired them.

## How far this goes

Two runs of each team on 2026-12-15, one model, one kind of agent, and an app small enough to build
in minutes, with locks that bind only on [what git cannot
merge](agents.md#how-pause-freeze-and-locks-are-enforced), as they do today. (An earlier version also
locked code files. On this job its agents waited for each other, and it was dropped.) State pays off where
the tasks touch each other. And it can tell only those who are still at work: a decision that comes
after the team has finished changes nothing.

## Run it yourself

The case is `tools/team_contracts.py`. With Claude Code, Node, an Anthropic API key and State on the
`PATH`:

```bash
STATE_TEAM_CASE=team_contracts STATE_TEAM_MODE=state STATE_TEAM_DECIDE_S=90 tools/swarm-team.sh 12 0.20 30
STATE_TEAM_CASE=team_contracts STATE_TEAM_MODE=none  STATE_TEAM_DECIDE_S=90 tools/swarm-team.sh 12 0.20 30
```
