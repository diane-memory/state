# Recorded event logs

Each folder here is a vintage: `events.jsonl`, a log written by the build of that version (a few
hundred events, every kind of event that build had), and `state.json`, the state that build folded
it to. Every `cargo test` folds every vintage with the current build and compares
(`the_recorded_log_folds_to_the_recorded_state` in `src/replay_test.rs`), so users' logs of every
vintage keep loading and folding to what they did.

## When to record

- **A release changes an event's shape** (a new field, a renamed or removed one, a new kind of
  event): record a new vintage before tagging. The release workflow runs
  `cargo test newest_recording -- --ignored`, which fails when the newest vintage lacks a kind of
  event the build has, or when the build writes one of its events differently. Bump the version in
  `Cargo.toml`, then:

  ```bash
  STATE_RECORD=new cargo test record_the_replay_log -- --ignored
  ```

  This writes `testdata/replay/<version>/`. It never overwrites a vintage. Older vintages stay as
  they are: they are what users' existing logs look like.

- **`apply` is changed on purpose** so that an old log folds to a different state (a new rule, a
  new field of the state): first check that a user's log folds to what they should see, then fold
  every vintage anew, keeping its events:

  ```bash
  STATE_RECORD=refold cargo test record_the_replay_log -- --ignored
  ```

Commit the folder or the changed `state.json` files with the change that needed them.
