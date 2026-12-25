# Does what landed concern my work?

Many agents bring their branches onto one `main`. Each merges it, runs the check on the result, and finds
that main has moved meanwhile. So it merges and checks again. When it was measured, twelve agents ran the whole check 169
times for 20 landings this way. What an agent lacks at that moment is the answer to one question: does what landed
since my last check concern my work? Nearly always it does not.

State answers it, in one line, with the very step that brought the others' work in.

This is new (December 2026). It is a judgement by names. It can be wrong, and [what it does not
see](#what-it-does-not-see) says how. It blocks nothing.

## What an agent hears

After a `git merge`, `git pull` or `git rebase`, alone or in a longer command or a script:

> [fyi] main brought 3 commits (cart, pay). None alters what your branch changed or uses: your `pytest -q tests` of
> 2 min ago still holds, so push now, before main moves again.

> [check] main brought 1 commit (cart). cart changed grouper(); your columns() uses it. Run the check on the merged
> state before you push.

When a push was refused because main moved, the same about what is on main now, before the agent merges it:

> [fyi] main moved by 2 commits (cart, pay). None alters what your branch changed or uses: your `pytest -q tests` of
> 40 s ago still holds. No second check is needed for them: merge and push in one command, before main moves again. If
> you want to check once more, do it after the push.

An agent that has merged main and checks the result hears it already at the end of that check, if main moved meanwhile.

- **Your check** is named only if State saw a test or a build pass and the branch's own work is still what was
  checked, byte for byte. Committing it, or a merge that git made alone, changes nothing about that. An edit, a commit
  after it, or a conflict solved by hand does. A check that failed since then ends it, too. Everything that landed since that check is
  held against the branch, not only the last merge.
- **A loop** (`for i in 1 2 3; do git merge main; pytest -q; git push …; done`) is one step: the line comes at its end.
- **Nothing is said** when nothing new came since the check, when the branch has no work of its own, when the push went
  through and nothing meets, when a conflict was solved by hand and not checked since, and when State cannot tell.
- The line usually comes with the answer to that step. If it takes more than 0.6 s, it comes with the next one.

## What counts as a meeting

State compares two changes: what landed, and what the branch has of its own. It reads both sides from git, on the machine where
the merge happened, with the same index of single functions that [recalls](recall.md#what-counts) use.

| They meet when | Example |
|---|---|
| one side altered something that a line added by the other side uses | a new parameter, a changed default or result, a new name, a removed field, a constant with another value |
| a function no longer raises an error that the other side's new code waits for | `except ParseError` |
| both altered the same function, or both made one of the same name in the same place | git may put both into one file without a conflict |
| one side removed an import or a module that the other side's new code uses | `os` in a file that no longer imports it |

Comments, docstrings and formatting are no change. A name that the code makes itself (a parameter, a local variable, a function of
the same file) is not a use of somebody else's. What a language keeps private counts for its own file only, and reaches
others through the functions there that call it. Names that everything has (`get`, `items`, `run`) count behind a dot only
where the class or module is named, too.

## Files that are never harmless

Some files can change what any code does. When one of them is on either side, and the other side has more than texts and
pictures, there is no green light. State names the file and asks for the check:

- **lock files:** `package-lock.json`, `yarn.lock`, `Cargo.lock`, `poetry.lock`, `uv.lock`, `go.sum` and any other `*.lock`;
- **dependencies:** `package.json`, `pyproject.toml`, `requirements*.txt`, `setup.py`, `Cargo.toml`, `go.mod`, files that pin a version of a language;
- **the build:** `Makefile`, `Dockerfile`, `tsconfig*.json`, `vite.config.*`, a package's `build.rs`, `.cargo/`, CI workflows;
- **test and lint configuration:** `conftest.py`, `pytest.ini`, `tox.ini`, `jest.config.*`, `vitest.config.*`, `eslint.config.*`, `mypy.ini`;
- **the shape of data:** migrations, `*.proto`, `*.graphql`, `*.prisma`, `schema.sql`, OpenAPI files;
- **generated and vendored code:** `generated/`, `gen/`, `vendor/`, `*_pb2.py`, `*.pb.go`, `*.min.js`;
- **configuration:** `.env*`, `config.*` and `settings.*` that are not code.

One in the folder of an example, a demo or a benchmark matters only to what is in that folder.

State says nothing at all where it cannot tell: data files, scripts, a language whose functions it does not read (it reads
TypeScript, JavaScript, Vue, Svelte, Python, Rust and Go), a file that does not parse where it was changed, one over 512 KB, or
more than 400 changed code files on a side or 6 MB of them.

Texts, pictures and styles never stand in the way.

## How good it is

| Pairs of changes that git merges cleanly | Broken and warned of | Broken and green | Fine and green | Fine, not green |
|---|---|---|---|---|
| 78 whose joint result is known by test (Python). The rules were made on these | 26 | **0** | 49 | 3 |
| 175 from the history of 6 repositories each in Python, TypeScript, Rust and Go, with one planted break in some. The rules had not seen them | 77 | **1** | 72 | 25 |

In the second row 19 of the 25 are pairs where State does not know (mostly dependencies and lock files) and 6 are
warnings about a name. In the one it called green, the new code turned out to use another function under that name, so the
plant was no break. Looking at it still showed a fault in State, which is repaired. A planted break is easier to find than a real one: it is a
name that the other side uses, by construction. "Fine" means that nothing was planted, not that it was tested.

## What it does not see

- **What goes through calls.** Your code calls `a()`, `a()` calls `b()` in another file, and `b()` changed. In 32 such pairs
  17 were green. Within one file State follows what is private to it, and no further.
- **Names that are put together at run time**, reflection, dependency injection, and fixtures that a test takes by the name of a
  parameter.
- **Data and global state:** two changes that write the same table, port, file or environment variable.
- **Behaviour that no name shows:** a program that becomes too slow, an order in which things happen, code at the top
  level of a module that runs when it is imported.
- **A push refused by a remote that this machine has not fetched from** (`fetch first`). What is there is not known here,
  so State says nothing until the pull.

So keep a check on main itself, by CI or by whoever lands last. The light saves the second check, not the
first, and not that one.

## Switch it off

`git config state.light off` in a repository, for all its worktrees on this machine. `STATE_LIGHT=off` in the
[daemon's environment](configuration.md#environment-variables), for the whole machine.

## Across machines

Nothing of this is recorded or sent. The machine where the merge happened has both sides in its own git and answers its own
agent. From the shared state it only takes the names of the branches the commits were made on. Sessions whose hooks go straight to a server, with no
State on their machine, hear nothing of it.
