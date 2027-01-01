# Evidence: #505

- **Fact:** the window's rows start at the same hour that the job timing answer gives as `from`.
  **Source:** `crates/gridops-core/src/fleet_health/hour.rs:600`
  **Verbatim excerpt:**
  > let first = ceil_hour(now - window.millis());

- **Fact:** a job with no machine or no pool gets the unmanaged key for both, so leaving out the unmanaged pool leaves out every such job.
  **Source:** `crates/gridops-core/src/fleet_health/hour.rs:268-271`
  **Verbatim excerpt:**
  > let (host, pool, cpu_millis) = match (fact.host_id.as_ref(), fact.pool_id.as_ref()) {
  >     (Some(host), Some(pool)) => (host.clone(), pool.clone(), fact.cpu_millis),
  >     _ => (UNMANAGED.to_owned(), UNMANAGED.to_owned(), None),
  > };

- **Fact:** each counted job adds one to `job_count`, one to a wait bucket and one to a duration bucket, so `jobs` equals the sum of each histogram.
  **Source:** `crates/gridops-core/src/fleet_health/hour.rs:275-281`
  **Verbatim excerpt:**
  > totals.job_count += 1;
  > totals.completed_count += i64::from(fact.success);
  > totals.infra_failure_count += i64::from(fact.infra_failure);
  > totals.duration_ms_sum += duration;
  > totals.cpu_milli_seconds += duration * cpu_millis.unwrap_or(0);
  > totals.wait[histogram_bucket(started - fact.created_at)] += 1;
  > totals.duration[histogram_bucket(duration)] += 1;

- **Fact:** health's `generated_at` is the time the computation was given, so taking `computed_at` from that time does not change health's cache.
  **Source:** `crates/gridops-core/src/fleet_health/mod.rs:530`
  **Verbatim excerpt:**
  > generated_at,

- **Fact:** a token with a scope the build does not know does not authenticate at all, so after a downgrade a token that holds `timing:read` stops working for all its scopes.
  **Source:** `crates/gridops-core/src/api_tokens.rs:636-637`
  **Verbatim excerpt:**
  > .map(|scope| ApiTokenScope::parse(scope).ok_or(ApiTokenError::AuthenticationFailed))
  > .collect::<Result<Vec<_>, _>>()?;

- **Fact:** a method the route does not have is answered 400 `invalid_request` by the fleet envelope.
  **Source:** `crates/gridops-api/src/fleet/boundary.rs:63-65`
  **Verbatim excerpt:**
  > if response.status() == StatusCode::METHOD_NOT_ALLOWED {
  >     response = context.error(ErrorCode::InvalidRequest).into_response();
  > }
