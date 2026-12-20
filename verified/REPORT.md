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

### Findings: what to fix or change in State

The full list, each with a concrete input, who it hurts, severity and a proposed fix, is the
[Findings section of `GUARANTEES.md`](GUARANTEES.md#findings-what-to-fix-or-change-in-state).
None was fixed in the second round; all are fixed in the third (below). The heaviest:

1. **F1, bug:** a lease that ran out is renewed after another session took the resource, so two
   sessions hold one migration or lockfile. An ignored test shows it. Fix: renew only live leases
   (one line).
2. **F2, bug:** a session that claims or edits a file isn't told when another session changes its
   API (a claim outranks a read, and claims aren't offered the news). Fix: offer it to every link
   to the file (S).
3. **F3, risk:** on the local daemon an agent can pass `force: true` and skip the lock check. Fix:
   strip it without the operator key (S).
4. **F4, wording and risk:** the docs promise a loud failure on unreadable events; replay skips them
   with a line on stderr. Fix: refuse to start, or show the count (S).
5. **F5, risk:** agent-to-token bindings in the cloud are lost on restart. Fix: persist them (M).

Then: the landing page's "everyone it concerns" against one step of dependents (F6), a role
`authorize` doesn't know failing open (F7), five smaller ones (F8 to F12) and three notes.

Two tests fail on this machine before and after the work, for a reason outside it: system git is
2.34, and `git merge-tree --write-tree` needs 2.38 (`e2e_test::a_branch_that_stops_merging_is_told_and_cleared`,
`trial::tests::finds_the_order_the_collisions_and_what_is_already_there`). Everything else passes.

## Third round: the findings fixed, the guarantees re-proved

On branch `rattle/fixes` (from `rattle/guarantees`; `origin/main` had not moved), one commit per
finding, F2 and F8 together. Each fix has a test that fails without it, except F6 (wording) and
F12 (a speed-up, measured). `cargo test` was run after every commit: everything passes but the two
tests that need git 2.38.

| | Fix | Commit |
|---|---|---|
| F1 | `locktable::renews` renews only a live lease; proved in Rattle | 0c1d1b5 |
| F2, F8 | every link to the changed file is offered the news but an edit in the copy where it changed; the author's whole session family is left out | 6be63e2 |
| F7 | `access::decide` refuses a role it doesn't know | 3ee5305 |
| F3 | the local daemon drops `force` and `by` without the operator key | 10b57b5 |
| F10 | `authorize` passes the agents it checked; a pause or wake acts on exactly those | 651b505 |
| F4 | skipped events are counted, logged at start, and shown in the health checks and on the dashboard; State still starts | 7244cce |
| F5 | agent-to-token bindings are stored and survive a restart | 5c9db43 |
| F6 | the landing page and the docs say who hears: those on what changed or on what depends on it directly | b101365 |
| F9 | a claim links while it lives, a plan while its session is active | 96995b4 |
| F11 | a recorded log of 380 events of all 30 kinds, and its state, replayed on every test run | d564f3c |
| F12 | an index of unacknowledged notifications; the fold of an 81,908-event log went from 6.26 s to 0.095 s (release build) | 25a845b |

**The guarantees now.**

- **0, lock overlap:** proved, unchanged.
- **1, access isolation:** proved, with the glue tested. Two new theorems: only operator and
  admin roles operate, and `UnknownRole` is given only to an unknown role. The three gaps
  (bindings, unknown roles, the pause read twice) are fixed.
- **2, the lock table:** proved over a model that is tested against State, with no known gap.
  The renewal rule is now State's own function, proved to renew only live leases, and the model
  test renews any lease by it, run out or not (about 120 turned down per run; the old rule fails
  at step 42). Agents can no longer pass `force`.
- **3, who hears of a change:** the decisions proved, the routing tested against an exact
  statement, which now includes everyone linked to the changed file, families, and the time
  rule. What it doesn't cover: one step of dependents, on purpose and now documented, and ended
  sessions, which hear when they resume.
- **4, replay:** tested, not proved, now also against a log recorded by an earlier build.

`bazel build //isolation //locktable //routing` and the locks crate (`//:locks //as_is //compare`)
exit with 0, with no axioms. 22 deliberately broken versions were refused: the 13 kept from the
second round and 9 new ones (3 for unknown roles, 2 for `renews`, 4 for the new routing rule).

**What surprised us.**

- Rattle found an overflow in `renews` that no test would: `expires - now` overflows for a clock
  before 1970. The contract now requires `now ≥ 0`, as State's
  clock always is.
- A `decide` that refuses every operator passed all the existing theorems: they say who must be
  refused, not who must be let in. A theorem that `UnknownRole` goes only to unknown roles closes
  that.
- With the new routing rule the old hand-written proof no longer fit, and Rattle's tactic proved
  the new contract alone; only the proof of `tells` stays by hand.
- The slow fold of the second round (186 s) was a debug build of a heavier test. In a release
  build the same kind of run took 12.8 s, half of it the quadratic `Notified`. What remains is the
  reactor's `ClaimAcquired` (3.1 s in that run), likely its scan of every conflict per overlapping
  claim; not fixed.
- The recorded log doesn't catch every change of `apply`: dropping the extension of a renewed
  lease goes unnoticed, because in the recording every renewal extends. It catches changed
  ownership and renamed events.

## Next

1. The reactor's `ClaimAcquired` looks up open conflicts by key with a scan of all conflicts; an
   index (as for notifications) would likely remove most of what is left of F12's cost. Measure
   it apart first.
2. Record a fresh replay log when an event's shape changes on purpose, as the test's doc says,
   and keep the old one as a second case.
3. The proved code becomes the code State runs (one dependency-free core module that both rustc
   and Rattle accept), the proofs run in CI on every release, and the guarantees become a
   conformance suite that any implementation of State's protocol can be checked against.
