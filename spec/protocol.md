# State protocol 0.1

Status: draft, 2026-12-20. Event schema version 1. See [README](README.md) for scope and
versioning, [methods.md](methods.md) for the RPC methods, [events.md](events.md) for the event
kinds and [schemas/](schemas/) for the JSON Schemas.

## 1. Conventions

The key words MUST, MUST NOT, REQUIRED, SHOULD, SHOULD NOT and MAY are to be read as in RFC 2119
and RFC 8174 when, and only when, they appear in capitals.

Each normative rule has an identifier in brackets, such as **[LOG-3]**. The conformance suite
reports its results by these identifiers. A rule marked *(local)* applies to the local profile
only, *(cloud)* to the cloud profile only; unmarked rules apply to both.

Times are integers: milliseconds since the Unix epoch (`ms`). JSON numbers that hold sequence
numbers or times are unsigned or signed 64-bit integers.

### 1.1 Roles in the protocol

- A **server** keeps one or more **workspaces**. Each workspace has one append-only event log
  and the state folded from it. State's daemon (`state serve`) is a server with one workspace
  per machine (the *local profile*); `state serve --cloud` is a server with many workspaces,
  reached under `/w/<ws>/` with tokens (the *cloud profile*).
- An **agent** is one session of an AI coding tool (Claude Code, Codex, Grok Build, Antigravity,
  any MCP client) or a subagent inside one. Agents reach the server through **hooks** (the tool
  calls a command on each step), through **MCP** (the agent calls tools), or through the RPC
  endpoint directly.
- An **operator** is the human who runs the agents, or a supervisor agent acting for them.
  Operators may intervene: pause, wake, freeze, snooze, decide.
- An **edge** is a server on a developer's machine that replicates a cloud workspace and pushes
  its machine's facts (sessions, edits, commits) up to it.

### 1.2 Conformance

A server conforms to State protocol 0.1 in a profile when it satisfies every rule of this
document, [methods.md](methods.md) and [events.md](events.md) that applies to that profile.
Rules that need features the server does not offer are skipped only where this document says
they are optional (for example the hook protocol needs a shared file system to observe edits,
section 9.4).

## 2. The event log

### 2.1 Events

Everything authoritative in a workspace is an **event** in its log. An event is a JSON object:

| Field | Type | Meaning |
|---|---|---|
| `seq` | integer ≥ 1 | Position in the log |
| `ts` | integer, ms | When the step that appended it was committed; for a step an edge sent late, when it happened (EDGE-7) |
| `v` | integer | Event schema version; 1 in this version |
| `actor` | string | Who caused it: an agent id, an operator identity, `"reactor"`, `"system"`, `"git"`, or `"<edge> (edge)"` |
| `idem` | string, optional | Idempotency key of the step (first event of a step only) |
| `cause` | integer, optional | `seq` of the event this one follows from |
| `body` | object | The event itself: `{"type": "<kind>", …fields}` |

- **[LOG-1]** `seq` MUST start at 1 and increase by exactly 1 per event: the log has no gaps.
- **[LOG-2]** Every event MUST validate against [`schemas/event.schema.json`](schemas/event.schema.json):
  its `body.type` is one of the 35 kinds of [events.md](events.md) with the fields given there.
- **[LOG-3]** `v` MUST be 1 for every event written under this version. A reader MUST skip (and
  SHOULD count and report) an event it cannot decode rather than stop reading the log.

### 2.2 Steps

A **step** is what one request (an RPC call, a hook, an edge batch, a timer tick) appends.

- **[LOG-4]** A step's events MUST be appended atomically: a reader sees all of them or none.
  All events of one step carry the same `ts`. A step that cannot be appended MUST leave no trace:
  not in the state, and not in the keys LOG-6 remembers, so that its retry is a first try.
- **[LOG-5]** The server derives reactions (conflicts, notifications, releases) from each event
  of a step and appends them to the same step, with `actor` `"reactor"` and `cause` set to the
  `seq` of the step's event they follow from (or that event's own `cause`). Reactions are events
  like any other: replay applies them and never derives them again.
- **[LOG-6]** A step MAY carry an idempotency key (`idem`). If a step with the same key was
  already appended, the server MUST append nothing and answer as for a duplicate (for
  `task.create`: `{"duplicate": true}`). The key is stored on the step's first event.
- **[LOG-7]** A method listed as *durable* in [methods.md](methods.md) MUST NOT answer success
  before the step it appended is durable (would survive a restart). If durability is not
  confirmed in time it MUST answer with an error, and the caller should treat the call as not
  done.

### 2.3 State and the fold

The **state** of a workspace is the fold of its log: `state = fold(apply, empty, events)`.
[events.md](events.md) gives `apply` for each kind.

- **[LOG-8]** `apply` MUST be a function of the state and the event alone: it reads the event's
  own `seq` and `ts`, never the clock, the environment, randomness, the file system or the
  network, and iterates containers in a fixed order. (Guarantee 4, section 11.5.)
- **[LOG-9]** After `apply`, the state's `version` MUST equal the event's `seq`.
- **[LOG-10]** Every `version` a server reports (in answers, health and the stream) MUST be one
  the durable log holds: a client that reads `log.after` from it never misses events below it.
  `state.wait` counts only durable steps as passing `since`, and the stream announces a step
  once it is durable.

### 2.4 Ids

Objects created by events get ids made from the `seq` of the event that created them: a one-letter
prefix followed by the `seq` in base 36 (digits `0-9a-z`, no leading zeros).

| Prefix | Object | Created by |
|---|---|---|
| `c` | claim | `claim_acquired` |
| `t` | task | `task_created` |
| `d` | decision | `decision_recorded` |
| `m` | memory | `memory_stored` |
| `x` | conflict | `conflict_opened` |
| `n` | notification | `notified` |
| `r` | recall | `recalled` |

- **[ID-1]** A server MUST assign these ids when it appends the event, as `prefix + base36(seq)`.
  A client MUST treat ids as opaque strings except for the prefix, which says what the id names
  (an MCP client routes `state_resolve` by it).

## 3. Identity

### 3.1 Agents

An agent is identified by an **agent id**, a string. An agent record (see `agent_seen`) has a
`kind` (the tool: `claude`, `codex`, `grok`, `antigravity`, or any MCP client's name), a
`session`, a working directory `cwd`, and optionally a `repo`, a `worktree` and a `branch`.

- **[ID-2]** An agent known through hooks has the id `<k>-<h>`, where `<k>` is its kind with every
  character other than ASCII letters, digits and `_` removed, cut to 20 characters, and `<h>` is
  the first 10 hexadecimal digits of the 64-bit FNV-1a hash of its session id (offset basis
  `0xcbf29ce484222325`, prime `0x100000001b3`), formatted as 16 lowercase hex digits.
- **[ID-3]** A subagent's session is `<parent session>/<subagent id>`. In the hook protocol the
  subagent id comes from the payload's `agent_id` field (section 9.2).
- An agent that first appears over MCP or RPC with a kind and a working directory but no session
  gets the session `mcp<6 hex digits of FNV-1a of its namespaced cwd>`; a second such client of
  the same kind in the same folder at the same time gets that name followed by `-` and 6 hex
  digits of its process's name (RPC-2). A session that starts or goes on at an edge while the
  workspace knows it on another machine (resumed there, or the machine has a new name) is there
  the session `<session>@<edge>`, an agent of its own. A remote MCP agent's
  session is `remote:<token name>`. A call with a kind but neither an agent nor a working
  directory acts as `<kind>-anon`, and as `agent-anon` when it gives no kind either (an empty name
  or kind is none). Only with the operator key or an operator token is a call that names nobody the
  human's own.

### 3.2 Session families

- **[ID-4]** Two agents are of the same **session family** when they are the same id, or when
  both are known and have the same kind and the same top-level session (the session up to its
  first `/`). An agent id the server does not know is a family of its own. A family shares its
  claims (section 4.3): a session, its subagents and its parent never lock each other out. A claim
  a subagent asks for is recorded as its top-level session's, if the server knows that one; a wait
  (`claim_blocked`) is recorded as the subagent's own, which is told when the lock frees.

### 3.3 Operators and reserved identities

- **[ID-5]** The identity `human`, any identity starting with `human ` (for example
  `human via laptop`), and any identity starting with `supervisor` are **operator identities**.
  Their claims always bind (section 4.2) and they are never sessions: they are always live,
  and broadcasts (`note` to everyone) never reach them.
- **[ID-6]** A **reserved** identity is one whose ASCII letters and digits, read in lowercase
  with every other byte left out, begin with `human`, `supervisor`, `thehuman` or
  `thesupervisor`: `the human`, `Human-1`, `h.u.m.a.n` and `human` after a zero-width space all
  are. Only an operator may use a reserved identity as the `kind`, `agent`, `by` or `from` of a
  call (section 6).

### 3.4 Working directories, worktrees and edges

- A local server records an agent's `cwd` as an absolute path, and its `worktree` as the top
  level of the git worktree that contains it (resolved by the server, which runs git).
- **[ID-7]** On an edge, and in a cloud workspace, a path on a machine is written
  `<edge>:/path`, where `<edge>` is the edge's name (in the cloud: the name of the token it
  connects with), not empty and with no `/`. A name another token of the workspace has, or had
  before it stopped working, gets `-<n>` added (EDGE-5 gives a machine its own back); a server MUST NOT make a token with any other name.
  A path is on the machine named by what comes before its first `:/`, if that is such a name: an
  agent whose `cwd` has the form `<edge>:/…` lives on that machine.
- A resource is about a repository, not a worktree: `file:<repo>/<path>` names the same file in
  every worktree of `<repo>` (section 4.1). `<repo>` is the project's identifier: the name of the
  repository's common git directory, or an id derived from its remote. It may get another one once
  (EDGE-9).

### 3.5 Agent status

An agent's `status` is `active`, `idle` or `ended`. Any sign of life (a hook, a touch, an
intention) makes a session `active` unless it `ended`. A server SHOULD mark an agent `idle` after
15 minutes without a sign of life and `ended` after 3 hours without one, and MUST release an ended
agent's claims and reopen the tasks it held (`claim_released`, `task_changed` by the reactor).

- **[ID-8]** A top-level session that ends takes its subagents with it: the server MUST mark each
  of them `ended` in the same step. When a subagent ends before its session, the tasks it held MUST
  go to that session (`task_changed` with the session's agent as `assignee`), not to the backlog.
- A session that is killed sends no `SessionEnd`. A local server that can see the process a
  session's hooks named (RPC-6) SHOULD mark the session `ended` once that process is gone, and
  SHOULD do so before it writes the briefing of a session that starts. It MUST NOT do so for a
  process it never saw running, that only one hook named (a wrapper of that hook) or that it cannot
  look at right now, nor when the session's hooks have named another process since.
- Steps that record nothing are signs of life too: a server SHOULD append `acked` with no `ids`
  for a session whose last event is a few minutes old (State: 2), so that `last_seen` is true.

## 4. Resources and locks

### 4.1 Resources and patterns

A **resource** is a string `<scheme>:<id>`: `file:<repo>/<path>` for a file, `api:<path>` for an
HTTP route a file serves, and any other scheme for things that are not files (`db:test`,
`env:staging`, `doc:onboarding`). A **pattern** is a resource or a prefix of resources ending in
`*`.

- **[RES-1]** A pattern `p` **covers** a resource `r` when `p` ends in `*` and `r` starts with `p`
  without its `*`, or when `p` equals `r`.
- **[RES-2]** Two patterns **overlap** when there is a resource that both cover. Equivalently:
  two plain resources overlap when equal; a prefix `p*` and a plain `r` when `r` starts with `p`;
  two prefixes `p*` and `q*` when one of `p`, `q` starts with the other.
- In RPC parameters a resource MAY be given as a path. The server resolves a path against the
  caller's worktree (a path in full: against the worktree it is in) into `file:<repo>/<path>`; a
  string that contains `:` and does not start with `/` is taken as a resource id; a trailing `*`
  is kept. An edge resolves the paths of a call it forwards: a cloud sees no folders.
- **[RES-6]** A name in a list of resources that stands for a folder is a pattern for all that is
  in it: `file:<repo>/x/`, `file:<repo>/x/**` and `file:<repo>/x/*` are all `file:<repo>/x/*`, and
  so is `file:<repo>/x` where the server knows `x` to be a folder. Empty and `.` parts of a path are
  dropped. A claim or a freeze on a `file:` pattern with a `*` before its end would cover nothing
  (RES-1): it MUST be refused.

### 4.2 Serial resources and binding locks

Git merges ordinary source files line by line, so a lock on one only tells others who works
there. What git cannot merge is **serial**.

- **[RES-3]** A resource is serial when it is not a file (any scheme but `file:`), or when it is a
  file (a trailing `*` ignored) that is under a directory named `migrations`, ends in
  `/migrations`, is under a directory named `generated`, has `.generated.` or `.min.` in its
  name, is a lockfile (`package-lock.json`, `yarn.lock`, `pnpm-lock.yaml`, `Cargo.lock`,
  `poetry.lock`, `Gemfile.lock`, `go.sum`, `composer.lock`, `uv.lock`, compared case-
  insensitively), or has a binary extension (`png jpg jpeg gif webp ico pdf zip gz woff woff2
  ttf mp3 mp4 sqlite db bin wasm`). A server MAY let its operator add serial paths
  (State: `STATE_SERIAL`, comma-separated substrings) or make every resource serial
  (State: `STATE_LOCKS=all`); such settings MUST NOT change while claims are held.
- **[RES-5]** Locks compare a numbered migration by its folder and number, so a claim on
  `migrations/0004`, one on `migrations/0004_a.sql` and an edit of `migrations/0004_b.sql` are
  about one resource: before RES-1 and RES-2 apply in LOCK-1 and LOCK-6, a file pattern whose name
  below the last `migrations` directory (Alembic's `versions` and folders that are only digits
  aside) starts with a number, followed by nothing, `_`, `-` or `.`, is cut after that number. The
  number is a counter or a timestamp (`20240102030405`, `2024-01-02-030405`); a date alone
  (`20240102`, `2024-01-02`) is none. Claims keep the pattern they were given.
- **[RES-4]** A claim **binds** a resource when the claim's holder is an operator identity, or
  when the resource or the claim's pattern is serial. A claim that binds keeps other families
  out; one that does not only informs.

### 4.3 Claims

A **claim** (lock) is `{id, agent, resource, mode, reason, created, expires, lease_ms, waiters, asker}`.
`resource` is a pattern; `mode` is `exclusive` or `shared`.

- **[LOCK-1]** A held claim `h` **blocks** a new claim on resource `r` in mode `m` by agent `a`
  exactly when: `h.agent` is not of `a`'s session family; `h.expires` is after now; `h.resource`
  and `r` overlap; `h.mode` or `m` is `exclusive`; and the lock binds (`h.agent` is an operator
  identity, or `r` or `h.resource` is serial). This is `locktable::blocks`, proved in Rattle
  (guarantee 2).
- **[LOCK-2]** `claim.acquire` is all or nothing: if any resource of the call is blocked, the
  server MUST append no `claim_acquired` event for any of them and answer `granted: false` with
  one `denied` entry per blocking claim. The check and the append MUST happen atomically with
  respect to every other write in the workspace.
- **[LOCK-3]** A non-operator caller MUST NOT be able to skip the check: a `force` parameter from
  anyone but an operator is ignored (section 6). `lock.freeze` takes the operator's claim with
  force, on purpose: the freeze is granted and older claims stay beside it.
- **[LOCK-4]** A claim on a resource the claimant itself already holds (same agent, same
  pattern) replaces it: the server appends `claim_released` (reason `renewed`) for the old claim,
  then `claim_acquired`. While somebody waits for the old claim (LOCK-8) the new one keeps its
  `waiters` and, if it is a lease that still lives, expires no later. Claims of other members of its family stay beside it.
- **[LOCK-5]** When a claim is refused, the server appends `claim_blocked {agent, claim, resource}`
  for each blocking claim (unless the call carries `retry`), so the holder is told someone waits
  and the waiter is told when it frees. If another claim keeps the waiter out by then (a freeze
  set over it), it waits for that one: `claim_blocked` is appended for it.
- **[LOCK-6]** An agent's edit of a resource is refused (hook `PreToolUse`, section 9.3) while a
  live exclusive claim of another family binds it, held by an operator identity or by an agent
  that is known and not ended (LOCK-11 makes these every holder in the table). A server
  MAY run in advisory mode (State: `STATE_LOCKS=warn`), where
  the edit is allowed with a warning; freezes by operators are refused in either mode.
- **[LOCK-11]** Both checks (LOCK-1, LOCK-6) count the same claims: those of live holders, an
  operator identity or a known agent that has not ended. To keep it so, `claim.acquire` MUST
  refuse a caller that is neither (an `agent` id no session registered, an ended one, or a
  default identity such as State's `<kind>-anon`) with `not_found`, appending nothing. A caller
  met for the first time in this call (RPC-2: `kind` and `cwd`, as an MCP-only agent's first
  `state_claim`) is a known agent: it is registered in the claim's step (HTTP-5). The
  step that ends an agent MUST release its claims (`claim_released`, reason `session ended`).
  A server MAY ignore holders that are not live in LOCK-1 as well; State need not, since its
  table holds none.
- **[LOCK-12]** With `others`, a caller that is not an operator identity and gives no `by` (so it
  speaks as an agent, whatever key or token the call carries) MUST NOT release a claim that an
  operator identity holds. On a cloud server it MUST NOT release a claim of an agent that works on
  another machine than the call comes from either (ID-7: the machine of `cwd`, which an edge gives in
  every `claim.release` it forwards, else of the caller; a caller on no machine releases only its own
  family's). If the call names such a claim it is refused and releases nothing, and the refusal says
  who can lift it.

### 4.4 Leases and expiry

- **[LOCK-7]** An agent's claim is a lease: `lease_ms` > 0, `expires = created + ttl`. The default
  ttl is the server's lease length (State: `STATE_LEASE_S`, default 900 s); a call may ask for
  `ttl_s`, which the server clamps to [30 s, 24 h]. An operator's claim has `lease_ms` 0 and a
  fixed expiry (default 4 h).
- **[LOCK-8]** A lease MAY be renewed by its family's activity (State renews on hooks and tool calls), by
  appending `claim_renewed {id, agent, expires}`. A renewal MUST only happen while the lease
  still lives (`expires` after now), past half its time, and while nobody waits for it (nobody among
  its `waiters` of another family is live: a waiter was told that it hears when the lock is free, and
  need not ask again); a lease that ran out MUST NOT be renewed. (`locktable::renews`,
  proved in Rattle.)
- **[LOCK-9]** A claim whose `expires` has passed keeps nobody out (LOCK-1). The server MUST
  remove it from the table by appending `claim_released` with `by: "system"` within a bounded
  time (State: a tick every 5 s).
- **[LOCK-10]** When a claim is released by someone other than its holder (an operator, the
  timer, the end of a task), the holder, if live and not an operator, MUST be notified
  (`notified`, kind `lock_lost`). Each waiter of another family that is live and no longer
  blocked SHOULD be notified (kind `lock_free`).

## 5. HTTP transport

### 5.1 Endpoints

| Profile | Endpoint | Method | Purpose |
|---|---|---|---|
| local | `/v1/rpc` | POST | RPC (section 7) |
| local | `/v1/hook/<kind>` | POST | Hook payloads (section 9); JSON from a hook client only (HTTP-8) |
| local | `/v1/health` | GET | Health |
| local | `/v1/session` | POST, DELETE | Trade the operator key for a cookie; forget it |
| local | `/v1/stream` | GET | Server-sent events, one per step |
| cloud | `/w/<ws>/v1/rpc` | POST | RPC |
| cloud | `/w/<ws>/v1/hook/<kind>` | POST | Hook payloads |
| cloud | `/w/<ws>/v1/edge/<push\|manifest\|files>` | POST | Edge protocol (section 10) |
| cloud | `/w/<ws>/v1/session` | POST, DELETE | Trade a token for a cookie; forget it |
| cloud | `/w/<ws>/v1/stream` | GET | Server-sent events |
| cloud | `/w/<ws>/v1/health` | GET | Health of the workspace (a token of it) |
| cloud | `/w/<ws>/mcp` | POST | Remote MCP (section 8) |
| cloud | `/healthz` | GET | Health of the server (*deprecated* as the protocol's health, HTTP-6) |

A workspace id (cloud) is 3 to 48 characters of lowercase ASCII letters, digits and `-`, not
starting with `-`.

### 5.2 Requests and responses

- **[HTTP-1]** An RPC request is a POST with a JSON body `{"method": <string>, "params": <object>}`
  and `Content-Type: application/json`. `params` MAY be omitted or null; it is then `{}`. Of any
  other type it MUST be refused with 400.
- **[HTTP-2]** *(local)* An RPC request MUST carry the header `X-State` (any value); without it the
  server MUST answer 403 and do nothing. *(cloud)* A request authenticated by a cookie MUST carry
  `X-State`; one authenticated by a bearer token need not. A web page cannot set this header on a
  cross-site request without the server's consent, so it cannot forge calls.
- **[HTTP-3]** A successful call answers 200 with `{"ok": true, "result": <result>}`.
- **[HTTP-4]** A call the method refuses (missing or bad parameter, unknown id, unknown method)
  answers 400 with `{"ok": false, "error": <string>, "code": <code>}`; the error is a sentence for
  a person or an agent to read. A refused credential or role answers 401 or 403 with the same
  shape. An internal failure answers 500.
- **[HTTP-10]** Every refusal MUST carry `code`, one of: `unauthenticated` (401), `forbidden`
  (403), `unknown_method`, `bad_param` (a missing or malformed parameter, an ambiguous name),
  `not_found` (an unknown id or name), `conflict` (the target is in a state that refuses the
  change, such as a task already done), `unavailable` (the server could not finish; retry), and
  `internal` (500). A client MUST treat an unknown code as `bad_param`; new codes may be added in
  minor versions.
- **[HTTP-5]** A refused call MUST append no event: a refusal of the credential, the role or the
  header (401, 403), and a call the method refuses (400), except `unavailable` (HTTP-10), where
  the step may have been decided. A caller met for the first time (RPC-2) is registered with the
  call's own step, or not at all if the call is refused. (On an edge, a call forwarded to the
  cloud registers its caller locally first, so that the cloud knows the agent.)
- **[HTTP-6]** `GET <base>/v1/health` answers 200 with `{"ok": true, "protocol": "0.1",
  "version": <seq>, "skipped_events": <n>}` in both profiles, where `version` is the workspace's
  durable version (LOG-10) and `skipped_events` counts events the server could not decode at
  start (LOG-3). It MAY add `failed_steps`: steps it could not record since it started (LOG-4), and
  `problems`: what is lost or damaged and what to do about it, as sentences for a person.
  *(local)* It needs no credential and adds `workspaces` (how many it serves).
  *(local)* It MAY also say which daemon this is, for tools on the same machine: `build` (a string
  that differs between builds), `pid`, `data` (an opaque name of its data folder), `started_by`, `connections` (an opaque name of
  the workspaces and tokens that were saved when it started).
  *(cloud)* It needs a token of the workspace (401 without one, as for RPC). The cloud's
  server-wide `GET /healthz` (`{"ok": true, "protocol", "workspaces_open", "skipped_events",
  "storage"}`) stays for the server's operators and is *deprecated* as the protocol's health: a
  client SHOULD use `<base>/v1/health`.
- **[HTTP-9]** Every health answer MUST carry `protocol`, the `MAJOR.MINOR` version of this
  specification the server implements. A client SHOULD refuse to work with a server whose major
  version it does not know.
- **[HTTP-7]** `/v1/stream` sends one server-sent event per step with data
  `{"v": <version>, "kinds": [<event kinds of the step>]}`. A client MUST NOT rely on getting
  every step (a slow reader may miss some); it reads the log with `log.after` for that.
- **[HTTP-8]** *(local)* A hook request MUST carry `Content-Type: application/json` and MUST NOT
  carry `Sec-Fetch-Site`; otherwise the server refuses it with 403 and appends nothing. A web page
  can send neither a JSON body without a CORS preflight nor a request without that header, so a
  page cannot speak for an agent through the user's browser.
- *(local)* A request MAY name the workspace it means with `X-State-Workspace` (`local`, or the
  key or URL of a connected cloud workspace) and the caller's folder with `X-State-Cwd`; the
  server routes by these, else by `params.cwd`.

### 5.3 Results that are not enveloped

`state.snapshot` and `state.wait` are answered by the HTTP layer itself, with the same envelope.
`hook` replies (section 9) are not enveloped: the body is what the agent's tool expects.

## 6. Access control

### 6.1 Local profile: the operator key

The local server keeps an **operator key**, a random secret of at least 32 characters, in a file
only its owner can read (State: `<STATE_DIR>/operator.token`, mode 0600). The human's terminal,
the dashboard and an operator's MCP server present it; agents do not have it.

- **[AUTH-L1]** A request presents the key in the header `X-State-Operator` or in the cookie
  `state_op`. The server MUST compare in constant time.
- **[AUTH-L2]** Without the key, the server MUST refuse with 403, before any effect, the methods
  `agent.control`, `agent.wake`, `lock.freeze`, `attention.snooze`, `decision.status`,
  `token.create`, `token.list` and `token.revoke`.
- **[AUTH-L3]** Without the key, the server MUST refuse with 403 a call whose `params.kind`,
  `params.agent`, `params.by` or `params.from` is a reserved or operator identity (ID-5, ID-6), and
  MUST NOT take a call that names nobody for an operator's (section 3.1).
- **[AUTH-L4]** Without the key, the server MUST remove `force` and `by` from `params`, and `from`
  from a `note.send`, before the method sees them.
- **[AUTH-L5]** A request from a browser (it carries `Sec-Fetch-Site` or `Origin`) without the key MUST get
  401 for every method but `whoami`, and 401 on `/v1/stream`.
- **[AUTH-L6]** `POST /v1/session` with `X-State` and `Authorization: Bearer <operator key>` sets
  the cookie `state_op` (HttpOnly, SameSite=Strict, Path=/); with a wrong key it answers 403.
  `DELETE /v1/session` with `X-State` clears it; without `X-State` it answers 403.
- **[AUTH-L7]** `whoami` answers the common core of section 6.3 (`role` `operator` with the key,
  else `agent`; `operator` says whether the request presented the key) and `{"machine",
  "local": true}`. `local` is *deprecated*: the profile says it.
- **[AUTH-L8]** The server MUST refuse with 403, before any effect, a request whose `Host` is
  neither an IP address, nor a name the public DNS cannot hold (one label such as `localhost`, or
  one under `.localhost` or `.internal`), nor a name it was configured with,
  and a request whose `Origin` is not the address it was sent to or a configured one: a web page
  whose name was made to resolve to this machine sends its own.
- **[AUTH-L9]** Without the key, a `kind` as in [AUTH-C9] MUST be refused: 400 for a hook
  (`/v1/hook/<kind>`), 403 for a call's `params.kind` (except where `kind` is the note's or the
  problem's own).

- **[AUTH-L10]** *(edge)* Without the key, a call that the cloud decides (the edge forwards it with
  the machine's token) MUST be refused with 403 when its `params.agent` lives elsewhere than on
  this machine (ID-7).

In the local profile an agent names itself (`agent`, or `kind` and `cwd`): every process of the
machine's user is trusted to say which session of this machine it is. Only the operator's powers are
guarded.

### 6.2 Cloud profile: tokens and roles

Every cloud request presents a **token**: `Authorization: Bearer st_…`, or the workspace's
cookie `state_<ws>` (dashes as underscores) that `POST /w/<ws>/v1/session` sets. Tokens are never
accepted in query strings. Each token belongs to one workspace and has a **name** and a **role**:
`agent`, `operator` or `admin`; a token may belong to a person (its *owner*).

- **[AUTH-C1]** A request without a token MUST get 401; with an unknown, revoked, expired or idle
  token, 401; with a token of another workspace, 403.
- **[AUTH-C2]** The decision of who may do what is `access::decide` (proved in Rattle, guarantee
  1, section 11.2). An agent token MUST be refused (403) the methods `agent.control`,
  `agent.wake`, `lock.freeze`, `attention.snooze`, `decision.status`, `token.create`,
  `token.list`, `token.revoke`, `hook` and `mcp.closed`.
- **[AUTH-C3]** An agent token MUST be refused (403) when the call's `kind` or the agent it speaks
  as is reserved (ID-6).
- **[AUTH-C4]** An agent token speaks as `params.agent` if given (an empty one is not), else as
  `<slug(kind)>-<slug(token name)>` (slug: lowercase, ASCII letters and digits kept, anything
  else `-`, at most 32 characters). It may speak for an agent that lives on an edge only if the
  edge is this token (by name); for any other agent, only if no token spoke for it before or this
  one did. The first token to speak for an agent binds it; the binding MUST survive a restart of
  the server, and an agent bound to a token that was revoked, expired or went idle is free again.
- **[AUTH-C10]** A session family (a session `<s>` and its subagents `<s>/<…>`, of one kind) belongs
  to one token, as an agent does (AUTH-C4): the first token that names a session of the family, by
  a hook or an edge's push, binds it. A hook from another token naming a session of that family
  MUST be refused (403), and an edge's `agent_seen` for it MUST NOT be taken in. A hook whose
  working directory is on an edge (`<machine>:/path`) MUST be refused (403) unless the token is
  that edge. Without this, a token could join another's family, and with it its locks and tasks,
  or place an agent where another machine's edge would act for it.
- **[AUTH-C5]** For an allowed agent-token call the server MUST remove `by`, `force` and `others`
  from `params`, and `from` from a `note.send` (the note is then signed with the agent's label,
  M-NOTE-2), and set `params.agent` to the agent it speaks as. Other methods' `from` (such as
  `edge.add`'s source resource) stays.
- **[AUTH-C6]** An operator token's call acts as `human via <token name>` unless it names an agent
  or a non-human kind. A person that `agent`, `kind` or a note's `from` names (ID-6, but not the
  supervisor), and any `by` but `supervisor…`, is replaced by it: nobody signs as another token's
  person. (`agent.wake` refuses a `by` that is no operator id, M-WAKE-1; and a `kind` that is the
  note's or the problem's own stays.) An operator (not an admin) MAY pause or wake only agents whose owner is the
  token's owner (or agents with no owner when the token has none); the pause then acts on exactly
  the agents that were checked.
- **[AUTH-C7]** Only an admin token may call `token.list` and `token.revoke`, and only an admin may
  create a token with role `admin`. A token whose role is none of `agent`, `operator`, `admin`
  MUST be refused everything.
- **[AUTH-C8]** `whoami` answers the common core of section 6.3 for the token (`role` its role,
  `operator` true unless it is `agent`) and `name`.
- **[AUTH-C9]** A hook (`/w/<ws>/v1/hook/<kind>`) and remote MCP (`X-State-Kind`) with a reserved
  kind, a kind longer than 32 characters, or a kind with characters other than ASCII letters,
  digits, `-` and `_`, MUST be refused with 400.

### 6.3 Who is asking

- **[AUTH-W1]** `whoami` answers in both profiles at least `{"role": <string>, "operator": <bool>,
  "owner": <string|null>}`: `role` is `agent`, `operator` or `admin`; `operator` says whether the
  request may call the operator methods; `owner` is the person behind the credential, if known.
  The other fields of AUTH-L7 and AUTH-C8 are profile-specific; a client SHOULD rely on the core.

## 7. RPC

[methods.md](methods.md) lists every method. Some rules hold for all of them:

- **[RPC-1]** An unknown method MUST be refused with 400 and an error naming it.
- **[RPC-2]** The caller of a method that acts for an agent is resolved in this order: an explicit
  `params.agent`; `params.kind` `human` or `supervisor` (the operator itself); the agent whose hook
  announced this very call (`params.tool_use`, RPC-7); the live session of
  `params.kind` that runs in `params.process` (RPC-6); the live agent of `params.kind` whose `cwd`
  or worktree is `params.cwd` (preferring top-level sessions, then the most recently seen), but
  none known to call from another process; else a new agent registered for that kind and folder
  (section 3.1).
- **[RPC-3]** Parameters that take a list of strings accept a JSON array or a comma-separated
  string; empty items are dropped.
- **[RPC-4]** A server MUST redact secrets (API keys, tokens, passwords in recognizable form) in
  parameters before they reach the log, and in the lines of a file's export surface (a default
  value such as `key = 'sk_live_…'`; types stay). Names of folders, files, branches,
  resources and agents (`cwd`, `resources`, `worktree`, `assignee`, …) that hold no recognizable
  secret MUST stay as they are, also when they look random: `PROJ-1234-add-a-tenant-to-the-login-form`
  says who calls (RPC-2), and a lock on `20261222120000_AddTenantToTheLoginForm.sql` binds under
  that name only.
- **[RPC-5]** A successful call's `result` MUST validate against `$defs.result` of the method's
  schema in [`schemas/methods/`](schemas/methods/). The suite validates every result it receives.
- **[RPC-8]** A call that changes state may carry `params.call_id`, a random string of the client's
  choice. A server that answered a call of the same method with that `call_id` in the last 10
  minutes, or is still at work on one, MUST give the same answer and do nothing more: a client that
  got no answer can ask again without doing it twice. That answer says how things stood the first
  time, so a client SHOULD NOT send one with a call that sets something and may be repeated (a
  lock, a release, a pause).
- **[RPC-6]** Several sessions of one agent may work in one folder, so a client that calls for a
  session SHOULD name the process that session runs in, as `params.process`: up to 64 ASCII
  letters, digits, `-`, `_` and `.`, the same name its hooks send in the header
  `X-State-Process` (section 9). `state mcp` and `state-hook` send the process id of the agent
  that started them, or `$STATE_PROCESS`. When a session's hooks named a process, a local server
  MUST take a call that names the same process and kind for that session's, whichever session of
  the folder was active last; when a process runs several sessions, for the one in `params.cwd`,
  then the one whose hook came last. A launcher may stay between the agent and its MCP server
  (`npx`, `doppler run --`): the client MAY name the processes above it, nearest first, as
  `params.ancestors`, and the server takes the nearest that hooks of that kind named. Process names
  mean something on one machine only: a cloud server ignores them, and an edge resolves the caller
  before it forwards a call.
- **[RPC-7]** A subagent shares its parent's process and MCP server. When the tool gives each call
  an id and its `PreToolUse` hook for an MCP tool carries it as `tool_use_id` (Claude Code: also in
  the call's `_meta["claudecode/toolUseId"]`), the client SHOULD pass it as `params.tool_use`; a
  local server MUST then take the call for the agent of that hook, subagent or not.

## 8. MCP

An agent that speaks the Model Context Protocol reaches State through an MCP server: locally,
`state mcp <kind>` over stdio, which calls the local server's RPC; in the cloud, the remote
endpoint `POST /w/<ws>/mcp` (stateless JSON-RPC 2.0 over HTTP, one message per request).

- **[MCP-1]** The endpoint MUST answer `initialize` with `{"protocolVersion", "capabilities":
  {"tools": {"listChanged": false}}, "serverInfo": {"name": "state", "version"}, "instructions"}`,
  echoing the client's `protocolVersion` when given.
- **[MCP-2]** `tools/list` MUST list at least the agent tools of the table below with JSON-Schema
  `inputSchema`s; an operator's session also gets the operator tools.
- **[MCP-3]** `tools/call` routes a tool to the RPC method in the table, with the caller's
  identity added, and answers `{"content": [{"type": "text", "text": …}], "isError": <bool>}`;
  a refused call is a result with `isError: true`, not a JSON-RPC error.
- **[MCP-4]** A JSON-RPC notification (no `id`) gets no body (HTTP 202 on the remote endpoint).
  An unknown method gets the JSON-RPC error `-32601`. A remote agent bound to another token gets
  error `-32001`.
- **[MCP-5]** Remote MCP identifies the agent as the session `remote:<token name>` of kind
  `X-State-Kind` (default `agent`); an operator token's session acts as `human via <token>`.
- **[MCP-10]** An agent that lives on no machine (remote MCP, or hooks sent straight to a cloud server)
  works in the repository of the files it names in `intent.set` or `claim.acquire`, if the workspace
  knows that repository and no other one that the name could mean: the server appends an `agent_seen` with that `repo`, and again when the agent
  names files of another one. It counts there as any other agent does (`alone`, decisions without a
  scope, broadcast notes).
- **[MCP-6]** A tool MUST NOT route an agent to an operator-only method. `state_resolve` with a
  decision id from an agent answers, without calling any method, a tool error saying that the
  human changes decisions and that `state_tell` reaches them.
- **[MCP-7]** `tools/call` with a name that `tools/list` does not list for the session runs
  nothing and answers a tool error that names the tools there are; an RPC method name is no tool.
- **[MCP-8]** The caller is the connection's agent, whatever the arguments say: an argument that is
  not a parameter of the tool (`agent`, `by`, `kind`, …) MUST NOT reach the RPC method, and the
  answer names it. A call without a required parameter runs nothing and answers a tool error that
  names the parameter and shows a call that works. An empty string counts as not given. What a call
  says about a task that exists (`text`, `description`) is a note on it: only `title` and `detail`
  by those names change the task's own text.
- **[MCP-9]** The text of a reply is for a model: sentences and short lines, not the method's JSON,
  with `format: "json"` as the way to get that. A list that is cut says how many entries it leaves
  out, and problems with one cause (one author's changes to a file that may break many agents' files)
  are told once, with each change and every id needed to act on them.

| Tool | RPC method | | Tool | RPC method |
|---|---|---|---|---|
| `state_sync` | `state.sync` (`wait_s`: asks `task.ready` up to 600 s first) | | `state_task` | `task.<action>` (`create`, `claim`, `update`, `list`, `get`) |
| `state_overview` | `state.overview` | | `state_decide` | `decision.record` |
| `state_report` | `state.report` (with `text`: `intent.set`) | | `state_remember` | `memory.remember` |
| `state_digest` | `digest` (text) | | `state_recall` | `memory.recall` |
| `state_tell` | `note.send` (with `recall`: `recall.open`) | | `state_deps` | `deps.of` (`path#function`: `recall.show`) |
| `state_intend` | `intent.set` | | `state_link` | `edge.add` |
| `state_claim` | `claim.acquire` (`wait_s`: retries up to 600 s) | | `state_resolve` | by id prefix: `d` → `decision.status` for the operator, an explanation for an agent (MCP-6), `m` → `memory.status`, `r` → `recall.close`, else `conflict.resolve` |
| `state_release` | `claim.release` | | | |

Operator tools: `state_attention` (`attention`), `state_search` (`events.search`), `state_branch`
(`branch.report`), `state_agent` (`view.agent`), `state_file` (`view.file`), `state_watch`
(`state.wait`), `state_pause` / `state_resume` (`agent.control`), `state_wake` (`agent.wake`),
`state_freeze` (`lock.freeze`). The tools' descriptions and input schemas are in `src/mcp.rs` and
[`../docs/mcp.md`](../docs/mcp.md). Agents that have not seen the schemas guess, so the server maps
common aliases of parameter names and actions (`message` for `text`, `files` for `resources`, a
release of task `t4` to `task.update` with status `open`). `format: "json"` in any call answers the
RPC method's result as JSON instead of text. The `agent` of `state_digest`, `state_search` and
`state_branch` is whom the question is about; it reaches the method as `about`.

## 9. Hooks

### 9.1 Transport

An agent's tool runs a hook command on each step; the command POSTs the tool's JSON payload, as
it is, to `/v1/hook/<kind>` (cloud: `/w/<ws>/v1/hook/<kind>` with a token) and prints the answer
for the tool. State's `state-hook` binary does this in one loopback request, and names the agent's
process in the header `X-State-Process` (RPC-6).

- **[HOOK-1]** The server MUST answer every hook with 200 and a body the tool accepts: for the
  native format, an empty body or a JSON object (below); for `grok` (`cursor`), whose permission
  hooks treat a missing answer as a refusal, an explicit allow (`{"permission": "allow"}`). For
  `antigravity` a server SHOULD answer `PreToolUse` with `{"decision": "allow"}` and MAY answer
  `{}`, which Antigravity reads as an allow (its hook documentation: `decision` "defaults to
  `allow` when omitted", and a failed hook fails open). An unreadable payload MUST get that same
  default answer and append nothing. *(cloud)* Such a payload, and one whose session is
  empty or starts with `/`, speaks for no agent: it binds no agent to the token (AUTH-C4) and gets
  the default answer whatever token sends it.
- **[HOOK-2]** The hook command MUST never block or fail the agent: if the server cannot be
  reached, or refuses the hook itself (an answer that is not 2xx), it prints the default answer. A server
  SHOULD take payloads of 16 MB: they hold a file's old text and its new one.

### 9.2 Native payload

The native format is Claude Code's and Codex's. Fields State reads:

| Field | Meaning |
|---|---|
| `hook_event_name` | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `Stop`, `SubagentStart`, `SubagentStop`, `SessionEnd`, `Notify` |
| `session_id` | The session. A payload with an empty session, or one starting with `/`, is ignored (empty answer) |
| `cwd` | The agent's working directory |
| `agent_id`, `agent_type` | Set inside a subagent: its id and role. Its session becomes `<session_id>/<agent_id>` |
| `tool_name`, `tool_input`, `tool_response`, `tool_use_id` | The tool call (`PreToolUse`, `PostToolUse`) |
| `prompt` | The user's prompt (`UserPromptSubmit`) |
| `transcript_path` | The transcript (`Stop`) |
| `hold_news` | `true`: record, but deliver no news in the answer |

- **[HOOK-3]** Every hook of a session MUST register the agent (`agent_seen`, ID-2, ID-3) if it is
  new or its folder, worktree or branch changed, and make it `active` again if it was not.
  Only `SessionStart` and `UserPromptSubmit` may move a known agent to another worktree.
- **[HOOK-4]** `SessionEnd` MUST mark the agent `ended` (`agent_state`); `Stop` marks it `idle`;
  `SubagentStop`, and a subagent's `PostToolUse` of the tool `SubagentHandback`, mark the
  subagent `ended`. `SubagentStart` SHOULD be answered with the decisions in force and who else is
  at work, briefly: a subagent knows only what its lead told it.
- **[HOOK-5]** Every hook but `SessionEnd` is a sign of life that MAY renew the family's leases
  (LOCK-8).

### 9.3 Answers

A native answer is empty, or
`{"hookSpecificOutput": {"hookEventName": <event>, "additionalContext": <text>}}` to show the
agent news, or, for `PreToolUse`,
`{"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny",
"permissionDecisionReason": <text>}}` to refuse the tool call.

- **[HOOK-6]** `PreToolUse` MUST be refused for a write (any call of an edit tool — `Write`,
  `Edit`, `MultiEdit`, `NotebookEdit`, `apply_patch`, `write_file`, `edit_file`, `create_file` —
  whatever its arguments, or any shell command, also through another MCP server's tool: one whose
  input has a `command`) while the agent, or the top-level session it works
  for, is paused by an operator (`agent_control`). Pausing a subagent pauses it alone.
- **[HOOK-7]** `PreToolUse` MUST be refused for a write to a resource that a claim of another
  family binds (LOCK-6), and the server appends `claim_blocked` for the claim it waits for. The
  writes of a shell command are the files it visibly writes (a redirection, `tee`, `sed -i`, `mv`,
  `cp`, `rm`…), named from the folder it has gone to (`cd db && rm x`; a `cd` in brackets ends with them),
  and the claimed files in a folder it removes or moves (`rm -r db`); what stands in quotes, in a comment
  or in a here-document is text, also a `>`. A file is named by the repository it lies in, also when the
  session began in another worktree of it, or in no repository. A server that keeps several
  workspaces on one machine MUST ask the one that keeps the repository, and MUST NOT tell the session's workspace of it. A server MUST NOT refuse the removal of a whole
  worktree for what is claimed in the project.
- **[HOOK-8]** `PreToolUse` MUST be refused for a shell command or a file path that reaches for
  the operator key (the key file, the cookie, `state open`, starting an operator MCP server, or
  unmasking the variables that mark an agent's shell). What counts is the program a command runs:
  one that only has the words "state" and "open" in its text (a commit message, a search) MUST NOT
  be refused for it.
- **[HOOK-9]** Notifications delivered in an answer MUST be acknowledged by the server
  (`acked`), so each is delivered once.
- **[HOOK-10]** Text an agent wrote (a message, a title, a reason, a goal) MUST NOT be able to
  pass for the server's or an operator's words where another agent is shown it, in a hook answer
  or a text result: it stays on one line, in double quotes it cannot close, with any `[act]`,
  `[check]`, `[fyi]` or `[state]` in it changed (in any case, and with spaces or characters beyond
  ASCII between the brackets), and attributed to its author. Such a word stays as it is only where
  it is a folder's name inside a path (`app/[state]/page.tsx`): a `/` comes before it, with only
  visible ASCII characters in between, and after it comes the end of the text, or one of `/ . - _`
  and then the end or a visible ASCII character. A name an agent chose (a path, an id, a folder, a branch) MAY stand without quotes only
  if it is one word: visible ASCII characters, no space and no double quote. Any other is quoted
  like the rest, and a line of code stands between backticks with none inside. The log keeps what
  was written. (That the text shown is such is proved in Rattle, guarantee 10:
  `verified/guarantees/words`, theorems `quote_to`, `line` and `name`.)
- **[HOOK-11]** Pending notifications are delivered in this order: those with `from` set (an
  operator's words: a message, a decision, and what an operator does to the agent, its task, lock
  or problem; the answer sets them apart from the rest); then by severity; within one
  severity the server's own news, newest first, before messages (`directive`), oldest first. An
  answer carries as many as fit in 10,000 characters; the rest stay pending. A limit on their number
  MUST NOT count the operator's words and those of severity `high`, and MAY leave out messages to
  everyone, which then come before the rest it holds back. Several about files that others
  change too in copies of their own MAY be one line that names the files. What a server holds back
  from the steps because the agent heard of that file lately MUST still come with the next prompt and
  with `state.sync` (without `resources`), which MUST NOT say that nothing is new while news waits.
  It SHOULD NOT hold back in this way that an API which the agent's code uses was changed or removed.

- **[HOOK-12]** `PostToolUseFailure` is how Claude Code reports a call that failed (`error` says
  why). It MUST NOT be recorded as an edit or a read, and its answer names it as `hookEventName`.
- **[HOOK-13]** Sessions in one folder share its uncommitted changes. A server that sees the folder
  SHOULD name the files changed there by other session families and not committed since, and who
  changed them, when a session is about to take or throw away what is in the folder (`git add`,
  `commit`, `stash`, `checkout`, …), and when its tests or build fail; each file once in a while,
  not on every command.

- **[HOOK-18]** Of a prompt a cloud server or an edge MUST NOT append more than its goal, one
  line: the rest of a human's words stays on their machine (a local server MAY keep it, `asked`).

### 9.4 Observing edits

`PostToolUse` of an edit tool tells the server a file changed; the server reads the file from
the agent's worktree, updates its index of the file's export surface, and appends `touched` and,
when the export surface changed, `contract_changed`. This needs the server to see the agent's
file system: a local server does; a cloud server does not, and gets these facts from edges
(section 10). A server without access to agents' files MAY skip this part.

- **[HOOK-20]** A hook may come to a cloud server from a folder that is on no edge. The server knows
  nothing of the folder but its name, and MUST NOT take it for a repository of that name (`app` may be
  a folder of one and the name of another). No claim is checked there, and the answer to
  `SessionStart` MUST say so. Pauses bind as anywhere ([HOOK-6]).

What a shell command or a script changed is found by scanning the worktree, and several sessions
may work in one. `PreToolUse` and `PostToolUse` say when a session's command ran:

- **[HOOK-14]** A change found by scanning belongs to the session whose command ran when the file
  changed, whoever edited the file before. A command that names the file as written comes before
  others that ran then. When commands of several sessions may have done it, the server MUST NOT
  pick one: `contract_changed` has no `agent`, and no `touched` is appended. (Subagents of one
  session: it is that session's.) When no command ran, the change MAY be credited to the session
  at work in that worktree, but not if the file is older than the session. Of many untracked files
  written at once (a build) the server MAY append `touched` for the first hundred only.
- **[HOOK-15]** The `agent` of a `commit` is the session whose command made it, not one that
  pulled, merged or rebased it, or that edited its files. A server MUST NOT append a commit again
  for each worktree it arrives in. A commit whose maker is not known has no `agent`.
- **[HOOK-16]** A file changed and committed before a scan saw it is an edit like any other
  (`touched`, `contract_changed`). A file that a pull, a merge, a rebase or a checkout replaced is
  not: its `touched` has `via` `sync`.
- **[HOOK-17]** When such a move of HEAD changes the API of a file in a way that asks something of
  its users (G-ROUTE-4), the other sessions of that folder that are linked to the file (G-ROUTE-1)
  SHOULD get one notification of kind `replaced`, naming who moved it if known. Nobody else does:
  the change itself was reported where it was made. An edge, whose cloud takes no notifications
  from it, gives this one to its agents itself, with the answer to a hook.
- **[HOOK-19]** A command that tests or builds the code and fails in a worktree with nothing
  uncommitted (untracked files count) says something about the commit HEAD is at. A server that
  sees it SHOULD record it (`runs` of the worktree) and tell each session of another family, with
  the answer to the first shell step or session start where its own HEAD has that commit: the
  command, the commit, who met it and when, the first line of the error, and who said it is on it.
  A session hears of one break once, and that the command passed again once more, only if its own
  run had failed, too. A server MUST NOT tell of a failure when the same command passed at the same
  commit, before or after, nor when the exit status is a signal's, a timeout's or a missing
  program's, nor when the command ran on other code than the commit's: in another folder, or before
  the same command line put files back or moved HEAD. What an edge appends of such a run MUST NOT hold the command's arguments or its error,
  only fingerprints of them. It SHOULD NOT tell of a commit when others met the same failure where
  that commit is not in the history (HOOK-22): then the commit is not what is broken; nor when the agent hears a note
  on that failure with the same step.
- **[HOOK-21]** A server that sees the folder MAY tell an agent whose step brought in others' commits (a
  merge, a pull, a rebase) what of them concerns its own branch: what one side altered and the other
  uses, and a change of dependencies, of the build, of the configuration of tests, of a schema or a migration.
  It holds against the branch what came since a check of it last passed, or else what this step
  brought. When nothing meets it SHOULD say nothing: that a check may be left out is no advice for an agent, and it
  MUST NOT give it for a change that it did not compare whole. When a push to the branch that all land on is
  refused because that had moved, it MAY name the command that lands in one step; before that, once in a session and as an `[fyi]`, at a
  commit on a branch of its own, where others land too. It MUST NOT name that command where it did not see agents move that
  very branch by themselves lately (a merge by a human or on a server is no sign), other than at the agent's own refused push, nor after the server that has the
  branch refused a push to it by a rule. It refuses nothing and
  appends no event for this, and an edge sends nothing of it.
- **[HOOK-22]** What failed for an agent is read from the output of its shell step, whatever the exit
  status: the names of the failed tests and the first error. A server SHOULD keep it (`fails` of the
  worktree) and answer that very step with what others know of it: the text of a live note that
  speaks of the failure, or else who else met it and what became of it for them. An agent gets a note once this
  way, and one note for a failure; not its own, nor one it has just read. A server MUST NOT say that
  others met a failure if theirs may come from the agent's own change: when they work in its folder
  or its family, or their commit has one of its commits or cannot be compared. It SHOULD be silent on what is no news: a
  program or package that is not installed, or a test in a project where many tests fail for many.
  An edge MUST NOT append the name of a test, its file, the error or the command, only fingerprints of them;
  so a note is matched where the command ran.

## 10. Edges

An edge connects to a cloud workspace with a token whose name is the edge's name, and pushes
what happens on its machine.

- `POST /w/<ws>/v1/edge/push` with `{"batches": [{"seq", "actor", "idem"?, "late_ms"?, "bodies": [<body>…],
  "knows"?, "index": […], "git": […]}]}` appends each batch as one step with the idempotency key
  `edge:<edge>:<seq>` and answers `{"need_index": [<worktree>…], "refused": <n>, "seen": [<agent>…]}`.
- `manifest` and `files` keep the cloud's index of the edge's worktrees in step (content hashes,
  then the analysis of missing files).
- **[EDGE-1]** An edge may push only the kinds `agent_seen`, `agent_state`, `intention`,
  `touched`, `contract_changed`, `worktree_state`, `commit`, `acked`, `conflict_checked`,
  `claim_renewed`, `claim_blocked` and `wake` (not in phase `requested`). Every other kind MUST be
  refused (counted in `refused`, not appended).
- **[EDGE-2]** An edge speaks only for its machine: an `agent_seen` MUST have a `cwd` (and
  worktree) under `<edge>:/` and an agent id not reserved and not already living elsewhere; every
  other body MUST be about an agent that lives on the edge (or that the same push introduces) and
  about worktrees under `<edge>:/`; git facts, index entries, `manifest` and `files` MUST be about
  worktrees under `<edge>:/`. A path under `<edge>:/` is on the edge's machine (ID-7), and one
  under `<edge>:` but not `<edge>:/` is not. A `claim_renewed` MUST be for a claim of the agent's
  own family. A git fact's `cwd` MUST be under `<edge>:/` like the worktree it gives.
- **[EDGE-8]** An `agent_seen` MUST have an `agent` of 1 to 64 ASCII letters, digits, `-` and `_` and a
  `kind` as in AUTH-C9, and an `agent_state` a status of section 3.5; else it is refused. A `name`
  that is reserved (ID-6), or is not made of parts joined by ` · ` that are each one word or stand in
  double quotes (HOOK-10), MUST NOT be shown: the server puts one made of the kind and the folder in
  its place. Whose words a note is follows from the step's actor, not from `from`.
- **[EDGE-3]** A batch's `actor` is kept only if it is `git` or an agent the edge speaks for; else
  the step's actor is `<edge> (edge)`.
- **[EDGE-4]** A push whose `batches` is a list MUST NOT be refused as a whole: a body the server
  cannot read (a kind newer than the server) counts in `refused` and the rest of its batch is
  appended. When the server could not finish (storage, another server took over) it MUST answer 503
  (`unavailable`); the edge MUST then keep the batches and send them again with the same `seq`. A
  batch the server fails on by a fault of its own, whenever it is sent, MUST NOT hold up the rest: its
  bodies count in `refused`.
- **[EDGE-7]** A batch may carry `late_ms`, how long it waited at the edge. If that is more than 5
  seconds, the step's `ts` is that much before the server's time, but not before the last event's.
- **[EDGE-10]** A server restored from a backup goes on with a shorter log and gives the same `seq`, and
  the ids made of them, to other events. A batch may carry `knows: {"seq", "ts"}`, the last event of the
  server's log the edge had when it made the batch. If the log ends before that `seq`, or has an event
  of another `ts` there, the server MUST answer 409 (`conflict`) and append nothing of the push. The
  edge then takes a snapshot, introduces those of its sessions that are not in it, and sends the
  batches again without the bodies that name an id (`acked`, `claim_renewed`, `claim_blocked`,
  `conflict_checked`).
- **[EDGE-5]** `POST /w/<ws>/v1/edge/continue` with `{"token": <the machine's token before>}`, sent
  with its new token, gives a machine that joined again its name back and answers `{"name"}`: the
  new token takes the old one's name, and the old one stops working. The server MUST refuse it (400)
  unless the new token was made for the same name (it is `<name>-<n>`; the old one is `<name>`, or
  `<name>-<m>` where `<name>` is another token's) and the same person.
- **[EDGE-6]** A `worktree_state` with `wt.gone` says that a worktree was removed: the server MUST
  drop its row and its entries of the index, and MUST NOT ask for its index in `need_index`. A worktree
  reported later under the same path is a new one.
- **[EDGE-9]** A project's identifier changes when its repository gets its first commit or a remote. A
  `worktree_state` with `wt.was` says so: the project known as `wt.was` is `wt.repo` from then on. The
  server MUST carry over what it holds under the old identifier (agents' and worktrees' `repo`, and every
  resource `file:<was>/…`: claims, tasks, decisions, memories, touches), so that a lock taken before binds
  after, and it keeps what it already had under the new one: of two claims that exclude each other the older
  one there stays. `was` naming a project nobody works in changes nothing, and the server MUST pass over one in which
  nobody of that machine works. The row in the state has no `was`.

## 11. Guarantees

These rules are proved in [Rattle](https://github.com/anthropics/rattle) on State's own source,
or tested on it against an exact statement, as described in
[`../verified/GUARANTEES.md`](../verified/GUARANTEES.md) (the full statements and their status)
and [`../docs/guarantees.md`](../docs/guarantees.md). In this specification they are requirements
on every conforming server; the conformance suite checks each as observable behavior.

### 11.1 Guarantee 0: lock overlap

- **[G-OVERLAP-1]** The server's overlap relation on patterns MUST be exactly RES-2: two claims
  conflict (LOCK-1, all other conditions met) if and only if some resource is covered by both
  patterns, and the relation is symmetric. No conflict is missed, and none is invented.
  (Proved: `verified/locks`, `patterns_overlap ⟺ ∃r. claim_covers(a,r) ∧ claim_covers(b,r)`.)

### 11.2 Guarantee 1: access isolation *(cloud)*

The decision `access::decide(role, token, method, kind_reserved, agent_reserved, edge, bound_to,
mine, target_owners, admin_token)` has nine proved theorems. Each is a requirement:

- **[G-ACCESS-1]** An agent token calling a method of the operator list (AUTH-C2) is refused.
- **[G-ACCESS-2]** An agent token is never allowed to act as an operator.
- **[G-ACCESS-3]** Only an agent token acts as an agent.
- **[G-ACCESS-4]** An allowed agent call never has a reserved kind or speaks as a reserved agent.
- **[G-ACCESS-5]** An allowed agent call speaks for an agent of the token's own machine, or for an
  agent on no machine that is bound to this token or to none (which then binds to it).
- **[G-ACCESS-6]** An operator's pause or wake is allowed only if no target belongs to another
  person (or to a person, when the token has none).
- **[G-ACCESS-7]** A non-admin's `token.create` with role `admin` is refused.
- **[G-ACCESS-8]** Only roles `operator` and `admin` act as operators.
- **[G-ACCESS-9]** A token whose role is none of `agent`, `operator`, `admin` is refused, and only
  such a token is refused for that reason.

### 11.3 Guarantee 2: the lock table

- **[G-TABLE-1]** At every moment, no two live claims (expiry after now) in a workspace's table
  conflict: no two claims of different session families on overlapping patterns, one of them
  exclusive, where the lock binds (RES-4). This MUST hold under any interleaving of concurrent
  `claim.acquire`, `claim.release`, renewals and expiries. (Proved over a model of the table:
  `verified/guarantees/locktable`, theorems `admitted_keeps`, `later_keeps`, `removal_keeps`,
  `renewal_keeps`, `renews`; the model is tested against State's table on 4,000 random steps.)
- **[G-TABLE-2]** A lease that ran out MUST NOT be renewed (LOCK-8).
- **[G-TABLE-3]** No caller but an operator can make a claim that skips the check (LOCK-3).

### 11.4 Guarantee 3: who hears of a change

When `contract_changed` for resource `res` by `author` is appended, the server notifies agents
(`notified`, kind `contract_changed`, `refs[0] = res`).

A **change** is what one author changed in one copy (worktree) of the file, over all its edits that
are at most two hours apart: the difference between the file's API before the first of them and
after the last. An edit made after another branch was checked out there begins a new change. What
others changed in that copy (in the same folder, by a pull, by a merge being settled) is not part of
it. A server keeps every change of the last two hours, not only the latest per file.

A test file (`test_x.py`, `x_test.go`, `x.test.ts`, `x.spec.ts`) has no API to change.

**News** of a change, for one agent, is the part of it that the agent's own copy of `res` does not
have, in that version or a later one, and that still stands in the changed copy. Lines the agent was
already told of as another author's change (the same work, squashed or copied to another branch) are
no news, unless they are now in the agent's own copy and were not then. An export that the change
brought or changed and then changed again or took out counts as changed or removed for an agent
whose copy has that version in between, or that has seen the news of it and works in the changed
copy or in one without that export: its code may use it. A change that was stashed still stands.

- **[G-ROUTE-1]** When `contract_changed` is appended, the server MUST notify an agent exactly when
  all of these hold: it is not the author, nor a member of its session family unless the two work
  in different worktrees (a subagent with a worktree of its own); it is a live session (not
  `ended`) or an operator identity; there is news of the change for it that asks something of it
  (G-ROUTE-4); and it is linked to
  the change: it reads or edits (within two hours), holds a live claim on, or plans to change (an
  intention, or a task it has claimed whose resources name the file, while its session is `active`
  or waits, idle, for a subagent that is) `res` or a resource that depends directly on `res`
  (through the code index as G-ROUTE-9 and G-ROUTE-10 say, a declared `depends_on`/`uses` edge, or
  an API `res` serves); an edit of
  `res` in the very worktree where it changed is not a link, nor is having read it there since, nor
  having only read `res` in another worktree: what was read still holds there, and G-ROUTE-3 tells the
  agent once a file of its own uses what changed.
  News the agent has not seen yet is replaced by the news as it is now, whole, so nothing in it is
  lost to a later edit. (The decisions `routing::offered_for_the_file` and `routing::tells` are
  proved in `verified/guarantees/routing`; the routing is tested against this statement in
  `src/routing_test.rs`.)
- **[G-ROUTE-2]** An agent is told of each changed export at most once per version of it: a
  follow-up that asks nothing of it is not told again, and one that does names only the exports
  that changed since.
- **[G-ROUTE-3]** An agent that links itself to `res` or a direct dependent later (reads, edits, an
  intention or a claimed task that names the file),
  within two hours of a change, MUST then be told of every change there is news of that asks
  something of it, once. So MUST one whose edit begins to use what changed. An export added elsewhere
  that the edited file uses already is told as `info`: its later versions are news then.
- **[G-ROUTE-4]** A change **asks nothing** when code that worked with the old API works with the
  new one as it is: exports, routes and members were only added, a type gained only optional
  fields, a function takes all it took (its new parameters are optional or have a default, one that was
  there is of a wider type) and gives all it gave, or, in Rust,
  a type is written with or without the path of its module (`serde_json::Value`, `Value`). So does one
  that leaves what it takes away where its users find it: another file of a Go package declares it,
  another file serves the route at the same path, or another file has the place of the old one
  (`user/index.ts` for `user.ts`); when the old one goes first, news of it that still waits is withdrawn
  and the problem it opened is resolved once the other is there. Another variant of an enum asks
  something only of a file that names all the variants there were. A
  member that whoever builds or implements a type must now give (a field of a struct whose fields
  are all public, a field of a record without a default, a function of a trait or an abstract
  method without a body, an argument of a constructor) asks something, and so does everything
  the server cannot tell apart. A change asks nothing **of an agent** when none of the
  dependent files that link it to `res` uses anything of what it asks something about, as far as
  the names in their text and the routes they call show, and `res` itself does not link it; where the
  server does not know them, it asks. The name of an export (not of a member) in a file that says
  which names it imports is a use of that export only when the file imports it from `res`, or from a
  file that hands it on. A change that asks nothing of an agent MUST NOT be
  told to it (but for G-ROUTE-3) and MUST NOT open a `dependency` conflict; news of an earlier part of
  it that still waits and asks nothing any more is withdrawn. It stays in the log.
- **[G-ROUTE-5]** News names as removed or changed only what the author removed or changed, never
  what the recipient's copy has and the author's does not. News of a change in another worktree
  MUST NOT ask the recipient to match it now: it says that the change is not in its copy, and where it
  is; when it is committed or pushed before the news is delivered, the news says so. News of
  many changed exports MAY show some of them, those that ask something of the recipient's file first,
  and MUST then say how many more there are.
- **[G-ROUTE-6]** When a change, or an export in it, is taken back (edited back by anyone in that
  copy, or undone through git on the branch it was made on), an agent that has not seen the news of
  it MUST NOT get it any more, an agent that has is told (kind `contract_undone`, or
  `contract_changed` when what it had heard of or has in its copy is gone, which may ask something
  of its code), and the `dependency` conflict it opened is resolved, unless that does and somebody
  has edited the dependent file since. News an agent has not seen is also withdrawn when its own
  copy gets the change.
- **[G-ROUTE-7]** A file that does not parse as a whole (half-written, or with conflict markers in
  it) has removed none of its exports, also when the server starts and finds it so; a change that is
  not committed when the server starts is no new one.
- **[G-ROUTE-8]** The machine that holds the dependent file of an open `dependency` conflict MUST
  check it after every edit of that file, and of the changed file, in that copy
  (`conflict_checked`), against the API as it is then, whoever changed it last, and an `ok` MUST
  resolve the conflict. It is `ok` when the file gives what the change asks (names the new field,
  calls the function with the arguments it takes) and no longer uses what is gone, when it uses
  nothing of what changed, when it no longer depends on the changed file, and, where the text cannot
  show it, when its copy came to have the change. News that the file does not match, which the agent
  has not seen when the conflict is resolved or a later check no longer says so, MUST be withdrawn.
- **[G-ROUTE-9]** A file that takes a name from a file that re-exports it (`export … from`, an
  imported name exported again, a name a Python module imported, `pub use`) depends directly
  on the file that defines the name, however many re-exporting files are in between. It MUST NOT
  be linked through them to a file that defines none of the names it takes. An import counts from
  when the file it names is there, also when it was written first, and leads to the file it names in
  that worktree now, also when that is another one than before or than on another branch. A Go file depends directly on the
  files of a package it imports, and of its own, that declare a name it takes or a type such a name
  leads to (a parameter, a result, a field), and on no other file of the package.
- **[G-ROUTE-10]** Lines of the export surface about an HTTP route are news for the files of the
  same repository that call that route, the other lines for the files that import `res` (but for a type
  that a route speaks, G-ROUTE-13): a change MUST link only the
  dependents its removed and added lines are about. A file that calls a route the change removed
  is linked although nobody serves the route any more. When other methods of the path are served still, a
  change of one is news only for the files that call the path with that method, or with one that their
  code does not say. The route of a router that another file mounts
  is called by its whole path: a caller of `/api/users/list` depends on the file that serves
  `/list` and, for that line, on the one that mounts it at `/api/users`
  (`route MOUNT /api/users/** = <name> from <file>`), and on no other router. Another router in its
  place is a break for the callers of what that one does not serve, and only for them; a line about
  something mounted that serves no route (a middleware) MUST NOT be told. When only what a route answers changed, as
  far as the code of its handler shows it, the callers of the route MUST be told, nobody else is,
  and it MUST NOT be sent as `high` nor open a `dependency` conflict.
- **[G-ROUTE-11]** A file that takes a name from a file in between whose declaration names a type
  of `res` (`current(): User`, with `User` imported from `res`) has that type without importing
  `res`. An agent on it is told of a change of the type only when the text of the file shows that
  it breaks: it reaches for a member that is gone or changed (`current().name`), or it writes the
  type out for a function in between that takes one, naming every other required field, and one more
  is required now. Of anything else in the change it MUST NOT be told, nor of any of it by a server
  that does not know which names the text has (the text is on another machine), and the news MUST NOT open a
  `dependency` conflict.
- **[G-ROUTE-12]** A change adds up. When nobody else changed the file in between, a server MUST
  call removed exactly the lines of the export surface that the file had before the author's first
  edit and does not have after the last, and added exactly those it has after the last and did not have before
  the first: a line that was never there, or that is there again, is not removed. When others did,
  it MUST NOT call removed a line that the file has after the last edit, nor added one that it does not
  have, nor either one that no edit of this author took out or put in. News of an export MUST NOT call
  removed what the changed copy has, as far as the server knows it, nor added what it does not have or
  what the recipient's copy has already. (Proved in Rattle, guarantee 11: `verified/guarantees/changes`,
  theorems `adds_up`, `never_there`, `nothing_false` and `whose_it_is` for the record, `so_today` and
  `of_your_copy` for the news.)
- **[G-ROUTE-13]** A type of `res` is part of a route that `res` serves when the route's handler names
  it for what it takes from a request (`const l: LoginRequest = req.body`, a parameter that the
  framework fills from the body, the parameter of a function of `res` that is handed the body) or for
  what it sends back (its declared result, or that of a function whose result it sends); also when the
  handler is in another file, which imports the type from `res` or from a file that hands it on. A file
  that calls the route and does not import `res` MUST be told of a change of such a type when its text shows
  that it breaks: it names every other required field of a type the route takes and one more is
  required now, or a field of it that is gone or changed; or it reaches for such a field of a type the
  route sends back (`session.token`). It MUST NOT be told of any other change of a type: of a field
  that may be left out, of a type of another route, of one the handler uses for itself, or when the
  server cannot tie the type to the route or does not know the names of the caller's text. A
  server MAY leave out a field that a type written as a class gains. News of a type that the handler's file
  imports MUST NOT open a `dependency` conflict.
- No other indirect dependent counts: an agent on a file that imports a file that imports `res`
  is not told, unless that middle file's own export surface changes.

### 11.5 Guarantee 4: deterministic replay

- **[G-REPLAY-1]** Restarting a server MUST give back the state it had: the log read back is the
  same events, and folding it (from nothing, or from a snapshot plus the events after it) gives
  the same state as before the restart, for every field a client can read (`log.snapshot`).
  (Tested in `src/replay_test.rs`: five ways of rebuilding, a log recorded by an earlier build,
  and a check of `apply`'s source; not proved.)
- **[G-REPLAY-2]** An event the server cannot decode on start MUST be counted and reported
  (`skipped_events` in the health check), never silently dropped, and at every later start too, for
  as long as the state lacks it.

## 12. Security considerations

- The local profile trusts every process of the machine's user to say which agent it is; it
  guards only the operator's powers, with a key agents are not given and a hook that refuses
  commands reaching for it. An agent that runs arbitrary code as the same user can read the key
  file; the protocol does not defend against that.
- In the cloud profile reads are workspace-wide: any token of a workspace can read its whole log
  and state. Isolation is between workspaces and over who may act as whom.
- Tokens are compared by hash; they travel only in the `Authorization` header or HttpOnly
  cookies, never in URLs (a dashboard link carries one in the URL fragment, which browsers do not
  send).
