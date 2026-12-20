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
| 2 | [No two sessions hold one lock that binds](#2-the-lock-table) | Partly: proved over a model that is tested against State; one gap |
| 3 | [State tells whom a change of a public API affects](#3-who-hears-of-a-change) | Partly: the decisions proved, the routing tested against an exact statement; not "exactly" in the everyday sense |
| 4 | [Replaying the log gives the same state](#4-replay-is-deterministic) | Tested, with a check of `apply`'s source; not proved |

## Findings: what to fix or change in State

What the proofs and property tests turned up, heaviest first. None is fixed here: this work only
pulls out pure functions. Severity: **bug** (State does something wrong), **risk** (wrong only in
an unusual case, or open to misuse), **wording** (the docs promise more than the code does). Size:
S is under 30 lines with its test, M up to about 150.

| | Finding | Severity | Fix | Size |
|---|---|---|---|---|
| F1 | A lease that ran out is renewed after someone else took the resource | bug | renew only live leases | S |
| F2 | Who claims or edits a changed file isn't told when its API changes | bug | offer the news to them too | S |
| F3 | On the local daemon an agent can skip the lock check with `force` | risk | strip `force` without the operator key | S |
| F4 | Unreadable events are skipped on replay; the docs say it fails loudly | wording, risk | refuse to start, or say how many were skipped | S |
| F5 | Agent-to-token bindings are lost on a cloud restart | risk | persist them | M |
| F6 | "State tells everyone it concerns" reaches direct dependents only | wording | say so; or follow dependents further | S / M |
| F7 | A role `authorize` doesn't know acts as an admin | risk, latent | refuse unknown roles | S |
| F8 | The author's own subagents are told of its change | risk, noise | compare by session family | S |
| F9 | Plans and claims link to a change forever; reads for two hours | risk | one time rule for all links | S |
| F10 | A pause is checked on one reading of the state and done on another | risk, unlikely | pass the checked targets on | S |
| F11 | A newer build may fold an old log differently, unnoticed | risk | a golden log replayed in CI | M |
| F12 | Many agents with broad claims slow the fold down sharply | risk, performance | profile; likely index notifications | M |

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

**F6. "State tells everyone it concerns" reaches direct dependents only.** (Guarantee 3.)
- *What goes wrong.* The landing page says notifications go "only to the agents a change
  concerns" and that State "tells everyone it concerns". The routing follows one step: if `a.ts`
  imports `b.ts`, which imports `c.ts`, a change to `c.ts` reaches whoever works on `b.ts`, not on
  `a.ts`.
- *Who it hurts, how likely.* Rarely in practice: if the change to `c.ts` forces a change to the
  API of `b.ts`, that is a change of its own and reaches `a.ts`. The promise is the issue.
- *Fix.* Say "the agents working on what depends on it" (S); or follow dependents a bounded number
  of steps, with care for noise (M).

**F7. A role `authorize` doesn't know acts as an admin.** (Guarantee 1.)
- *What goes wrong.* Any role but `agent` is treated as an operator, and owners are checked only
  for `operator`; so another role would pause anyone's agents and make admin tokens.
- *Who it hurts, how likely.* No one today: roles are checked when a token is made. It fails open
  if a role is ever added (say, `viewer`) without updating `authorize`.
- *Fix.* `decide` refuses roles other than `operator` and `admin`; update its proof.

**F8. The author's own subagents are told of its change.** (Guarantee 3.)
- *What goes wrong.* The author is left out by agent id, not by session family, so a subagent that
  reads a dependent hears of its parent's change. Seen in `routing.rs`; not in the random test,
  which has no subagents.
- *Who it hurts.* Noise for the subagent, which shares the parent's copy and task.
- *Fix.* Leave out the author's family (`same_family`), as locks do.

**F9. Plans and claims link to a change forever; reads for two hours.** (Guarantee 3.)
- *What goes wrong.* Touches count for two hours (`OVERLAP_WINDOW`); a stated plan and a claim
  count with no time limit, and a claim counts even after it ran out, until the tick frees it. A
  plan stated yesterday still draws notices.
- *Fix.* One rule: links count while they live (a claim until it expires, a plan until it is
  replaced or the session goes quiet).

**F10. A pause is checked on one reading of the state and done on another.** (Guarantee 1.)
- *What goes wrong.* `authorize` finds the agents that `id` matches and checks their owners; then
  `rpc` finds them again. An agent registered in between that matches the same name is paused
  without its owner being checked.
- *Who it hurts, how likely.* Very unlikely: it needs a new agent named like the target within
  milliseconds.
- *Fix.* `authorize` passes the ids it checked, and `rpc` acts on those.

**F11. A newer build may fold an old log differently, unnoticed.** (Guarantee 4.)
- *What goes wrong.* Replay is deterministic for one build. `apply` doesn't branch on an event's
  schema version `v`, so a change to `apply` changes what an old log folds to, and nothing notices.
- *Fix.* Commit a recorded log and the state it folds to, and replay it in CI; a difference is
  either a migration to write or a bug.

**F12. Many agents with broad claims slow the fold down sharply.** (Guarantee 3's test.)
- *What goes wrong.* One workspace with about 200 agents, many holding claims on `file:/r/*`,
  took 186 s for 30 random rounds in a debug build, and 150 rounds hadn't finished after 10
  minutes; with a fresh workspace per round, 120 rounds take 1.5 s. Not profiled. A likely cause, unverified: each `Notified` scans
  all notifications for its key in `apply`, and every broad claim draws notices.
- *Fix.* Profile first; then likely an index of notifications by agent and key.

Smaller notes, no fix needed now: `State::released` isn't in snapshots (only the reactor of the same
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

The helpers have contracts too: `operator_only` is true exactly for the methods in `OPERATOR_ONLY`;
`speaks_for`, `foreign` and `first_foreign` say exactly what they answer. Every function is
`#[total]`: no undefined behavior, no panic, and it ends.

**Proved.** `bazel build //isolation` in `guarantees/` exits with 0 and uses no axioms. Breaking the
code on purpose is refused: without the `operator_only` check, with only the kind checked against
the reserved names, or with the last owner skipped, the theorem's goal stays open (`omega` prints a
counterexample for the last); with the machine's token compared the wrong way round, or an operator
instead of an admin exempt from the admin check, the proof no longer fits.

**Tested** (`src/access_test.rs`):

- `rattle_copy_is_verbatim`: the six functions, `OPERATOR_ONLY` and both enums are those of
  `src/access.rs`.
- `theorems_hold_exhaustively`: all seven theorems, and that every refusal has its reason, on
  336,960 inputs: four roles, two tokens, every method in `OPERATOR_ONLY` and five others, and every
  machine, binding, person and list of up to two target owners over small sets.
- `authorize_decides_as_before`: 6,000 random calls from agent, operator and admin tokens, in a
  workspace with agents on two machines, agents of two people and agents of none, answered by
  `authorize` and by a copy of it from before `access.rs`. The answers, the parameters afterwards
  and so the bindings are the same.
- `what_is_not_reserved_is_no_operator`: what `reserved` lets through is never an identity that
  `reactor::is_operator` treats as the human or the supervisor.

**What stays trusted.**

- The glue in `authorize`: which agent a call speaks as (the one it names, else `<kind>-<token>`),
  that agent's machine (from its working directory), the bindings, which agents a pause or wake
  reaches (`rpc::resolve_agents`, plus the id itself) and their owners; and applying the answer,
  which removes `by`, `from`, `force` and `others` from an agent's call and sets its `agent` and, for
  a note, its `from`. The differential test covers it.
- `reserved`, which is tested, not proved (Rattle has no `str::to_ascii_lowercase`).
- That a token's role is `agent`, `operator` or `admin`: `create_token_plain` refuses any other, and
  members are added as admins or operators.
- What the other methods do with the parameters that `authorize` leaves.
- Rattle's trusted base, as for guarantee 0.

**Gaps found in State's code.**

- *Bindings don't survive a restart.* An agent that is on no machine (no `<edge>:/path` working
  directory) belongs to the first token that used it, but that map is kept only in memory
  (`Cloud::owners`). After the server restarts, the first token to name that agent gets it. The
  theorem holds within one run of the server.
- *An unknown role acts as an admin would.* `authorize` treats any role but `agent` as an operator,
  and checks owners only for the role `operator`. Roles are checked when a token is made, so no such
  token exists today, but the decision fails open rather than shut.
- *A pause is checked and done on two readings of the state.* `authorize` finds the agents that `id`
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

So from an empty table, every run of these steps keeps the invariant: State's claims, as the model
sees them, never hold a conflict between two live claims.

**Proved.** `bazel build //locktable` exits with 0, with no axioms. Refused on purpose: a check
without the liveness test, one that needs both claims exclusive, one where the human's lock
doesn't bind, one that compares families the wrong way round, and a loop that skips the last claim.

**Tested** (`src/locktable_test.rs`, `src/e2e_test.rs`):

- `rattle_copy_is_verbatim`: `blocks` is State's; `Held`, `keeps_out` and `admits` in the test are
  the ones Rattle proves.
- `the_model_is_states_table_and_the_invariant_holds`: 4,000 random steps over five agents (two
  sessions of one kind, a subagent, one session id under another kind), the human, the
  supervisor and an agent State hasn't seen, on serial files, code files, patterns over both and a
  resource that is no file. Claims go through State's `claim_bodies` and `commit_if`; releases,
  renewals of live leases and ticks through State's events. After every step the model's table is
  State's, claim for claim with its expiry; the model admits exactly what State grants; and the
  invariant holds. The run grants about 1,600 claims, refuses about 700, and has about 450 moments
  where two sessions share a code file, which is allowed. Changing the model's check, or the
  invariant, makes it fail.
- `a_lease_that_ran_out_is_not_revived_over_a_newer_claim` (ignored, it fails today): the gap below.

**What stays trusted.**

- That the model's step is State's: claims made only by `claim_bodies` (also for `lock.freeze`),
  and the table otherwise changed only by releases, the tick and renewals. The random test checks
  this for those paths; it is not proved.
- `same_family` as an equivalence: the model gives each agent a family, State compares two agents
  (`a == b`, or the same session family and kind). They agree while agents don't change family.
- `serial` and `is_operator`, which the model takes as facts of each claim.
- Rattle's trusted base, as for guarantee 0.

**Gaps found in State's code.**

- *A renewal can revive a lease that ran out.* A lease that ran out stays in the table until the
  next tick (every 5 s) and keeps out nobody. If another session takes the resource in that window,
  the old owner's next tool call renews its lease anyway (`hooks::renewals` doesn't check that the
  lease still lives), and two sessions hold one serial file. `renewal_keeps` needs the claim to be
  live, which is what `renewals` doesn't check; the ignored test shows it on State's own code.
- *`force` skips the check.* `lock.freeze` uses it so the human always gets the lock; the older
  claims stay, so the table can hold a conflict with the human's lock. In the cloud `authorize`
  strips `force` from agents' calls; on the local daemon nothing does, so an agent can pass
  `force: true` to `claim.acquire`.
- *Families can change.* A claim's family is read when it is checked. An agent first seen after
  it claimed, or one State doesn't know, is its own family; once known, it may share its session's.
- *`serial` reads `STATE_LOCKS`.* With `STATE_LOCKS=all` every lock binds; changing it while claims
  are held changes which pairs conflict.

## 3. Who hears of a change

**What it means.** When a session changes the public API of a file (an export, a route), State
tells the live sessions whose current work builds on it, once, and tells no one else. What
"builds on it" means is narrower than it sounds; the statement below is exact, and the gaps say
where it differs from the everyday reading.

**Where.** The reactor's `ContractChanged` arm (`src/reactor.rs`) gathers the files that depend on
the changed one (from the index, declared `depends_on`/`uses` edges, and the APIs it serves), finds
the agents on each (`agents_on`: who edits or reads it within the last two hours, claims it, or
plans to change it), keeps each agent's strongest link, and calls `contract_notice`, which decides
whether to tell. The two decisions are now [`routing.rs`](../src/routing.rs):
`offered_for_the_file` (who is offered the news through the changed file itself) and `tells` (the
checks that `contract_notice` makes first). The proof is in
[`guarantees/routing`](guarantees/routing).

**The exact statement** (tested on State, `src/routing_test.rs`). A change to `res` by `author`
tells an agent at that moment exactly when all of these hold:

- it isn't the author (the same agent id);
- it is a live session, or the human or the supervisor;
- it wasn't told of this change yet (a follow-up change by the same author, from the same copy,
  is the same change);
- its own copy of `res` doesn't already have the new export surface;
- it is linked to the change: it reads or edits (within two hours), claims, or plans to change a
  file that depends directly on `res`; or its strongest link to `res` itself is a read or a plan,
  where a claim beats an edit, which beats a read, which beats a plan.

Later, an agent that reads or edits `res` or a file that depends on it hears of a change from the
last two hours on that touch.

**Proved** (`bazel build //routing`, exit 0, no axioms):

| Statement | |
|---|---|
| `offered_for_the_file` | true exactly for a read and a plan |
| `tells` | true exactly when the recipient isn't the author, wasn't told yet, is live, and doesn't edit the changed file in the copy where it changed |
| `link_does_not_matter` | for every link the reactor offers, `tells` is the same as for any other: which link is picked as the strongest decides what the notice says, never whether the agent is told |

Refused on purpose: editors offered the news instead of planners, the author compared the wrong
way round, the "told already" check left out, and the check on the copy that doesn't ask whether
the link is the changed file.

**Tested** (`src/routing_test.rs`):

- `rattle_copy_is_verbatim`.
- `the_link_never_decides_who_is_told`: `link_does_not_matter` on every input.
- `state_tells_exactly_whom_the_statement_says`: 120 workspaces, each with seven sessions (some
  with a copy of their own, some ended) and the human, who read, edit, claim (also patterns such as
  `file:/r/*`) and plan to change the changed file, its three dependents and an unrelated file, in
  random order. The change goes through State's fold and reactor; the agents told are exactly those
  of the statement, about 400 of 1,900 checks. Then more work and a follow-up change by the same
  author: those told on their touches in between all touched the file or a dependent, and the
  follow-up tells exactly the statement's agents not told before. Each of three wrong statements
  (editors linked, copies not compared, claims on dependents ignored) fails it.

**What stays trusted.** `agents_on`, the index's dependents, and the diff of export surfaces that
decides whether a copy has the new version: the random test covers them, Rattle doesn't. The two
hour window and a change made from the recipient's own copy are not in the random test (every
touch there is recent; changes come from no copy).

**Gaps: where "exactly whom it affects" is not what State does.**

- *One step only.* Only files that depend on `res` directly count. A session working on a file
  that imports a file that imports `res` isn't told.
- *Who edits or claims the changed file isn't told at the change.* Only readers and planners of the
  file itself are. An editor hears on its next touch of the file (the late path); a session that
  only holds a claim on it, or that reads it and also claims it, never hears.
- *Time.* Reads and edits count for two hours; claims and plans with no time limit, and a claim
  counts even after it ran out, until the tick frees it.
- *The author's own subagents are told.* The author is compared by id, not by session family.
- *Ended sessions aren't told at the change.* One that resumes hears on its next touch of the file
  or a dependent, within two hours.
- *Performance.* With claims on broad patterns held by hundreds of agents in one workspace, the fold
  slows down sharply as notifications accumulate: one random run of 30 rounds in one workspace took
  186 s in a debug build. Not a correctness gap; noted for the follow-ups.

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
  too.

**What stays trusted.** The source check is a text search, not a proof: that `apply` calls only
the standard library's methods on containers, strings and options (the test lists the 36 it uses,
and fails on a new one), and that those are deterministic. serde's JSON round trip of the types,
which the test exercises but doesn't prove.

**Gaps found.**

- *One field isn't in the snapshot.* `State::released` (`#[serde(skip)]`) keeps up to 64 claims
  released recently, for the reactor of the step that released them. After recovery it holds only
  those released since the snapshot. Only the reactor reads it, and only for the claim released in
  the same step, so nothing anyone sees differs; but strictly the recovered state differs in that
  field.
- *An event that no longer decodes is skipped.* `decode` prints a line to stderr and replay goes on
  without the event (after a change of an event's shape, or a damaged row). The state then differs
  from the one the daemon had, deterministically.
- *One build.* The same log gives the same state with the same build of State. `apply` doesn't
  branch on an event's schema version `v`, so a newer build may fold an old log differently.
- *What is not in the log is lost on restart:* the agent-to-token bindings of guarantee 1 and the
  renewal throttle of the leases (`Engine::live`).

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
