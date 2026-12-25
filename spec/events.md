# Events (State protocol 0.1, event schema version 1)

Every event is `{"seq", "ts", "v", "actor", "idem"?, "cause"?, "body"}` ([protocol.md §2](protocol.md#2-the-event-log));
the body is `{"type": "<kind>", …}` with the fields below. Fields marked *opt* may be absent and
then take the default given. The JSON Schema is [`schemas/event.schema.json`](schemas/event.schema.json).

**Apply** says what folding the event into the state does (`State::apply`, `src/model.rs`). The
fold MUST do exactly this and nothing else ([LOG-8]). Events about an id the state does not hold
(an unknown agent, claim, task …) change nothing unless said otherwise. "Sign of life" means the
agent's `last_seen` becomes the event's `ts`.

**Who appends it** names where events of the kind come from in State: a method of
[methods.md](methods.md), a hook ([protocol.md §9](protocol.md#9-hooks)), the reactor (derived
in the same step), the timer tick, git scanning, or an edge push.

## Shared object types

**Claim** `{id, agent, resource, mode, reason, created, expires, lease_ms (opt, 0), waiters (opt, {}), asker (opt)}`:
`mode` is `exclusive` or `shared`; `waiters` maps agent id → ms of its last refusal;
`asker` is the subagent that asked for a claim held in its session's name.

**Task** `{id, title, detail (opt ""), status, assignee (opt null), created_by, deps (opt []), resources (opt []), created, updated, note (opt null), notes (opt []), left_by (opt null), taken (opt)}`:
`status` is `open`, `claimed`, `blocked`, `done` or `cancelled`; `notes` holds the notes left on it,
the oldest first, each `{by, ts, text}`, and `note` the text of the last one an agent or an operator
left. A server MAY keep only the newest notes (State: 50, dropping its own first).
`left_by` is the agent that held the task last, while nobody holds it; `taken` is when it last
changed hands.

**Decision** `{id, title, rationale (opt ""), topic (opt), choice (opt), scope (opt []), evidence (opt []), status, supersedes (opt), by, created, history (opt [])}`.

**Memory** `{id, title, body, keywords (opt []), kind (opt ""), anchors (opt []), derived_from (opt []), status, status_reason (opt), provenance, confirmations, importance, created, updated, fingerprint}`:
`status` is `active`, `stale`, `invalid` or `archived`; `importance` 0–5; an **Anchor** is
`{resource, contract (opt), hash (opt)}`.

**Edge** `{from, rel, to, by (opt "")}`: a declared dependency, `rel` usually `depends_on` or `uses`.

**Worktree** `{path, repo, name, branch, head, subject, dirty: [{path, status, add, del}], agent (opt), updated, base (opt ""), ahead (opt 0), behind (opt 0), origin (opt ""), upstream (opt ""), unpushed (opt 0), unpulled (opt 0), trial (opt): {files, since (opt 0)}, store (opt ""), more (opt 0), runs (opt []): [Run], fails (opt []): [Failure], gone (opt false), was (opt "")}`. `store` names the git repository the worktree belongs to on its machine: two worktrees with the same one see each other's branches, clones do not. `dirty` lists the uncommitted files; `more` counts those it leaves out: a server MAY leave out untracked files that no agent touched. `gone` says that the worktree was removed: no worktree in the state has it. `was` is the identifier the project had until now, when it got another one; no worktree in the state has it either.

A **Run** is `{command, commit, ok, open (opt false), error (opt ""), by, ts, mends (opt [])}`: how
a command that tests or builds the code last went in that worktree ([HOOK-19](protocol.md#94-observing-edits)).
`commit` is where HEAD was, with nothing uncommitted; one that passed with changes that are not
committed yet is `open`, and once they are, unedited since, `commit` is theirs. When a worktree is
removed, another one of the repository on that machine takes over its runs. `error` is the first line of the
error; `mends` lists the commits in the history of `commit` where such a command had failed.

A **Failure** is `{file (opt ""), test (opt ""), error (opt ""), note (opt ""), met: [{by, ts, commit (opt ""),
command (opt ""), over (opt): {ts, commit (opt ""), files (opt [])}}]}`: a test or an error that failed for agents
in that worktree, committed or not ([HOOK-22](protocol.md#94-observing-edits)). `test` is its name in `file`;
`error` is the error without its numbers, folders and long values; `note` is the note that speaks of it.
`met` has each agent once: when it first met the failure, where HEAD was, and `over` once it passed again
for it, with the files it had changed in between. A removed worktree's failures go to another one, as its runs do.

**Commit** `{sha, repo, worktree, branch, subject, author, ts, files, agent (opt)}`.

**Conflict** `{id, key, kind, severity, title, detail, agents, resources, refs (opt []), status, created, resolved_by (opt), resolution (opt), resolved_at (opt), check (opt)}`:
`status` is `open` or `resolved`; `key` identifies the situation, so one open conflict exists per key.

**Notification** `{id, agent, kind, severity, text, refs (opt []), created, acked (opt false), key (opt ""), from (opt null)}` (`from` is `"human"` when an operator said it: their note, decision, pause or resume):
`parts` (opt []) lists, in a notification of kind `recall`, what of the agent's work it is about.
`severity` is `high`, `warn` or `info`; a notification with a non-empty `key` replaces the
recipient's unacknowledged ones with the same key.

**Recall** `{id, resource, name, line (opt 0), why, by, created, print: {scheme, tokens, exact, shape, sketch (opt [])}, closed (opt): {by, at, note (opt "")}, told (opt {}), heard (opt [])}`:
a function that was called back, by the file and the name it had there. `print` is what its code is
known by, made by the server's `scheme`; prints of two schemes cannot be compared. `told` maps an agent to the
Parts it was told of; `heard` lists the agents that have read it.

**Part** `{recall, worktree, file, name (opt ""), how, of (opt ""), shape (opt "")}`: a place in somebody's work that a
recall is about. `how` is `has` (the recalled code itself), `uses`, `copy` or `alike` (a changed copy); `name` is the
function there, empty for the file as a whole; `of` the name of the copy that it uses.

**FileVer** `{hash, contract (opt), exports (opt [])}`: a file's content hash, the hash of its
export surface, and the surface itself.

**PlanItem** `{text, status, id (opt "")}`: `id` is the tool's own id of the step, where the tool
changes its list one step at a time (Claude Code's `TaskCreate` and `TaskUpdate`).

## The 35 kinds

### Agents

| Kind | Fields | Apply | Who appends it |
|---|---|---|---|
| `agent_seen` | `agent, kind, name, session, cwd, repo (opt), worktree (opt), branch (opt)` | Insert the agent if new (`first_seen = ts`, status `active`); set kind, name, session, cwd, repo, worktree, branch; sign of life; status `active` unless `ended`. If `worktree` names a known worktree, its `agent` becomes this agent | Hooks, first MCP/RPC contact, edges |
| `agent_state` | `agent, status` | Set the status (`active`, `idle`, `ended`); `last_seen = max(last_seen, ts)` | Hooks (`Stop`, `SessionEnd`), `mcp.closed`, tick, edges |
| `agent_owner` | `agent, owner, owner_name` | Add `owner` to the workspace's owners; set the agent's owner and owner name | Cloud, from the token an agent came through |
| `agent_control` | `agent, paused, by, reason` | `paused`: the agent's `paused = {by, reason, ts}`; else clear it | `agent.control` |
| `intention` | `agent, text, resources (opt []), source, plan (opt [])` | The agent's intention becomes `{text, resources, source, ts, plan}`, keeping from the previous one: the plan if none given; the text if none given, or if `source` is `prompt` and the new text is under 30 characters; the resources if none given; the source `declared` if no resources are given and its resources (not empty) or its text are kept, and then `stated`, the text the agent declared and when. Sign of life | `intent.set` (source `declared`), hooks (`prompt`, `plan`), edges |
| `asked` | `agent, text` | Unless it is the last one there, append `text` to the agent's `asked`; of more than three keep the first and the last two. Sign of life | Hooks (`UserPromptSubmit`), when a prompt says more than the goal taken from it. A cloud server and an edge MUST NOT append it: the human's words stay on their machine |
| `wake_requested` | `agent, by, text`; `by` is an operator id (`human`, `human <name>`, or one that begins with `supervisor`), and an event naming anyone else is invalid | Nothing | `agent.wake` in a cloud workspace: the agent's edge starts its tool |
| `wake` | `agent, by, text, phase, detail (opt "")` | Nothing | `agent.wake` on a local server, and edges (phases `started`, `finished`, `failed`). Logs before State 0.2.0 also have phase `requested`, which asks for nothing now |

### Files and code

| Kind | Fields | Apply | Who appends it |
|---|---|---|---|
| `touched` | `agent, resource, action, worktree (opt), file (opt FileVer), via (opt ""), recalled (opt [Part])` | In `touches[resource][agent]`: if `via` is `sync`, nothing; else if `action` is `read`, `last_read = ts`, `reads += 1`; else `last_write = ts`, `writes += 1` and the agent's `writes += 1`. Set its `worktree`. With both `worktree` and `file`: `files[resource][worktree]` becomes `file`, keeping the stored `exports` when `file.exports` is empty and the contract is unchanged. If `action` is `delete`, remove `files[resource][worktree]`. (`action` is `read`, `write`, `delete`, or `edit`: a write to a numbered migration the base branch had before this step, which takes no number.) `recalled`, what of recalled code the edit began to use or copy by the machine that has the file, changes nothing here. Sign of life | Hooks (`PostToolUse`), git scanning, edges |
| `contract_changed` | `agent (opt), resource, worktree (opt), removed, added, contract (opt), exports (opt [])` | With `worktree`: `files[resource][worktree]`'s contract and exports become these. The change it belongs to ([protocol, 11.4](protocol.md#114-guarantee-3-who-hears-of-a-change)) becomes the resource's latest: `{agent, worktree, ts, seq, removed, added, contract, exports, notified, first, branch, since, undone, told, heard (opt)}`, with `removed`/`added` the difference over all its edits, `first` the `seq` of the first, `branch` the one checked out in the worktree, `since` the `seq` each line came with, `undone` the lines that one edit of the change took out or brought and a later one put back or changed again (`{from, to, back}`: the two `seq`s, and whether the line is there again), `told` the `seq` up to which each agent was told of it, `heard` the same for news it has seen (`acked`). The other changes to the resource that still stand or have something in `undone` and are not over two hours old are in `other_changes[resource]` | Hooks via the index, edges |
| `worktree_state` | `wt` (Worktree) | Insert or replace `worktrees[wt.path]`, keeping the stored `agent` when `wt.agent` is absent. With `wt.gone`: remove `worktrees[wt.path]`, and `files[resource][wt.path]` of every resource (a resource left without versions goes too). With `wt.was`: first carry everything under that project over to `wt.repo` ([EDGE-9](protocol.md)), and note it in `renamed[wt.was]` | Git scanning, edges |
| `commit` | `commit` (Commit) | If a commit with this `sha` is held: replace it when it has no `agent`, else nothing. Otherwise put it first; keep the latest 300 | Git scanning, edges |
| `edge_set` | `edge` (Edge), `removed` | Remove every edge with the same `from`, `rel`, `to`; unless `removed`, append `edge` | `edge.add`, `edge.remove` |

### Claims

| Kind | Fields | Apply | Who appends it |
|---|---|---|---|
| `claim_acquired` | `claim` (Claim) | Insert `claims[claim.id]` | `claim.acquire`, `lock.freeze` |
| `claim_released` | `id, by, reason, resource (opt "")` | Remove `claims[id]` (and remember it for the reactor of this step only; not part of the state) | `claim.release`, `task.update`, tick (`by: "system"`), reactor (session ended), `claim.acquire` (`reason: "renewed"`) |
| `claim_renewed` | `id, agent, expires` | `claims[id].expires = max(expires, its expires)`, if `id` is a claim's (it may be that of a task the agent holds); the agent's `last_seen = max(last_seen, ts)` | Hooks, tool calls, edges |
| `claim_blocked` | `agent, claim, resource` | `claims[claim].waiters[agent] = ts` | `claim.acquire` (refused), hooks (`PreToolUse` refused), edges |

### Tasks, decisions, memory

| Kind | Fields | Apply | Who appends it |
|---|---|---|---|
| `task_created` | `task` (Task) | Insert `tasks[task.id]`, `taken = ts` if it has an assignee; its `note`, if given, is its first in `notes`, by `created_by` | `task.create` |
| `task_changed` | `id, status (opt), assignee (opt), note (opt), edit (opt: {title (opt), detail (opt), deps (opt), resources (opt)}), by` | If given: set `status`; set `assignee` (empty string clears it, and `left_by` becomes who held it; anyone else clears `left_by`); add `note` to `notes`, and set `note` unless `by` is `system` or `reactor`; replace each field `edit` gives. `taken = ts` if it gives `assignee` or status `claimed`; `updated = ts` | `task.claim`, `task.update`, tick, reactor |
| `decision_recorded` | `decision` (Decision) | Insert `decisions[decision.id]` | `decision.record` |
| `decision_status` | `id, status, by (opt)` | Append `"<ts> <status>[ by <by>]"` to its history; set its status. `active`, by an agent, of a decision that is active: that agent decided the same (M-DEC-1) | `decision.status`, `decision.record` (a confirmation), reactor (`superseded`) |
| `memory_stored` | `memory` (Memory) | Insert `memories[memory.id]` | `memory.remember` |
| `memory_confirmed` | `id, agent, anchors (opt [])` | `confirmations += 1`; add `agent` to provenance if absent; replace or add each anchor by resource; `updated = ts` | `memory.remember` (a duplicate) |
| `memory_status` | `id, status, reason, anchors (opt)` | Set status; `status_reason` = null if `active`, else `reason`; replace anchors if given; `updated = ts` | `memory.status`, reactor (`stale`), tick (`archived`) |

### Conflicts, notifications, notes

| Kind | Fields | Apply | Who appends it |
|---|---|---|---|
| `conflict_opened` | `conflict` (Conflict) | Insert `conflicts[conflict.id]` | `conflict.open`, reactor |
| `conflict_joined` | `id, agent` | Add `agent` to its agents if absent | Reactor |
| `conflict_checked` | `id, agent, verdict, evidence` | Its `check = "<verdict>: <evidence>"` | Edges, the machine that has the dependent file |
| `conflict_resolved` | `id, by, note` | Status `resolved`, `resolved_by = by`, `resolution = note`, `resolved_at = ts` | `conflict.resolve`, tick, reactor |
| `recalled` | `recall` (Recall) | Insert `recalls[recall.id]` | `recall.open` |
| `recall_closed` | `id, by, note (opt "")` | `recalls[id].closed = {by, at: ts, note}` | `recall.close` |
| `notified` | `n` (Notification) | If `n.kind` is `recall`: add those of `n.parts` that are not there yet to `recalls[n.refs[0]].told[n.agent]` (the same `worktree`, `file`, `name` and `how` is the same part). If `n.key` is not empty: remove the recipient's unacknowledged notifications with that key. If `n.kind` is `contract_changed`: add `n.agent` to the `notified` set of the change to `n.refs[0]` it is about, and set its `told` to that change's `seq`. Unless `n.kind` is `withdrawn`: insert `notifications[n.id]` | Reactor, tick |
| `acked` | `agent, ids` | With no `ids`: sign of life of an agent whose steps record nothing. Of a notification of kind `recall`: add the agent to the recall's `heard`. Mark each notification `acked` (of a `contract_changed` one: set the change's `heard` for the agent to its `told`); then keep at most the 400 newest acknowledged notifications (by `created`, then id), removing older acknowledged ones. When `agent` is the human (it begins with `human`), an id `q<n>` removes `questions[n]` | `notify.ack`, `conflict.resolve` (`q<n>`), hooks (delivery), `state.sync`, edges |
| `note` | `from, to (opt null), text, report (opt false)` | Put `(ts, from, to, text)` first in the notes; keep the latest 100. When the actor is an agent of the state and `to` is `human`: `questions[seq] = {agent: actor, text, ts, report}`; keep the 20 latest of each agent that are reports, and the 20 latest that are not. When the actor is the human (it begins with `human`): remove the questions of the agent `to` | `note.send` |
| `snoozed` | `id, until, by` | Drop snoozes whose time is not after `ts`; set `snoozed[id] = until` | `attention.snooze` |
| `forgotten` | `before` | What ended sessions left behind leaves the state; the log keeps it. A session is *over* if its `status` is `ended` and its `last_seen` is less than `before`; sessions themselves stay. Remove: conflicts not `open` whose `resolved_at` (or `created`, without one) is less than `before`; `open` conflicts created before `before` with at least one agent, all of them over; notifications to sessions that are over, created before `before`; `questions` of sessions that are over, asked before `before`; recalls closed before `before`; touches by sessions that are over, except on the `resources` of a conflict among whose `agents` they are and that is still `open` after this, and resources left without a touch | Tick, about once a day, with `before` 7 days back by default |

## Reactions the protocol requires

The reactor ([LOG-5]) derives many events; most are informative (section "Scope" of the
[README](README.md)). These are required:

- `contract_changed` → `notified` of kind `contract_changed` exactly to the agents of
  [G-ROUTE-1](protocol.md#114-guarantee-3-who-hears-of-a-change), and kind `impact` to the author
  when anyone was told; `contract_undone` and `withdrawn` as [G-ROUTE-6] says.
- `claim_released` (not `renewed`) by someone other than the holder → `lock_lost` to a live,
  non-operator holder ([LOCK-10]).
- `claim_blocked` → `lock_wanted` (severity `high`) to a live non-operator holder of another family.
- `note` → `notified` of kind `directive` to its recipient (`to`), or to every active agent but the
  sender when `to` is null (an agent's note to everyone: not to a subagent whose session is at work, which
  hears it for both; an operator's: to subagents too); severity `high` for a note to one agent or from an operator.
- `memory_stored` → `notified` of kind `memory`, severity `info`, to each live, non-operator agent
  outside the author's family that works on an anchor of the note: it read or edited it lately,
  holds a claim on it, or declared it in an intention.
- `decision_status` `superseded` by another agent's decision → `decision` (severity `high`) to the
  live author of the decision replaced and to whoever confirmed it, and `decision` (severity `info`) to the others the replaced
  one concerns, except those whom the new one concerns when it was made to replace it (its own news
  says so), and those whose news of the old one was still unacknowledged: that is `withdrawn`.
- `touched` with `recalled` → `notified` of kind `recall` to its agent, for the parts of an open recall that neither it nor a
  live agent in that worktree was told of ([M-RECALL-3](methods.md)); none to who recalled it, nor for a part in the worktree of who did
  to a member of its family.
- `recall_closed` → `withdrawn` for each notification of kind `recall` of it that is not acknowledged; `recall_over`
  (severity `info`) to the live agents in its `heard`.
- `agent_control` → `paused` or `resumed` (severity `high`) to the agent.
- `agent_state` `ended` → `claim_released` (reason `session ended`) for each of the agent's claims,
  and `task_changed` for each task it held: back to `open` with no assignee, or, if it was
  `blocked`, only without assignee ([M-TASK-7]); a subagent's go to the session that started it. For a top-level session, also
  `agent_state` `ended` for each of its live subagents. A subagent's claimed tasks go to its session
  instead, which gets a `task_yours` notification ([ID-8]).
