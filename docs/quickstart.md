# Quickstart

This page gets State running on one machine in about five minutes: start the daemon, wire a repository, run two agents in two git worktrees and see what each of them gets. Nothing leaves your machine.

You need `state` installed. See [Install](install.md).

## 1. Start State

In your project folder:

```bash
state up
```

It does everything in one go and prints what it did:

- starts the daemon in the background (a login service: launchd on macOS, systemd on Linux) on
  `http://127.0.0.1:7777`, with data in `~/.state`;
- finds the agents on this machine and wires them **globally**, for every repository and worktree:
  Claude Code, Codex, Antigravity and Grok Build (the editor previously called Cursor) get hooks and the MCP server
  `state`; your own Claude Code and Codex also get `state-operator`;
- scans the repository (all its worktrees) and shows a few links it already understands, such as
  `web/src/LoginForm.tsx → /api/auth/login → server/auth.ts`.

It only adds its own entries to agent configs (other hooks and MCP servers stay) and keeps a
`.before-state` copy of each file the first time it changes it. Codex asks you once to approve the
new hooks (`/hooks` in its TUI). `state status` says later whether it works: is the daemon up, who is
wired, who was heard from. `state up --dry-run` shows what it would do; `state down` stops
the daemon and `state down --unwire` also removes the wiring.

### Without `state up`

To wire one repository by hand instead: run `state serve` in a terminal, then
`state install /path/to/repo` (writes `.claude/settings.json`, `.mcp.json` and `.codex/hooks.json`
in that repository; a new worktree only gets them once they are committed, or run
`state install` in it too).

## 2. Open the dashboard

Run `state open`. It opens `http://127.0.0.1:7777` in your browser, signed in as you, so you can pause, wake and freeze from there. Agents appear as soon as they start. A browser that is not signed in shows only the sign-in screen.

## 3. Give each agent its own worktree

Agents should not share a working copy. Make one worktree per agent:

```bash
cd /path/to/repo
git worktree add ../repo-auth -b claude/tenant-auth
git worktree add ../repo-ui -b codex/login-form
```

With `state up` nothing else is needed: the wiring is global, so new worktrees work at once.

Start Claude Code in `../repo-auth` and Codex in `../repo-ui`. Both agents appear on the dashboard under Agents, with their branches.

## 4. What each agent sees

At session start the agent gets a short briefing in its context: who else is working, what is locked, open conflicts, open tasks, active decisions and key notes. In a workspace with several repositories it covers the one the agent works in and what belongs to none; the rest is a one-line count. News already waiting for the agent is added to it.

When an earlier session in the same folder is over, the briefing also says what it was on and what it left: its goal and your words, the steps left of its plan, its task with the last note, the files not committed. "Continue" is then enough for the next session. A subagent gets a few lines when it starts: the decisions in force and who else is at work.

After that, news arrives with its next prompt, or with the first tool call it matters to. For example, if the Claude agent changes the public API of `server/auth.ts` and the Codex agent's `web/src/LoginForm.tsx` calls the route it serves, the Codex agent sees something like this when it next reads or edits one of the two files, runs its tests or commits (or within ten minutes, in a digest):

```text
[check] claude · shop-auth changed the public API of server/auth.ts on branch claude/tenant-auth:
LoginRequest gained `tenantId: string`. Your web/src/LoginForm.tsx calls /api/auth/login, which that
file serves: it has to match when claude/tenant-auth is merged into yours, not before. See it:
`git show claude/tenant-auth:server/auth.ts`.
```

`[check]` means the change is on another branch; had it been made in the Codex agent's own copy, it would say `[act]` and come with the very next tool call. No agent messaged the other. When the Codex agent updates `LoginForm.tsx` to match, the problem closes by itself. See [Agents](agents.md) for the details.

Agents can also use the `state_*` MCP tools to claim files, take tasks, record decisions and save notes. See the [MCP reference](mcp.md).

To see this flow without spending tokens, run `demo/scenario.sh` from the State repository while the daemon is running. It uses two real worktrees and real hook payloads.

## 5. Ask your own Claude

`state up` registered `state-operator` for Claude Code and Codex. In any Claude Code or Codex session ask in plain words: "what needs me?", "pause codex until I review its branch", "freeze server/billing/*". See [Operator](operator.md).

## Where to look

- [Dashboard](dashboard.md): the pages, actions and shortcuts.
- [Connect machines](connect.md): several machines, one workspace.
- [CLI reference](cli.md) and [Configuration](configuration.md).
