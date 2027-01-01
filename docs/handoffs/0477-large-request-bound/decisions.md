# Decisions: #477

- 2027-01-01 10:38 AM MST: the story worktree `0477-large-request-bound` from origin/master 6c1c2f78c1 in the checkout the other story worktrees of this project use. #477 is open and not built on master (no commit or branch names it). The server has no story and no run for #477 (12 stories of the project listed, none for it; only this branch exists). Level in-session (the order's). The code survey (admission flow, #432/#437/#453/#461 tests, harness, docs) was done by a read-only agent and is in the brief. Chosen rule: a platform that waited an hour for room holds the machine closest to fitting shut to other platforms, one machine fleet-wide, until placed; the wait is a small table (migration 0071) because an intent never gets older than 10 minutes. The driver used is the one the loader issued for this project (the snapshot embedded in it is from 2026-12-29); if the run refuses it, that is reported, not worked around. Relay-fault restarts used: 0 of 3 per stage.

## A (Phase 3, up-front plan review) — 2027-01-01 10:45 AM MST
- **Decided:** BLOCK, 8 findings (B-1 to B-8) and 12 warnings in `handoff-A.md`. The design stays (one held machine, a wait table, inside admission). The rule needs these amendments: the hold outlives the 10-minute expiry of a request; a machine busy preparing is held too; the wait starts on the capacity refusal itself; a platform that can hold nothing is passed over; persistent runners' room does not count as coming back; intents are tried in turn order; only fix sandboxes are exempt; the slice's clock is used for all reads and writes of the wait table.
- **Assumed:** pools ask again for an expired request within a pass or so; a pool's own pause after failures could make that longer, which the grace of B-1 has to allow for.
- **Hedged:** W-9 and W-10 (idle runners given up, and room counted when a pool is chosen) are judged tolerable for the length of a hold, from reading only.
- **Evidence:** read the issue, the brief, `admission.rs`, its shared and lock tests, `empty_places.rs`, `warm_runner.rs`, `given_up.rs`, the reconciler's pass order, the pool deletion steps and its index test, migrations 0022, 0035, 0055 to 0058, 0066, 0068 and 0070, and the docs and web lists of reasons. No build or test was run.
- 2027-01-01 10:47 AM MST: plan review round 1 BLOCKed (handoff-A.md: B-1 to B-8, W-1 to W-12; the design stays, the rule as written did not give its bound). The brief was amended in place in one edit: the rule section (hold stored in the wait row with a 5 minute grace; a fitting machine that is busy preparing is held; the wait starts on the domains_fit signal; the first due platform that yields a machine holds; persistent allocations do not count as returning room; turn order per distinct Asks; the slice clock for the table; only fix sandboxes exempt), the file list (composite foreign key, child module, web map, reason table, pool_delete suite, node_modules link) and the tests (16 cases). Started again with the same arguments, no resume argument. A second plan-review refusal ends this story: report, no third brief.

## A (Phase 3, up-front plan review, round 2) — 2027-01-01 10:53 AM MST
- **Decided:** PASS. B-1 to B-8 are resolved by the amended brief. Seven warnings (W-13 to W-19) in `handoff-A.md`. W-13 says how rule 6 is to be read: only a machine that passed `candidate_compatible` and `pool_has_capacity` for the deciding request can be held.
- **Assumed:** W-13 is a gap in wording, not in intent, since the brief passes over a paused pool and says nothing is held for a request that can never fit.
- **Hedged:** the 5 minute grace is judged enough from reading only (an expired request does not pause its pool); the brief asks the stage to check it against the reconcile pass.
- **Evidence:** read the amended brief, `admission.rs`, its shared and lock tests, the reconciler's pass, its expiry and its provisioning failure policy, `warm_runner.rs`, `empty_places.rs`, `given_up.rs`, migration 0022 and the docs that name #477. No build or test was run.

## T (Phase 4, RED) — 2027-01-01 11:14 AM MST
- **Decided:** 25 tests (22 admission, 1 schema, 1 pool deletion, 1 web), all failing on the missing rule. The made-up clock moves the stored times into the past instead of calling a test-only entry with a given `now`, so the tests run, and fail on behaviour, before any code exists. The grace is pinned as a range (shut after 4 minutes, open within 28), since the brief allows more than 5. W-14 has a test too.
- **Assumed:** `held_host_id` is set only on the row that holds a machine; a place given in a platform's turn counts in the slice's `admitted`.
- **Hedged:** that all tests can pass together is checked by reading only. Clippy did not run: the build machine's shared compile cache fails.
- **Evidence:** `handoff-T-red.md`: 25 failed on their assertions; 71 `fleet::admission`, 17 `fleet_schema` and 9 `pool_delete` tests pass; every setup step ran without an error on the code as it is.

- **Waiver:** the T-red commit asked the pre-commit hook to skip its type check (AFTERSIGHT_RED_COMMIT=T-red): its tests come before their code.

## F (Phase 5, implementation) — 2027-01-01 11:39 AM MST
- **Decided:** the rule is in `fleet/admission_hold.rs`, called from `run_slice` and `evaluate`. The machine with the smallest shortfall over all distinct requests of the platform is held (W-14). The table is written in a transaction that reads first, so it never waits for the lock (W-16). The grace is 5 minutes.
- **Assumed:** a pool asks again for an expired request within a few passes of 30 seconds.
- **Hedged:** the second decision inside one slice (the platform a machine is held for is placed during the scan itself) is written but has no test.
- **Evidence:** all 25 tests of T pass, and with them `fleet::`, `fleet_schema`, `pool_delete`, `per_run` and `given_up`; clippy and fmt are clean. See `handoff-F.md` and `evidence.md`.

## T (Phase 7, GREEN) — 2027-01-01 11:57 AM MST
- **Decided:** PASS. No production code has to change. One test added for the path F left untested (the hold decided again inside one slice). `serve_ahead`'s test-only function stays.
- **Assumed:** the module runs the brief names are enough here; CI runs the full suites and the browser tests.
- **Hedged:** that the added test would fail without the second decision is read from the code, not run. One line of `brief.md` names a build machine and home-directory paths; the repository is public, so it and the branch history need a fix before the first push.
- **Evidence:** `handoff-T-green.md`: 283 fleet tests, 18 schema, 10 pool deletion, 267 per_run, 11 given_up and 33 web tests pass; clippy, fmt and eslint are clean; the query plan of the new read uses the queue index.

## A (Phase 7, anti-duplication gate) — 2027-01-01 12:00 PM MST
- **Decided:** PASS. The change extends `run_slice` / `evaluate` and shares the sums of `domains_fit`; no parallel path. Four warnings in `handoff-A-dup.md`.
- **Assumed:** the brief's file list stands for the Reuse map, as at the plan review.
- **Hedged:** judged by reading; no build or test was run here.
- **Evidence:** read `admission_hold.rs`, the diff of `admission.rs`, the other code, migration and doc changes, the consumers of queue reasons, and a trial merge with current master (no conflict). `brief.md` still holds the line T-green reported (a build machine's name, home-directory paths); it needs handling before the first push.

## Run restarts — 2027-01-01
- **Restart 1 of 3 (load step), 12:09 PM MST:** the run stopped `run-state-unrecorded` and its text said the line was cut short or changed in the relay. Started again with the same arguments and no resume argument. Earlier, at 12:08 PM MST, one run stopped `secret-left-on-disk` on library files in a Vite cache; the operator side compared them with the installed packages and cleared it, and that run was started again at 12:09 PM MST with the same arguments.
- **Stop after restart:** the spec audit returned ADVISORY-HOLD (two lines of the brief hold neutral-word defects); reported to the operator, not restarted.
- 12:15 PM MST: on the operator's word the local branch was rewritten before any push so that no commit holds machine, path or place wording (two lines of the brief and the time labels of this file). Hits before: 13 added lines, after: 0; commit messages 0 before and after. The difference between the old and the new tip is 12 reworded lines in two handoff files and nothing else; the code is unchanged. A bundle of the old branch is kept outside the repository.
- **Restart 2 of 3, 12:22 PM MST:** after another `run-state-unrecorded` stop.
- **CI fix round, 12:52 PM MST:** change #510 came back with one failing test in CI and a conflict with master in `CHANGELOG.md`.

## F (fix round for change #510) — 2027-01-01 1:02 PM MST
- **Decided:** master (8b090b31) is merged in, left staged for the run's commit; no rebase. `CHANGELOG.md` keeps the entries of both sides. The stale table count in `db.rs` (83, now 84) is in a test, so it goes to T with the exact edit; F edits no tests.
- **Assumed:** T-green makes that edit before the run pushes.
- **Hedged:** the full suites were not run here; CI runs them.
- **Evidence:** on the merged tree only `fresh_database_applies_every_migration` fails (left 84, right 83); the other tests run, clippy and fmt are clean. See the fix round in `handoff-F.md`.

## T (Phase 7, GREEN, fix round for change #510) — 2027-01-01 1:11 PM MST
- **Decided:** PASS. The stale table count in the migration test of `db.rs` is now 84, and the test names `fleet_room_waits`. No production code changes.
- **Assumed:** this test was the only cause of the failed CI part, as CI and F's module runs reported one failure.
- **Hedged:** the full suites, the browser tests and the type check were not run in this round; CI runs the suites.
- **Evidence:** on the merged tree 286 core fleet and database tests, 43 core integration, 332 reconciler, 107 API and 27 web tests pass; clippy, fmt and eslint are clean. See `handoff-T-green.md`.

## A (Phase 7, anti-duplication gate, fix round for change #510) — 2027-01-01 1:14 PM MST
- **Decided:** PASS. The merge of master and the test count change nothing in how the story extends admission; no parallel path. The four warnings of the first round stand.
- **Assumed:** the brief's file list stands for the Reuse map, as before.
- **Hedged:** judged by reading; no build or test was run here.
- **Evidence:** read `admission_hold.rs`, the diff of `admission.rs`, the other production and migration changes and the `db.rs` test edit against 8b090b31; searched master's code changes since the first base for a second reader of queue reasons, allocations or intents (none). See `handoff-A-dup.md`.
