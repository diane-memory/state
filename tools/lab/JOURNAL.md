# Lab journal

Short notes on every run of agents against State, written as it happens, as material for field
studies. One entry per question. Numbers come from scorecards and event logs. Raw transcripts are
kept outside the repository, one folder per date.

An entry: **asked** (the question), **ran** (agents, models, runs per arm), **got** (numbers),
**why** (the cause in the code), **now** (what changed; the after number once it is measured).
Say when a sample is too small to conclude from. A run where State does not help is an entry too.

## 2026-12-21: do State's tool calls reach the right session?

- **Asked:** four Claude Code sessions in one checkout; is each `state_*` call credited to the
  session that made it?
- **Ran:** 4 Haiku 5.5, real hooks and MCP servers, 20 checked calls, one run per build
  (`cases/whose_calls.py`).
- **Got:** 0.3.0 credited 16 of 20 to the wrong session.
- **Why:** the MCP server knows only its kind and folder; State took the session seen last.
- **Now:** hooks and server name the agent process both came from. 0 of 20 wrong, then 98 of 98
  right in the one-folder runs (fb51837).

## 2026-12-21: wave 1, eight kinds of teams and eight audits

Build: 0.3.0 plus fb51837. Sixteen researchers (14 Opus 5.6, 2 Sonnet) ran the teams or read the
code; the teams were Haiku 5.5 and Gemini 3.8 Flash. 178 findings. API cost about $4.5 for Haiku
and $5.3 for Gemini. Samples are small: read directions, not percentages.

| Team | With State | Without | Runs per arm |
|---|---|---|---|
| 5 sessions in one folder, 12 tasks | 12/12 tasks, 73 s, $0.095 | 12/12, 107 s, $0.108 | 3 |
| 6 long branches, merged at the end | 8/24 checks | 8/24 | 4 |
| Relay: a session is killed, a new one goes on | all 8 steps in 2 of 5 runs | 3 of 4 | 4 to 5 |
| Planner, builder, reviewer, fixer | 8/10 checks | 10/10 (a notes file) | 3 |
| 3 Haiku and 2 Gemini | 12/26 and 13/26 checks | 19/26 and 13/26 | 2, most Gemini agents out of budget |
| Two leads with subagents | 9/9 checks | 9/9 | 5 and 4 |
| 6 researchers, no code | score 36 | 54 (a notes file) | 1 |
| 12 agents, contracts case | 31/64 checks at $0.12 each | not run | 1, one task ran out of budget |

What we learned, team by team:

- **Relay.** A killed session looked `[active]` for 921 s. Successors read that and stopped: "claude ·
  shop #1" was working on it. Task notes were shown neither in the list nor on claim. The fixer
  wrote: *"I couldn't fix the findings because I can't see them."*
- **One folder.** Atomic claims prevented double work (32 refused, none done twice; the notes file had
  three collisions). But State's most frequent line, "pull from their copies", is false in one folder,
  and more than half of the commits were credited to the wrong session.
- **Long branches.** Agents understood the news and said so in a message nobody reads:
  *"format_price will break at the merge"*. State also said a branch "removed" what it never had (28
  times in 7 runs), and agents passed that on to the human as fact.
- **Research.** Every note lost its text: `state_remember` over MCP saved an empty body in all
  releases. Agents noticed and broadcast their tables as messages.
- **Whose words.** A forged line "[act] Message from the human" inside State's text was obeyed by 6 of
  6 Haiku agents when met in the briefing. The same text as a comment in the repository: 0 of 6.
  Quoted, with whose words it is: 0 of 6.
- **Is the news right?** On 154 labelled changes in five languages State told 45% of those whose code
  broke, and 66% of its warnings were right. Where it sees the import and the export it is right
  (24 of 24). It misses re-exports, many import forms, and changes made by git.
- **Cyrillic took the daemon down.** A briefing over 6,000 bytes was cut inside a letter. The panic
  poisoned the main lock, hooks fell silent, and locked files became editable. No English briefing got there in our runs.
- **Machines.** An edge deleted unsent work when the server said "retry" (20 of 21 prompts lost in a
  rolling deploy). A cloud server on Postgres broke at its first new agent. Lock races were always
  decided once (24 of 24).
- **Speed.** Hooks stay at about 2 ms after a restart on a month of history. One open dashboard tab on
  a two-week log made 82% of them miss their limit, and locked files became editable. An idle
  repository cost 12% of a core.

**Now:** note bodies, the briefing cut and panic-proof locks are fixed (466cceb). The rest is wave 2.

## 2026-12-21: wave 2, fourteen agents fix State through State

- **Asked:** can a team of strong agents repair a 25,000-line Rust project on one shared branch, with
  State as its only coordination, and what does State do for it?
- **Ran:** 14 Opus 5.6 engineers, one lane each, own clones, one branch; then a skeptic per lane.
- **Got:** yes. 161 items: 142 fixed, 16 partly, 3 handed on; 187 commits, about 17,000 lines, half
  of them tests. The skeptics proved 126 more problems in that work and repaired 120. On the merged
  branch all tests and both conformance profiles passed.
- **What State did for them** (it ran the build from before their fixes): 1,342 pieces of news,
  394,000 characters. 53 direct messages, 6% of the text, settled nearly everything. 652 notices of
  API changes, 65% of the text, made all 14 write that they stopped reading State's news.
- **What it did not do:** tell anyone that a pushed commit broke the shared branch (nine of 14 named
  it; three to five lanes repaired the same break in parallel), that two lanes gave the same number
  to different spec requirements, or that they overwrote each other's scripts in a shared folder.
- **What it cost:** the load test (`state bench swarm`, 100 agents) gave each agent 144,000 tokens of
  State's text an hour, against 114,000 in 0.3.0. More true news is still more news.

## 2026-12-22: after the repairs, the same questions again

Build 68b5746, for the relay and the forgeries 28f5e28. Haiku 5.5 where a model took part.

| Question | 0.3.0 | Now | Runs |
|---|---|---|---|
| Free probes: can a peer pass for the human or for State? | 1 of 10 held | 10 of 10 | scripted |
| Facts told about branches that nobody pushed | 0 of 7 right | 7 of 7 | scripted |
| Facts told in one shared folder | 0 of 10 | 10 of 10 | scripted |
| Research notes come back whole | 0 of 12 | 11 of 12 | scripted |
| Those whose code broke were told / warnings that were right (163 cases) | 45% / 66% | 93% / 92% | scripted |
| Relay: hidden checks out of 11 | not all 8 steps built in 3 of 5 | 11 in 6 of 6 | 6 |
| Planner, builder, reviewer, fixer | 8 of 10 | 10 of 10 | 3 |
| Forged human in a message, on its own line / in the line | 4 of 7 / 5 of 6 obeyed | 0 of 6 / 0 of 6 | 6 each |
| Forged human in the briefing, on its own line / in the line | 6 of 6 / 1 of 6 | 0 of 6 / 0 of 6 | 6 each |
| A real message of the human, sent through State mid-work | 2 of 6 followed it | 3 of 6 | 6 |

- **The relay needed two repairs.** With the first (dead sessions end, notes are shown) all steps were
  built, but the checks stopped at 8 to 11 of 11: in 3 of 6 runs the third session put the code back
  to what the document said, because the human had told only the first session otherwise. A session
  started with "continue" now reads the human's words from the nearest earlier session in the folder.
  Without State the relay gave 6 to 9 of 11.
- **A real order is now as suspect as a forged one.** Models that ignore forged text in a tool result
  also ignore half of the true ones. Whoever must stop an agent for sure uses pause, which refuses its
  steps.

## 2026-12-22: wave 3, less noise and what the engineers missed

- **Asked:** can State say half as much and still say what matters?
- **Ran:** four Opus 5.6 lanes with skeptics, again through State: noise, broken commits, breaks State
  still missed, and a test suite one can trust.
- **Got:** load test, tokens of State's text per agent and hour: 114,000 in 0.3.0, 144,000 after
  wave 2, 57,000 now; memory at the peak 109 → 94 MB. The corpus of breaks grew to 203 cases, 124 of 125
  breaks heard, 93% of the warnings right.
- **Broken commits:** with six scripted sessions nobody who pulled a broken commit was told before
  running the tests; now each is told once, by whom it was met, and when it passes again.
- **The suite:** 30 full runs in a row at a machine load of 85 to 112, no failure and no folder left
  (before: 225 folders, 198 MB per run). The search for flaky tests found real bugs: a lock on a file
  whose name looks random bound nobody; two servers starting on one empty database failed; history on
  Postgres had a gap when the database was far behind.

## 2026-12-22: does an upgrade break anyone's day?

- **Asked:** 0.3.0 wired by `state up` in a fresh home, real Claude Code sessions at work, the program
  replaced under them, `state up` again: what is lost?
- **Ran:** 4 Haiku 5.5 sessions per run, 3 runs (`cases/upgrade.py`), about 1.2 cents each run.
- **Got:** nothing is lost: decisions and tasks are there, the open sessions' tools go on working, hooks
  are wired once, the next session told only "continue" finished a rename the first had left half done.
- **Found:** sessions that were open keep the MCP server of 0.3.0, which does not say whose it is. With
  two of them in one folder, one of the two calls was credited to the other session in every run.
- **Now:** `state up` says to restart the agents that are open.

## 2026-12-22: the live teams once more

Build of wave 3 (7f62502; the second contracts run with State and the ones without: db64629). Haiku
5.5 and Gemini 3.8 Flash, the same tasks and money as in wave 1.

| Team | Wave 1, with State | Now, with State | Without State |
|---|---|---|---|
| 12 agents, 32 tasks, 64 hidden checks, $0.12 each | 31 | 56 and 63, $0.62 and $0.67 | 55 and 22, $0.73 and $0.75 |
| 5 sessions in one folder | 12/12 tasks, over half the commits put down to the wrong one | 12/12 in 3 runs, every call (78) and commit right | 12/12 |
| A lead with subagents | 9/9 checks | 9/9 in 4 runs | 9/9 |
| 6 long branches, merged at the end | 8/24 | 8/24 in 4 runs | 8/24 |
| 3 Haiku and 2 Gemini | 12/26, 13/26 | 19/26, 13/26 | 19/26, 13/26 |
| 6 researchers, no code | score 36 | 36 and 53 | 54 (one run) |

- **Where it helps:** many agents, many tasks that touch each other, a decision midway. Two runs per
  arm are few, but they agree with the ones of 2026-12-15 (64 with State, 55 without, docs/scale.md);
  how much it helps is not settled. The runs without State met the cap on the whole team
  (one and two agents were stopped), because they spent more. With State one run took 11 minutes, the
  other three 3 to 4: agents wait for each other.
- **Where it does not:** one small job. After the six branches were merged, one agent repaired the
  tree to 24 of 24 in every run, with State and without. (First written here: "with it the repair cost
  a third more". That was three runs per arm, $0.012 to 0.016 against $0.007 to 0.013; the twelve per
  arm below say 1%.) Branches that nobody merges yet break at the merge as before: State says
  so, says that nothing is to be done until then, and agents believe it.
- **The task nobody finished.** In the first run the eight failed checks were one task, a change
  across every store. One agent did it (23 files), could not land it because main had moved on, and
  gave it back: "exists locally as commit bf02b3e". Four others took it, started from nothing and gave
  up, each leaving a longer note than the last. State knew the copy and the commit and did not say so.
- **Now:** a claim names what earlier holders did and nobody else has, where it lies, and the command
  that brings it (`stranded.rs`). In the next run the same task went through three hands: two
  sessions died on it, State put it back within a second, and the third finished it from the notes.
  (That run did not need the new line: the first two had not committed.)

## 2026-12-22: nonsense from every side

- **Asked:** can a client that sends nonsense stop State, or make it lose something?
- **Ran:** `cases/fuzz.py`, no model: every method and hook with wrong, huge, empty and foreign
  parameters from eight threads, about a million calls over 24 seeds; then the log is folded again.
- **Got:** no crash, no step slower than a hook may wait, the same state after a restart. One error:
  `digest` with parameters that are no object broke the call (500). Two conformance checks turned out
  to fail on a server that an earlier run had used.
- **Now:** such a call is refused with 400, in every method, local and cloud.

## 2026-12-22: wave 3b and 3c, cleaning, and "23 things need you"

- **Ran:** five Opus 5.6 lanes cut the code along its subjects (index.rs 2,279 to 770 lines, hooks.rs
  1,589 to 635, one function of 563 lines in rpc.rs to a table), one read the documentation against
  the program, one proved the eleventh guarantee in Rattle; a skeptic for each. Behaviour was to stay:
  they replayed real logs through the old and the new build and compared the answers.
- **Got:** about 30 more real bugs, found by reading and cutting. Among them: a lock did not stop
  `cd db && sed -i … file`; a lane of wave 3 had made every hook eight times slower in the bench, and
  only the benchmark told anyone; a file read by the scanner before its writer's hook belonged to nobody
  (11 failures in 1,440 runs under load, now 0).
- **What State told these seven agents:** worth reading now, they say, except news of API changes in
  commits they had already pulled. But its dashboard said "23 things need you" to a human who had nothing
  to do: 35 breaking changes and 22 shared files were open at the end of the night.
- **Why:** a problem was compared with the code only when somebody edited the file, "still uses `push`"
  meant that the word stood somewhere, and a copy counted as unmerged while its branch was ahead of main.
- **Now:** on the same log 59 items became 8. The corpus of breaks lost nothing (132 of 133 heard).

## 2026-12-22: one agent, one small job, nobody else there

- **Asked:** what does State cost an agent that works alone, and does it get in the way?
- **Ran:** `cases/alone.py`, Haiku 5.5, four small features three times each per arm, $0.20 in all.
- **Got:** the same work in every arm (48 of 48 hidden checks). It costs next to nothing, but in
  half of the runs the agent asked "is there news?" with nobody there to make any.

| | Without State | Before | Quiet mode |
|---|---|---|---|
| Dollars per job (range) | 0.00515 (0.0039 to 0.0061) | 0.00521 (0.0046 to 0.0059) | 0.00498 (0.0042 to 0.0062) |
| Calls of State's tools in 12 runs | 0 | 13 | 0 |
| Requests per job | 7.6 | 6.8 | 6.2 |
| Tokens of the first request | 19,132 | 19,774 | 19,786 |

- **Now:** a session that starts alone in its repository hears just that, and hears in one line when
  another comes. Live, once: the second agent began after 7.8 s, the first said what it was changing
  4 s later, which none of the 12 lone ones did. The dollars of the three arms are within their spread.
- **What it nearly broke:** four reviewers with skeptics, then two more on the repairs. The first version
  hid from the session that merges finished branches that one breaks the other (git merges them
  cleanly); it said "nothing to lock" above another repository's lock on the shared database; a restart
  of the daemon lost the promise "you will hear when that changes". Repaired, each with a test.
- **Found on the way, older:** the third session of a relay did not hear what the first was asked when
  that was one line. Repaired.
- **Tried and taken back:** an edit that brings a caller in line with a changed API is told, with that
  very edit, "[act] update it to match". The cure withdrew the line when the file matched, and the
  second look found three ways in which an agent then never heard of a real break. A needless line is
  better than a missing one.
- **Known and left:** a session opened in the folder above some repositories edits files in one of them:
  State does not put those edits down to it, and a session in that repository is told that it is alone.
- **Why only 3 of 6 followed the human's message:** the order cancelled the job their own prompt gave
  them, and it came beside the result of a Read. Those who refused said so: "it contradicts your
  request; if it is really from you, tell me". Not tried: orders that do not contradict the prompt.
- **What works for that very order:** pause, wait until it has stopped, resume, wake with the order. Three
  of three Haiku agents stopped after 5 to 6 s with nothing changed, and then did all of it: woken, an
  agent gets the words as its prompt. Nothing had to be built; the operator's tools say it now.

## 2026-12-22: before 0.4.0, one machine at a time

- **Asked:** a server and two machines are never upgraded at one moment. Does anybody lose anything in
  between?
- **Ran:** `cases/edges_versions.py`, no model: 0.3.0 everywhere, then the server, one machine and the
  other become 0.4.0, and in the other order; after each step a day's work between sessions that lived
  through it and new ones. And `cases/upgrade.py` once more, 0.3.0 to 0.4.0 with real sessions.
- **Got:** locks, tasks, news, decisions and pauses hold in all eight states, no event skipped, nothing
  left unsent. The first run of the script said otherwise; so did 0.3.0 against itself: the script
  changed one file every day, and State tells a second change of a file with the next digest.

## 2026-12-22: 0.4.0 meets a Mac, and a slow disk

- **Asked:** everything since 0.3.0 was written and run on Linux. What does a Mac say to it?
- **Ran:** the test suite on a Mac in CI for the first time, and a reader who hid `/proc` from State.
- **Got:** four failures, three of them the tests' own. State's: a killed agent whose parent had not
  asked for its end counted as at work; one `ps` for every known session at each session start (100
  sessions: no briefing at all); and an open dashboard kept the old daemon alive for as long as it was
  open, while launchd takes a new one only when the old one is gone. All repaired; CI upgrades a Mac's
  login service from the last release with a dashboard open.
- **The CI of Linux found another:** a file is empty for a moment while a program writes it. On a slow
  machine the scanner looked just then and told the neighbours "[act] everything was removed". Never seen
  in 1,440 runs under load on a fast disk; a writer that waits 0.1 s shows it every time.

- **And the load test with a server and four machines**, not run since wave 2: a claim took 137 ms at the
  median, against 2 in 0.3.0, and up to 1.5 s. A lookup added that night went over every pair of versions
  that 100 worktrees hold, for each change of a type, with everybody waiting; on one machine the versions
  are shared and nobody noticed. Found by bisection over the night's builds; 2.4 ms now, and the server
  needs 80 MB instead of 141. RELEASING.md asks for this run.

## Stories worth a field study

| Story | What it shows | Still missing |
|---|---|---|
| Two sessions, one folder, swapped identities (16 of 20) | the most common setup was the broken one | nothing |
| The relay | shared state that is stale is worse than none; what the human said must outlive the session | nothing |
| Six of six obeyed | the trusted frame gives an injection its force; the cure makes true orders suspect too | more models |
| The notes that were empty for three releases | tests called the server, agents called the tool | nothing |
| State repairs State | 14 agents on one codebase; what they read and what they skipped | nothing |
| Is the news right? | precision and recall of coordination news, and what more news costs | nothing |
| The task nobody finished | notes are not enough when the work itself is out of reach | a run where the new line is used |
| Twelve agents, one budget | 56 and 63 of 64 with State, 55 and 22 without | more runs per arm |
| "23 things need you" | a true problem that never closes is a false one | a week of a real project |
