# Releasing State

1. **Recheck the proofs, if `verified/` changed since the last release.** On the x86-64 Linux
   machine with Rattle set up (see the top of `tools/prove.sh`), on the commit you are about to
   release:

   ```sh
   tools/prove.sh
   git add verified/PROVED && git commit -m "Proofs rechecked" && git push
   ```

   It checks that Rattle is at the commit pinned in `verified/RATTLE`, rebuilds every crate in
   `verified/` with its proofs, refuses any axiom, checks that the proved copies are State's code
   and that the Rust and Rattle builds answer alike, and writes `verified/PROVED`. Rattle runs only
   on x86-64 Linux, so this step can't run on a Mac or on GitHub's standard runners.
   `tools/check-proved.sh` tells you, on any machine, whether it is needed.

2. **Tag and push**, from any machine:

   ```sh
   git tag v0.2.0 && git push origin v0.2.0
   ```

   The release workflow first runs `tools/check-proved.sh`: if `verified/` no longer hashes to
   what `verified/PROVED` records, it stops before building anything. Then it builds for macOS
   and Linux and publishes the release.

To move to a newer Rattle: check out the new commit in the Rattle checkout, run its
`./bootstrap.sh`, update `verified/RATTLE`, fix whatever proofs break, and run `tools/prove.sh`.
