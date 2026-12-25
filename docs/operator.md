# Your agent as operator

You do not have to open the dashboard to run a project with several agents. Add State to your own assistant, and it can see what the agents are doing, tell you what needs you and act for you. This page covers the operator mode, what to ask it, what it can do, the supervisor mode for autonomous overseers and how actions are attributed.

## Set up

In any folder:

```bash
claude mcp add --scope user state-operator -- state mcp operator
```

The daemon (`state serve`) must be running on the same machine, or the machine must be connected to a workspace. See [Connect machines](connect.md).

The operator gets all the worker tools plus the operator tools below. `state up` registers it for Codex too (`codex mcp add state-operator -- state mcp operator`). For another MCP client, register `state mcp operator` as a stdio server in the same way.

## What to ask

- "What needs me?"
- "What happened today?" or "What did codex do in the last hour?"
- "Is claude/tenant-auth safe to merge?"
- "Pause codex until I review its branch."
- "Freeze server/billing/*, I am changing it myself."
- "Tell everyone not to touch the billing module today."
- "Wake the agent in shop-ui and ask it to commit."
- "Show me everything about server/auth.ts."
- "Tell me when something changes."

Your assistant picks the tools. It is told to intervene only when you ask or when an item clearly needs it, and to always give a reason.

## Kept posted while you work

You do not have to ask. Once your assistant has looked over the agents with `state_attention` or
`state_watch` (it is told to when you ask about them), State keeps it posted on what
happened among the others, and it passes that on to you as a short aside in its next message:

> FYI: 3 tasks are done, claude-2 changed the login API and State told the two agents that use
> it, and codex-7 asks whether totals are in cents or decimals.

State is a shared layer of state, not an orchestrator: the agents settle things among themselves
from what it tells them, and State does not judge what you must deal with. So your assistant
hears facts, and it only reports them; it does not act on them unless you ask.

- **At once**: only what an agent itself chose to write to you, with `state_tell` to `human`
  (a question only you can answer, or something you must know now), unless it says that it is only a
  report.
- **Everything else**, at most once every `STATE_FEED_MIN` minutes (default 10) in the middle of
  its own work, and whatever piled up when you next write: tasks done, blocked or cancelled, API
  changes and who State told, edits State held back because the file was locked (and whether the
  agent got it afterwards), the problems State saw between agents and told them about, the ones
  that settled, decisions, what a woken agent reported. Commits and agents that finished ride
  along as counts. Many of one kind fold into one line.

Each thing goes out once. Your assistant's session, the MCP server it started and `state watch`
in the same folder share one place in the log, so the same news does not come twice by different
ways. The lines say what happened and what State did (told, held back, checked); they never claim
time or conflicts "saved".

How it reaches the assistant depends on what the harness offers:

| Harness | While it works | When you write | While everyone is idle |
|---|---|---|---|
| Claude Code (CLI and desktop) | after its tool calls (hooks) | with your message (hooks) | channels (`STATE_CHANNEL=1`, see [Agents](agents.md#channels)), or `state watch --until` as a background command |
| Codex, Antigravity, Grok Build | after its tool calls (hooks) | with your message, where the harness passes hook context on a prompt | — |
| Any other MCP client | in the replies to its `state_*` calls | in the replies to its `state_*` calls | it can loop on `state_watch` |

A session that never looks over the agents is a worker like any other and gets none of this, even when it reads through the operator server (`state up` gives every session both).
`state watch` prints the same news in a terminal; see [CLI](cli.md#state-watch---until---json---every-min).

## Giving an agent at work another job

A message (`state_tell`) reaches an agent beside the result of its last step. Agents are wary of orders that
arrive there: one that cancels the task you gave them yourself is followed only about half the time. When
it has to be done, ask your assistant to stop the agent and start it again with the new order:

> Stop claude in shop-ui: the discount work is cancelled. It should remove src/legacy.js instead.

It pauses the agent, waits until it has stopped, resumes it and wakes it with your words, which then arrive as
a prompt. This works for Claude Code and Codex, whose CLI the daemon must find: `state up` tells it where
your shell does. When the agent's session is not known or is gone, a new session starts in its folder instead, with its
goal, its plan and its uncommitted files as a hand-over, but without the old conversation. A wake that failed is told to your assistant and shown on the agent's page. If the agent's own window is open in front of you, type it there.

## What it can do

| Tool | Use |
|---|---|
| `state_report` | The whole project: active agents, where their work meets, conflicts, locks, tasks, decisions, notes to verify, uncommitted work. |
| `state_attention` | Everything that needs a human right now, most urgent first. |
| `state_search` | Search what happened by words, type (`problems`, `api`, `decisions`, `commits`, `messages`, `tasks`, `files`), agent and period (`hour`, `today`, `week`). |
| `state_digest` | A few lines per agent for an hour, a day or a week. |
| `state_agent` | One agent in detail: goal, plan, files, commits, locks, tasks, what it was told and did next. |
| `state_file` | One file across agents and branches: who edits it, who depends on it, its API, versions per branch, history. |
| `state_branch` | One branch: who works on it, whether it looks safe to merge and why not, commits, what it misses from the base, what is not committed. |
| `state_pause`, `state_resume` | Stop an agent from editing (enforced where it has hooks), or let it continue. |
| `state_freeze` | Freeze files or folders (`web/src/` is all that is in it) so no agent edits them, for 4 hours unless told otherwise (`ttl_s`, at most a day). |
| `state_wake` | Start a quiet agent again with a message. Spends tokens. |
| `state_watch` | Wait until something changes after a given version, up to 55 seconds, then report. Use it in a loop instead of polling. |

The worker tools also work: for example `state_tell` sends a directive to one agent or everyone, `state_release` with `others` releases another agent's lock or a freeze (an ordinary agent cannot lift a freeze), and `state_resolve` closes a conflict, note or decision. See the [MCP reference](mcp.md).

### The attention queue

`state_attention` lists items like these:

- what an agent wrote to you (`state_tell` to "human"), until you answer it or mark it as handled;
- what agents only report to you (`report=true`), at the end of the list and in one line for each repository, until you mark it as read. A message that does not say it is a report, or that has a question mark in it, is listed as a question;
- a problem between agents: a breaking change, the same file on several branches, an edit to a locked file, decisions that disagree, two locks on one file, a task waiting for a cancelled task;
- an agent that is paused;
- unread messages for an agent;
- a lock held by an agent that went quiet or ended;
- a task held by a quiet agent;
- uncommitted work left by a quiet agent;
- an agent with three or more failing tool calls in 15 minutes;
- a note that needs a check, and a blocked task;
- a test or an error that three agents or more met and nobody got to pass, once, with the note that speaks of it. Where many tests fail that way they are one item.

When everyone involved has ended or been silent for six hours, an item that is not urgent joins a single line for its repository, "14 things left in shop by work that stopped". Ask for `all` to see them one by one.

Problems with one cause are one item: a change that may break twenty agents' files is told once, with the agents it reaches and the ids of the problems. The list ends with the tool calls that settle each kind of item: message an agent, mark problems as handled, wake or resume an agent, release a lock, put a task back, mark a note as still true or wrong. In the dashboard an item can also be put off for four hours.

## Supervisor mode

```bash
claude mcp add --scope user state-supervisor -- state mcp supervisor
```

Supervisor mode has the same tools as the operator, but the caller keeps its own identity. State shows its actions as "the supervisor" instead of the human. Use it for an autonomous agent that oversees the others: it can loop on `state_watch`, read `state_attention`, and message, pause, freeze or wake agents.

Files a supervisor freezes are treated as frozen by the human: agents with hooks cannot edit them.

## How actions are attributed

Every intervention is written to the log with who did it. Agents see it too:

- A human using the dashboard appears as "the human".
- Your assistant acting for you appears as "human via" and the assistant's name. Agents see it as "the human (via …)".
- On a cloud workspace, an operator token acts as "human via" the token's name.
- A supervisor appears as "the supervisor".

A pause or freeze therefore tells the agent who did it and why.

## Related

- [Dashboard](dashboard.md): the same actions as buttons.
- [Agents](agents.md): how pause, freeze, messages and wake reach an agent.
