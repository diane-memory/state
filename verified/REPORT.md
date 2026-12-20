# Rattle experiment: report

Date: 2026-12-19 to 2026-12-20. Branch `claude/sad-ritchie-ccc91d` (the lock proof), then
`rattle/guarantees` (this report and four more guarantees, [below](#second-round-four-guarantees)).
Nothing here is merged into `main` or pushed.

## Why

Two reasons, in this order:

1. **An experiment.** Anthropic released [Rattle](https://github.com/anthropics/rattle) on
   2026-12-17: a verifying compiler for a Rust dialect. Could it prove something real about State, on
   State's own code, in a day?
2. **Something to show.** A claim that anyone can check is worth more to State's users, to a
   security review and to the Mozilla Fellowship application than a claim they have to take on trust.

Porting State to Rattle was ruled out first: Rattle has no package manager, no procedural macros
and no way to start a process, so tokio, axum, SQLite, serde and git are all out of reach, and it
would not be faster. Only pure functions that State's decisions rest on can be proved.

## What was done

1. Rattle's compiler was bootstrapped on this machine (x86-64 Linux, 24 cores, 125 GB): **1 h 37 min**,
   not the 4–6 h the docs give for 12 cores. The build ran at the lowest CPU and disk priority.
2. State's two lock functions, `claim_covers` and `patterns_overlap` (`src/model.rs`), were copied
   **character for character** into a Rattle crate, `verified/locks/`. No rewrite was needed: Rattle's
   standard library has contracts for `strip_suffix`, `starts_with` and `==` on `&str`.
3. What a claim covers and when two claims overlap were written as a specification independent of
   the code (`specs/Lib.antt`), and the functions were given contracts that say they match it.
4. The proofs were written in AnTT (`proofs/`): one lemma on prefixes and the four cases of
   `patterns_overlap`, both directions.
5. State got a test file, `src/locks_test.rs`, that ties the product to the proof (see below).

## What came out

`bazel build //:locks //as_is //compare` under Rattle exits with 0: every proof checks and no axiom
is used. Proved:

| | Theorem | What it means for State |
|---|---|---|
| 0 | `claim_covers` is exactly the specification of "a claim covers a file" | A lock covers what its pattern says, nothing more or less |
| 1 | `patterns_overlap(a, b)` ⟺ some file is covered by both `a` and `b` | No missed conflict: two agents can't both hold exclusive locks on one file. No invented conflict: an agent is never refused for nothing |
| 2 | `patterns_overlap(a, b) == patterns_overlap(b, a)` | Who asked first does not change the answer |
| 3 | No undefined behavior, no panic, always terminates, for every input | The check can't crash the daemon or hang it |

Deliberately broken versions (`||` → `&&`, swapped `starts_with` arguments, `==` → `!=`) were each
refused by the build, as they should be.

State's side, `cargo test locks`:

- `rattle_copy_is_verbatim`: the proved bodies are State's bodies. If someone changes the functions
  in `src/model.rs`, this fails, so the claim can't silently go stale.
- `theorems_hold_exhaustively`: theorems 1 and 2 on all 116,281 pairs of strings up to 4 characters
  over `a`, `b`, `/`, `*`.
- `theorems_hold_on_random_strings`: 20,000 random pairs up to 12 characters, with a two-byte `é`.
- `edge_cases`: `*`, the empty string, a resource that ends in `*`.
- `rattle_agrees_with_rust` (needs the Rattle executable): Rust and Rattle builds give the same answers
  on 17,225 inputs.

Speed, measured once (not a goal): 2,000,000 lines through the same program built by rustc and by
Rattle, identical output, 0.13 s and 0.09–0.10 s. Parity at least.

## What it does not show

- **It is pure functions.** In the first round, two; after the second, the decisions of four
  guarantees. The paths around them (RPC, the event log, storage, races between agents) are tested,
  not proved. Say "State's lock conflict logic is formally proved", never "State is verified".
- **State is compiled by rustc, not Rattle.** What ties State's binary to the proof is a test that
  the source is the same and a test that both builds answer the same, not a proof.
- **Rattle's trusted base**: its front end (with known bugs), the AnTT checker, the semantics and
  standard-library contracts, and its x86/Linux model. Rattle is a research preview; see its
  [threat model](https://github.com/anthropics/rattle/blob/main/rattle/docs/THREAT_MODEL.md).
- A skeptic will say the functions are trivial. True: the point is that proving a core invariant of
  State is now cheap, and the harder ones are next.

## How to use it

- A line on the landing page, next to "100 agents, under 10 ms": "Lock conflict logic formally proved
  in Rattle", linking to `verified/locks/README.md`.
- A write-up: an early outside use of Rattle, three days after its release, with the honest limits.
- The Mozilla application: an openly reproducible proof fits trustworthy AI and the commons.
- All of these need `verified/locks/` and `src/locks_test.rs` merged into `main` and pushed first,
  so the links work.

## Second round: four guarantees

On 2026-12-20, 08:05 to 09:00 CET, the four guarantees of the first plan were taken on, one commit
each, on branch `rattle/guarantees`. Each has its page entry in [`GUARANTEES.md`](GUARANTEES.md):
what it means for users, the exact statement, what is proved, what is tested, what stays trusted,
and the gaps found. The proofs are in [`guarantees/`](guarantees); `bazel build //isolation
//locktable //routing` there exits with 0, with no axioms.

| | Guarantee | Result | How |
|---|---|---|---|
| 1 | Access isolation | **Proved** (the decision), the glue tested | `Cloud::authorize` now asks a pure `access::decide`; seven theorems in Rattle; 336,960 exhaustive cases; 6,000 random calls answered as by the old code |
| 2 | The lock table | **Partly**: proved over a model, the model tested against State | `blocks` (pulled out of `claim.acquire`) proved; the invariant proved for every step of a list model (admit, time, release or tick, renewal of a live lease); 4,000 random steps where the model is State's table |
| 3 | Who hears of a change | **Partly**: the decisions proved, the routing tested | `routing::tells` and `offered_for_the_file` proved, and that the link picked never decides who is told; the whole routing tested against an exact statement in 120 random workspaces |
| 4 | Deterministic replay | **Tested only** | `apply` checked for clock, environment, randomness and hash order; a 3,000-event workload rebuilt five ways, each equal to the live state |

Every refactor of product code only pulls out a pure function and leaves behavior as it was
(`access::decide`, `locktable::blocks` with `rpc::claim_bodies`, `routing::tells` and
`offered_for_the_file`); the first is checked against a verbatim copy of the old code. Deliberately
broken versions were refused by Rattle in every crate: 5 for isolation, 5 for the lock table, 4 for
routing; and the tests fail on wrong statements and on a clock read planted in `apply`.

### Gaps found in State's code

None of these was fixed: the work only pulled out pure functions. In order of weight:

1. **A renewal can revive a lease that ran out** after another session took the resource, before the
   tick (every 5 s) frees it: then two sessions hold one migration or lockfile. `hooks::renewals`
   doesn't check that the lease still lives. Shown on State's code by an ignored test,
   `a_lease_that_ran_out_is_not_revived_over_a_newer_claim`.
2. **On the local daemon an agent can pass `force: true` to `claim.acquire`** and skip the lock
   check; the cloud strips it, the local daemon doesn't.
3. **Agent-to-token bindings live only in memory** (`Cloud::owners`): after a restart, the first
   token to name an agent with no machine gets it.
4. **A role other than agent, operator or admin would act as an admin** in `authorize` (fails open).
   No such token can be made today.
5. **A pause is checked and done on two readings of the state** (`authorize`, then `rpc`).
6. **"Exactly whom it affects" is narrower than it sounds:** one step of dependents only; editors
   and claimers of the changed file aren't told at the change (editors hear on their next touch,
   claimers never); reads count for two hours, claims and plans forever, expired claims until the
   tick; the author's own subagents are told.
7. **Replay:** `State::released` isn't in snapshots (harmless today); an event that no longer
   decodes is skipped with a line on stderr; a newer build may fold an old log differently.
8. **Performance**, not correctness: one workspace with claims on broad patterns held by hundreds of
   agents slows down sharply as notifications accumulate (186 s for 30 random rounds in a debug
   build; the test now uses a fresh workspace per round).

Two tests fail on this machine before and after the work, for a reason outside it: system git is
2.34, and `git merge-tree --write-tree` needs 2.38 (`e2e_test::a_branch_that_stops_merging_is_told_and_cleared`,
`trial::tests::finds_the_order_the_collisions_and_what_is_already_there`). Everything else passes.

## Next

1. Fix the renewal gap: `renewals` should renew only a lease that still lives (or that nobody took
   over), then turn the ignored test on. Then strip `force` from agents' calls on the local daemon.
2. Persist the agent-to-token bindings, and make `authorize` fail shut on an unknown role.
3. Decide whether a session that edits or claims a file should hear of a change to it at once, and
   whether dependents two steps away should; then widen the statement of guarantee 3 and its test.
4. The proved code becomes the code State runs (one dependency-free core module that both rustc
   and Rattle accept), the proofs run in CI on every release, and the guarantees become a
   conformance suite that any implementation of State's protocol can be checked against.
