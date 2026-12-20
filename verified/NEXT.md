# Rattle: next steps

Where things stand on 2026-12-20: guarantees 0 to 3 and 5 to 9 are proved in Rattle on the
functions State runs (2 for every step State takes on its lock table, 3 from how a session's work
links it to a file to who is told, 6 for every secret of the formats State knows); 4 (replay) is
tested on a recorded log of each vintage. Every release reruns the proofs (`tools/prove.sh`,
`verified/PROVED`, the release workflow), and State's protocol is written down in `spec/` with a
conformance suite in `conformance/` that CI runs on both profiles. The sixth round (the lock table
as its own type, secret redaction, wake as its own event kind) is on branch `rattle/sixth`, for a
pull request into `dev`. The steps below are in the order to take them; each says what done looks
like.

## 1. Publish what is done

- Push `main`, roll the hosted server out (the landing section and `/docs/guarantees` go live with
  it), and check both pages on the public URL.
- A write-up for HN and X: State proved its lock, access and notification rules in Rattle three
  days after Rattle's release, on its own source. Lead with what the proofs mean for someone
  running many agents: two sessions never hold one migration, a machine's token can't act as
  another machine's agents or as the human, and whoever works on what a change touches is told.
  Then how: the functions State runs, copied character for character and checked by a test; the
  broken versions refused; the release gate; and what stays trusted. Link `docs/guarantees.md`
  and `verified/REPORT.md`; `verified/FINDINGS.md` is the material for a second post on what
  proving found.
- One sentence in the Mozilla application, where it asks about approach or progress: an openly
  reproducible proof of the coordination rules fits trustworthy AI and the commons.
- Done when: the pages are live, the post is published, the application mentions it.

## 2. Keep the proofs true over time (done)

Rattle is pinned in `verified/RATTLE`; `tools/prove.sh` rebuilds every crate, refuses axioms and
writes `verified/PROVED`; a pull request into `main` and the release workflow refuse sources whose
proofs weren't rerun (RELEASING.md). GitHub's runners can't run Rattle (32 GB to bootstrap), so the
rerun happens on an x86-64 Linux machine. Left: rerun everything when Rattle publishes a commit
worth taking.

## 3. What the current guarantees still leave

Done in the fourth round (`REPORT.md`): guarantee 2 on State's own steps, guarantee 3 from the
links on, the one-step rule kept on data, a recorded log per vintage, the reactor's open-conflict
lookup, and one rule for whether a token works. What is left, each tested and not proved:

- **Guarantee 2:** done in the sixth round: the table is a type whose only changes are the proved
  steps. Left: a table loaded from a snapshot is taken as it is.
- **Guarantee 3:** the index's import graph, which comes from parsing code in many languages, and
  State's records of touches, claims and plans that feed the proved functions.
- **Guarantee 4:** not provable while `apply` works on `BTreeMap`s and serde.

## 4. Prove more of State

Done in the fifth round (`REPORT.md`), guarantees 5 to 9: what an edge may push, secrets (a
property test: Rattle has no regular expressions), tasks, deadlocks and wake. What is left of them:

- **Secrets:** done in the sixth round: `redact` is a scanner over bytes, proved to replace every
  secret of the 17 formats. Left: `reading` and `hidden`, which turn characters into bytes and
  back, tested on every Unicode character. Decided on 2026-12-20: random-looking words are not
  judged across a key, so a key's name stays visible (`export OPENAI_API_KEY=[redacted]`); judging
  across it would differ from the regular expressions on fewer jumbled texts but hide the name
  with its key in 30% of real-looking lines.
- **Wake:** done in the sixth round: the request is its own event kind holding an `Operator`,
  which only a proved check makes; what is left is where `agent.wake` sits, a test over the source.
- **Edge pushes and wake:** what `edge::admitted` and `edge::wakes_to_start` gather from State
  stays tested, not proved.

## 5. From guarantees to a standard (first version done)

`spec/` is State protocol 0.1: 130 numbered requirements, every method and event kind, JSON
Schemas; `conformance/` checks any server against it over HTTP, and CI runs it against State.
Left: a second implementation, or at least someone outside trying to build one from the
specification and the suite alone; and a version 0.2 that drops what 0.1 marks deprecated.

## 6. Upstream

Things Rattle lacked that cost us workarounds, worth reporting to its authors as feature requests
(not bug reports): `str::to_ascii_lowercase` (so `reserved` stays tested, not proved), the UTF-8
invariant of `&str` arguments in a function's goals, and collections (`BTreeMap`) with contracts.
A short note on how State used Rattle may also be welcome as an example of outside use.
