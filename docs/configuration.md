# Configuration

State is configured through environment variables, a few command-line flags, and the data directory. This page lists the environment variables, and what is stored where. See [Connect machines](connect.md), [Self-hosting](self-host.md) and [Security and data](security.md) for how they fit together.

Column "Used by": local = local daemon (`state serve`), cloud = server (`state serve --cloud`, `state cloud …`), edge = edge (`state serve` with a connection), hook = hook client and MCP processes started by agents, test = tests only.

## Environment variables

The login service that `state up` installs does not see your shell's variables: `STATE_LOCKS=warn
state up` changes nothing in it, and says so (only `STATE_DIR` and `STATE_ADDR` are remembered). To
give the daemon one:

- Linux: `systemctl --user edit state.service`, add `[Service]` and `Environment=STATE_LOCKS=warn`,
  then `systemctl --user restart state.service`. A later `state up` keeps it.
- Any system: `state down`, then `STATE_LOCKS=warn state up --no-service`, or `state serve` in a
  terminal of your own.

| Name | Used by | Default | Meaning |
|---|---|---|---|
| `STATE_DIR` | local, cloud, edge, hook | `~/.state` (`/data` in the Docker image) | Data directory. `state up` remembers it in `~/.state/dir` for the agents and shells that do not see the variable; after `state down`, `STATE_DIR=~/.state state up` goes back to the usual one. A server (`--cloud`) looks at the variable only. |
| `STATE_BIN` | install script | `~/.local/bin` | Where `install.sh` puts `state` and `state-hook`. |
| `HOME` | local, edge | `.` if unset | Used to find `~/.state`. |
| `STATE_ADDR` | local, cloud, edge, hook | `127.0.0.1:7777`; cloud: `0.0.0.0:$PORT` | Address to listen on, and where hooks, MCP servers and the CLI look for the daemon unless `STATE_URL` is set. `state up` remembers it in `~/.state/addr` for those that do not see the variable. |
| `PORT` | cloud | `8080` | Port of the server (also used to print links and by the image health check). |
| `DATABASE_URL` | cloud | unset (SQLite) | Postgres URL (must start with `postgres`). Holds accounts and all workspace logs. |
| `STATE_PUBLIC_URL` | local, cloud | `http://localhost:$PORT` | Public address used in printed links, join commands and device-login links. Without it a cloud server uses the request's `Host`. A local daemon reached through a proxy under a public name answers only if this names it. |
| `STATE_COOKIE_SECURE` | cloud | unset | If set (any value), cookies get `Secure`. They also get it automatically behind `X-Forwarded-Proto: https`. |
| `STATE_SIGNUP` | cloud | unset | `open` lets anyone create a workspace with `POST /v1/workspaces`. |
| `STATE_ADMIN_KEY` | cloud | unset | Key (at least 16 characters) that permits `POST /v1/workspaces` as `Authorization: Bearer <key>`. |
| `STATE_FIREBASE_PROJECT` | cloud | unset | Firebase project id. Setting it enables Google and GitHub sign-in, the `/app` and `/device` pages and `state login`. |
| `STATE_FIREBASE_API_KEY` | cloud | empty | The Firebase project's public web API key. |
| `STATE_FIREBASE_AUTH_DOMAIN` | cloud | `<project>.firebaseapp.com` | Firebase auth domain. |
| `STATE_DEV_LOGIN` | cloud | unset | `1` allows a test login (`dev:<email>`) for local development. The server refuses to start with it if `STATE_PUBLIC_URL` is not localhost. |
| `STATE_DIST` | cloud | `/opt/state/dist` | Directory of prebuilt binaries served at `/dl/`. |
| `STATE_UPSTREAM` | edge | saved connections | Workspace URL to send every repository to, saving nothing (same as `--upstream`). |
| `STATE_TOKEN` | edge, hook | saved connections | Workspace token: for `state serve` as an edge, and for hook and `state rpc` clients talking straight to a server. |
| `STATE_CLOUD_URL` | `state login` | none | Server URL for `state login` when no argument is given. |
| `STATE_URL` | hook | this machine's daemon (`STATE_ADDR`) | Server the hook client, `state rpc` and the MCP bridge talk to. Set to `https://…/w/<ws>` to send straight to a cloud workspace. |
| `STATE_DISABLE` | hook | unset | `1` makes the hook do nothing. |
| `STATE_DEBUG` | local, edge | unset | If set, the daemon logs every hook it handles. |
| `STATE_LOCKS` | local, edge | `block` | `block`: an edit (or a shell command that visibly writes) to a file another session locked is refused. `warn`: it goes through with a warning, and a problem is opened for both. The older `STATE_STRICT=0` means `warn`. Locks bind only on what git cannot merge (migrations, lockfiles, generated and binary files, non-file resources); on code they are advisory. `all`: locks on code bind too. |
| `STATE_SERIAL` | local, edge | (none) | Comma-separated path fragments whose locks bind like migrations, for files git cannot merge in your project. |
| `STATE_TASK_NUDGE_MIN` | local, cloud | `10` | Minutes an agent holds a task that others wait for before it is asked to split off what is left. |
| `STATE_LEASE_S` | local, cloud, edge | `900` | An agent's lock is a lease: any sign of life from its session (or its subagents) renews it, and it frees itself this many seconds after the session goes quiet. A claimed task goes back to the backlog after the same time. 30 s to 24 h. A human's freeze keeps the time it was given. |
| `STATE_QUIET_MIN` | local, edge | `10` | News that is neither urgent nor about the files a step works on waits at most this many minutes, then comes as one short digest (also at the next prompt and on `state_sync`). An agent's message to everyone waits two minutes at the most. |
| `STATE_KEEP_DAYS` | local, cloud | `7` | What a session that ended left behind (unread messages, which files it read and changed, problems among such sessions only) leaves the working state this many days after it was last heard of; the log keeps all of it, and the session itself stays known. `0` keeps everything, and the state grows with every session. |
| `STATE_ARCHIVE_INVALID_DAYS`, `STATE_ARCHIVE_STALE_DAYS` | local, cloud | `14`, `30` | A note marked wrong, or gone stale and not confirmed, is put away after this many days. |
| `STATE_FEED_MIN` | local, edge | `10` | How often, at most, the human's own assistant hears what happened among the agents in the middle of its work; what piled up also goes out when the human next writes, and a message an agent wrote to the human goes out at once. See [Kept posted while you work](operator.md#kept-posted-while-you-work). |
| `STATE_INDEX` | local, edge | tree-sitter | `regex` falls back to the old line-based contract extraction. |
| `STATE_LIGHT` | local, edge, `state land` | on | `off`: agents hear nothing of what a merge brought that concerns their branch, nor ever of `state land`, and `state land` checks whenever something has landed ([Landing on a main that moves](land.md)). For one repository, one that never wants to hear of `state land` too: `git config state.light off`. The check of a repository: `git config state.check CMD`. |
| `STATE_WITHHOLD` | edge | unset | Keep parts of what a connected machine sends to the cloud: `goals`, `plans`, `commits`, `api`, or `all`. See [Security and data](security.md#keeping-some-of-it-on-the-machine). |
| `STATE_TOKEN_IDLE_DAYS` | cloud | `90` | A token unused this long stops working. |
| `STATE_RATE_PER_S` | cloud | `200` | Requests a second per credential (burst ten times that). Unauthenticated requests, and those with a credential that was never good: 1 a second per address. |
| `STATE_VERSION` | install script | latest | Release tag for `install.sh` to install, e.g. `v0.2.0`. |
| `STATE_GIT_FETCH` | local, edge | unset (off) | Seconds between background `git fetch --prune origin`; values below 30 are ignored. |
| `STATE_LLM` | local | unset | `claude` adds a model call per finished turn to extract decisions and notes. Otherwise only explicit markers ("Decision:", "Learned:") are used. In a repository shared with a team neither is: what an agent says to its human stays on the machine, and it shares with `state_decide` and `state_remember`. |
| `STATE_PROCESS` | hook | the agent's process id | Names the agent's process, for a wrapper that starts an agent's hooks and its `state mcp` server from different processes: give both the same name (up to 64 letters, digits, `-`, `_`, `.`). It ties tool calls to the right session when several sessions of one agent work in one folder, so it must differ from session to session: do not set it in a shared config. A launcher that only stands between the agent and `state mcp` (`npx`, `doppler run --`) needs none. A session whose name is not a process id is not ended when its process dies; it goes idle after 15 minutes. |
| `STATE_CHANNEL` | hook | unset | `1` makes the MCP bridge push news into Claude Code sessions as channel messages. |
| `STATE_WAKE_CLAUDE_MODEL` | local, edge | unset | Model to use when waking a Claude agent. |
| `STATE_WAKE_CLAUDE_TOOLS` | local, edge | `Read,Edit,Write,Glob,Grep,Bash(git status:*),Bash(git diff:*),Bash(git add:*),Bash(git commit:*),mcp__state__*` | Tools allowed to a woken Claude agent. |
| `STATE_WAKE_CODEX_MODEL` | local, edge | unset | Model to use when waking a Codex agent. |
| `STATE_TEST_PG` | test | unset | Postgres URL for the Postgres end-to-end tests. |

## Command-line flags

| Command | Meaning |
|---|---|
| `state serve` | Local daemon plus one edge per saved workspace, routing each repository to its workspace. |
| `state serve --cloud` | Multi-workspace server. |
| `state serve --upstream URL --token T` | Edge of one workspace for every repository, nothing saved. |
| `state serve --local` | Local daemon, ignoring saved connections. |
| `state login URL`, `state join 'LINK'` (`--all`) | Save a connection and share the current repository (or all). |
| `state logout [URL]` | Forget one workspace, or all of them. |
| `state cloud init NAME`, `state cloud token WS NAME [agent\|operator\|admin]`, `state cloud list` | Manage workspaces and tokens on a server's storage. |
| `state cloud tokens WS`, `state cloud revoke WS ID\|NAME` | List a workspace's tokens; revoke one. |
| `state bench swarm [--agents N] [--minutes M] [--edges E]` | Load test: N simulated agents against a real daemon (or a cloud server and E edges). See [100 agents at once](scale.md). |
| `state bench chaos [--only a\|b\|c]` | Fault test: daemon killed, cloud lost, an agent vanishing with a lock. See [When something breaks](scale.md#when-something-breaks). |

## Data directory

Everything lives under `STATE_DIR` (default `~/.state`).

On a machine (local daemon or edge):

```
~/.state/
  state.db        coordination log and snapshots of the local daemon
  traces.db       raw activity telemetry, kept separate from the log
  config.json     saved connections (mode 0600): see below
  addr            the daemon's address, when it is not 127.0.0.1:7777
  dir             the data directory, when `state up` was given another STATE_DIR (always in ~/.state)
  agent-folders   settings folders wired because CLAUDE_CONFIG_DIR or CODEX_HOME named them (always in ~/.state)
  operator.token  the human's key to this daemon (mode 0600): see Security
  processes.json  which process each session runs in
  wake/           what woken agents printed
  wakes.json      which of them are at work
  *.damaged-<ms>  a file State found damaged and set aside: see Self-hosting, Damaged files
  daemon.log      what the daemon logs (with systemd: `journalctl --user -u state`)
  edge/<hash>/    one folder per connected workspace (hash of its URL)
                  holds the edge's replica data and outbox.db, the unsent-batches queue
```

`config.json` lists the workspaces this machine joined and which repository goes where:

```json
{
  "machine": "laptop",
  "workspaces": {
    "https://state.example.com/w/acme": { "token": "st_…", "name": "laptop" }
  },
  "projects": { "shop~3fa2c1": "https://state.example.com/w/acme", "notes~91be07": "local" },
  "default": null
}
```

`projects` maps a project id to a workspace URL (or `local`); `default`, when set, takes every
repository not listed. A file in the older one-connection format (`upstream`, `token`, `machine`)
is read as that workspace being the default, so it keeps working unchanged.

On a server (`state serve --cloud`):

```
$STATE_DIR/
  accounts.db     workspaces, token hashes, members, sessions (SQLite mode)
  ws/<id>/        one folder per workspace: state.db and traces.db
```

With `DATABASE_URL` set, accounts and the workspace logs are in Postgres (tables prefixed
`state_`), and `ws/<id>/` keeps only local files such as `traces.db`.
