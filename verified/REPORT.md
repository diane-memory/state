# Rattle experiment: report

Date: 2026-12-19 to 2026-12-20. Branch `claude/sad-ritchie-ccc91d` (the proof), this branch (the report).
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

- **It is two pure functions.** The path that grants a lock (RPC, the event log, storage, races
  between agents) is not proved. Say "State's lock conflict logic is formally proved", never
  "State is verified".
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

## Next

From one proved helper to a page of guarantees, each proved or tested, each with what stays trusted:

1. **Access isolation** (`Cloud::authorize`): an agent token can't act as the human or the
   supervisor, call operator methods or speak for another agent; an operator can't stop someone
   else's agent. Needs the decision pulled out into a pure function first.
2. **The lock table invariant**, over State's event fold (`State::apply`): after any sequence of
   events, no two different agents hold overlapping exclusive claims.
3. **"State tells exactly whom it affects"**: given the dependency graph, an agent is notified if and
   only if the change touches it.
4. **Replay is deterministic**: folding the same event log always gives the same state.

Then: the proved code becomes the code State runs (one dependency-free core module that both rustc
and Rattle accept), the proofs run in CI on every release, and the guarantees become a conformance
suite that any implementation of State's protocol can be checked against.
