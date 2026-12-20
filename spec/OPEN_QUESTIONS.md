# Open questions (State protocol 0.1)

Places where what State did and what a protocol other servers implement should say parted ways.
Q1, Q2, Q4–Q7 and Q9–Q17 are closed: State now does what the specification requires, each with a
conformance check (see the commits "Qn closed" on this branch). Two remain, one decided and one in
progress.

## Q3. Reads are workspace-wide (decided)

Any credential that may call a method may read the whole workspace: an agent token in the cloud
reads `log.after` from seq 1 and `log.snapshot` with every agent, note, memory and notification.
Access control (guarantee 1) governs only what a caller may change or speak as.

**Decision.** Kept for 0.1, by design: a workspace is a team's shared view. protocol.md §12 says
so. Revisit when workspaces mix people who should not read each other's notes (a role that writes
only its own facts and reads only what concerns it).

## Q8. `task.update` has no ownership check (in progress elsewhere)

Any caller may change any task's status or assignee, including a task claimed by another agent.
`task.claim` is atomic, but a second agent can then `task.update` the task to `claimed` with
itself as assignee, or mark it `done`.

**Planned.** Only the assignee's family, the creator, or an operator may change a claimed task's
`status` or `assignee`; `note` stays open to everyone. This check is being added together with
the proof of the task rules, on another branch; methods.md describes State as it is until then.
