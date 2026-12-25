# Architecture

## Principles

1. **One log, one history.** Everything authoritative (agents, intents, resource touches, contract
   changes, claims, tasks, decisions, notes, dependency edges, commits, conflicts,
   notifications) is an `Event` in the append-only log `state.db`. The current `State` is a pure
   fold over events (`State::apply`). This gives versions (`seq`), `changes since vN`, snapshots,
   and crash recovery.
2. **Fast path without an LLM.** Event intake, claims, conflict detection, notification routing,
   and knowledge invalidation are deterministic and complete in microseconds.
3. **Slow path is asynchronous and rare.** Semantic extraction of decisions and knowledge runs on
   a bounded queue, once per agent turn, with a rate limit. An LLM is never called per event.
4. **Raw data is separate from signal.** Raw tool calls are written to `traces.db` as a separate
   stream. When the queue overflows, telemetry is dropped, not coordination.
5. **Give the agent changes, not history.** The agent gets a few lines about what concerns it
   specifically, not an event feed.

## Data flow

```
hook payload ──► hooks.rs ──► TraceRow ──► bounded queue ──► trace-writer ──► traces.db
                    │
                    ├─► observe_write / observe_read (observe.rs)
                    │        significant change? ──► Body::Touched / Body::ContractChanged
                    ▼
               Engine::commit (one SQLite transaction, under one writer lock)
                    │  append → State::apply → reactor::react → derived events → append …
                    ▼
               broadcast (SSE) ─► dashboard
                    ▼
               hook response: additionalContext with this agent's notifications
```

Compaction by level (raw → normalized → significant → knowledge → state):

| Level | Mechanism |
|---|---|
| raw → trace | payload truncation (file contents are not stored), merging identical consecutive calls within 30 s into one row with a counter, retention of 200k rows |
| trace → significant event | a file read is one event per (agent, file) per 30 min; a write is one per 10 min if the contract did not change and there is no open conflict; search and shell without writes produce no events |
| event → knowledge | contract changes, decisions, notes; note dedup (the same words in the same order: numbers, signs and negations count, case, punctuation and articles do not; and a second note on a test that fails, if it names nothing new) |
| knowledge → state | in-memory `State`; notifications with a collapse key (a new one replaces an unread one with the same key) |

## Modules

| File | Responsibility |
|---|---|
| `model.rs` | event schema (every event has a version `v`), entities, `State::apply` |
| `store.rs` | the log: `state.db` (events, snapshots) or Postgres; recovery: snapshot + replay; an event that can no longer be read is skipped, counted and tried again at each start; what is whole in a damaged `state.db` goes into a new one and the damaged file is kept beside it, the count logged at start and shown in `/v1/health` (`skipped_events`) and on the dashboard |
| `engine.rs` | the single writer: `commit`, `commit_if` (check-and-append under one lock, which makes claims and task grabs atomic; a step that cannot be written or hits a bug is taken back whole and counted, `failed_steps` in `/v1/health`), `survey` (whatever looks at the whole workspace reads a second copy of the state, so no hook waits for a dashboard), snapshots written in the background, metrics |
| `housekeeping.rs` | what time alone brings about: claims that ran out, idle and ended sessions, tasks given back, and once a day what sessions that ended over `STATE_KEEP_DAYS` ago left behind leaves the state, not the log |
| `traces.rs` | `traces.db`, the raw tool calls: one thread writes it, and what it cannot keep up with is dropped |
| `reactor.rs` | deterministic reactions (see below) |
| `api_news.rs`, `api_diff.rs` | the reaction to a change of a file's public API: who hears of it, what of it is news to them, and how the change reads |
| `syntax.rs`, `syntax/*.rs` | tree-sitter parsing, a file per language (TypeScript/JavaScript, TSX, Vue/Svelte scripts, Python, Rust, Go): exports with their signatures, imports, HTTP routes served and called |
| `analyze.rs` | what one file says: content hash, **contract** (export surface + HTTP routes, versioned so an upgrade of the extractor is not mistaken for an API change), imports, API calls; `linescan.rs` is the older scan by regular expressions (`STATE_INDEX=regex`) |
| `syntax/functions.rs`, `index/functions.rs` | the functions of a file by their prints, which find a copy under other names; which files and functions use one |
| `imports.rs` | which file of the repository an import names: relative paths, tsconfig `paths`, workspace packages, Python packages, Cargo and Go modules |
| `index.rs` | code index: what every worktree's files say, and who depends on whom by it (`dependents` / `dependencies`), also through re-exports and mounted routers |
| `index/routes.rs` | the HTTP routes in it: where a mounted router serves them, who calls them, which types their handlers speak |
| `git.rs`, `project.rs` | the `git` binary and what a git directory says (branches, how HEAD moved); a project's id, the same on every machine |
| `observe.rs` | what was read and written, as events: `observe_write` with a base from persistent state, or from `HEAD` on first encounter |
| `scan.rs`, `watch.rs`, `credit.rs` | one look at a worktree (branch, commits, dirty files, files that changed); when to look; whose a change or a commit found that way is |
| `premerge.rs`, `trial.rs` | would the work in each worktree still merge into its base: in the background, and `state check` |
| `knowledge.rs` | recording, finding and announcing decisions and notes; what each session was already shown |
| `agree.rs` | whether one statement says no more than another in other words: by its names, taken or refused, and the other words of each clause |
| `memory.rs` | notes in the style of the Diane core: dedup, BM25, priorities (importance, confirmations, freshness, status) |
| `hooks.rs` | what happens at each step of a session: start, prompt, before a tool call (locks and pauses are enforced here, for the edit tools and for the files a shell command visibly writes), after it, end |
| `sessions.rs` | which agent a session or a subagent is, and that it is alive: its steps keep its locks and its task |
| `dialects.rs` | Antigravity's and Grok Build's hooks, translated to and from the JSON that Claude Code and Codex speak |
| `shell.rs` | what a shell line does, as far as it can be seen without running it: its commands, the files they read and write |
| `goals.rs` | a session's goal and the files of the project it names (not those that only a command in it names), from its prompt, and its plan, from its own task list |
| `delivery.rs`, `briefing.rs` | which news goes out with a step or a commit and which waits for the digest; what a session hears when it starts |
| `callers.rs`, `process.rs` | who is calling: ties an MCP server's calls to the session whose hooks run in the same process (or to the subagent whose hook announced the call), and ends a session whose process is gone. The table is `processes.json` beside the log |
| `company.rs` | who else works where an agent does: one that works alone is asked for nothing that only others need, and hears when they come |
| `handover.rs` | what the last session in a folder leaves to the next (goal, the human's words, plan, task, uncommitted files), and what a subagent hears when it starts |
| `steps.rs` | whose work a change on disk is: when each session's commands ran, and what fits a file or a commit made then |
| `under.rs` | what a pull, a merge or a checkout replaced under the other sessions of a shared folder |
| `overlap.rs` | several agents changing one file: whose copy still has an open change, and what that means in one folder, on one branch, on several |
| `remains.rs` | what a finished session left changed in a file, for whoever is about to change it |
| `look.rs` | what an agent sees when it looks at one thing by itself: a file, an agent, a branch, or words |
| `groundwork.rs` | a file that an agent builds on has a newer version, committed on a neighbour's branch |
| `builton.rs` | the mirror of it: code on a branch nobody merged uses the file that an agent changes, for that agent; and which such branches wait when a session starts |
| `landed.rs` | what others have committed or pushed, for an agent that waits for it (`state_sync` with `wait_s`) |
| `light.rs`, `land.rs` | whether what others landed concerns a branch: what an agent hears of it after a merge or at a refused push, and `state land` (`light/judge.rs` holds two changes against each other, `kinds.rs` says which files are never harmless, `moves.rs` reads the reflog and the command, `passed.rs` which check still speaks for the branch) |
| `broken.rs` | which commit does not build or pass its tests, from runs in folders with nothing uncommitted: who is told, who is on it, where it passed again |
| `failed.rs` | what failed, from the output of a command: the tests of the common tools by name, the error, the files it names |
| `known.rs`, `noted.rs` | a failure others know: who met it and what became of it, the note that speaks of it, whether two notes say the same of one failure |
| `changes.rs` | the record of an API change: how an author's edits add up, and what of it is news to a copy |
| `contracts.rs` | whether a change to a file's API asks anything of the code that uses it |
| `rpc.rs`, `params.rs` | internal API shared by HTTP, MCP, and CLI: the table of methods; what a call carries, and the files and ids it names |
| `claims.rs` | taking and giving back claims (`claim.*`); `locktable.rs` decides what keeps whom out |
| `history.rs` | what happened, told in sentences: one event as a line, the changes since a version, the activity list, a search in it |
| `branches.rs` | a branch for the people who look after it (`branch.*`): is it safe to merge, its commits, what is not committed; and the first look at a repository (`repo.scan`) |
| `recall.rs`, `recall/*.rs` | code that is called back: whose work has it, who begins to use or copy it, how far a recall is (`recall/state.rs` is what the log keeps of it) |
| `backlog.rs` | the shared task list (`task.*`): what a task says, the notes on it, what can be claimed; `tasks.rs` decides who may change one |
| `stranded.rs` | what earlier holders of a task did for it that never arrived: where it lies and the command that brings it |
| `mcp.rs` | MCP stdio server: a thin proxy to RPC that attaches fresh notifications to every response |
| `routing.rs`, `locktable.rs`, `access.rs`, `identities.rs`, `families.rs`, `tasks.rs`, `deadlock.rs`, `push.rs`, `wakes.rs`, `words.rs`, `secrets.rs` | the rules proved in Rattle, each a few small functions the rest of State asks (see [Guarantees](guarantees.md)) |
| `hub.rs`, `edge.rs`, `withhold.rs` | one daemon for the local state and every workspace the machine is connected to; an edge: the copy of its workspace and the outbox; what the machine keeps to itself |
| `cloud.rs`, `accounts.rs`, `cloud_api.rs`, `intake.rs`, `auth.rs`, `persist.rs` | the server: its workspaces and who may do what in them; workspaces, tokens and people in a database; the way in over HTTP; what it takes from an edge; sign-in; the log in Postgres written behind |
| `serve.rs`, `connect.rs` | `state serve`, as a daemon, an edge or a server for many; `state login`, `join` and `logout` |
| `up.rs`, `daemon.rs`, `wiring.rs` | `state up`, `down` and `status`; the daemon as a login service or a background process; State's hooks and servers in the agents' configs |
| `localauth.rs` | the human's key |
| `feed.rs`, `wake.rs` | what the human's own assistant hears about the others; starting a quiet agent's CLI again |
| `semantic.rs` | slow path: `Decision:` / `Learned:` markers (not in a repository shared with a team); optionally `STATE_LLM=claude`, one Haiku call via `claude -p` per turn, with secret redaction |
| `view.rs`, `web/index.html` | dashboard snapshot, graph, metrics, the pages of an agent and a file; a no-build SPA embedded in the binary |
| `attention.rs` | the queue of what a human or a supervisor should look at, each item with the calls that resolve it |
| `impact.rs` | the impact map: where one agent's work meets another's, a sheet per file in flight |
| `digest.rs` | what was done in a period, per agent, and what State did for the team |
| `fallback.rs` | what a hook answers when no daemon does: the agent goes on |
| `loopback.rs` | one HTTP request to a server on this machine, for the hook binary, the commands, the MCP servers and the benches |
| `rig.rs` | what the load tests stand on: a repository with worktrees, servers as programs of their own, the calls agents make |
| `swarm.rs` | `state bench swarm`: many simulated agents against a real daemon, for latency and context-load measurements (see [100 agents at once](scale.md)) |
| `chaos.rs` | `state bench chaos`: kills the daemon, cuts edges off the cloud and makes an agent vanish while simulated agents work, and checks what survives |

## Reactor: fast path rules

| Trigger | Reaction |
|---|---|
| write to a file that another agent changed recently and has not committed (in the same folder) or merged and pushed (elsewhere) | `overlap` conflict, notify both, each told how the other's copy relates to its own: the same file in this folder, a copy of the same branch to pull, another branch to merge. It closes by itself, without news, when at most one copy still has a change |
| an edit that takes out an export another agent (a sibling subagent too) added in the same folder and had not committed | the one who edited is told to put it back if that was not meant (`[act]`), the one who added it that it is gone |
| a git command that takes or throws away what is in a folder, or a failed test there | the agent is told which uncommitted files there others changed, and who |
| others' commits come in with a merge, a pull or a rebase, or a push to main is refused because it has moved | the agent that did it is told, with the answer to that step or the next: what of theirs and its branch's meets (`[check]`), or at the refused push that `state land` does it in one step (`[act]`); worked out beside the hook on its own machine, nothing is recorded ([land.md](land.md)) |
| an agent commits on a branch of its own, where agents were seen to move the main branch by a push or `state land` within a day, and one did within 15 minutes or two other branches are at work | one `[fyi]` in a session, that there is `state land`. Which way work goes there stays on the machine (`ways.json`, `light/ways.rs`); a server's rule against pushes ends it |
| a test or a build fails in a folder with nothing uncommitted | each agent whose folder has that commit is told once, at its next shell command: which command failed, at which commit, for whom, since when, with which error, and who said it is on it. Those who met the failure themselves also hear where it passed again. A command that also passed at that commit is a flaky test or one machine's trouble: nobody is told. Nor when others met the same failure at a commit that does not have this one, or a note on that failure goes with the step |
| the output of a shell step names a failed test or an error, whatever its exit code | the agent hears at that step what others know of it, one line: the note that speaks of it, or who else met it on a branch without the agent's changes, and what became of it. Kept with the worktree (`fails`) |
| write to a resource under another agent's exclusive claim | PreToolUse refuses it (`STATE_LOCKS=warn`: warns); a write that got through anyway (a script, a lagging replica) opens a `claim_violation` conflict and notifies both |
| an agent waits for a lock held by an agent that waits for one of its own | `deadlock` conflict, notify each; it closes when a lock is let go and nobody waits in a circle any more |
| a lock is released, expires or is taken away | the owner is told if it was not its own doing; those waiting are told it is free |
| write to a file that another agent in the **same worktree** read | notification "changed since you read it", once until it reads the file again (another branch's edit does not change the reader's copy; Claude Code notices by itself and is not told) |
| file contract change | notify agents that edit/reserve/plan/read **dependent** resources (imports, calls to served routes, declared edges), and those that claim, plan or edit the file itself (an edit only from another copy) or read it in the same copy, never the author's own session or subagents, except those working in another worktree; the news is what the author changed, over all its edits (`changes.rs`), less what the recipient's copy already has, and is withdrawn when it is no longer true; urgent only when the change is in the recipient's own copy, otherwise a merge to prepare for. A change that only adds to the API, or changes nothing the dependent file names (`contracts.rs`), is told to nobody until a file comes to use it; `dependency` conflict if the recipient builds on it; notes anchored to the old contract → `stale` |
| a commit, on a branch not merged, of a file that an agent read in its own copy, while it changes or plans a file that depends on it; also when it comes to read or change them later | one `[fyi]` per neighbour, with the files, the branch and the command that shows them, once for each file; not when the agent has that version, changed the file itself (`overlap`), or heard what its API changed |
| an agent changes a file, says that it will, claims it, or reads it when what it was asked for names something of it, and code that somebody else's agent committed in the last day, on a branch not merged and not in its copy, uses that file | one line for the file, however many branches: whose code (finished or at work), on which branch, the names it uses, the command that shows it. `[check]` if a name it uses was removed or changed, only then for a removed or changed name; else `[fyi]`, for two files in two hours at most. It goes with the next step, whatever that is about. Not told: a file that used the same names before, one the agent changed too (`overlap`), one whose branch changed the file itself (`groundwork`), the work of its own family |
| an agent changes a file or says that it will, and a session that ended within the last day has a change of it in another copy that is not merged; also when that session ends after the agent said so | one `[check]` per such session and file: whose change it is, where the copy is and the command that shows it |
| agent started working on a file whose dependency **already** changed in another worktree | the same notification and conflict: event order does not matter |
| agent fixed the dependent file after the notification was delivered | the `dependency` conflict closes automatically |
| a function is recalled | `[act]`, one line, to each live agent whose own work uses or copied it (what its copy has and the commit it began from had not); those are found outside the writer lock. Not to who recalled it, nor to its session's others in the same folder; those in a worktree of their own hear it (`overlap::one_party`, as with an API change) |
| an edit begins to use or copy recalled code, as the machine that has the file says (`touched.recalled`) | the same line to that agent, once for each place |
| a recall is closed | unread news of it is taken back; who had read it gets one `[fyi]` |
| note stored | an `[fyi]` to the agents that work on what it is anchored to; one anchored to nothing is named, with the others, in the answer to a team-mate's next `state_*` call |
| decision with the same `topic` but a different `choice`, in one project or about one thing; not when the choices go together in other words (`agree.rs`) | `contradiction` conflict; each author is told both ids and how to close the one that loses |
| decision `supersedes` / withdrawn | the old one → superseded, its author, those who heard of it and those who confirmed it are told, a `contradiction` it was part of closes; notes `derived_from` it → `invalid`. A human's decision is changed by the human only |
| decision that says no more than an active one, in other words | it is not recorded: the first is confirmed by who said it, and nobody is told. Of what the human said and State told to everybody concerned, nothing is recorded at all |
| decision without a scope | told to the agents in its author's repository (outside one: in the same folder); a human's, to everyone |
| task completed / cancelled | dependents are unblocked: whom each is meant for, or who made it, is told, and whoever finished the task reads it in the answer / `broken_dependency` conflict |
| agent ended or quiet past the lease | its claimed tasks go back to the backlog; one it marked blocked stays marked, held by nobody |
| session ended | its claims are released; who builds on files it committed on a branch not merged gets one `[fyi]` that it has finished, with these files and which of them nobody is on now |
| message | a human's message, or one addressed to an agent, is urgent; an agent's message to everyone is news, which waits two minutes at the most |

## When a dependency problem counts as resolved

Editing the dependent file proves nothing by itself. So the machine that holds the file (the local
daemon or an edge) checks the text against the contract change after every edit of it, and when
the changed file arrives in that copy. The rules are in `contracts.rs`:

- new required fields that the type gained (`LoginRequest` + `tenantId: string`) must
  appear in a file that uses the type (for a struct or a record: that builds one; for a trait or
  an abstract class: that implements it); optional ones (`sso?: string`) are not required;
- a function with other parameters must be called with as many arguments as it takes;
- removed fields, removed exports, and vanished routes must no longer appear (what another file has in
  its place, `Index::still_there`, did not vanish);
- names are compared as whole words; a file that no longer depends on the changed one is fine.

The verdict is written to the log as a `conflict_checked` event (`ok` / `missing` / `unknown` with
an explanation), so the reactor stays a pure function and replay is deterministic. The reactor
closes the problem only on `ok` and records what exactly was checked ("now uses `tenantId`"). On
`missing`, the agent is told what is absent; on `unknown` (a change that names do not show, such as
another type of a parameter), the problem closes when the change arrives in the agent's copy, or
the agent closes it via `state_resolve` once the file works with the new version. An edge can send a verdict only for a problem whose dependent
agent works on that machine.

## Human and supervisor

- **Attention queue (`attention`)** is built from state on every request: what agents wrote to
  the human and is not answered or marked as handled, open problems, unread messages older than 3 minutes, quiet agents with locks, tasks, or uncommitted work, notes
  marked "needs check", blocked tasks, frequent tool errors. Each item contains
  `actions: [{label, method, params}]`. The dashboard renders buttons from them, and the
  supervisor calls them directly.
- **Causality.** Every event has a `cause`: reactor reactions point to the source event, an API
  change points to the edit it follows from. The feed shows stories, not rows.
- **Pause and freeze** are `AgentControl` events and locks from `human` / `supervisor`. They are
  enforced in PreToolUse (deny), not just announced.
- **Identity.** `state mcp operator` acts as `human`, `state mcp supervisor` acts as
  `supervisor`. Neither can be mistaken for a working agent; reads (`overview`, `report`,
  `attention`) deliver nothing and mark nothing as read.
- **Long-poll `state.wait`** holds a request until new events appear (up to 55 s) and responds
  with the changes and the size of the attention queue.

## How news reaches an agent

Every notification has a severity and a subject (the files it is about). Delivery decides when it
enters an agent's context, because with many agents most news is about someone else's work:

- **Urgent** (`[act]`: a human's message, a lock taken away, a deadlock, an API change already in
  the agent's own copy) goes out on the agent's next step. The same subject is urgent once per
  quiet period; later changes to it wait for a step on their file or a commit.
- **About what the step works on**: news whose subject is a file the current tool call reads or
  writes (or the code that depends on it) goes out with that step: an API change on another
  branch arrives when the agent opens the code that calls it. One such line per file and quiet
  period is enough to know that the file is busy, but not that something in it is broken: a changed
  or removed API that the agent's code uses is told once for each change, however busy the file is.
  That a file still does not match a change the agent has heard of is told when it had two minutes to
  adapt it, and taken back once it matches.
- **About work that is about to be committed.** A run of the project's code (tests, a build, a
  script) counts as a step on all the agent changed and has not committed, for what is broken in it.
  `git add` and `git commit` bring in addition what is held about these files and is `[act]`, or
  `[check]` and new to the agent: that others change a file too is said there only to an agent that
  has heard of nobody on any of them. `[fyi]` that was held stays held. The commit is neither
  refused nor delayed. A model reads what a hook adds together with the tool's result, so what comes
  up only at the commit is read right after it; the run of the tests before is the chance to read it
  in time. Antigravity and Grok Build show nothing at all before a call: there it goes with the
  answer to the commit. An Antigravity that does not send the output of a command (before app 2.38,
  CLI 1.5.22) shows nothing then either: at its next model call it hears what is `[act]`, and the
  rest with the digest.
- **An agent's message to everyone** waits two minutes at the most, or until the receiver commits:
  the first step after that brings all such messages together.
- **Everything else** waits for a digest: at the next prompt, on `state_sync`, or after
  `STATE_QUIET_MIN` minutes (default 10), at most a few lines at a time. The answer to a `state_*`
  call brings what a step on the files it names would bring; to an agent without hooks, everything.
- **What asks nothing** of the agent is not sent: the log, `state_file` and the dashboard have it.

Files that others change too, in copies of their own, are one line that names the files, each at most
once per quiet period: they matter at the merge or the next pull, and git says the rest. In one shared
folder an edit can take another's away, so there each is said in full, at once.

Repeated news about one subject coalesces (a later notice replaces an undelivered earlier one),
and lists of agents are cut to "A, B, C and 4 more". Measured with 100 simulated agents, this
keeps what State adds to an agent's context to about 1% of what the agent itself reads (see
[100 agents at once](scale.md)).

## Consistency

- **One writer per workspace.** Every change is appended by one writer; claims and task grabs
  are check-and-append under its lock (`commit_if`), so two agents cannot both get a lock.
- **In cloud mode the cloud decides.** An edge answers hooks from its local replica in well
  under a millisecond, but anything that must be decided once (claims, tasks, decisions, locks
  released for others) is forwarded to the cloud and acknowledged only after the log is durable;
  epoch fencing stops a second server from forking the log.
- **What a lagging replica can miss.** An edge's replica may be milliseconds to seconds behind.
  A lock taken on another machine in that window is not yet known to this machine's
  `PreToolUse` check, so an edit can slip through; the cloud sees the write and opens a
  `claim_violation` problem for both agents. Locks are a coordination tool with a post-hoc
  check, not a mutual-exclusion guarantee across machines.
- **During a network partition** claims and tasks are unavailable (an agent is told so), while
  the facts a machine observes queue in its durable outbox and arrive, exactly once, when it
  reconnects.

## What enforcement can and cannot stop

The `PreToolUse` hook refuses, before the tool runs: edits by a paused agent, edits to a frozen
file, and edits to a file another session locked (`STATE_LOCKS=block`, the default). It refuses
shell commands whose writes are visible in the command: redirections, `tee`, `sed -i`,
`perl -pi`, `mv`, `cp`, `rm`, `touch`, `truncate`, `ln`, `install`, `rsync`, `dd of=`, and git
commands that rewrite files, including inside `bash -c`.

It cannot see what a program does once it runs: `python script.py` or `npm run codegen` may
write a locked file. Such writes are caught afterwards by the file watcher and opened as a
`claim_violation` problem for both agents. Whose write it was follows from when the file changed:
it belongs to the session whose command ran at that moment, also when several share the folder. Hooks fail open: if the daemon is down or slow (over
1.5 s), the agent goes on without State rather than hang. Agents without hooks (anything that
only speaks MCP) are told about locks but not stopped. Hard isolation needs one worktree per
agent, which State encourages, or an OS sandbox.

## Rationale and alternatives

**Rust.** A hook runs on every tool call an agent makes, so process startup and latency matter.
A native binary responds in milliseconds, Node in tens of milliseconds. The daemon keeps state in
memory without GC pauses. Go would give similar speed but types the event schema more weakly. TypeScript is better for
the UI but loses on the hot path.

**SQLite + in-memory State instead of a "real" event store.** WAL with `synchronous=NORMAL`
survives a process crash. On power loss the last transaction may be lost, which is acceptable for
a coordination layer. Reads come from memory. A server can keep the same log in Postgres instead:
the reactor does not notice, because it is a pure function `(State, Index, Event) → [Body]`.

**Derived events live in the log.** Notifications and conflicts are events too, so replay is
deterministic, and the reactor does not run during replay. Cost: the log is a bit larger. Gain: a
complete history of "why agent X learned Y".

**The code index is a derived cache outside the log.** It can be rebuilt from git, so it does not
bloat the log. The base contract version used for comparison is stored in `State.files`
(persistently); otherwise a daemon restart or a race between a hook and the scanner would lose
changes.

Python modules resolve from every folder above the importing file that is not a package, and its
`src/`; Rust paths through `mod`, `use` and the crates of the Cargo workspace; TypeScript through
tsconfig `paths` and workspace packages. An import keeps the names it takes, so a re-exporting
file (a barrel, an `__init__.py`, `pub use`) links its users to the file that defines the name.
A Go import names a package (through `go.mod`, `go.work` and local `replace`): the index keeps the
package as its folder, and links the importer, and the other files of the package, to the files
that declare what they take or a type it leads to (`New()` gives a `Store`, whose `Get` a `User`).

**"Contract" instead of "any edit".** Dependent agents care not about every change to `auth.ts`,
but about a change to its export surface or routes. A route path may be put together from
several files: the router's (`GET /list`), those that mount it (`app.use('/api/users', users)`, a line
`route MOUNT` of their surface), and the caller's client (`axios.create({ baseURL })`); the index joins them
when it looks for callers. Tree-sitter reads TypeScript and JavaScript (Express, Hono and Next
routes, `fetch`, `axios`), Python (FastAPI, Flask, `requests`, `httpx`), Rust and Go. LSP is
overkill for this.

**Scanner on filesystem events.** `notify` (FSEvents on macOS, inotify on Linux) watches every
worktree and its git directory: on Linux folder by folder, leaving out what git ignores, since a
user's programs share one budget of watches (State takes at most half of it). An event marks the
worktree "dirty", and it is rescanned after 80 ms. A safety pass looks at worktrees with a session
every 10 s and at the others every 30 s, so a missed event costs latency, not correctness. Where
the system gives no watches, worktrees with a session are looked at every 2 s, and `state status`
and the dashboard say so, with the limit to raise. Looking without a reason takes a tenth of a core
at most, however many worktrees there are.

**A removed worktree leaves the state.** When its folder is gone and git no longer lists it (or
nobody has worked there for a day: a disk may not be mounted), a `worktree_state` with `gone`
removes its row, its files and its index entries, and what was open only because of it closes.

**git CLI instead of libgit2.** Git is present everywhere agents run, the semantics match what
agents see, and no C build is needed. The cost is about 5–10 ms per process; the scanner runs in
the background.

**LLM via `claude -p`, not via an API key in the daemon.** The daemon stores no key: it uses the
already authorized CLI. Off by default (privacy by default). The transcript
is truncated and passes through secret redaction, and the text itself is stored nowhere.

**Agent identity** is a hash of the full `session_id` (Codex ids start with a timestamp, so the
first characters coincide). The MCP server does not know the session; its calls are tied to it by
the process that started both the server and the hooks (`callers.rs`, `process.rs`), and without
one by (kind, worktree).

## Difference from Alike

Alike (alike.dev) builds "multiplayer for agents" on the same stigmergy idea: a shared world in
which agents leave traces. It is currently closed early access. State differs: it is
local-first (one binary; the cloud is optional), its fast path is deterministic and works at the level of code
contracts (who depends on what, including across worktrees), and raw telemetry is separate from
the authoritative log.

## Resources beyond code

A resource is just an identifier string with a prefix: `file:repo/path`, `api:/path`, `doc:…`,
`db:table`, `instrument:AAPL`, `experiment:run-42`. Claims, edges, tasks, decisions, and notes
work with any resources. Only the `index.rs` index is code-specific; it derives edges and
contracts automatically. Other domains need their own "indexer" behind the same
`dependents` / `dependencies` / `contract` interface.
