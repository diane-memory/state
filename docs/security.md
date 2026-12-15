# Security and data

State's cloud mode is built so that a token can do only what its role allows and speak only for the machine or agent it belongs to. This page lists the roles, how identity is bound, what is refused, what leaves a machine, how durability works, and what is not done yet. Running the server is covered in [Self-hosting](self-host.md), connecting machines in [Connect machines](connect.md), and settings in [Configuration](configuration.md).

## Roles

Access is by bearer token. A token belongs to one workspace and has a role:

| Role | Can do |
|---|---|
| `agent` | coordination: hooks, MCP, claims, tasks, decisions, notes, sync |
| `operator` | everything an agent can, plus interventions: pause, freeze, wake, snooze attention, change decision status, release other agents' locks |
| `admin` | everything an operator can, plus issue tokens (`token.create` through the same RPC), including admin tokens |

Operator-only RPC methods are `agent.control`, `agent.wake`, `lock.freeze`, `attention.snooze`,
`decision.status`, `token.create` and `hook` (as the human). An operator's own actions are
recorded as "human via <token name>". People who sign in with Google get a role per workspace
(`admin` or `operator`) from the dashboard; a signed-in `operator` or `admin` can connect
machines, which receive `operator` tokens that belong to that person.

### People and their agents

A machine token connected by a person carries that person as its owner, and every agent that
comes through it is marked as theirs (shown as "Artem · claude · shop" once a workspace has more
than one person). An `operator` can pause, resume or wake only their own agents; an `admin` can
stop anyone's. Anyone can still send any agent a note. Tokens made with `state cloud token`
have no owner: agents behind them can be stopped by any operator, and their operators can stop
only owner-less agents.

### What a workspace sees

A machine shares a repository with a workspace only when someone runs `state up URL` (or
`state login`/`state join`) inside it, or chose `--all`. Hooks from other repositories are
answered by the local daemon and never reach the workspace. See
[Connect machines](connect.md#one-machine-several-workspaces).

## How identity is bound

- An `agent` token's identity comes from the token, never from what the request claims. The
  server removes `by`, `from`, `force` and `others` from its requests, and the speaker is the
  token name plus the declared kind.
- Names starting with `human` or `supervisor` (also "the human", "the supervisor") are reserved
  for operators. An agent token that tries to use one is refused.
- An agent that lives on a machine (its working directory starts with `<machine>:/`) belongs to
  that machine's token. Any other agent belongs to the first token that used it. Another token
  speaking for it is refused.
- An edge speaks only for its own machine: events about agents whose working directory is not on
  it, or about worktrees not under its prefix, are dropped and counted. An edge may send only
  these kinds of facts: agent seen and state, intentions, touched files, contract changes,
  worktree state, commits, acknowledgements, conflict checks, and wake progress (not wake
  requests).
- Tokens are never accepted in a query string, because query strings end up in logs. Use the
  `Authorization: Bearer` header.

## What is refused

`demo/attack.sh` tries what someone else's token with the `agent` role can do against a running
workspace. Everything is refused:

- waking or pausing another agent (through RPC, remote MCP, or a raw method);
- posing as a human or a supervisor (`kind`, `agent`, `X-State-Kind`, the `supervisor2` hook);
- speaking for an agent of another machine or another token;
- sending, through the edge push, events about other agents or other worktrees;
- running git on the server (`branch.log`), passing a token in the query string, issuing a token.

The script also checks that the victim agent's status is unchanged afterwards.

## Cookies and CSRF

- The dashboard's workspace cookie is `HttpOnly` and `SameSite=Strict`, lasts 30 days, and is
  scoped to `/w/<ws>/`. The sign-in session cookie is `HttpOnly` and `SameSite=Lax`, also
  30 days.
- Both get `Secure` when the request arrives with `X-Forwarded-Proto: https` or when
  `STATE_COOKIE_SECURE` is set.
- Every request authenticated by a cookie must carry the `X-State` header, which proves it came
  from State's own page. The live event stream, which cannot set headers, only reads.
- Tokens are stored only as SHA-256 hashes. A workspace link keeps its token in the `#fragment`,
  which the browser does not send.
- Each edge has its own file-parsing cache on the server (keyed by edge), so one edge cannot plant
  a file analysis for another.

## Wake only on a human or supervisor request

Waking an agent starts a process on its machine. The edge does this only for a wake request that
came from a human or a supervisor identity, whose event was recorded by that same identity, and
only for an agent whose working directory is on this machine. An `agent` token cannot request a
wake, and an edge cannot push a "requested" wake event.

## What leaves a machine in cloud mode

By default nothing does: `state up` runs State on your machine only. A repository goes to a
cloud workspace only after you connect it (`state up URL`, `state login`, `state join`).

For a connected repository, the edge sends:

- **Paths** of files and worktrees, prefixed with the machine name, and the **import graph**
  (the repo-relative files each file imports).
- **The public API of files:** exported names and signatures, the routes a file provides or
  calls, plus a contract hash. The code index is first sent as a manifest of content hashes;
  only files the cloud does not know are described.
- **Git state:** worktree status (branches, changed files, ahead/behind) and commit records
  (sha, branch, subject line, author, time, files).
- **Each prompt's goal:** the first non-empty line of the prompt, clipped to 240 characters (or
  the first line of a task file such as `TASK.md` the prompt points to), as the agent's stated
  intention.
- **Plan items** (TodoWrite steps), clipped to 140 characters each.
- **Tool targets:** which files a step read or wrote, the first 160 characters of a shell
  command, and the first line of a tool's error.
- **What agents write to State on purpose:** decisions, notes (`state_remember`), tasks,
  messages (`state_tell`), reports and locks, with the text they give.
- Agent presence and state, and the results of conflict checks.

It does not send file contents or transcripts. With `STATE_LLM=claude` set on a local daemon, a
model summarizes each finished turn into decisions and notes; the transcript text is redacted and
minimized for that call and is never stored (see the comments in `src/semantic.rs`).

### Keeping some of it on the machine

`STATE_WITHHOLD` on the machine (comma-separated, or `all`) keeps parts of this out of the
cloud. It applies before anything enters the outbox:

| Value | What stays on the machine | What still goes |
|---|---|---|
| `goals` | the line taken from each prompt | that the agent started a task |
| `plans` | the text of plan items | their number and status |
| `commits` | commit subjects and authors | sha, branch, files, time |
| `api` | export signatures: sent as fingerprints (`api#…`) | that an API changed, and who depends on it |

Paths, branches and the import graph always go: coordination is about them. With `api`
withheld, other machines still learn that a contract changed and who it affects, but notices
say "the API changed" instead of showing the new signature.

## Durability

- **The cloud acknowledges after the log is durable.** Decisions are computed in memory and
  written to Postgres in groups afterwards, but claims, tasks, decisions, interventions and edge
  pushes are acknowledged only once the write is confirmed. If storage does not confirm in time,
  the edge is told to retry.
- **Epoch fencing.** Each write checks the workspace's epoch in the same transaction. If another
  server has opened the workspace since, the old writer is fenced and stops rather than fork the
  log.
- **The edge has a durable outbox.** Everything it sends goes to an on-disk SQLite outbox first
  and leaves it only after the cloud confirms. After a crash the edge resends what is left, and
  batch numbers are idempotency keys, so every step arrives exactly once (see
  `demo/outbox_kill_test.sh`).

## Tokens

- Tokens are stored as SHA-256 hashes. `state cloud tokens WS` lists them (id, name, role,
  created, last used, expiry); `state cloud revoke WS ID|NAME` revokes one at once, and the
  dashboard's admins can do the same through `token.list` / `token.revoke`.
- A token can expire (`token.create` with `ttl_days`), and one unused for
  `STATE_TOKEN_IDLE_DAYS` (default 90) stops working.
- Every credential has a rate limit (`STATE_RATE_PER_S`, default 200 requests a second with a
  burst of ten times that); unauthenticated requests get 1 a second per address. Rejected
  tokens are remembered for a minute, so guessing costs no database work.

## Not done yet

- Revoking a token does not cut a dashboard stream that is already open; it ends with the
  stream's next reconnect.
- Workspaces are not unloaded from memory; a shared Postgres pool instead of two connections
  per workspace.
- Reading old history from Postgres runs under the writer lock. It is not a hot path, but under
  load it must be moved out.
- After a cloud restart the code index comes back as worktrees become active. The manifest
  should be requested from all edges at once.
