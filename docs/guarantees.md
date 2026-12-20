# Guarantees, proved on the code that runs

State uses [Rattle](https://github.com/anthropics/rattle), Anthropic's verifying compiler, as a
proving engine for its own features. The rules that decide who holds a lock, who may act for whom
and who hears of a change are written as theorems, and Rattle proves them on State's source: the
same function bodies, character for character. A test in State fails if those bodies ever change
without the proof. Rattle went public on 2026-12-17; these proofs date from 2026-12-19 and 20.

State as a whole is not verified. A few small functions carry its most important decisions, and
those are proved; the code around them is tested.

| Guarantee | What it means for you | Status |
|---|---|---|
| Lock overlap | Two locks conflict exactly when some file is covered by both. No conflict is missed, and none is invented | Proved |
| Access isolation | An agent's token can't act as you, use your controls, or speak for another machine's agent | Proved; the code that gathers its inputs is tested |
| The lock table | Two sessions never both hold a lock that binds, such as a migration or a lockfile | Proved on a model of the lock table, which tests hold to State's own |
| Who hears of a change | When a file's API changes, State tells the agents working on that file or on files that import it, once | The decisions proved; the routing tested against an exact statement |
| Replay | The same event log always folds to the same state | Tested, not proved |

Every proved function also has no undefined behavior, never panics and always returns.

## Lock overlap

A lock is on a file or on a pattern ending in `*`. `patterns_overlap(a, b)` is true exactly when
there is a file that both `a` and `b` cover, and it gives the same answer with its arguments
swapped. These are State's two functions from `src/model.rs`, unchanged.

## Access isolation

In a shared workspace, a machine's agent token works only as that machine's agents. It can't
pause, wake or freeze, decide for the human, or manage tokens; it can't speak as the human or the
supervisor; and it can't speak for an agent that another token uses. A person's operator token
pauses or wakes only that person's agents, only an admin makes admin tokens, and a role State
doesn't know is refused.

The decision is a pure function, `access::decide`, that `Cloud::authorize` asks on every call.
Nine theorems about it are proved. A differential test checks `authorize` against its earlier
version on 6,000 random calls.

## The lock table

A lock binds on files git can't merge (migrations, lockfiles, generated and binary files), on
resources that aren't files, and on anything you froze. On ordinary code a lock only tells the
others who is working there. The theorem: after any sequence of claims, releases, renewals and
expiries, no two sessions of different families both hold a live binding lock on overlapping
resources. A lease that ran out is never renewed.

State's table lives in maps spread across the daemon, so the proof is about a model of it. The
check the model uses is State's own function, and a test runs the model next to State's real table
for 4,000 random steps and requires them to match.

## Who hears of a change

When a session changes a file's exports or routes, State tells each live session linked to that
file (it reads, edits, claims or plans to change it) or to a file that depends on it directly,
except the author and its own subagents. A claim links while it lives, a plan while its session is
active, and reads and edits for two hours. The decisions are proved; the whole routing is tested
in 120 random workspaces against that exact statement.

It reaches direct dependents only: a session on a file that imports a file that imports the
changed one is not told. If the change alters the middle file's API, that is a change of its own
and reaches it.

## Replay

State's state is the fold of its event log. The fold reads only the state and the event: no clock,
no environment, no randomness, no hash-ordered maps. A test checks that in the source and rebuilds
the state five ways after 1,500 random steps. A log recorded by an earlier build, with all 30 kinds
of event, is replayed on every test run, so a change that would fold old logs differently fails CI.
An event the daemon can't read is counted, reported at start and shown in the health check and on
the dashboard.

## What proving found

Proving these rules turned up twelve problems in State, all fixed before this page was written,
each with a test that failed before the fix:

- a lease that had run out could be renewed after another session took the file, so two sessions
  held one migration;
- a session holding a lock on a file wasn't told when another session changed that file's API;
- on the local daemon, an agent could skip the lock check with `force`;
- unreadable events were skipped on replay with one line on stderr, although the docs promised a
  loud failure;
- in the cloud, which token an agent belongs to was forgotten on restart;
- a role `authorize` didn't know would have acted as an admin;
- and six smaller ones: notices to the author's own subagents, plans that linked to changes
  forever, a pause checked on one reading of the state and done on another, the landing page
  promising more than the routing did, no check that new builds fold old logs the same way, and a
  fold that slowed down sharply with many broad locks (now 66 times faster on an 81,908-event log).

## What stays trusted

A Rattle proof ends where Rattle's own trust does: its front end, the AnTT proof checker, the
semantics and standard-library contracts it proves against, and its model of x86 and Linux. Rattle
is a research preview with known holes in that base; see its
[threat model](https://github.com/anthropics/rattle/blob/main/rattle/docs/THREAT_MODEL.md).

State itself is compiled by rustc, not Rattle. Its binary is tied to the proofs by tests: one checks
that the proved bodies are State's, and one checks that the Rust and Rattle builds give the same
answers on the same inputs.

## Check it yourself

`cargo test --release` runs the tests above, including the checks that the proved copies are
State's code; CI runs them on every commit. To rerun the proofs you need x86-64 Linux with 32 GB of
memory and a Rattle build (1 h 37 min on 24 cores). The steps, every theorem and its exact
statement are in [`verified/`](https://github.com/diane-memory/state/tree/main/verified) in the
repository: `GUARANTEES.md` has the full page, `REPORT.md` the story of how it was done.
