# Install

State is one Rust binary, `state`, plus a small companion, `state-hook`, that agents call on every tool call. This page covers installing both, building them from source, checking that they work and removing them.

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

Copy both to a folder on your `PATH`, keeping them side by side:

```bash
cp target/release/state target/release/state-hook ~/.local/bin/
```

## Verify

```bash
state version
command -v state state-hook
state serve
```

`state serve` prints the address and the data folder, for example `state daemon on http://127.0.0.1:7777`. In a second terminal:

```bash
state rpc state.snapshot
```

It prints the current state as JSON. `state open` opens the dashboard, signed in as you.

## Uninstall

Remove the two binaries and the data folder:

```bash
rm ~/.local/bin/state ~/.local/bin/state-hook
rm -rf ~/.state
```

`~/.state` holds the event log, snapshots and wake logs. If you set `STATE_DIR`, remove that folder instead.

Repositories you wired with `state install` keep their files: the hooks in `.claude/settings.json`, the `state` entry in `.mcp.json` and `.codex/hooks.json`. Remove those by hand. Hooks never block an agent: when the daemon or the binary is missing, they do nothing.

## Next

- [Quickstart](quickstart.md): `state up` in your project, then start your agents.
- [Configuration](configuration.md): environment variables.
