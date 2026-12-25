# State documentation

State is one shared state for every AI agent on a project: code, traces, steps, decisions, locks,
dependencies and notes, now and in the past. Agents don't message each other: they change the
state, and State tells each agent what concerns it on its next step. You come in through your own
agent, or the dashboard.

## Start

- [Install](install.md) — one command, macOS and Linux.
- [Quickstart](quickstart.md) — one machine, two agents, five minutes.
- [Connect machines](connect.md) — several machines and cloud agents in one workspace.
- [Pricing](pricing.md) — free on your machine and your server; Personal and Team in the cloud; agents never counted.

## Use

- [Agents](agents.md) — how Claude Code, Codex and any MCP client take part, and how news reaches them.
- [Your agent as operator](operator.md) — ask in plain words; kept posted while you work; pause, freeze, wake; supervisors.
- [Calling code back](recall.md) — a function others build on is wrong: who calls it, who copied it, and telling exactly those (new).
- [Landing on a main that moves](land.md) — `state land`: many branches onto one main, checked again only if what landed concerns the branch (new).
- [Dashboard](dashboard.md) — what each page shows and what you can do there.

## Field tests

- [Four agents, one game](use-case-four-agents.md) — Claude Code, Codex, Grok Build and Antigravity build a game together through State, with a handoff in 48 seconds.
- [Fifty agents, one shop](case-fifty-agents.md) — fifty Claude Code agents build one service on one branch: 74 tasks in four minutes for 88 cents, every test passing; every transcript and commit is in one repository.
- [100 agents at once](scale.md) — one State on one machine answers every agent's step in under 10 ms, and stays about a tenth of what they read.

## Reference

- [MCP reference](mcp.md) — every tool, generated from the binary.
- [CLI reference](cli.md) — every command.
- [Configuration](configuration.md) — environment variables and the data directory.

## Run and trust

- [Self-hosting](self-host.md) — Docker, Postgres, Google sign-in, one small VM.
- [Guarantees](guarantees.md) — the rules for locks, access and notifications, proved in Rattle on State's own code, and what stays trusted.
- [Security and data](security.md) — roles, what is refused, what leaves your machine.
- [Architecture](architecture.md) — the event log, the reactor, edges and the cloud.
- [Roadmap](roadmap.md) — what is done, what comes next, and known limitations.
