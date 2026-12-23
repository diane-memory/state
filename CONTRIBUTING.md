# Contributing to State

## Branches

- **`main`** is what is released. Every merge into it is a release (see [RELEASING.md](RELEASING.md)),
  so nothing is committed to it directly: it changes only by a pull request from `dev`, or from a
  hotfix branch.
- **`dev`** is where work comes together. It changes only by pull requests, and CI must pass on it
  at all times.
- **Work branches** start from `dev` and go back into it by a pull request: `<area>/<what>`, such as
  `locks/lease-renewal`, `docs/self-host`, `rattle/secrets`. One branch, one change; keep it short
  lived and rebase or merge `dev` into it when it falls behind.

```sh
git switch dev && git pull
git switch -c locks/lease-renewal
# … commits …
git push -u origin locks/lease-renewal
gh pr create --base dev
```

A **hotfix** for a release starts from `main`, goes into `main` by a pull request with its own
version bump, and is then merged back into `dev`.

## What a pull request needs

CI (`.github/workflows/ci.yml`) runs on every pull request and on every push to `dev` and `main`:

- `cargo test --release --locked`, which leaves nothing in the temporary folder: a test makes its
  folders with `scratch::dir`, and waits for a condition, not for a number of seconds;
- `docs/mcp.md` is what the binary says (`python3 tools/gen_mcp_docs.py`);
- the protocol conformance suite against State's own server, local and cloud
  ([conformance/README.md](conformance/README.md));
- a warning if the Rattle proofs in `verified/` changed since they were last checked.

Beyond a green CI:

- **Behavior a client can see** (a method, an event, an answer, an access rule) changes the
  requirement in [spec/protocol.md](spec/protocol.md) and its check in `conformance/` in the same
  pull request.
- **A proved function** (`verified/GUARANTEES.md` lists them) changes its Rattle copy and proof in
  the same pull request; `rattle_copy_is_verbatim` fails otherwise. The proofs themselves are
  rechecked before a release, on a machine that can run Rattle.
- **A new event shape** needs a new recorded log before it is released
  ([testdata/replay/README.md](testdata/replay/README.md)).
- **Public pages** (the landing page, README, `docs/`) say what State does and what is proved, in
  plain words.

## Commits

Small commits that each build and pass the tests, with a message that says what changed and why.
Repository content is in English.
