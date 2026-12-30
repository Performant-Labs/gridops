# Handoff-F: Phase 6 - Pool setting for the size of the in-memory /tmp (#502)

**Date:** 2026-12-29
**Branch:** issue-0502-tmp-size
**Issue:** #502

T's tests for this story all pass. **Three older tests in `crates/gridops-core/tests/fleet_schema.rs` fail** until T lists the new column
there; the four-place edit is under "Tests that look wrong (for T)".

## What was done

- `migrations/0070_in_memory_tmp_size.sql`: nullable `runner_pools.in_memory_tmp_mib`, `CHECK (> 0)`. NULL means 1024.
- `crates/gridops-core/src/fleet/targets.rs`: `inMemoryTmpMib` in the settings input and output; stores, keeps and checks the size; a new
  size moves the platforms' revision.
- `crates/gridops-core/src/fleet/admission.rs`: the fit check and the command use the pool's size.
- `crates/gridops-core/src/fleet/protocol/agent.rs`: `IN_MEMORY_TMP_MIB` is now `DEFAULT_IN_MEMORY_TMP_MIB`. The wire format is unchanged.
- `crates/gridops-api/src/fleet/profiles.rs`: a refusal names `inMemoryTmpMib`; the audit entry records the size.
- `src/features/fleet/admin-contracts.ts`: both fields in the request (optional) and the response (size defaults to 1024).
- `src/features/fleet/fleet-profile-section.tsx`: the "In-memory /tmp" switch and "/tmp size" field, as in the wireframe.
- `src/features/fleet/fleet-ui.tsx`, `api-tokens-section.tsx`: `FieldError` moved from the second to the first, unchanged.
- `docs/fleet-api.md`, `docs/fleet-agent.md`, `docs/openapi/gridops-v1.json`, `CHANGELOG.md`: the size, the new refusal field, the rollback.

## Design decisions

- **The size is a column on `runner_pools`.** It is one value per pool. In the profile's `config_json` an older API would refuse the
  unknown key; on the profiles it would be copied to every platform and lost when all are removed.
- **NULL for "never set", not a default of 1024 in the schema.** The default then lives in one Rust constant.
- **A size change moves the revision also while the option is off.** T's handoff asks for it. The cost is that waiting runners are asked
  for again after such a save.
- **The half-of-memory limit applies only while the option is on; 0 is always refused.** This is D's open question 3. AC4 read literally
  would also refuse an oversized value sent with the option off. The web form never sends one.
- **The web form resets the size to the server's answer after a save.** A size typed before the switch went off is not sent, so the field
  would otherwise show a value that is not stored.

## Reuse / extend-vs-new

Everything extends the #394 setting: the same save function, fit rule, refusal, audit entry and form section. The brief has no reuse map.
The only new functions are small helpers in the same files. `FieldError` was moved instead of copied.

## Architecture notes for A

- Schema: one nullable column. API: one optional request field, one new response field.
- **Changed response:** a refusal for lack of memory names `inMemoryTmpMib`, where it named `inMemoryTmp`. It is in the changelog.
- Admission's candidate query gains one lookup of the pool by its key.
- Eight code files plus the migration and docs, above the scope cap's guide of about six. I did not split: the parts are small, belong to
  one setting, and T's tests cover them as one.

## Deviations from spec / wireframe

None. D's four open questions are implemented with the recommended answers. `handoff-D.md` records no approval, and there is no
`handoff-A.md`.

## Tier 1 self-check (incl. tests now GREEN)

| Check | Result |
|---|---|
| T's Rust tests (`gridops-core`, `gridops-api`; commands in `handoff-T-red.md`) | 10 passed, 0 failed |
| T's web tests | 12 passed, 0 failed |
| All web tests (`npm test`) | 794 passed |
| `gridops-reconciler` tests | 657 passed, 4 ignored |
| All `gridops-core` and `gridops-api` tests | 4 failed, in 2 targets: 3 in `fleet_schema` (below), 1 timing test (below) |
| `cargo fmt --check`; clippy with CI's flags; ESLint; `npm run build` with `tsc`; `npm run validate:openapi` | clean (OpenAPI: valid, 73 warnings) |
| Rollback SQL from `docs/fleet-agent.md` | the `DROP COLUMN` works after all migrations on an empty SQLite database |

The timing test is
`classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`: its three attempts held the write lock 62, 59 and 93 ms
against limits of 52, 58 and 50 ms while the whole suite ran. Alone it passed 3 of 3. This change does not touch that code. I did not run the suite
on the base commit.

Clippy without CI's `-A clippy::unused_async_trait_impl` fails in `gridops-tart-agent`, which this change does not touch.

Not done: no server was started by hand (the HTTP tests start one), and I did not look at the screen in a browser.

## Evidence appendix

`docs/handoffs/0502-tmp-size/evidence.md`

## Tests that look wrong (for T)

`crates/gridops-core/tests/fleet_schema.rs` lists every column that a migration adds, so any new column fails
`additive_upgrade_preserves_every_legacy_row_index_and_trigger`, `the_0048_rebuild_keeps_every_target_and_reference` and
`gitlab_upgrade_from_0046_keeps_the_fleet_graph_and_every_reference` with `runner_pools: added columns`. The repair:

1. In `ADDED_BY_0050`, `runner_pools`, after `"per_run_runners INTEGER NOT NULL DEFAULT 0"`:
   `"in_memory_tmp_mib INTEGER CHECK (in_memory_tmp_mib > 0)",`
2. In each of the three lists that hold `("per_run_runners", "INTEGER", Some(0))` (near lines 364, 399 and 1591), after that entry:
   `("in_memory_tmp_mib", "INTEGER", None),`

With this edit in a scratch copy, all 17 tests of the file pass. The worktree's file is unchanged.

## Known issues

- After a rollback to a version without the size, every pool has 1024 MiB again, and a pool with the option on and less than 2048 MiB of
  memory gets no runners. `docs/fleet-agent.md` says what to do first.
- On a machine that also keeps work folders in memory (#414), a larger `/tmp` counts in that feature's own fit check, so a job's work
  folder can go back to disk.
- A size above 4294967295 is refused as an invalid body, without naming the field, as for `memoryMib`.

## Files changed

- `migrations/0070_in_memory_tmp_size.sql` (new)
- `crates/gridops-core/src/fleet/targets.rs`
- `crates/gridops-core/src/fleet/admission.rs`
- `crates/gridops-core/src/fleet/protocol/agent.rs`
- `crates/gridops-api/src/fleet/profiles.rs`
- `src/features/fleet/admin-contracts.ts`
- `src/features/fleet/fleet-profile-section.tsx`
- `src/features/fleet/fleet-ui.tsx`
- `src/features/fleet/api-tokens-section.tsx`
- `docs/fleet-api.md`
- `docs/fleet-agent.md`
- `docs/openapi/gridops-v1.json`
- `CHANGELOG.md`
