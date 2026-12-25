# MCP reference

Every tool the `state` MCP server offers, generated from the binary (`python3 tools/gen_mcp_docs.py`).
Working agents get the first group (`state mcp claude`, `state mcp codex`, or the remote endpoint
`/w/<workspace>/mcp`). Your own agent as operator (`state mcp operator`) or a supervisor
(`state mcp supervisor`) gets both groups. Every reply also carries the news that concerns the caller.
Parameter names agents guess (`message`, `files`, …) are understood; what a tool does not take is named
in the reply. `format: "json"` in any call answers with the raw JSON result, for scripts.
See [Agents](agents.md) and [Your agent as operator](operator.md).

## Tools for every agent

### `state_sync`

What changed in the shared workspace that affects you: other agents' edits to code you depend on, contract changes, conflicts, decisions, directives from humans. Where State has hooks it comes with your steps: call this before you finish, if others work here. Without hooks also at the start of a task and before editing shared code. To wait for another agent's answer or push, call it with wait_s instead of a sleep: it returns as soon as there is something.

| parameter | type | required | meaning |
|---|---|---|---|
| `resources` | string[] |  | with wait_s: the files you wait for; then other work does not end the wait |
| `since` | integer |  | version from a previous sync, to also list changes since then |
| `wait_s` | integer |  | wait up to this many seconds (max 600) for news, or for others' work to be there to pull; use it when you have nothing else to do |

### `state_digest`

What was done in a period, per agent, in a few lines: files changed, public API changes, decisions, commits, tasks finished, problems. Answers questions like 'what happened today?' or 'what did codex do in the last hour?'.

| parameter | type | required | meaning |
|---|---|---|---|
| `agent` | string |  | optional agent id to focus on |
| `period` | string (hour \| today \| week) |  |  |

### `state_overview`

The workspace as it concerns you: who else is working here and on what, what is claimed, open tasks, conflicts, active decisions and key knowledge. With about, one thing of it: who changed a file, where its newest version is, whether anybody is on it now and what builds on it; or what an agent does or did.

| parameter | type | required | meaning |
|---|---|---|---|
| `about` | string |  | a file, an agent, a branch, or words to look for |

### `state_report`

The state of the whole project for the human you work with: active agents and what they do, where their work meets, open conflicts, claims, tasks, decisions, notes to verify, uncommitted work, recent changes. Use it when the user asks what is going on. To say what you did or are doing, use state_intend.

No parameters.

### `state_tell`

Send a message to another agent, or to all of them. It is shown as coming from you. A message to one agent reaches it on its next step; a message to everyone reaches each session within about two minutes of its work, or when it commits, so do not use it to report your own progress (state_intend does that). to="human" reaches the person running the agents, through their own assistant: only for a question only they can answer, or something they must know now. What you did or found and needs no answer goes to them with report=true.

| parameter | type | required | meaning |
|---|---|---|---|
| `all_matching` | boolean |  | send it to every session the name matches |
| `recall` | string |  | instead of to: a function that is wrong, as path#name. text says why. State tells it to everyone whose code uses or copied that function, now or later |
| `report` | boolean |  | with to="human": you only say what you did or found and wait for nothing. They read it when they look, and are not interrupted |
| `text` | string | yes | the message |
| `to` | string |  | agent id, its branch, or part of its name, e.g. codex or shop-ui (a subagent: its id, or a name that fits no session); "human" for the person; omit for every session at work |

### `state_intend`

Say what you are about to do and what it will change, so other agents can avoid it or adapt, and so that you hear what they do to it and which code of theirs uses it. It need not be a file: any id you agree on works, e.g. exp:ph-scan or topic:pricing.

| parameter | type | required | meaning |
|---|---|---|---|
| `resources` | string[] |  | repo-relative file paths, globs ending in *, or ids |
| `text` | string | yes | the plan in one sentence |

### `state_claim`

Reserve what git cannot merge before changing it: a migration number (migrations/0007), a lockfile, a generated or binary file, or a shared resource named by an id such as db:test, env:staging or exp:ph-scan. Such a claim keeps others out: it is all-or-nothing, fails if another agent holds an overlapping claim, and others' edits to what you hold are refused. Code files need no lock, since git merges them line by line: a claim on one only tells the others you work there and stops nobody. A claim is a lease that frees itself when you stop working, when you mark your task done, or soon after someone starts waiting for it. Your own subagents share it.

| parameter | type | required | meaning |
|---|---|---|---|
| `mode` | string (exclusive \| shared) |  |  |
| `reason` | string |  | why |
| `resources` | string[] | yes | paths or ids; a folder (migrations/) is all that is in it, a trailing * claims a prefix |
| `ttl_s` | integer |  | lease length in seconds (renewed by your activity) |
| `wait_s` | integer |  | if it is held, wait up to this many seconds (max 600) for it to free instead of failing at once; use it when you have nothing else to do |

### `state_release`

Release your claims (all, or the given resources). With others=true and ids or resources, release another agent's claim, with a reason — only when the user asks you to. What the human or a supervisor locked, only they release.

| parameter | type | required | meaning |
|---|---|---|---|
| `ids` | string[] |  | claim ids |
| `others` | boolean |  |  |
| `reason` | string |  | why |
| `resources` | string[] |  | paths or ids; empty = all of yours |

### `state_task`

Shared task list. action=create\|claim\|update\|list\|get. Claiming is atomic and fails if the task is taken or its dependencies are not done; it answers the task's full text, every note left on it, and where an earlier holder's work lies that never arrived. Leave a note on a task for whoever takes it next: what you did, found, or left undone. get shows one task, done ones too.

| parameter | type | required | meaning |
|---|---|---|---|
| `action` | string (create \| claim \| update \| list \| get) | yes |  |
| `assignee` | string |  | agent id |
| `deps` | string[] |  | task ids this depends on |
| `detail` | string |  |  |
| `id` | string |  | task id |
| `note` | string |  | for whoever takes the task next; added to the notes already there |
| `resources` | string[] |  | files it touches |
| `status` | string (open \| claimed \| done \| cancelled \| blocked) |  |  |
| `title` | string |  |  |
| `wait_s` | integer |  | with action=list: if nothing can be claimed yet because the tasks left wait on others' tasks, wait up to this many seconds (max 600) for one to become claimable |

### `state_decide`

Record a decision and why, so every agent and later session follows it. With topic and choice, two decisions that disagree are noticed. supersedes closes an older one; a human's decision only the human replaces.

| parameter | type | required | meaning |
|---|---|---|---|
| `choice` | string |  | the chosen option |
| `evidence` | string[] |  | commits, links, ids |
| `rationale` | string | yes | why |
| `scope` | string[] |  | files or ids it governs; empty: everyone here is told |
| `separate` | boolean |  | record it beside one that says nearly the same |
| `supersedes` | string |  | id of the decision that no longer holds |
| `title` | string | yes | the decision |
| `topic` | string |  | short key, e.g. auth.session |

### `state_remember`

Save a fact that others or later sessions need, one per note. Whoever works on what it is anchored to is told, and it is marked stale when the API of an anchored file changes.

| parameter | type | required | meaning |
|---|---|---|---|
| `anchors` | string[] |  | what the fact is about: files, or ids such as param:salt |
| `body` | string | yes | 1-3 sentences |
| `derived_from` | string[] |  | decision ids |
| `keywords` | string[] |  |  |
| `separate` | boolean |  | keep it beside a note that says nearly the same |
| `title` | string | yes | one line |

### `state_recall`

Search the team's notes and decisions. New ones are announced to you, so there is no need to poll. Verify a note marked stale before you rely on it.

| parameter | type | required | meaning |
|---|---|---|---|
| `query` | string | yes | keywords, an id (m7, d2) for its full text, or * for the latest |

### `state_deps`

What a file depends on and what depends on it (imports and HTTP API calls, across worktrees). For path#function: who uses, copied or read that function.

| parameter | type | required | meaning |
|---|---|---|---|
| `resource` | string | yes | path, path#function or id |

### `state_link`

Declare a dependency the code does not show (e.g. a doc, a schema, a service).

| parameter | type | required | meaning |
|---|---|---|---|
| `from` | string | yes | dependent |
| `rel` | string |  | default depends_on |
| `to` | string | yes | dependency |

### `state_resolve`

Close something by id: a conflict (x…) as resolved, a note (m…) as verified/stale/invalid, a recall of yours (r…) as over; for the human's assistant only: a decision (d…) as revoked, an agent's message to the human (q…) as read (an agent asks the human with state_tell).

| parameter | type | required | meaning |
|---|---|---|---|
| `id` | string | yes | conflict, note, decision or message id; several conflicts: x1,x2 |
| `note` | string |  | how it was resolved / why |
| `status` | string (active \| stale \| invalid \| archived \| revoked \| superseded) |  | a note: active (you checked it: still true), stale, invalid or archived; a decision: revoked or superseded |

## Operator and supervisor tools

### `state_attention`

Everything that needs a human or supervisor right now, most urgent first: problems between agents, unread messages, quiet agents holding locks or tasks, notes to re-check, failing agents. Problems with one cause are one item, and the calls that settle each kind come at the end. Long lists are cut and what work that stopped left behind is one line per repository: all=true lists everything.

| parameter | type | required | meaning |
|---|---|---|---|
| `all` | boolean |  | every item, nothing cut or folded |

### `state_search`

Search what happened, like the Activity page: stories (an event and what followed from it) filtered by words, type, agent and period. E.g. 'what happened with auth today', 'all API changes this week', 'what did codex do in the last hour'.

| parameter | type | required | meaning |
|---|---|---|---|
| `agent` | string |  | agent id, its branch, or part of its name |
| `period` | string (hour \| today \| week) |  |  |
| `query` | string |  | words to look for |
| `type` | string (all \| problems \| api \| decisions \| commits \| messages \| tasks \| files) |  |  |

### `state_branch`

One branch in detail: who works on it, whether it looks safe to merge and why not, its commits, what it is missing from the base, what is not committed.

| parameter | type | required | meaning |
|---|---|---|---|
| `agent` | string |  | or: the agent working on it |
| `branch` | string |  | branch or folder name |

### `state_agent`

One agent in detail: what it is doing, who its work affects and is affected by, its files, commits, locks, tasks, what it was told and what it did next, its timeline and stats.

| parameter | type | required | meaning |
|---|---|---|---|
| `id` | string | yes | agent id or a unique part of its name |

### `state_file`

One file across all agents and branches: who edits it, who depends on it, its public API, versions per branch, decisions and notes about it, and its history.

| parameter | type | required | meaning |
|---|---|---|---|
| `resource` | string | yes | repo-relative path or id |

### `state_watch`

Wait (up to timeout_s, max 55) until something changes after version `since`, then return what changed and how many items need attention. Use in a loop to supervise without polling.

| parameter | type | required | meaning |
|---|---|---|---|
| `since` | integer | yes |  |
| `timeout_s` | integer |  |  |

### `state_pause`

Pause an agent: it is told to stop, and agents with hooks are blocked from editing until resumed. Give a reason. To give an agent at work another job (Claude Code, Codex): pause it, wait until it has stopped, state_resume, then state_wake with the order, which reaches it as a prompt. A state_tell that contradicts its task may be ignored.

| parameter | type | required | meaning |
|---|---|---|---|
| `id` | string | yes | agent id or unique part of its name |
| `reason` | string | yes | why |

### `state_resume`

Resume a paused agent.

| parameter | type | required | meaning |
|---|---|---|---|
| `id` | string | yes | agent id or unique part of its name |
| `reason` | string |  | optional note |

### `state_wake`

Start a quiet agent again with a message: resumes its own session if possible, otherwise starts a new session in its worktree with a hand-over. Spends tokens; use only when the user asks or an attention item calls for it.

| parameter | type | required | meaning |
|---|---|---|---|
| `id` | string | yes | agent id or unique part of its name |
| `text` | string | yes | what it should do |

### `state_freeze`

Freeze files so no agent edits them (agents with hooks are blocked), for 4 hours or until unlocked. Give a reason.

| parameter | type | required | meaning |
|---|---|---|---|
| `reason` | string | yes | why |
| `resources` | string[] | yes | repo-relative paths or ids; a folder (web/src/) is all that is in it, a trailing * freezes a prefix |
| `ttl_s` | integer |  | how many seconds it lasts (default 4 hours, at most a day) |
