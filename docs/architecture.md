# Architecture

## Principles

1. **One log, one history.** Everything authoritative (agents, intents, resource touches, contract
   changes, claims, tasks, decisions, notes, dependency edges, commits, conflicts,
   notifications) is an `Event` in the append-only log `state.db`. The current `State` is a pure
   fold over events (`State::apply`). This gives versions (`seq`), `changes since vN`, snapshots,
   and crash recovery.
2. **Fast path without an LLM.** Event intake, claims, conflict detection, notification routing,
   and knowledge invalidation are deterministic and complete in microseconds.
3. **Slow path is asynchronous and rare.** Semantic extraction of decisions and knowledge runs on
   a bounded queue, once per agent turn, with a rate limit. An LLM is never called per event.
4. **Raw data is separate from signal.** Raw tool calls are written to `traces.db` as a separate
   stream. When the queue overflows, telemetry is dropped, not coordination.
5. **Give the agent changes, not history.** The agent gets a few lines about what concerns it
   specifically, not an event feed.

## Data flow

```
hook payload ──► hooks.rs ──► TraceRow ──► bounded queue ──► trace-writer ──► traces.db
                    │
                    ├─► observe_write / observe_read (git.rs + index.rs)
                    │        significant change? ──► Body::Touched / Body::ContractChanged
                    ▼
               Engine::commit (one SQLite transaction, under one writer lock)
                    │  append → State::apply → reactor::react → derived events → append …
                    ▼
               broadcast (SSE) ─► dashboard
                    ▼
               hook response: additionalContext with this agent's notifications
```

Compaction by level (raw → normalized → significant → knowledge → state):

| Level | Mechanism |
|---|---|
| raw → trace | payload truncation (file contents are not stored), merging identical consecutive calls within 30 s into one row with a counter, retention of 200k rows |
| trace → significant event | a file read is one event per (agent, file) per 30 min; a write is one per 10 min if the contract did not change and there is no open conflict; search and shell without writes produce no events |
| event → knowledge | contract changes, decisions, notes; note dedup (fingerprint + Dice ≥ 0.85 when the "significant" tokens, including digits, match) |
| knowledge → state | in-memory `State`; notifications with a collapse key (a new one replaces an unread one with the same key) |

## Modules

| File | Responsibility |
|---|---|
| `model.rs` | event schema (every event has a version `v`), entities, `State::apply` |
| `store.rs` | `state.db` (events, snapshots), `traces.db`; recovery: snapshot + replay, loud failure on unreadable events |
| `engine.rs` | the single writer: `commit`, `commit_if` (check-and-append under one lock, which makes claims and task grabs atomic), metrics, trace-writer, ticks (claim expiry, idle/ended) |
| `reactor.rs` | deterministic reactions (see below) |
| `index.rs` | code index: content hash, **contract** (export surface + HTTP routes), imports, API calls; `dependents` / `dependencies` |
| `git.rs` | worktrees, branches, commits, dirty files; `observe_write` with a base from persistent state, or from `HEAD` on first encounter |
| `memory.rs` | notes in the style of the Diane core: fingerprints, dedup, BM25, priorities (importance, confirmations, freshness, status) |
| `hooks.rs` | Claude Code / Codex hook adapter (one JSON protocol), briefing at session start, notification delivery |
| `rpc.rs` | internal API shared by HTTP, MCP, and CLI |
| `mcp.rs` | MCP stdio server: a thin proxy to RPC that attaches fresh notifications to every response |
| `semantic.rs` | slow path: `Decision:` / `Learned:` markers always; optionally `STATE_LLM=claude`, one Haiku call via `claude -p` per turn, with secret redaction |
| `view.rs`, `web/index.html` | dashboard snapshot, graph, metrics; a no-build SPA embedded in the binary |

## Reactor: fast path rules

| Trigger | Reaction |
|---|---|
| write to a file that another agent edited recently | `overlap` conflict, notify both |
| write to a resource under another agent's exclusive claim | `claim_violation` conflict, notify both; PreToolUse warns in advance (`STATE_STRICT=1` denies) |
| write to a file that another agent read | notification "changed since you read it" |
| file contract change | notify agents that edit/reserve/plan/read **dependent** resources (imports, calls to served routes, declared edges); the diff is computed against the recipient's version; `dependency` conflict if the recipient builds on it; notes anchored to the old contract → `stale` |
| agent started working on a file whose dependency **already** changed in another worktree | the same notification and conflict: event order does not matter |
| agent fixed the dependent file after the notification was delivered | the `dependency` conflict closes automatically |
| decision with the same `topic` but a different `choice` | `contradiction` conflict |
| decision `supersedes` / withdrawn | the old one → superseded; notes `derived_from` it → `invalid` |
| task completed / cancelled | dependents are unblocked / `broken_dependency` conflict |
| session ended | its claims are released |
| human directive | notification to all agents or to one |

## When a dependency problem counts as resolved

Editing the dependent file proves nothing by itself. So the machine that holds the file (the local
daemon or an edge) checks the text against the contract change after every edit:

- new required fields that the type gained (`LoginRequest` + `tenantId: string`) must
  appear in the file; optional ones (`sso?: string`) are not required;
- removed fields, removed exports, and vanished routes must no longer appear;
- names are compared as whole words, route paths as written.

The verdict is written to the log as a `conflict_checked` event (`ok` / `missing` / `unknown` with
an explanation), so the reactor stays a pure function and replay is deterministic. The reactor
closes the problem only on `ok` and records what exactly was checked ("now uses `tenantId`"). On
`missing`, the agent is told what is absent; on `unknown` (a change with no fields or exports that
can be searched for), the agent is asked to close the problem itself via `state_resolve` once the
file works with the new version. An edge can send a verdict only for a problem whose dependent
agent works on that machine.

## Human and supervisor

- **Attention queue (`attention`)** is built from state on every request: open problems, unread
  messages older than 3 minutes, quiet agents with locks, tasks, or uncommitted work, notes
  marked "needs check", blocked tasks, frequent tool errors. Each item contains
  `actions: [{label, method, params}]`. The dashboard renders buttons from them, and the
  supervisor calls them directly.
- **Causality.** Every event has a `cause`: reactor reactions point to the source event, an API
  change points to the edit it follows from. The feed shows stories, not rows.
- **Pause and freeze** are `AgentControl` events and locks from `human` / `supervisor`. They are
  enforced in PreToolUse (deny), not just announced.
- **Identity.** `state mcp operator` acts as `human`, `state mcp supervisor` acts as
  `supervisor`. Neither can be mistaken for a working agent; reads (`overview`, `report`,
  `attention`) deliver nothing and mark nothing as read.
- **Long-poll `state.wait`** holds a request until new events appear (up to 55 s) and responds
  with the changes and the size of the attention queue.

## Rationale and alternatives

**Rust.** A hook runs on every tool call an agent makes, so process startup and latency matter.
A native binary responds in milliseconds, Node in tens of milliseconds. The daemon keeps state in
memory without GC pauses and uses a few megabytes. For an MVP, Rust is not overkill: thanks to the
event model and the single writer, there turned out to be little code (~5k lines including the
UI). Go would give similar speed but types the event schema more weakly. TypeScript is better for
the UI but loses on the hot path.

**SQLite + in-memory State instead of a "real" event store.** WAL with `synchronous=NORMAL`
survives a process crash. On power loss the last transaction may be lost, which is acceptable for
a coordination layer. Reads come from memory. Later the `Log` interface can be replaced with a
distributed log (Postgres, FoundationDB, NATS JetStream) without changing the reactor, because the
reactor is a pure function `(State, Index, Event) → [Body]`.

**Derived events live in the log.** Notifications and conflicts are events too, so replay is
deterministic, and the reactor does not run during replay. Cost: the log is a bit larger. Gain: a
complete history of "why agent X learned Y".

**The code index is a derived cache outside the log.** It can be rebuilt from git, so it does not
bloat the log. The base contract version used for comparison is stored in `State.files`
(persistently); otherwise a daemon restart or a race between a hook and the scanner would lose
changes (found by the advisor in review).

**"Contract" instead of "any edit".** Dependent agents care not about every change to `auth.ts`,
but about a change to its export surface or routes. Regexes cover TS/JS (exports, interfaces,
Express/Hono/Next routes, `fetch`/`axios`), Python (def/class, FastAPI/Flask, `requests`/`httpx`),
Rust, and Go (public signatures). The next step is tree-sitter. LSP is overkill for this.

**Scanner on filesystem events.** `notify` (FSEvents on macOS, inotify on Linux) watches every
worktree and its git directory. An event marks the worktree "dirty", and it is rescanned after
80 ms. A safety pass runs every 10 s, so a missed event costs latency, not correctness.

**git CLI instead of libgit2.** Git is present everywhere agents run, the semantics match what
agents see, and no C build is needed. The cost is about 5–10 ms per process; the scanner runs in
the background.

**LLM via `claude -p`, not via an API key in the daemon.** The daemon needs no TLS stack and no key
storage: it uses the already authorized CLI. Off by default (privacy by default). The transcript
is truncated and passes through secret redaction, and the text itself is stored nowhere.

**Agent identity** is a hash of the full `session_id` (Codex ids start with a timestamp, so the
first characters coincide). The MCP server does not know the session and is identified by
(kind, worktree).

## Difference from Alike

Alike (alike.dev) builds "multiplayer for agents" on the same stigmergy idea: a shared world in
which agents leave traces. It is currently closed early access. This prototype differs: it is
local-first (one binary, no cloud), its fast path is deterministic and works at the level of code
contracts (who depends on what, including across worktrees), and raw telemetry is separate from
the authoritative log.

## Resources beyond code

A resource is just an identifier string with a prefix: `file:repo/path`, `api:/path`, `doc:…`,
`db:table`, `instrument:AAPL`, `experiment:run-42`. Claims, edges, tasks, decisions, and notes
work with any resources. Only the `index.rs` index is code-specific; it derives edges and
contracts automatically. Other domains need their own "indexer" behind the same
`dependents` / `dependencies` / `contract` interface.
