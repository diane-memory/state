# Quickstart

This page gets State running on one machine in about five minutes: start the daemon, wire a repository, run two agents in two git worktrees and see what each of them gets. Nothing leaves your machine.

You need `state` installed. See [Install](install.md).

## 1. Start the daemon

```bash
state serve
```

The daemon listens on `http://127.0.0.1:7777` and keeps its data in `~/.state`. Leave it running. Open the address in a browser to see the dashboard. It is empty until an agent shows up.

## 2. Wire a repository

```bash
state install /path/to/repo
```

This writes three things in the repository:

| File | What changes |
|---|---|
| `.claude/settings.json` | Replaces the `hooks` section with State hooks for `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop` and `SessionEnd`. Other settings stay. |
| `.mcp.json` | Adds an MCP server named `state` (`state mcp claude`). Other servers stay. |
| `.codex/hooks.json` | Writes the same hooks for Codex. |

In the Claude Code settings, the `PreToolUse` hook is limited to `Write`, `Edit`, `MultiEdit`, `NotebookEdit` and `apply_patch`. The other hooks have no tool filter.

Codex asks you to approve project hooks once. Start Codex in the repository and approve them in its TUI with `/hooks`.

For Codex's MCP tools, add the server once per machine:

```bash
codex mcp add state -- state mcp codex
```

## 3. Give each agent its own worktree

Agents should not share a working copy. Make one worktree per agent:

```bash
cd /path/to/repo
git worktree add ../repo-auth -b claude/tenant-auth
git worktree add ../repo-ui -b codex/login-form
```

A new worktree only gets committed files, so either commit the three files from step 2 first, or
run `state install` in each worktree:

```bash
state install ../repo-auth
state install ../repo-ui
```

Start Claude Code in `../repo-auth` and Codex in `../repo-ui`. Both agents appear on the dashboard under Agents, with their branches.

## 4. What each agent sees

At session start the agent gets a short briefing in its context: who else is working, what is locked, open conflicts, open tasks, active decisions and key notes.  News already waiting for the agent is added to it.

After that, news arrives with its next prompt or tool call. For example, if the Claude agent changes the public API of `server/auth.ts` and the Codex agent's `web/src/LoginForm.tsx` calls it, the Codex agent sees something like this:

```text
[act] claude · shop-auth changed the public API of server/auth.ts on branch claude/tenant-auth
(not merged into yours): LoginRequest gained `tenantId: string`. Your web/src/LoginForm.tsx calls
/api/auth/login, which that file serves — update the call.
```

No agent messaged the other. When the Codex agent updates `LoginForm.tsx` to match, the problem closes by itself. See [Agents](agents.md) for the details.

Agents can also use the `state_*` MCP tools to claim files, take tasks, record decisions and save notes. See the [MCP reference](mcp.md).

To see this flow without spending tokens, run `demo/scenario.sh` from the State repository while the daemon is running. It uses two real worktrees and real hook payloads.

## 5. Add your own Claude as operator

In any folder:

```bash
claude mcp add --scope user state -- state mcp operator
```

Then ask in plain words: "what needs me?", "pause codex until I review its branch", "freeze server/billing/*". See [Operator](operator.md).

## Where to look

- [Dashboard](dashboard.md): the pages, actions and shortcuts.
- [Connect machines](connect.md): several machines, one workspace.
- [CLI reference](cli.md) and [Configuration](configuration.md).
