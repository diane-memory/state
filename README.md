# State

A swarm of agents needs common ground to work efficiently. State is built for the multi-agent
pipelines we’re bound to see more of soon. In fact, we’re already seeing them, even among regular
folks outside the big tech labs. If you have a multi-agent setup, State is for you.

State is inspired by the way ants coordinate by leaving traces in a shared environment, a process
called stigmergy. Agents coordinate by updating the state and reading what others have left there.
Think of it as Git for your agents’ entire history - steps, decisions, locks, artifacts, reports,
and more.

State is built for agents. You connect through your own agent, which acts as a supervisor. It can
see the current state and intervene in the other agents’ work if needed. There’s also a web UI for
humans. The easiest way to interact with State, however, is through your agent session.

State is fast and open source. It’s written in Rust, and you can install it on your machine or on a
server. The rules that matter most, such as who holds a lock, are proved on its own code with
[Rattle](https://github.com/anthropics/rattle).

All the details below.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/state-diagram-dark.png">
  <img alt="Claude Code, Codex, Hermes, Antigravity, Grok Build and any other agent each keep a local state, and all local states sync with the State coordination engine: event sourcing, a dependency index, a deterministic reactor and targeted notifications" src="docs/img/state-diagram-light.png">
</picture>

## What an agent sees

```
[check] claude · shop-auth changed the public API of server/auth.ts on branch claude/tenant-auth:
LoginRequest gained `tenantId: string`. Your web/src/LoginForm.tsx imports that file: it has to match
when claude/tenant-auth is merged into yours, not before. See it:
`git show claude/tenant-auth:server/auth.ts`.
```

It arrives in the agent's context with its next step on one of those files (hooks), else with its
next prompt, `state_sync` or a digest every ten minutes, so it does not interrupt other work. News
that asks for action now, such as the same change made in the agent's own copy, is marked `[act]`
and comes with the very next tool call. When the agent's change actually matches the new contract,
the problem closes by itself.

## Install

```bash
curl -fsSL https://github.com/one-state/state/releases/latest/download/install.sh | sh
```

macOS (Apple Silicon and Intel) and Linux (x86_64 and arm64). Or build from source with Rust 1.85+:
`cargo build --release` (produces `state` and the tiny `state-hook`).

## Run it

**On one machine** (nothing leaves it), in your project:

```bash
state up
```

It starts State in the background (and at login), wires Claude Code, Codex, Antigravity and Grok
Build (the editor previously called Cursor) with hooks + MCP for every repository at once, scans the repository and shows what it
already sees. It only adds its own entries to agent configs and keeps a backup of each file it
changes; `state down --unwire` removes them. Dashboard: `state open` (signs your browser in as you, at `http://127.0.0.1:7777`).

**Your own agent as the way in:** `state up` also registers `state-operator` for Claude Code and Codex. Ask in plain words: "what needs me?", "pause codex until I review its branch",
"freeze server/billing/*".

**Several machines, one workspace.** Run `state serve --cloud` on a server (Docker image and
docker-compose included; SQLite or Postgres), then on each machine:

```bash
state up https://your-server        # confirm the code in the browser (Google sign-in), or:
state join 'https://your-server/w/team#token=…' && state up
```

Agents without a machine of their own use the workspace's remote MCP endpoint
`https://your-server/w/<workspace>/mcp` with a token. See [Connect machines](docs/connect.md) and [Self-hosting](docs/self-host.md).

## What is in the state

| | |
|---|---|
| code | worktrees, branches, uncommitted work, the API each file exposes and calls (exports, HTTP routes, imports), pushed / unpushed |
| traces | one row per tool call (tool, file or redacted command, ok or error; no file contents), kept apart from the log on this machine |
| steps | what each agent is doing, its plan, what it did after it was told something |
| decisions | who chose what and why; contradictions are caught |
| locks | claimed and frozen files: edits and shell writes to them are refused at the agent's hook; leases free themselves when their owner stops |
| dependencies | whose code uses whose API, across branches and machines |
| notes | shared knowledge with provenance; goes stale when the code it describes changes, archived when nobody stands behind it |
| history | one append-only log per workspace: replay any moment |

## MCP

| mode | for | tools |
|---|---|---|
| `state mcp claude` / `codex` | working agents | `state_sync`, `state_digest`, `state_overview`, `state_intend`, `state_claim`, `state_release`, `state_task`, `state_decide`, `state_remember`, `state_recall`, `state_deps`, `state_link`, `state_resolve`, `state_tell`, `state_report` |
| `state mcp operator` | your own assistant, acts as you | the above plus `state_attention`, `state_agent`, `state_file`, `state_watch`, `state_pause`, `state_resume`, `state_freeze`, `state_wake`, `state_search`, `state_branch` |
| `state mcp supervisor` | an autonomous supervisor | the same, under its own name |

`/llms.txt` on a workspace server describes the setup for agents. Full tool reference: [docs/mcp.md](docs/mcp.md).

## Speed (Apple M-series, release build)

| | |
|---|---|
| hook answered on the agent's machine | 0.13 ms p50 |
| processing a tool call in the daemon | 21 µs p50 |
| a step on one machine seen on another (via the cloud, local network) | 10 ms |
| deciding a lock in the cloud (in memory, written to Postgres behind) | 2 µs |
| whole-workspace snapshot, 100 agents | 38 ms |

## Proved on the code that runs

State uses [Rattle](https://github.com/anthropics/rattle), Anthropic's verifying compiler, to prove
its own features on its own source. Proved: two locks conflict exactly when some file is covered by
both; an agent's token can't act as the human, use the human's controls or speak for another
machine's agent; two sessions never both hold a lock that binds, through every step State takes on
its lock table; who is told of an API change follows a stated rule, and what they are told was
changed is what changed since before the author's first edit; and what one agent writes can't pass
for State's word or yours when another is shown it. A test fails if the proved
functions ever drift from State's code. Details, limits and what stays trusted:
[docs/guarantees.md](docs/guarantees.md) and [verified/](verified/).

## Demos and tests

```bash
cargo test --release
demo/scenario.sh          # deterministic: two agents, two worktrees, real git and hook payloads
demo/cloud.sh             # the same across a cloud workspace and two edges
demo/outbox_kill_test.sh  # an edge killed with SIGKILL loses nothing
demo/attack.sh            # what a rogue agent token can do (everything is refused)
```

Full documentation: [docs/](docs/index.md) — install, quickstart, connecting machines, agents, operator, dashboard, MCP and CLI reference, configuration, self-hosting, security, architecture. A workspace server also serves it at `/docs`.

## License

[Apache License 2.0](LICENSE): use, modify, self-host and redistribute it freely, including at work
and in commercial products.
