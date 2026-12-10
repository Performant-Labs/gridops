# Handoff-T-red: Phase 4 - Choose-first and choose-last pools

**Date:** 2026-12-10
**Branch:** feat/310-pool-priority (base 9bd3d57)
**Brief / wireframe reviewed:** `docs/handoffs/0310-pool-priority/brief.md`, the amended version that appeared (untracked) in the worktree at 16:19 while this phase ran. Its note says: "Spec amended … after T-red … F, T and S: build, test and audit against this version."

- I wrote the first tests from the set-aside brief (`refs/aftersight/interrupted/310-A_ARCH-1`). When the amended file appeared, I extended the suite to its new API surface and its AC1/AC7/AC8/AC9.
- I left `brief.md` itself unstaged: it is not my file. O should commit it.
- I also read `handoff-A.md` (findings 1-8, which I treat as rulings on the brief).
- Wireframe: N/A (two switches on existing forms; A finding 6 fixes the control).

## A precondition

Confirmed: A returned PASS on the plan (Phase 3), with 0 block and 8 warn findings (commit 9bd3d57). The amended brief agrees with A's rulings. It now states finding 5 itself: `Option<bool>` on update, the merged check, and no `runtime_changed`.

## Interface the tests pin

To compile, the tests need these names. All of them come from the brief or from A's rulings:

- **Migration:** `runner_pools.choose_first` and `runner_pools.choose_last`, plus the CHECK `NOT (choose_first AND choose_last)`.
- **Migration text:** the existing upgrade test `fleet_schema.rs` compares each table's stored DDL byte for byte, after removing the `ADD COLUMN` clauses it lists (`ADDED_BY_0050`). I added the two clauses exactly as the brief and A give them. F's migration must contain them verbatim, each on one line:
  - `choose_first INTEGER NOT NULL DEFAULT 0`
  - `choose_last INTEGER NOT NULL DEFAULT 0 CHECK (NOT (choose_first AND choose_last))`

  Columns are added in that order, and existing pools hold 0. If F has a reason to word the clause differently, T adjusts this test-only list at GREEN.
- **`gridops-core` `CreateRunnerPool`:** `choose_first: bool` and `choose_last: bool`, both `#[serde(default)]`.
- **`gridops-core` `UpdateRunnerPool`:** `choose_first: Option<bool>` and `choose_last: Option<bool>`.
- **Reconciler `Pool` (`FromRow`):** `choose_first: bool` and `choose_last: bool`, which `pool_query!` reads.
- **JSON:** `chooseFirst` / `chooseLast` on POST and PUT `/api/v1/runner-pools`, on the detail GET and on each list GET item, and in the `runner_pool.created` and `runner_pool.updated` audit metadata. The audit carries the resolved values, so a PUT that leaves both out records the stored values.
- **OpenAPI:** each of list GET, POST, detail GET and PUT in `docs/openapi/gridops-v1.json` mentions `chooseFirst` and `chooseLast`, in its own text or in a schema it `$ref`s. The test pins coverage, not wording.
- **Error message, word for word:** `A pool can't be both Choose first and Choose last.`
- **UI:** two `role=switch` controls named exactly "Choose first" and "Choose last", in the form section headed "Autoscaling", on both the new-pool form and the settings form.

**Existing test files changed so they compile once F adds the fields, or to declare the new columns.** Nothing else in them changed:

- `models.rs` `tests::pool()` and the two `UpdateRunnerPool` literals;
- `control_plane_contracts.rs:825`;
- the reconciler `tests::pool()`;
- `fleet_schema.rs`: `LEGACY_ADDED_COLUMNS`, `FLEET_ADDED_COLUMNS`, the 0048-rebuild list and `ADDED_BY_0050`;
- `tests/a11y/api-fixtures.json`: the recorded detail and admin list payloads (amended API surface item 9). They gain `"chooseFirst": false, "chooseLast": false`, which is an unmarked pool. The member list is empty.

## Tests authored

| # | Test | AC / ruling it pins | Tier, and why |
|---|---|---|---|
| 1 | `gridops-core` `models::tests::a_pool_cannot_be_both_choose_first_and_choose_last` (`crates/gridops-core/src/models.rs:974`) | AC1: `CreateRunnerPool::validate` refuses both on, with the message. Each one alone is valid. | Unit: pure validation. This is the cheapest place to pin the message text. |
| 2 | `gridops-api` `fleet_http` `pool_choice::a_new_pool_stores_its_choice_returns_it_and_audits_it_but_never_both` (`crates/gridops-api/tests/fleet_http/pool_choice.rs:144`) | AC1 on create, in seven checks (list below) | Integration through the real API binary: HTTP status, body, GET and DB constraint together. Same harness as `pool_images.rs`. |
| 3 | `fleet_http` `pool_choice::an_edit_keeps_a_choice_it_leaves_out_and_refuses_both_after_merging` (`pool_choice.rs:207`) | AC1 on PUT, in five checks (list below) | Integration: the merged-value check needs the stored pool. |
| 4 | `fleet_http` `pool_choice::the_openapi_spec_describes_both_choices_on_every_pool_operation` (`pool_choice.rs:273`) | Amended API surface 7 and AC8: list GET, POST, detail GET and PUT each describe both fields, `$ref`s included | Plain test reading the spec file. `npm run validate:openapi` (AC9) is a check, run at GREEN. |
| 5 | `fleet_http` `token_access::a_pools_token_sets_choose_last_and_a_read_token_reads_it_back` (`crates/gridops-api/tests/fleet_http/token_access.rs:715`) | Amended AC1: a `pools:manage` token's PUT sets the field, and a `pools:read` token's detail GET and list GET return it | Integration, in the file the brief names. |
| 6 | `gridops-core` `autoscaling::tests::choose_first_pools_own_jobs_first_and_choose_last_pools_only_the_overflow` (`autoscaling.rs:1949`) | AC3 (GitHub): tier order and overflow by room. `last`, `plain` and `first` are created in that order, and `first` owns the oldest jobs. With `first` at its max (busy = `max_count`), its jobs go to `plain`, then to `last`. | DB integration on the existing `ownership_fixture`. |
| 7 | `autoscaling::tests::the_choose_tier_outranks_scope_and_scope_breaks_ties_within_a_tier` (`autoscaling.rs:1988`) | Brief ("tier first, then the current tie-break"): a first-marked org pool outranks an unmarked repo pool. Within a tier, the repo pool goes first. | Same fixture. |
| 8 | `gridops-core` `autoscaling::gitlab_tests::choose_first_gitlab_pools_own_pending_jobs_first_and_choose_last_pools_only_the_overflow` (`autoscaling_gitlab_tests.rs:489`) | AC3 (GitLab): the same order and overflow for pending GitLab jobs. | Same DB tier, on the existing `gitlab_fixture`. |
| 9 | `gridops-api` `webhooks::tests::a_queued_job_raises_a_choose_first_pool_before_unmarked_and_choose_last_pools` (`webhooks.rs:1217`) | AC2, read as A finding 2 rules. Two checks: (a) three overlapping org pools; the first-marked pool, created last, is the one raised. (b) With the first-marked pool paused, the unmarked pool is raised, not the older last-marked one. | DB integration through `process_workflow_job`. |
| 10 | `gridops-reconciler` `tests::the_reconciler_takes_pools_in_choose_order_and_scales_up_the_first_with_room` (`main.rs:5182`) | AC4. Three checks: (a) `load_pools` order is `first, plain, plain-2, last`. (b) A `maybe_scale_up` pass raises only `first`. (c) With `first` at its max (2 busy of 2), the next pass raises `plain`, not `last`. | DB integration that calls the reconciler's own functions. |
| 11 | `tests::only_a_choose_last_pool_sheds_idle_runners_to_its_own_demand_while_one_is_busy` (`main.rs:5252`) | AC5 as A finding 3 rules it (setup and checks below). | DB integration on `maybe_scale_down`. |
| 12 | Web (vitest, jsdom) `tests/runner-pool-choose-order.test.ts`: 5 cases | AC7 (amended: both forms send the values, so the zod schemas keep them) and A finding 6. Cases below. | Rendered-route test with the `gitlab-pool-forms.test.ts` harness. Requests are read after the submit-time schema parse, so a schema that strips the fields fails. |
| 13 | Existing `gridops-core` `tests/fleet_schema.rs` upgrade tests, extended (3 tests: `additive_upgrade_…`, `gitlab_upgrade_from_0046_…`, `the_0048_rebuild_…`) | Brief "Storage": two `INTEGER NOT NULL DEFAULT 0` columns, existing rows 0, the CHECK clause, and no other table changed | Migration-safety tier that already exists for every migration. |

**Test 2 (create) checks:**

- both fields left out are `false`/`false`;
- two pools may share Choose first, and two may share Choose last;
- the values round-trip through the detail GET and the list GET;
- `runner_pool.created` metadata carries both fields;
- both on returns 400 `{"error": "A pool can't be both Choose first and Choose last."}`;
- the refused pool is not stored;
- a direct `UPDATE` turning both on is refused by the DB CHECK.

**Test 3 (PUT) checks:**

- a body without the fields keeps the stored choice, and its `runner_pool.updated` audit records the resolved (stored) values;
- stored first plus a body of `chooseLast: true` is a 400 with the message, judged on the merged values, and changes nothing;
- both sent is a 400;
- a switch from first to last is 200, with `rollingReplacement: false` and the same `configurationVersion`, and is audited;
- back to neither works.

**Test 11 (scale-down):**

- Setup: three pools, each with desired 4, min 0, 1 busy runner and 3 idle runners.
  - `last` is last-marked, with factor 2 and one queued job that only it can run.
  - `plain` is unmarked and `first` is first-marked.
- Within the idle delay, nothing changes.
- After the idle delay:
  - `last` drops to 3: 1 busy + 1 owned job × factor 2, which is `scale_up_target(min, busy, owned, factor, max)` (A 3(ii)/(c)).
  - `plain` and `first` stay at 4: today's busy-runner guard.
  - The one `runner_pool.autoscaled_down` audit names `last`, with `desiredCount` 3.

**Test 12 (web) cases:**

- New pool:
  - both switches show, off, in "Autoscaling", and the POST carries `chooseFirst: false, chooseLast: false`;
  - Choose first on gives `chooseFirst: true`;
  - both on sends no POST and shows "Could not create the pool" with the message.
- Settings:
  - the switches start from the pool (`chooseLast: true`), sit in "Autoscaling", and the PUT carries both after toggling;
  - both on sends no PUT and shows "Could not save" with the message.

**What is deliberately not tested:**

- No separate zod schema unit test: the form tests go through the submit-time schema parse.
- No test that a last-marked pool without a first-marked overlap keeps the busy-runner guard, as A finding 3 directs.
- No docs tests: `fleet-api.md`, `fleet-automation.md` and the tier prose in AC8 are S's to verify.
- No test for the TS types in `runner-pools.functions.ts`: `npm run typecheck` covers them.

**AC6 (defaults):** no existing ownership, scaling or scale-down test was changed in substance.

## RED confirmation

Every command ran in the run's own build environment (the `build-env.mjs` and `process-guard.mjs` prefix).

**1. Worktree as it stands (no feature code).** All runs below are from the worktree's own sources, after the clean rebuild described under "Build-dir note".

Web, `npx vitest run tests/runner-pool-choose-order.test.ts`: **5 failed / 5**. Each fails on the missing control. The full `npx vitest run` gives 5 failed and 759 passed across 74 files; only the new file fails.

```
FAIL ... New pool ... shows both switches, off, ... Error: No switch named "Choose first"
FAIL ... New pool ... sends Choose first when it is on      Error: No switch named "Choose first"
FAIL ... New pool ... refuses both on ...                   Error: No switch named "Choose first"
FAIL ... Pool settings ... starts the switches ...          Error: No switch named "Choose first"
FAIL ... Pool settings ... refuses both on ...              Error: No switch named "Choose last"
Tests  5 failed (5)
```

Rust, `cargo test -p <crate> --no-run`. The tests reference the interface F adds, so three test targets do not compile yet:

```
gridops-core (lib test):          E0560 struct `CreateRunnerPool` has no field named `choose_first` / `choose_last`;
                                  E0560 struct `UpdateRunnerPool` has no field named `choose_first` / `choose_last`;
                                  E0609 no field `choose_first` / `choose_last` on type `CreateRunnerPool`  (10 errors, models.rs)
gridops-api (test control_plane_contracts): E0560 struct `CreateRunnerPool` has no field named `choose_first` / `choose_last`
gridops-reconciler (bin test):    E0560 struct `Pool` has no field named `choose_first` / `choose_last`
```

The targets that do compile fail at runtime on the missing feature:

```
cargo test -p gridops-api --bin gridops-api choose
  webhooks::tests::a_queued_job_raises_a_choose_first_pool_before_unmarked_and_choose_last_pools ... FAILED
  Error: error returned from database: (code: 1) no such column: choose_last
cargo test -p gridops-api --test fleet_http -- pool_choice choose_last
  pool_choice::a_new_pool_stores_its_choice_returns_it_and_audits_it_but_never_both ... FAILED (pool_choice.rs:167)
    left: (Null, Null)   right: (Bool(false), Bool(false))
  pool_choice::an_edit_keeps_a_choice_it_leaves_out_and_refuses_both_after_merging ... FAILED  (pool_choice.rs:218)
    left: (Null, Null)   right: (Bool(true), Bool(false))
  pool_choice::the_openapi_spec_describes_both_choices_on_every_pool_operation ... FAILED      (pool_choice.rs:316)
    get /api/v1/runner-pools does not describe chooseFirst
  token_access::a_pools_token_sets_choose_last_and_a_read_token_reads_it_back ... FAILED       (token_access.rs:762)
    left: (Null, Null)   right: (Bool(false), Bool(true))
cargo test -p gridops-core --test fleet_schema
  additive_upgrade_... / gitlab_upgrade_from_0046_... FAILED (fleet_schema.rs:443) runner_pools: added columns
    left: [("run_untagged", "INTEGER")]   right: [("run_untagged", "INTEGER"), ("choose_first", "INTEGER"), ("choose_last", "INTEGER")]
  the_0048_rebuild_... FAILED  left: []   right: [("choose_first", "INTEGER"), ("choose_last", "INTEGER")]
```

**2. Interface only (scratch copy in `/tmp`, removed afterwards).**

A compile error is a valid RED only if the behaviour assertions behind it also fail. To show that, I added only the interface to a scratch copy:

- the two columns, with no CHECK;
- the struct fields and serde attributes;
- `pool_query!` reading the columns;
- no ordering, validation, scale-down rule or API output.

Every test written by then failed on its behaviour assertion:

```
webhooks.rs:1269       left: [("first", 0), ("last", 1), ("plain", 0)]   right: [("first", 1), ("last", 0), ("plain", 0)]
models.rs:993          left: Ok(())   right: Err("A pool can't be both Choose first and Choose last.")
autoscaling.rs:1967    (tiers)           left: []   right: [100, 101]
autoscaling.rs:2001    (tier vs scope)   left: []   right: [100, 101]
autoscaling_gitlab_tests.rs:508          left: 0    right: 2
main.rs:5212           left: ["last", "plain", "first", "plain-2"]   right: ["first", "plain", "plain-2", "last"]
main.rs:5313           left: [("first", 4), ("last", 4), ("plain", 4)]   right: [("first", 4), ("last", 3), ("plain", 4)]
                       (the within-delay assertion before it passed, as it should)
fleet_http pool_choice (both)            left: (Null, Null)  (GET carries no choice)
```

**3. Satisfiability and mutation checks (same scratch copy, thrown away).**

So that F is not handed an impossible contract, I added a throwaway minimal implementation to the scratch copy. It followed A's rulings:

- the tier `CASE` first in the four `ORDER BY`s;
- the last-marked branch in `maybe_scale_down`;
- the create check, and the merged PUT check;
- storage, detail GET and audit fields;
- the two UI switches and one zod refine.

Results:

- **With the throwaway implementation:** tests 1-3 and 6-12 (the pre-amendment suite) pass, and so do the 17 `fleet_schema` tests.
- **Full workspace run on that build** (`cargo test --workspace --no-fail-fast`): 1483 passed and 2 failed. Every existing scaling, ownership and scale-down test passed with my fixture edits (AC6). The 2 failures were write-lock timing budgets: `classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` (55 ms against a 50 ms budget) and `fleet_health_rollup_contract_tests::seven_days_of_50000_jobs_roll_up_with_no_long_write_transaction` (70 ms). Both pass when run alone, so they are load flakes, unrelated to #310.
- **No DB CHECK:** test 2 fails at "the CHECK constraint refuses both".
- **PUT checks the body only, not the merged values:** test 3 fails with `merged: ... left: 200 right: 400`.
- **zod refine removed:** both "refuses both on" web cases fail (`expected [...] to have a length of +0 but got 1`).
- **Not probed:** tests 4 and 5, and test 2's list-GET and test 3's resolved-audit checks, were added after the amendment. I did not repeat the scratch build for them, to avoid a second target-dir contamination (see below). They use only shapes the existing tests already rely on: list `items[].id` (`token_access.rs`), token PUT with `update_body` (the existing token test gets 200), and audit metadata read by `audited`.

**Quality checks on the test code:**

- `cargo fmt --check` is clean.
- `cargo clippy … -D warnings -A clippy::unused_async_trait_impl` is clean on every test target that compiles now (`fleet_http`, `fleet_schema`, the api bin tests), and was clean on the core, api and reconciler test targets in the scratch build. I fixed one `format_collect` and one `doc_markdown`.
- `eslint tests/runner-pool-choose-order.test.ts --max-warnings=0` is clean.
- `tsc --noEmit` reports nothing in `tests/`. Its other errors come from the generated `src/routeTree.gen.ts`, which is gitignored and not built in this worktree.

**Build-dir note (F, read this):** the build hook requires the run's own Cargo target dir, so the scratch copy built there. Cargo hashes workspace members relative to the workspace root, so the scratch copy's artifacts, which contained the throwaway implementation, then counted as fresh for the worktree. I caught this when `fleet_schema` passed in the worktree where it should fail.

The fix:

- I ran `cargo clean -p` on all seven workspace members (1018 files removed).
- I confirmed nothing under the target dir references the scratch path any more.
- I reran every RED in step 1 from the worktree's own sources, with the outputs shown above.

Your first build recompiles the workspace crates; dependencies stay cached. The scratch copy is deleted.

## Ready for F

RED is valid. Each test fails because the feature is absent: in the worktree, the interface, storage, migration, API fields, spec text or UI controls are missing. In the probe, with only the interface in place, every behaviour assertion failed. F may implement against these tests.

**Notes for F:**

- Keep the names in "Interface the tests pin". The reconciler `Pool` fields must be named `choose_first` and `choose_last`, because the test `pool()` literal sets them.
- The migration clauses must match the two lines above word for word.
- In `maybe_scale_down`, the last-marked branch's demand uses `queue_scale_factor`, as A 3(c) rules. Test 11 expects 3, not 2.
- The list GET (the separate hand-written SELECT and its `json!`) must carry both fields, as must the detail GET.
- The message is word for word: `A pool can't be both Choose first and Choose last.`
- `docs/handoffs/0310-pool-priority/brief.md` (amended) is untracked in the worktree and not staged by me.
