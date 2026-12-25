# Calling code back

Somebody finds that a function others already build on is wrong. With two agents you tell them. With
fifty, on as many branches, nobody knows who calls it by now, who copied it under another name, and who
only read it. `state recall` finds out, tells exactly those whose work has it, and goes on telling whoever begins
to use or copy it later, until you close the recall.

This is new (December 2026). It was tried in tests and in played scenes with simulated sessions, not yet by
teams of real agents.

## Look first

```console
$ state recall src/net.ts#retryWithBackoff "retries POSTs, must not"
retryWithBackoff in src/net.ts, line 1
In this form on 6 branches: main, feat/cart, feat/orders, feat/pay, feat/search, spike
2 agents build on it, and would be told:
  claude · orders on feat/orders: add in src/order.ts uses it (not committed)
  codex · pay on feat/pay: tryAgain in src/util.ts is a copy of it
Read it and has nothing of it: codex · search. Not told; State tells one when an edit of its begins to use or copy it.
Nobody is there to be told of this, so it is for the human:
  on the main branch: load in src/user.ts uses it
2 other agents have nothing to do with it.

Nobody was told. To tell those it concerns, now and later: state recall src/net.ts#retryWithBackoff "retries POSTs, must not" --tell
```

Without `--tell` it only looks. A method goes by its class (`src/net.ts#Client.send`), and
`src/net.ts#send` does if there is only one. The version meant is the one in the folder you stand in;
`#send@feat/pay` means the one on that branch.

## Tell

With `--tell` each agent whose work has it hears one line at its next step:

> [act] Your human recalled retryWithBackoff in src/net.ts: "retries POSTs, must not". In your work add in src/order.ts
> uses it. Change or replace it there and build no more on it; State sees when that is done. (r1f)

- **Who only read it** is left alone, and hears it with the edit that begins to use or copy it. So does a
  session that starts tomorrow.
- **Whom it does not concern** hears nothing. That includes an agent that edits something else in a file
  which always called the function, or gives such a file another name: what its branch began with is not its work.
- **An idle agent** hears it when somebody starts its next turn, like all news.

`state recall` alone lists the open recalls: how many were told, how many are clean now, who is left, and
what lies where nobody is to be told (on the main branch, in the work of sessions that ended). That part is for
you. `state recall r1f` shows one in full, `state recall --close r1f` ends it.

A recall never closes by itself. State does not see branches that no folder has checked out, or what a later
session digs out of the history, and an open recall costs next to nothing. The list says when nothing is left that
State sees.

## What counts

A recall is bound to the code, not to its path. State keeps prints of each function with the
index of a file: a hash of its text without spaces and comments, one in which its own variables have no names,
and for longer ones a sketch that tells how much two texts have in common. No text is kept, and no
model is asked.

| | Told | |
|---|---|---|
| uses it | yes | the file takes the function from a file that has the recalled form in that very worktree, also through a file that hands it on |
| a copy | yes | the same code from 30 tokens on, under whatever name and with whatever names for its variables |
| a changed copy | yes | at least 60% of the text is the same, as far as the sketches tell, and its author, or a session of its family, had read the original before |
| looks alike | no | the same, but its author had not read the original. Only you see it |
| changed or removed | no | in a copy or branch where the function has another form it is clean, and so is whoever calls it there |

Once the repair is pulled into an agent's copy its callers are clean without an edit. A copy has to be
changed where it is.

## An agent can recall, too

`state_tell` with `recall: "src/net.ts#retryWithBackoff"` instead of `to` sends the message to those it concerns, now and
later. They read which agent recalled it, with its reason in quotes; it never stands under "From your human".
Subagents with a worktree of their own hear it like any other agent, also when their lead or another subagent of
the same session recalled it. Who recalled it does not.
`state_deps` with a function shows who uses, copied or read it, and `state_resolve` ends a recall of the agent's own.
Yours only you close. At most 10 recalls of one session and 100 in all are open at a time.

## Limits

- **Clean means changed, not repaired.** State sees that the text is another one, not whether it is right now.
- **What stands around a function is not looked at**: a decorator, `async`, an attribute. A repair that only adds or
  takes away one of these is not seen, and the function still counts as the recalled one.
- **Functions and methods only**, in TypeScript and JavaScript, Python, Rust and Go. No types, values, SQL or prose.
- **Decisions and notes cannot be recalled.** Who was shown one is not in the log: what a session read in
  its briefing or with `state_recall` is remembered for half an hour, in memory. A decision that you revoke is
  told to those whose work it governs, and to whoever made the same one and so confirmed it.
- **A method is found by its name** in files that take its class: `store.get()` counts, also where `store` is
  something else that has a `get`. A call through a variable whose class the file does not name is missed.
- **Two functions that are written alike** on purpose (handlers, tests) can be "changed copies" of each
  other, when the author had read the first.
- **That a file was read** is known, not which lines of it.
- **A branch that somebody else began** counts as a whole: a session that goes on in it and writes in a file which calls the
  function since an earlier session put that in, is told.
- **Subagents that share a folder** with the agent of their session that recalled are not told: the answer names them.
- **A place is told once.** An agent that took the use out and puts it in again hears nothing; the list shows it as left.
- **Moved to another file and changed in the same edit**, a function counts as a changed copy of itself.
- **A State older than recalls that opens the same data folder** (or a server that is rolled back) loses the open
  recalls when it saves its next snapshot. Make them again after the upgrade.
- **Several sessions in one folder**: whoever wrote the file is told, and when two did, both may be.
- **Behind a team's server** what an agent began with is known from a copy of the main branch that some machine has.
  Where none has, everything that it wrote counts as its own.
- **An older State** on a machine says nothing of functions. Files whose text another machine has are
  known all the same, others are listed as not known, which is not clean. A server older than recalls says so.
- `STATE_WITHHOLD=api` keeps the functions of a machine to itself: its edits are looked at there,
  so an agent hears of what it begins to use, but not of what it had when the recall was made.
