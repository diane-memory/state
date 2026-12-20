# What State guarantees, and how we know

The [findings](#findings-what-to-fix-or-change-in-state) come first: what in State should be
fixed or changed. Then each guarantee says what it means for someone using State, the exact
statement, whether it is proved in [Rattle](https://github.com/anthropics/rattle) or only tested,
and what stays trusted. A
proved statement is about State's own code: the Rattle copy has the same function bodies, character
for character, and a test in State fails if they ever differ. This page does not claim that State is
verified as a whole: it lists which parts of its logic are formally proved, and which are tested.

| | Guarantee | Status |
|---|---|---|
| 0 | [Two claims conflict exactly when some file is covered by both](#0-lock-overlap) | Proved |
| 1 | [Tokens can't act beyond their role](#1-access-isolation) | Proved, with the glue around it tested |
| 2 | [No two sessions hold one lock that binds](#2-the-lock-table) | Proved over a model that is tested against State; no known gap |
| 3 | [State tells whom a change of a public API affects](#3-who-hears-of-a-change) | Partly: the decisions proved, the routing tested against an exact statement; reaches direct dependents only, as the docs now say |
| 4 | [Replaying the log gives the same state](#4-replay-is-deterministic) | Tested, with a check of `apply`'s source and a log recorded by an earlier build; not proved |

## Findings: what to fix or change in State

What the proofs and property tests turned up in the second round, heaviest first. All twelve are
fixed on branch `rattle/fixes` (the third round), one commit each (F2 and F8 together), and each
fix comes with a test that fails without it, except F6 (wording) and F12 (a speed-up, measured
before and after). The proofs follow the fixed code. Severity: **bug** (State does something
wrong), **risk** (wrong only in an unusual case, or open to misuse), **wording** (the docs promise
more than the code does). Size: S is under 30 lines with its test, M up to about 150.

| | Finding | Severity | Fix | Size | Status |
|---|---|---|---|---|---|
| F1 | A lease that ran out is renewed after someone else took the resource | bug | renew only live leases | S | fixed, 0c1d1b5 |
| F2 | Who claims or edits a changed file isn't told when its API changes | bug | offer the news to them too | S | fixed, 6be63e2 |
| F3 | On the local daemon an agent can skip the lock check with `force` | risk | strip `force` without the operator key | S | fixed, 10b57b5 |
| F4 | Unreadable events are skipped on replay; the docs say it fails loudly | wording, risk | refuse to start, or say how many were skipped | S | fixed, 7244cce |
| F5 | Agent-to-token bindings are lost on a cloud restart | risk | persist them | M | fixed, 5c9db43 |
| F6 | "State tells everyone it concerns" reaches direct dependents only | wording | say so; or follow dependents further | S / M | fixed, b101365 |
| F7 | A role `authorize` doesn't know acts as an admin | risk, latent | refuse unknown roles | S | fixed, 3ee5305 |
| F8 | The author's own subagents are told of its change | risk, noise | compare by session family | S | fixed, 6be63e2 |
| F9 | Plans and claims link to a change forever; reads for two hours | risk | one time rule for all links | S | fixed, 96995b4 |
| F10 | A pause is checked on one reading of the state and done on another | risk, unlikely | pass the checked targets on | S | fixed, 651b505 |
| F11 | A newer build may fold an old log differently, unnoticed | risk | a golden log replayed in CI | M | fixed, d564f3c |
| F12 | Many agents with broad claims slow the fold down sharply | risk, performance | profile; likely index notifications | M | fixed in part, 25a845b |

**F1. A lease that ran out is renewed after someone else took the resource.** (Guarantee 2.)
- *What goes wrong.* A lease that has run out stays in the table until the next tick (every 5 s)
  and keeps out nobody. `hooks::renewals` renews any lease of the session that is due
  (`expires - now < lease / 2`), also one that already ran out. If another session took the
  resource in between, two sessions now hold it, and both are told nothing.
- *Shown by.* `e2e_test::a_lease_that_ran_out_is_not_revived_over_a_newer_claim` (ignored; it fails
  today): claude's lease on `server/migrations/0002_tenant.sql` ran out a second ago; codex claims
  the file and gets it; claude makes a tool call; both hold the migration.
- *Who it hurts, how likely.* Two sessions writing the same migration or lockfile, which is what
  locks are for. Rare in steady work (a 5-second window), likelier after a laptop sleeps or the
  daemon restarts: every lease ran out together, and the sessions wake up together.
  `docs/agents.md` says a lease "frees itself" after the quiet period; this is the exception.
- *Fix.* In `renewals`, renew only a lease with `expires > now`; a session whose lease ran out
  claims again through `claim.acquire`, which checks. Turn the ignored test on. One line and the
  test.

- *Fixed* in 0c1d1b5: `locktable::renews` renews only a lease that still lives (proved in Rattle: it answers yes only for a live lease); a session whose lease ran out claims again through `claim.acquire`. The test above is on.

**F2. Who claims or edits a changed file isn't told when its API changes.** (Guarantee 3.)
- *What goes wrong.* At a contract change the reactor offers the news through the changed file
  itself only to agents whose strongest link to it is a read or a plan. A claim beats a read in
  `agents_on`, so an agent that read the file and then claimed it isn't told; one that only claims
  it is never told. One that edits it in another copy hears on its next touch of the file.
- *Shown by.* `routing_test::state_tells_exactly_whom_the_statement_says`, whose statement has to
  encode this to pass. By hand: X reads and claims `server/auth.ts` in its worktree; Y changes the
  file's exports in another worktree; X gets no `contract_changed`.
- *Who it hurts, how likely.* The session about to change that very file, the one most affected:
  it builds on the old API until it touches the file again. Less common than it could be, since
  `claim.acquire` tells agents they need no lock for code; but agents still claim files they are
  about to rework, and a claim is how they announce it.
- *Fix.* Offer the news to every link to the changed file; `tells` already leaves out the one who
  edits it in the copy where it changed. Add a notice text for claims and edits from another copy.
  Update the contract of `offered_for_the_file` and its proof.

- *Fixed* in 6be63e2: every link to the changed file is offered the news but an edit in the very copy where it changed, with its own text for a claim ("start from the new version") and for an edit elsewhere ("bring the new version into yours").

**F3. On the local daemon an agent can skip the lock check with `force`.** (Guarantee 2.)
- *What goes wrong.* `claim.acquire` with `force: true` skips the check. In the cloud `authorize`
  removes `force` from agents' calls; locally, `api.rs` guards only the operator-only methods, so
  `force` reaches `claim_acquire`.
- *Shown by.* Reading `api.rs`, `localauth.rs` and `rpc.rs`; not run. The call:
  `state rpc claim.acquire '{"kind":"codex","cwd":"…","resources":["server/migrations/0002_tenant.sql"],"force":true}'`
  while another session holds the file.
- *Who it hurts, how likely.* Local multi-agent setups. The MCP tools don't offer `force`, so an
  agent has to call the HTTP API itself, which agents can do with `curl`. Unlikely by accident.
- *Fix.* Without the operator key, drop `force` (and `by`, as the cloud does) from the parameters.

- *Fixed* in 10b57b5: `api::agent_only` drops `force` and `by` from every call without the operator key.

**F4. Unreadable events are skipped on replay; the docs say it fails loudly.** (Guarantee 4.)
- *What goes wrong.* `docs/architecture.md` promises "loud failure on unreadable events". `decode`
  prints one line to stderr and replay goes on without the event, so the state lacks its effect:
  a lost `ClaimAcquired` is a lock that vanished, a lost `TaskChanged` a task done twice.
- *Shown by.* `store.rs`, `decode`: an event whose body no longer parses after a change of an
  event's shape, or a damaged row.
- *Who it hurts, how likely.* Anyone upgrading State across a change of an event's shape. Unlikely
  per release, silent when it happens.
- *Fix.* Count skipped events and refuse to start unless told to go on (an environment variable),
  or at least show the count in the health check and the dashboard. Fix the docs either way.

- *Fixed* in 7244cce, without refusing to start (that would lock users out mid-upgrade): the count of skipped events is logged at start, kept in `Engine::skipped`, and shown in `/v1/health` and the cloud's `/healthz` (`skipped_events`), in the dashboard's metrics and as a banner on its home page. `docs/architecture.md` says what happens.

**F5. Agent-to-token bindings are lost on a cloud restart.** (Guarantee 1.)
- *What goes wrong.* An agent with no machine (no `<edge>:/path` working directory, such as one
  using a remote MCP endpoint) belongs to the first token that uses it, but `Cloud::owners` is kept
  in memory. After a restart the first token to name the agent gets it, and can speak for it:
  release its claims, send notes as it.
- *Shown by.* Token A calls as agent `claude-x`; the server restarts; token B calls as `claude-x`
  and is accepted.
- *Who it hurts, how likely.* Shared cloud workspaces. It needs someone in the workspace who names
  the same agent id after a restart: unlikely by accident, possible on purpose.
- *Fix.* Record a binding as an event (or a row next to the tokens), and load it on start.

- *Fixed* in 5c9db43: bindings are stored in `state_bindings` next to the tokens, once, and loaded
  when the cloud opens. That made them permanent, so a revoked token kept its agents and a rotated
  machine's new token was refused for them (a restart used to clear that); fixed in the follow-up
  commit "F5 follow-up". A binding to a token that no longer works (revoked, past its expiry or
  idle past the limit) is no binding: when another token speaks for that agent, the old binding
  is dropped, in memory and in the table, and the new token takes it. Released then rather than
  at revocation, because a token is also revoked by `state cloud token revoke` from another
  process, and expires without any call; the database is read only when a second token speaks
  for a bound agent. A binding to a name no token has holds (fail closed). Bindings go by token
  name, and a name is never reused in a workspace: `create_token_plain` gives a new token a
  suffix (`laptop-2`) when the name is taken, by a revoked token too, so no new token inherits a
  revoked one's agents. `access::speaks_for` and its proof are unchanged: `authorize` and
  `bind_agent` pass it only live bindings.

**F6. "State tells everyone it concerns" reaches direct dependents only.** (Guarantee 3.)
- *What goes wrong.* The landing page says notifications go "only to the agents a change
  concerns" and that State "tells everyone it concerns". The routing follows one step: if `a.ts`
  imports `b.ts`, which imports `c.ts`, a change to `c.ts` reaches whoever works on `b.ts`, not on
  `a.ts`.
- *Who it hurts, how likely.* Rarely in practice: if the change to `c.ts` forces a change to the
  API of `b.ts`, that is a change of its own and reaches `a.ts`. The promise is the issue.
- *Fix.* Say "the agents working on what depends on it" (S); or follow dependents a bounded number
  of steps, with care for noise (M).

- *Fixed* in b101365, by the wording: both places on the landing page now say "the agents working on what changed or on what depends on it"; `docs/agents.md` says that a dependent two steps away hears only if the file between changes its own API. The routing stays one step.

**F7. A role `authorize` doesn't know acts as an admin.** (Guarantee 1.)
- *What goes wrong.* Any role but `agent` is treated as an operator, and owners are checked only
  for `operator`; so another role would pause anyone's agents and make admin tokens.
- *Who it hurts, how likely.* No one today: roles are checked when a token is made. It fails open
  if a role is ever added (say, `viewer`) without updating `authorize`.
- *Fix.* `decide` refuses roles other than `operator` and `admin`; update its proof.

- *Fixed* in 3ee5305: `decide` refuses any role but agent, operator and admin (`Refusal::UnknownRole`); two new theorems prove it.

**F8. The author's own subagents are told of its change.** (Guarantee 3.)
- *What goes wrong.* The author is left out by agent id, not by session family, so a subagent that
  reads a dependent hears of its parent's change. Seen in `routing.rs`; not in the random test,
  which has no subagents.
- *Who it hurts.* Noise for the subagent, which shares the parent's copy and task.
- *Fix.* Leave out the author's family (`same_family`), as locks do.

- *Fixed* in 6be63e2: the author is left out by session family (`State::family_key`, equal exactly when `same_family`), at the change and on the late path.

**F9. Plans and claims link to a change forever; reads for two hours.** (Guarantee 3.)
- *What goes wrong.* Touches count for two hours (`OVERLAP_WINDOW`); a stated plan and a claim
  count with no time limit, and a claim counts even after it ran out, until the tick frees it. A
  plan stated yesterday still draws notices.
- *Fix.* One rule: links count while they live (a claim until it expires, a plan until it is
  replaced or the session goes quiet).

- *Fixed* in 96995b4: `agents_on` counts a claim while it lives and a plan while its session is active (the tick marks a session idle after 15 minutes without a sign of life; a new plan replaces the old one); reads and edits as before.

**F10. A pause is checked on one reading of the state and done on another.** (Guarantee 1.)
- *What goes wrong.* `authorize` finds the agents that `id` matches and checks their owners; then
  `rpc` finds them again. An agent registered in between that matches the same name is paused
  without its owner being checked.
- *Who it hurts, how likely.* Very unlikely: it needs a new agent named like the target within
  milliseconds.
- *Fix.* `authorize` passes the ids it checked, and `rpc` acts on those.

- *Fixed* in 651b505: `authorize` passes the agents it checked (`targets`), and `agent.control` and `agent.wake` act on exactly those.

**F11. A newer build may fold an old log differently, unnoticed.** (Guarantee 4.)
- *What goes wrong.* Replay is deterministic for one build. `apply` doesn't branch on an event's
  schema version `v`, so a change to `apply` changes what an old log folds to, and nothing notices.
- *Fix.* Commit a recorded log and the state it folds to, and replay it in CI; a difference is
  either a migration to write or a bug.

- *Fixed* in d564f3c: `testdata/replay` holds a log of 380 events of all 30 kinds and the state it folded to; `the_recorded_log_folds_to_the_recorded_state` replays it on every test run, and says what to do when it fails.

**F12. Many agents with broad claims slow the fold down sharply.** (Guarantee 3's test.)
- *What goes wrong.* One workspace with about 200 agents, many holding claims on `file:/r/*`,
  took 186 s for 30 random rounds in a debug build, and 150 rounds hadn't finished after 10
  minutes; with a fresh workspace per round, 120 rounds take 1.5 s. Not profiled. A likely cause, unverified: each `Notified` scans
  all notifications for its key in `apply`, and every broad claim draws notices.
- *Fix.* Profile first; then likely an index of notifications by agent and key.

- *Fixed in part* in 25a845b. Profiled in a release build (by timing each event kind through `apply` and the reactor; `perf` is off on this machine): 840 agents over 120 rounds in one workspace, 81,908 events, 46,539 notifications. The fold took 6.26 s, 6.21 s of it in `Notified`, which scanned every notification; State now keeps an index of the unacknowledged ones by agent and key, and the fold takes 0.095 s. The whole run went from 12.8 s to 6.2 s. What is left is the reactor's `ClaimAcquired` (3.1 s), which calls `open_conflict_by_key`, a scan of every conflict (31,586 here), once per overlapping claim: likely, not measured apart, not fixed.

Smaller notes, no fix needed: `State::released` isn't in snapshots (only the reactor of the same
step reads it); a claim's session family is read when it is checked, so an agent that becomes
another's subagent later changes which claims conflict; `STATE_LOCKS=all` changes which locks bind
while they are held.

## 0. Lock overlap

See [`locks/README.md`](locks/README.md): `patterns_overlap(a, b)` is true exactly when some resource
is covered by both claims, it is symmetric, and it has no undefined behavior, panic or endless loop.

## 1. Access isolation

**What it means.** In a shared workspace, a machine's agent token works only as that machine's
agents. It can't use the interventions that people use (pause, wake, freeze, snooze, decide on a
decision, manage tokens), can't act as the human or the supervisor, and can't speak for an agent
that another token uses. A person's operator token pauses or wakes only that person's agents, and
only an admin makes admin tokens.

**Where.** `Cloud::authorize` (`src/cloud.rs`) gathers what it needs to know and asks
[`access::decide`](../src/access.rs), a pure function with no JSON, engine or locks, then applies the
answer. The proof is in [`guarantees/isolation`](guarantees/isolation).

**The theorems**, as contracts of `decide` (`guarantees/isolation/src/lib.rt`). The call comes from a
token with role `role` and name `token`; `kind_reserved` and `agent_reserved` say whether the kind
it claims and the agent it would speak as belong to the human or the supervisor; `edge` is that
agent's machine and `bound_to` the token that first used it; `target_owners` are the people behind
the agents that a pause or wake reaches, and `mine` the person behind the token.

| Clause | Statement |
|---|---|
| `no_operator_methods_for_agents` | role `agent` and `method` in `OPERATOR_ONLY` → refused (`NeedsOperator`) |
| `agents_never_operate` | role `agent` → the answer is never `Operator` |
| `only_agents_speak_as_agents` | answer `Agent` → role `agent` |
| `agents_are_never_the_human` | answer `Agent` → neither the kind nor the agent is reserved |
| `agents_speak_for_their_own` | answer `Agent { bind }` → the agent's machine is this token's; or it has no machine and is bound to this token, or to none and `bind` is true |
| `operators_stop_only_their_own` | an operator's `agent.control` or `agent.wake` allowed → no target belongs to another person, or to a person when the token has none |
| `only_admins_make_admins` | `token.create` asking for role admin, from a token that isn't an admin's → refused |
| `only_known_roles_operate` | answer `Operator` → role `operator` or `admin` (F7: a role `decide` doesn't know gets nothing) |
| `unknown_only_for_unknown_roles` | refused as `UnknownRole` → the role is none of agent, operator and admin |

The helpers have contracts too: `operator_only` is true exactly for the methods in `OPERATOR_ONLY`;
`speaks_for`, `foreign` and `first_foreign` say exactly what they answer. Every function is
`#[total]`: no undefined behavior, no panic, and it ends.

**Proved.** `bazel build //isolation` in `guarantees/` exits with 0 and uses no axioms. Breaking the
code on purpose is refused: without the `operator_only` check, with only the kind checked against
the reserved names, or with the last owner skipped, the theorem's goal stays open (`omega` prints a
counterexample for the last); with the machine's token compared the wrong way round, or an operator
instead of an admin exempt from the admin check, the proof no longer fits. Since the F7 fix, also
refused: an unknown role let through, every operator refused (which no other theorem forbids, so
`unknown_only_for_unknown_roles` was added), and an agent's operator method refused as an unknown
role.

**Tested** (`src/access_test.rs`):

- `rattle_copy_is_verbatim`: the six functions, `OPERATOR_ONLY` and both enums are those of
  `src/access.rs`.
- `theorems_hold_exhaustively`: all nine theorems, and that every refusal has its reason, on
  336,960 inputs: four roles, two tokens, every method in `OPERATOR_ONLY` and five others, and every
  machine, binding, person and list of up to two target owners over small sets.
- `authorize_decides_as_before`: 6,000 random calls from agent, operator and admin tokens, in a
  workspace with agents on two machines, agents of two people and agents of none, answered by
  `authorize` and by a copy of it from before `access.rs`. The answers, the parameters afterwards
  and so the bindings are the same, but for the one change on purpose: an allowed pause or wake now
  carries the agents that were checked (F10), which the test checks too.
- `a_pause_acts_on_the_agents_that_were_checked` (F10): an agent of another person that appears
  between the check and the pause, matching the same name, is not paused.
- `an_agent_stays_its_tokens_across_a_restart` (F5): two agents bound to a token, through
  `authorize` and `bind_agent`, are still that token's after the cloud reopens on the same data.
- `a_revoked_tokens_agents_are_free_again` (F5 follow-up): while token A works it keeps token B
  out; once A is revoked, B takes A's agents, in the same run and after a restart, and keeps them
  across another; a new token named like A is called `laptop-2`.
- `what_is_not_reserved_is_no_operator`: what `reserved` lets through is never an identity that
  `reactor::is_operator` treats as the human or the supervisor.

**What stays trusted.**

- The glue in `authorize`: which agent a call speaks as (the one it names, else `<kind>-<token>`),
  that agent's machine (from its working directory), the bindings (kept in `state_bindings`, a dead token's released), which
  agents a pause or wake reaches (`rpc::resolve_agents`, plus the id itself) and their owners; and
  applying the answer, which removes `by`, `from`, `force` and `others` from an agent's call, sets
  its `agent` and, for a note, its `from`, and gives a pause the agents it checked. The tests above
  cover it.
- `reserved`, which is tested, not proved (Rattle has no `str::to_ascii_lowercase`).
- What the other methods do with the parameters that `authorize` leaves.
- Rattle's trusted base, as for guarantee 0.

**Gaps found in State's code**, all fixed in the third round:

- *Bindings don't survive a restart* (F5, fixed in 5c9db43). An agent that is on no machine (no `<edge>:/path` working
  directory) belongs to the first token that used it, but that map is kept only in memory
  (`Cloud::owners`). After the server restarts, the first token to name that agent gets it. The
  theorem holds within one run of the server.
- *An unknown role acts as an admin would* (F7, fixed in 3ee5305). `authorize` treats any role but `agent` as an operator,
  and checks owners only for the role `operator`. Roles are checked when a token is made, so no such
  token exists today, but the decision fails open rather than shut.
- *A pause is checked and done on two readings of the state* (F10, fixed in 651b505). `authorize` finds the agents that `id`
  matches, then `rpc` finds them again. An agent that appears in between, matching the same name,
  could be paused without its owner being checked.

## 2. The lock table

**What it means.** A lock that binds keeps everyone else out while it lives: two sessions never
both hold a migration, a lockfile, a generated or binary file, a resource that is no file, or
anything the human or the supervisor froze. On code that git merges a lock only tells the others
who works there, so two sessions may hold it; a session shares its locks with its own subagents.

**Where.** `claim.acquire` checks a new claim against every claim in the table with
[`locktable::blocks`](../src/locktable.rs), and either appends all of the call's claims or none
(`rpc::claim_bodies`, pulled out of `claim_acquire` unchanged). The fold (`State::apply`) inserts
what it is given and checks nothing: the invariant is kept by the one place that makes claims, not
by the table. The proof is in [`guarantees/locktable`](guarantees/locktable).

**Approach: a model.** Rattle can't state the invariant over `State` itself: its `claims` is a
`BTreeMap` of structs with `String`s and a map of waiters, and the steps that change it are spread
over `rpc`, `hooks`, the engine's tick and the fold. So the proof is about a model: the table as a
list of claims, oldest first, each with its session family, resource, mode, expiry, whether its
resource is serial and whether its holder is the human or the supervisor. The check is State's own
`blocks` (verbatim); the model's `keeps_out` and `admits` call it as `claim_bodies` does. A test
runs the model next to State's real `claim_bodies`, events, fold and tick.

**The theorems** (`locktable/src/lib.rt`, `locktable/specs/Lib.antt`, `locktable/proofs/Table.antt`).
Two claims *conflict*, the older first, when their families differ, some resource is covered by
both (`Overlap`, guarantee 0), one is exclusive, and the lock binds: the older's holder is the
human or the supervisor, or either resource is serial. `Exclusive now table`: no two claims in the
table conflict while both live at `now` (expiry after `now`).

| Statement | |
|---|---|
| `blocks` | true exactly when the holder is of another family, its claim lives, the resources overlap, one is exclusive and the lock binds |
| `keeps_out`, `admits` | `admits` is true exactly when no claim in the table keeps the new one out |
| `admitted_keeps` | `Exclusive now t` and `Admits t c now` → `Exclusive now (t ++ [c])` |
| `later_keeps` | `Exclusive now t` and `now ≤ later` → `Exclusive later t` |
| `removal_keeps` | taking any claim out (a release, the tick) keeps `Exclusive now` |
| `renewal_keeps` | a claim that lives at `now` gets any new expiry: `Exclusive now` still holds |
| `renews` | State's rule for renewing a lease on its session's activity (`locktable::renews`, verbatim) answers yes only for a lease that lives at `now` (for a clock after 1970; Rattle found that `expires - now` could overflow otherwise), so every renewal it makes is one `renewal_keeps` covers |

So from an empty table, every run of these steps keeps the invariant: State's claims, as the model
sees them, never hold a conflict between two live claims.

**Proved.** `bazel build //locktable` exits with 0, with no axioms. Refused on purpose: a check
without the liveness test, one that needs both claims exclusive, one where the human's lock
doesn't bind, one that compares families the wrong way round, and a loop that skips the last claim;
since the F1 fix, also `renews` without its liveness test (the old rule) and one that renews a
lease ending at this very moment.

**Tested** (`src/locktable_test.rs`, `src/e2e_test.rs`):

- `rattle_copy_is_verbatim`: `blocks` is State's; `Held`, `keeps_out` and `admits` in the test are
  the ones Rattle proves.
- `the_model_is_states_table_and_the_invariant_holds`: 4,000 random steps over five agents (two
  sessions of one kind, a subagent, one session id under another kind), the human, the
  supervisor and an agent State hasn't seen, on serial files, code files, patterns over both and a
  resource that is no file. Claims go through State's `claim_bodies` and `commit_if`; releases
  and ticks through State's events; renewals of any lease, live or run out, by State's own rule
  (`renews`), which must turn down the ones that ran out (about 120 per run; with the old rule the
  test fails at step 42). After every step the model's table is
  State's, claim for claim with its expiry; the model admits exactly what State grants; and the
  invariant holds. The run grants about 1,600 claims, refuses about 700, and has about 450 moments
  where two sessions share a code file, which is allowed. Changing the model's check, or the
  invariant, makes it fail.
- `a_lease_that_ran_out_is_not_revived_over_a_newer_claim` (F1): a lease that ran out a second ago
  isn't renewed by its owner's next tool call once another session took the migration. It failed
  before the fix.

**What stays trusted.**

- That the model's step is State's: claims made only by `claim_bodies` (also for `lock.freeze`),
  and the table otherwise changed only by releases, the tick and renewals. The random test checks
  this for those paths; it is not proved.
- `same_family` as an equivalence: the model gives each agent a family, State compares two agents
  (`a == b`, or the same session family and kind). A claim's family is read when it is checked.
  Families only ever merge (an agent State didn't know joins its session's family when it is seen;
  agents are never removed, and an agent's id comes from its kind and session), and a merge can't
  make two claims conflict, so this holds.
- That `STATE_LOCKS` doesn't change while claims are held: with `STATE_LOCKS=all` every lock binds,
  and `serial` reads it.
- The human's freeze (`lock.freeze`) takes its lock with `force`, on purpose: the human gets the
  lock, and older claims stay beside it. Since F3, no agent can pass `force`, locally or in the
  cloud.
- `serial` and `is_operator`, which the model takes as facts of each claim.
- Rattle's trusted base, as for guarantee 0.

**Gaps found in State's code**, both fixed in the third round, so none is known:

- *A renewal could revive a lease that ran out* (F1, fixed in 0c1d1b5). A lease that ran out stays
  in the table until the next tick (every 5 s) and keeps out nobody; if another session took the
  resource in that window, the old owner's next tool call renewed its lease anyway, and two
  sessions held one serial file.
- *`force` skipped the check for agents on the local daemon* (F3, fixed in 10b57b5). The cloud
  already stripped it from agents' calls; the local daemon now does too.

## 3. Who hears of a change

**What it means.** When a session changes the public API of a file (an export, a route), State
tells the live sessions whose current work builds on it, once, and tells no one else. What
"builds on it" means is narrower than it sounds; the statement below is exact, and the gaps say
where it differs from the everyday reading.

**Where.** The reactor's `ContractChanged` arm (`src/reactor.rs`) gathers the files that depend on
the changed one (from the index, declared `depends_on`/`uses` edges, and the APIs it serves), finds
the agents on each (`agents_on`: who edits or reads it within the last two hours, holds a live
claim on it, or plans to change it while its session is active), keeps each agent's strongest link,
and calls `contract_notice`, which decides whether to tell. The two decisions are now
[`routing.rs`](../src/routing.rs):
`offered_for_the_file` (who is offered the news through the changed file itself) and `tells` (the
checks that `contract_notice` makes first). The proof is in
[`guarantees/routing`](guarantees/routing).

**The exact statement** (tested on State, `src/routing_test.rs`). A change to `res` by `author`
tells an agent at that moment exactly when all of these hold:

- it isn't in the author's session family (the author or its subagents);
- it is a live session, or the human or the supervisor;
- it wasn't told of this change yet (a follow-up change by the same author, from the same copy,
  is the same change);
- its own copy of `res` doesn't already have the new export surface;
- it is linked to the change: it reads or edits (within two hours), holds a live claim on, or plans
  to change (while its session is active) `res` or a file that depends directly on `res`; but an
  edit of `res` in the very copy where it changed is no link to the news (that editor has the new
  version in front of it).

Later, an agent that reads or edits `res` or a file that depends on it hears of a change from the
last two hours on that touch.

**Proved** (`bazel build //routing`, exit 0, no axioms):

| Statement | |
|---|---|
| `offered_for_the_file` | true for every link but an edit in the very copy where the file changed |
| `tells` | true exactly when the recipient isn't of the author's session family, wasn't told yet, is live, and doesn't edit the changed file in the copy where it changed |
| `link_does_not_matter` | for every link the reactor offers, `tells` is the same as for any other: which link is picked as the strongest decides what the notice says, never whether the agent is told |

Refused on purpose: the author compared the wrong way round, the "told already" check left out,
and the check on the copy that doesn't ask whether the link is the changed file; since the F2 fix,
also the old rule (only readers and planners offered), no one in the changed copy offered, no
editor offered whatever the copy, and the same-copy editor offered too.

**Tested** (`src/routing_test.rs`):

- `rattle_copy_is_verbatim`.
- `the_link_never_decides_who_is_told`: `link_does_not_matter` on every input.
- `state_tells_exactly_whom_the_statement_says`: 120 workspaces, each with seven sessions (some
  with a copy of their own, some ended), two subagents of the first session (which authors the
  change in about a third of the rounds) and the human, who read, edit, claim (also patterns such as
  `file:/r/*`) and plan to change the changed file, its three dependents and an unrelated file, in
  random order. The change goes through State's fold and reactor; the agents told are exactly those
  of the statement, about 400 of 1,900 checks. Then more work and a follow-up change by the same
  author: those told on their touches in between all touched the file or a dependent, and the
  follow-up tells exactly the statement's agents not told before. Each of three wrong statements
  (editors linked, copies not compared, claims on dependents ignored) failed it in the second round;
  the old rule for the changed file fails it now.
- `a_change_reaches_who_claims_or_edits_the_file_and_not_the_authors_family` (F2, F8): the claimer
  and the editor in another copy are told, each with its own text; the editor in the changed copy
  and the author's subagent are not.
- `family_keys_are_equal_exactly_for_one_family`: the strings `tells` compares are equal exactly
  when `same_family` says so, on every pair of a mixed set.
- `a_claim_that_ran_out_or_a_quiet_plan_links_no_one` (F9).

**What stays trusted.** `agents_on`, the index's dependents, `State::family_key`, and the diff of
export surfaces that decides whether a copy has the new version: the tests cover them, Rattle
doesn't. The time rule and a change made from the recipient's own copy are in the targeted tests,
not in the random one (every touch there is recent; changes come from no copy).

**What it doesn't cover.**

- *One step only, on purpose.* Only files that depend on `res` directly count. A session working on
  a file that imports a file that imports `res` isn't told; if that file's own API changes as a
  result, that is a change of its own. The landing page and `docs/agents.md` now say so (F6).
- *Ended sessions aren't told at the change.* One that resumes hears on its next touch of the file
  or a dependent, within two hours.

Fixed in the third round: claimers and editors of the changed file in another copy weren't told
(F2), the author's subagents were (F8), claims and plans linked with no time limit (F9), and the
fold slowed down sharply with many notifications (F12, in part).

## 4. Replay is deterministic

**What it means.** State's state is the fold of its event log. Restarting the daemon, recovering
from a snapshot, or opening the same log on another machine with the same build gives back the
state the daemon had: the same agents, claims, conflicts, notifications and the rest.

**Where.** `State::apply` (`src/model.rs`) folds one event into the state. The engine applies each
event as it commits it (`commit_locked`), writes the step to the log, and every 2,000 events saves
a snapshot of the state as JSON; on start `Log::recover` loads the latest snapshot and applies the
events after it. The reactor is not replayed: what it derives is logged as events of its own, so
replay never reads the index, git or the clock.

**Why it holds.** `apply` is a function of the state and the event alone: it reads the event's own
`ts` and `seq`, never the clock, the environment or a random source; it calls no function outside
the state's own containers; and every container in the state is a `BTreeMap`, `BTreeSet`, `Vec`
or `VecDeque`, which iterate in a fixed order. So the same events, in the same order, give the
same state.

**Not proved, and why.** `apply` is 280 lines over `BTreeMap`s of structs with `String`s,
`VecDeque`s and serde; Rattle's library has none of those, and the statement is about the log and
snapshots as stored, which is serialization, not logic. Every function proved in Rattle (guarantees
0 to 3) is deterministic by construction, but that says nothing about `apply`.

**Tested** (`src/replay_test.rs`):

- `apply_reads_nothing_but_the_state_and_the_event`: the source of `apply` has no clock, no
  environment, no randomness, no statics, no file or process access, no interior mutability and no
  call out of the module, and calls only known methods of the standard library; `model.rs` has no
  hash-ordered container. A clock read planted in `apply`
  fails it.
- `every_way_of_rebuilding_the_state_gives_the_same_state`: 1,500 random steps through the engine
  (touches with file versions, contract changes, claims and releases through `rpc`, leases that run
  out and the tick, intentions, tasks, decisions, memories, notes, declared edges), with the
  reactor running and snapshots taken along the way: more than 3,000 events of at least 15 kinds.
  Then the state is rebuilt five ways, and each is the live state, compared as JSON: the log read
  back from SQLite and folded from nothing; the same twice; `Log::recover` (the latest snapshot and
  the events after it); a snapshot taken at five points, written and read back, then the rest of
  the log; and a second engine opened on the same log. The clock read planted in `apply` fails it
  too. It also checks that the index of unacknowledged notifications kept step by step (F12) is
  the one a rebuild gives.
- `the_recorded_log_folds_to_the_recorded_state` (F11): `testdata/replay` holds 380 events of all
  30 kinds, recorded by an earlier build, and the state that build folded them to. This build must
  read every event and fold them to the same state. `apply` writing an owner's name wrongly fails
  it, and so does an event renamed in the recording. Its doc says what to do when it fails.
- `a_skipped_event_is_counted_and_shown` (F4): a damaged row is skipped, counted, and the count
  reaches the dashboard's metrics.

**What stays trusted.** The source check is a text search, not a proof: that `apply` calls only
the standard library's methods on containers, strings and options (the test lists the 36 it uses,
and fails on a new one), and model.rs's own `unacked_by_key`, and that those are deterministic. serde's JSON round trip of the types,
which the test exercises but doesn't prove.

**Gaps found.**

- *Two fields aren't in the snapshot,* on purpose. `State::released` keeps the claims released by
  the step being applied, for that step's reactor; after recovery it holds only those released
  since the snapshot, and nothing anyone sees differs. `State::unacked` (F12) is an index of the
  notifications, rebuilt from them on first use.
- *An event that no longer decodes is skipped,* and the state then lacks its effect. Since F4 that
  is counted and shown (start log, `/v1/health`, the dashboard), not silent.
- *One build.* The same log gives the same state with the same build. Since F11, a log recorded by
  an earlier build is replayed on every test run, so a build that folds it differently is noticed.
- *What is not in the log* is lost on restart: the renewal throttle of the leases
  (`Engine::live`). The agent-to-token bindings are now kept (F5).

## Building the proofs

You need what [`locks/README.md`](locks/README.md#reproducing-it) lists: a Rattle checkout,
bootstrapped. Then:

```sh
cd verified/guarantees
cp user.bazelrc.example user.bazelrc   # and point it at your rattle/rattle
bazel build //isolation //locktable //routing
```

Exit status 0 means every proof checked. `bazel run //isolation:isolation.dev` (or `//locktable:locktable.dev`) rechecks only what
changed and gives no verdict.
