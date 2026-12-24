# Connect several machines to one workspace

A workspace is shared state for a team and its projects. Every machine where agents work runs `state serve` as an edge of that workspace, and agents that have no machine of their own (cloud agents, CI) connect over remote MCP. This page explains how the pieces fit together, how to connect a machine, and how projects and git are handled. To run the server yourself, see [Self-hosting](self-host.md); for what is sent and who may do what, see [Security and data](security.md).

## Modes

One `state` binary works in three roles:

| Mode | Command | Where |
|---|---|---|
| local daemon | `state serve` | laptop, one person, everything on one machine |
| workspace server | `state serve --cloud` | cloud or your own server, many teams and workspaces |
| edge | `state serve --upstream URL --token T` | every machine where agents work, connected to a workspace |

## How it works

```
 laptop ("laptop")                  cloud                         another machine ("devbox")
 Claude ─hooks─► edge ──outbox──►  state serve --cloud  ◄──outbox── edge ◄─hooks─ Codex
                 replica ◄─events─  workspace = one writer ─events─► replica
                 git, code index    log in Postgres or SQLite         git, code index
                                    dashboard /w/<ws>/, remote MCP /w/<ws>/mcp
 agent in the cloud (Anthropic etc.) ──remote MCP (HTTPS + token)──┘
```

- **The cloud decides.** Locks, tasks, decisions, interventions and all reactor outputs (who
  affects whom, conflicts, notifications) are computed in one place, by the single writer of the
  workspace.
- **The edge answers hooks locally.** Pause, freeze, briefing and notifications come from the
  replica, so the network is not in the path of a tool call: a hook on the edge takes 0.13 ms.
- **What only the cloud knows is asked there:** what happened before this machine took its copy
  (`state_sync since=…`, `state_digest`, `state_search`, the timelines of the dashboard) and what the
  code on other machines builds on (`state_deps`, `state_file`, `state_overview about=…`). Without the
  server the answer is what this machine has, and says so.
- **The edge reports what only its machine knows:** git status, commits, contract changes and the
  code index. The index is sent once as a manifest of content hashes, then only changes. Paths in
  the shared state get the machine as a prefix: `laptop:/Users/me/shop-auth`. The full list of
  what leaves a machine is in [Security and data](security.md).
- **An agent without its own machine** does not need an edge. It connects to the remote MCP
  endpoint `https://…/w/<ws>/mcp` with its own token (see below). Hooks can also be sent straight
  to the cloud: `STATE_URL=https://…/w/<ws>` and `STATE_TOKEN=…`. The server then sees neither the
  folder nor its git. Pauses and messages arrive as usual; freezes and locks do not bind there, since
  the server cannot tell which repository the folder is, and the agent hears so when its session starts.
  What it edits is not recorded: it says so itself with `state_intend`. For all the rest, run an edge.

### Speed

Measured before release 0.1.0 on an M-series machine with everything on one host and Postgres 17.

| | |
|---|---|
| hook on the edge, one agent | 0.13 ms p50, 0.24 ms p99 |
| 20 agents send hooks at the same time (3 KB prompts) | ~8k calls/s (that is all the Python load generator itself can produce), p50 2 ms |
| step on edge A → cloud → replica on edge B | 10 ms p50 (4 ms batch + 3 ms merge + HTTP); on a real network add two RTTs |
| decision in the cloud (in memory, Postgres write later, in batches) | 2 µs p50 |
| durability | the edge gets the acknowledgement and other edges' events only after the write to Postgres |

To reproduce: `KEEP=1 demo/cloud.sh &`, then `demo/bench_cloud.py 20 300`.

## Connecting a machine

The short way, in your project folder:

```bash
state up https://state.example.com
```

It runs the browser login below, shares **this repository** with the workspace, starts the daemon
in the background and wires the agents. Other repositories on the machine stay on it until you
run `state up URL` inside them too, so a work workspace never sees a side project by accident.
`state up URL --all` shares every repository at once. The rest of this section is what happens
underneath.

### One machine, several workspaces

One daemon serves every workspace the machine belongs to. Each hook, MCP call and `state rpc`
call is routed by the repository it comes from: the folder gives the project id (see
[Projects](#projects)), the project id gives the workspace it is shared with, and a repository
shared with none stays local. For example:

```
~/work/shop      → https://state.example.com/w/acme     (state up URL in ~/work/shop)
~/oss/lib        → https://state.example.com/w/lib-oss  (state up URL2 in ~/oss/lib)
~/notes          → this machine only
```

`state up` prints where the current repository goes and every workspace with its repositories.
The local dashboard shows a workspace switcher when there is more than one. Inside a repository,
`state up --local` keeps it on this machine (also when `--all` shares everything else).

There are two ways to connect. Both save the connection in `~/.state/config.json` (file mode 0600).

### With a browser: `state login`

When the server has Google sign-in enabled (see [Self-hosting](self-host.md)), run:

```bash
state login https://state.example.com
```

The command prints a link and a short code, and tries to open the browser. You confirm the code
in the browser, choose the workspace, and the machine receives an `operator` token named after
the host name. The token belongs to you: agents that come through it are shown as yours
("Artem · claude · shop") once the workspace has more than one person, and only you or an admin
can pause or wake them. The code expires after 10 minutes. If the server has no sign-in, the command
tells you to use `state join` instead.

### With a link: `state join`

In the dashboard, "Add machine" gives a ready command. On the server, you can make the same
thing with the CLI (see [Self-hosting](self-host.md)):

```bash
state cloud token my-team laptop operator
```

The command to run on the machine has the form:

```bash
state join 'https://state.example.com/w/my-team#token=st_…'
```

The token name (`laptop`) becomes the machine name. Quote the link so the shell does not treat
`#` as a comment. Like `state up URL`, `state login` and `state join` share the repository you
run them in (`--all`: every repository); outside a repository they only save the connection.

### Then, on each machine

`state up` (once) starts the daemon and wires the agents; it keeps running in the background.
Underneath it runs `state serve`, which opens one edge per saved workspace next to the local
state. You can also run a single edge by hand: `state serve --upstream URL --token T` (or the
`STATE_UPSTREAM` and `STATE_TOKEN` variables) sends every repository on the machine to that
workspace and saves nothing. The daemon listens on `127.0.0.1:7777` (change with `STATE_ADDR`),
keeps each workspace's data under `~/.state/edge/<hash>/`, and sends anything left in an outbox
from an earlier run first. A workspace that does not answer at start-up keeps working from its
local copy. See [Configuration](configuration.md) for the data layout.

### Local mode and disconnecting

```bash
state serve --local     # run a plain local daemon, ignoring saved connections
state logout URL        # forget one workspace and what is shared with it
state logout            # forget all of them
```

`state logout` edits `~/.state/config.json` on this machine; run `state up` afterwards to apply it.
It does not revoke the token on the server (see "Not done yet" in [Security and data](security.md)).

## Agents without a machine

Cloud agents and CI jobs use the remote MCP endpoint of the workspace:

```
https://state.example.com/w/<ws>/mcp      Authorization: Bearer <token>
```

Make a token with `state cloud token <ws> <name> agent` on the server, or issue one with
`token.create` as an admin. The agent's identity comes from the token name plus the kind it
declares in the `X-State-Kind` header (for example `claude` or `codex`). An `agent` token can do
coordination work only; see [Security and data](security.md) for roles. See [Agents](agents.md)
for the tools agents get.

## Projects and git

### Projects

A project is a git repository. Its id is the same on all machines and does not depend on the
folder name: `<name>~<hash>`, where the hash is taken from the normalized `origin`
(`git@github.com:org/shop.git` and `https://github.com/org/shop` → `github.com/org/shop`; ssh host
aliases, git's `insteadOf`, `www.` and `ssh.github.com:443` are seen through, but a full domain name stays what
it is, whatever address or mirror one machine reaches it by; a single remote with
another name counts as `origin`), and without a remote, from the first commit. `state up` prints the id
and the remote it stands for, to compare two machines. When a repository gets its first commit or its remote while
agents work in it, it goes on as the same project under its new id: locks, tasks and decisions stay, and so does the workspace it is shared with. A fork is a project of its own. Two different `app` repositories from different
organizations will not merge, and clones of one repository in different folders will match. The
same id decides which workspace a repository's agents coordinate in (see
[One machine, several workspaces](#one-machine-several-workspaces)).

A workspace is a team and its projects. Which code uses which is read within one repository: that a
frontend in one calls a backend in another, State does not see by itself. An agent can say it with
`state_link`, and then hears of the backend file's changes. Completely unrelated projects are better kept in
different workspaces; they also coexist in one, and the dashboard gets a project switcher.

### Git: local and on GitHub

Git is the source of truth for code. State does not replace it and does not write to it: it does
not commit, push or pull and does not touch branches.

- **Local state** (uncommitted files, commits, branches in a worktree) is seen by the edge of its
  machine immediately, from file system events, and reported to the cloud. So agents on different
  machines learn about each other's changes **before** push. This is the main point: a conflict is
  visible while it is still cheap.
- **Remote state** (GitHub, GitLab, your own server) is `origin`. For each branch you can see
  where it merges (`origin/main`, if `origin/HEAD` is known), how far ahead or behind it is,
  whether it is pushed at all ("not pushed"), how many commits are not pushed and how many are
  not pulled ("↑2 to push", "↓1 to pull").
- **Freshness.** The numbers relative to GitHub are only as accurate as the remote branches in
  the clone are fresh. Set `STATE_GIT_FETCH=300` to run a background `git fetch --prune origin`
  every 300 seconds (values below 30 are ignored). It changes only `refs/remotes/*`, never asks
  for a password, and is off by default because it uses the network with your keys.
- **Still mergeable?** Each machine tries the merge of its branches into their base, without making
  it, whenever either side moves. The agent on a branch that starts to collide is told the files.
- **Next (planned):** GitHub webhooks (push, PR, merge) straight to the cloud, so that "merged
  into main" and open PRs are visible without a fetch on the machines, and a link between an
  agent's branch and a PR.

**Joining again.** A machine that joins with a new token (the old one was lost, revoked or expired)
keeps its name when the new token was made for the same name and person: `state join` shows the
server the old token, which stops working. Its open sessions, their locks and what waits in the
outbox stay its own. Without the old token (after `state logout`, or on another machine) the server
gives it a name of its own ("laptop-2"), and a session that goes on there is an agent of its own.

**Cut off.** After 40 s without the server (it is down, the line is dead, the token was revoked) the
machine works from its copy: pauses, freezes and locks it knew still hold, also after a restart. Agents
are told, at their next prompt or step and in `state_sync` and `state_overview`, that what the others do
is unknown for now, and `state status` shows it. What they do waits in the outbox, up to 20,000 steps.

## Edge reliability

Everything the edge sends to the cloud first goes into an on-disk outbox (SQLite in its data
folder, written by a separate thread in groups, so hooks do not wait for the disk) and is removed
from it only after the cloud confirms. The cloud confirms only what it has already written to
its log. After a crash or restart the edge first resends the remainder, and batch numbers are not
reused (they are idempotency keys in the cloud). This is checked by `demo/outbox_kill_test.sh`:
the cloud is down, the edge accepts hooks, the edge is killed with SIGKILL, and after it comes
back every step arrived exactly once. With a full disk the steps wait in memory and are written once there
is room; `state status` says so meanwhile. When the cloud cannot store a step or another server is taking over,
it says so (503) and the edge keeps the step and sends it again.
