# State protocol

The State protocol is how AI coding agents from different vendors, the people who run them, and
the servers that coordinate them share one picture of the work: who is doing what, which
resources are held, which tasks are taken, what was decided, and whose work a change affects.
This folder is its specification. State, in this repository, is one implementation of it; the
[conformance suite](../conformance/) checks any server against it over HTTP.

| Document | What it says |
|---|---|
| [`protocol.md`](protocol.md) | The protocol: conformance terms, the event log, identity, resources and locks, HTTP transport, access control, hooks, MCP, edges, and the guarantees, as numbered requirements |
| [`methods.md`](methods.md) | Every RPC method: parameters, result, errors, what it reads and which events it appends |
| [`events.md`](events.md) | Every event kind: its fields and what folding it into the state does |
| [`schemas/`](schemas/) | JSON Schemas (draft 2020-12): the event envelope and every body, and each method's params and result |
| [`OPEN_QUESTIONS.md`](OPEN_QUESTIONS.md) | The two questions left: workspace-wide reads (decided) and task ownership (in progress) |

## Version

This is **State protocol 0.1** (draft, 2026-12-20). It was derived from State's source at commit
`3b16a80` (`src/api.rs`, `src/rpc.rs`, `src/model.rs`, `src/cloud.rs`, `src/access.rs`,
`src/localauth.rs`, `src/locktable.rs`, `src/routing.rs`, `src/hooks.rs`, `src/mcp.rs`,
`src/edge.rs`, `src/engine.rs`, `src/reactor.rs`) and from the proofs and tests described in
[`../verified/GUARANTEES.md`](../verified/GUARANTEES.md) and
[`../docs/guarantees.md`](../docs/guarantees.md). State was then changed where it and a sensible
protocol differed, so that it meets every requirement here; what is left is in
[`OPEN_QUESTIONS.md`](OPEN_QUESTIONS.md). Names and shapes kept for compatibility are marked
*deprecated* and go in 0.2.

Versioning rules:

- The protocol version is `MAJOR.MINOR`. While `MAJOR` is 0, a minor version may change anything;
  from 1.0 on, a minor version only adds (new methods, new optional parameters, new optional
  fields, new event kinds that older readers may skip) and a major version may remove or change.
- The event schema has its own integer version, carried in every event as `v`. Protocol 0.1 uses
  event schema version **1**.
- A server announces its protocol version as `protocol` in its health answer (HTTP-9). The
  conformance suite checks that it is the version the suite was asked to check.

## Scope of 0.1

In scope, and normative:

- The event envelope, the 31 event kinds, ids, and the fold of events into the state.
- Identity: agent kinds, agent ids, sessions, session families, working directories, worktrees
  and edge prefixes (`<edge>:/path`).
- Resources, patterns, serial resources, claims (locks), leases and freezes.
- The HTTP transport of the local profile (`/v1/rpc`, `/v1/hook/<kind>`, `/v1/health`,
  `/v1/session`, `/v1/stream`) and of the cloud profile (`/w/<ws>/…`, tokens, roles).
- Access control: the operator key, token roles, reserved identities.
- The RPC methods that change or read coordination state: identity, intentions, claims, tasks,
  decisions, memory, declared dependencies, notifications, notes, conflicts, interventions, the
  log (`log.after`, `log.snapshot`, `state.wait`) and sync.
- The hook protocol for the native (Claude Code, Codex) payload format.
- The remote MCP endpoint's JSON-RPC envelope and the mapping from MCP tools to RPC methods.
- The edge push protocol's accepted event kinds and its rule that an edge speaks only for its
  own machine.
- The five guarantees proved or tested on State: lock overlap, access isolation, the lock table
  invariant, who hears of a change, and deterministic replay.

Described but not normative in 0.1 (an implementation may answer differently and still conform):

- The content of human-readable text: notification texts, `state.overview`, `state.report`,
  `digest`, `attention`, `events.search`, `branch.report`, `task.text`, the briefings that hooks
  return. Their method names, parameters and result shapes are specified; their wording is not.
- Views built for State's own dashboard: `state.snapshot`'s view, `state.graph`, `view.agent`,
  `view.file`, `metrics`, `traces`, `debug.hooks`, `state.value`, `feed.take`.
- Which conflicts the reactor opens and which notifications it sends, beyond the ones the
  guarantees and the method contracts require (contract changes, lock releases, notes, pauses).
- How the code index finds exports, imports and HTTP routes (which languages, which syntax).

Out of scope for 0.1:

- The dashboard and its pages, sign-in with Google, the device-code flow, workspace sign-up and
  billing (`/v1/auth/*`, `/v1/me*`, `/v1/device/*`, `/v1/workspaces`).
- Waking agents (`agent.wake` starts local processes; only its access rule is specified).
- Storage formats (SQLite, Postgres, snapshot files) and edge replication internals beyond the
  push request.
- The Antigravity and Grok Build hook dialects, which State translates into the native format.
- Semantic analysis of transcripts at the end of a turn.
