# Milestones and known limitations

## Done (M0–M3, prototype)

- **M0 Core:** event log, `State`, snapshots, replay, single writer, `commit_if` for atomicity.
- **M1 Observation:** Claude Code / Codex hooks, traces stored separately, git scanner, code index (contracts, imports, HTTP).
- **M2 Coordination:** claims, tasks, decisions, memory, reactor, notifications, session briefing, MCP.
- **M3 Visibility:** dashboard (overview, activity, tasks and claims, git, knowledge, graph, conflicts, metrics), benchmark, e2e tests, deterministic and live demo.
- **M4 Teams:** a cloud server with workspaces, edges on each machine with a durable outbox, Postgres storage, tokens with roles, Google sign-in ([Connect machines](connect.md), [Self-hosting](self-host.md)).
- **M5 Trust:** secrets redacted before anything is stored, an operator key on the local daemon, locks only where git cannot merge, `state value` (what State caught and what it cost), and field tests against a team without State ([Field test](scale.md)).

## Scale: what the load test showed

`state bench scale <files> <worktrees> <agents> <ops>` — one repository, many worktrees, agents
read and edit random files, 10% of edits change the API. Measured on 12.12.2026, 3000 files,
30 worktrees, 100 agents, 6000 operations:

| | before | after |
|---|---|---|
| read hook, p50 / p99 | 96 µs / 293 µs | 90 µs / 348 µs |
| edit that changes the API, p50 / p99 | 2.6 ms → 262 µs | 267 µs / 1.3 ms |
| dashboard snapshot | 7 s → 234 ms, 4.3 MB | 38 ms, 592 KB |
| daemon memory | 300 MB | 175 MB |
| parsed file versions in memory | 90 000 | 3 000 |
| conflicts "one file on several branches" | pairwise, 1368 | one per file |
| branch scanner | polling every 2 s | filesystem events + a safety pass every 10 s |
| decision broadcast | to all active agents | only to agents whose work touches the decision's scope |
| hook startup | 5.1 ms (heavy binary) | 2.9 ms (`state-hook`, 375 KB, no frameworks) |

What was done: reverse dependency indexes, interning of parses by git blob,
parallel parsing, a cache of the finished snapshot keyed by log version, ranking and trimming of the
dependency map to the most important parts, a scanner built on `notify` (FSEvents / inotify), a separate binary for the hook.

## Next

0. **Incremental dashboard:** SSE with deltas instead of a repeated snapshot.

1. **Codex hooks without a manual step.** Currently Codex requires a one-time approval of the new hooks in the TUI (`/hooks`).
   `state install` should print this instruction. An alternative is to read Codex sessions
   (`~/.codex/sessions/*.jsonl`) as a source of traces.
2. **The tree-sitter index, further:** router mounting (`app.use('/api/auth', router)`), axios
   `baseURL`, Go package imports, `tsconfig` `extends` that names an npm package. (Contracts,
   imports and routes already come from tree-sitter for TypeScript/JavaScript, Python, Rust and
   Go; TypeScript `paths`, `baseUrl` and npm or pnpm workspace packages resolve.)
3. **An inverted index for memory** (BM25 currently computes df on every query: 1.3 ms for 400 notes)
   and embeddings from Diane (granite-97m) for semantic search.
4. **A memory curator (slow path)** modeled on Diane: merging similar notes with fact checking,
   confirming stale notes, distilling decisions from logs.
5. **Semantic conflicts:** an LLM compares a new decision only with decisions in the same scope.
   A stub already exists (`contradicts` in `semantic.rs`).
6. **Deletions and renames, HEAD moves** (merge/rebase/checkout) as contract changes.
   Deletion is currently accounted for, but rename is not.
7. **Pull requests:** what is open on GitHub, its checks, and merges as events, so news follows
   a change from branch to `main`.
8. **Gemini CLI hooks**, so pause and freeze are enforced there too.
9. **Volume:** retention and compression (zstd) for `traces.db`, splitting the log into epochs,
   incremental snapshots.

## Known limitations of the prototype

- A notification is considered delivered as soon as it is embedded in a hook response. There is no separate
  confirmed delivery (the agent actually read it). The MCP path confirms with an explicit `state_sync`.
- An agent without hooks (Codex before approval) does not send `SessionEnd`, so its claims live until the TTL
  (1 h by default), and the agent itself becomes idle after 15 min and ended after 3 h.
- Reads through the shell are recognized heuristically (`cat`/`sed`/`head`/`rg`/`grep`, including inside `bash -lc`).
- The daemon's response to a hook is limited to 1.5 s. If the daemon is unavailable, the hook silently does nothing. This is
  intentional, so that the agent never breaks because of the coordination layer.
- `memory.remember` looks for duplicates linearly (≈0.2 ms for 400 notes).
