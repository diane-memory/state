# Rattle: next steps

Where things stand on 2026-12-20: guarantees 0 to 3 are proved in Rattle on the functions State
runs (2 for every step State takes on its lock table, 3 from how a session's work links it to a
file to who is told), and 4 is tested on a recorded log of each vintage. `main` has guarantees 0 to
3 as of the third round plus a public page, `docs/guarantees.md`, and a section on the landing page
("Features proved on the code that runs"); branch `rattle/gaps` has the fourth round. Nothing is
pushed yet. The steps below are in the order to take them; each says what done looks like.

## 1. Publish what is done

- Push `main`, roll the hosted server out (the landing section and `/docs/guarantees` go live with
  it), and check both pages on the public URL.
- A write-up for HN and X: State proved its lock, access and notification rules in Rattle three
  days after Rattle's release, on its own source. Lead with what the proofs mean for someone
  running many agents: two sessions never hold one migration, a machine's token can't act as
  another machine's agents or as the human, and whoever works on what a change touches is told.
  Then how: the functions State runs, copied character for character and checked by a test; the
  numbers (1 h 37 min bootstrap, 37 broken versions refused); and what stays trusted. Link
  `docs/guarantees.md` and `verified/REPORT.md`.
- One sentence in the Mozilla application, where it asks about approach or progress: an openly
  reproducible proof of the coordination rules fits trustworthy AI and the commons.
- Done when: the pages are live, the post is published, the application mentions it.

## 2. Keep the proofs true over time

`cargo test` in CI already fails if a proved function drifts from its Rattle copy, and it runs the
property tests and the recorded log. The proofs themselves are not rerun.

- Pin Rattle to commit `3237c14` in `verified/` and say so in the READMEs.
- Build Rattle once and keep `build/rattle` as an artifact keyed by that commit (a GitHub release
  asset on a private repository, or a cache on a self-hosted runner). GitHub's standard runners
  have 16 GB of memory; the bootstrap needs 32 GB, so it can't run there.
- A `prove` workflow, run by hand and required before a release: fetch the artifact, run
  `bazel build` for all four crates, fail on any open goal or axiom.
- Rerun everything when Rattle publishes a new commit worth taking; a Rattle upgrade can break a
  proof without State changing.
- Done when: a release can't be tagged without a green `prove` run on its commit.

## 3. What the current guarantees still leave

Done in the fourth round (`REPORT.md`): guarantee 2 on State's own steps, guarantee 3 from the
links on, the one-step rule kept on data, a recorded log per vintage, the reactor's open-conflict
lookup, and one rule for whether a token works. What is left, each tested and not proved:

- **Guarantee 2:** that State takes no steps on its table but the proved ones. The claims live in a
  `BTreeMap` inside `State`, and the steps are spread over `rpc`, the fold and the hooks. Moving the
  table into one type whose only methods are the proved functions would make it a matter of types.
- **Guarantee 3:** the index's import graph, which comes from parsing code in many languages, and
  State's records of touches, claims and plans that feed the proved functions.
- **Guarantee 4:** not provable while `apply` works on `BTreeMap`s and serde.

## 4. Prove more of State

Candidates, most valuable first; each is a pure decision State already makes or can be pulled out
into one:

1. **What an edge may push** (`edge::body_ok`): an edge never pushes events about another
   machine's agents or worktrees. This is the cloud's main trust boundary after `authorize`.
2. **Secrets never enter the log** (`secrets::redact`): for the patterns State knows, no matching
   secret survives redaction. Harder (it is pattern matching over text) but the most persuasive
   to a security reviewer. If Rattle can't do it, a property test with generated secrets.
3. **Tasks:** a claimed task is held by one agent at a time and is done at most once.
4. **Deadlocks:** two agents waiting on each other's locks are always told, and nobody else is.
5. **Wake:** an agent's CLI is restarted only on a request from the human or a supervisor.

Each one follows the same pattern as the first four: a pure function in State, a verbatim copy in
`verified/guarantees/<name>`, a specification written without reference to the code, property
tests in State, broken versions that must be refused, and an entry in `GUARANTEES.md` and
`docs/guarantees.md` with what stays trusted. Expect each to make a rule more exact than it was.

## 5. From guarantees to a standard

The long-term case for State, in the Mozilla application too, is an open standard for agents
sharing state, as Git is for code. A standard needs a specification other implementations can be
checked against.

- Write the protocol down: the events, the methods, what each one does to the state, in the
  language of the specifications in `verified/` rather than prose.
- Turn the guarantees and their property tests into a conformance suite that runs against any
  server speaking the protocol over HTTP.
- Done when: the suite runs against State's own server in CI, and someone could build a second
  implementation from the specification and the suite alone.

## 6. Upstream

Things Rattle lacked that cost us workarounds, worth reporting to its authors as feature requests
(not bug reports): `str::to_ascii_lowercase` (so `reserved` stays tested, not proved), the UTF-8
invariant of `&str` arguments in a function's goals, and collections (`BTreeMap`) with contracts.
A short note on how State used Rattle may also be welcome as an example of outside use.
