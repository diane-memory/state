# Install

State is one Rust binary, `state`, plus a small companion, `state-hook`, that agents call on every tool call. This page covers installing both, building them from source, upgrading, checking that they work and removing them.

## Install script

```bash
curl -fsSL https://github.com/one-state/state/releases/latest/download/install.sh | sh
```

The script:

- detects your platform and downloads the matching build;
- checks it against the release's `SHA256SUMS` and stops, installing nothing, if anything does
  not match;
- puts `state` and `state-hook` in `~/.local/bin`, and changes nothing else (no service, no
  agent wiring: `state up` does that when you run it);
- tells you to add that folder to `PATH` if it is not there yet.

To read it first:

```bash
curl -fsSLO https://github.com/one-state/state/releases/latest/download/install.sh
less install.sh
sh install.sh
```

Each release archive also carries a signed build-provenance attestation, which shows it was
built by this repository's release workflow:

```bash
gh attestation verify state-linux-x86_64.tar.gz -R one-state/state
```

`STATE_VERSION=v0.1.0` (any release tag) installs that release instead of the latest.

Supported platforms:

| OS | CPU |
|---|---|
| macOS | Apple Silicon (arm64), Intel (x86_64) |
| Linux | x86_64, arm64 |

The Linux builds are static (musl), so they do not depend on the machine's glibc: they run on
Ubuntu 20.04, Amazon Linux 2 and CentOS 7 as well as current distributions. On any other
platform the script stops and points you to the source build below.

State calls the `git` on your `PATH`: 2.31 or newer (Ubuntu 22.04's 2.34 is fine).

To install somewhere else, set `STATE_BIN`:

```bash
curl -fsSL https://github.com/one-state/state/releases/latest/download/install.sh | STATE_BIN=/usr/local/bin sh
```

If the script is served by a State server instead of GitHub, it also falls back to that server's own builds (checked against the server's `/dl/SHA256SUMS`) and prints the `state up` line for that server. See [Connect machines](connect.md).

## Build from source

You need Rust 1.85 or newer.

```bash
cargo build --release
```

This produces two binaries in `target/release/`:

- `state`: the daemon, the CLI and the MCP servers.
- `state-hook`: the small binary hooks call. `state install` uses it when it sits next to `state`. If it is missing, hooks call `state hook` instead.

Put both in a folder on your `PATH`, side by side (`install`, unlike `cp`, can replace a `state` that is running):

```bash
install -m 755 target/release/state target/release/state-hook ~/.local/bin/
```

## Upgrade

Run the install script again (or build again), then `state up` once: it replaces the daemon that runs, of any earlier
version and wherever that was installed, and goes on with its tasks, decisions and notes. Only a daemon that you started
yourself with `state serve` is yours to stop first: `state up` says so, with its pid. Agents that were open keep the old
version's MCP server: restart them too. Where machines share a workspace, its server and the machines can be upgraded
one by one, the server first.

From 0.3.0 two things change that you may notice:

- What sessions that ended more than 7 days ago left behind (unread messages, which files they read and changed) leaves
  the working state; the log keeps it. `STATE_KEEP_DAYS=0` set before the first start of the new version keeps it.
- The local daemon answers only to its own address. If you reach it through a proxy or tunnel under a full domain
  name, set `STATE_PUBLIC_URL` to that address ([Configuration](configuration.md#environment-variables)).

## Verify

```bash
state version
command -v state state-hook
state up
state status
```

`state status` says whether the daemon runs, which agents are wired and which it has heard from.
`state open` opens the dashboard, signed in as you.

## Uninstall

First stop the daemon and take State out of the agents' configs, then remove the two binaries and the data folder:

```bash
state down --unwire
rm ~/.local/bin/state ~/.local/bin/state-hook
rm -rf ~/.state
```

`~/.state` holds the event log, snapshots and wake logs. If you set `STATE_DIR`, remove that folder too.

`state down --unwire` removes the login service and State's entries in `~/.claude/settings.json`, `~/.codex/hooks.json`, `~/.cursor/hooks.json`, `~/.cursor/mcp.json`, `~/.gemini/config/hooks.json` and `~/.gemini/config/mcp_config.json`, and the MCP servers `state` and `state-operator` of Claude Code and Codex. It prints what it removed and what is left to you. The `.before-state` copies beside those files, from before State first changed them, stay: delete them when you like.

Repositories you wired with `state install` keep their files: the hooks in `.claude/settings.json`, the `state` entry in `.mcp.json` and `.codex/hooks.json`. Remove those by hand.

Do this before you delete the binaries. While the daemon is stopped, hooks do nothing; with the binary gone, the shell that runs them reports "not found" on every step.

## Next

- [Quickstart](quickstart.md): `state up` in your project, then start your agents.
- [Configuration](configuration.md): environment variables.
