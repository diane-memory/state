# What State guarantees, and how we know

Each guarantee below says what it means for someone using State, the exact statement, whether it is
proved in [Rattle](https://github.com/anthropics/rattle) or only tested, and what stays trusted. A
proved statement is about State's own code: the Rattle copy has the same function bodies, character
for character, and a test in State fails if they ever differ. This page does not claim that State is
verified as a whole: it lists which parts of its logic are formally proved, and which are tested.

| | Guarantee | Status |
|---|---|---|
| 0 | [Two claims conflict exactly when some file is covered by both](#0-lock-overlap) | Proved |
| 1 | [Tokens can't act beyond their role](#1-access-isolation) | Proved, with the glue around it tested |
| 2 | [No two sessions hold one lock that binds](#2-the-lock-table) | Partly: proved over a model that is tested against State; one gap |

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

## Building the proofs

You need what [`locks/README.md`](locks/README.md#reproducing-it) lists: a Rattle checkout,
bootstrapped. Then:

```sh
cd verified/guarantees
cp user.bazelrc.example user.bazelrc   # and point it at your rattle/rattle
bazel build //isolation //locktable
```

Exit status 0 means every proof checked. `bazel run //isolation:isolation.dev` (or `//locktable:locktable.dev`) rechecks only what
changed and gives no verdict.
