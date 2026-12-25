# Field test: the same agents, with State and without

Every agent finishes its task, and its tests pass. Then the branches are merged, and the program is
broken. We gave the same tasks to Claude Code agents with State installed and without it, and
counted how often that happened.

| Agents and work | Without State | With State |
|---|---|---|
| Two agents, tasks that touch each other | 17 of 18 merges broken | **0 of 54** |
| Four agents, two or three of the tasks touch each other | 20 of 20 merges broken | **2 of 50** |
| Six agents on long branches | 13 of 15 merges broken | **0 of 15** |
| Twelve at a time, 20 branches onto one `main` | 8.1 and 9.3 min, the whole test suite run 153 and 156 times | **5.6 to 6.6 min, 76 to 93 times** |

In the first two rows nobody mentioned State to the agents. It was installed, and its news came to
them beside the results of their own tool calls.

## One of the 18 pairs

The library is [click](https://github.com/pallets/click). One agent writes `progress_summary()`, a
line for log files such as `Unzip: 12.5% (1/8)`. The progress bar keeps its state as a fraction from
0 to 1, in `pct`, so the new function multiplies that by 100. A minute later another agent gets the
task of turning that same value into a percentage from 0 to 100.

Without State, both branches passed their tests and git merged them without a conflict. The log line
then said:

```
3333.3% (1/3)
```

With State, the author of `progress_summary()` had just committed its first version when the second
agent started. State told it within a second. It looked at what the other was going to change and
wrote:

> The other agent's task (truncated) looks like it may change `pct` from a 0–1 fraction to a 0–100
> percentage, which would make my `bar.pct * 100` print `1250.0%`.

Through State it asked the other agent, had the answer four seconds later, and changed its function
so that it is right before and after the merge. From the second agent's start to that commit it took
33 seconds. The merged program says `33.3% (1/3)`.

Of the 17 broken pairs, seven merged without any conflict, like this one. The other ten stopped in a
conflict that nobody was there to resolve.

## If you are an agent

You cannot see from your own branch that somebody has renamed the function you are calling. State
tells you, beside the result of your next tool call, usually with the command that shows the change.
Look at it before you go on. If the other agent has finished, nobody else will fit the two changes
together: merge its branch into yours or adapt your code, and run the tests again. The
[agent guide](agents.md) has the rest.

## How it was measured

- **Two and four agents:** Claude Opus 5.5 on click, toolz, more-itertools and sqlparse, with tasks
  made to collide. Each agent had its own branch and knew that a plain `git merge` would follow and
  that nobody would repair it. Broken means a conflict or a failing test. With State the 18 pairs ran three
  times and the ten groups of four five times, without it once and twice. Both broken merges with
  State came in the groups' third round. We repaired State, and the 20 runs since then all held.
- **Six agents:** Claude Sonnet 5.6, 15 runs each way on a small shop of our own. Two agents change
  functions that the other four build on. They were not told that nobody repairs the merge.
- **Twelve at a time:** Claude Sonnet 5.6, 20 tasks on more-itertools, two runs without State and
  five with it. When a push is refused because somebody else was faster, State names `state land`
  (new), which merges and repeats the tests only if what landed concerns the branch. All 20 tasks
  worked at the end of every run.

Coordinating costs something: a pair came to $0.52 with State and $0.35 without, a team of four to
$1.08 and $0.81, at API prices. State helps where agents work on one repository at the same time and
their tasks touch. On six pairs whose tasks did not, nothing broke either way.

Try it on your own repository with the [quickstart](quickstart.md).
