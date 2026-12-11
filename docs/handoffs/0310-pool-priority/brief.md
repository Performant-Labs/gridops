# [#310](https://github.com/Performant-Labs/gridops/issues/310) Choose-first and choose-last pools

- Title (Conventional Commit): feat: choose-first and choose-last runner pools, with the overflow pool drained first
- Closes (PR body): #310
- Rigor: in-session

The issue body follows, verbatim; it is the spec.

## Problem

Two organization pools serve the same labels: `linux` (created 2026-11-02) and `linux-host-i` (created 2026-11-21). Both carry `self-hosted-linux` and `self-hosted-linux-fast`. Every place that chooses among compatible pools orders them by `created_at`, so `linux` always wins. `linux-host-i` only gets work once `linux` is at its max.

The operator needs `linux-host-i` to take this work first and `linux` to take only the overflow, so the `linux` pool's machines stay free for other work. Nothing in GridOps lets an operator say which of two overlapping pools comes first.

## Design

Keep it simple: two checkboxes per pool.

### Setting

- **Two booleans per runner pool:** "Choose first" (`chooseFirst`) and "Choose last" (`chooseLast`). Both default to false; a pool with both off behaves exactly as today.
- **Mutually exclusive, any number of pools per checkbox.** Several pools may share either one.
- **Storage:** a new migration adds `runner_pools.choose_first` and `runner_pools.choose_last` (`INTEGER NOT NULL DEFAULT 0`) with `CHECK (NOT (choose_first AND choose_last))` if SQLite allows adding it without a table rebuild. No data migration: every existing pool is unmarked, so a fleet nobody touched keeps today's order.

### API surface (every path, not only the scaler)

1. **Update keeps what it isn't told:** `UpdateRunnerPool` (gridops-core `models.rs`) takes `chooseFirst` / `chooseLast` as `Option<bool>`, like `runUntagged` and `priorityWaitMinutes`. A PUT that leaves them out keeps the stored values. Pre-#310 scripts, the `docs/fleet-automation.md` curl and the web form must never silently clear them.
2. **Both-true is checked on the merged value:** in `update_runner_pool`, after `pool_access` and next to the `run_untagged` merge, resolve each field (body, else stored) and refuse both-true with a 400 ("A pool can't be both Choose first and Choose last.") and no change. Example: a pool with `chooseFirst=true` that is PUT `{chooseLast:true}` without `chooseFirst` gets a 400, never a 500 from the DB CHECK and never bad state.
3. **Create:** `CreateRunnerPool` takes `bool` with `#[serde(default)]`. The both-true check lives in `CreateRunnerPool::validate`. Both fields go into the INSERT and the `runner_pool.created` audit.
4. **GET a single pool:** the `PoolAccess` struct, the `pool_access` SELECT and the detail JSON carry both fields.
5. **GET the list:** the separate hand-written list SELECT and its `json!` carry both fields.
6. **Update writes and audits:** the UPDATE SQL writes the resolved values, and the `runner_pool.updated` audit records them. A change to only these fields does not set `runtime_changed`, so it does not roll runners.
7. **OpenAPI:** `docs/openapi/gridops-v1.json` describes both fields on list GET, detail GET, POST and PUT. It covers the default (false), the 400 for both-true, and that PUT without them keeps the stored values. `npm run validate:openapi` passes.
8. **Docs:** `docs/fleet-api.md` ("Runner pools with a token") and `docs/fleet-automation.md` (the pool PUT section) document both fields and how to set them with a `pools:manage` token.
9. **Web:**
   - In `src/features/runner-pools/schemas.ts`, add both fields to the update and create schemas. zod strips unknown keys, so without this the form drops them.
   - Add them to the types in `runner-pools.functions.ts` and to `tests/a11y/api-fixtures.json`.
   - The create/edit form shows two checkboxes in its Autoscaling section and refuses both on with the same message.

### Order at every site that picks among compatible pools

There are three tiers: first-marked pools, then unmarked pools, then last-marked pools. Within a tier, the current tie-break stays as each site has it today: repository scope before organization scope where the site already does that, then `created_at`, then `id`.

Grep the whole workspace for every place that orders or picks among candidate pools: `ORDER BY ... created_at` on `runner_pools`, `sort_by` on pools, and "first compatible pool" loops. Put the tier first in each. Known sites:
1. `crates/gridops-api/src/webhooks.rs` `scale_for_queued_job` (around line 881): the webhook scaler.
2. `crates/gridops-core/src/autoscaling.rs` `github_job_candidates`, and its GitLab twin. This is queued-job ownership (`queued_job_owners` / `assigned_queued_jobs`): which pool a queued job counts against. It drives scale-up and blocks scale-down.
3. `crates/gridops-reconciler/src/main.rs` `load_pools` (`ORDER BY p.created_at`, around line 909): the order of the reconciler's scale-up passes.

Also check `crates/gridops-api/src/fleet/health_live.rs` (`queued_by_pool.sort_by`), the fleet admission paths and any other site the grep finds. The PR lists which sites were changed and which were judged not to be pool choice.

### Scale-down and idle drain run the other way

GitHub, not GridOps, decides which online runner takes a job: any idle runner with matching labels may take it. Ordering scale-up and ownership is therefore not enough while a last-marked pool keeps idle runners online.

- **Scale-down order:** reversed. Last-marked pools shed idle runners first, then unmarked, then first-marked.
- **Caveat:** a last-marked pool keeps no idle runners beyond its own demand (`max(min_count, busy + owned queued)`) while some overlapping first-marked pool still has room. It scales down to that after its existing idle timeout, even while some of its own runners are busy.
- **Unchanged pools:** a pool that is not last-marked, or has no overlapping first-marked pool, behaves exactly as today, including the rule that a pool with a busy runner is not scaled down.
- **"Overlapping":** both pools serve the job's repository and can run its labels. Use the compatibility the ownership query already uses; don't write a second label matcher.

If the architecture review finds a simpler correct way to keep a last-marked pool from holding idle runners that GitHub would hand a first-marked pool's work to, take it and record why.

## Acceptance criteria

1. **Validation and API surface (tests):**
   - Create and PUT reject both-true with the message above.
   - A PUT that only sets `chooseLast` on a pool already `chooseFirst` (the merged both-true case) returns 400 and changes nothing.
   - A PUT without either field keeps the stored values.
   - Several pools may share Choose first, and several may share Choose last.
   - Both fields round-trip through the list GET and the detail GET.
   - A `pools:manage` token's PUT and a `pools:read` token's GET carry them (`fleet_http/token_access.rs`).
   - Changes are audited with the resolved values.
   - A change to only these fields does not roll runners (no `rollingReplacement`, version unchanged).
2. **Webhook scaler, three tiers:** with three overlapping organization pools, the first-marked pool created last wins. An unmarked pool is scaled only when every first-marked pool is at its max, and a last-marked pool only when the unmarked ones are too. (test; fails without the change)
3. **Queued-job ownership:** the same order and overflow for GitHub jobs and for GitLab jobs. (tests; fail without the change)
4. **Reconciler scale-up:** honours the same order. (test)
5. **Scale-down:** last-marked pools shed idle runners first. A last-marked pool holding idle runners while a first-marked pool has room scales down to its own demand after its idle timeout, even with one of its runners busy. An unmarked pool with no first-marked overlap keeps today's behaviour. (tests)
6. **Default:** with every pool unmarked, every existing scaling, ownership and scale-down test passes unchanged.
7. **UI:** the pool form shows both checkboxes, sends them on create and on update (the zod schemas keep them), and refuses both on (web tests).
8. **Docs:** the OpenAPI descriptions (item 7 of the API surface), `docs/fleet-api.md` and `docs/fleet-automation.md` cover both fields. The runner-pool docs describe the two checkboxes and the tiers, and say that GitHub picks among online runners, so last-marked pools drain first.
9. **Checks:** `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`, the workspace tests, `npm run lint`, `npm test` and `npm run validate:openapi` pass.

## Out of scope

- Numeric priorities.
- Per-host caps or placement weights.
- How a pool places runners on machines.

## Notes for the implementor

- Migrations are in `migrations/` (latest 0053); add the next number.
- `UpdateRunnerPool` is in `crates/gridops-core/src/models.rs`; the server adds the pool-name label itself on PUT.
- `maybe_scale_down` is in `crates/gridops-reconciler/src/main.rs` (around line 1569): today it scales a pool to `min_count` only when no runner is busy, nothing is queued for it, and the idle timeout has elapsed.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on. CI runs clippy 1.98.1 with `-A clippy::unused_async_trait_impl`.

- Spec amended 2026-12-10 ~9:30 AM MST (after T-red): the API surface section and AC1/7/8/9 now name every path (merged both-true check on PUT, Option<bool> on update, list and detail GET, token_access, OpenAPI, fleet-api.md, fleet-automation.md, zod schemas, api-fixtures.json). F, T and S: build, test and audit against this version; issue #310 carries the same text.
