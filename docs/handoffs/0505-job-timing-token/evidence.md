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

## Added by T (facts the tests rely on)

- **Fact:** a caller whose user is not an administrator now is refused `forbidden`, so a token whose owner lost the role gets 403 (and a member session too).
  **Source:** `crates/gridops-api/src/fleet/profiles.rs:453-462`
  **Verbatim excerpt:**
  > let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id=?")
  >     .bind(user_id)
  >     .fetch_optional(&state.database)
  >     .await
  >     .map_err(|_| context.error(ErrorCode::DependencyUnavailable))?;
  > if role.as_deref() == Some("admin") {
  >     Ok(())
  > } else {
  >     Err(context.error(ErrorCode::Forbidden))
  > }

- **Fact:** a token's scopes are stored and returned in declaration order, so a scope declared last sorts last.
  **Source:** `crates/gridops-core/src/api_tokens.rs:249-252`
  **Verbatim excerpt:**
  > let mut sorted = scopes.to_vec();
  > sorted.sort_unstable();
  > sorted.dedup();
  > Ok(sorted)

- **Fact:** an absent `window` is 24 h, and any other text than the three, the empty one included, is `bad_window` (the function body did not change).
  **Source:** `crates/gridops-api/src/fleet/health.rs:428-433`
  **Verbatim excerpt:**
  > match window {
  >     None => Ok(HealthWindow::Day),
  >     Some(window) => {
  >         HealthWindow::from_str(window).map_err(|UnknownValue(_)| bad_window(context))
  >     }
  > }

- **Fact:** health's fleet categories fold every row of the window, the unmanaged ones included, which is why the comparison of the two routes subtracts the fixture's unmanaged jobs.
  **Source:** `crates/gridops-core/src/fleet_health/window.rs:244`
  **Verbatim excerpt:**
  > categories: usage::categories(rows.iter().copied()),

- **Fact:** the enrollment status handler demands `fleet:read`, while the route table says `fleet:enroll`: the one named exception in the walk test. It is older than #505.
  **Source:** `crates/gridops-api/src/fleet/enrollment.rs:257`
  **Verbatim excerpt:**
  > user: FleetUser<Read>,
