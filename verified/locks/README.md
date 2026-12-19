# State's lock overlap logic, formally proved in Rattle

State lets AI coding agents take claims on files or on path patterns that end in `*`, and it refuses
an exclusive claim that overlaps someone else's. Whether two claims overlap is decided by two small
functions in [`src/model.rs`](../../src/model.rs), `claim_covers` and `patterns_overlap`. This folder
proves, in [Rattle](https://github.com/anthropics/rattle), that they decide it exactly. It does not
verify State as a whole: State's lock conflict logic is formally proved, and nothing else is.

**Result (2026-12-19):** `bazel build //:locks //as_is //compare` exits with 0 under Rattle commit
`3237c14` (2026-12-17), with a compiler bootstrapped on this machine (`build/rattle`, SHA-256
`f33002fb…47e0`). Every proof checked, no axiom was used, and the comparison program got its verdict.

## What is proved

The two functions, with State's bodies character for character (State's test
`rattle_copy_is_verbatim` fails if they ever differ):

```rust
pub fn claim_covers(pattern: &str, resource: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        resource.starts_with(prefix)
    } else {
        pattern == resource
    }
}

pub fn patterns_overlap(a: &str, b: &str) -> bool {
    let pa = a.strip_suffix('*');
    let pb = b.strip_suffix('*');
    match (pa, pb) {
        (None, None) => a == b,
        (Some(p), None) => b.starts_with(p),
        (None, Some(p)) => a.starts_with(p),
        (Some(p), Some(q)) => p.starts_with(q) || q.starts_with(p),
    }
}
```

Contracts see a `&str` as the list of its UTF-8 bytes. `*` is the byte 42; it is ASCII, so it is
never part of a longer character. What a claim covers is defined in [`specs/Lib.antt`](specs/Lib.antt),
without reference to the code:

```antt
-- A pattern that ends in `*` covers every resource that starts with what comes before the `*`.
-- Any other pattern covers only the resource that is the same string.
Covers pattern resource =
    ((prefix rest : List ℕ) × (pattern ≡ prefix ++ [ 42 ]) × (resource ≡ prefix ++ rest))
    ⊎ (((prefix : List ℕ) → pattern ≢ prefix ++ [ 42 ]) × (pattern ≡ resource))

-- Two claims overlap when some resource is covered by both.
Overlap a b = (resource : List ℕ) × Covers a resource × Covers b resource
```

The theorems are contracts in [`src/lib.rt`](src/lib.rt), which every build proves:

| | Statement | Where |
|---|---|---|
| 0 | `claim_covers(p, r)` is true exactly when `Covers p r` | `claim_covers`'s `ensures` |
| 1 | `patterns_overlap(a, b)` is true exactly when `Overlap a b`, that is `∃ r. claim_covers(a, r) ∧ claim_covers(b, r)` | `patterns_overlap`'s `ensures` |
| 2 | `patterns_overlap(a, b) == patterns_overlap(b, a)`, for all `a`, `b` | `overlap_is_symmetric`'s `ensures { result ≡ true }` |
| 3 | No undefined behavior, no panic, and termination, for every input | `#[total]` on each function, and a proved build |

Theorem 1 in both directions:

- **No missed conflict** (⇐): if both claims cover some resource, `patterns_overlap` says so. Two
  agents can't both hold exclusive locks that cover the same file.
- **No invented conflict** (⇒): if `patterns_overlap` says yes, there is a resource that both cover.
  The proof's witness is one of `a` and `b`, or what comes before the `*` of one of them.

The resource `r` ranges over all byte strings, valid UTF-8 or not. For ⇐ that is stronger than
needed. For ⇒ it means the contract doesn't itself say that the witness is valid UTF-8. The
witnesses that the proof uses (listed above) are valid whenever `a` and `b` are, since cutting off a
final ASCII byte leaves valid UTF-8, but that step is argued here, not checked: Rattle's goals don't
give a function the UTF-8 invariant of its `&str` arguments, only their length bounds, so proving it
would mean changing the bodies.

The edge cases hold because the theorem is about the functions as they are: `*` has the empty prefix
and covers every resource, the empty pattern covers only the empty resource, and a resource that
itself ends in `*` is an ordinary name.

## How the proof goes

[`proofs/Covering.antt`](proofs/Covering.antt) has the mathematics, over lists: one lemma on
prefixes (if a list starts with both `p` and `q`, one of `p` and `q` starts with the other), and both
directions of each of the four cases of `patterns_overlap` (each side ends in `*` or not).
[`proofs/Lib.antt`](proofs/Lib.antt) connects those lemmas to the goals that Rattle generates from
the code and from the standard library's contracts for `str::strip_suffix`, `str::starts_with` and
`==` on `&str`. Rattle's default tactic proves `overlap_is_symmetric` from `patterns_overlap`'s
contract by itself, and the memory-safety and termination goals of all three functions too.

## How it ties to State

[`src/locks_test.rs`](../../src/locks_test.rs) in State:

- `rattle_copy_is_verbatim`: the bodies in `src/lib.rt` are those of `src/model.rs`.
- `theorems_hold_exhaustively`: theorems 1 and 2 on every pair of strings up to 4 characters over
  `a`, `b`, `/`, `*` (116,281 pairs), against every resource of that size. For these inputs the
  witness is no longer than the patterns, so this decides `∃ r` exactly.
- `theorems_hold_on_random_strings`: 20,000 random pairs up to 12 characters, with the two-byte `é`.
- `edge_cases`: `*`, the empty string, a resource that ends in `*`, and their neighbours.
- `rattle_agrees_with_rust` (ignored unless asked for): runs the Rattle executable from
  [`compare/`](compare) on 17,225 inputs and checks that it answers as the Rust code does.

Breaking the code on purpose makes the build fail, as it should: `||` turned into `&&` in the
two-pattern case, `starts_with` with its arguments swapped in `claim_covers`, and `==` turned into
`!=` in `overlap_is_symmetric` were each refused.

## Speed

Not a goal, but measured once: the same program (read `a<TAB>b` lines, print both answers) built by
rustc 1.100.1 at `opt-level = 3` and by Rattle at O3, on 2,000,000 random lines (38 MB), on this
x86-64 machine. Their outputs were identical. Five runs each: Rust 0.13 s, Rattle 0.09 to 0.10 s,
with 45 MB and 75 MB of peak memory. This times reading, UTF-8 checking and printing as well as the
two functions, so it shows parity at least; it doesn't show that Rattle is faster in general.

## Reproducing it

You need x86-64 Linux with AVX2, 32 GiB of memory, about 10 GB of disk, gcc, rustup, and
[Bazelisk](https://github.com/bazelbuild/bazelisk) installed as `bazel`.

```sh
git clone https://github.com/anthropics/rattle ~/rattle-work/rattle
cd ~/rattle-work/rattle/antt && rustup target add x86_64-unknown-linux-musl
cd ../rattle && ./bootstrap.sh        # 1 h 37 min on 24 cores here; Rattle says 4–6 h on 12
```

Then, in this folder:

```sh
cp user.bazelrc.example user.bazelrc  # and point it at ~/rattle-work/rattle/rattle
bazel build //:locks //as_is //compare
```

Exit status 0 means every proof checked. `bazel run //:locks.dev` rechecks only what changed, for
work on the proofs, and gives no verdict.

The comparison, from State's root:

```sh
STATE_RATTLE_LOCKS=verified/locks/bazel-bin/compare/compare cargo test rattle_agrees -- --ignored
```

## What stays trusted

A Rattle proof is about the program's MIR, the compiler's intermediate code, and ends at a model of
x86 and Linux. These are trusted, not proved (see Rattle's
[threat model](https://github.com/anthropics/rattle/blob/main/rattle/docs/THREAT_MODEL.md)):

- **Rattle's front end**, which lowers source and contracts to MIR. It has known bugs.
- **AnTT**, the proof checker: its kernel, elaborator and cache.
- **The definitions**: the semantics of MIR, the program logic, and the standard library's contracts
  for `strip_suffix`, `starts_with` and `==` on `&str`, which this proof relies on.
- **The x86 and Linux model**, which is tested against real machines, not proved to match them.
- **The `rattle` executable and its bootstrap**, Bazel, and the build rules.
- **This folder's `specs/Lib.antt`**: the proof shows the code meets `Covers` and `Overlap`; read
  them to see that they say what you want.
- **State's Rust build**: State is compiled by rustc, not Rattle. What ties State's binary to the
  proof is that the source is the same (checked by a test) and that the two compilers answer the same
  on the comparison inputs (checked by a test), not a proof.

Rattle is a research preview with known holes in its trusted base; this result is as strong as that.

## Where the plan was off

- Rattle is one repository: `antt/` and `x86-model/` come with `rattle/`, so there is nothing else to clone.
- No rewrite over `&[u8]` was needed: the standard library has functional contracts for
  `str::strip_suffix` with a `char`, `str::starts_with` with a `&str`, and `==` on `&str`, so the
  proof is over State's own `&str` code.
- Rattle doesn't print "proved". A proved build prints nothing but its axioms (none here) and is
  judged by its exit status.
- The bootstrap took 1 h 37 min, not 4–6 h.
- Theorem 2 is a function of its own (`overlap_is_symmetric`), since a contract speaks of one call.

## Layout

| Path | Contents |
|---|---|
| `src/lib.rt` | The two functions and `overlap_is_symmetric`, with their contracts |
| `specs/Lib.antt` | `Covers` and `Overlap` |
| `proofs/` | The proofs |
| `as_is/` | The two functions exactly as in State, in Rattle's Rust dialect with no contracts: memory safety alone |
| `compare/` | A program for State's comparison test |
| `PLAN.md` | The plan this was built from |
