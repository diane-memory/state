# Open questions (State protocol 0.1)

Places where what State did and what a protocol other servers implement should say parted ways.
Q1, Q2 and Q4–Q17 are closed: State now does what the specification requires, each with a
conformance check (see the commits "Qn closed" on this branch). One remains, decided.

## Q3. Reads are workspace-wide (decided)

Any credential that may call a method may read the whole workspace: an agent token in the cloud
reads `log.after` from seq 1 and `log.snapshot` with every agent, note, memory and notification.
Access control (guarantee 1) governs only what a caller may change or speak as.

**Decision.** Kept for 0.1, by design: a workspace is a team's shared view. protocol.md §12 says
so. Revisit when workspaces mix people who should not read each other's notes (a role that writes
only its own facts and reads only what concerns it).
