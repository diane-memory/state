# CLI reference

`state` is one binary for every role: the local daemon, a server for many workspaces, an edge of a
cloud workspace, the MCP server and the hook command. `state-hook` is a tiny separate binary that
agents run on every tool call. Run `state` with no arguments for a short summary, and
`state help COMMAND` (or `state COMMAND --help`) for one command. A word or an option a command
does not know stops it before it does anything.

## Starting

### `state up [URL]`

The one command to start: runs the daemon in the background (a login service on macOS and Linux;
`--no-service` for a plain background process), wires every agent it finds on this machine
globally (Claude Code and Codex: hooks + MCP `state`, plus `state-operator` for your own
Claude Code or Codex, unless `--no-operator`; Antigravity and Grok Build: hooks + MCP), scans the repository in the current folder and prints what it
sees. With `URL` it first connects this machine to a workspace on that server (`state login`, or
`state join` for a link with `#token=`) and shares the current repository with it; `--all` shares
every repository. It prints where this repository goes and every workspace with its repositories.
`--local` keeps the current repository on this machine. `--dry-run` shows the plan and changes
nothing. Agent configs are only extended: everything else in them keeps its order and formatting,
and each file gets a `.before-state` copy the first time. A file that is not plain JSON is left
alone, and `state up` says that this agent has no hooks.

Where `CLAUDE_CONFIG_DIR` or `CODEX_HOME` names another settings folder in your shell, that folder is
wired, and the usual one (`~/.claude`, `~/.codex`) too if it is there: agents started from a desktop
read that one. It is remembered, so `state up` and `state down --unwire` from any other shell reach it too. After State was installed in another place, `state up` puts the hooks and MCP
servers right; an MCP server with settings of your own it leaves to you, and says so.

If another program holds the port, it says so and changes nothing. `STATE_ADDR=127.0.0.1:7788 state
up` picks another address and remembers it (`~/.state/addr`), so hooks, MCP servers and later
commands find it. A daemon that runs on the old address moves: a data folder has one daemon. `STATE_DIR=/data/state state up` picks another data folder (run `state down` first if State runs with the old one), and is remembered in the same way (`~/.state/dir`). After an upgrade, `state up` restarts the daemon with the new build.

### `state status`

Is it working: whether the daemon runs and is this build, which agents are wired and what is
missing, and which agents it has heard from, the last one and when. Exits with 1 when it does not run. A line `WATCHING` says that the system
does not let the daemon watch all your worktrees, and which limit to raise (on Linux all your
programs share `fs.inotify.max_user_instances` and `max_user_watches`, and editors take many).

### `state down [--unwire]`

Stops the daemon and removes the login service. A daemon you started yourself with `state serve` is
yours to stop: it says so and exits with 1, and so it does when this shell cannot reach the login
service (sudo, cron). `--unwire` also removes State's hooks and MCP
entries from the agents' configs (and only those), and says what it could not remove.

## Running

### `state serve`

Runs the daemon for this machine: hooks, MCP, the dashboard on `http://127.0.0.1:7777`, the git
scanner. Data lives in `~/.state` (see [Configuration](configuration.md)).

- For every workspace this machine joined (`state login`, `state join`, `state up URL`) it also runs
  an **edge**: hooks from the repositories shared with that workspace are answered from a local
  copy of its state, and facts go to the cloud. Hooks from other repositories stay local.
- `--local` ignores saved connections and runs locally.
- `--upstream URL --token TOKEN` sends every repository to the workspace at `URL`
  (`https://server/w/<workspace>`) without saving anything.
- `--cloud` runs a server for many workspaces on `0.0.0.0:$PORT` (default 8080), with the landing
  page, sign-in, `/w/<workspace>/` dashboards, the remote MCP endpoint and `/docs`.
  See [Self-hosting](self-host.md).

```bash
state serve                                   # local, or as an edge if connected
state serve --local
state serve --upstream https://server/w/team --token st_…
state serve --cloud
```

## Connecting this machine

### `state login [URL]`

Connects this machine to a workspace on a server with Google sign-in. Prints a code and opens the
browser; you confirm the machine there and pick the workspace. The connection is saved in
`~/.state/config.json` (readable only by you), and the repository you run it in is shared with
the workspace (`--all`: every repository). `URL` defaults to `$STATE_CLOUD_URL`.

### `state join LINK`

Connects with a workspace link of the form `https://server/w/<workspace>#token=…`, from the
dashboard's **Add machine** or from `state cloud token`. Works on servers without Google sign-in.
Shares the current repository like `state login` (`--all`: every repository).

### `state logout [URL]`

Forgets one workspace and what is shared with it, or every workspace without `URL`. Run
`state up` afterwards to apply.

See [Connect machines](connect.md).

## Wiring agents

### `state install REPO`

Writes hooks and the MCP server into a repository (default: the current folder):
`.claude/settings.json` (Claude Code hooks), `.mcp.json` (MCP server `state`), `.codex/hooks.json`
(Codex hooks; approve them once in Codex with `/hooks`). It adds State's entries and leaves the
rest of each file as it is, with a `.before-state` copy the first time. A file it cannot read as
plain JSON (a comment, a trailing comma) stays untouched: it says so and exits with 1. Prints the
commands to register your own agent as operator and Codex's MCP server.

### `state mcp KIND`

The MCP server over stdio. `KIND` names the agent: `claude`, `codex`, `grok` or any other word for
a working agent; `operator` for your own assistant acting as you; `supervisor` for an autonomous
supervisor with its own identity. See [MCP reference](mcp.md).

```bash
claude mcp add --scope user state-operator -- state mcp operator
codex mcp add state -- state mcp codex
```

### `state hook KIND` and `state-hook KIND`

The hook command, for `claude`, `codex`, `antigravity` and `grok`: reads the hook payload on stdin and
prints what the agent should see. `state install` uses `state-hook`, which starts in about a
millisecond; both talk to `$STATE_URL` (default `http://127.0.0.1:7777`). With an `https://` URL,
`state-hook` hands over to `state hook`. A daemon that is down or slow never blocks the agent.

## Servers and workspaces

### `state cloud init NAME`

Creates a workspace in this server's storage (SQLite in `$STATE_DIR`, or Postgres with
`$DATABASE_URL`) and prints its id, an admin token, the dashboard link, the edge command and the
remote MCP address. Uses `$STATE_PUBLIC_URL` for the links.

### `state cloud token WORKSPACE NAME [agent|operator|admin]`

Creates a token for a machine, an agent or a person (default role `agent`) and prints it.
`operator` can also pause, freeze, wake and release other agents' locks; `admin` can also create
tokens. See [Security and data](security.md).

### `state cloud list`

Lists the workspaces on this server.

### `state cloud tokens WORKSPACE`, `state cloud revoke WORKSPACE ID|NAME`

Lists a workspace's tokens (id, name, role, created, last used, expiry; never the token itself)
and revokes one by id or name; a running server stops taking it within a minute. A token unused for `STATE_TOKEN_IDLE_DAYS` (default 90)
stops working by itself.

## Inspecting

### `state open`

Opens the dashboard signed in as you. The link carries the operator key from
`$STATE_DIR/operator.token` in its `#fragment`, which the browser never sends anywhere; the page
trades it for a cookie at once. A browser without it sees only the sign-in screen; "Sign out" is at
the bottom of the sidebar. Refused inside an agent's shell. On a cloud workspace it prints the workspace address.

### `state check [FOLDER] [--base BRANCH] [--all] [--json]`

Tries the merges before you make them. Every worktree and recent branch with work that is not in
the base (the remote's main branch, or `--base`) is merged in memory, what is not committed yet
included, and you get:

- the branches that merge cleanly all together, and in what order;
- those that collide, with which branch or with the base itself, and on what files;
- those that bring nothing new, because another branch or the base already has it all;
- those that merge cleanly and break each other: one removed a function, gave it one more argument or
  changed the field of a type, and another has code that was written for the old one.

The repository is only read: the trial's objects go to a temporary folder that is removed at the
end. It does not fetch, so it says how old the last fetch is. Branches without a worktree count for
30 days after their last commit; `--all` takes every one. A clean merge means git can combine the
text, not that the tests pass. It works with git 2.31 or newer (before 2.38 each trial
merge takes a little longer), and needs no running daemon.

#### Branches that break each other

Nothing has to have watched the branches being made: hooks and a daemon are not needed, and no agent and
no token is spent. Each branch is held against each other one that merges cleanly with it, and against what
the base got since the branch was begun. So before a wave is merged it shows which of its branches do not go
together, and after it is merged (`--base` names where) which of the waiting ones have to follow, and which of
them break what has landed. With `--json` they are in `breaks`:

```json
{ "severity": "high", "branch": "orders", "file": "app/src/orders.rs", "with": "users",
  "changed": "core/src/user.rs", "why": "still uses `find`",
  "change": "removed `pub fn find(id: u32) -> Option<User>`", "gone": false,
  "removed": ["pub fn find(id: u32) -> Option<User>"], "added": [] }
```

- `with`: the branch that changed something, or the base. `file` is the one of `branch` that needs it as it was.
  Where `branch` is the base itself, code that landed there needs what the waiting branch in `with` changes:
  that branch is the one to repair.
- `high`: names prove it. An export that is nowhere any more, a number of arguments that does not fit, and
  in Rust the field of a type that was removed or that is missing. Also a function, type or constant that both
  define at the top of the same file: git keeps both (`why` says "twice after merge"). Not in Python, where
  the later one wins.
- `check`: something the file uses changed, and names do not show whether it still fits, such as the new
  type of a field. Often it does fit.

It reads TypeScript, JavaScript, Python, Rust and Go, by names: no type is worked out and nothing runs. It does not
see a change of behaviour, the same import added twice, what goes through data, or what a branch breaks in
code that no other branch touched, which its own tests show. Pairs that collide in git are not compared, nor branches beyond the 60
last touched; `compared` says how many pairs there were with a change of an API in them.

How far to trust it (2026-12-25): of 622 such breaks planted in seven repositories it found 618, 425 of
them as `high`. Held against ten commits' work at a time, 314 times, 80,000 files that had gone on unchanged gave
22 different `high` ones: 20 were scripts that a move had really broken, 2 were wrong. `check` came up 270
times there. Among 987 past moments of agents' branches under way in five repositories it named nothing.
Those counts are of branches against what others changed. For what landed against a waiting branch, ten commits'
work was dealt at random to the two sides, 125 times in five repositories, so that every alarm is a wrong one: it
gave 19 more, 1 of them `high`, next to 12 (1 `high`) the other way round. Names defined twice: among 32,000 files
of ten repositories only 16 hits, all in test data of parsers.

The daemon makes the same check of the text by itself for every worktree against its base, whenever either of
them moves. The agent on a branch that starts to collide is told the files, and the
[Branches](dashboard.md#branches) page shows it. "The base" is what this machine last fetched: set
`STATE_GIT_FETCH` to keep it fresh.

### `state land [--check CMD] [--into BRANCH] [--push] [--update-folder]`

Brings the branch of this folder onto the main branch in one step ([Landing on a main that moves](land.md)). It merges what is
new there, runs the check on the result only if something of it concerns the branch, or if nobody saw the branch pass its
check, and moves main before others come in between. It stops with exit code 1 and says why on a conflict, a check that
fails, work that is not committed, or main checked out in another folder; main is not moved then. It works without a running daemon.

```bash
state land
state land --check "npm test" --push
git config state.check "npm test"      # once, for all worktrees of the repository
```

### `state recall [FILE#FUNCTION [WHY] [--tell]]`, `state recall --close ID [NOTE]`

Calls a function back that others already build on ([Calling code back](recall.md)). It shows who uses it,
who copied it under whatever name, who only read it, and where it is already; with `--tell` and a reason
those whose work has it are told at their next step, and whoever begins to use or copy it later. Without a
function it lists the open recalls and how far each is; with the id of one (`r1f`) it shows that. `--close` ends one.
`--json` prints the answer as data. In an agent's shell it only looks: an agent recalls with `state_tell`.

```bash
state recall src/net.ts#retryWithBackoff
state recall src/net.ts#retryWithBackoff "retries POSTs, must not" --tell
state recall
state recall --close r1f "repaired on every branch"
```

### `state value [DAYS]`

What State did for the team over the last `DAYS` (default 7) and what it cost the agents, from
the event log. From the 12-agent run in [State against no State](scale.md#state-against-no-state):

```
Last 7 days: 12 agents, 12 agent-hours of work.

What State caught
     579  API changes told to the agents that use them (312 acted on within 30 min)
      19  Merge conflicts seen coming (same file, different branches)
       5  Two migrations with one number
      33  Human decisions delivered to agents
       4  Waits for a lock on something git cannot merge (4 holders asked to finish)
     ...
What it cost the agents
    99.3  notes per agent-hour, 2.3 of them urgent
```

Only what happened is listed: news counts once an agent has heard it, and a change that went on
counts once for each agent that heard of it, however often it was told. (The run above was counted
before that rule, by every notice State made.) An agent-hour is an hour of an agent's steps; breaks longer than 20
minutes do not count. A last line gives the share of what agents read that came from State's hooks, counted since the
daemon started.

"Acted on" means the agent changed a file the news named within 30 minutes; it is a hint, not
proof. Most notes wait for a digest rather than interrupt; "urgent" ones go out on the agent's
next step. The same numbers as JSON: `state rpc state.value '{"days": 7}'`.

### `state watch [--until] [--json] [--every MIN]`

Prints what happened among the agents as your own assistant hears it (see
[Kept posted while you work](operator.md#kept-posted-while-you-work)): what an agent wrote to
you at once, the rest folded into a few lines at most every `MIN` minutes (default
`STATE_FEED_MIN`, 10). It
shares the place in the log of an assistant working in the same folder, so each thing is told
once. `--until` stops after the first news: run in the background by an assistant (Claude Code
calls it back when a background command ends), it wakes it when there is something to say.
`--json` prints one JSON object per batch, for an orchestrator to show.

### `state rpc METHOD [JSON]`

Calls the daemon's API directly, for scripts and debugging (`$STATE_URL`, `$STATE_TOKEN`). In
your own terminal it carries the operator key, so the human's methods work; inside an agent's
shell it does not, and those methods are refused.

```bash
state rpc attention
state rpc events '{"limit": 20}'
state rpc memory.recall '{"query": "login api"}'
```

### `state bench [N]` and `state bench scale [FILES WORKTREES AGENTS OPS]`

In-process benchmarks of the fast path and of a large synthetic workspace.

### `state bench swarm [--agents 100] [--minutes 5] [--pace 4] [--edges 0]`

Load test with many agents at once: each simulated agent has its own worktree of a generated
repository and reads, edits (sometimes changing an exported API), runs shell commands, commits,
locks files, takes tasks, records decisions and messages others, a tool call every `--pace`
seconds, over the same HTTP path and timeouts as the real hook. `--edges N` runs a cloud server
and N edges instead of one daemon. Prints latency per call, hooks that would have timed out, and
what State put into each agent's context per hour. `tools/swarm-mixed.sh` adds real Claude Code
agents to the run. See [100 agents at once](scale.md).

### `state bench chaos [--only a|b|c]`

Fault test with simulated agents at work: (a) the daemon is killed and restarted, (b) a cloud
server's edges lose it for 15 s, (c) an agent holding a lock and a task vanishes. Checks that
agents are never held up, that locks and tasks survive a crash, that a lost cloud refuses locks
with a reason and loses no facts, and that a vanished agent's lock and task pass on within the
lease. Exits non-zero if a check fails. See [100 agents at once](scale.md#when-something-breaks).

### `state version`

Prints the version.
