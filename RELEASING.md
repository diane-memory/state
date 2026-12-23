# Releasing State

A merge into `main` is a release. Work comes together on `dev` ([CONTRIBUTING.md](CONTRIBUTING.md));
when `dev` is ready, it goes into `main` by a pull request, and the release workflow does the rest.

## Versions and tags

The version lives in one place, `version` in `Cargo.toml`. Nobody tags by hand: the release
workflow tags `v<version>` on the merge commit in `main` when it publishes the release, so every
tag is a release, every release has a tag, and every tagged commit passed the release checks.
Tags `v*` can't be moved or deleted on GitHub (a ruleset): `install.sh`, `SHA256SUMS` and the
build attestations point at them.

Which number to bump, while State is before 1.0:

| Change | Bump | Example |
|---|---|---|
| Fixes only: nothing a client or a user could notice changes | patch | 0.2.0 → 0.2.1 |
| Anything new, or anything a client could notice (a method, an answer, an access rule, a page) | minor | 0.2.1 → 0.3.0 |
| The protocol is frozen and kept backward compatible from then on | 1.0.0 | |

The protocol has a version of its own (`protocol` in the health answer, [spec/README.md](spec/README.md)),
which changes only when `spec/` does.

Release notes are generated from the pull requests merged since the last release, grouped by
label ([.github/release.yml](.github/release.yml)): `feature`, `fix`, `proofs`, `protocol`,
`docs`, `breaking`. Give each pull request into `dev` one of them.

## 1. Get `dev` ready

On a branch from `dev`, merged into `dev` by a pull request like any change:

1. **Bump the version** in `Cargo.toml` (then `cargo build` updates `Cargo.lock`). The release is
   tagged `v<version>`; a version that is already tagged can't go into `main`.
2. **Recheck the proofs, if `verified/` changed since the last release.** On the x86-64 Linux
   machine with Rattle set up (see the top of `tools/prove.sh`):

   ```sh
   tools/prove.sh
   git add verified/PROVED && git commit -m "Proofs rechecked"
   ```

   It checks that Rattle is at the commit pinned in `verified/RATTLE`, rebuilds every crate in
   `verified/` with its proofs, refuses any axiom, checks that the proved copies are State's code
   and that the Rust and Rattle builds answer alike, and writes `verified/PROVED`. Rattle runs only
   on x86-64 Linux, so this step can't run on a Mac or on GitHub's standard runners.
   `tools/check-proved.sh` tells you, on any machine, whether it is needed.
3. **A new event shape** needs a new recorded log ([testdata/replay/README.md](testdata/replay/README.md)).
4. **The load tests**, alone and through a server, compared with the last release's build:

   ```sh
   state bench swarm --agents 100 --minutes 1 --pace 2             # one daemon
   state bench swarm --agents 100 --minutes 1 --pace 2 --edges 4   # a server and four machines
   ```

   No RPC errors, and `rpc:claim.acquire` in single milliseconds at the median. (Before 0.4.0 one
   lookup made it 137 ms, only with a server, and no other test noticed.)

## 2. Open the pull request from `dev` into `main`

```sh
gh pr create --base main --head dev --title "Release v0.2.0"
```

Besides the usual CI, a pull request into `main` checks that the version is new and newer than the
last release, that `verified/` still hashes to what `verified/PROVED` records, and that the newest
recorded log covers every event shape. Merge it when it is green (a merge commit, so `dev` and
`main` keep one history).

## 3. The release workflow

On the push to `main`, `.github/workflows/release.yml`:

1. reads the version; if `v<version>` is already tagged, it stops there (a push that is not a
   release, such as a hotfix to the docs);
2. checks the proofs' receipt and the proved copies again, and the recorded logs;
3. builds `state` and `state-hook` for macOS and Linux, attests them, tags `v<version>` on that
   commit and publishes the GitHub release with `install.sh` and `SHA256SUMS`
   (GitHub is short of Macs: a build that finds none in 15 minutes is cancelled without a step, and
   `.github/workflows/restart-lost-macs.yml` starts it again until it has one);
4. rolls the hosted server out, if it is configured (below), and waits for it to be healthy.

## The hosted server

The `deploy` job builds the container image, pushes it to Artifact Registry, points the VM's
`state-image` metadata at it and restarts the VM ([docs/self-host.md](docs/self-host.md), "A single
VM"). It runs only when these repository variables are set (Settings → Secrets and variables →
Actions → Variables), and in the `production` environment, which can require an approval:

| Variable | |
|---|---|
| `GCP_WORKLOAD_IDENTITY_PROVIDER` | the workload identity provider GitHub signs in with (no key file) |
| `GCP_SERVICE_ACCOUNT` | the service account it acts as: Artifact Registry writer, Compute instance admin |
| `GCP_PROJECT`, `GCP_ZONE`, `GCP_INSTANCE` | the VM |
| `GCP_IMAGE` | the image path without a tag, e.g. `europe-west4-docker.pkg.dev/<project>/state/state` |
| `STATE_PUBLIC_URL` | the server's URL, for the health check |

Until they are set, a release publishes the binaries and the hosted server is updated by hand:
the commands are in [docs/self-host.md](docs/self-host.md#upgrading).

## Moving to a newer Rattle

Check out the new commit in the Rattle checkout, run its `./bootstrap.sh`, update
`verified/RATTLE`, fix whatever proofs break, and run `tools/prove.sh`.
