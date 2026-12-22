# State protocol conformance suite

Checks a server against [State protocol 0.1](../spec/) from the outside: every check is HTTP
requests and their answers, with no access to the server's code, files or database. It reports
PASS, FAIL, SKIP or NOT COVERED for each requirement id of the spec (`LOG-1`, `LOCK-2`,
`G-TABLE-1`, …) and exits 1 when any requirement fails.

```bash
# a local server (the operator key unlocks the operator checks)
python3 conformance/run.py --url http://127.0.0.1:7777 --operator-key-file ~/.state/operator.token

# a cloud workspace (an admin token; a token of another workspace for AUTH-C1)
python3 conformance/run.py --url https://state.example.com/w/team --token-file admin.token --other-token st_...
```

It needs Python 3.8 or later and nothing else: no packages, so it runs anywhere a server might be
tested, including CI images without network access to a package index. The JSON Schema validation
it needs is a small subset of draft 2020-12, implemented in
[`stateconf/schema.py`](stateconf/schema.py). The routing checks (guarantee 3) run `git` to build
a repository with worktrees; they skip when `git` is missing.

## Options

| Option | |
|---|---|
| `--url` | The server: `http://host:port` (local profile) or `https://host/w/<workspace>` (cloud profile) |
| `--profile local\|cloud` | Default: cloud when the URL has `/w/<workspace>` |
| `--operator-key`, `--operator-key-file` | Local: the operator key. Without it the operator checks skip |
| `--token`, `--token-file` | Cloud: an admin token of the workspace (required) |
| `--other-token` | Cloud: a token of another workspace, to check that it is refused |
| `--restart-cmd` | A shell command that restarts the server on the same data; enables the replay check (G-REPLAY-1) |
| `--shared-fs` / `--no-shared-fs` | Whether the server reads this machine's files (default: yes for a local server on localhost). The routing and edit-refusal checks need it |
| `--skip-slow` | Skip the check that waits ~35 s for a lease to run out |
| `--only` | Comma-separated requirement ids or check names |
| `--json FILE` | Also write the report as JSON |
| `-v` | Print each check as it runs, and tracebacks |

The suite writes to the server it checks: it registers sessions, takes and releases claims,
creates tasks, decisions, notes and tokens. Every name it uses carries a random run id, so runs do
not meet each other's data, but point it at a test server or workspace, not a team's.

## Testing State itself

[`adapters/state.sh`](adapters/state.sh) starts, stops and restarts State's own server for the
suite, and is what CI runs (`.github/workflows/ci.yml`):

```bash
cargo build --release
conformance/adapters/state.sh start local
python3 conformance/run.py --url http://127.0.0.1:17901 \
  --operator-key-file target/conformance/local/operator.token \
  --restart-cmd "conformance/adapters/state.sh restart local"
conformance/adapters/state.sh stop local
```

```bash
conformance/adapters/state.sh start cloud
python3 conformance/run.py --url http://127.0.0.1:17902/w/conf \
  --token-file target/conformance/cloud.admin --other-token "$(cat target/conformance/cloud.other)" \
  --restart-cmd "conformance/adapters/state.sh restart cloud"
conformance/adapters/state.sh stop cloud
```

Another implementation needs only its own start and restart commands.

## What it covers

Each check is a function in `stateconf/checks_*.py` that names the requirements it checks. Every
answer the suite receives is also validated against the method's result schema
([RPC-5](../spec/protocol.md#7-rpc)), and the log-wide checks validate every event against the
event schema.

| Area | Checks | Profiles |
|---|---|---|
| Transport (§5) | envelope, `X-State`, errors, health, stream | both |
| Access (§6, guarantee 1) | operator-only methods, reserved identities, `force`/`by` ignored, browsers, sessions; tokens, roles, bindings to the first token, stripping, admin-only token methods, revocation | local (key) and cloud (tokens) |
| Log (§2, guarantee 4) | no gaps, every event validates, `v`, one timestamp per step, reactions name their cause, durable answers, snapshot, idempotency keys, `state.wait`, replay after a restart | both |
| Locks (§4, guarantee 2) | eight agents racing for one resource, overlapping patterns, all or nothing, families and subagents, shared and exclusive, code files advisory and serial files binding, release, `claim_blocked`, leases and their clamps, operator claims, freezes, lock lost and lock free, the overlap relation over every pair of a pattern set, random concurrent claims and releases checked at every step of the log, renewals only while live, expiry | both |
| Methods | intentions, tasks (incl. a race of eight for one task), decisions, memory, edges, notes, notifications, conflicts, pause, secret redaction, caller resolution | both |
| Hooks (§9) | agent ids, subagents, session life, always an answer, the key guard, delivery acknowledged once, edits refused under a binding claim | both; edits need `--shared-fs` |
| Who hears of a change (guarantee 3) | a dozen sessions around one file: exactly the dependent's editor and reader, the reader in the author's copy, the planner and the claim holder are told; not the author, its subagent, an ended reader or unrelated ones; a follow-up that asks nothing is told to nobody, one that asks more once; a later reader is told once | local with `--shared-fs` |
| MCP, edges (§8, §10) | handshake, tools, tool calls (an agent is not routed to operator methods), notifications; an edge speaks only for its machine | cloud |

On State every requirement passes in at least one profile (the other skips what is not its own),
except three that are not covered:

- **HOOK-2** (the hook command never blocks the agent): a property of the command an agent's
  tool runs, not of the server; State's `state-hook` is tested in its own crate.
- **G-ACCESS-6** (only an owner or admin pauses an owned agent): tokens with owners come from
  sign-in, which is out of scope for 0.1.
- **G-ACCESS-9** (unknown roles refused): no request can make a token with an unknown role; the
  suite checks only that.

Weaker than they could be:

- Guarantee 3 is checked on the local profile only. In the cloud the server learns of edits from
  edges; a check through `/v1/edge/push` with index deltas would cover it there.
- LOG-4 (a step is atomic) is checked through its observable traces (one timestamp, reactions
  naming their cause), not by reading during a write.
- LOG-8 (`apply` is deterministic) is checked through replay after a restart, which a server could
  pass by storing its state instead of folding the log.
- RPC-4 (secrets redacted) is checked with two token formats, not the whole list.
