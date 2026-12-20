# Rattle: a formal proof of State's lock overlap logic

Status: plan, nothing built yet. Branch `rattle/verified-locks`; do not merge into `main` without the owner's decision.

## Goal

An experiment, and something to show: prove in [Rattle](https://github.com/anthropics/rattle) that

> **State never grants two agents exclusive locks that cover the same file.**

This is not a port of State. Rattle has no package manager (so no tokio, axum, rusqlite, serde, rustls, tree-sitter), no procedural macros, and its standard library cannot start a process (so no git). Only the two pure functions that locks rest on are verified.

Do not expect speed. Rattle aims for an O3 backend on par with LLVM, not faster, and State's latency is SQLite, git and HTTP anyway.

## State: what is verified

Agents take claims on files or path patterns. An exclusive claim is refused when it overlaps someone else's. Both functions are in `src/model.rs` (lines 676–693):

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

Where they decide something (this is what makes the theorem matter):

- `src/rpc.rs:922`: granting a claim; `patterns_overlap` keeps out others' exclusive claims.
- `src/model.rs:1029` (`blocking_claim_for`): `claim_covers` decides whether another's lock stops an edit.
- `src/reactor.rs:366`: a conflict between two claims.

## Theorems

1. **Overlap is exact** (the main one):
   `patterns_overlap(a, b) ⟺ ∃ r. claim_covers(a, r) ∧ claim_covers(b, r)`
   - ⇐ no missed conflict: if both claims cover some file, the overlap is found.
   - ⇒ no invented conflict: the witness `r` is the longer of the two prefixes, or the exact string.
2. **Symmetry**: `patterns_overlap(a, b) = patterns_overlap(b, a)`.
3. **Memory safety, no undefined behavior** for both functions. Rattle's Rust dialect gives this without handwritten proofs.

Proof sketch: four cases (each side has a trailing `*` or not). One lemma on prefixes: if `r` starts with both `p` and `q`, one of `p`, `q` is a prefix of the other. The other direction is direct.

Edge cases the theorem must survive (it states the functions as they are, so it holds; tests should show it): the pattern `*` (empty prefix, covers everything), empty strings, a resource that itself ends in `*`.

## Rattle: what to know

- Repository: https://github.com/anthropics/rattle (research preview, released 2026-12-17), folder `rattle/`.
- **Give the agent the two skills in the repository's top-level `skills/` folder.** They are written for models working with Rattle and AnTT.
- Read: `rattle/README.md`, `rattle/docs/GUIDE.md` (especially "What is missing"), `rattle/docs/BY_HAND.md` (handwritten proofs), `rattle/tests/dialect/README.md` (the Rust dialect), `rattle/tests/outside` (using Rattle from your own Bazel module), `antt/docs/primer.md` (the contract language).
- Contract syntax: copy from real examples such as `rattle/tests/programs/vec/vec/src/lib.rt`; do not guess it.
- Machine: x86-64 Linux with AVX2, 32 GiB of memory for the bootstrap, about 10 GB of disk, gcc, Bazelisk installed as `bazel`, rustup, Bash 4.4+, coreutils 8.31+, and `../x86-model` next to `rattle/`. It does not run on macOS, and its executables are Linux ELF only.
- Build the compiler: `(cd ../antt && rustup target add x86_64-unknown-linux-musl)`, then `./bootstrap.sh` in `rattle/`. It takes 4–6 hours on 12 cores and can be silent for an hour; run it in the background with a log. The result is `build/rattle`.
- Smoke test: `echo hello | bazel run //tests/programs/cat`.
- Fast iteration without proofs: `rattle build --unproved …` (example in `rattle/README.md`).

## Steps

1. **Bootstrap Rattle** in the background. Do steps 2 and 5 meanwhile.
2. **A crate of its own**, `verified/locks/` on this branch: both functions copied verbatim into `src/lib.rs`, and a Bazel module modelled on `tests/outside`.
3. **Memory safety for free**: build the `.rs` file with Rattle, with proofs, and get its verdict.
4. **Functional contracts**: rename to `.rt`, add `ensures` for theorems 1 and 2, plus the prefix lemma if needed. If the library has no functional contracts for `&str` and `starts_with` (the guide warns most of it has none yet), rewrite over `&[u8]` with a byte-wise `starts_with`; the functions mean the same.
5. **Tie it to the product**: a Rust property test in State that checks theorems 1 and 2 on random strings over a small alphabet (`a`, `b`, `/`, `*`), and compares the Rust and Rattle versions on the same inputs (dump inputs and outputs to a file, compare). This shows the code in the product is the code that was proved.
6. **Micro-benchmark (optional)**: both versions on the same x86 machine, millions of calls. Expect parity; record the numbers as they are.

## Done when

- Rattle reports "proved" for the crate, with theorems 1–3.
- The property test in State passes, with no Rust/Rattle mismatch on the input set.
- `verified/locks/README.md` says what is proved, the exact statement, how to reproduce it, and what stays trusted (Rattle's front end, AnTT, the x86/Linux model).

## How to talk about it

- Say "State's lock conflict logic is formally proved", never "State is verified".
- Rattle is a research preview with known holes in its trusted base: point to its threat model (`rattle/docs/THREAT_MODEL.md`) rather than promise an absolute guarantee.
- The repository is English only: code, comments, README, commit messages.
