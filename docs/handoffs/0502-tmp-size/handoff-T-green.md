# Handoff-T-green: Phase 7 - Pool setting for the size of the in-memory /tmp (#502)

**Date:** 2026-12-29
**Branch:** issue-0502-tmp-size
**Issue:** #502
**Handoff-F reviewed:** `docs/handoffs/0502-tmp-size/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0502-tmp-size/handoff-T-red.md`

## Verdict

PASS. No blocking issue. The change has a UI surface, so U is next.

## Test repair

F flagged `crates/gridops-core/tests/fleet_schema.rs`, and F was right: the file lists every column a migration adds. I added
`runner_pools.in_memory_tmp_mib` to `ADDED_BY_0050` and to the three added-column lists (nullable, no default, after
`per_run_runners`). All 17 tests of the file pass. No production code changed.

## GREEN confirmation

| Command (under the run's build guard) | Result |
|---|---|
| `cargo test --locked --no-fail-fast -p gridops-core -p gridops-api` | one failure, the lock-timing test below; all else passes, the story's tests included |
| `cargo test ... --lib -- classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`, alone, 5 times | passed 5 of 5 |
| `cargo test --locked --no-fail-fast -p gridops-reconciler` | 657 passed, 4 ignored |
| `npm test` | 794 passed, 79 files |

**The one failure** is `fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`.
It limits how long a write lock is held, and F saw it fail in a full run too. This change touches no code under `fleet_health`.
Neither F nor I ran the suite on the base commit.

**The tests catch removed behaviour.** Many Phase 4 tests stopped at the first missing field, so I broke two behaviours on purpose
and then restored both files (`git checkout --`):

- A new size no longer moves the revision: `a_pools_in_memory_tmp_size_is_1024_until_set_and_kept_when_left_out` failed.
- Admission judges the fit with a fixed 1024: `an_in_memory_tmp_size_with_no_room_left_waits_instead_of_failing_the_slice` and
  `an_in_memory_tmp_is_sent_only_to_an_agent_that_declared_it` failed.

## Tier 1 results

| Check | Expected | Actual | Result |
|---|---|---|---|
| `cargo fmt --check` | clean | clean | PASS |
| `cargo clippy --workspace --all-targets --locked` with CI's flags | clean | clean | PASS |
| `npm run lint` | clean | clean | PASS |
| `npm run build` (includes `tsc --noEmit`) | builds | builds | PASS |
| `npm run validate:openapi` | valid | valid, 73 warnings (F reported the same) | PASS |
| `npx playwright test` | exit 0 | 243 passed | PASS |
| API smoke | save and read the size | covered by the `fleet_http` tests, which start a server | PASS |

My results agree with F's, except that the three `fleet_schema` failures are now fixed.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage | each criterion against a test (below); AC8 by reading the diff | PASS |
| Test quality | read the story's test diff: each names a behaviour and asserts results, not internals; no redundant test found | PASS |
| Other places assuming 1024 MiB | searched `crates/*/src` and `src`; the agent's work-folder fit already reads the command's size | PASS |
| Type safety | clippy, `tsc`; no new `any` or unchecked cast in the production diff | PASS |
| Error handling | 0, over half, lowered memory, and a server refusal are tested; a refused save changes nothing | PASS |
| Data integrity | the size is read and written inside the save's transaction; NULL reads as 1024 | PASS |
| API contract | optional request field, always returned; OpenAPI bodies are untyped objects, so its description carries the field | PASS |
| Security | the size is a `u32`, bound as a query parameter; the save uses the existing route and its checks | PASS |
| Migration safety | one nullable column; the rollback SQL in `docs/fleet-agent.md`, run on an in-memory SQLite database after all migrations, removes it | PASS |

## Acceptance criteria status

| AC | Status | Backed by |
|---|---|---|
| 1 stored with the pool, new migration | PASS | `a_pools_in_memory_tmp_size_is_1024_until_set_and_kept_when_left_out`; migration `0070` |
| 2 existing pools keep today's behaviour | PASS | same test; `fleet_schema` upgrade tests (NULL for every existing pool) |
| 3 `PUT` accepts, keeps when left out; `GET` returns | PASS | same test; `saving_a_fleet_profile_is_recorded_in_the_audit_trail` |
| 4 zero and over half refused, field named | PASS, see note 1 | `an_in_memory_tmp_size_of_zero_or_over_half_the_memory_is_refused`; `a_save_with_an_in_memory_tmp_size_that_does_not_fit_is_refused_naming_it` |
| 5 a new runner gets the size; no agent update | PASS | `an_in_memory_tmp_is_sent_only_to_an_agent_that_declared_it`; no agent file changed |
| 6 admission and fit use the pool's size | PASS | the two admission tests; the mutation check above |
| 7 screen field and audit event | PASS | `tests/pool-in-memory-tmp.test.ts`; the audit test |
| 8 API docs, OpenAPI, CHANGELOG | PASS | read in the diff; `validate:openapi` |

## Blocking issues

None.

## For U

- Playwright's route check loads the pool's settings screen with a recorded profile that has the switch off. No browser run has
  seen the switch on, the live limit, the inline error or the "Could not save" callout. Walk those, at phone width too.

## Advisory notes

1. A size over half of the memory sent while the option is off is accepted and stored; turning the option on is then refused until
   it fits. AC4 read literally would refuse it at once. This is D's open question 3, and no test pins either reading.
2. `handoff-D.md` records no approval of D's four open questions, and the run directory has no `handoff-A.md`.
3. The web form now always sends `inMemoryTmp`, so a page loaded before an API change to that setting overwrites it on save, as
   the form's other fields already do.
