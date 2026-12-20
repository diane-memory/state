# Open questions (State protocol 0.1)

Places where what State does today and what a protocol other servers implement should say may
part ways. Protocol 0.1 describes State as it is; each question says what the code does, what the
specification could say instead, and a recommendation. None of them changes State's behavior
here: that is the owner's call.

## Q3. Reads are workspace-wide

**Code.** Any credential that may call a method may read the whole workspace: an agent token in
the cloud reads `log.after` from seq 1 and `log.snapshot` with every agent, note, memory and
notification. Access control (guarantee 1) governs only what a caller may change or speak as.

**Spec could say.** Either keep this (a workspace is a team's shared view, by design) and say so
in the security section, or add a role that writes only its own facts and reads only what
concerns it.

**Recommendation.** Keep it for 0.1 and state it plainly (done in protocol.md §12); revisit when
workspaces mix people who should not read each other's notes.

## Q8. `task.update` has no ownership check

**Code.** Any caller may change any task's status or assignee, including a task claimed by
another agent. `task.claim` is atomic, but a second agent can then `task.update` the task to
`claimed` with itself as assignee, or mark it `done`.

**Spec could say.** Only the assignee's family, the creator, or an operator may change a claimed
task; others get 403 or 400.

**Recommendation.** Add the check for `status` and `assignee` changes and keep `note` open to
everyone.

## Q11. Health and identity answers differ between profiles

**Code.** Local: `GET /v1/health` → `{ok, version, workspaces, skipped_events, …}`; `whoami` →
`{machine, owner, local, operator}`. Cloud: `GET /healthz` (server-wide, no per-workspace health)
→ `{ok, workspaces_open, storage, skipped_events}`; `whoami` → `{owner, name, role}`.

**Spec could say.** One health shape at `<base>/v1/health` in both profiles (with the workspace's
`version` in the cloud), and one `whoami` shape with optional fields.

**Recommendation.** Add `/w/<ws>/v1/health` to the cloud and a common core to `whoami` in 0.2.

## Q13. The default answer to an unreadable Antigravity payload

**Code.** For kinds whose tools treat a missing answer as a refusal (`antigravity`, `grok`), a
readable payload gets an explicit allow. An unreadable one gets `{}` for `antigravity`.

**Spec could say.** HOOK-1 asks for "an explicit allow" in every case.

**Recommendation.** Check what Antigravity does with `{}`; if it is not an allow, answer the
explicit allow there too. The conformance suite checks only the native kinds.
