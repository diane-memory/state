# Rattle: next steps

Where things stand on 2026-12-22: guarantees 0 to 3 and 5 to 11 are proved in Rattle on the
functions State runs (1 with who is reserved and which machine an agent is on; 2 for every step State takes on its lock table, a table read from a snapshot
included; 3 from how a session's work and claims link it to a file to who is told, and which
sessions are one family; 6 for every secret of the formats State knows, from the text's characters
to the bytes hidden; 10 for all of `words.rs`; 11 for the record
of a change and what an agent is told of one export); 4 (replay) is tested on a recorded log of each vintage. Every release reruns
the proofs (`tools/prove.sh`, `verified/PROVED`, the release workflow), and State's protocol is
written down in `spec/` with a conformance suite in `conformance/` that CI runs on both profiles.
The sixth round was released in v0.2.0; the seventh to tenth rounds (`REPORT.md`) go into `dev`
and out with the next release after v0.2.0. The steps below are in the order to take
them; each says what done looks like.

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

- **Guarantee 2:** done. The sixth round made the table a type whose only changes are the proved
  steps; the seventh made reading one from a snapshot a fifth step, `load`, that takes a table only
  if the proved steps could have built it (`loads`, `loaded_keeps`), and otherwise folds the log.
- **Guarantee 3:** done in the seventh round for the session family keys (`guarantees/families`,
  finding 22) and for the claims an agent holds (`holds` reads the lock table itself). Left, and
  staying tested: the index's import graph, which comes from parsing code in many languages; which
  agents the reactor asks (those that touched the file, hold a claim on it or stated a plan) and
  their touch times, plans and status, read from State's maps inside `agents_on`, which a verbatim
  copy can't bring into Rattle (State, `Engine` and the event types it reads are serde types behind
  a mutex), where the proof would add little over the routing test's 120 random workspaces.
- **Guarantee 4:** not provable while `apply` works on `BTreeMap`s and serde.
- **Guarantee 1:** done in the eighth round for `reserved` (a byte loop over the id's ASCII
  letters and digits, finding 23) and `edge_of` (`guarantees/identities`). Left, and staying
  tested: the glue in `authorize` (which agent a call speaks as, the bindings), for the reasons of
  guarantee 5 below. Not covered by design: letters of other scripts that look like Latin ones.

## 4. Prove more of State

Done in the fifth round (`REPORT.md`), guarantees 5 to 9: what an edge may push, secrets (a
property test: Rattle has no regular expressions), tasks, deadlocks and wake. What is left of them:

- **Secrets:** done. The sixth round made `redact` a scanner over bytes, proved to replace every
  secret of the 17 formats; the seventh proved `reading` and `hidden`, which turn characters into
  bytes and back, so the proof runs from the text's characters to the bytes hidden. Trusted:
  Rattle's contracts for `char_indices`, `is_whitespace` and `len_utf8`, and `from_utf8_lossy` at
  the end of `redact`. Decided on 2026-12-20: random-looking words are not judged across a key, so
  a key's name stays visible (`export OPENAI_API_KEY=[redacted]`); judging across it would differ
  from the regular expressions on fewer jumbled texts but hide the name with its key in 30% of
  real-looking lines.
- **Wake:** done in the sixth round: the request is its own event kind holding an `Operator`,
  which only a proved check makes. Where `agent.wake` sits stays a test over the source: it is a
  fact about which code calls what, which a theorem about a function's inputs and outputs doesn't
  state, and the `Operator` type already holds what matters.
- **Edge pushes and wake:** what `intake::admitted` and `edge::wakes_to_start` gather from State
  stays tested (looked at in the seventh round): it is a match over the 31 kinds of `Body`, a serde
  type, read through `Engine::read`, a closure over a mutex. Rattle has `BTreeMap` with contracts
  at the pinned commit, but not these types, so no verbatim copy can be made, and a rewritten one
  would leave the same gathering trusted. The one decision inside it, whose claim a renewal is,
  now compares the proved family keys. Done in the eighth round: the machine's prefix
  (`identities::machine`, `<edge>:/`), proved to agree with `edge_of` (finding 24), and the check
  on git facts, index entries, `manifest` and `files` (`push::on`, `push::describes`).

- **Another's words** (guarantee 10): done in the ninth round for `quote_to`, `line` and `name`. Left, and staying
  tested: that every place where State shows another's words calls them. A type would hold it, as
  `Operator` does for a wake: a field another agent wrote could be a `Said`, which only `words.rs`
  can turn into text. That touches every caller and every event type. The review of that same
  round found such places (finding 28), so this is the next step worth taking here. Not covered: characters that look like State's brackets, letters or
  quotes.

- **What was changed** (guarantee 11): done in the tenth round for the two lists of a record and for
  what an agent is told of one export. Left, and staying tested: with which event each line came and
  what was tried in between (`since`, `undone` in `ContractChange::after`), maps keyed by text that
  `news` reads to tell an agent only what came after what it knows. They could be proved the same way,
  over Rattle's `BTreeMap`; worth it if a false "you were told already" turns up. That an edit is
  reported as it was depends on parsing code in many languages and on git, and stays tested.

## 5. From guarantees to a standard (first version done)

`spec/` is State protocol 0.1: 175 numbered requirements, every method and event kind, JSON
Schemas; `conformance/` checks any server against it over HTTP, and CI runs it against State.
Left: a second implementation, or at least someone outside trying to build one from the
specification and the suite alone; and a version 0.2 that drops what 0.1 marks deprecated.

## 6. Upstream

Things Rattle lacked that cost us workarounds, worth reporting to its authors as feature requests
(not bug reports): `str::to_ascii_lowercase` (`reserved` is now a byte loop over
`u8::to_ascii_lowercase`, which Rattle has), and the UTF-8 invariant of `&str` arguments in a
function's goals. `BTreeMap` has contracts at the pinned
commit (`get`, `insert`, `iter`, `values`); what keeps State's fold and its gathering code out of
Rattle is serde and the mutex around State, not the map.
A short note on how State used Rattle may also be welcome as an example of outside use.
