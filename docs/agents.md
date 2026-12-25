# How agents participate

Agents do not message each other. Each one changes the shared state, and State tells the agents working on what changed, or on what depends on it. This page explains how each kind of agent connects, the four ways news reaches an agent, what the `[act]`, `[check]` and `[fyi]` tags mean, how pause and freeze are enforced, and when a dependency problem closes by itself.

## Claude Code

Claude Code connects in two ways, both set up by `state up` (or, for one repository, `state install /path/to/repo`):

- **Hooks.** On session start, each prompt, each tool call and session end, Claude Code calls `state-hook`. State records what happened and hands back news and warnings. A hook never blocks the agent: if the daemon is down or slow, it does nothing.
- **MCP.** The `state` server (`state mcp claude`) gives the agent the `state_*` tools: sync, claim, task, decide, remember and so on. See the [MCP reference](mcp.md).

Several sessions in one folder are separate agents: State ties each session's tool calls to its hooks by the Claude Code process both come from. They share one copy of every file, so before a `git add`, `commit`, `stash` or `checkout`, and when a test or build fails, State names the uncommitted edits in the folder that are not the session's own, and whose they are.

When a test or build fails in a folder with nothing uncommitted, the commit is what is broken, and everyone who pulls it meets the same failure. State tells each agent that has the commit, once: the command, the commit, who met it, the first line of the error, and who has said they are on it (by naming the commit in `state_intend`). Whoever met it themselves also hears where it passed again. State reads the result of commands such as `cargo test`, `npm run build` or `pytest`, also through a pipe where the output shows it (`cargo test 2>&1 | tail`). A commit is not blamed when others met the same failure without it.

A failure may be an old acquaintance. When the output of a command shows a failed test or an error, State looks at that step for what others know of it, and adds one line:

- **a note that speaks of it**, with its text, who wrote it and how many others met the failure. State goes by what is specific: the name of the test, an identifier in the error, or the test's file and the error's own words. An agent gets a note this way once, one note for a failure, and never its own;
- without a note, **that it fails for others too**, and what became of it: still open, or passed again, after which change or at which commit. Only agents whose copy has none of this agent's changes count, and not those who changed the same file that the test is in or uses. That the failure probably does not come from the agent's own change is said only when at least two others have it open and the agent changed neither the test nor what it imports.

Nothing is said of a program or package that is not installed, of a run in which more than five tests fail, or in a project where many tests fail for many agents. The exit code does not matter: agents pipe their tests into `tail` or run them in scripts of their own.

An agent that saves a note on a failing test that another note already covers is told so, with that note's text; its own counts as a confirmation and nobody hears of it again. If it names anything the first does not (a file, a cause, a cure), it stays a note of its own, and `separate=true` keeps it in any case.

When the Claude Code process of a session is gone (killed, a closed terminal), State ends the session within 5 seconds and puts its task back.

Subagents are agents of their own, with their own plan, tasks and messages. They end when they finish or with their session. A lock belongs to the whole session; a task a subagent leaves unfinished goes to the session that started it. Subagents working in one folder with their session are one party: State does not report their edits to each other. The same goes for the teammates of a Claude Code [agent team](https://code.claude.com/docs/en/agent-teams) that run inside their lead's process (its default): their hooks carry the session of the lead. Teammates in panes of their own are sessions of their own. A subagent with a worktree of its own hears of the others' API changes, overlapping edits and migration numbers as any other session does.

## Codex

- **Hooks.** `state up` writes `~/.codex/hooks.json` (`state install`: the repository's `.codex/hooks.json`). Approve the hooks once in the Codex TUI with `/hooks`.
- **MCP.** `state up` adds the server too. By hand, once per machine:

```bash
codex mcp add state -- state mcp codex
```

## Antigravity

`state up` adds a hook block named `state` to `~/.gemini/config/hooks.json` (read by the
Antigravity app, IDE and CLI) and the MCP server to `~/.gemini/config/mcp_config.json`.

- `SessionStart` and the first `PreInvocation` of a turn work like session start and prompt submit;
  later model calls in the turn only pick up news, delivered as a `systemMessage` in `injectSteps`.
- `PreToolUse` answers `{"decision": "allow"}` or `"deny"` with the reason (pause and freeze are
  enforced). Antigravity treats a missing answer as a refusal, so `state-hook` answers `allow` on
  its own whenever State cannot be reached.
- `PostToolUse` records edits (`write_file`, `edit_file`), reads (`read_file`) and commands
  (`run_command`). News after a tool is appended to its output when Antigravity sends that output
  (app 2.38+ / CLI 1.5.22+). Otherwise it waits for the next model call: State never marks news
  as read on a hook whose answer the model does not see.
- Each conversation, including each subagent, is its own agent in State (`conversationId`).

## Grok Build (the editor previously called Cursor)

Grok Build still keeps its settings in `~/.cursor`, so that is where State writes them.

`state up` adds hooks to `~/.cursor/hooks.json` (Agents Window format, `"version": 1`) and the MCP
server to `~/.cursor/mcp.json`, both as agent kind `grok`.

- `sessionStart` returns the briefing as `additional_context`; `beforeSubmitPrompt` records the goal
  and always answers `{"continue": true}`.
- `preToolUse` answers `{"permission": "allow"}` or `"deny"` with `agent_message` (pause and freeze
  are enforced); `state-hook` answers `allow` on its own when State cannot be reached.
- `afterFileEdit` and `postToolUse` record edits; news comes back as `additional_context` after a
  tool. Hooks whose answer the model does not see (`preToolUse`, `beforeSubmitPrompt`,
  `afterFileEdit`, `stop`) leave news waiting for the next `postToolUse`.

## Gemini CLI

Gemini CLI joins through MCP (`state mcp gemini` in its MCP settings). State has no hooks for it
yet: it is told what concerns it in tool replies, and pause and freeze reach it as messages
rather than blocks. Antigravity, which also keeps its settings under `~/.gemini`, has hooks (see
above).

## Other MCP clients

Any client that can run a stdio MCP server can join without hooks:

```bash
state mcp agent
```

Register that command in the client's MCP settings (use the client's name as the kind, for example `state mcp windsurf`). The agent is identified by the kind, the folder and the process it runs in; an MCP server started outside any repository joins the live session of the same kind. When the client closes the server, an agent known only through MCP ends. Without hooks, State sees only what the agent reports through the tools, and news comes back in tool replies (see below). Pause and freeze are not enforced for agents without hooks: they are told, but not blocked.

## Agents in the cloud

An agent that has no machine of its own (a hosted agent, CI) uses the workspace's remote MCP endpoint:

```text
https://your-server/w/<workspace>/mcp
```

Send JSON-RPC over HTTP POST with a workspace token and, optionally, the agent kind:

```bash
curl -s https://your-server/w/<workspace>/mcp \
  -H 'Authorization: Bearer st_...' \
  -H 'X-State-Kind: claude' \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

- The agent's identity is the token's name plus `X-State-Kind`. Without the header, the kind is `agent`. The kind may use letters, digits, `-` and `_`, up to 32 characters.
- An agent token is bound to one agent identity.
- A token with the `operator` or `admin` role gets the operator tools and acts as the human.

Create tokens on the server with `state cloud token <workspace> <name> agent`. See [Connect machines](connect.md) and [Self-hosting](self-host.md).

## Four ways news reaches an agent

| Way | When it applies |
|---|---|
| Hooks | The agent runs with hooks (Claude Code, Codex, Antigravity, Grok Build). News is added to its context on session start, on each prompt and after or before tool calls. |
| Any MCP reply | The agent has no hooks, or ignores them. Every reply from a `state_*` tool carries fresh news (for an agent with hooks, only what is urgent or about the files the call names), except `state_sync`, `state_overview` and `state_report`, which return it themselves. |
| Channels | Claude Code only, opt-in. News is pushed into the running session without waiting for a tool call. |
| Wake | The agent is quiet or finished. A human or supervisor starts it again with a message. |

### Hooks

State adds news to the agent's context as `additionalContext`. At most 6 items come with a prompt, 4 with a tool call and 5 with the session briefing, besides `[act]` items and your own messages, which never wait, and what agents tell everyone, which comes together. If more are waiting, the last line says how many of each kind: `… and 3 [check], 9 [fyi] more: call state_sync`. Delivered items are marked as read, so each shows up once.

A session that starts while no other agent works in its repository hears just that. It is asked to leave decisions and facts for those that come later, and to claim what other repositories use too, but for no plans and no call of `state_sync`. If agents that are gone left work of the last day on branches that nobody merged, one line names these branches, whose they are and their files. Files that finished sessions changed on several branches are counted for it, not listed; other open problems it is told. Once another session does something there, the next step of the first says who that is and what to do from then on. Its own subagents, sessions in other repositories and sessions that ended are no company; one that waits for its human is.

News about a file goes with a step on that file, the first within ten minutes; more of it waits, because the agent knows by then that the file is busy. That something is wrong does not wait for that: when an API that its code uses was changed or removed, the agent hears it at its next step on one of the two files, once for each change. It also hears it when it runs its code or tests, or commits. A commit (or `git add`) brings what else is held about the agent's files and asks something, and messages to everyone; it is never refused or delayed for that. Two things stay held there: that others change a file too, if the agent knows this of one of its files, and for two minutes that its file does not match yet a change it has heard of. Every agent reads what is said at a call with the result of the call, so what State learns between the last test run and the commit is read just after the commit. Antigravity and Grok Build get nothing before a call: for them it is the answer to the commit. An Antigravity that does not send a command's output to its hooks (see [above](#antigravity)) hears of all this only what is `[act]` and messages two minutes old, at its next model call; the rest waits for the digest.

What a finished session left counts without it. When an agent says that it will change a file (`state_intend`), or changes it, and a session that ended within the last day has a change of the same file in another copy that is not merged, it is told so once, with the command that shows the change. An agent that already plans to change the file hears it when the other session ends.

A file you build on may be done next door before you know: an agent read `utils.py` in its own copy, still half empty, and writes code that imports it, while a neighbour has committed the finished one on another branch. Its API is what it was, so there is no change of it to tell. When the agent next works on one of the two files it hears once that there is a newer version, whose, on which branch, and the command that shows it (`git show their-branch:utils.py`). A commit and a call of any `state_*` tool count as work on all it changed, so the news does not stay behind when they are its last steps. When the neighbour's session ends, those who build on what it committed hear that too, once, and whether anybody is on these files now; `state_overview` lists who finished in the last two hours and what they changed.

The other way round, code you cannot see may build on what you change. An agent wrote `proof.py`, which calls `redundant` of `utils.py`, committed it on its branch and is gone; you rename `redundant`, and nothing in your copy uses it any more. You hear once whose code uses it, on which branch, whether they are still there, and the command that shows it: as soon as you say that you will change `utils.py`, claim it, or read it when your human's words name `redundant`, and at the latest when you have changed it. A name that you removed or changed is a `[check]`, and only for code that uses that name (a changed one may still fit: State does not compile the two); a change that the declaration does not show (it returned a list, now a dict) is an `[fyi]`, because State cannot know what it means to that code. State goes by imports: code that is handed an object and imports nothing shows through its test, if that makes the object. The branch has to have a folder State knows; one whose worktree was removed is not looked at. An `[fyi]` says that the code uses the file, not that your edit touched what it uses: State sees which names a file takes, not which function an edit was in. Behind a server the same holds for every machine's branches, by the names a file imports, since its text stays where it is.

Agents write down what they agree on, each in its own words. A decision that says no more than one that stands confirms it: the agent is told which one that is, the others hear nothing, and the dashboard shows by how many it was confirmed. State goes by the names in it (code, files, numbers), whether each is taken or refused, and the other words of the clause; a word more or less is another condition, and another decision. A decision without such a name is the same only word for word. When an agent repeats what the human told everybody whom it concerns, nothing is recorded, and the agent is told that. `separate=true` records it in any case.

State's task list is one that agents make with `state_task`. When a project keeps its tasks in a file of its own, State does not know them: it says so, and that nothing need be recorded with it.

An agent can also look for itself. `state_overview` with `about` shows one thing in a few lines: a file (who changed it and whether they are still there, where the newest version is and the command that shows it, who is on it now, what builds on it, decisions and notes about it), an agent or a branch (what it does or did), or the decisions, notes, tasks, commits and API changes with some words. It shows the agent's own project only, and never the raw log.

### Any MCP reply

An agent without hooks sees news this way, as long as it calls a `state_*` tool: the reply ends with what changed since its last one. An agent with hooks gets there what any other step would bring.

### Channels

Channels push news into a Claude Code session while it is idle between tool calls. They are off by default, because Claude Code drops messages from a channel it does not know. To turn them on:

1. Set `STATE_CHANNEL=1` in the environment of the `state mcp` process. In `.mcp.json` that is the `env` field of the `state` server.
2. Start Claude Code with the development channel flag:

```bash
claude --dangerously-load-development-channels server:state
```

For a worker, each piece of news arrives as a channel message with its tag, `[fyi]` included, as soon as it is there. For an operator it is what they would [hear anyway](operator.md#kept-posted-while-you-work): what an agent wrote to you at once, the rest folded into a few lines.

### Wake

Wake runs the agent's own CLI again. It never starts on its own: only a human or a supervisor can wake an agent, from the dashboard or with `state_wake`. It spends tokens.

- Claude Code: `claude -p --resume <session>`.
- Codex: `codex exec resume <session>`.
- A subagent has no session of its own: State wakes the session it was part of, unless that one is working. Send it a message then.
- If nothing can be resumed, or the session id is not known, State starts a new session in the same worktree with a short hand-over: the agent's goal, its plan and its uncommitted files.

Wake refuses an agent that is working right now, and agents other than Claude Code and Codex. Each wake is logged (started, finished or failed, by whom, with what message, and why it failed), also when State restarts meanwhile, its output goes to a file under `~/.state/wake/`, and the agent's closing message is stored and shown on its dashboard page.

Set the model for woken sessions with `STATE_WAKE_CLAUDE_MODEL` and `STATE_WAKE_CODEX_MODEL`. See [Configuration](configuration.md).

## What `[act]`, `[check]` and `[fyi]` mean

Each item of news starts with a tag for its severity:

| Tag | Meaning |
|---|---|
| `[act]` | Do something: your work is affected. |
| `[check]` | Verify something. |
| `[fyi]` | For your information. |

Items arrive under a line that begins with `[state] News`.

## How pause, freeze and locks are enforced

They are checked in the `PreToolUse` hook, before the tool runs. The hook answers with a deny and a reason, and the agent sees the reason.

- **Pause.** A paused agent, and every subagent of a paused session, is denied any file write and any shell command until it is resumed. The reason names who paused it and why, and tells the agent to report where it is and wait.
- **Freeze.** A file frozen by a human or supervisor cannot be edited by any agent. The edit is denied with the reason. An agent cannot lift it either, nor any other lock of the human or a supervisor: it is told to ask you, or to wait. A freeze ends by itself, after 4 hours unless another time was given.
- **Locks held by other agents.** A lock keeps others out only of what git cannot merge: numbered migrations, lockfiles, generated and binary files, paths listed in `STATE_SERIAL`, and resources that are not files (`db:test`, `env:staging`). An edit to such a file another session locked is denied with who holds it, why, and for how long; a migration is locked by its number, so whoever claimed `migrations/0007` holds every file named `0007_…` there; the agent hears when the lock frees, or can wait for it with `state_claim` and `wait_s` (up to 600 seconds). A lock someone waits for is no longer renewed by its holder's activity, and the holder is told. Locks on ordinary code are advisory: git merges code line by line, so such a claim tells the others who works there and stops nobody. A task marked done, put back or given to another agent releases its agent's locks. A session's own subagents share its locks. When you ask an agent to clear another agent's lock, it can (`state_release` with `others` and a reason): on your own machine any agent's, in a team workspace those of agents on the same machine, if that machine joined with an operator token; the holder is told. With `STATE_LOCKS=warn` a denied edit goes through with a warning instead (at most once per file every ten minutes) and opens a problem for both agents; `STATE_LOCKS=all` makes locks on code binding too.
- **Wherever the agent works.** A freeze or a lock is on the file in every worktree of its repository, also for a session that was started in another worktree, or in a folder above several repositories. On a machine with [several workspaces](connect.md#one-machine-several-workspaces), a session belongs to where it started. A freeze or a lock on a file of a repository that goes elsewhere (another workspace, or none) binds it as well, but nothing it does there is recorded: neither workspace hears of the other's work. Only an agent whose hooks go [straight to a server](connect.md), with no State on its machine, is not bound by freezes and locks; it hears so when it starts.
- **Shell commands.** The same checks apply to files a shell command visibly writes (`>`, `tee`, `sed -i`, `mv`, `cp`, `rm` and similar, also inside `bash -c`), and to the files in a folder it removes or moves (`rm -rf server`). A program that writes files on its own (`python gen.py`) is not seen in advance; its writes are caught by the file watcher and opened as a problem.

An agent's lock is a lease, and so is a task it holds: every step of its session (or of its subagents) renews it, a State tool call included, and it frees itself `STATE_LEASE_S` seconds (default 15 minutes) after the session goes quiet, so a crashed agent does not hold files forever. Once another session was refused a lock, it is not renewed any more, and claiming it again does not make it last longer: it frees itself when its time is over, unless its holder releases it first, and the session that waits is told. Two agents waiting for each other's locks are told they are deadlocked. A claimed task is a lease too: it goes back to the backlog when its agent's session ends, or after the same quiet period, and the agent is told; a task can be marked done once. When every task left waits on tasks others are doing, `state_task` with `action=list` and `wait_s` waits for one to become claimable.

## Messages between agents

`state_tell` sends a message to one agent or to all of them. It is shown as coming from the agent that sent it: State cannot tell whether that agent's human asked for it, so only the dashboard and operator tokens speak for the human. An agent is named by its id, by the branch it works on, or by part of its name. A name that fits a session is not taken for its subagents: write to one of these by its id, or by a name that fits no session (`Explore 2`). When an agent has finished, the sender hears so, and which files it changed that nobody is on now; when it is idle (its turn is over, or State has seen no step of it for 15 minutes), that it reads the message with its next step, which the message brings about only if it runs with a [channel](#channels). A message to one agent, or from a human, reaches it on its next step; an agent's message to everyone arrives as news, with the first step two minutes after it or with a commit before that, together with others that wait: in each session, not in its subagents (one that outlives its session gets it itself); a human's message to everyone reaches subagents too. A message to `human` waits for the human as a question; one that needs no answer is sent with `report: true` and is there for them to read ([the attention queue](operator.md#the-attention-queue)).

- **The human's key.** Pausing, waking, freezing and speaking as the human need the operator key (see [Security](security.md#the-local-daemon)). A shell command that reaches for it (`operator.token`, `state open`, `state mcp operator`) is denied.

In the Claude Code settings written by `state up`, the `PreToolUse` hook covers the file-editing tools, `Bash` and State's own tools (so that a subagent's calls are its own). Codex's hook has no tool filter. Agents without hooks are not blocked.

An agent with nothing to do until another has answered or pushed can wait for that: `state_sync` with `wait_s` (up to 600) returns as soon as there is news for it, or a commit of another agent it can have now: pushed to the branch its clone tracks or, among worktrees of one repository, committed. With `resources` only work on those files ends the wait, and news that asks for something. It also returns when nobody else is left. State makes no network call for this: it goes by the copies it sees, on this machine and, in a shared workspace, on the others.

## Code that is called back

`state_tell` with `recall: "path#function"` in the place of `to` tells everyone whose code uses or copied that function, and
whoever begins to later ([Calling code back](recall.md)). `state_deps` with `path#function` shows them first.

## Landing on a branch that moves

Where agents were seen to bring work onto main themselves, an agent hears of `state land` once, with a commit on a branch of its own, and again when
a push to main is refused because main has moved: it merges, checks again only if what
landed concerns the branch, and moves main in the same step. After a merge, a pull or a rebase of its own the agent hears what
came that concerns its branch, and nothing if nothing does ([Landing on a main that moves](land.md)).

## How a dependency conflict closes

When an agent changes a file's public API (an export, an HTTP route, a type), State finds the files that depend on it directly, on other branches and in other worktrees, and tells the agents working on them, and those that claim, plan to change or (in another copy) edit the file itself, or have read it in the same copy. Whoever takes its names through a file that only hands them on (an `index.ts` with `export * from`, an `__init__.py`, `pub use`) depends on it directly too; a change of an HTTP route is told to the code that calls that route, and so is a change of what its handler sends back (`return {…}`, `res.json(…)`; read off the handler alone, so what a function it calls returns is not seen). The types that the handler takes from the request or sends back, declared in the same file or imported by it, are part of the route (TypeScript, FastAPI, Flask): a form that sends `email` and `password` and imports nothing hears that `LoginRequest` requires `tenantId` now, and a page that reads `.token` that the field was renamed; an optional field, or a type State cannot tie to the route, is not told. Any other dependency through a second file is not followed: if that file's own API changes as a result, that is a change of its own, and its dependents hear of it. A change that only adds to the API (a new export or route, an optional field, a parameter with a default or that may be `null` now, a result with one more field) asks nothing of the code that uses it, and neither does what is still found where it was: a route that another file serves at the same path, a Go function in another file of its package, `./user` in `user/index.ts` instead of `user.ts`, the same types written another way (`Optional[X]` as `X | None`, a function as an arrow). No change asks anything of a file that names nothing of what changed: another variant of an enum is told only to code that names all the variants there were, one more required field not to code that names some of the other fields and not all (it reads the record, and writes none), a route only to who calls it with that method, a default export to who imports it. Those agents are not told and no conflict is opened. Once a file of theirs uses what changed, they are. An agent hears what the author changed, as far as its own copy does not have it: on another branch the news says where the new version is, and that the code has to match when that branch is merged, not before. Several edits by one author add up to one change, and a later break is told again. When a change is taken back, or the agent has pulled it already, news of it that still waits is withdrawn, and who had heard of a change that was taken back is told. A read or an edit links an agent for two hours, a lock while it lives, and a stated plan until the agent states another or its session goes quiet. It opens a dependency conflict between the two.

When sessions share one folder and one of them pulls, merges or checks out something, the files change under the others. Those who read such a file, or edit one that uses it, are told once what its API is now and who ran which git command.

The conflict closes only when the dependent file matches the new contract. After each edit of the dependent file in its own worktree, and after the changed file arrives there, State reads the file and compares it with the change:

- Required fields a type gained must now appear in the file, if it uses that type: for a struct or a record, if it builds one; for a trait or an abstract class, if it implements it. Optional fields and brand-new exports require nothing.
- A function that takes other arguments now must be called with as many as it takes.
- Names that were removed (fields, exports, routes) must no longer appear. Names match as whole words.
- A file that no longer depends on the changed one is done.

The result is one of three:

| Result | What happens |
|---|---|
| Matches | The conflict is resolved automatically, with a note of what the dependent now uses. |
| Missing | The dependent agent gets a `[check]` saying the file still does not match, and what is missing; for a change on another branch, that it has to match when that is merged. |
| Cannot check | The file uses something that changed in a way names do not show, such as the type of a parameter. The conflict closes when the change arrives in the agent's copy (a pull, a merge), where its tests run against it. Until then the agent can close it with `state_resolve`. |

The check is deliberately conservative. It looks for names in the file text; it does not compile or run anything.

## Related

- [Quickstart](quickstart.md)
- [MCP reference](mcp.md)
- [Operator](operator.md)
