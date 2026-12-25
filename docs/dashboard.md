# Dashboard

The dashboard is the human view of the shared state. It runs at `http://127.0.0.1:7777` when you use `state serve`; `state open` opens it signed in as you, and the address opened by hand asks you to do that first. On a cloud workspace it is at `/w/<workspace>/`. It updates live. This page lists the pages, the actions on them, the keyboard shortcuts, desktop alerts and the tools offered to browser agents.

Anything you can do here, your own agent can do too. See [Operator](operator.md). Actions you take here are logged as coming from the human.

## Layout

The sidebar has the pages, the list of active agents and a live indicator. Each agent shows a status dot, and a count if something about it needs you. When agents work in more than one repository, a project switcher at the top filters every page. When this machine belongs to more than one workspace, the local dashboard also has a workspace switcher (see [Connect machines](connect.md#one-machine-several-workspaces)). On a cloud workspace the sidebar also has "Add machine" and "All workspaces". The browser tab title shows how many items need you, for example `(2) State`.

Fold the sidebar with `⌘\` and bring it back the same way.

## Pages

### Home

- **Needs you.** What agents wrote to you, problems between agents, unread messages, locks held by quiet agents, notes to re-check, a test that fails for three agents or more and that nobody got to pass, and more. Each item has buttons for the actions that resolve it, such as "Mark as handled", "Message …", "Wake … to fix it", "Resume", "Unlock", "Put task back", "Still true", and "Later" (hides the item for four hours). What is not urgent, such as what agents report to you without a question, sits below under "Can wait"; leftovers of work that stopped hours ago are one line per repository, which opens to the items.
- **Agents.** A map of who affects whom and a card per active agent.
- **Tell the agents.** Send a message to everyone or to one agent. It shows how far each message got: sent, delivered, or waiting. Shortcuts: "Pause an agent…", "Freeze a file…", "Stop and commit".
- **What happened.** The latest stories. A banner at the top summarizes what changed since you last looked.

### Agents

Everyone working in the workspace, grouped by person and then by project. Under each session are
the subagents it started (shown with ↳). Each row has the status, branch, what the agent says it
is doing, plan progress, changed files and how many items about it need you. "Mine" shows only
your own agents (on a cloud dashboard: the ones on machines you connected; locally: the ones on
this machine). Finished agents older than six hours are hidden until you ask for them.

- **Who depends on whom.** One line per pair of agents whose work meets: the agent that could be
  affected, the one it depends on, the files that link them, and whether there is an open problem
  or an API change to check. A session and its own subagents are never shown as two parties.
- **Timeline.** One lane per agent over the last two hours, a tick per step: decisions in blue,
  commits in green, API changes in orange, problems in red.

### Activity

What happened, as short stories. A story is an event and what followed from it.

- Pick a period: last hour, today or this week.
- Filter by agent, by type (everything, problems, API changes, decisions and notes, commits, messages and more) or by words.
- The summary on top has one line per agent, with a bar chart of when it was busy. "Only this" filters the stories to that agent.
- Switch between stories and raw tool calls.

### Tasks & locks

A shared task list that agents take work from, and the files they reserved. Each task and lock has one owner.

- Add a task any agent can pick up.
- Filter tasks by status, words and owner. Mark a task done, cancel it or put it back so another agent can take it.
- The Locks list shows who holds what, why, and when it expires. "Unlock" releases a lock. "Freeze a file…" locks a file for everyone, for four hours.

### Branches

One line per branch: the agent working there, commits ahead and behind the base branch, whether it still merges, uncommitted files, what is pushed to the remote and the last commit. A green dot means it looks safe to merge. An orange dot means check first.

"Merge" is the answer to a merge State has already tried, uncommitted work included. It tries again when the branch or the base moves, and changes nothing in the repository. When a branch starts to collide, the agent working on it is told the files and what settles it. State itself never merges. A clean merge says nothing about tests.

Open a branch for the full story: why it is not ready, its commits, what it misses from the base, and its uncommitted changes with the diff. If the agent is quiet and left uncommitted work, "Wake to commit…" starts it again with that task.

### Decisions & notes

Decisions agents recorded, with who decided and why. "Revoke" ends one. "Confirmed by 3" counts the agents that decided the same. Notes are shared knowledge with provenance. A note goes stale when the code it describes changes: confirm it with "Still true" or mark it "Wrong". "Met by 5" at a note counts the sessions that ran into the failure it speaks of.

### Who affects whom

Places where one agent's change can break another agent's work: the same file, or a file that imports or calls it. Each line shows the state: not handled yet, changed (check), or already adapted. Below it, the files being changed now, with who edits, reads and plans to edit each, who locks it, its public API change and what uses it.

### Agent page

Click an agent anywhere. It shows what the agent is doing and its plan, what needs you about it, who it is connected with, its files, commits, locks and tasks, what it was told and what it did next, what it contributed, and a timeline. Buttons: Message, Wake…, Pause or Resume, See changes, Unlock its files.

### File page

Click a file anywhere. It shows who edits or reads it, who depends on it, its public API, its version on each branch and its history.

### System

How the daemon is doing: speed, volume, storage and whether the browser offers WebMCP.

## Command palette

Press `⌘K` (or `Ctrl+K`, or `/` outside a text field) to open the palette. Type to find pages, agents, files, tasks, decisions and notes, and to run commands:

- "Pause an agent…": or type `pause` and part of a name.
- "Freeze a file…": or type `freeze` and a path. It is a file of the project the page shows; with all projects shown, you choose which.
- "Message everyone…".

## Keyboard shortcuts

Press `g`, then a letter, outside a text field:

| Keys | Page |
|---|---|
| `g h` | Home |
| `g g` | Agents |
| `g a` | Activity |
| `g t` | Tasks & locks |
| `g b` | Branches |
| `g d` | Decisions & notes |
| `g w` | Who affects whom |
| `g s` | System |

Other keys: `⌘K` palette, `/` palette, `p` project switcher, `⌘\` fold the sidebar, `Esc` close.

## Sign out

"Sign out" is at the bottom of the sidebar and in the palette. On your own machine the browser shows the sign-in screen and gets no data until the next `state open`. On a server it ends your session and forgets the workspace link you opened.

## Desktop alerts

At the bottom of the sidebar, "Desktop alerts off" turns on browser notifications. The browser asks for permission once. While the page is open, each new item that needs you raises a notification with its title. Items with `info` severity do not. The setting is stored in the browser, per dashboard.

## Browser agents (WebMCP)

In a browser that supports WebMCP, the dashboard offers tools to an assistant running in the browser. Each tool drives the visible page, so you see what the assistant opens or changes. The System page lists what your browser exposes.

| Tool | What it does |
|---|---|
| `get_workspace` | Overview: items that need you with their actions, and every active agent. |
| `open_agent` | Open an agent and return what it is doing. |
| `search_activity` | Filter the Activity page and return the matching stories. |
| `open_branch` | Open a branch and say whether it looks safe to merge. |
| `open_file` | Open a file and return who edits and uses it. |
| `list_tasks` | Show tasks by status, words and owner. |
| `resolve_item` | Run an action listed on a "needs you" item. |
| `message_agent` | Send a message to one agent or everyone. |
| `control_agent` | Pause, resume or wake an agent. Wake spends tokens. |
| `freeze_files` | Freeze files or folders. |

The actions are meant to run only when you ask for them.

## Related

- [Agents](agents.md): how pause, freeze and wake reach an agent.
- [Connect machines](connect.md) and [Security and data](security.md).
