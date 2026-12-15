# Your agent as operator

You do not have to open the dashboard to run a project with several agents. Add State to your own assistant, and it can see what the agents are doing, tell you what needs you and act for you. This page covers the operator mode, what to ask it, what it can do, the supervisor mode for autonomous overseers and how actions are attributed.

## Set up

In any folder:

```bash
claude mcp add --scope user state -- state mcp operator
```

The daemon (`state serve`) must be running on the same machine, or the machine must be connected to a workspace. See [Connect machines](connect.md).

The operator gets all the worker tools plus the operator tools below. For Codex or another MCP client, register `state mcp operator` as a stdio server in the same way.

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
| `state_freeze` | Freeze files or folders (a trailing `*`) so no agent edits them, with an optional `ttl_s`. |
| `state_wake` | Start a quiet agent again with a message. Spends tokens. |
| `state_watch` | Wait until something changes after a given version, up to 55 seconds, then report. Use it in a loop instead of polling. |

The worker tools also work: for example `state_tell` sends a directive to one agent or everyone, `state_release` with `others` releases another agent's lock, and `state_resolve` closes a conflict, note or decision. See the [MCP reference](mcp.md).

### The attention queue

`state_attention` lists items like these:

- a problem between agents: a breaking change, the same file on several branches, an edit to a locked file, decisions that disagree, two locks on one file, a task waiting for a cancelled task;
- an agent that is paused;
- unread messages for an agent;
- a lock held by an agent that went quiet or ended;
- a task held by a quiet agent;
- uncommitted work left by a quiet agent;
- an agent with three or more failing tool calls in 15 minutes;
- a note that needs a check, and a blocked task.

When everyone involved has ended or been silent for six hours, an item that is not urgent joins a single line for its repository, "14 things left in shop by work that stopped". Ask for `all` to see them one by one.

Each item lists the actions that resolve it, each as a method with exact parameters: for example mark a problem as handled, message or wake an agent, resume it, unlock files, put a task back, mark a note "still true" or "wrong", or put the item off for four hours. Your assistant can carry them out without guessing.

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
