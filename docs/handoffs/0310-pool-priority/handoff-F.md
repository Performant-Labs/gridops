# Handoff-F: Phase 6 - Choose-first and choose-last pools

**Date:** 2026-12-10
**Branch:** feat/310-pool-priority (base ecf13b8)
**Issue:** #310

## What was done

- `migrations/0054_runner_pool_choose_order.sql` (new): adds `runner_pools.choose_first` and `runner_pools.choose_last` (`INTEGER NOT NULL DEFAULT 0`) with `ALTER TABLE … ADD COLUMN`. The second column carries `CHECK (NOT (choose_first AND choose_last))`. The clauses are word for word what `fleet_schema.rs` pins, and the table is not rebuilt.
- `crates/gridops-core/src/models.rs`:
  - `CreateRunnerPool` gains `#[serde(default)] choose_first/choose_last: bool`.
  - `UpdateRunnerPool` gains `Option<bool>` for both.
  - New `pub fn validate_pool_choice(first, last)` holds the one message, `A pool can't be both Choose first and Choose last.`
  - `CreateRunnerPool::validate` calls the helper first.
- `crates/gridops-core/src/lib.rs`: re-exports `validate_pool_choice`.
- `crates/gridops-core/src/autoscaling.rs`:
  - New `#[macro_export] pool_choice_tier!($alias)`, which expands to `CASE WHEN a.choose_first THEN 0 WHEN a.choose_last THEN 2 ELSE 1 END`.
  - It is `concat!`ed as the first pool key in `github_job_candidates` and `gitlab_job_candidates`, after the job keys and before the scope key.
- `crates/gridops-api/src/webhooks.rs`: `scale_for_queued_job`'s candidate `ORDER BY` is now `tier, scope, created_at, id`. The loop's control flow is unchanged (A finding 2).
- `crates/gridops-reconciler/src/main.rs`:
  - `Pool` and `pool_query!` read `choose_first` and `choose_last`.
  - `load_pools` orders by `tier, p.created_at, p.id`.
  - `maybe_scale_down` has a Choose-last rule (A finding 3, described below).
- `crates/gridops-api/src/resources.rs`:
  - `PoolAccess` and the `pool_access` SELECT carry both fields, and so does the detail JSON.
  - The list SELECT and its `json!` carry both fields.
  - Create: the INSERT writes both, and the `runner_pool.created` audit records them.
  - Update: each field resolves to the body's value, else the stored one. `validate_pool_choice` runs on the merged pair (400, no change). The UPDATE writes the resolved values and the `runner_pool.updated` audit records them. The flags are not part of `runtime_changed`.
- `docs/openapi/gridops-v1.json`: the descriptions of list GET, POST, detail GET and PUT cover both fields: the `false` default, the both-true 400 with the message, the rule that a PUT keeps what it leaves out, no roll, and the audits.
- `docs/fleet-api.md`:
  - A paragraph in "Runner pools with a token" on `pools:manage` / `pools:read`.
  - A new "## Choose-first and choose-last pools" section after "Exclusive pools". It covers the fields, the three tiers and their tie-breaks, the sites that use them, that GitHub picks among online runners so Choose-last pools drain first, the Choose-last scale-down rule, the idle-clock note, and why admission is not pool choice.
- `docs/fleet-automation.md`: in "Manage runner pools", how to set the fields with a token, with a GET, `jq`, PUT example.
- `src/features/runner-pools/schemas.ts`:
  - Create schema: `chooseFirst`/`chooseLast` as `z.boolean().default(false)`.
  - Update schema: `.optional()`.
  - One `validateChoice` refinement with the server's message, called from both `superRefine`s.
  - Exported `poolChoicePayload(form, stored)`, which builds what the forms send (see Design decisions).
- `src/routes/_app/runner-pools.new.tsx`, `src/routes/_app/runner-pools.$poolId.settings.tsx`: two `Switch`es, "Choose first" and "Choose last", in the "Autoscaling" `SettingsSection`. Each form spreads `poolChoicePayload` into its submit data. Errors show in the forms' existing Callouts.
- `src/features/runner-pools/runner-pools.functions.ts`: `RunnerPoolDetail` gains optional `chooseFirst` / `chooseLast`.

## Design decisions

- **One tier macro, alias-taking and exported** (A finding 1). It follows the `fleet_machine_now!` precedent. The tier comes first among the pool keys at all four sites, so with every pool unmarked it is a constant and each site keeps today's order (AC6). There is no Rust re-sort.
- **`maybe_scale_down` for a Choose-last pool** (A finding 3 (ii)-(iv)):
  - Only a non-Choose-last pool runs the "a runner is busy" and "something is queued" early returns. A Choose-last pool skips them.
  - The autoscaling/paused/`desired <= min` and Bitbucket guards and the `idle_period_elapsed` check stay for every pool.
  - The target is `scale_up_target(min_count, busy, assigned_queued_jobs, queue_scale_factor, max_count)` for a Choose-last pool and `min_count` otherwise. Nothing is written unless the target is below `desired_count`.
  - The audit records the target. For an unmarked pool that is `min_count`, as before.
  - The ownership query runs after the idle check on the Choose-last path, so a busy Choose-last pool within its delay costs nothing extra.
- **Merged both-true check placement:** it sits next to the `run_untagged` merge, as the brief says. That is after `assert_pool_admin`, so a non-admin gets 403 before this 400. The body-only rules still run before the admin check, as today.
- **The reconciler's `Pool.choose_first` is never read in Rust:** `load_pools` orders by the column in SQL. T's `pool()` literal pins the field, so it stays, with `#[allow(dead_code, reason = …)]`. The codebase already does this (`health_live.rs:59`, `overview_queue.rs:360`).
- **The forms send the pair only when the operator set or changed it** (`poolChoicePayload`):
  - Once either switch differs from the stored value (off for a new pool), both are sent, so the client check refuses both on.
  - Otherwise neither is sent. A new pool then gets the schema's `false` defaults, so the POST still carries both. An edit keeps the stored values, as the API does.
  - Alternatives considered: always sending both, as A finding 6 says ("The form always sends both"). That breaks 6 existing frozen #145 payload tests in `tests/pool-target-payloads.test.ts`. Their header says the constants are "never … edited to match" the implementation, and they compare the `data` object with `toEqual`, which fails on any new defined key (evidence.md).
  - The chosen rule keeps those tests and T's 5 new web tests green. Its behaviour is the same as always sending, except that an untouched pair is left to the server's default or stored value. Recorded under Deviations.

## Reuse / extend-vs-new

Everything extends existing objects, per the brief and A's Patterns referenced. There is no survey.md, so the brief's Known sites act as the Reuse map.

- `runner_pools` gets two columns.
- `CreateRunnerPool`/`UpdateRunnerPool` gain fields the way `run_untagged` did. The PUT merge sits next to the `run_untagged` merge.
- `PoolAccess`, the detail and list JSON, and the create and update audits are extended.
- The three existing candidate queries and `load_pools` get a first sort key.
- `maybe_scale_down` gets one branch.
- The existing form sections and `Switch` primitive are reused, and the zod `superRefine`s take one more shared refinement.

New objects:

- The `pool_choice_tier!` macro: A finding 1 ruled it, to keep the SQL in one place.
- `validate_pool_choice`: A finding 5 ruled one message helper in `models.rs`.
- `poolChoicePayload`: a small form helper beside the schema refinements. Without it each form would inline the same rule.

No parallel path was added.

## Architecture notes for A

- **Layers touched:** migration; core (models, autoscaling ownership SQL); api (resources handlers, webhook scaler); reconciler (pool load and scale-down); web (schemas, two routes, types); docs.
- **New cross-crate items:** `gridops_core::pool_choice_tier!` (`#[macro_export]`) and `gridops_core::validate_pool_choice`. Both are used from api and reconciler, in the existing core → api/reconciler direction.
- **Contract changes:** `chooseFirst`/`chooseLast` on POST (optional, default false), PUT (optional, kept when left out), detail GET, list GET items, and the `runner_pool.created`/`runner_pool.updated` audit metadata. A new 400 message.
- **Schema:** two columns with a cross-column CHECK. The table count is unchanged.
- **No new dependencies.** Fleet admission (`fleet/admission.rs`) and the other grep hits are left unchanged (A finding 7).

## Deviations from spec / wireframe

- **A finding 6, "The form always sends both":** the forms send the pair whenever the operator set or changed either switch, and leave it out otherwise (Design decisions). AC7 holds: the POST always carries both, because the zod defaults fill them in. A changed choice is always sent with both values. Both on is refused client-side.
- **Design "Unchanged pools":** A finding 3 makes a Choose-last pool shed its idle surplus whether or not a Choose-first pool overlaps it. This is the departure A recorded. The docs state it.
- No wireframe (N/A).

## Tier 1 self-check (incl. tests now GREEN)

All of the following ran under the run's build-env and process-guard prefix.

```
cargo fmt --all --check                                                    -> exit 0
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
                                                                           -> exit 0 (cargo 1.98.1, clippy 0.1.98)
```

T's authored Rust tests are GREEN:

```
models::tests::a_pool_cannot_be_both_choose_first_and_choose_last ... ok
autoscaling::tests::choose_first_pools_own_jobs_first_and_choose_last_pools_only_the_overflow ... ok
autoscaling::tests::the_choose_tier_outranks_scope_and_scope_breaks_ties_within_a_tier ... ok
autoscaling::gitlab_tests::choose_first_gitlab_pools_own_pending_jobs_first_and_choose_last_pools_only_the_overflow ... ok
webhooks::tests::a_queued_job_raises_a_choose_first_pool_before_unmarked_and_choose_last_pools ... ok
pool_choice::a_new_pool_stores_its_choice_returns_it_and_audits_it_but_never_both ... ok
pool_choice::an_edit_keeps_a_choice_it_leaves_out_and_refuses_both_after_merging ... ok
pool_choice::the_openapi_spec_describes_both_choices_on_every_pool_operation ... ok
token_access::a_pools_token_sets_choose_last_and_a_read_token_reads_it_back ... ok
tests::the_reconciler_takes_pools_in_choose_order_and_scales_up_the_first_with_room ... ok
tests::only_a_choose_last_pool_sheds_idle_runners_to_its_own_demand_while_one_is_busy ... ok
fleet_schema: test result: ok. 17 passed; 0 failed
```

`cargo test --workspace --locked --no-fail-fast`: every target passed except one test in the core lib, which reported 440 passed and 1 failed.

- The failure was `fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`: "held the write lock 57 ms … (over 50 ms)". This is the timing flake T also saw under load.
- Rerun alone: `test result: ok. 1 passed`.
- For reference, the other large targets: api bin 195 passed, fleet_http 160 passed, reconciler 174 passed.

Web:

```
npx vitest run tests/runner-pool-choose-order.test.ts  -> Tests 5 passed (5)
npm test                                               -> Test Files 74 passed (74); Tests 764 passed (764)
npm run lint                                           -> eslint … --max-warnings=0, clean
npm run validate:openapi                               -> "Your API description is valid." 71 warnings (base commit: also 71)
tsc --noEmit                                           -> 0 errors, in a /tmp copy with src/routeTree.gen.ts generated by
                                                          @tanstack/router-generator (the worktree has no generated route tree,
                                                          so in-place tsc shows only the 81 route-typing errors T also saw)
```

## Evidence appendix

`docs/handoffs/0310-pool-priority/evidence.md`. It covers:

- the ownership room rule, the stable merge and `assigned_queued_jobs`;
- `scale_up_target`, and how scale-up counts busy runners;
- that the surplus loop removes only non-busy runners;
- `idle_period_elapsed`, and the pass order;
- the `toEqual` note in the #145 payload tests.

## Tests that look wrong (for T)

None of T's tests needed a change. One note: A finding 6's "the form always sends both" would conflict with the frozen #145 payload constants in `tests/pool-target-payloads.test.ts`. The forms here avoid the conflict (see Deviations), so those constants stay as they are.

## Known issues

None against the acceptance criteria.

- AC8's prose (fleet-api.md, fleet-automation.md, the tiers, and that GitHub picks among online runners) has no automated test. S should read it.
- The list item TS type (`RunnerPool` in `src/features/operations/operations.functions.ts`) was not extended. The brief names only `runner-pools.functions.ts`, and nothing in the UI reads the fields from the list.

## Files changed

- `migrations/0054_runner_pool_choose_order.sql` (new)
- `crates/gridops-core/src/models.rs`
- `crates/gridops-core/src/lib.rs`
- `crates/gridops-core/src/autoscaling.rs`
- `crates/gridops-api/src/webhooks.rs`
- `crates/gridops-api/src/resources.rs`
- `crates/gridops-reconciler/src/main.rs`
- `docs/openapi/gridops-v1.json`
- `docs/fleet-api.md`
- `docs/fleet-automation.md`
- `src/features/runner-pools/schemas.ts`
- `src/features/runner-pools/runner-pools.functions.ts`
- `src/routes/_app/runner-pools.new.tsx`
- `src/routes/_app/runner-pools.$poolId.settings.tsx`

Scope note: this is more than ~6 files. It is one story, though: the brief names every site, A's PASS covers the whole plan, and T's RED pins the whole surface. Each file changes by a few lines, so I did not split it.
