# Handoff-F: Phase 5 (S rework round) - Start commands starve behind slow prepares (#318)

**Date:** 2026-12-11
**Branch:** fix/318-start-starvation (on 09be291, S verdict REWORK)
**Issue:** #318

This round covers only the two production findings in S's REWORK (`handoff-S.md`). Everything else the story delivers is in the previous round's handoff-F (commit 612257f) and is unchanged.

## What was done

**Finding 1: the start worker retried a refused registration every second**
- `crates/gridops-reconciler/src/fleet.rs`:
  - New `pub(super) const START_RETRY_INTERVAL` (15 s), documented with the reason: a persistent refusal (missing App permission, outage, secondary rate limit, a held name, #130) was asked about 600 times in the 10-minute registration window.
  - New `RefusedStarts`: an in-process map from placement id to when its last register-and-start attempt failed. It is a static beside `STARTING`/`StartClaim`, for the same reason the claim is: test modules build `Reconciler` by struct literal.
  - The step body moved into `start_registering(app, AfterRefusal)`:
    - `start_prepared(app)` is still `start_worker`'s step, and the entry point T's tests call. It runs with `AfterRefusal::Wait`: it skips a placement whose last attempt failed under `START_RETRY_INTERVAL` ago.
    - `tick` runs it with `AfterRefusal::RetryNow`, so each pass retries as before.
    - The first attempt on a placement is still immediate, so AC2 holds.
    - After each attempt, if the placement is still `registering` and the attempt returned `Err`, the failure is noted (from the pass as well, which restarts the worker's wait). Otherwise the note is cleared.
    - Pruning: each run first keeps only the notes of placements in its own `registering` read. A placement found to have left `registering` under its claim is cleared too. A placement that is started, expired or abandoned therefore leaves no note behind.

**Finding 2: fleet-health concern table**
- `docs/design/fleet-health.md`: new `undelivered-commands:<host>` row in the "Live (`collect_live`, #201)" table, covering the severity, the trigger, the index it reads, the title, detail, link and `since`.

**Docs**
- `docs/fleet-api.md`: the "about every second" sentence now says the first attempt is made within about a second of the prepare's result, then a 15-second wait after a failed attempt, plus every pass (about every 30 seconds).
- `CHANGELOG.md`: the #318 Fixed entry names the 15 s wait after a failed registration.

## Design decisions

- **15 s, not the pass's 30 s or a few seconds.**
  - A one-off GitHub error is retried within 15 s.
  - A persistent refusal costs about four calls a minute per placement (worker plus pass), not sixty. S's case of five machines comes to about 20 calls a minute, against about 300 before this fix.
  - Under the default prepare cap of 1, a machine has at most one placement `registering`, so the wait delays only that runner and cannot starve another start.
  - 30 s would also have been safe, but it brings back the old 30 s latency for a transient error and would make T's "start goes out once it clears" test wait twice as long.
- **The wait applies to the worker, not to the pass.** This follows S's "Each pass keeps retrying as before". A failure seen by the pass still restarts the worker's wait, so the two paths together never retry faster than the worker alone would.
- **Only an `Err` starts the wait.**
  - `register_and_start` returns `Ok` without an upstream call when the machine has no work authority, so there is nothing to throttle.
  - A GitLab registration failure abandons the placement inside `fleet_material`, so it never comes back to be retried (evidence.md).
- **A fixed interval, not exponential backoff.** S asked for "a named interval". `REGISTRATION_TIMEOUT_MILLIS` already bounds the whole window, so a fixed interval caps the calls at about 40 from the worker over the 10 minutes.
- **The pruning is two-sided.** Each run keeps only the notes whose placement appears in its `registering` read, and each attempt clears its own note when the placement left. Worker and pass run concurrently. In the worst case, one prunes a note the other has just written, and the cost is a single early retry.

## Reuse / extend-vs-new

- The rework extends the existing start step (`start_prepared`, now a thin wrapper over `start_registering`).
- `RefusedStarts` follows the in-process static pattern of `StartClaim` (the A-dup gate accepted it as a keyed static claim). No new crate, worker or module.

## Architecture notes for A

- One reconciler module is touched: `fleet.rs`.
- No new dependency, schema or contract change.
- `start_prepared`'s signature and its role as the worker's step are unchanged. The step body is now the private `start_registering`, with a two-value mode (`AfterRefusal`) that only `tick` sets to `RetryNow`.
- New in-process state: a static `Mutex<BTreeMap<String, tokio::time::Instant>>`, keyed by placement id.
  - It uses `tokio::time::Instant`, so a test on a paused tokio clock sees the wait advance with the clock.
  - Placement ids are unique, so parallel tests in one process do not share entries.
- `START_RETRY_INTERVAL` is `pub(super)` so T's test can reference it.

## Deviations from spec / wireframe

None. The interval and wait follow S's required change.

## Tier 1 self-check (incl. tests now GREEN)

Every command ran through the build-env/process-guard wrapper.

```
cargo fmt --all && cargo fmt --all --check            -> clean
cargo clippy -p gridops-reconciler --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 14.55s   (no warnings)
cargo test -p gridops-reconciler --locked
    test result: ok. 176 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 87.14s
```

The 176 tests include both `start_latency_tests`:
- `a_prepared_runner_is_started_without_waiting_for_the_next_pass`, the first attempt immediate;
- `the_start_step_and_a_pass_register_a_prepared_runner_once`.

They also include `jit_conflict_tests`, `registration_cap_tests` and the GitLab lifecycle tests, which drive refused registrations through the pass. This round touches no other crate.

## Evidence appendix

`docs/handoffs/0318-start-starvation/evidence.md`, section "F, S-rework round (start retry wait)":
- the pass interval (`reconcileIntervalSeconds`, default 30);
- GitLab's failed registration abandoning the placement (`fleet_material` / `fail_unstarted`).

## Tests that look wrong (for T)

None. **One test is still owed, and it is T's to write.** S's finding 1 asks for a test in `crates/gridops-reconciler/src/start_latency_tests.rs`, and F writes no tests. It should use the existing `GitHubRegistrations` harness (`conflict`, `asked`):
- while GitHub refuses, `asked` stays bounded across many `fleet::start_prepared` calls (or a spawned `fleet::start_worker`) within `fleet::START_RETRY_INTERVAL`;
- once the refusal clears, the start goes out (after the interval through the worker, or at once through `fleet::tick`).

On the previous round's code that count grew once per call, so such a test fails there.

## Known issues

These are S's advisories, carried for the PR text. None was a required change.
- The default cap of 1 slows fast machines by about 2-3 s per runner in a burst.
- AC1 is tested at `RegistryService::poll_commands`, with no raw HTTP poll test.
- The plan test A ruled for the worker's `registering` read was not written (S verified the plan by hand). That is T's to add.
- `pendingPreparesRequest` has no unit test, and no U walk exists yet.
- Item 4's saving on the lossy host is unmeasured.
- A capped runner can still hit the 10 min queue timeout.
- The #316 merge order matters for the shared seams. If #316 lands second, its start-step changes belong in `start_registering`.

## Files changed

This round:
- crates/gridops-reconciler/src/fleet.rs
- docs/design/fleet-health.md
- docs/fleet-api.md
- CHANGELOG.md

The story's full production file list is in the previous round's handoff-F (commit 612257f). This round adds `docs/design/fleet-health.md`.
