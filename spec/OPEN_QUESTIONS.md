# Open questions (State protocol 0.1)

Places where what State does today and what a protocol other servers implement should say may
part ways. Protocol 0.1 describes State as it is; each question says what the code does, what the
specification could say instead, and a recommendation. None of them changes State's behavior
here: that is the owner's call.

## Q1. A server does not announce its protocol version

**Code.** No endpoint names the protocol version. `/v1/health` (local) and `/healthz` (cloud)
report the log version, which is a sequence number, not the protocol's. Events carry `v: 1`, the
event schema's version.

**Spec could say.** `GET /v1/health` MUST include `"protocol": "0.1"`, and a client SHOULD refuse
a major version it does not know.

**Recommendation.** Add the field in the next release; it costs one line and lets the
conformance suite and edges check what they talk to.

## Q2. The local hook and stream endpoints do not require `X-State`

**Code.** `/v1/rpc` refuses a request without `X-State` (HTTP-2), which keeps a web page from
calling it through the user's browser. `/v1/hook/<kind>` and `/v1/stream` do not: a page can POST
a hook with `Content-Type: text/plain` (no CORS preflight), and State reads the body as JSON. A
hostile page can thus register fake sessions, mark intentions, or deliver (and so acknowledge)
an agent's notifications. The stream is read-only, and a browser without the key gets 401 there.

**Spec could say.** Every POST endpoint of the local profile MUST require `X-State` or
`Content-Type: application/json`. State's hook command (`state-hook`) can send either; Claude
Code's HTTP hooks would need the header configured.

**Recommendation.** Require `Content-Type: application/json` on `/v1/hook` (a simple CORS request
cannot set it), which breaks no supported client.

## Q3. Reads are workspace-wide

**Code.** Any credential that may call a method may read the whole workspace: an agent token in
the cloud reads `log.after` from seq 1 and `log.snapshot` with every agent, note, memory and
notification. Access control (guarantee 1) governs only what a caller may change or speak as.

**Spec could say.** Either keep this (a workspace is a team's shared view, by design) and say so
in the security section, or add a role that writes only its own facts and reads only what
concerns it.

**Recommendation.** Keep it for 0.1 and state it plainly (done in protocol.md §12); revisit when
workspaces mix people who should not read each other's notes.

## Q4. `kind` means two things in `memory.remember` and `conflict.open`

**Code.** `kind` is the caller's agent kind (RPC-2) and also the kind of a memory note (`fact`,
`gotcha`, …) or of a conflict (`issue`, …). The MCP server fills in the caller's identity,
including `kind: "claude"`, so a note remembered through MCP gets the kind `claude` and a
conflict opened through MCP gets `manual:claude:…` as its key; a caller who passes `kind: "gotcha"`
with `cwd` is resolved as an agent of kind `gotcha`.

**Spec could say.** Name the note's and the conflict's kind differently (`note_kind`,
`conflict_kind`) and keep `kind` for the caller only.

**Recommendation.** Add the new names, accept the old ones when `agent` is given, and deprecate
the overloaded use in 0.2.

## Q5. Errors carry no code

**Code.** Every refusal by a method is HTTP 400 with a sentence (`{"ok": false, "error": "no task
t9"}`). Access refusals are 401 or 403. A client cannot tell "unknown id" from "bad parameter"
from "conflict" without parsing English.

**Spec could say.** Add `"code"` to error answers: `bad_param`, `not_found`, `conflict`,
`duplicate`, `forbidden`, `unauthenticated`, `unavailable` (the "storage did not confirm" case,
which a client should retry).

**Recommendation.** Add codes in 0.2 alongside the sentence; the conformance suite can then check
them.

## Q6. A caller is registered before its call is refused

**Code.** Resolving the caller (RPC-2) may append `agent_seen` for a new agent before the method
checks its parameters, so `intent.set` without `text` answers 400 and still leaves a new agent in
the log.

**Spec could say.** A refused call MUST append nothing (as HTTP-5 already requires for access
refusals).

**Recommendation.** Validate parameters before resolving the caller, or commit the registration
only with the method's own events. Protocol 0.1 makes this a SHOULD (HTTP-5).

## Q7. The local profile trusts `agent` and `from` without the key

**Code.** Locally, a caller without the operator key may speak as any agent id it names in
`params.agent`, and a `note.send` without the key keeps any `from` that is not reserved (the step's
actor becomes that `from` too). In the cloud an agent token's `from` is replaced by the agent's
label (M-NOTE-2) and the agent it speaks for is bound to the token (AUTH-C4).

**Spec could say.** Locally too, a note's `from` without the key MUST be the caller's label.

**Recommendation.** Treat `from` as an operator-only parameter locally, as the cloud does. Naming
another agent's id locally stays allowed: every local process runs as the same user.

## Q8. `task.update` has no ownership check

**Code.** Any caller may change any task's status or assignee, including a task claimed by
another agent. `task.claim` is atomic, but a second agent can then `task.update` the task to
`claimed` with itself as assignee, or mark it `done`.

**Spec could say.** Only the assignee's family, the creator, or an operator may change a claimed
task; others get 403 or 400.

**Recommendation.** Add the check for `status` and `assignee` changes and keep `note` open to
everyone.

## Q9. `decision.status` accepts any status

**Code.** The operator method stores whatever string it is given. Readers treat `active` as
binding and anything else as not.

**Spec could say.** `status` MUST be one of `active`, `superseded`, `revoked`, `rejected`.

**Recommendation.** Restrict it as `memory.status` and `task.update` already are.

## Q10. Claims by unknown agents block claims but not edits

**Code.** `claim.acquire` checks every held claim (LOCK-1). The edit check in `PreToolUse`
(LOCK-6) counts only claims held by an operator or by an agent that is known and not ended. A
claim taken through RPC with an `agent` id that no hook ever registered therefore keeps other
claims out but lets edits through.

**Spec could say.** The two checks use the same set of claims: either both ignore claims of
unknown or ended holders, or both count them until they expire.

**Recommendation.** Have both ignore holders that are not live (an ended agent's claims are
released anyway), and have `claim.acquire` refuse an `agent` id that no session registered.

## Q11. Health and identity answers differ between profiles

**Code.** Local: `GET /v1/health` → `{ok, version, workspaces, skipped_events, …}`; `whoami` →
`{machine, owner, local, operator}`. Cloud: `GET /healthz` (server-wide, no per-workspace health)
→ `{ok, workspaces_open, storage, skipped_events}`; `whoami` → `{owner, name, role}`.

**Spec could say.** One health shape at `<base>/v1/health` in both profiles (with the workspace's
`version` in the cloud), and one `whoami` shape with optional fields.

**Recommendation.** Add `/w/<ws>/v1/health` to the cloud and a common core to `whoami` in 0.2.

## Q12. MCP `state_resolve` with a decision id calls an operator-only method

**Code.** The agent tool `state_resolve` routes ids starting with `d` to `decision.status`, which
needs the operator (AUTH-L2, AUTH-C2). An agent calling it on a decision is always refused.

**Spec could say.** Agents resolve conflicts and memory notes; decisions are revoked by
operators, so the agent tool does not take decision ids.

**Recommendation.** Have `state_resolve` answer, for a decision id, that the human revokes
decisions, and offer `state_tell` to ask them.

## Q13. The default answer to an unreadable Antigravity payload

**Code.** For kinds whose tools treat a missing answer as a refusal (`antigravity`, `grok`), a
readable payload gets an explicit allow. An unreadable one gets `{}` for `antigravity`.

**Spec could say.** HOOK-1 asks for "an explicit allow" in every case.

**Recommendation.** Check what Antigravity does with `{}`; if it is not an allow, answer the
explicit allow there too. The conformance suite checks only the native kinds.

## Q14. Two meanings of `version`

**Code.** `log.after` and `log.snapshot` report the last *durable* seq; `state.wait` (without
`events`) and the stream report the last *applied* seq, which may be ahead for a moment. A client
that waits with `state.wait` and then reads `log.after` from the version it got may see fewer
events than it expected.

**Spec could say.** Every `version` a server reports is the last durable seq.

**Recommendation.** Make `state.wait` and the stream wait for durability before answering, as
`log.after` does.

## Q15. Removing `from` from agent calls breaks `edge.add` in the cloud

**Code.** For an agent token the cloud removes `by`, `from`, `force` and `others` from every
call (AUTH-C5), so that an agent cannot speak as someone else. `edge.add` and `edge.remove` use
`from` as the source resource of the dependency, so an agent token's call always fails with
"missing 'from'", and the MCP tool `state_link` with it. Operators can still add edges.

**Spec could say.** Remove `from` only from `note.send`, where it names the sender; or rename the
edge parameters (`source`, `target`).

**Recommendation.** Strip `from` only for `note.send`. The conformance suite adds edges as an
operator in the cloud until then.

## Q16. Cloud hooks bind the agent of a missing or ignored session

**Code.** A cloud hook checks the token's right to the agent (AUTH-C4) before the payload is
handled, using the session it finds in the payload: none (an unreadable payload), an empty one,
or one starting with `/`, all of which the hook handler then ignores. The first token to send
such a payload is bound to that agent id, and any other token sending one gets 403 instead of
the default answer (HOOK-1).

**Spec could say.** A payload the server ignores is answered with the default answer for any
token, and binds nothing.

**Recommendation.** Skip the binding when the session is empty, starts with `/`, or the payload
is not JSON. Protocol 0.1 describes the current behavior in HOOK-1.

## Q17. A paused agent's `apply_patch` without a file it can parse is not refused

**Code.** While an agent is paused, `PreToolUse` refuses an edit tool's call when it names a
file, and every shell command (HOOK-6). An `apply_patch` whose text names no file State can parse
is let through.

**Spec could say.** Every call of an edit tool is refused while paused, whatever its arguments.

**Recommendation.** Refuse by tool name while paused; the path matters only for lock checks.
