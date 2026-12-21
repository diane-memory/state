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
  poisoned the main lock, hooks fell silent, and locked files became editable. English never got there.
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
- **Got:** running.

## Stories worth a field study

| Story | What it shows | Still missing |
|---|---|---|
| Two sessions, one folder, swapped identities (16 of 20) | the most common setup was the broken one | nothing |
| The relay | shared state that is stale is worse than none | the after run |
| Six of six obeyed | the trusted frame gives an injection its force | the after run; more models |
| The notes that were empty for three releases | tests called the server, agents called the tool | nothing |
| State repairs State | 14 agents on one codebase | the result, and a count of what State told them |
| Is the news right? | precision and recall of coordination news | the after table |
