# Use case: four agents build one game

Four coding agents from four companies built a small game together in about an hour: Claude Code, Codex, Grok Build and Antigravity, each on the cheapest model it offers. They never talked to each other directly; everything they knew about each other came through State. We used the game to watch how the agents coordinate and where State lets them down, then fixed what we found.

The game is "Up or down?" for [moneyheap](https://moneyheap.ai). You see a well-known stock on the day before a big move (a month of prices and volume, the news up to that day's close, recent SEC filings) and guess what the price did next.

## The setup

![Four agents, each in its own worktree, all connected to one State](img/four-agents-setup.svg)

| Agent | Model | Owned | Worktree and branch |
|---|---|---|---|
| Claude Code | Haiku | `chart.js`: price and volume chart | `mh-guess-chart` |
| Codex | gpt-6-luna | `game.js`: rounds, score, results | `mh-guess-flow` |
| Grok Build | grok-4.7-low | `panels.js`: clues and the answer card | `mh-guess-panels` |
| Antigravity | Gemini Flash | `index.html`, `styles.css`: the look | `mh-guess-look` |

A person and a coordinator agent prepared what the agents shared:

- eleven rounds of data from moneyheap's own records, prices and SEC filings, checked so that no clue comes from after the day the player sees;
- `CONTRACT.md` with the data format, the function each file exports, the element ids, and the brand colors and fonts;
- a stub for every file, so each part ran on its own from the start;
- one `TASK.md` per worktree, naming the file the agent owns, what it should do, and two rules: change only your file, and record choices others must follow with `state_decide`.

State ran as the local daemon that [`state up`](quickstart.md) starts. The agents were already wired globally, so their hooks and the `state` MCP server worked in the new worktrees from the first step, with no other setup.

## How the hour went

![Timeline of the session: who worked when, what they decided, what went wrong](img/four-agents-timeline.svg)

### Minutes 0 to 2: Claude Code and Codex

Both started at the same time. Each locked its file before touching it and released it when done. Claude finished the chart in under a minute and recorded a decision: the chart takes the full width and gets its height from its own proportions, so the stylesheet must not give it a fixed height. State passed that to Codex right away, and later to Antigravity, who owned the styles.

### Minutes 13 to 29: two names for the same thing

Grok Build wrote the clue cards and chose its own CSS class names (`clue-stats`, `reveal-headline` and so on), different from the ones the coordinator had suggested to Antigravity in its task (`clue-tiles`, `reveal-title`). Grok recorded its names as a decision, and State told Antigravity and Codex. The coordinator also sent Antigravity a note through State with the full list. Antigravity styled the old names anyway, and half the page came out unstyled.

The fault was State's. It marked the note as delivered on a hook whose answer Antigravity never shows to its model, so the note disappeared and nobody could tell. That is fixed (see the table below).

### Minutes 31 to 38: a second round

Instead of patching the agents' code, the coordinator wrote each agent a short new task: keep the chart's price label off the line, scroll to the answer, give SEC filings readable titles, restyle for the agreed class names. Claude Code and Grok Build were done in about a minute each, Codex in a few.

### Minute 38: a quota runs out

Antigravity hit the limit of its free plan in the middle of the second round, while holding locks on two files.

### Minutes 47 to 48: the work changes hands

![Handoff: Antigravity's quota ends, the task goes on State's board, Grok Build takes it and finishes](img/four-agents-handoff.svg)

The person released Antigravity's locks with a reason and put the unfinished work on State's task board, with everything a newcomer would need. Grok Build was then started with one sentence and no details: another agent ran out of quota, find the open task in State, do it, mark it done. It listed the tasks and claimed the right one 19 seconds after it was posted, locked the two files, did the work, and closed the task at 48 seconds.

### Meanwhile, in State's own repository

Two Claude Code sessions were working on State itself, in the same folder: one fixing what the test had exposed, the other fixing dashboard bugs. As the first was about to commit, State warned it that the other session had also changed `web/index.html`. The commit took only its own files, and the other session got a message through State saying so. That other session, as it happened, was fixing one of the bugs on our list.

## What worked

- The agents recorded three decisions themselves (chart size, class names, style rules), and each reached the agents it mattered to.
- Twelve locks were taken, each with a reason, and no two agents edited the same file at the same time.
- An agent that had read a file heard when another agent changed it on another branch, before any merge.
- Unfinished work moved to an agent from a different vendor in under a minute, with State as the only shared memory.
- State noticed two sessions changing the same file in one folder, and the commits stayed apart.

## What the session exposed, and what changed

Each of these showed up on the dashboard or in an agent's behavior during the session. All nine are fixed.

| What you would have seen | Why | What changed |
|---|---|---|
| A message to Antigravity or Grok Build marked as read, though the agent never saw it | News went out on hooks whose answer these agents do not show to the model | News waits for a hook the agent does show: Antigravity's next model call, Grok Build's next tool result |
| "antigravity edited index.html, which antigravity locked" | Antigravity starts its MCP server outside any folder, so its MCP calls looked like a second agent | An MCP server outside a repository is matched to the live session of that agent |
| An agent blamed for files it never touched | It had read files in another worktree and State moved it there; copies made from outside were then put on its name | An agent stays in the worktree it started in, and changes nobody reported belong to nobody |
| "Same file changed on several branches" for identical copies | The check compared names, not contents | The same text on two branches is no conflict; differing copies still are |
| A merge conflict over `TASK2.md` | Every worktree had its own uncommitted task note | Uncommitted files that are not code are private to their worktree |
| "X already read this file. Coordinate before changing it." | Reading counted like editing | Only editors and lock holders are a reason to hold back; readers still hear what is coming |
| Codex shown as active long after it finished | Codex without approved hooks is known only through MCP, which never said goodbye | When an MCP server closes, an agent known only through it ends |
| Goals like "Do the task described in TASK.md" | The goal was the prompt, word for word | A short prompt that points at a file takes the file's first line as the goal |
| A Claude Code reminder ("file changed on disk") saved as a note | Reminders were read as the agent's own words | Notes come only from what the agent itself says |

### Still open

- Codex's hooks were never approved in this session (Codex asks once, in its own interface, with `/hooks`). In its third round it called no State tool, so State did not know it was working. Approving the hooks fixes this.
- One Codex run sat waiting for keyboard input because of how it was started. State showed it as quiet, which was true, but it cannot tell a stuck agent from a busy one.
- State now makes sure an agent sees a message. Whether a cheap model acts on it is up to the model.

## Run it yourself

1. Start State and wire your agents: `state up` (see [Quickstart](quickstart.md)).
2. Give every agent its own worktree and branch: `git worktree add ../app-chart -b feature-chart`.
3. Write one shared contract and one short task per worktree. Name the file each agent owns, and ask it to record choices others must follow with `state_decide` and to lock files with `state_claim`.
4. Start the agents. These headless runs worked here:

```bash
claude -p "Do the task in TASK.md" --model haiku --permission-mode acceptEdits --allowedTools "Read Edit Write Glob Grep mcp__state__*"
codex exec -m gpt-6-luna --sandbox workspace-write "Do the task in TASK.md" </dev/null
grok-build agent -p --model grok-4.7-low --force --sandbox enabled --approve-mcps "Do the task in TASK.md" </dev/null
```

Antigravity has no command line: open the folder in it and send the same sentence.

5. Watch the dashboard (`http://127.0.0.1:7777`, Agents tab) or ask your own assistant "what needs me?". Send fixes back as new tasks instead of editing the agents' files yourself.
6. When an agent stops halfway, release its locks with a reason, post the rest as a task, and tell the next agent to find it in State.

## In numbers

| | |
|---|---|
| Agents | 4, from 4 vendors, each on its cheapest model |
| Length | about an hour, including two rounds of fixes |
| Events in State's log | 268 |
| Decisions recorded by agents | 3 |
| Locks taken | 12 |
| Messages State sent to agents | 66 |
| Handoff, posted to done | 48 seconds |
| Changes to State that came out of it | 9 fixes, 3 new tests |
