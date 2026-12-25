# RPC methods (State protocol 0.1)

A call is `POST /v1/rpc` (cloud: `/w/<ws>/v1/rpc`) with `{"method", "params"}`; the answer is
`{"ok": true, "result"}` or `{"ok": false, "error"}` ([protocol.md §5](protocol.md#5-http-transport)).
Each method's params and result have a JSON Schema in [`schemas/methods/`](schemas/methods/)
(`<method>.json`, with `$defs.params` and `$defs.result`).

Conventions in this file:

- **Caller**: the parameters that say who calls, resolved as in [RPC-2]: `agent`, or `kind`,
  `cwd` and, where it is known, `process` ([RPC-6]). Methods marked *caller* take them; they are not repeated in each table.
- **Access**: *anyone*; *operator* (local: the operator key, [AUTH-L2]; cloud: an operator or
  admin token, [AUTH-C2]); *admin* (cloud only).
- **Durable**: the method answers only once its step is durable ([LOG-7]).
- **Reads / Appends**: the parts of the state the method reads, and the event kinds it appends
  itself (the reactor may add more in the same step, [LOG-5]).
- Resources in parameters are resolved as in [protocol.md §4.1](protocol.md#41-resources-and-patterns).
- Errors are 400 with a sentence; the error column lists the conditions, not the wording.

Normative rules carry ids `M-<area>-<n>`; the conformance suite reports by them.

## 1. Identity and session

### `whoami`
Answered by the transport ([AUTH-W1], [AUTH-L7], [AUTH-C8]). Access: anyone (also a signed-out
browser). Result in both profiles: `{role: string, operator: bool, owner: string|null}`; local adds
`{machine: string|null, local: true}` (`local` deprecated), cloud adds `{name: string}`
and MAY add `token`, the name of the caller's token (operators act as `human via <token>`).

### `workspaces` *(local)*
Result: array of `{key, name, url, version, default, machine?, projects?, queued?}`: the local
workspace (`key: "local"`) and each connected cloud workspace.

### `agent.whoami` — caller
Result `{agent: string}`: the agent id the caller resolves to. Appends `agent_seen` when the caller
is new ([RPC-2]).

### `agents.list`
Result: array of Agent: `{id, kind, name, session, cwd, repo, worktree, branch, status, first_seen,
last_seen, intention, writes, paused, owner, owner_name}`. Reads: agents.

### `intent.set` — caller
| Param | | |
|---|---|---|
| `text` | string, required | What the agent is about to do |
| `resources` | list of resources | What it will change |

Result `{ok: true, notes: [string], about?: [string], alone: bool}` (up to 5 pending notifications, rendered;
`alone`: no other agent works where the caller does).
Appends `intention` (source `declared`), before it `agent_seen` for an agent on no machine whose
repository this tells ([MCP-10]). Errors: `text` missing.
- **[M-INTENT-2]** `about`, here and in the granted answers of `claim.acquire` and `task.claim`,
  names the active decisions whose scope overlaps the resources and the live notes anchored to
  them, that others made. A server MAY leave out what it showed the caller lately, and MAY cut a
  long list if a last line says how many more there are.
- **[M-INTENT-1]** The agent's intention afterwards has this text and these resources (resolved).

### `mcp.closed` — caller (`kind`, `cwd`, `process`)
An MCP server's input closed. Ends the agent that exists only through that server (session
`mcp<hash of cwd>`, or that name with its process's; another client's agent in the same folder
goes on). Result `{ended: bool}`. Appends `agent_state` (`ended`). Access: cloud
operator.

## 2. Claims

### `claim.acquire` — caller. Durable.
| Param | | |
|---|---|---|
| `resources` | list of patterns, required | What to claim |
| `mode` | `exclusive` (default) or `shared` | |
| `ttl_s` | integer | Lease length, clamped to [30, 86400]; default the server's lease (agents) or 4 h (operators) |
| `reason` | string | Shown to others |
| `force` | bool | Skip the check: operators only ([LOCK-3]) |
| `retry` | any | Present: a refusal appends no `claim_blocked` |

Result when granted: `{granted: true, claims: [id], expires_in_s, lease: bool, notes: [string],
resources: [string], no_such?: [string], waited_for?: bool, advisory?: [string], note?: string, about?: [string]}`
([M-INTENT-2]). `resources` is what is held, a folder as the pattern it stands for ([RES-6]); `no_such`,
the names among them that neither a file nor a folder has yet: they were taken for files; `waited_for`, that somebody
waits for a claim this one replaces, so that it ends in `expires_in_s`. `advisory` lists the resources that are not serial: the
claim informs and stops nobody there. When refused: `{granted: false, denied: [{resource,
held_by, claim, mode, reason, expires_in_min, renewed_while_active}], next: string}`.
`renewed_while_active`: the claim may last longer than `expires_in_min`, as nobody waits for it, not
even the caller now ([LOCK-8]). Reads: claims, agents (families). Appends: `claim_released` (`renewed`) and `claim_acquired` per
resource when granted; `claim_blocked` per blocking claim when refused. Errors: `resources`
missing or empty, or a pattern with a `*` before its end ([RES-6]); `mode` not `exclusive`/`shared`.

- **[M-CLAIM-1]** Granted exactly when no held claim blocks any of the resources ([LOCK-1]); all
  or nothing ([LOCK-2]).
- **[M-CLAIM-2]** A granted call returns one claim id per resource, each `c<base36 seq>` of its
  `claim_acquired` event ([ID-1]); afterwards each claim is in the table with the caller's session (ID-4) as agent,
  the given mode and reason, and `expires = created + ttl`, or
  earlier when it replaces one that somebody waits for ([LOCK-4]).
- **[M-CLAIM-3]** A refused call names every blocking claim in `denied`, and changes no claim.

### `claim.release` — caller. Durable.
| Param | | |
|---|---|---|
| `ids` | list of claim ids | |
| `resources` | list of patterns | Claims whose `resource` equals one of these, a migration by its number ([RES-5]), a folder with or without its `/*` |
| `others` | bool | Release another agent's claims, within [LOCK-12]. (When a call releases nothing of what it names, `held_by` in the result has the labels of who holds it) |
| `reason` | string | Required with `others` (unless `by` is given) |
| `by` | string | An operator releasing anyone's claims (operators only, [AUTH-L4]) |

Releases the matching claims of the caller's session family; with neither `ids` nor `resources`,
all of them. With `others` or `by`, matching claims of anyone, as long as `ids` or `resources` name
them ([M-CLAIM-6]). Result `{released: n}`. Appends `claim_released`
per claim (`by`: the caller or `by`; `reason` default `released`). Errors: `others` without
`reason` or `by`.

- **[M-CLAIM-4]** After `claim.release`, the released claims are gone from the table and the
  resources may be claimed by others.
- **[M-CLAIM-5]** Without `others`/`by`, a caller releases only its own family's claims.
- **[M-CLAIM-6]** A call that names neither `ids` nor `resources` MUST NOT release another's claim,
  whatever `by` and `others` say: with `by` it releases what `by` or the caller holds, with `others`
  nothing. (A cloud server adds `by` to every call of the human's assistant, [AUTH-C6].)

### `lock.freeze` — operator. Durable.
Params: `resources` (required), `reason`, `ttl_s` (default 4 h), `as` (an agent whose worktree
resolves paths). A claim by the operator identity (`by`, or the caller as operator), mode
`exclusive`, with force. Result: as `claim.acquire`.

- **[M-FREEZE-1]** A freeze binds every resource it covers, code files included ([RES-4]): other
  agents' claims on them are refused and their edits are refused ([LOCK-6]).
- **[M-FREEZE-2]** Without `as`, and with no `cwd` in a repository, a path that is no id is of the
  one repository the server knows with such a file. When there is none or are several, and the
  server knows more than one repository, it MUST refuse and append nothing: a freeze of the wrong
  file leaves the right one open. A path in full that lies in no repository the server can see is
  refused, too. A folder named without `*` is frozen with all that is in it. (An edge names the files itself before it asks its server, which sees none of its
  folders.)

## 3. Tasks

### `task.create` — caller. Durable.
| Param | | |
|---|---|---|
| `title` | string, required | |
| `detail` | string | |
| `assignee` | agent id, label or `me` | The task starts `claimed` by it |
| `deps` | list of task ids | Each must exist and not be `cancelled` |
| `resources` | list of resources | |
| `note` | string | Its first note |
| `idem` | string | Idempotency key ([LOG-6]) |

Status: `blocked` if a dependency is not `done`, else `claimed` if `assignee`, else `open`.
Result `{id: string|null, duplicate: bool}`. Appends `task_created`. Errors: `title` missing; unknown
assignee; [M-TASK-6].
- **[M-TASK-1]** The new task's id is `t<base36 seq>` ([ID-1]); a second call with the same
  `idem` appends nothing and answers `duplicate: true`.

### `task.claim` — caller. Durable.
Params: `id` (required), `note` (left on the task with the claim). Atomically: if the task is `open`, or `blocked` and held by nobody or by
the caller, and every dependency is `done`, it becomes `claimed` by the caller. Result `{claimed: true, id, title, detail, resources?, notes?,
after?, about?, work?}` or `{claimed: false, reason: string, open?: [{id, title}]}`, `open` being tasks that can be
claimed now (with `meant_for`, a label, when one is assigned to another agent). `notes` are those left on the task, the oldest
first, each `{by, ago_min, text}` (`by`: a label; `State` for the server's own); `after` are the
tasks it depends on, `{id, title, status, notes?}`. `work` (lines for an agent, informative) is what
earlier holders committed for the task that is not on the branch they work towards, or did not commit, and
where it lies.
Appends `task_changed`.
- **[M-TASK-2]** Of concurrent `task.claim` calls on one open task, exactly one answers
  `claimed: true`.
- **[M-TASK-3]** A task with a dependency that is not `done`, or that another agent holds, is not
  claimed; nor is one that is `done` or `cancelled`.
- **[M-TASK-7]** A task is held on a lease. When its holder ends, or neither it nor its family gave
  a sign of life since the task last changed hands for the length of a lease, the server MUST take
  it back within a bounded time (`task_changed`, `by: "system"`): a `claimed` task becomes `open`,
  a `blocked` one stays `blocked` and is held by nobody, so another agent can claim it. What other
  agents do to the task is no sign of life; a hook or a tool call of the holder is. A `blocked`
  task whose dependencies are not `done` MAY keep an assignee that went quiet.

### `task.update` — caller. Durable.
| Param | | |
|---|---|---|
| `id` | task id, required | |
| `status` | `open`, `claimed`, `done`, `cancelled` or `blocked` | |
| `assignee` | agent id, label or `me`/`self` | `open` clears it, unless it names another agent: the task is then open and meant for that one |
| `note` | string | For whoever holds the task now or takes it next |
| `title`, `detail`, `deps`, `resources` | as in `task.create` | Replace what the task says |

Result `{ok: true, locks_released?: n, can_start?: [{id, title}]}`: `can_start` are the tasks that
waited for one now `done` and can be claimed, named as in `task.claim`. `claimed` without
`assignee` claims for the caller, also an `open` task meant for another agent. Appends `task_changed`, and `claim_released` for the
holder family's leases when the task ends (`done`, `open`, `cancelled`) or is given to an agent of
another family ([M-TASK-9]) and the family holds no
other claimed task; when a subagent held it, only for those it asked for itself (`asker`). `by` is
the caller, so a holder whose task another agent ended is told of its locks ([LOCK-10]). Anyone may add a note. The status, the holder and the text of a task an agent
holds are changed only by that agent's family, the task's creator or an operator, and those of a
`done` task by nobody (`tasks::allows`, proved in Rattle). Without `status`, new `deps` that are
not all `done` make an `open` task `blocked`, and a task that waited only for its old ones `open`.
A live holder is notified of what another agent did to its task ([M-TASK-8]). Errors: bad status; unknown task;
unknown assignee; a change the rule refuses, `done` on a `done` task among them; [M-TASK-6].
- **[M-TASK-4]** Marking a task `done` twice is refused the second time.

- **[M-TASK-5]** A note is added to those already on the task and never replaces one, whoever
  changes the task afterwards (its holder, another agent, the server when the holder ends). A
  granted `task.claim` and `task.get` answer the task's notes and those of the tasks it depends on;
  text cut for length says so and says how to read the rest.

- **[M-TASK-6]** `task.create` and `task.update` keep every field they answer `ok` or an id for. A
  call with a field they do not take, a text field that is not text, or `deps` that name an unknown
  or a `cancelled` task or lead back to the task itself is refused with the field or task named, and
  appends nothing. An empty string counts as a field that is not given.

- **[M-TASK-8]** A live holder that is no operator MUST be notified when an agent of another family
  or an operator ends its task, changes it, or takes it away: gives it to another agent or puts it
  back (kind `task_lost`), though it is not the task's holder any more by then.
- **[M-TASK-9]** Leases go with the task they were taken for: a task that is given to an agent of
  another family MUST release its holder's as one that is put back does, so that the new holder can
  claim them. A task that nobody has taken (`open`, meant for an agent) releases none.

### `task.get` — caller
Params: `id` (required). Result: as a granted `task.claim`, with `status`, `holder` (label or null)
and `created_by` (label) instead of `claimed`. For any task, done ones included. Errors: unknown
task.

### `task.list`
Params: `status` (filter). Result: array of Task, each with `holder` (label or null).

### `task.text` — caller
Params: `id`. Result `{text}`: the task list as short lines for an agent (informative). Asked again when nothing
changed, State says so in one line, with what can be claimed. With an `id` that the server does not know, in a
repository of which it holds no task, `{text, none: true}`: the task is of another list, the project's own.
An MCP server SHOULD answer `state_task` with that text then, and not with an error.

### `task.ready` — caller
Params: `landed` (bool), `resources` (list), `seen` (list of strings).

Result `{claimable: bool, others_work: bool, news: bool}`, for an agent that waits (State's MCP
server asks it every 2 s for `state_task` list, `state_claim` and `state_sync` with `wait_s`):
whether a task can be claimed, whether another family holds one, and whether the caller has
undelivered news of severity `high`, on which it should stop waiting. A sign of life.

With `landed: true`, for one that waits for the others, also:

| Field | | |
|---|---|---|
| `any_news` | bool | undelivered news of any severity |
| `landed` | list of strings | a line for each commit at the head of another copy of the project that the caller can have now and its copy lacks: pushed to the branch the caller's copy tracks or, in a worktree of the same repository, committed since the first call of this wait. With `resources`, only where one of these files differs from the version the caller's copy started from |
| `seen` | list of strings | to be passed back as `seen` in the next call of the same wait: these commits are not reported again. Absent in the first call |
| `alone` | bool | no agent of another family works in the caller's repository |

A server that does not know `landed` answers without these fields.

## 4. Decisions

### `decision.record` — caller. Durable.
| Param | | |
|---|---|---|
| `title` | string, required | |
| `rationale`, `topic`, `choice` | string | `topic` is stored lowercased |
| `scope` | list of resources | |
| `evidence` | list of strings | |
| `supersedes` | decision id | The new decision takes its topic when it gives none |
| `separate` | bool | Record it beside one that says nearly the same (M-DEC-6, M-DEC-7) |

Result `{id, conflicts: [string]}`, or `{id, duplicate: true}` when an active decision already says
this (M-DEC-1, M-DEC-6); `{id: null, duplicate: true, said: "human"}` when the human did (M-DEC-7). Appends `decision_recorded`; the reactor marks a superseded decision `superseded`
and opens a `contradiction` conflict for an active decision with the same topic and another choice
that concerns the same agents (M-DEC-4). It closes that conflict when either decision stops being
active. Errors: `title` missing;
`supersedes` unknown, or an operator's decision (M-DEC-3).
- **[M-DEC-1]** The id is `d<base36 seq>`; recording the same title again answers the first id
  with `duplicate: true` and appends nothing but, once for another agent, its confirmation: a `decision_status` of
  `active` by that agent. But for M-DEC-6, a `topic`, `choice` or `scope` that the first one
  does not have, or a title that differs in a word, a number or a letter, makes it another
  decision. With `supersedes` naming another active decision, the first one stands and that other
  becomes `superseded`: `{id, duplicate: true, superseded: <its id>}`, and `decision_status` is
  appended. Of several callers that record one decision at the same moment, one records it. An
  operator who says what an agent decided records a decision of their own.
- **[M-DEC-3]** An operator's decision is changed by operators only: `decision.record` with
  `supersedes` naming it, from anyone else, is refused and appends nothing.
- **[M-DEC-4]** Two decisions are duplicates or contradict each other only if they concern the same
  agents: their authors work in one repository or, outside any, in one folder or a folder inside
  it; or an operator made one of them; or their scopes share a resource. Choices that go together
  do not contradict each other: each takes the names that the other one takes, for the same, and has no number,
  word or condition that the other decision has not.
- **[M-DEC-6]** A server MAY take a decision for an active one in other words, when each of its clauses is one of
  the other's: the same names taken or refused, with the same other words, no condition more and none less; and when their topics are not about different things (State: all words of one are in the other). It MUST then
  answer with the first one, as `{id, duplicate: true, first: {title, choice, by}}`, and MUST record the new one when
  called with `separate`.
- **[M-DEC-7]** A server MAY record nothing when an agent's decision says no more (as in M-DEC-6) than a word of the
  human that the server told everybody whom the decision would concern; it MUST say so, and MUST record it when called with
  `separate`. Of those a recorded decision concerns, whoever had the same from the human SHOULD NOT be told of it.

- **[M-DEC-5]** Whom a decision concerned and the one that replaces it does not (its `scope` is
  narrower) MUST be told that it was replaced, unless the news of it had not reached them yet.

### `decision.status` — operator. Durable.
Params: `id`, `status` (required: `active`, `superseded`, `revoked` or `rejected`). Result
`{ok: true}`. Appends `decision_status`. Errors: bad status; unknown decision.
- **[M-DEC-2]** A status outside those four is refused (`bad_param`) and appends nothing; an
  allowed one becomes the decision's status.

### `decision.list`
Params: `all` (bool; default only `active`). Result: array of Decision, in reverse order of
their ids as strings.

## 5. Memory

### `memory.remember` — caller. Durable.
| Param | | |
|---|---|---|
| `title` | string, required | Clipped to 120 characters; a longer one stands whole at the start of the body |
| `body` | string | Clipped to 1200 |
| `keywords` | list | |
| `note_kind` | string | The note's kind (`fact`, `gotcha`, …). Default `fact` |
| `kind` | string | *Deprecated* as the note's kind, used when `note_kind` is absent; it also names the caller's kind (RPC-2). Removed in 0.2 |
| `anchors` | list of resources | Anchored to their current contract |
| `derived_from` | list | |
| `importance` | 0–5 | Default 3 |
| `separate` | bool | Keep it beside a note that says nearly the same (M-MEM-7) |

Result `{id, merged: false}`, or `{id, merged: true}` when a live note already says this (it is
confirmed instead). Appends `memory_stored` or `memory_confirmed`.
- **[M-MEM-1]** A new note's id is `m<base36 seq>`; remembering the same title and body again
  answers the same id with `merged: true`.
- **[M-MEM-4]** Notes whose words differ, or stand in another order, are different notes, but for M-MEM-7: a server
  MUST NOT merge two notes that differ in a number, a single letter, a sign, an operator (`!=` and
  `=`, `*` and `/`) or a negation. (It MAY overlook case, punctuation and articles.)
- **[M-MEM-7]** A server MAY take a note for one that is there, in other words, when the titles of both name the same
  test and say that it fails, under the same condition, and the new one names no file, identifier, number, kind of
  error, cause or cure that the first does not. It MUST then answer with the first one's text, as
  `{id, merged: true, first: {title, body, by}}`, and MUST keep the new one as a note of its own when called with `separate`.

### `memory.recall`
Params: `query`, `limit` (default 8; at most 5 decisions), `all` (include notes and decisions no
longer in force), `brief`. Result `{memories: [{id, title, body, status, why_stale, score, by,
by_names, anchors}], decisions: [{id, title, rationale, topic, choice, scope, status, by,
by_name}], more: {memories, decisions}}`, the best answers first; `more` counts the matches left
out and is absent when there are none.
- **[M-MEM-5]** A `query` that is the id of a note or a decision answers that item in full,
  whatever its status. An empty query or `*` answers the latest ones. A decision is found by the
  words of its title, rationale, topic, choice and scope, and one that shares more of the query
  comes before one that shares less.
- **[M-MEM-6]** With `brief: true`, an item the caller was recently answered in full MAY come with
  `seen: true` and without `body` (a note) or `rationale`, `topic`, `choice` and `scope` (a
  decision). A query by its id MUST still answer it in full, and so MUST a call without `brief`.
- **[M-MEM-2]** A live note whose title shares words with the query is found, or counted in `more`
  when others answer the query far better.
- **[M-MEM-3]** The note's kind is `note_kind` when given, else the deprecated `kind`, else `fact`.
  A server MUST accept both names in 0.1. A client SHOULD send `note_kind`.

### `memory.status` — caller. Durable.
Params: `id`, `status` (`active`, `stale`, `invalid`, `archived`; required), `reason`. `active`
re-anchors the note to the current contracts. Result `{ok: true}`. Appends `memory_status`.
Errors: bad status; unknown note.

## 6. Dependencies

### `edge.add`, `edge.remove` — caller. Durable.
Params: `from`, `to` (resources, required), `rel` (default `depends_on`). Result `{ok: true}`.
Appends `edge_set`.
- **[M-EDGE-1]** After `edge.add` the state's edges hold `{from, rel, to, by: caller}`; after
  `edge.remove`, none with that `from`, `rel`, `to`. A server MAY refuse to add a `rel` that is not
  a short word (State: at most 40 ASCII letters, digits, `_ - . : /`, and at most 4 words joined by
  `_`), since it is shown as the server's own word ([HOOK-10](protocol.md#93-answers)).

### `deps.of` — caller
Params: `resource` (required). Result `{resource, depends_on: [{resource, via}], dependents:
[{resource, via}]}` from the code index (imports, HTTP calls), and the declared edges, whose `via`
is their `rel` and which carry `by`, the name of who declared them.
- **[M-EDGE-2]** After `edge.add` from A to B, `deps.of` A lists B in `depends_on` and `deps.of` B
  lists A in `dependents`; after `edge.remove`, no longer.

## 7. Notifications and notes

### `notify.list` — caller
Result: array of the caller's unacknowledged Notifications, in the order of [HOOK-11](protocol.md#93-answers).
- **[M-NOTIFY-1]** Lists exactly the caller's notifications that are not acknowledged.

### `notify.ack` — caller
Params: `ids` (default: all pending). Result `{acked: n}`. Appends `acked`.
- **[M-NOTIFY-2]** Acknowledged notifications no longer appear in `notify.list`.

### `note.send` — caller. Durable.
| Param | | |
|---|---|---|
| `text` | string, required | |
| `to` | agent id or label; `all`/`everyone` (default); `human` | |
| `all_matching` | bool | Send to every session `to` matches |
| `report` | bool | With `to` `human`: the sender needs no answer ([M-NOTE-5]) |
| `from` | string | Operators only: speak as this |
| `by` | string | Operators only |

Result `{ok: true, text}`. Appends one `note` per recipient (`to: null` for everyone,
`"human"` for the human). Errors: `text` missing; `to` matches no agent (one at
work is looked for first, then one that ended, which the result's `text` says); `to` matches
several and `all_matching` is not set. A name that fits a session means that session, not its
subagents, whose names have its name in them: a subagent is meant by its id, by a branch that it alone
works on, or by a name that fits no session.
- **[M-NOTE-1]** A note to one agent makes a `directive` notification for that agent only,
  severity `high`.
- **[M-NOTE-2]** An agent's note carries the agent's own label as `from`, and the step's actor is
  the agent: only operators set `from` (local: with the operator key, [AUTH-L4]; cloud: an
  operator token, [AUTH-C5]). A reserved `from` without the key is refused ([AUTH-L3]); any other
  is dropped.
- **[M-NOTE-4]** A note of an agent to `human` waits in the state (`questions`) until the human
  writes to that agent or settles it (`conflict.resolve` with `q<n>`); of each agent the 20 latest.
- **[M-NOTE-5]** With `report` it is told as something to read, not as something that waits for an
  answer (State: severity `info` in `attention`, a question `warn`). A server MUST take a note
  for a question when `report` is absent, and SHOULD when its text asks something (State: it has a
  question mark). Settling a report MUST NOT settle a question, and no number of reports drops one.
- **[M-NOTE-3]** A `text` of more than 3,000 characters is refused, not cut: the sender hears that
  it was not sent.

## 8. Conflicts

### `conflict.open` — caller. Durable.
Params: `title` (required), `detail`, `conflict_kind` (default `issue`; `kind` is accepted in its
place and *deprecated*, since it also names the caller's kind), `severity` (default `warn`),
`agents` (others involved), `resources`, `refs`. The key is `manual:<conflict kind>:<refs joined
by ,>`. Result `{id}`, or `{id, duplicate: true}` when a conflict with
that key is open. Appends `conflict_opened`.
- **[M-CONF-1]** The id is `x<base36 seq>`; opening the same kind and refs while it is open
  answers the same id with `duplicate: true`.

### `conflict.resolve` — caller. Durable.
Params: `id` (required), `note`. Result `{ok: true}`, or `{ok: true, already: true}` if it was
not open. Appends `conflict_resolved`. Errors: unknown conflict.
With an `id` `q<n>`, the message of an agent to the human that the event `n` was (`note.send` to
`human`): the human has read it and that agent's earlier ones (of a report: its earlier reports). Appends `acked`; anyone but the human
is refused.
- **[M-CONF-2]** Afterwards the conflict's status is `resolved`, with `resolved_by` the caller.
- **[M-CONF-3]** The conflict's kind is `conflict_kind` when given, else the deprecated `kind`,
  else `issue`. A server MUST accept both names in 0.1. It MAY refuse a kind that is not a short
  word (as for `rel` in M-EDGE-1), and a `severity` other than `info`, `warn` and `high`.

## 8a. Recalls

A function that others already build on is called back. How a server knows a function again, under other names
and in other files, and what it takes for a use of it, is its own; so are the texts. New in this draft: a server MAY
leave these four methods out (it then refuses them as unknown, [RPC-1]).

The `resource` of these calls is `<file>#<function>`, or `<file>#<function>@<branch>` for the version on that branch. `<function>` is a name as the
code has it, a method with its class (`Client.send`), or without if one only has that name. `worktree` (opt) is the one whose
version is meant when no branch is given; an edge sends it. If there are several versions and nothing says which, the call is
refused with the branches of each.

### `recall.show` — caller
Params: `resource` (or a recall's id), `worktree`. Result `{text, id: string|null, resource, name, line, concerned:
[{agent, label, parts}], readers: [agent], alike, main, left, same_on: [branch], other_on: [branch], unknown: [worktree],
others: n}`: who has it in its work (and would be told, but for the caller's own: M-RECALL-2), who read the function and has nothing of it, what only looks like it, what
is on the base branch, what sessions left that are over, and how many agents it does not concern. `late` (opt): agents
that have some of it, where the server had no time to find out whether that is their own work; none of them is told by this call.
- **[M-RECALL-1]** It tells nobody and appends no `recalled`.

### `recall.open` — caller. Durable.
Params: `resource`, `text` (why; required, at most 600 characters), `worktree`. Result as `recall.show`, with `id`, `told:
[agent]` and `duplicate`. Appends `recalled`, and `notified` for those told. Errors: no such file or function; no reason; too many
open recalls.
- **[M-RECALL-2]** Each live agent whose own work uses or copied the function gets one `notified` of kind `recall` and severity
  `high`, with the reason. Its own work is what its worktree has and the base it began from had not. An agent that only
  read the function, or has nothing to do with it, MUST NOT get one. Nor does the caller, nor a member of its session
  family for what is in the worktree that the caller works in; for what is in another worktree a member of the family
  gets it like any other agent (as with an API change, [G-ROUTE-1]).
- **[M-RECALL-3]** While the recall is open, an agent whose edit begins to use or copy the recalled version gets
  it with that edit, also if its session began later, with the same exceptions. The same place is told once.
- **[M-RECALL-4]** `from` is `human` only when an operator recalled it. The text of an agent's recall names that
  agent, and its reason is quoted ([HOOK-10]).
- **[M-RECALL-5]** Recalling the same version of a function while it is open answers the same id with `duplicate: true`.

### `recall.list`
Result `{text, recalls: [{id, resource, name, why, by, created, told, clean, left: [label], unread: [label], ended, main, over}]}`:
the open ones, with how many were told, how many of these have it no more, and who still has it. `unknown` (opt) are those of
whose files the server does not know the functions: they are not counted as `clean`. `over`: nothing
of it is left that the server sees. A server MUST NOT close a recall by itself for that.

### `recall.close` — caller. Durable.
Params: `id` (required), `note`. Result `{ok: true, text, already?: true}`. Appends `recall_closed`. Errors: unknown recall.
- **[M-RECALL-6]** An operator closes any recall, an agent only one of its own family; another is refused. Afterwards
  nobody is told of it, and news of it that was not read is withdrawn.

## 9. Interventions (operator)

### `agent.control` — operator. Durable.
Params: `id` (agent id or label, required), `paused` (bool, default true), `reason`, `by`.
Result `{ok: true, text}`. Appends `agent_control`. Errors: no active agent matches; several
match.
- **[M-CTL-1]** A paused agent's writes are refused by its hooks ([HOOK-6]) until it is resumed.

### `agent.wake` — operator
Params: `id`, `text`, `by` (opt). Starts the agent's tool again (local) or asks its edge to (cloud:
appends `wake_requested`). Out of scope beyond its access rule and:
- **[M-WAKE-1]** The one who asks (`by`, else the caller) MUST be an operator id
  ([events.md](events.md), `wake_requested`); else the call is refused and appends nothing. In a
  cloud workspace, a call that is not refused appends one `wake_requested` naming the target agent,
  with `by` the one who asks.

The edge of the agent's machine answers each request once with a `wake`, also one made while it was
away (if it is still among the last 2000 events when the edge connects again): it starts the tool when the request is at most 10 minutes old, else (or when it can't start it)
it pushes phase `failed` with the reason.

### `attention.snooze` — operator. Durable.
Params: `id` (attention item, required), `hours` (default 4, clamped to [0.1, 336]). Result
`{ok: true}`. Appends `snoozed`.

## 10. Cloud administration (admin)

### `token.create` *(cloud)* — operator; role `admin` needs an admin
Params: `name` (slugged), `role` (`agent` default, `operator`, `admin`), `ttl_days` (0–3650; 0 =
no expiry). Result `{token, name, role, workspace, join}`, `name` being the one the token got ([ID-7]).
### `token.list` *(cloud)* — admin
Result `{tokens: [{id, name, role, owner, created, last_used, expires, revoked}]}`; never secrets.
### `token.revoke` *(cloud)* — admin
Params: `id` (a prefix of at least 4 characters of the token's id) or `name`. Result
`{revoked: n}`.
- **[M-TOKEN-1]** A revoked token is refused from then on ([AUTH-C1]).

## 11. The log and waiting

### `log.after`
Params: `since` (default 0), `limit` (default 2000, max 10000). Result `{events: [Event],
version, boot, now}`: the events with `seq > since` in order, only those durable; `version` is the
last durable `seq`; `boot` identifies the server's start (ms); `now` is the server's clock (ms).
Leases run by that clock: an edge checks and renews claims by it, not by its machine's own.
- **[M-LOG-1]** The events are contiguous from `since + 1` and each validates ([LOG-2]);
  `version` is at least the last event's `seq`.

### `log.snapshot`
Result `{state, version, boot, now}`: the whole folded state (the `State` structure: `version,
at, owners, agents, claims, tasks, decisions, memories, edges, worktrees, commits, conflicts,
notifications, touches, files, notes, questions, contract_changes, other_changes, snoozed`), after waiting for
durability. `at` is the `ts` of the event `version` (0: not known).
- **[M-LOG-2]** `state.version` equals `version` and the `seq` of the last event in the log.

### `state.wait` — caller
Params: `since` (default 0), `timeout_s` (default 25, max 55; remote MCP: max 10), `events`
(bool), `ts` (with `events`: the `ts` of the event `since`, as the caller has it). Holds the request until the version passes `since` or the timeout. Result with
`events`: as `log.after`; else `{version, changes: [string], total, attention: n}`.
The `version` it reports is durable ([LOG-10]): `log.after` holds every event up to it.
- **[M-WAIT-1]** If the version is already past `since`, it answers at once; otherwise it answers
  within a bounded time after the next step, or at the timeout.
- **[M-WAIT-2]** With `events` and `ts`: if the log ends before `since`, or its event there has another
  `ts` (the server was restored from a backup), it answers at once, with no events and
  `other_log: true`. The caller then starts from a snapshot.

### `state.changes` — caller
Params: `since`. Result `{version, since, changes: [string], total}`: one line per event after
`since` that concerns the caller (informative wording; at most the last 40 lines). A notification
whose cause has a line of its own is left out.

### `state.sync` — caller
Params: `since`, `resources` (optional). Delivers the caller's pending notifications (and acknowledges them,
[HOOK-9]), names the new notes of others that are anchored to nothing, and summarizes changes since
`since`. With `resources` (it may be empty) the news goes with another answer: an agent whose hooks
the server sees gets what a step on those files would bring, any other all. Result
`{version, agent, text}`. Appends `acked`.

### `events`
Params: `before`, `limit` (default 100, max 5000), `since_ms`. Result: array of `{seq, ts, actor,
kind, text, agent, repo, cause}`, newest first, without `acked`, `snoozed`, `claim_renewed`, `forgotten`.

## 12. Hooks over RPC

### `hook` — anyone locally; operator in the cloud
Params: `kind` (required), `payload` (the hook payload). Result `{reply: string}`: what
`/v1/hook/<kind>` would answer.

## 13. Views (results informative)

These answer people and agents with text or with views for State's dashboard. Their names,
parameters and the top-level shape of their results are as given; the content is not normative.

| Method | Params | Result |
|---|---|---|
| `state.snapshot` | — | The dashboard's view of the workspace (`version`, `agents`, `claims`, `tasks`, `labels`, `impact`, …). `agents` leaves out sessions that ended more than 7 days ago; `labels` names all |
| `state.overview` | caller, `about?` (a file, an agent, a branch or words: only that) | `{text, version}` |
| `state.report` | `format` (`json` for the snapshot) | `{text}` |
| `state.graph` | — | The dependency graph view |
| `state.value` | `days` | What State did for the team, counted from the log |
| `digest` | `agent` or `about`¹, `period`, `format` (`text`). With `about: ""` from an agent, only its own repository's agents; the others are counted | `{text, …}` |
| `attention` | `all`, `format` (`text`) | `{items: [{kind, severity, title, detail, actions}]}` or `{text, count}`. What work that stopped left behind is one item per repository, with up to 100 of the newest in its `items`; `all` lists every one on its own |
| `events.search` | `query`, `type`, `agent` or `about`¹, `period` | `{text}` |
| `view.agent` | `id` | One agent in detail |
| `view.file` | caller, `resource` | One file in detail |
| `branch.report` | `branch`, `agent` or `about`¹ | `{text}` |
| `branch.log` *(local)* | `worktree` | `{worktree, base, ahead, behind, base_recent}` |
| `branch.diff` *(local)* | `worktree` or `agent` | `{worktree, branch, name, agent, stat, patch, truncated, untracked}` |
| `repo.scan` *(local)* | `cwd` (required) | Indexes every worktree of the repository: `{project, worktrees, files, links, examples}`; appends what git scanning finds |
| `feed.take` | `seat` or `cwd`, `mode`, `every_min`, `open` | `{text, messages, fyi, version}` |
| `metrics` | — | Counters; `watch_problem` says what the server cannot watch on disk and what to do about it (empty when all is well) |
| `traces` | `agent` | Recent hook traces |
| `debug.hooks` | — | The shapes of recent hook payloads |

¹ The agent the answer is about, by id or part of its name. A caller that sends itself as `agent`
names it in `about`; `about: ""` is every agent.
