# Evidence: #397 lift a machine's start gate early

Source facts in unchanged code that the change and T's tests rely on.

## F (Phase 5)

- **Fact:** `audit_and_event` writes its `action` both as the audit entry's action and as the fleet event's `kind`, in one transaction. So the lift's stored kind `fleet.host.start_gate_lifted` is what `start_gate` reads back.
  **Source:** `crates/gridops-core/src/fleet/registry/mod.rs:2316-2326`
  **Verbatim excerpt:**
  > ```
  >     sqlx::query(
  >         "INSERT INTO fleet_events (id,host_id,actor_user_id,kind,detail_json,created_at)
  >          VALUES (?,?,?,?,?,?)",
  >     )
  >     .bind(Uuid::new_v4().to_string())
  >     .bind(host_id.map(|value| value.to_string()))
  >     .bind(actor_user_id)
  >     .bind(action)
  >     .bind(metadata)
  >     .bind(now)
  > ```

- **Fact:** A token-authenticated action is labelled `<login> (token: <name>)` in the audit entry (the release pre-flight test checks `token: release`).
  **Source:** `crates/gridops-core/src/fleet/registry/mod.rs:2290-2296`
  **Verbatim excerpt:**
  > ```
  >                 .bind(user_id)
  >                 .fetch_optional(&mut **tx)
  >                 .await?;
  >             format!(
  >                 "{} (token: {token_name})",
  >                 login.as_deref().unwrap_or(user_id)
  >             )
  > ```

- **Fact:** `ensure_system_admin` refuses any user whose role is not `admin` with `RegistryError::Forbidden` (403). The lift calls it before it looks the machine up, so a member with only a read grant gets 403 and nothing is recorded.
  **Source:** `crates/gridops-core/src/fleet/registry/mod.rs:2096-2108`
  **Verbatim excerpt:**
  > ```
  > async fn ensure_system_admin(
  >     tx: &mut Transaction<'_, Sqlite>,
  >     user_id: &str,
  > ) -> Result<(), RegistryError> {
  >     let role = sqlx::query_scalar::<_, String>("SELECT role FROM users WHERE id=?")
  >         .bind(user_id)
  >         .fetch_optional(&mut **tx)
  >         .await?;
  >     if role.as_deref() == Some("admin") {
  >         Ok(())
  >     } else {
  >         Err(RegistryError::Forbidden)
  >     }
  > ```

- **Fact:** The host read takes its `startGate` from `start_health::start_gate`, so the lift's response `item` and every later host read see the lift without any change there.
  **Source:** `crates/gridops-core/src/fleet/registry/queries.rs:1963-1971`
  **Verbatim excerpt:**
  > ```
  > async fn start_gate_read(
  >     tx: &mut Transaction<'_, Sqlite>,
  >     host_id: HostId,
  >     now: i64,
  > ) -> Result<Option<StartGateReadV1>, QueryError> {
  >     let Some(gate) = crate::fleet::start_health::start_gate(tx, &host_id.to_string(), now).await?
  >     else {
  >         return Ok(None);
  >     };
  > ```

- **Fact:** The host live reads (the source of fleet health's `start-gate:<host>` concern) use the same `start_gate_read`.
  **Source:** `crates/gridops-core/src/fleet/registry/queries.rs:2551`
  **Verbatim excerpt:**
  > ```
  >             start_gate: start_gate_read(&mut tx, host_id, now).await?,
  > ```

- **Fact:** The Overview alert reads the gate through `start_health::start_gate`.
  **Source:** `crates/gridops-api/src/resources.rs:6076`
  **Verbatim excerpt:**
  > ```
  >             if let Some(gate) = start_health::start_gate(&mut tx, &id, now).await? {
  > ```

- **Fact:** Admission reads the gate through `start_health::start_gate`.
  **Source:** `crates/gridops-core/src/fleet/admission.rs:874`
  **Verbatim excerpt:**
  > ```
  >             let gated = super::start_health::start_gate(tx, &host_id, now)
  > ```

- **Fact:** Fleet health caches its answer for 30 s, so the health warning goes when health is next computed (option (a)). The lift adds no hook into this cache.
  **Source:** `crates/gridops-api/src/fleet/health.rs:63`
  **Verbatim excerpt:**
  > ```
  > const CACHE_TTL_MILLIS: i64 = 30 * 1_000;
  > ```

- **Fact:** The confirmation dialog uses everything up to the first `?` as its title and the rest as its description, so `startGateLiftConfirmation` puts its one `?` straight after the question.
  **Source:** `src/components/confirm-dialog.tsx:56-58`
  **Verbatim excerpt:**
  > ```
  >   const split = request?.message.indexOf("?") ?? -1;
  >   const title = request && split >= 0 ? request.message.slice(0, split + 1) : request?.message;
  >   const description = request && split >= 0 ? request.message.slice(split + 1).trim() : "";
  > ```

- **Fact:** A 403 from a fleet call shows "Only system administrators can do this." (the refusal toast the UI test expects).
  **Source:** `src/features/fleet/fleet-ui.tsx:74-77`
  **Verbatim excerpt:**
  > ```
  > export function fleetErrorMessage(error: unknown, fallback: string) {
  >   if (error instanceof FleetRequestError) {
  >     if (error.code === "revision_conflict") return "The machine changed since this page loaded. Try again.";
  >     if (error.status === 403) return "Only system administrators can do this.";
  > ```

- **Fact:** The admin client sends no body and no `Content-Type` when a call gives no `body`, and an `Idempotency-Key` only when it gives a `key`. `liftStartGate` gives neither, so the lift is a bare POST.
  **Source:** `src/features/fleet/admin-api.ts:18-25`
  **Verbatim excerpt:**
  > ```
  >   const headers = new Headers({ Accept: "application/json" });
  >   if (options.body !== undefined) headers.set("Content-Type", "application/json");
  >   if (options.key !== undefined) headers.set("Idempotency-Key", fleetIdempotencyKeySchema.parse(options.key));
  >   const response = await fetch(path, {
  >     method: options.method ?? "GET", credentials: "same-origin", cache: "no-store",
  >     redirect: "error", headers, signal: options.signal,
  >     body: options.body === undefined ? undefined : JSON.stringify(options.body),
  >   });
  > ```
