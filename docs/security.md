# Security and data

State on one machine keeps the human's powers behind a key, and redacts secrets before anything is stored. State's cloud mode is built so that a token can do only what its role allows and speak only for the machine or agent it belongs to. This page lists the roles, how identity is bound, what is refused, what leaves a machine, how durability works, and what is not done yet. Running the server is covered in [Self-hosting](self-host.md), connecting machines in [Connect machines](connect.md), and settings in [Configuration](configuration.md).

## The local daemon

The local daemon listens on loopback only, and agents and the human reach the same port. Some
actions belong to the human: pausing, resuming or waking an agent, freezing files, snoozing the
attention list, changing a decision's status or replacing a human's decision, issuing tokens, and speaking as "human" or
"supervisor". Those need the operator key.

- **The key** is a random secret in `$STATE_DIR/operator.token`, made on first start with mode
  0600. A call carries it in the `X-State-Operator` header, or as the dashboard's cookie.
- **Who has it.** `state rpc` in your own terminal, an MCP server you configured as `state mcp
  operator` or `state mcp supervisor`, and the dashboard after `state open`. `state up` configures
  the operator server for every Claude Code and Codex session of yours, so that you can ask any of
  them to pause an agent; each of those sessions can then act as you if it decides to. The log and
  the agents see which one did ("the human (via claude-code in shop)"), an agent State woke gets
  no such server, and `state up --no-operator` leaves it out. A browser
  without the key gets no data, only the sign-in screen. "Sign out" makes a browser forget the
  key; the key itself stays the same. Programs on this machine, agents included, still read the
  state through the API: that is how they coordinate.
- **Who does not.** A call without the key is an agent's: the human's methods are refused, and
  so is any `kind`, `agent`, `by` or `from` that names the human or the supervisor. A script that
  calls the daemon without the key and does not say who it is (`kind`, or `kind` and `cwd`) is
  shown as `agent-anon`. On a machine connected to a workspace it can speak for that machine's
  agents, not for another's, and give back only their locks (`others`). What the human or a
  supervisor locked or froze, no call that speaks as an agent lifts. `state rpc`
  and `state open` refuse to use the key inside an agent's shell (Claude Code, Codex, Gemini
  CLI, Cursor, or an agent State woke), and State's own `PreToolUse` hook denies a shell command
  that reaches for the key, or that hides from the CLI that it runs in an agent's
  shell (`env -u CLAUDECODE state …`).
- **Limits.** Agents run as your OS user, so a program written to dig the key out of the file
  could still do it, and so could Claude Code's `Read` tool: it asks State before edits and shell
  commands, not before reads (the other agents' hooks cover reads too). The key stops an agent from acting as you by accident or because a web
  page, issue or file told it to. Every operator action is logged as the human's, so it shows
  on the dashboard.
- **Whose words.** What another agent wrote (a message, a title, a reason) is shown to an agent on
  one line, in quotes, with its author, so it cannot pass for State or for you. What you say
  through the dashboard comes first, under a line that says it is yours.
- The `X-State` header is still required on every call, so a web page cannot forge one from
  your browser. A page whose own name was made to point at your machine (DNS rebinding) is
  refused too: the daemon answers only when it is called by an IP address, `localhost`, a private
  name (`devbox`, `host.docker.internal`) or the name in `STATE_PUBLIC_URL`.

## Secrets are redacted

Agents paste credentials into shell commands, prompts and errors: `curl -H "Authorization:
Bearer …"`, `export OPENAI_API_KEY=…`, a connection string with a password. Everything State
keeps from an agent's own text passes through one redactor (`src/secrets.rs`) on the agent's
machine before it is stored or sent: tool targets (shell commands, search patterns), prompt
goals, plan items, tool errors, commit subjects, and every string an agent sends through the
`state_*` tools (notes, messages, decisions, tasks). In the public API State keeps of a file
(signatures and types), the values written into it are redacted the same way: a default such as
`key = 'sk_live_…'` goes, `password: string` stays.

It replaces with `[redacted]`:

- known token formats: Anthropic, OpenAI, GitHub, GitLab, AWS, Slack, Google, Stripe, npm,
  Hugging Face, Doppler, and JWTs;
- `Authorization` and `Bearer` values, passwords in URLs (`postgres://user:…@host`), and PEM
  private key blocks;
- `NAME=value`, `name: value` and `--flag value` pairs whose name says password, secret, token,
  key, credentials or auth;
- long random-looking words (32 or more characters mixing upper case, lower case and digits),
  except where a tool's parameter names a folder, file, branch, resource or agent: a lock on
  `20261222120000_AddTenantToTheLoginForm.sql` binds under that name only.

Paths, ids, UUIDs and git hashes pass unchanged. That every key of these formats is replaced is
proved in Rattle ([guarantees](guarantees.md#secrets-stay-out)). A redactor cannot know every
secret format: a short password with no telltale name (`mysql -p hunter2`) gets through. `STATE_WITHHOLD` (below)
keeps whole categories off a team server.

## Roles

Access is by bearer token. A token belongs to one workspace and has a role:

| Role | Can do |
|---|---|
| `agent` | coordination: hooks, MCP, claims, tasks, decisions, notes, sync |
| `operator` | everything an agent can, plus interventions: pause, freeze, wake, snooze attention, change decision status, release other agents' locks |
| `admin` | everything an operator can, plus issue tokens (`token.create` through the same RPC), including admin tokens |

Operator-only RPC methods are `agent.control`, `agent.wake`, `lock.freeze`, `attention.snooze`,
`decision.status`, `token.create` and `hook` (as the human). An operator's own actions are
recorded as "human via <token name>", also when the call names another person. People who sign in with Google get a role per workspace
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
  server removes `by`, `force` and `others` from its requests, and a note's `from` (a note is
  signed with the agent's own name), and the speaker is the token name plus the declared kind.
- Names starting with `human` or `supervisor` (also "the human", "the supervisor") are reserved
  for operators. An agent token that tries to use one is refused.
- An agent that lives on a machine (its working directory starts with `<machine>:/`) belongs to
  that machine's token. Any other agent belongs to the first token that used it. Another token
  speaking for it is refused.
- An edge speaks only for its own machine: events about agents whose working directory is not on
  it, or about worktrees not under its prefix, are dropped and counted. An edge may send only
  these kinds of facts: agent seen and state, intentions, touched files, contract changes,
  worktree state, commits, acknowledgements, locks renewed or waited for, conflict checks, and wake
  progress (not wake requests).
- What an edge calls its agents is checked: an id, a kind and a status have a fixed form, and a name
  that State would not make is replaced by one made of the agent's kind and folder. Whether a message
  is the human's is decided by who sent it, never by a name.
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

The decision behind these refusals is proved in Rattle: an agent token never gets an operator's
powers, never speaks as the human or the supervisor, and speaks only for its own agents. See
[Guarantees](guarantees.md).

## Cookies and CSRF

- The dashboard's workspace cookie is `HttpOnly` and `SameSite=Strict`, lasts 30 days, and is
  scoped to `/w/<ws>/`. The sign-in session cookie is `HttpOnly` and `SameSite=Lax`, also
  30 days.
- Both get `Secure` when the request arrives with `X-Forwarded-Proto: https` or when
  `STATE_COOKIE_SECURE` is set.
- Every request authenticated by a cookie must carry the `X-State` header, which proves it came
  from State's own page. The live event stream, which cannot set headers, only reads.
- The dashboard escapes every name and text it shows, and its content security policy lets the page
  run its own script only and talk to its own server only, and no other page show it in a frame.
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
  (the repo-relative files each file imports, and the names it takes from them; the names stay
  here when you withhold the API).
- **The public API of files:** exported names and signatures, the routes a file provides or
  calls, what a route's handler sends back as its code writes it (the expression, at most 240
  characters), plus a contract hash. The code index is first sent as a manifest of content hashes;
  only files the cloud does not know are described.
- **The functions of a file:** their names, where they begin, how long they are, and prints of their text, which are
  hashes ([Calling code back](recall.md#what-counts)): whoever has a text can tell whether a function has it,
  nobody can read it from them. Also hashes of the names they use.
- **Git state:** worktree status (branches, changed files, ahead/behind) and commit records
  (sha, branch, subject line, author, time, files).
- **Tests and builds that say something about a commit:** the program and what it was asked for
  (`cargo test`), the commit, whether it passed, and by whom. Its other arguments and the first
  line of its error go as fingerprints.
- **Failures that agents met** (`fails` of a worktree): who met one, when, at which commit, whether it
  passed again and after changes to which files. The test's name, its file, the error and the command go as
  fingerprints. By them another machine knows its own agent's failure as the same one, and names it from that
  agent's own output. A note is matched to a failure on the machine where the command failed.
- **Each prompt's goal:** the first non-empty line of the prompt, clipped to 240 characters (or
  the first line of a task file such as `TASK.md` the prompt points to, which only State on the
  agent's own machine looks into), as the agent's stated
  intention. The rest of the prompt never goes: State on one machine keeps up to 700 characters of
  it (redacted; the first prompt and the last two of a session) for the briefing of the next
  session in the same folder, and a machine connected to a cloud workspace keeps none.
- **Plan items** (the steps of Claude Code's task list or Codex's plan), clipped to 140 characters each.
- **Which files** each step read or wrote. Other shell commands, search patterns and tool errors stay
  in the machine's own trace log and do not go through the edge. They reach a server only when
  an agent sends its hooks straight to it, with no State on its machine (an agent in the cloud),
  and then after [redaction](#secrets-are-redacted).
- **What agents write to State on purpose:** decisions, notes (`state_remember`), tasks,
  messages (`state_tell`), reports and locks, with the text they give.
- Agent presence and state, and the results of conflict checks.

It does not send file contents or transcripts. With `STATE_LLM=claude` set on a local daemon, a
model summarizes each finished turn into decisions and notes; the transcript text is redacted and
minimized for that call and is never stored (see the comments in `src/semantic.rs`).

### Keeping some of it on the machine

`STATE_WITHHOLD` on the machine (comma-separated, or `all`) keeps parts of this out of the
cloud. It applies before anything enters the outbox. The daemon has to see it: set in the shell
where you run `state up` it does not reach the login service
([how to set it](configuration.md#environment-variables)).

| Value | What stays on the machine | What still goes |
|---|---|---|
| `goals` | the line taken from each prompt | that the agent started a task |
| `plans` | the text of plan items | their number and status |
| `commits` | commit subjects and authors | sha, branch, files, time |
| `api` | export signatures: sent as fingerprints (`api#…`); what a check of a dependent file found; the functions of its files, by name and print | that an API changed, who depends on it, and whether their file fits it |

Paths, branches and the import graph always go: coordination is about them. With `api`
withheld, other machines still learn that a contract changed and who it affects, but notices
say "the API changed" instead of showing the new signature.

Versions up to 0.4.0 did not apply `api` to the first index of a worktree, which went to the server
with its signatures. If you relied on it, update the machine, then restart the server: it keeps that
index in memory only.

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

- Tokens are stored as SHA-256 hashes; the one `state login` waits for is made when the machine
  fetches it. `state cloud tokens WS` lists them (id, name, role,
  created, last used, expiry); `state cloud revoke WS ID|NAME` revokes one, which a
  running server heeds within a minute; an admin's `token.revoke` counts at once.
- A token can expire (`token.create` with `ttl_days`), and one unused for
  `STATE_TOKEN_IDLE_DAYS` (default 90) stops working.
- Every credential has a rate limit (`STATE_RATE_PER_S`, default 200 requests a second with a
  burst of ten times that) once it was good; unauthenticated requests, and those with a credential
  that never was, get 1 a second per address (a burst of 20). Pages have no limit. The address is the last
  `X-Forwarded-For` hop, so put a proxy that sets it in front of a public server.

## Not done yet

- Revoking a token does not cut a dashboard stream that is already open; it ends with the
  stream's next reconnect.
- Workspaces are not unloaded from memory; a shared Postgres pool instead of two connections
  per workspace.
- Reading old history from Postgres runs under the writer lock. It is not a hot path, but under
  load it must be moved out.
- After a cloud restart the code index comes back as worktrees become active. The manifest
  should be requested from all edges at once.
