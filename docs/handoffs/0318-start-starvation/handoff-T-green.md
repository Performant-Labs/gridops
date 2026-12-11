# Handoff-T-green: Phase 7 (S rework round) - Start commands starve behind slow prepares (#318)

**Date:** 2026-12-11
**Branch:** fix/318-start-starvation (on 2767687)
**Issue:** #318
**Handoff-F reviewed:** docs/handoffs/0318-start-starvation/handoff-F.md (S-rework round)
**Handoff-T-red:** docs/handoffs/0318-start-starvation/handoff-T-red.md
**Handoff-S reviewed:** docs/handoffs/0318-start-starvation/handoff-S.md (REWORK, required changes 1 and 2)

This round covers only S's two required changes. The previous round's GREEN confirmation (12 RED tests, ten repaired existing tests, full workspace, vitest) stands; this round touches no crate but `gridops-reconciler` and docs.

## GREEN confirmation

The test S's finding 1 asked for is T's to write (F writes no tests). Two tests added in `crates/gridops-reconciler/src/start_latency_tests.rs`, on the `GitHubRegistrations` harness (`conflict`, `asked`), staged by path:

- `a_refused_registration_is_not_asked_again_within_the_retry_interval`: GitHub refuses; the first `fleet::start_prepared` asks at once (AC2 intact); thirty further steps (thirty seconds of the worker) leave `asked` bounded; the refusal clears; `fleet::tick` (the pass, no wait) starts the runner at once, one `start_runner` command.
- `the_start_step_tries_a_refused_registration_again_after_the_interval`: after a refusal that has since cleared, the worker's step starts the runner once `START_RETRY_INTERVAL` has passed (real 15.5 s sleep), so the wait ends and is not a permanent hold.

Run (through the build-env/process-guard wrapper):

```
cargo test -p gridops-reconciler --locked -- start_latency_tests
    test result: ok. 4 passed; 0 failed   (the two earlier tests plus these two)
cargo test -p gridops-reconciler --locked        (twice)
    test result: ok. 178 passed; 0 failed; 0 ignored   (79 s and 85 s)
```

**Mutation check (production restored after, `git checkout -- crates/gridops-reconciler/src/fleet.rs`; working tree shows only the test file):** disabling the wait (`if false && after_refusal == AfterRefusal::Wait && RefusedStarts::waiting(...)`) made the first new test FAIL (`GitHub was asked again within the retry interval of a refusal`), so S's "fails on the previous round's code" holds. The second test as first written also failed under this mutation, through a mid-interval assertion I later removed (see the flake below); as it stands it guards the opposite regression (a wait that never ends) and passes with the wait disabled, by design. A mutation that holds a refused placement forever would fail it (not run).

### One flake found and fixed in the test (not a production blocker)

On the first full run the first new test failed once (passed in isolation and on two later full runs). Cause: `REFUSED` is one process-wide map, and `RefusedStarts::keep_only` prunes every note whose placement is not in the calling step's own `registering` read. In production there is one database, so that is correct. In the test binary, 178 tests each run `tick` against their own database, so another test's step can wipe this placement's note and buy one early retry (which writes the note back). F's claim "placement ids are unique, so parallel tests do not share entries" holds for the entries but not for the pruning.

I fixed the test, not production: the first test now asserts `asked <= first + 5` over thirty steps (the regression gives thirty-one asks), with a comment saying why, and the second test no longer asserts the mid-interval "still registering" state (the first test owns the wait). Two further full runs were green.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all --check` | PASS |
| `cargo clippy -p gridops-reconciler --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS (no warnings) |
| `cargo test -p gridops-reconciler --locked` (F's command; F reported 176 passed) | PASS: 178 passed (176 + my 2); matches F |
| Docs diff of F's round | read: the `fleet-api.md` sentence, the CHANGELOG entry and the `fleet-health.md` row say what the code does (first attempt within about 1 s, 15 s wait after a failure, pass about every 30 s; concern `undelivered-commands:<host>`) |

Not re-run this round: the other crates, `npm test`, `npm run lint` (nothing outside `gridops-reconciler/src/fleet.rs` and docs changed since the previous GREEN).

## Tier 2 results

- **Coverage:** S's required change 1 now has its test; required change 2 is docs (checked by reading). PASS.
- **Test quality:** each new test names one behaviour, fails in isolation for the right reason (mutation above), sits at the reconciler level on the existing harness, and does not duplicate another. The 15.5 s real sleep is the cost of pinning "the wait ends" without a paused clock (the sqlx and HTTP stand-ins do not run on tokio's paused time); it runs in parallel with the rest, so the suite grew by nothing measurable. PASS.
- **Error handling:** the refusal path (`Err` from `register_and_start`) is now tested, including recovery. PASS.
- **Data integrity / security / migration / API contract:** no change this round. N/A.
- **Type safety:** no `any`-style casts; clippy pedantic clean.
- **Playwright:** not used by this change.
- **Evidence appendix:** the new tests rely on nothing in unchanged code beyond what `evidence.md` already lists (the pass interval, GitLab's abandon-on-failure); the 409-is-an-`Err` fact is in the diffed harness (`start_tests.rs`, `GitHubRegistrations::conflict`) and was exercised by the passing run.

## Acceptance criteria status

Unchanged from the previous GREEN: all eight PASS. S's required change 1: PASS (two tests above). Required change 2: PASS (row present).

## Blocking issues

None.

## Advisory notes

- **Test isolation hazard in production code (non-blocking).** `RefusedStarts::keep_only` prunes a process-wide map by one database's read, so two reconcilers over different databases in one process would drop each other's notes. Only a test binary does this (production has one database), and I made the test tolerant. If F ever touches this again, keying the map by database (or pruning only notes written by the same `Reconciler`) would remove the hazard and let the test assert `asked == first` exactly.
- Carried unchanged from S's list: default cap slows fast machines by about 2-3 s per runner in a burst; AC1 tested at `RegistryService::poll_commands`, no raw HTTP poll test; `pendingPreparesRequest` has no unit test and no U walk exists for the new form; the lossy host saving unmeasured; a capped runner can still hit the 10 min queue timeout.
- The plan test S noted for the worker's `registering` read was not added (S verified the plan by hand); advisory only.
