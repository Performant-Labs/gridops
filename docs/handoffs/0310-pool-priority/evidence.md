# Evidence: #310 Choose-first and choose-last pools

Source facts in unchanged code that the change or the tests rely on. Line numbers are in the worktree after F's change.

- **Fact:** Queue ownership gives a job to the first pool in candidate order that still has room, and falls back to the first candidate when none has room. The tier key added to the candidate `ORDER BY` therefore decides which pool owns a job, and overflow passes down the tiers by room.
  **Source:** `crates/gridops-core/src/autoscaling.rs:907-913`
  **Verbatim excerpt:**
  > ```
  >     jobs.into_iter()
  >         .filter_map(|(job, pools)| {
  >             let with_room = pools
  >                 .iter()
  >                 .find(|pool| room.get(*pool).is_some_and(|room| *room > 0));
  >             let over_capacity = with_room.is_none();
  >             let owner = with_room.or_else(|| pools.first())?.clone();
  > ```

- **Fact:** When GitHub and GitLab candidates are merged, the re-sort is stable and keys only on the job, so each job's pool order from SQL, tier included, survives the merge.
  **Source:** `crates/gridops-core/src/autoscaling.rs:696-701`
  **Verbatim excerpt:**
  > ```
  >         // Stable, so each job's pools keep their order and stay together.
  >         candidates.sort_by(|left, right| {
  >             left.queued_at
  >                 .cmp(&right.queued_at)
  >                 .then_with(|| left.job.cmp(&right.job))
  >         });
  > ```

- **Fact:** `assigned_queued_jobs`, which the Choose-last scale-down reads as the pool's owned queue, counts the jobs `queued_job_owners` assigns to the pool (GitHub and GitLab).
  **Source:** `crates/gridops-core/src/autoscaling.rs:249-259`
  **Verbatim excerpt:**
  > ```
  > pub async fn assigned_queued_jobs(
  >     database: &SqlitePool,
  >     pool_id: &str,
  > ) -> Result<i64, sqlx::Error> {
  >     let owned = queued_job_owners(database)
  >         .await?
  >         .into_iter()
  >         .filter(|owner| owner.pool_id == pool_id)
  >         .count();
  >     Ok(i64::try_from(owned).unwrap_or(i64::MAX))
  > }
  > ```

- **Fact:** `scale_up_target(min, busy, queued, factor, max)` is `min(max, max(min, busy + queued*factor))`, so the Choose-last demand is never below `min_count` and never above `max_count`, and with nothing busy or queued it equals `min_count` (today's scale-down target).
  **Source:** `crates/gridops-core/src/autoscaling.rs:243-245`
  **Verbatim excerpt:**
  > ```
  > pub fn scale_up_target(desired: i64, busy: i64, queued: i64, factor: i64, maximum: i64) -> i64 {
  >     maximum.min(desired.max(busy.saturating_add(queued.saturating_mul(factor))))
  > }
  > ```

- **Fact:** The Choose-last branch counts busy runners exactly as `maybe_scale_up` does (`busy && active_status`).
  **Source:** `crates/gridops-reconciler/src/main.rs:1343-1349`
  **Verbatim excerpt:**
  > ```
  >     let busy = i64::try_from(
  >         runners
  >             .iter()
  >             .filter(|runner| runner.busy && active_status(&runner.status))
  >             .count(),
  >     )
  >     .unwrap_or(i64::MAX);
  > ```

- **Fact:** When the desired count drops below the active runners, `reconcile_pool` removes only non-busy (and non-Bitbucket) runners, so a Choose-last pool scaled down while one runner is busy never stops that runner.
  **Source:** `crates/gridops-reconciler/src/main.rs:1181-1188`
  **Verbatim excerpt:**
  > ```
  >     } else if active.len() > desired as usize {
  >         let excess = active.len() - desired as usize;
  >         for runner in active
  >             .into_iter()
  >             .filter(|runner| {
  >                 runner.ci_platform != "bitbucket" && !runner.busy && !view.out_of_sight(runner)
  >             })
  >             .take(excess)
  > ```

- **Fact:** The idle delay is measured from the latest runner activity the caller passes (the pool's newest `runners.updated_at` in `maybe_scale_down`), which is what the docs' "first quiet period" note describes.
  **Source:** `crates/gridops-reconciler/src/main.rs:4193-4195`
  **Verbatim excerpt:**
  > ```
  > fn idle_period_elapsed(now: i64, idle_timeout_minutes: i64, last_activity: i64) -> bool {
  >     now.saturating_sub(last_activity) >= idle_timeout_minutes.saturating_mul(60_000)
  > }
  > ```

- **Fact:** A pass runs scale-up and then scale-down for each pool in the order `load_pools` returns, so the tier order in `load_pools` is the order of the reconciler's scale-up passes.
  **Source:** `crates/gridops-reconciler/src/main.rs:1068-1072`
  **Verbatim excerpt:**
  > ```
  >     let current = runners(app, &pool.id).await?;
  >     if !provisioning_blocked {
  >         maybe_scale_up(app, pool, &current).await?;
  >     }
  >     maybe_scale_down(app, pool, &current).await?;
  > ```

- **Fact:** The existing #145 payload tests compare the form's `data` object with frozen constants using `toEqual`, which ignores keys whose value is `undefined` but fails on any added key with a defined value. This is why the forms leave the Choose pair out unless the operator set or changed it.
  **Source:** `tests/pool-target-payloads.test.ts:343-345`
  **Verbatim excerpt:**
  > ```
  > // toEqual, not toStrictEqual, on purpose: api() sends JSON.stringify(data), which drops a key whose
  > // value is undefined, so { repositoryIds: undefined } and {} send the same request. toStrictEqual
  > // would treat them as different. Any key added or dropped with a defined value still fails.
  > ```
