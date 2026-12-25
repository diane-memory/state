# Landing on a main that moves

Many agents bring their branches onto one `main`. Each merges it, runs the check on the result, and finds
that main has moved meanwhile. So it merges and checks again. When it was measured, twelve agents ran the whole
check about 155 times for 20 landings this way, and most of their time went into it.

`state land` brings a branch onto main in one step. It merges what is new, looks whether anything of it
concerns the branch, and moves main at once if not. Only if something does, it runs the check on the merged state first.

This is new (December 2026). Whether something concerns the branch is judged by names. It can be wrong, and
[what it can miss](#what-it-can-miss) says how.

```console
$ state land
Landed: main is now 4443f4a7b. 1 commit landed on main since your check. None of it alters what your branch
changed or uses, so it was not checked again.
```

```console
$ state land
2 commits landed on main since your check. 8beb6fef9 ("Make grouper() strict") changed grouper(); your columns() uses it.
Checking your branch merged with main: python -m pytest -q tests (the one State saw pass here)
Landed: main is now 63335383f. The check passed on the merged state.
```

## What it does

1. It refuses when something is not committed, or when there is nothing to land. Before a check it also refuses when code
   lies in the folder that is not in git: the check would pass with it, and nobody else would get it.
2. It merges main into your branch. On a conflict it leaves the merge open in your folder and names the files. Solve
   it, commit, and run it again.
3. It decides whether the merged state has to be checked. It has to, if
   - something that landed since your check [concerns your branch](#what-concerns-a-branch),
   - nobody saw your branch's work, as it is now, pass the check. A check that ran without an option of the chosen one
     (`cargo clippy` for `cargo clippy -- -D warnings`), in another folder of the project, or before you merged a branch that
     has not landed does not count,
   - the check failed here the last time, or `state land` left you a conflict to solve, and nobody saw it pass since.
4. If not, main moves to the merged state. If so, the check runs in your shell and your folder, and nobody waits for
   you meanwhile. A pipe hides nothing: `pytest | tail -5` fails when `pytest` does. When it passes, only what landed during that check is looked at, and so on. When it fails, you see the end
   of its output and nothing is moved. Your branch has the merge then, so you can repair it there.

A lock keeps two landings from getting in each other's way. It is held for the merge, the look at what landed, and the
move (about 0.3 s in a Python library with files of 5,000 lines), never while a check runs. If the process dies, the lock is free. Whoever waits for it longer than 3 s says so, and gives up
after 10 minutes.

| Option | |
|---|---|
| `--check CMD` | The check, run in the folder you are in. Without it: `git config state.check`, run in the root, else the widest one that State saw pass here. It says which it takes. |
| `--into BRANCH` | Another branch to land on than the main one. |
| `--push` | Push to the remote, too. If that refuses because it has moved, it fetches and goes round again. If the server has a rule against it, it says what the server said and stops. It publishes your branch and nothing else: when main here has commits that the remote has not and that were not made on your branch, it names them, moves nothing and says what can be done. The lock is held during the push. |
| `--update-folder` | If main is checked out in some folder, bring that folder along, provided nothing is uncommitted there. |

**Main is checked out in some folder.** Moving it would leave that folder with the files of before, which look like
somebody's changes there. So it stops and says what to do: free main there (`git checkout --detach`), or
`--update-folder`.

**Which check State takes by itself.** One that an agent ran here and that passed. It takes none that does more than check, going
by its words: `npm publish --tag test`, `make test-and-deploy` and `pytest --snapshot-update` are not run again. It cannot know
what a script does inside. `git config state.check` settles it.

**No check is known.** If one is needed, it stops and says so. If nothing concerns the branch, it lands and says
that nobody knows a check.

It needs git and the `state` program, no daemon and no network. What it gets from the daemon is which check there is and what
passed it. When an agent's hooks announce the call, the daemon leaves that beside the worktree's reflog
(`state-seen.json` in the git folder), since the shells of many agents cannot reach it. `state land` keeps its lock, who owes a
check and what it checked itself in the git folder, too (`state-land/`, `state-checked.json`). Where this is missing, the check runs
once more than it had to.

## How agents learn of it

`state land` is for projects where agents bring work onto the main branch themselves. State names it only where it saw agents
of the repository move that very branch within the last day, by a push or `state land` of their own, or when an agent's own push to it
was just refused because it had moved; where a server refused a push to it by a rule (a protected branch, changes by pull
request only), it never names it again.

There an agent hears one line, with a commit on a branch of its own, if another agent landed within the last 15 minutes or
agents are at work on two other branches or more:

> [fyi] When this is ready for main: `state land` merges, checks again only if what landed concerns your branch, and moves
> main in one step.

With `--push`, if it was the remote's branch that agents moved. It comes once in a session, and not to an agent that works alone or has
used the command. In trial runs without it agents
took the command up only after they had merged, checked and been refused once.

When a push to main is refused because main has moved, the agent hears:

> [act] main moved by 2 commits (cart, pay) meanwhile, so your push was refused. `state land` does it in one step: it
> merges, checks again (`python -m pytest -q tests`) only if what landed concerns your branch, and moves main at once.

An agent that merges by itself hears only of what concerns its branch:

> [check] main brought 1 commit (cart). cart changed grouper(); your columns() uses it. Run the check on the merged
> state before you push.

If nothing does, it hears nothing, and neither where State cannot tell (data, an unread language, very large changes), although
`state land` would check then. We tried a line that said that no second check was needed. In three runs with twenty
agents each, 105 of the 120 pushes that followed such a line had another check in front of them.

## What concerns a branch

State holds two changes against each other: what landed, and what the branch has of its own. It reads both from git, with
the same index of single functions that [recalls](recall.md#what-counts) use.

| They meet when | Example |
|---|---|
| one side altered something that a line added by the other side uses | a new parameter, a changed default or result, a new name, a removed field, a constant with another value |
| a function no longer raises an error that the other side's new code waits for | `except ParseError` |
| both altered the same function, or both made one of the same name in the same place | git may put both into one file without a conflict |
| one side removed an import or a module that the other side's new code uses | `os` in a file that no longer imports it, `require('./colors')` |

Comments, docstrings and formatting are no change. A name that the code makes itself (a parameter, a local variable, a
function of the same file) is not a use of somebody else's. What a language keeps private counts for its own file only, and
reaches others through the functions there that call it. Names that everything has (`get`, `items`, `run`) count behind a dot
only where the class or module is named, too.

### Files that are never harmless

Some files can change what any code does. When one of them is on either side, and the other side has more than texts and
pictures, the merged state is checked:

- **lock files:** `package-lock.json`, `yarn.lock`, `Cargo.lock`, `poetry.lock`, `uv.lock`, `go.sum` and any other `*.lock`;
- **dependencies:** `package.json`, `pyproject.toml`, `requirements*.txt`, `setup.py`, `Cargo.toml`, `go.mod`, files that pin a version of a language;
- **the build:** `Makefile`, `Dockerfile`, `tsconfig*.json`, `vite.config.*`, a package's `build.rs`, `.cargo/`, CI workflows;
- **test and lint configuration:** `conftest.py`, `pytest.ini`, `tox.ini`, `jest.config.*`, `vitest.config.*`, `eslint.config.*`, `mypy.ini`;
- **the shape of data:** migrations, `*.proto`, `*.graphql`, `*.prisma`, `schema.sql`, OpenAPI files;
- **generated and vendored code:** `generated/`, `gen/`, `vendor/`, `*_pb2.py`, `*.pb.go`, `*.min.js`;
- **configuration:** `.env*`, `config.*` and `settings.*` that are not code.

One in the folder of an example, a demo or a benchmark matters only to what is in that folder.

It is checked, too, where State cannot tell: data files, scripts, links and submodules, a language whose functions it does not read (it reads
TypeScript, JavaScript, Vue, Svelte, Python, Rust and Go), a file that does not parse where it was changed, one over
512 KB, more than 400 changed code files on a side or 6 MB of them. Texts, pictures and styles never ask for a check.

## How good the judgement is

| Pairs of changes that git merges cleanly | Broken, and it asks for the check | Broken, and it does not | Fine, and it does not | Fine, and it asks |
|---|---|---|---|---|
| 78 whose joint result is known by test (Python). The rules were made on these | 26 | **0** | 49 | 3 |
| 175 from the history of 24 public repositories in Python, TypeScript, Rust and Go, with one planted break in 78 of them. The rules had not seen them | 77 | **1** | 72 | 25 |

In the second row, 19 of the 25 are pairs where State cannot tell (mostly dependencies and lock files), and 6 are
warnings about a name. In the one it did not ask for, the new code turned out to use another function under that name, so the
plant was no break. Looking at it still showed a fault in State, which is repaired.

Read these numbers with care. A planted break is easier to find than a real one: it is a name that the other side
uses, by construction. And "fine" means that nothing was planted, not that it was tested.

## What it can miss

- **What goes through calls.** Your code calls `a()`, `a()` calls `b()` in another file, and `b()` changed. Of 32 such
  pairs, 17 would have landed without a check. Within one file State follows what is private to it, and no further.
- **What a type asks of those who fill it in.** A method that is new in a Python base class or a Go interface, which your
  new class lacks; a new case of a Rust `enum`, which your `match` over `Self::…` lacks; a Go constant whose number shifts because one
  was put in before it.
- **Names that everything has, on a thing whose class is not named:** `settingsStore.get("a")`, when `Store.get()` changed. And a
  function that a module hands on by another name (`export { priceOf as costOf }`).
- **What a module does when it is loaded:** `HANDLERS["mail"] = 1` outside a function. A list that only grew counts as unchanged.
- **Names that are put together at run time**, reflection, dependency injection, and fixtures that a test takes by the name
  of a parameter.
- **Data and global state:** two changes that write the same table, port, file or environment variable.
- **Behaviour that no name shows:** a program that becomes too slow, an order in which things happen, code at the
  top level of a module that runs when it is imported.
- **Texts and styles that code reads:** a test that holds a file in `docs/` against its text, a class that a stylesheet lost.
- **A narrow check.** If State only ever saw `pytest tests/test_cart.py` pass, that is the check it takes. `git config
  state.check` settles it for everybody.

So keep a check on main itself, by CI or by whoever is there last.

## Switch it off

`git config state.light off` in a repository, for all its worktrees on this machine. `STATE_LIGHT=off` in the
[daemon's environment](configuration.md#environment-variables), for all agents' news on the machine. Then no agent hears of any of
this. `state land` still works where it is off (it reads the same two settings), and checks whenever something has landed.

## Across machines

Nothing of this is recorded or sent. The machine where the merge happened has both sides in its own git. From the shared state
it only takes the names of the branches the commits were made on. Sessions whose hooks go straight to a server, with no State on
their machine, do not hear of it. They can still run `state land` where the program is installed.
