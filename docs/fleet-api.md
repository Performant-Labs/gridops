# Fleet API contract

This page lists the version-one contracts that the fleet routes and the host
agent share. The Rust types live in `crates/gridops-core/src/fleet/protocol`;
the browser parsers in `src/features/fleet` follow the same fixtures. Examples
tagged `fleet-error` and `fleet-limits` are parsed by
`crates/gridops-core/tests/fleet_contracts.rs`, so they cannot drift.

## Routes

Browser routes authenticate with the normal session cookie, or — where the
table says so — with a scoped API token: `Authorization: Bearer gat_...`.
A request carrying both a cookie and a bearer token is refused. Agent
routes (`/api/v1/fleet/agent/...`) use exactly one
`Authorization: Bearer <host credential>` header and cannot reach browser
routes; a token is never a host credential and vice versa. A bearer token
sent to a route that does not take tokens is refused with
`403 token_not_accepted`, never answered as a signed-out caller. The table
below lists the fleet routes; [Who may call what](#who-may-call-what) lists
every route GridOps serves, including the runner-pool routes that take a
token. See [the automation guide](fleet-automation.md) for tokens, scopes and
bot-driven automation.

| Method | Path | Caller | Purpose |
|---|---|---|---|
| GET | `/api/v1/fleet/hosts` | browser, `fleet:read` | Paginated host list |
| GET | `/api/v1/fleet/hosts/{host_id}` | browser, `fleet:read` | One host |
| DELETE | `/api/v1/fleet/hosts/{host_id}` | browser, `fleet:operate` | Delete a retired machine (see [Deleting a machine](#deleting-a-machine)) |
| GET | `/api/v1/fleet/hosts/{host_id}/backends[/{backend_id}]` | browser, `fleet:read` | Execution backends |
| GET | `/api/v1/fleet/hosts/{host_id}/domains[/{domain_id}]` | browser, `fleet:read` | Resource domains (physical access only) |
| GET | `/api/v1/fleet/hosts/{host_id}/samples` | browser, `fleet:read` | Resource samples (physical access only) |
| GET | `/api/v1/fleet/hosts/{host_id}/events` | browser, `fleet:read` | Host event history |
| GET | `/api/v1/fleet/hosts/{host_id}/grants` | browser, `fleet:read` | Target grants |
| GET | `/api/v1/fleet/targets` | browser, `fleet:read` | CI targets |
| GET | `/api/v1/fleet/workload` | browser, `fleet:read` | Workload overview |
| GET | `/api/v1/fleet/health` | browser, `fleet:read` | Fleet health over a window (`1h`, `24h`, `7d`), administrators only |
| GET | `/api/v1/fleet/job-timing` | browser, `timing:read` | Per pool, how many CI jobs finished in a window, how long they waited and how long they ran, administrators only (see [CI job timing](#ci-job-timing)) |
| GET | `/api/v1/fleet/pools/{pool_id}/profile` | browser, `fleet:read` | Pool fleet execution profile |
| GET | `/api/v1/fleet/pools/{pool_id}/queue` | browser, `fleet:read` | Queued runners and blocked hosts |
| GET | `/api/v1/fleet/pools/{pool_id}/capacity` | browser, `fleet:read` | The pool's minimum, desired and maximum runner counts, whether the maximum is [automatic](#automatic-limit), and the places per machine; the desired count is of plain runners only ([per-run runners](#per-run-runners) come on top, within the maximum) |
| POST | `/api/v1/fleet/enrollments` | browser, `fleet:enroll` | Issue a single-use enrollment code |
| GET | `/api/v1/fleet/enrollments/{enrollment_id}` | browser, `fleet:enroll` | Enrollment status |
| POST | `/api/v1/fleet/enrollments/{enrollment_id}/revoke` | browser, `fleet:enroll` | Revoke an unused code |
| POST | `/api/v1/fleet/hosts/{host_id}/approve` | browser, `fleet:approve` | Approve a pending host |
| POST | `/api/v1/fleet/hosts/{host_id}/retire` | browser, `fleet:retire` (guard rails) | Retire a host (see [Retiring a machine](#retiring-a-machine)) |
| POST | `/api/v1/fleet/hosts/{host_id}/lifecycle` | browser, `fleet:operate` | Set host intent (active, paused, draining, maintenance) |
| POST | `/api/v1/fleet/hosts/{host_id}/start-gate/lift` | browser, `fleet:operate` | Lift the machine's start gate now, so it takes new runners again (see the start gate under [Domain relationships](#domain-relationships)) |
| PUT | `/api/v1/fleet/hosts/{host_id}/name` | browser, `fleet:operate` | Change the name shown for the machine (see [Rename a machine](fleet-agent.md#rename-a-machine)) |
| PUT | `/api/v1/fleet/hosts/{host_id}/budget` | browser, `fleet:operate` | Set the machine's physical budget (CPU, memory, disk), up to what it reports |
| POST | `/api/v1/fleet/hosts/{host_id}/backends/{backend_id}/enabled` | browser, `fleet:operate` | Turn a runtime on or off |
| POST | `/api/v1/fleet/hosts/{host_id}/grants/{target_id}` | browser, `fleet:operate` | Set a target grant |
| PUT | `/api/v1/fleet/pools/{pool_id}/profile` | browser, `fleet:operate` | Save the pool's fleet execution profile, and the machines it is pinned to (see [Pinning a pool to machines](#pinning-a-pool-to-machines)) |
| PUT | `/api/v1/fleet/pools/{pool_id}/capacity` | browser, `fleet:operate` | Set the pool's runner counts, with a fixed or an [automatic](#automatic-limit) maximum; runners above the new count finish their job and are not replaced |
| POST | `/api/v1/fleet/api-tokens` | browser (admin, cookie only) | Create an API token |
| GET | `/api/v1/fleet/api-tokens` | browser (cookie only) | List own API tokens |
| POST | `/api/v1/fleet/api-tokens/{token_id}/revoke` | browser (cookie only) | Revoke an API token |
| POST | `/api/v1/fleet/hosts/{host_id}/recover` | browser, `fleet:recover` | Issue a recovery code for a known host (see [Recovering a machine](#recovering-a-machine)) |
| POST | `/api/v1/fleet/hosts/{host_id}/credentials/rotate` | browser (cookie only) | Request credential rotation |
| GET | `/api/v1/operations/{operation_id}` | browser, `fleet:read` | Durable operation status |
| POST | `/api/v1/fleet/agent/enroll` | agent | Consume an enrollment code |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/handshake` | agent | Open a session and negotiate protocol |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/inventory` | agent | Submit inventory |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/heartbeat` | agent | Heartbeat and samples |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/credentials/rotate` | agent | Exchange a rotated credential |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/credentials/ack` | agent | Acknowledge the new credential |

Any other path under `/api/v1/fleet` or `/api/v1/operations` returns the
fleet `not_found` error, not the SPA.

Mutating browser requests are replay-safe, either through an
`Idempotency-Key` header or through `expectedRevision` compare-and-swap;
the table under "Idempotency and retries" says which route uses which.
Replaying a key
with the same body returns the original result; a different body returns
`idempotency_conflict`. Writes that change an existing record carry the
expected revision and fail with `revision_conflict` when it has moved.

## Who may call what

This table is authoritative for every route the server registers, fleet or
not. `crates/gridops-api/tests/fleet_http/token_access.rs` reads it and checks
each row against the running server, and a unit test checks that it lists
exactly the routes the router registers and exactly the token-capable routes
of the OpenAPI document.

- **Session**: `required` means a signed-in browser session (the
  `gridops_session` cookie) is needed when no token is used; `optional` means
  a caller without one gets a `200` signed-out body (`"authenticated": false`
  or empty data), which the web app relies on. `—`: the route never reads a
  session (public, the GitHub OAuth and webhook endpoints, the host agent).
- **Token scope**: the scope a bearer token must hold. `—`: the route takes
  no API token.
- **Origin check** applies to cookie requests only. `exact`: a cookie write
  needs exactly one `Origin` header equal to the configured base URL (fleet
  routes). `foreign refused`: a cookie request whose `Origin` names another
  site is refused with `403`; a request without `Origin` passes (the legacy
  web-app routes). A token request carries no ambient credential and is never
  origin-checked.
- **A bearer token gets** what any `Authorization: Bearer …` header gets on
  the route, valid or not:
  - `accepted`: authenticated as the token's owner, if the token is live,
    holds the scope, and its owner is still an administrator; otherwise
    `401 unauthenticated` (unknown, malformed, expired or revoked token, or a
    cookie sent with it) or `403 forbidden` (missing scope, named in
    `details.requiredScope`, or an owner who is no longer an administrator).
  - `403 token_not_accepted`: refused before the handler runs, whether the
    token is valid or not and whether a cookie is also present. The route
    never answers a token as if the caller were signed out. An
    `Authorization` header with another scheme (for example `Basic` from a
    proxy in front of GridOps) is ignored by the web-app routes, as before,
    and refused as `401 unauthenticated` by the fleet routes, as before.
  - `ignored`: the route does not authenticate users at all; the header has
    no effect.
  - `401 unauthenticated`: a host-agent route; it takes only a host
    credential, never an API token.

Token management, rotating a machine's credential, repairing
unconfirmed starts, reading agent logs, pool actions (pause, resume, scale,
retry, reconcile), the audit log, settings and platform connections stay
cookie-only on purpose. Paths not listed here answer `404`.

| Method | Path | Session | Token scope | Origin check | A bearer token gets |
|---|---|---|---|---|---|
| GET | `/api/health` | — | — | — | ignored |
| GET | `/api/v1/openapi.json` | — | — | — | ignored |
| GET | `/install.sh` | — | — | — | ignored |
| GET | `/api/v1/auth/github` | — | — | — | ignored |
| GET | `/api/v1/auth/github/callback` | — | — | — | ignored |
| GET | `/auth/github` | — | — | — | ignored |
| GET | `/auth/github/callback` | — | — | — | ignored |
| GET | `/auth/github-app/manifest/callback` | — | — | — | ignored |
| POST | `/api/v1/webhooks/github` | — | — | — | ignored |
| POST | `/api/webhooks/github` | — | — | — | ignored |
| POST | `/api/v1/webhooks/gitlab` | — | — | — | ignored |
| GET | `/api/v1/auth/session` | optional | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/auth/me` | required | — | — | 403 `token_not_accepted` |
| POST | `/api/v1/auth/logout` | required | — | foreign refused | 403 `token_not_accepted` |
| POST | `/auth/logout` | required | — | foreign refused | 403 `token_not_accepted` |
| PUT | `/api/v1/users/{user_id}/role` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/overview` | optional | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/overview/capacity` | optional | `pools:read` | — | accepted |
| GET | `/api/v1/overview/tart-host` | optional | `pools:read` | — | accepted |
| GET | `/api/v1/overview/queued-jobs` | optional | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/search` | required | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/repositories` | optional | — | — | 403 `token_not_accepted` |
| POST | `/api/v1/repositories/sync` | required | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/runner-pools` | optional | `pools:read` | — | accepted |
| POST | `/api/v1/runner-pools` | required | `pools:manage` | foreign refused | accepted |
| GET | `/api/v1/runner-pools/options` | optional | `pools:read` | — | accepted |
| GET | `/api/v1/runner-pools/repositories` | required | `pools:read` | — | accepted |
| GET | `/api/v1/installations/{installation_id}/runner-groups` | required | `pools:read` | — | accepted |
| GET | `/api/v1/installations/{installation_id}/repositories` | required | `pools:read` | — | accepted |
| GET | `/api/v1/runner-pools/{pool_id}` | required | `pools:read` | — | accepted |
| PUT | `/api/v1/runner-pools/{pool_id}` | required | `pools:manage` | foreign refused | accepted |
| DELETE | `/api/v1/runner-pools/{pool_id}` | required | `pools:manage` | foreign refused | accepted |
| GET | `/api/v1/runner-pools/{pool_id}/events` | required | `pools:read` | — | accepted |
| POST | `/api/v1/runner-pools/{pool_id}/action` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/runners` | optional | — | — | 403 `token_not_accepted` |
| POST | `/api/v1/runners/{runner_id}/action` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/runners/{runner_id}/logs` | required | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/runners/{runner_id}/logs/stream` | required | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/workflow-runs` | optional | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/workflow-runs/{run_id}` | required | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/workflow-runs/{run_id}/logs` | required | — | — | 403 `token_not_accepted` |
| POST | `/api/v1/workflow-runs/{run_id}/action` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/workflow-jobs/{job_id}/logs` | required | — | — | 403 `token_not_accepted` |
| POST | `/api/v1/workflow-jobs/{job_id}/agent-runs` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/agent-runs` | required | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/agent-runs/{run_id}` | required | — | — | 403 `token_not_accepted` |
| POST | `/api/v1/agent-runs/{run_id}/cancel` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/settings/ai` | required | — | — | 403 `token_not_accepted` |
| POST | `/api/v1/settings/ai/api-key` | required | — | foreign refused | 403 `token_not_accepted` |
| POST | `/api/v1/settings/ai/oauth/start` | required | — | foreign refused | 403 `token_not_accepted` |
| POST | `/api/v1/settings/ai/oauth/complete` | required | — | foreign refused | 403 `token_not_accepted` |
| DELETE | `/api/v1/settings/ai/connections/{connection_id}` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/settings/ai/connections/{connection_id}/models` | required | — | — | 403 `token_not_accepted` |
| PUT | `/api/v1/settings/ai/agent` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/workflow-runs/{run_id}/logs` | required | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/webhooks` | optional | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/webhooks/{delivery_id}` | required | — | — | 403 `token_not_accepted` |
| POST | `/api/v1/webhooks/{delivery_id}/retry` | required | — | foreign refused | 403 `token_not_accepted` |
| POST | `/api/v1/webhooks/dismiss-failed` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/audit` | optional | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/log-streams` | optional | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/log-streams/{stream_id}/logs` | required | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/settings` | optional | — | — | 403 `token_not_accepted` |
| PUT | `/api/v1/settings` | required | — | foreign refused | 403 `token_not_accepted` |
| PUT | `/api/v1/settings/runner-host` | required | — | foreign refused | 403 `token_not_accepted` |
| PUT | `/api/v1/settings/runner-host/budget` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/settings/job-categories` | required | — | — | 403 `token_not_accepted` |
| PUT | `/api/v1/settings/job-categories` | required | — | foreign refused | 403 `token_not_accepted` |
| POST | `/api/v1/settings/job-categories/preview` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/platform-connections/bitbucket` | required | — | — | 403 `token_not_accepted` |
| POST | `/api/v1/platform-connections/bitbucket` | required | — | foreign refused | 403 `token_not_accepted` |
| PUT | `/api/v1/platform-connections/bitbucket/{connection_id}` | required | — | foreign refused | 403 `token_not_accepted` |
| DELETE | `/api/v1/platform-connections/bitbucket/{connection_id}` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/platform-connections/gitlab` | required | — | — | 403 `token_not_accepted` |
| POST | `/api/v1/platform-connections/gitlab` | required | — | foreign refused | 403 `token_not_accepted` |
| PATCH | `/api/v1/platform-connections/gitlab/{connection_id}` | required | — | foreign refused | 403 `token_not_accepted` |
| DELETE | `/api/v1/platform-connections/gitlab/{connection_id}` | required | — | foreign refused | 403 `token_not_accepted` |
| POST | `/api/v1/platform-connections/gitlab/{connection_id}/verify` | required | — | foreign refused | 403 `token_not_accepted` |
| POST | `/api/v1/platform-connections/gitlab/{connection_id}/webhook-secret/rotate` | required | — | foreign refused | 403 `token_not_accepted` |
| POST | `/api/v1/github-app/manifest` | required | — | foreign refused | 403 `token_not_accepted` |
| GET | `/api/v1/backups/database` | required | — | — | 403 `token_not_accepted` |
| GET | `/api/backups/database` | required | — | — | 403 `token_not_accepted` |
| GET | `/api/v1/fleet/hosts` | required | `fleet:read` | — | accepted |
| GET | `/api/v1/fleet/hosts/{host_id}` | required | `fleet:read` | — | accepted |
| DELETE | `/api/v1/fleet/hosts/{host_id}` | required | `fleet:operate` | exact | accepted |
| GET | `/api/v1/fleet/hosts/{host_id}/backends` | required | `fleet:read` | — | accepted |
| GET | `/api/v1/fleet/hosts/{host_id}/backends/{backend_id}` | required | `fleet:read` | — | accepted |
| POST | `/api/v1/fleet/hosts/{host_id}/backends/{backend_id}/enabled` | required | `fleet:operate` | exact | accepted |
| GET | `/api/v1/fleet/hosts/{host_id}/domains` | required | `fleet:read` | — | accepted |
| GET | `/api/v1/fleet/hosts/{host_id}/domains/{domain_id}` | required | `fleet:read` | — | accepted |
| GET | `/api/v1/fleet/hosts/{host_id}/samples` | required | `fleet:read` | — | accepted |
| GET | `/api/v1/fleet/hosts/{host_id}/events` | required | `fleet:read` | — | accepted |
| GET | `/api/v1/fleet/hosts/{host_id}/grants` | required | `fleet:read` | — | accepted |
| POST | `/api/v1/fleet/hosts/{host_id}/grants/{target_id}` | required | `fleet:operate` | exact | accepted |
| GET | `/api/v1/fleet/hosts/{host_id}/unconfirmed` | required | `fleet:read` | — | accepted |
| POST | `/api/v1/fleet/hosts/{host_id}/unconfirmed/repair` | required | — | exact | 403 `token_not_accepted` |
| GET | `/api/v1/fleet/hosts/{host_id}/logs` | required | — | — | 403 `token_not_accepted` |
| PUT | `/api/v1/fleet/hosts/{host_id}/name` | required | `fleet:operate` | exact | accepted |
| PUT | `/api/v1/fleet/hosts/{host_id}/budget` | required | `fleet:operate` | exact | accepted |
| POST | `/api/v1/fleet/hosts/{host_id}/lifecycle` | required | `fleet:operate` | exact | accepted |
| POST | `/api/v1/fleet/hosts/{host_id}/start-gate/lift` | required | `fleet:operate` | exact | accepted |
| POST | `/api/v1/fleet/hosts/{host_id}/approve` | required | `fleet:approve` | exact | accepted |
| POST | `/api/v1/fleet/hosts/{host_id}/retire` | required | `fleet:retire` | exact | accepted |
| POST | `/api/v1/fleet/hosts/{host_id}/recover` | required | `fleet:recover` | exact | accepted |
| POST | `/api/v1/fleet/hosts/{host_id}/credentials/rotate` | required | — | exact | 403 `token_not_accepted` |
| GET | `/api/v1/fleet/targets` | required | `fleet:read` | — | accepted |
| GET | `/api/v1/fleet/workload` | required | `fleet:read` | — | accepted |
| GET | `/api/v1/fleet/health` | required | `fleet:read` | — | accepted |
| GET | `/api/v1/fleet/job-timing` | required | `timing:read` | — | accepted |
| GET | `/api/v1/fleet/pools/{pool_id}/profile` | required | `fleet:read` | — | accepted |
| PUT | `/api/v1/fleet/pools/{pool_id}/profile` | required | `fleet:operate` | exact | accepted |
| GET | `/api/v1/fleet/pools/{pool_id}/queue` | required | `fleet:read` | — | accepted |
| GET | `/api/v1/fleet/pools/{pool_id}/capacity` | required | `fleet:read` | — | accepted |
| PUT | `/api/v1/fleet/pools/{pool_id}/capacity` | required | `fleet:operate` | exact | accepted |
| POST | `/api/v1/fleet/enrollments` | required | `fleet:enroll` | exact | accepted |
| GET | `/api/v1/fleet/enrollments/{enrollment_id}` | required | `fleet:enroll` | — | accepted |
| POST | `/api/v1/fleet/enrollments/{enrollment_id}/revoke` | required | `fleet:enroll` | exact | accepted |
| POST | `/api/v1/fleet/api-tokens` | required | — | exact | 403 `token_not_accepted` |
| GET | `/api/v1/fleet/api-tokens` | required | — | — | 403 `token_not_accepted` |
| POST | `/api/v1/fleet/api-tokens/{token_id}/revoke` | required | — | exact | 403 `token_not_accepted` |
| GET | `/api/v1/operations/{operation_id}` | required | `fleet:read` | — | accepted |
| POST | `/api/v1/fleet/agent/enroll` | — | — | — | ignored |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/handshake` | — | — | — | 401 `unauthenticated` |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/inventory` | — | — | — | 401 `unauthenticated` |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/heartbeat` | — | — | — | 401 `unauthenticated` |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/logs` | — | — | — | 401 `unauthenticated` |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/output` | — | — | — | 401 `unauthenticated` |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/bootstrap` | — | — | — | 401 `unauthenticated` |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/commands/poll` | — | — | — | 401 `unauthenticated` |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/commands/result` | — | — | — | 401 `unauthenticated` |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/credentials/rotate` | — | — | — | 401 `unauthenticated` |
| POST | `/api/v1/fleet/agent/hosts/{host_id}/credentials/ack` | — | — | — | 401 `unauthenticated` |

### Repairing unconfirmed placements

`GET /api/v1/fleet/hosts/{host_id}/unconfirmed` lists what an administrator can
repair on a machine, oldest first, and
`POST /api/v1/fleet/hosts/{host_id}/unconfirmed/repair` (cookie-only, an
administrator, body `{"placementIds": [...]}`, at most 64) repairs the ones
named. Each item says which repair settles it in `repair`:

| `repair` | For | What it does |
|---|---|---|
| `reinspect` | an `uncertain` placement whose start the agent confirmed | marks it `running` again, so GridOps inspects it and cleans it up with the agent's proof |
| `release` | an `uncertain` placement whose start was never confirmed | cancels what is open for it, frees its capacity and fails it |
| `release_lost` | a `running` placement whose machine is lost (#422): it has sent no heartbeat for 10 minutes, or the placement belongs to an earlier epoch of the machine (it was recovered or re-enrolled) | the same as `release`, with a failure message that says the machine was lost |

A `running` placement on a machine that is heard from, in its current epoch, is
never listed and never repaired: the request names it and nothing changes.
Placements in any other state are not offered either. The repair is only ever
an administrator's word that the machine is gone. Nothing releases such a
placement by itself, and nothing sends the agent a cleanup for it: an agent
that lost its journal would answer that nothing exists while the container may
still run. The runner may still exist on the machine and has to be stopped
there. `fleet.placement.repaired` is audited for each repair (`repair` is
`release` for both releases; the placement's `placement_failed` event says
the machine was lost), and the placement's failure reason is
`operator_released`. No retry, start gate or pool failure count treats a
release of a lost machine's runner as a start failure. Commands the agent had
accepted or begun on such a placement are cancelled with the rest, so a late
answer cannot move it on.

## API tokens

Administrators manage tokens in the web app under **Settings → API tokens**,
which calls the three cookie-only routes above: it lists the caller's own
tokens (name, display prefix, scopes, created, last used, expires, and
active/expired/revoked state), creates a token with a fresh
`Idempotency-Key` per submission (reused when the same submission is
retried), shows the `tokenSecret` from the `201` exactly once in a dialog
and discards it when the dialog closes, and revokes with a confirmation.
Members who are not administrators see an explanation instead.

The routes remain available to scripts that hold a cookie session:

- `POST /api/v1/fleet/api-tokens` with `Idempotency-Key` and
  `{ "name": string, "scopes": string[], "expiresInDays"?: number }`
  (1–365, default 90). `201` returns the metadata plus `tokenSecret`; a
  replay of the key returns `200 { "token": ... }` without the secret.
- `GET /api/v1/fleet/api-tokens` returns `{ "items": [...] }`, newest
  first, with no secret or verifier.
- `POST /api/v1/fleet/api-tokens/{token_id}/revoke` returns
  `{ "token": ... }` and is idempotent by state.

Token metadata is `id`, `name`, `displayPrefix` (the first eight characters
after `gat_`), `scopes`, `createdAt`, `expiresAt`, `lastUsedAt` and
`revokedAt`.

When a user revokes GridOps' authorization on GitHub, all their tokens are
revoked too, once GitHub's webhook is processed. Signing in again does not
bring them back: create new ones.

## CI job timing

`GET /api/v1/fleet/job-timing?window=1h|24h|7d` says, for each runner pool, how
many CI jobs finished in the window, how long they waited for a runner and how
long they ran. It is for a client that reports on CI and should read nothing
else. A token needs `timing:read`, which opens no other route and which no other
scope includes, `fleet:read` among them. The token's owner, or the signed-in
user, must be an administrator.

```json
{
  "window": "24h",
  "generatedAt": 1795216200000,
  "from": 1795132800000,
  "to": 1795216200000,
  "bucketLowerBoundsMs": [0, 10000, 30000, 60000, 120000, 300000, 600000, 1200000, 2400000],
  "pools": [
    {
      "poolId": "7c9e6679-7425-40de-944b-e07fc1f90a01",
      "jobs": 7,
      "waitHistogram": [4, 1, 1, 0, 0, 0, 0, 0, 1],
      "durationHistogram": [0, 0, 1, 1, 1, 3, 1, 0, 0]
    }
  ]
}
```

- `window` defaults to `24h`. Any other value, an empty one or another query
  parameter is `400 invalid_request`, and `details.field` names the three
  windows.
- Times are in milliseconds since 1970. `from` is the first whole hour inside
  the window and `to` is now, the same hours as `GET /api/v1/fleet/health`.
- Each histogram counts the jobs in nine buckets. `bucketLowerBoundsMs` has the
  lower bound of each, and the last one has no upper bound. `jobs` is the sum of
  `waitHistogram`, and of `durationHistogram`.
- `pools` lists the pools with jobs in the window, in `poolId` order. Jobs on
  runners that GridOps does not manage are left out. A GitHub job that was run
  again counts once, for its last attempt.
- An answer is kept for 30 seconds per window, so asking more often gives the
  same one. When the data can't be read, or takes over 2 seconds, the answer is
  `503 dependency_unavailable`, never an older one, and GridOps tries that window
  again after 30 seconds.

## Retiring a machine

`POST /api/v1/fleet/hosts/{host_id}/retire` with `{ "expectedRevision": n }`
revokes the machine's credentials and stops it taking work; its history
stays, and it can then be [deleted](#deleting-a-machine). Retiring cannot be
undone: the computer comes back only by enrolling again, as a new record.

**From a browser session** an administrator retires under the original
rules: the current revision, and no placement on the machine that is not
`cleaned` or `failed` (`400 invalid_request` otherwise). Nothing below
changes that.

**With an API token** the token needs `fleet:retire`, which no other scope
(`fleet:operate` included) implies, and its owner must still be an
administrator. The machine must also be one that cannot hurt a healthy
fleet. These guard rails are checked in the same database transaction as the
retire, so nothing can change between the check and the change:

| Reason | Refused while |
|---|---|
| `lifecycle_active` | The machine's lifecycle is `active`. Pause it, drain it or put it in maintenance first (`POST .../lifecycle`, `fleet:operate`). |
| `recently_seen` | It reported in (heartbeat or inventory) within the quiet period: 15 minutes, or `GRIDOPS_TOKEN_RETIRE_MIN_OFFLINE_MINUTES` (a whole number from 2 to 10080; the API refuses to start on anything else). A machine that never reported in counts as quiet. |
| `live_placement` | A placement is not `cleaned`, `failed` or `uncertain`, or capacity it holds is not released. |
| `unconfirmed_start` | A placement is `uncertain`: its start could not be confirmed. Repair it on the machine page. |
| `live_runner` | A runner placed on the machine has not finished (its status is not `deleted` or `failed`). |
| `pending_command` | A command for the machine is still waiting or running within its deadline. |

A refusal is `409 host_not_retirable` with `details.kind = "retire_blocked"`
and **every** reason that applies in `details.reasons`, in the order above:

```json fleet-error
{
  "code": "host_not_retirable",
  "message": "Machine cannot be retired with an API token yet",
  "requestId": "0192f0c4-7a1e-7c3b-9f00-3d1c2b4a5e72",
  "details": { "kind": "retire_blocked", "reasons": ["lifecycle_active", "recently_seen"] }
}
```

So a leaked `fleet:retire` token can retire only a machine that is already
out of service, silent and idle: one that was taking no work anyway. A
machine that is alive and paused, or drained but still reporting in, is
refused. Retiring a machine that is already retired is a no-op (`200`), for
a token and a browser alike. A stale `expectedRevision` is
`409 revision_conflict`. The audit row and fleet event `fleet.host.retired`
name the actor and, for a token, `"<login> (token: <name>)"` with the
token's id and name in `viaApiToken`.

There is no second approver and no separate expiry rule for this scope: the
guard rails above are what make a leaked token harmless to a working fleet.
Give a token `fleet:retire` only for the clean-up it is made for, and keep
its lifetime short (see [the release operator
token](fleet-automation.md#the-release-operator-token)). Operators should
review the guard rails and the quiet period for their fleet.

## Host state: enrollment, lifecycle and integrity

A host read (`GET /api/v1/fleet/hosts` and `GET /api/v1/fleet/hosts/{host_id}`)
reports three independent state fields. Read all three: a host takes new work
only when it is `approved`, `active` **and** `verified`.

| Field | Values | Meaning |
|---|---|---|
| `enrollment` | `pending`, `approved`, `revoked` | Whether an administrator approved the machine's current enrollment. |
| `lifecycle` | `active`, `paused`, `draining`, `maintenance`, `retired` | What the operator wants the machine to do. Set with `POST .../lifecycle`. |
| `integrity` | `unverified`, `verified`, `quarantined` | Whether GridOps trusts the machine's identity. `quarantined` means the same credential was seen on two boots at once; GridOps also sets `lifecycle` to `paused`. |

**Quarantine is not a lifecycle.** A quarantined host shows
`integrity: "quarantined"` with `lifecycle: "paused"` and usually
`enrollment: "approved"`. Setting `lifecycle` back to `active` does not clear
it, and its pools report placements as `no_eligible_host`. Only
[recovery](#recovering-a-machine) clears it: the new enrollment sets
`integrity` to `unverified`, and approval sets it to `verified`.

## Recovering a machine

`POST /api/v1/fleet/hosts/{host_id}/recover` with an `Idempotency-Key` and
`{ "expectedRevision": n }` (the host's `policyRevision`) issues a one-time
recovery code for a known, unretired machine. The code expires after 10
minutes. Recovery is how a machine leaves quarantine or gets a new credential
after losing its journal.

**From a browser session** an administrator issues the code from the
machine's page, as before.

**With an API token** the token needs `fleet:recover`. No other scope implies
it (`fleet:operate`, `fleet:enroll` and `fleet:approve` included), because
the code is a credential: whoever holds it can take over the machine's
identity. The token's owner must still be an administrator. The audit row
and fleet event `fleet.host.recovery_issued` name the actor and, for a token,
`"<login> (token: <name>)"`, with the token's id and name in `viaApiToken`.

`201` returns `{ "status": "created", "enrollmentId", "hostId", "code",
"expiresAt" }`. A replay of the same key returns
`200 { "status": "replay", "enrollment": {...} }` without the code. A stale
`expectedRevision` is `409 revision_conflict`. A retired machine is
`403 forbidden`, as is a caller whose owner is no longer an administrator;
an unknown, deleted or revoked machine is `404 not_found`.

The whole recovery, with no browser:

1. Read the host (`fleet:read`) and take `item.policyRevision`.
2. `POST .../recover` (`fleet:recover`) and keep `code` and `enrollmentId`.
3. On the machine, as the agent service's user and with its
   `GRIDOPS_AGENT_STATE_DIR`, run
   `GRIDOPS_ENROLLMENT_CODE=<code> gridops-host-agent enroll --replace`, then
   restart the service (commands for each kind of install are in
   [the automation guide](fleet-automation.md#recover-a-machine)). The
   host becomes `enrollment: "pending"`, `integrity: "unverified"`,
   `lifecycle: "paused"`, with a new credential.
4. Wait until the host reads `enrollment: "pending"` and
   `integrity: "unverified"` (so the agent really used the code) and
   `item.approvalEvidence.state == "available"`, then
   `POST .../approve` (`fleet:approve`) with the evidence's revisions and
   digest and `targetIds` from `item.enrollmentTargetIds`. The host becomes
   `approved` and `verified`.
5. `POST .../lifecycle` (`fleet:operate`) with `{"lifecycle": "active"}` and
   the current `policyRevision`.

`scripts/fleet-enroll-bot.sh recover <host-id>` does steps 1 and 2,
`approve --host <host-id>` step 4 and `activate <host-id>` step 5; see
[the automation guide](fleet-automation.md#recover-a-machine).

## Runner pools with a token

The runner-pool routes listed in [Who may call what](#who-may-call-what)
accept a token with `pools:read` (list and read pools, their events, the
capacity history and the pool form's options) or `pools:manage` (create,
edit and remove pools). Neither implies the other: a bot that creates pools
and then lists them needs both. The token acts as its owner, who must still
be a system administrator: the handlers are the web app's own, with the
form's validation (a `400 { "error": "..." }` with the form's message) and
the owner's GitHub installation access, so a token can see and change
exactly the pools its owner can, and nothing on an installation the owner
cannot reach. Responses carry no provider credentials or tokens. Every
create, edit and remove is audited (`runner_pool.created`,
`runner_pool.updated`, `runner_pool.deleted`) with the actor
`"<login> (token: <name>)"` and `viaApiToken` in the metadata. Token-request
refusals (`401 unauthenticated`, `403 forbidden` with or without
`details.requiredScope`) use the fleet error envelope; a browser session
gets the same answers as before. Pool actions (pause, resume, scale, retry,
reconcile) stay cookie-only.

A `pools:manage` token sets a pool's place in the order among overlapping
pools with the booleans `chooseFirst` and `chooseLast`, on `POST` or `PUT
/api/v1/runner-pools`; a `pools:read` token reads them back from the pool and
from each item of the list. A `PUT` that leaves them out keeps the stored
values. See [Choose-first and choose-last pools](#choose-first-and-choose-last-pools).
The boolean `perRunRunners` is set and read in the same way; see
[Per-run runners](#per-run-runners).

## Deleting a runner pool

`DELETE /api/v1/runner-pools/{pool_id}` deletes a pool, its runners and its
whole history: platforms, workloads, placements, commands, events and capacity
samples. A task in the API does it, in short batches with a pause between them,
so other writes go on meanwhile. The request waits up to 20 seconds for it:

| Answer | Meaning |
|---|---|
| `200 { "ok": true }` | The pool is gone. |
| `202 { "ok": true, "deleting": true }` | The deletion is still running: it takes longer than the request waits, or an earlier request started it. Read the pool until it answers `404`. |
| `409` | A workload of the pool is still running on a fleet machine. For a pool that was not yet `deleting`, nothing was deleted or changed: scale it to zero, wait for its runners to stop, then delete it. For a pool already `deleting` (an earlier deletion stopped at a workload), what was deleted stays deleted and the pool stays `deleting`: send the same `DELETE` again once the workload has ended. |
| `404` | There is no such pool, or no longer. |

The deletion goes on when the client goes away. While it runs, and until it is
finished, the pool is paused and its `state` is `deleting`: it gets no new
runners. Editing it, any pool action (pause, resume, scale, retry, reconcile)
and starting, resuming or restarting one of its runners are refused with `409`.
So are saving its fleet profile and its capacity, with the code
`revision_conflict`; repeating those does not help. It can't be taken back.

A deletion that was interrupted (the API restarted, or a step failed, which the
API log names as `runner pool was not deleted`) leaves the pool in `deleting`.
What was deleted stays deleted. **Nothing resumes it on its own**, not even a
restart or an upgrade: send the `DELETE` again and it finishes the rest. This
also finishes a pool that an older version left in `deleting`.

## Pinning a pool to machines

A pool's fleet execution profile can name the machines the pool may run on.
`PUT /api/v1/fleet/pools/{pool_id}/profile` takes an optional `hostIds`, a
list of machine ids (at most 64):

- **left out**: the pool keeps the machines it is pinned to. The web form
  sends no `hostIds`, so saving the form never clears a pin;
- **`[]`**: the pin is cleared, and the pool runs on any machine approved for
  its repositories;
- **a list**: the pool runs only on these machines, and still only where
  each is approved for the pool's repositories and has room.

Every platform of the pool gets the same pins. A machine that does not exist,
or is retired or deleted, is refused with `400`, and so is a list that names a
machine twice; a refused save changes nothing. `GET` (and the `PUT` response)
returns the pins as `hostIds`, sorted, empty when the pool is not pinned.

Pinning splits capacity: a pinned pool waits for its machines even when
others are idle, unless another pool can take the job. The usual use is keeping one machine for jobs it suits, for
example a slow machine that runs only a pool of short jobs, while the pool
for everything else is pinned to the other machines.

## Deleting a machine

`DELETE /api/v1/fleet/hosts/{host_id}` removes a machine that can never take
work again from the machine list, the machine counts, the Fleet and Overview
pages, and capacity. It needs an administrator, or a token with
`fleet:operate`; a member, or a token without the scope, gets `403`. It takes
no body and returns `200 { "hostId": "..." }`.

A machine can be deleted when it is **retired**, or when it **never finished
enrolling** (pending or revoked) and has not reported in for 90 seconds. An
approved machine is retired first (from its page, or with a `fleet:retire`
token within its guard rails; see [Retiring a machine](#retiring-a-machine)),
which also revokes its credential. Anything else is refused with
`409 host_not_deletable` and `details.kind = "delete_blocked"`; the refusal
lists **every** reason that applies in `details.reasons`:

```json fleet-error
{
  "code": "host_not_deletable",
  "message": "Machine cannot be deleted yet",
  "requestId": "0192f0c4-7a1e-7c3b-9f00-3d1c2b4a5e71",
  "details": { "kind": "delete_blocked", "reasons": ["live_placement", "pending_command"] }
}
```

| Reason | Meaning |
|---|---|
| `not_retired` | The machine is approved and not retired. Retire it first. |
| `still_heartbeating` | It reported in within the last 90 seconds (not checked for a retired machine, whose credential is already revoked). |
| `active_credential` | An approved machine still holds an unrevoked credential. |
| `live_placement` | A placement is not `cleaned` or `failed`, or capacity it holds is not released. |
| `unconfirmed_start` | A placement is `uncertain`: its start could not be confirmed. Repair it on the machine page. |
| `live_runner` | A runner placed on the machine has not finished (its status is not `deleted` or `failed`). |
| `pending_command` | A command for the machine is still waiting or running within its deadline. |

The delete is **soft**. The record stays, hidden everywhere, because
placements, commands, events, samples and grants reference it and the runs
list, the audit log and the event history keep showing them. A delete:

- keeps the host record, its resource domains and budget, placements, intents,
  commands and results, events, samples, inventory, agent logs and consumed
  enrollments;
- revokes its credentials and open credential rotations, its unused recovery
  codes, and its target and user grants, and turns its backends off;
- leaves the machine `retired` with enrollment `revoked`, so every credential,
  recovery and approval check that refuses a retired machine refuses it;
- leaves pool profile host selectors alone, because removing the last one could
  widen a profile that selects "all authorized hosts";
- writes the audit row and fleet event `fleet.host.deleted`, naming the actor
  (and the API token name when a token was used), the machine's name and id,
  and its last heartbeat (`lastHeartbeatAt`, milliseconds).

A deleted machine is final. An agent that keeps talking with its credential is
rejected as `unauthenticated` on every agent route and cannot recreate the
record (only a valid enrollment code creates a machine). Recovery, rotation
and approval of a deleted machine are refused, and the database rejects
changing it back. Enrolling the same computer again with a new code creates a
new, clean, pending record.

## Responses and pagination

Query responses carry `schemaVersion: 1`, `readAt`, and either `item` or
`items` plus `nextCursor`. Cursors are opaque, at most 4,096 bytes, and bound
to the route, filters and reader. A malformed or foreign cursor is
`invalid_request`. An expired cursor is `cursor_expired`, and one older than
the retained history is `cursor_gap` (both 410). Pages default to 25 items, at most 100.

Host and backend items have `projection: "host"` or `"target"`. Readers with
physical host access see telemetry and budgets. Target-only readers see
limited identity and target-scoped counts, with no budgets, measurements,
local paths or credentials.

Integers sent to browsers stay within 2^53 − 1. Unknown fields are rejected
in both directions.

## Errors

Every fleet error has the same shape:

```json fleet-error
{
  "code": "revision_conflict",
  "message": "The host changed since it was read.",
  "requestId": "0192f0c4-7a1e-7c3b-9f00-3d1c2b4a5e6f",
  "details": { "kind": "revision", "currentRevision": 7 }
}
```

A bearer token sent to a route that does not accept tokens is refused before
anything else, whether the token is valid or not:

```json fleet-error
{
  "code": "token_not_accepted",
  "message": "This route does not accept API tokens",
  "requestId": "0192f0c4-7a1e-7c3b-9f00-3d1c2b4a5e73",
  "details": null
}
```

A token that authenticated but lacks the route's scope is refused with the
missing scope named, and nothing else is revealed:

```json fleet-error
{
  "code": "forbidden",
  "message": "Fleet action is not authorized",
  "requestId": "0192f0c4-7a1e-7c3b-9f00-3d1c2b4a5e70",
  "details": { "kind": "scope", "requiredScope": "fleet:approve" }
}
```

| Code | HTTP | Retryable | A bot should |
|---|---|---|---|
| `invalid_request`, `contract_range` | 400 | No | Fix the request; a resend will not improve on its own. |
| `unauthenticated` | 401 | No | Check the token. Unknown, expired, revoked and malformed tokens are deliberately indistinguishable. Mint a new token if the old one expired or was revoked. |
| `forbidden` | 403 | No | The token lacks the route's scope (`details.kind = "scope"` names it), or the owner's role no longer permits the action. Cannot be fixed by retrying. |
| `token_not_accepted` | 403 | No | The route does not take API tokens at all (see [Who may call what](#who-may-call-what)); no token or scope will change that. Use a browser session, or a route that takes a token. |
| `not_found` | 404 | No | The id is wrong or the record was deleted. |
| `host_not_deletable` | 409 | After cleanup | `details.reasons` lists everything keeping the machine: finish or clean up what each reason names, then delete again. See [Deleting a machine](#deleting-a-machine). |
| `host_not_retirable` | 409 | After the machine is out of service, silent and idle | `details.reasons` lists every guard rail the machine fails for a token retire. See [Retiring a machine](#retiring-a-machine). |
| `revision_conflict` | 409 | Yes | Re-read the resource, recompute from the fresh `revision` (or approval evidence), resend. On approve, `enrollment: "approved"` means the call already succeeded. |
| `idempotency_conflict` | 409 | No | The same `Idempotency-Key` was used with a different body. Do not retry with that key. |
| `enrollment_expired`, `grant_expired`, `cursor_expired`, `cursor_gap` | 410 | Re-issue | The one-time artifact is gone. Issue a new code (or re-read page one for cursors). |
| `payload_too_large` | 413 | No | Send a smaller body. |
| `rate_limited` | 429 | Yes | Wait `details.retryAfterMs`, then resend the same request. |
| `dependency_unavailable`, `not_ready` | 503 | Yes | Back off and retry; the control plane is busy or starting. |

`details` is optional and is one of `revision`, `invalid_field` (with
`field`), `limit` (with `maximum`), `retry` (with `retryAfterMs`),
`cursor_gap`, `readiness` (with a placement rejection reason), `scope`
(with `requiredScope`, returned only when a bearer token authenticated but
lacks the route's scope), `delete_blocked` (with `reasons`, on
`host_not_deletable`), or `retire_blocked` (with `reasons`, on
`host_not_retirable`). A host with no compatible capacity is a queued
placement with an explanation, not an error.

## Idempotency and retries

Mutating browser routes protect replays in one of two ways:

| Route | Mechanism | A replay returns |
|---|---|---|
| `POST /fleet/enrollments` | `Idempotency-Key` (required) | The original result body (`created` once, then `replay` metadata without a second code) |
| `POST /fleet/api-tokens` | `Idempotency-Key` (required) | `201` with the plaintext once, then the token metadata without the secret; a different body with the same key is `idempotency_conflict` |
| `POST /fleet/hosts/{id}/recover` | `Idempotency-Key` (required) | The original result |
| `POST /fleet/hosts/{id}/credentials/rotate` | `Idempotency-Key` (required) | The original result |
| `POST /fleet/hosts/{id}/approve` | `expectedRevision` | `revision_conflict`; if the host reads back `enrollment: "approved"`, the call already succeeded |
| `POST /fleet/hosts/{id}/lifecycle` | `expectedRevision` | as above, with `lifecycle` as the readback |
| `PUT /fleet/hosts/{id}/name` | `expectedRevision` | `revision_conflict`; if the host reads back with the new `name`, the call already succeeded |
| `POST /fleet/hosts/{id}/start-gate/lift` | idempotent by state | `200` with `status: "not_gated"`: the gate is already lifted, and nothing is recorded again |
| `DELETE /fleet/hosts/{id}` | idempotent by state | `404 not_found`: the machine is already gone |
| `POST /fleet/hosts/{id}/backends/{backend_id}/enabled` | last-write-wins | the new state |
| `PUT /fleet/hosts/{id}/budget` | last-write-wins | the budget in force, returned in the response |
| `POST /fleet/hosts/{id}/grants/{target_id}` | last-write-wins | the new state |
| `POST /fleet/enrollments/{id}/revoke` | idempotent by state | `200` again |
| `POST /fleet/api-tokens/{id}/revoke` | idempotent by state | `200` again |
| `PUT /fleet/pools/{id}/profile` | last-write-wins | the saved profile |
| `PUT /fleet/pools/{id}/capacity` | last-write-wins | the saved `minCount`, `desiredCount`, `maxCount` (`0 <= min <= desired <= max <= 256`; a repository pool's max must cover its repositories) |

Routes not listed (`retire`, `repair_unconfirmed`) take `expectedRevision`
in their body and fail replays with `revision_conflict`.

## Machine-readable contract

The fleet and operations routes, the runner-pool routes that take a token,
their scopes and the error shapes are published as an OpenAPI 3.1
document, served unauthenticated at
[`GET /api/v1/openapi.json`](/api/v1/openapi.json) and checked into the
repository at `docs/openapi/gridops-v1.json`. A drift test fails the build
when the spec and the token-scope table disagree, and the examples in the
spec are parsed by the same wire types as the fixtures in this document.

## Protocol versions

The server and agent negotiate during the handshake: the server answers
`{"state":"supported","version":N}` with the highest version both sides
speak. An agent whose advertised range excludes the server's gets
`incompatible` and stays in maintenance until it's upgraded; it never falls
back to an unversioned transport.

| Version | Adds |
| --- | --- |
| 1 | Everything else in this document. |
| 2 | A sample (inventory and heartbeat) may carry `io_pressure` and `io_disks` (#363). |
| 3 | A backend's capabilities (inventory) may carry `in_memory_tmp` (#394). |

A version above 1 adds only fields the agent sends; commands keep
`protocol_version: 1`, and the session row records 1. An agent sends a
version's fields only on a session that negotiated that version, so a newer
agent works against an older server, which refuses a field it doesn't know
(#381). An agent from before version 2 advertises 1 to 1 and gets 1.

The server's range is the control plane's (`fleet_control_plane`), capped at
what its build speaks. Its start raises the stored maximum to that, never
lowers it, so a server rolled back to an older build still finds version 1
in the range.

A command never carries a field its agent can't read. A
`prepare_environment` carries `configuration.in_memory_tmp_mib` (#394) only
when the backend it goes to declared `in_memory_tmp`; to any other agent the
same runner goes without it.

A new backend capability gets a new version too: drop it in
`ObservedBackend::for_protocol` below that version.

A new sample field gets a new version: drop it in
`ObservedSample::for_protocol` below that version, and list it in the
exhaustive check in `crates/gridops-core/tests/fleet_protocol_versions.rs`,
which fails to compile until it is. A field of the handshake request itself can't
be gated this way, since the handshake is what settles the version: an older
server refuses one it doesn't know, so a new handshake field needs that
server deployed first, and the compat check in [Releasing](releasing.md#deploy-the-api-before-agents) proves it.

## Limits

Defaults, as accepted by `ProtocolLimits`. Operators may lower any value but
can't exceed the hard cap. Heartbeat must be below stale, stale below
offline, and the start grant can't exceed local authority.

```json fleet-limits
{
  "json_bytes": 1048576,
  "event_batch_items": 100,
  "event_batch_bytes": 262144,
  "chunk_bytes": 262144,
  "poll_ms": 25000,
  "pending_commands": 100,
  "page_size": 25,
  "command_attempts": 10,
  "log_spool_bytes": 268435456,
  "enrollment_ms": 600000,
  "autoapproval_ms": 600000,
  "preparation_ms": 1200000,
  "start_ms": 60000,
  "authority_ms": 90000,
  "heartbeat_ms": 15000,
  "stale_ms": 45000,
  "offline_ms": 90000
}
```

| Limit | Default | Hard cap |
|---|---|---|
| JSON request body | 1 MiB | 2 MiB |
| Event batch | 100 items / 256 KiB | same |
| Log or artifact chunk | 256 KiB | same |
| Command long poll | 25 s | 25 s |
| Pending commands per host | 100 | 1,000 |
| Page size | 25 | 100 |
| Local log spool | 256 MiB | 2 GiB |
| Enrollment code lifetime | 10 min | 1 h (at least 1 min) |
| Start grant | 60 s | 60 s |
| Local authority without contact | 90 s | 90 s |
| Heartbeat / stale / offline | 15 s / 45 s / 90 s | same |

## Inventory snapshot retention

Every inventory report an agent submits is kept as a snapshot. GridOps reads
only a session's current snapshot, so the reconciler deletes older ones during
its retention cleanup on each pass.

- **Setting:** `inventorySnapshotRetentionDays` in the system settings
  (`GET`/`PUT /api/v1/settings`). It defaults to **7** days, and a save accepts
  **1 to 3,650**; anything else answers 400. The field is optional in a `PUT`:
  left out, the stored value stays as it is. The settings page doesn't show it
  yet, so set it through the API.
- **What goes:** a snapshot received more than that many days ago, unless it
  is the current snapshot of a session that has not ended. The current
  snapshot of an ended session is deleted like any other once it is old
  enough.
- **How:** in batches of 500 rows, one short write each, with a 25 ms pause
  between batches so agent requests get the database in between. A pass
  deletes at most 20,000 rows; anything left over goes on the next pass.
- **Disk:** SQLite reuses the freed space, so the database stops growing, but
  the file does not shrink. GridOps never runs `VACUUM` itself.

## Domain relationships

- A **host** is one physical or virtual machine running the agent. It has an
  epoch that changes on re-enrollment or recovery; commands from an older
  epoch are refused.
- A new enrollment always starts `pending`. If another approved, unretired
  host reports the same hardware fingerprint, the host read sets
  `duplicateHardware: true` for the approver, and `duplicateHardwareOf` lists
  up to five of those other hosts the reader may see (`id` and `name`), so the
  stale record is easy to tell from the live one. It's a hint only: a
  fingerprint never proves identity, and replacing a host goes through
  explicit recovery. To drop the stale record, retire it and then delete it.
- A host exposes **backends** (Docker, Tart, native) and **resource
  domains**. Domains form a tree under one root domain, so Docker, Tart and
  native work on the same machine share one physical budget.
- **Samples** are inclusive measurements of a domain. A sample is "current"
  only for the live session and when received less than 45 s ago.
- **Events** are append-only. Host retirement, deletion and credential
  rotation keep history and foreign keys intact.
- A placement that fails records a `placement_failed` event on its host. Its
  detail holds a stable `reason`, a short `message` and the numbers behind it
  (such as `elapsed_ms` and `allowed_ms`), and its runner's `failure_reason`
  carries the same message. The reasons are `agent_reported`,
  `agent_outcome_unknown`, `prepare_deadline_expired`, `start_deadline_expired`,
  `agent_session_lost`, `host_epoch_changed`, `runner_removed_before_start`,
  `operator_released`, `registration_timed_out` and `unknown`. The host detail
  read summarises them as `failedPlacementsLastHour` and
  `recentPlacementFailures` (the last 24 hours, grouped by reason). Only failures after the release that added this are
  recorded; earlier failed placements have no event.
- A prepared runner that cannot be registered upstream and started within 10
  minutes gives up its placement, which fails with `registration_timed_out`:
  its message carries the last attempt's error, `elapsed_ms` and
  `allowed_ms` hold the numbers, and its capacity is released. The pool then
  replaces the runner, and any registration already made upstream is removed
  with it. The first attempt is made within about a second of the prepare's
  result; after a failed attempt the reconciler waits 15 seconds before the
  next, and also retries on every pass (about every 30 seconds).
- An idle fleet runner gives up its place for waiting work only when it is
  idle for certain (#405). While a machine has no room, a runner of a GitHub
  pool may be removed so that a queued start request can take its place, and
  only when all of this holds:
  - GitHub has shown it online and not busy for 2 minutes in a row, as the
    reconciler's passes saw it; the time it needed to connect does not count.
    A runner GitHub shows offline (or does not know, a 404) is only removed
    once it has run for 10 minutes without having connected and the
    reconciler has seen it so for 2 minutes. A runner without a GitHub id is
    looked up by name. A restart of the reconciler restarts the wait. GridOps
    asks GitHub about at most 8 runners per pool and pass, about one runner
    at most once a minute, and waits at most 10 seconds for the answers, plus
    at most 3 seconds to find out whether GitHub works when one fails;
    any error keeps the runner, and one that lasts 10 minutes while GitHub
    answers other questions ends its place counting as room for a run
    ([details](per-run-runners.md#what-the-pool-setting-does), #434);
  - no open job names it (by runner name, GitHub runner id or current job)
    and no queued job that it can take waits in a repository it serves (for
    an organization's runner: any repository of the organization). A job held
    for an approval, one that asks only for a GitHub-hosted label, one that
    asks for an architecture other than the runner's own (`x64`, `arm64`), and
    one that asks for its own run's label ([Per-run
    runners](#per-run-runners)) do not keep it.

  While a run waits for a runner of its own, a queued job keeps every runner that
  could take it only for its first 2 minutes in the queue, counted from when
  GridOps learned that it is queued. After that one idle runner stays for each
  such job, and the others may make room for the run. The one that stays is one
  GitHub showed online and not busy in the last 5 minutes. A runner GitHub shows offline
  doesn't stay for such a job, and goes by the limits above. So GitHub is asked
  about the runners that stay as well, after those that may go. A job queued for
  longer that GitHub hands out at just that moment can lose its runner. See
  [Runners for one workflow run](per-run-runners.md#what-the-pool-setting-does).

  A runner GitHub has given no answer about for 10 minutes goes by another proof:
  GitHub removes its registration, which it refuses while the runner has a job
  ([details](per-run-runners.md#what-the-pool-setting-does), #434).

  A runner registered for one run is never removed this way. In a pool at its
  maximum a runner may also have to make room for a run; the same rule holds
  then, and GitHub is asked the same question, within the same limits.

  The removal is claimed in the database again after GitHub answers, so a job
  that arrived meanwhile keeps the runner. GitLab and Bitbucket fleet runners
  are decided from the database alone, as before.
- Commands go to the agent earliest deadline first, then oldest, one at a
  time; a machine holds at most `maxPendingPrepares` runners prepared but not
  yet started (1 unless set with its budget), and a runner beyond it waits
  with the queue reason `machines_busy_preparing`. One that the only machine with
  room can't have, since that is [kept for a larger
  runner](#runners-that-need-more-room-than-comes-free-at-once), waits with
  `machine_held_for_a_larger_request`. A pending command whose
  deadline comes before it can be delivered is cancelled and records a
  `fleet.command.undelivered` event on its host, with `kind`,
  `placement_id`, `allowed_ms`, `elapsed_ms` and `delivery_margin_ms` in its
  detail; the host's event feed shows it as a command change. See
  [How a machine takes its work](fleet-agent.md#how-a-machine-takes-its-work).
- A runner whose placement failed to start is started again as a new runner
  (new name, new registration), placed with the machines its earlier attempts
  failed on tried last. That is only done once nothing of the failed
  placement can run on its machine: it is `failed` (never `uncertain`), its
  local absence and delayed-start exclusion are proven, its capacity is
  released and its prepare and start commands are settled. A runner gets at
  most three placements, and only failures the machine could have caused are
  retried (not `runner_removed_before_start`, `operator_released`,
  `registration_timed_out`, `unknown`, or an agent-reported `configuration`,
  `unsupported` or `cancelled` code).
  Each retry records a `placement_retried` event on the machine where the
  start failed; its detail holds `attempt`, `max_attempts`, `failure_reason`,
  `retry_runner_id`, `retry_operation_id`, `avoided_host_ids` and a `message`.
- A machine that failed three starts in the last 15 minutes, with no
  successful start since, takes no new runners. The host read carries this as
  `startGate` (`null` when the machine takes new runners) with `failures`,
  `windowMinutes`, `since` (the oldest failure counted), `until` (when it is
  reconsidered if nothing else changes) and `message`, for example "Not
  accepting new runners: 3 start failures in the last 15 minutes." A start
  or prepare that a restart of GridOps itself broke off doesn't count: its
  `placement_failed` event carries `server_restarted: true`. It is retried
  like any other. This needs a machine that was in contact until GridOps
  stopped; what it loses after it is back counts as usual. A start
  that succeeds on the machine lifts it at once. So does an operator, once
  they have fixed the cause, with `POST /api/v1/fleet/hosts/{host_id}/start-gate/lift`
  (`fleet:operate`, no body). It answers `200` with `status` `lifted` and the
  machine's new read in `item`, or `status` `not_gated` (and nothing changed
  or recorded) when the machine had no gate. A lift records a
  `fleet.host.start_gate_lifted` audit entry and event naming who lifted it
  and when (`start_gate_lifted` in the machine's events), and leaves the
  lifecycle and policy revision alone. The gate treats the latest lift like a
  successful start: only failures after it count, so three new failures set
  the machine aside again. The host read, the overview alert, admission and
  release pre-flight see the lift at once; fleet health's `start-gate:<host>`
  warning goes when health is next computed (its answer is cached for up to
  30 s). It only leaves the machine
  out of new placements: its lifecycle, its running jobs and everything else
  stay as they are. A runner that waits because every machine that could
  take it is set aside this way shows the queue reason
  `machines_failing_starts`. For system administrators, the overview
  (`GET /api/v1/overview`) also lists one `warning` alert in `slo.alerts` per
  approved, unretired machine set aside this way, titled with the machine's
  name, with `detail` set to the gate's `message`, `until` as above and
  `href` `/fleet/machines/<id>`; the alert goes once the gate lifts.

### When an idle runner is removed

GridOps can learn of a job after GitHub gave it to a runner. So an idle GitHub
runner that a pool can do without goes only once GitHub proves that it has no job:
GitHub removes its registration, which it refuses while a job runs, or no longer
lists the runner. If GitHub says that it is running a job, it stays and is shown
busy. After any other answer, or none in time, it stays, and the next pass asks again,
about other runners first (#452).

| Why it is to go | How long GitHub's errors keep it |
| --- | --- |
| The pool shrinks or has changed, its runners move to another repository, or the runner's own run is over | Until GitHub answers. After 10 minutes the event `runner.removal_unconfirmed` names it. If the app has lost access, or GitHub never removes the registration (#448), delete the runner by hand |
| The pool is paused, or the built-in runner host is off | 10 minutes, then it goes with the event `runner.removed_unconfirmed`, unless an open job names it. GitHub has been asked about it by then, so with many runners and a GitHub that hangs it can take a few minutes more. A restart or a resumed pool begins the time again |
| Somebody deletes or rebuilds the runner, or deletes its pool | Not at all. A pool with runners on machines can only be deleted once they have stopped: pause it, and they stop within the time above |
| It failed, or has neither a container nor a place on a machine | Not at all |

GitHub has 10 seconds for one runner, 3 once it has not answered in time, and 20 for
all of a pass; trying again the registrations of runners that are gone takes at most
about 20 more. The API's pool actions wait 5 seconds, and leave the other GitHub
runners to the reconciler after the first one without an answer.

## Exclusive pools

Every Linux runner carries the catch-all label `self-hosted-linux` (macOS
runners carry `self-hosted-macos`), and a job that asks for it matches any
pool on that platform. Pinning alone therefore cannot reserve a pool for a
class of jobs: GitHub hands a `self-hosted-linux` job to any idle runner of
the pinned pool, and when the main pool is saturated its queued jobs pass to
the next compatible pool, which scales up for them.

`PUT /api/v1/fleet/pools/{pool_id}/profile` takes an optional boolean
`exclusiveLabels` (default off):

- **left out**: the pool keeps its setting. The web form sends none;
- **`true`**: the pool's runners register without the catch-all label (they
  still carry `self-hosted`, the OS, the architecture and the pool's own
  labels), and queue ownership matches the pool only on those labels. A job
  that asks for `self-hosted-linux` never goes to it;
- **`false`**: the pool takes the catch-all label again.

`GET` (and the `PUT` response) returns it as `exclusiveLabels`. The setting
applies to runners started after the save; a runner already registered keeps
the labels it has until it is replaced. To use the pool, a workflow asks for
one of its own labels (the pool's name is always one).

## In-memory `/tmp`

A runner container's `/tmp` is on the machine's disk, so the throwaway
repositories, databases and folders a test suite makes there are written to
it. A pool can keep `/tmp` in memory instead.

`PUT /api/v1/fleet/pools/{pool_id}/profile` takes an optional boolean
`inMemoryTmp` (default off):

- **left out**: the pool keeps its setting;
- **`true`**: each Docker runner the pool starts on a fleet machine gets a
  `/tmp` in memory (`--tmpfs
  /tmp:rw,nosuid,nodev,exec,mode=1777,size=<inMemoryTmpMib>m`);
- **`false`**: the pool's runners are created as before, with `/tmp` on disk.

The optional integer `inMemoryTmpMib` is the most that `/tmp` may hold, in MiB
(#502). Left out, the pool keeps its size, also while the setting is off; a
pool that never set one has 1024.

`GET` (and the `PUT` response) returns both. They apply to runners placed
after the save. The audit entry `fleet.pool.profile_saved` records what the
save sent, `null` for one it left out. In the web app they are in the pool's
settings, under **Fleet execution**: **In-memory /tmp** and **/tmp size**.

What is in `/tmp` counts toward the runner's own memory limit, so the pool's
jobs need room for it. `/tmp` may take at most half of that limit: a save that
leaves the setting on with a size over half of `memoryMib` is refused with
`invalid_request`, its details naming the field `inMemoryTmpMib`, also when the
save only lowers the memory. With the default size the pool needs a `memoryMib`
of at least 2048. A size of 0 is always refused. A job that fills `/tmp` gets
"No space left on device" there. A job whose processes and `/tmp` together
exceed the limit can still be killed for memory.

It needs a machine whose agent has this feature. An older agent's runners
start with `/tmp` on disk, and so do native and Tart runners and the runners
of the built-in host. See
[In-memory `/tmp`](fleet-agent.md#in-memory-tmp) for what it means on the
machine and what to do before a rollback. The size needs no newer agent than
the setting itself.

## Automatic limit

A pool's maximum can be a number someone sets, or GridOps can set it from
the places on the pool's machines. `GET /api/v1/fleet/pools/{pool_id}/capacity`
shows which:

    {"minCount": 0, "desiredCount": 1, "maxCount": 20, "automatic": true,
     "machines": [{"hostId": "...", "name": "one", "places": 10},
                  {"hostId": "...", "name": "two", "places": 10}],
     "runnersWithoutPlace": 0}

`PUT` on the same path takes either `maxCount` (a fixed maximum, as before) or
`"automatic": true` without `maxCount`. A pool needs a fleet platform for it.

- A machine's places are the smallest of its budget divided by what one runner
  of the pool reserves, rounded down, over CPU, memory and disk. A reservation
  of 0 does not count.
- `machines` holds the active machines the pool may use, those with
  the grants its platforms need. One that is paused,
  draining, in maintenance or retired is not in it.
- `runnersWithoutPlace` counts the runners the pool has that take none of these
  places: those on a machine that is not in `machines`, such as one that drains,
  and those a machine has beyond its places since its budget fell. An automatic
  maximum is the places plus these runners. It falls runner by runner as they
  end, so a place that comes free on another machine gets its next runner.
- The maximum follows at once when a machine changes its state, budget,
  runtimes or grants and when the pool is saved, and within one pass after any
  other change, such as a new machine.
- A late heartbeat, pressure on a machine and the runners within its places
  don't change it.
- Pools that share a machine each count all its places. Together they never
  take more than its budget.
- It is never below the pool's minimum, nor below 1, also while no machine is
  active, and never above 100, the most the pool's form takes, runners without a place included.
- Only machines count. A pool that also starts runners on the built-in host
  counts those against the same maximum, so give it a fixed one.
- The desired count stays when the maximum falls below it, and applies again
  once the machines are back.
- The pool's form still sends a maximum. For an automatic pool it is ignored.

### Empty places while jobs wait

The same `GET` has `emptyPlaces`, for pools with a fixed maximum too:

    {"waitingJobs": 11,
     "machines": [{"hostId": "...", "name": "one", "places": 4,
                   "since": 1766613420000, "cause": "limit_too_low"}]}

A machine is listed when at least one of its places has stood empty for two
minutes while a job of the pool lacked only a runner. `places` is how many were
empty all through the last two minutes, `since` when that began: at most an hour
ago, and never before the oldest waiting job or the last change someone made to
the pool or its machines. Fleet health has the same as the concern
`empty-places:<pool>`. `emptyPlaces` is `null` when it could not be read, which
is not the same as no empty places.

Places on a machine that is [kept for a larger
runner](#runners-that-need-more-room-than-comes-free-at-once) are counted like any
others, usually as `slow_refill`. They are empty on purpose, until that runner is placed.

Runners that are being started, or are ready and have no job yet, count for the
oldest waiting jobs, so `machines` stays empty while every job has one on its
way. A machine that was away counts from its return. The end of pressure has no
such record: right after it, `since` can reach back into the time under pressure.

| `cause` | Meaning |
| --- | --- |
| `limit_too_low` | The pool is at its maximum, or one runner per machine short of it |
| `slow_refill` | None of the other causes, but the places are not filled fast enough |
| `provisioning_paused` | New runners are paused for all pools in Settings |
| `not_active` | The machine is paused, draining or in maintenance |
| `no_heartbeat` | No heartbeat for 45 seconds |
| `unconfirmed_runner` | A runner on it couldn't be confirmed, so it takes no new ones |
| `failed_starts` | Too many runner starts failed there |
| `not_ready` | It is under pressure or quarantined, its inventory or authority is out of date, or its runtime isn't ready |

### Places held by runners GitHub gives no answer about

The same `GET` has `silentRunners`, for every pool:

    {"places": 1, "since": 1766613420000}

`places` is how many idle runners of the pool keep a place on a machine although
GitHub gives no answer about them, one place for each runner. `since` is when the
earliest of them was marked so (`runner.github_unanswered_limit` in the pool's
Events), in milliseconds, and `null` when there is none. A runner that has a job,
whose place is released, or that GitHub has answered about since
(`runner.github_answered`) doesn't count. `silentRunners` is `null` when it could
not be read, which is not the same as no such runner. The answer to `PUT` doesn't
have it.

It is about GitHub's silence, not a machine's: a machine that sends no heartbeat
is [something else](per-run-runners.md#runners-on-machines-that-say-nothing). The
number changes no limit, and GridOps removes no runner for it. See
[Clear a runner GitHub gives no answer about](per-run-runners.md#clear-a-runner-github-gives-no-answer-about)
for what to do. In `GET /api/v1/runners` such a runner has `unansweredPlaceHeld`
`true` and its own mark's time as `unansweredSince`; the others have `false` and
`null`.

### Rollback

Before a rollback to a GridOps from before this setting, give every such pool a
fixed maximum. An older version does not know the stored setting and places no
runner for a pool that has it on.

## First on shared machines

Pools that share a machine take turns for a place that comes free there: every
pool's first waiting runner comes before any pool's second, the oldest first. A
short merge job can so wait behind long pull request jobs. One pool, such as
the one for merge queue runs, can go first instead.

`PUT /api/v1/fleet/pools/{pool_id}/profile` takes an optional boolean
`firstOnSharedMachines` (default off):

- **left out**: the pool keeps its setting. The web form sends none;
- **`true`**: on every fleet machine the pool may use, its waiting runners are
  placed before those of the pools that have it off. Several pools may have it
  on; they take turns among themselves;
- **`false`**: the pool takes turns with the others. With no pool on, the order
  is the one above.

`GET` (and the `PUT` response) returns it as `firstOnSharedMachines`, and the
audit entry `fleet.pool.profile_saved` records it. It applies at once, also to
runners that wait already, and replaces no runner. Send each platform with the
`id` that `GET` shows: one without an `id` is saved as a new platform, and the
runners that wait for the old one are asked for again.

- Nothing that runs is stopped, and an idle runner of another pool keeps its
  place.
- A place that comes free while GridOps goes through the waiting runners goes to
  the pool too: its waiting runners are tried again right before one of another
  pool takes a place.
- No place is held empty. When the pool has nothing waiting, is at its maximum
  or needs more room than came free, the other pools get the place. Only a platform
  that has waited an hour for room [has a machine
  held](#runners-that-need-more-room-than-comes-free-at-once), whichever pool it is in.
- The other pools don't starve: the pool takes no more than its own maximum, and
  a platform of another pool that got no place for about 50 to 60 minutes gets
  the next one that suits it. That turn is one try, for the platform's oldest
  request; a start that fails uses it up too.
- A pool that starts on the built-in host too, or whose circuit is open, is served
  by the full pass only. While it is short of runners, the pools after it leave
  its machines to that pass, so they may wait for the next one.
- Within a pool the order stays as it was.
- It does not decide which pool a job counts against; that is
  [choose first and choose last](#choose-first-and-choose-last-pools).

Before a rollback to a GridOps from before this setting, switch it off on every
pool. An older version does not know the stored setting and places no runner for
a pool that has it on.

## Runners that need more room than comes free at once

On a full machine room comes back one runner at a time. A runner that needs the
room of several would wait for as long as smaller ones take each place first. So
it has a bound: **once a platform of a pool has waited an hour for room, one
machine is held for it, and takes no runner of another platform until one of the
waiting platform's is placed.** There is nothing to switch on (#477).

- The wait begins when a machine that could run the platform's runner has no room
  for it, and ends with the platform's next placement, on any machine. A request
  is given up after ten minutes and made anew; the wait goes on. If nobody asks
  for 30 minutes, it is forgotten.
- After the hour the platform's requests are tried before all others. If none
  fits, the held machine is the one that lacks the least of the CPU, memory and
  disk needed. Its free room only grows, so the runner is placed after an hour
  plus the time until enough of that machine's runners have ended. If another
  machine comes closer, that one is held instead.
- At most one machine of the whole fleet is held at a time, for the platform that
  has waited longest. The next one has its turn after it. A platform that no
  machine could take is passed over: its pool is paused or at its maximum, or the
  runner is larger than any machine without its persistent runners.
- Runners that run are not stopped. All other machines take runners as before. A
  runner that only the held machine has room for waits with the queue reason
  `machine_held_for_a_larger_request`.
- The room left empty is less than one runner of the waiting platform. Only when
  the machine has room, but still prepares an earlier runner, is it more, until
  that prepare ends.
- When the platform's request is given up, the machine stays held for up to five
  minutes, so that the room is still there when the pool asks again.
- Fix sandboxes are not runners of a pool. They may use the held machine, and the
  waiting runner then also waits for them to end.
- An idle runner on the held machine gives its room back only after its next job
  or its idle limit.
- When GridOps [picks a pool for a job](#choose-first-and-choose-last-pools), room
  on the held machine counts as free. So a job can go to a pool pinned to that
  machine and wait there, while another pool has room.

## Choose-first and choose-last pools

When several pools can run the same job (they serve its repository and carry
its labels), GridOps picks among them in a fixed order. By default the oldest
pool wins, so a newer pool with the same labels only gets work once the
older one is at its maximum. Two switches on a pool's form, in its
Autoscaling section, change that:

- **Choose first** (`chooseFirst`): the pool takes work before every pool
  that is not marked Choose first.
- **Choose last** (`chooseLast`): the pool takes only the overflow, the jobs
  no other compatible pool has room for.

A pool has room up to its maximum. A pool pinned to certain machines has no more
room than those machines have now, at its CPU, memory and disk per runner: when
they are full, or some are offline, its next job goes to the next pool, even below
the pool's maximum. If no pool has room, the job waits in the first pinned pool below
its maximum for a machine. A pool with several platforms counts, for each job, the machines
of the platforms that run it. A runner started for one run is room for that run's jobs
only. The room of a runner that is leaving stays its pool's until
the machine gives it back. Pools that share a machine each count its free room
until one of their runners is placed there. Fleet health names a pinned pool whose maximum is more than its
machines can hold.

Both default to off, and a pool with both off behaves as before. A pool
can't be both; several pools may share either one.

On `POST /api/v1/runner-pools` both are optional booleans, `false` when left
out. On `PUT /api/v1/runner-pools/{pool_id}` they are optional too, and a
field left out keeps the pool's stored value, so a script written before
these fields never clears them. Both are checked as they will be stored: a
body that would leave a pool both Choose first and Choose last, for example
`{"chooseLast": true}` on a pool that is Choose first, is refused with
`400 {"error": "A pool can't be both Choose first and Choose last."}` and
changes nothing. `GET` of a pool and each item of the pool list return
`chooseFirst` and `chooseLast`. The `runner_pool.created` and
`runner_pool.updated` audits record the values the pool was left with.
Changing only these two does not replace the pool's runners
(`rollingReplacement` is `false` and `configurationVersion` is unchanged).

With a `pools:manage` token, read the pool, change the field and send it
back (see `docs/fleet-automation.md`, "Manage runner pools"), or send the
form's body with only the field you mean to change among these two.

### The order

Every place that picks among compatible pools uses three tiers: Choose-first
pools, then unmarked pools, then Choose-last pools. Within a tier the order
is as before: a repository pool before an organization pool (in queue
ownership and the webhook), then the oldest pool. This applies to:

- which pool a queued job counts against (queue ownership, GitHub and
  GitLab), which decides which pool scales up for it and keeps a pool from
  scaling down while it owns queued work. A job goes to the first pool in
  the order with room (`maxCount` less its busy runners), so an unmarked
  pool gets a job only when every Choose-first pool that could run it is
  full, and a Choose-last pool only when the unmarked ones are too;
- which pool a queued-job webhook raises;
- the order of the reconciler's pass over the pools.

In a pool with its [per-run setting](#per-run-runners) on, a job counts against
the pool in the order the pool serves runs, not only by age.

### Choose-last pools drain first

GitHub, not GridOps, decides which online runner takes a job: any idle
runner with matching labels may take it. Ordering scale-up is therefore not
enough while a Choose-last pool keeps idle runners online, because GitHub
would hand them work a Choose-first pool should get. So a Choose-last pool
scales down differently:

- once its idle delay has passed, it lowers its target to its own demand,
  the larger of its minimum and its busy runners plus the queued jobs it
  owns (times its runners per queued job), even while one of its runners is
  busy or a job is queued for it. Its idle runners beyond that are removed;
  busy runners are never stopped;
- the idle delay is measured from the pool's latest runner activity (a
  runner taking or finishing a job), so a Choose-last pool that keeps taking
  jobs drains at the first quiet period as long as its idle delay, not in
  the middle of the load;
- this happens whether or not a Choose-first pool overlaps it at that
  moment. When overflow is queued again, it is owned by the Choose-last
  pool only if no pool above it has room, and the pool scales up for it.

Unmarked and Choose-first pools scale down as before: only when no runner
is busy and nothing is queued for them.

Fleet admission (which pool's runner starts next on a shared machine) is not
pool choice and is unchanged: it shares machine capacity among pools that
already own work, so a Choose-first pool cannot starve the others there.

## Per-run runners

`perRunRunners` (boolean, `false` unless set) is a pool's setting for jobs that
ask for `<pool label>--run-<run id>`, whose runners are registered for that one
run: with it on, the pool serves runs in order, the merge queue's and those
past `priorityWaitMinutes` first, then the longest-waiting, and removes a run's
idle runners once the run has no job waiting. With it off such jobs still get
their runners, in the order they were queued. Either way the pool needs
`autoscalingEnabled`: a pool in manual mode starts no runner for them.

The setting needs ephemeral runners. A `POST` or `PUT` of a pool that would
have it on together with a persistent `mode`, its own or that of a machine
platform that is on, answers `400` with the reason in `error`. So does `PUT
/api/v1/fleet/pools/{pool_id}/profile` with `mode` `persistent` and `enabled`
`true` while the pool has the setting on: `invalid_request`, with the reason in
`message`. A pool that already has both can still be saved.

`desiredCount`, here and in the pool action `scale`, means the pool's plain
runners. Runners for one run are never counted in it; all of a pool's runners
together stay within `maxCount`. A `reconcile` or `scale` that finds the last
place taken by a pass of the reconciler in the same moment answers `409`.

`POST /api/v1/runner-pools` takes it (default `false`), and so does `PUT
/api/v1/runner-pools/{pool_id}`, where a body that leaves it out keeps the
stored value. `GET` of a pool and each item of the pool list return it, and the
`runner_pool.created` and `runner_pool.updated` audits record it. Changing it
does not replace the pool's runners. Turn it on for every pool that carries the
label before any workflow asks for one: [Runners for one workflow
run](per-run-runners.md) has the steps, the way back and what a waiting job
means.
