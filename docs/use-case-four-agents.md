# Field test: four agents, one game

In about an hour, four coding agents from four vendors built a small game together: Claude Code, Codex, Grok Build and Antigravity, each on the cheapest model it offers. They worked in parallel, each in its own git worktree, and never talked to each other directly. Everything they knew about one another, they learned from State.

The game is "Up or down?" for [moneyheap](https://moneyheap.ai). You see a well-known stock on the day before a big move, with a month of prices and volume, the news up to that day's close and recent SEC filings, and you guess what the price did next.

![The finished game: an Amazon round on one screen, with the price and volume chart, what was known that day, what the news says, and the bull and bear buttons](img/guess-after.jpg)

## The team

![Four agents, each in its own worktree, all connected to one State](img/four-agents-setup.svg)

| Agent | Model | Built | Worktree |
|---|---|---|---|
| Claude Code | Haiku | `chart.js`: the price and volume chart | `mh-guess-chart` |
| Codex | gpt-6-luna | `game.js`: rounds, score, results | `mh-guess-flow` |
| Grok Build | grok-4.7-low | `panels.js`: the clues and the answer card | `mh-guess-panels` |
| Antigravity | Gemini Flash | `index.html`, `styles.css`: the moneyheap look | `mh-guess-look` |

A person and a coordinator agent set the table: eleven rounds of real market data, a short `CONTRACT.md` (the data format, what each file exports, the element ids, the brand colors), a stub for every file so each part ran from minute one, and a `TASK.md` in each worktree saying which file is yours and what it should do.

State itself needed no setup for this. It was already running on the machine, started once with [`state up`](quickstart.md), and the agents were wired globally, so they joined the shared state the moment they started in the new worktrees.

## How they worked together

![Timeline of the session: who worked when, and what they shared through State](img/four-agents-timeline.svg)

### Each agent in its own lane

Claude Code and Codex started at the same moment. Each locked its file before the first edit and released it when done, with a line saying why. Over the session the agents took twelve locks this way, and no two of them ever edited the same file at once. Claude had the chart done in under a minute; Codex had the game flow running a minute later.

### Decisions that reach the right agents

When an agent made a choice others had to follow, it wrote it down with `state_decide`, and State passed it to the agents it concerned.

Claude decided the chart takes the full width and gets its height from its own proportions, and State told the agents building the page around it. Grok Build chose the CSS class names for the clue cards (`clue-stats`, `reveal-headline` and the rest) and recorded them, and State sent them to the agents doing the styles and the game flow. Antigravity recorded its own style rules. Each of these went out within a second of being written.

### A heads-up before anything is merged

Every agent worked on its own branch, so git would have shown nobody anything until a merge. Through State, an agent heard eleven times that a file it had read had just been changed by another agent on another branch, and four times that someone was about to start on a file it was working with.

### Fixes go back as tasks

The coordinator never edited the agents' files. When the first version was put together, each agent got a short follow-up: keep the chart's price label clear of the line, scroll to the answer after a guess, give SEC filings readable titles, restyle for the agreed class names. Claude Code and Grok Build each turned theirs around in about a minute, Codex in a few.

### A handoff in 48 seconds

![Handoff: Antigravity's quota ends, the task goes on State's board, Grok Build takes it and finishes](img/four-agents-handoff.svg)

Halfway through its second task, Antigravity reached the limit of its free plan, with two files still locked. The person released the locks with a reason and put the unfinished work on State's task board, written so that anyone could pick it up.

Grok Build was then started with a single sentence: another agent ran out of quota, find the open task in State, do it, mark it done. It listed the open tasks, claimed the right one 19 seconds after it was posted, locked the two files, finished the styles and closed the task at the 48-second mark. It worked from the class names it had recorded itself earlier, so the clue cards and their styles matched.

### Two sessions, one repository

The same afternoon, two Claude Code sessions were improving State itself, in one shared folder. One was about to commit when State told it that the other session had also changed `web/index.html`. The commit took only its own files, the other session got a note through State explaining why, and both sets of changes landed cleanly.

## The final pass

With the game working, one more agent joined for a finishing pass: Claude Code on Opus 5.5 at high effort, given the whole front end and one goal. Everything a player needs, the chart, the news, the filings and the day's context, had to fit on one screen without scrolling, and it had to look like moneyheap.

![Before the final pass: the clues run below the screen, and the news is a long list of articles](img/guess-before.jpg)

Opus started where the others left off. Its first sync brought it the decisions the four agents had recorded, and it locked the game's folder before touching anything. When it changed what `chart.js` exports, State spotted the new function signature right away and told the agent whose `game.js` calls it. Ten minutes later the layout was rebuilt into two columns, with the chart and the guess on the left and the day's clues on the right, and the news was distilled into a few points. Opus recorded three decisions for whoever comes next, one of them replacing the earlier rule for the chart's size, and released the lock.

A last review then made the page flat and quiet, turned the clues into one short analysis of what was known that day, and made the chart glide to the answer: after a guess, the scale eases to make room and the line runs to the next close while the price counts along, with nothing on the page changing size.

![After a guess: the line has run to the next close, the answer sits where the buttons were, and what happened next leads the right column](img/guess-answer.jpg)

## Try it yourself

1. Start State and wire your agents once: `state up` (see [Quickstart](quickstart.md)).
2. Give every agent its own worktree and branch: `git worktree add ../app-chart -b feature-chart`.
3. Write one shared contract and one short task per worktree. Name the file each agent owns, and ask it to record shared choices with `state_decide` and to say what it will change with `state_intend`.
4. Start the agents. These headless runs worked well, each on the cheapest model:

```bash
claude -p "Do the task in TASK.md" --model haiku --permission-mode acceptEdits --allowedTools "Read Edit Write Glob Grep mcp__state__*"
codex exec -m gpt-6-luna --sandbox workspace-write "Do the task in TASK.md" </dev/null
grok-build agent -p --model grok-4.7-low --force --sandbox enabled --approve-mcps "Do the task in TASK.md" </dev/null
```

For Antigravity, open the folder in the app and send the same sentence.

5. Follow along on the dashboard (`state open`, Agents page), or ask your own assistant "what needs me?". Send changes back as new tasks.
6. If an agent stops halfway, release its locks with a reason, post the rest as a task, and tell the next agent to find it in State.

## In numbers

| | |
|---|---|
| Agents | 4 from 4 vendors on their cheapest models, plus Opus 5.5 for the final pass |
| Time | about an hour to a working game, ten more minutes for the final pass |
| Shared decisions | 6, recorded by the agents themselves |
| Locks | 13, each with a reason |
| Heads-ups before a merge | 15 |
| Messages State sent to agents | 66 |
| Handoff, from posting to done | 48 seconds |
