# GridOps

[![GridOps — Self-hosted GitHub Actions runner control plane](public/social-preview.jpg)](https://github.com/Performant-Labs/gridops)

[![CI](https://github.com/Performant-Labs/gridops/actions/workflows/ci.yml/badge.svg)](https://github.com/Performant-Labs/gridops/actions/workflows/ci.yml)

GridOps is a self-hosted control plane for GitHub Actions and GitLab CI runners. Connect a GitHub App, select repositories or organizations, and operate isolated Linux container or macOS virtual-machine runner pools from one interface.

## Capabilities

- GitHub App OAuth, installations, encrypted user tokens, and short-lived installation tokens
- Multi-repository and organization-scoped pools that can share capacity across multiple runner providers
- Ephemeral and persistent Docker runners with labels, CPU, memory, PID, and capability limits
- Ephemeral Apple Silicon macOS runners in copy-on-write Tart virtual machines
- GitLab CI runners for gitlab.com or self-managed GitLab projects and groups: one-job Docker and Tart runners created and deleted through the GitLab API, scaled from the Job webhook or a pending-jobs poll ([docs/gitlab-runners.md](docs/gitlab-runners.md))
- Editable pool configuration with generation-tracked, busy-safe rolling runner replacement
- Provision, scale, reconcile, pause, resume, stop, restart, rebuild, drain, and delete controls
- Queue-driven autoscaling and idle scale-down
- Host-wide CPU, memory, runner-count, disk, and log-storage guardrails with capacity leases
- Provisioning backoff, per-pool circuit breaking, and a global provisioning pause
- Minute-level available, busy, and queued capacity history with 24-hour, 7-day, and 30-day views
- A fleet health page that scores the fleet and each machine, says what each number costs and lists what needs attention ([docs/fleet-health.md](docs/fleet-health.md))
- Workflow runs, jobs, cancellation, reruns, downloadable logs, and runner log streaming
- Webhook-driven updates plus installation-token polling for localhost and webhook-outage recovery
- Signed, idempotent GitHub webhooks, acknowledged first and processed in the background, with automatic and manual retry and audit history ([docs/webhooks.md](docs/webhooks.md))
- SQLite WAL persistence, retention policy, and consistent downloadable backups
- A continuously running reconciler that repairs desired versus actual runner state
- A fix agent that diagnoses failed jobs in an isolated sandbox and opens a draft pull request with the fix, using a ChatGPT or Claude subscription or an OpenAI, Anthropic, or OpenRouter API key ([docs/fix-agent.md](docs/fix-agent.md))

## Architecture

- TanStack Router, React 19, Tailwind CSS 4, and shadcn-style UI components in the browser
- Rust/Axum control-plane API
- Rust/SQLx with SQLite migrations
- Rust/Bollard runner manager as the only service with Docker socket access and the provider gateway
- Authenticated native macOS agent for Tart VM lifecycle, capacity, and clean job-log streaming
- Rust background reconciler
- Axum serves the compiled client, same-origin API, and OAuth traffic; Traefik handles private ingress and TLS

TypeScript is confined to the browser application. All authentication, GitHub credentials, persistence, webhooks, runner orchestration, Docker access, and reconciliation live in Rust.

## GitHub App setup

Create a GitHub App with these repository permissions:

- Actions: read and write
- Administration: read and write
- Contents: read and write (fix agent)
- Metadata: read-only
- Pull requests: read and write (fix agent)

For organization-scoped pools, grant organization self-hosted runners read and write access. Subscribe to `workflow_job` and `workflow_run`; GitHub Apps receive `installation`, `installation_repositories`, and `github_app_authorization` automatically, so those events must not be included in a manifest's `default_events`. Enable expiring user access tokens.

Grant organization members read access as well. GridOps uses that permission to distinguish organization owners, who may manage runner infrastructure, from members with read-only visibility.

Restrict who may sign in with `GRIDOPS_ALLOWED_ORGS`, a comma-separated list of organization logins. After GitHub authenticates a user, GridOps requires an active membership (not a pending invitation) in at least one listed organization, checked with the user's own token against `GET /user/memberships/orgs/{org}`, before it creates a user or session. The check fails closed: a GitHub error denies sign-in. An existing user who has left the organization is refused at the next sign-in and their sessions are revoked. With the variable empty, sign-in is open to any GitHub account only when `GRIDOPS_BASE_URL` is loopback (local development); on any other origin an empty list refuses every sign-in, so set it before exposing GridOps publicly.

Configure:

- Callback URL: `${GRIDOPS_BASE_URL}/auth/github/callback`
- Webhook URL: `${GRIDOPS_BASE_URL}/api/webhooks/github`

After signing in, Settings can launch GitHub's App-manifest flow with the exact permissions and webhook events GridOps needs. GitHub returns the App ID, private key, OAuth credentials, slug, and webhook secret directly to GridOps; they are authenticated-encrypted in SQLite and become active without a restart. GridOps then reauthorizes with the newly-created App and sends completed installations through the same state-verified OAuth flow before synchronizing their repositories. Environment values remain supported as bootstrap or deployment-managed overrides.

For localhost development the generated manifest leaves webhook delivery disabled because GitHub cannot reach a loopback URL. Set `GRIDOPS_BASE_URL` to a public HTTPS origin before enabling deliveries. For a private HTTPS origin reachable only through Tailscale or another VPN, set `GRIDOPS_GITHUB_WEBHOOK_ACTIVE=false`; installation-token polling continues to synchronize workflow runs and jobs without inbound GitHub delivery. OAuth, App credentials, and runner control continue to work in both modes.

## Install

Run the control plane from the published images. Download the release's
compose file and settings template:

```sh
curl -fsSLO https://github.com/Performant-Labs/gridops/releases/latest/download/compose.release.yaml
curl -fsSL -o .env https://github.com/Performant-Labs/gridops/releases/latest/download/env.example
# Fill the required values in .env, then:
docker compose -f compose.release.yaml up -d
```

To add a machine, open **Machines → Add machine** and run the one-line
installer it shows. The installer fetches the host agent built for the
machine's OS and architecture, and it matches your GridOps version. See
[docs/fleet-agent.md](docs/fleet-agent.md), and
[docs/releasing.md](docs/releasing.md) for how releases are made.

## Run from source

```sh
cp .env.example .env
# Fill the required values, then build with the build number and start:
eval "$(scripts/build-info.sh --export)"
docker compose up --build -d
```

Every build carries a build number (the commit count), shown in the bar at the top of the UI, in `GET /api/health` and in `gridops-host-agent --version`; the Docker build stops without one. See [docs/releasing.md](docs/releasing.md#version-and-build-number).

Open `http://localhost:3000`. For a different public origin, set `GRIDOPS_BASE_URL` and configure the same URL in the GitHub App.

Fleet enrollment requires HTTPS at that origin. Local development can explicitly enable `GRIDOPS_FLEET_ALLOW_LOOPBACK_HTTP=true` (included in `.env.example`); this permits only `localhost` or a literal loopback address. Set it to `false` for remote deployments. The base URL cannot include credentials, a query, or a fragment.

The published API/UI port binds to `127.0.0.1` by default. Set `GRIDOPS_BIND_ADDRESS` explicitly only when direct host exposure is intended; reverse-proxy deployments should attach `api` to an ingress network instead.

For local credentials already stored in `.env.local`:

```sh
eval "$(scripts/build-info.sh --export)"
GRIDOPS_ENV_FILE=.env.local docker compose --env-file .env.local up --build
```

Only `manager` receives `/var/run/docker.sock`. Runner containers do not receive it. The API and reconciler share the `gridops-data` volume for SQLite and retained logs.

The manager is the authoritative capacity boundary. Before GitHub runner credentials are issued, the API or reconciler reserves a short-lived capacity lease; container creation consumes that lease and revalidates the configured runner network and disk watermark. By default runners may use 95% of the Docker host's CPU and memory, GridOps stops admitting runners below 10 GB of free disk (10% of the disk on disks under 100 GB), limits runner logs to five 20 MB files, and derives a global runner count from a 2 CPU / 2 GB runner shape. Set the CPU and memory budget under **Settings → Runner host → Budget**; the `GRIDOPS_RUNNER_*` values from `.env.example` are only the fallback for a figure not set there. Override the `GRIDOPS_MIN_FREE_DISK_*` values when the Docker host has a deliberately different envelope. To keep CI work off the host GridOps runs on, turn the built-in runner host off on the same page ([docs/fleet-agent.md](docs/fleet-agent.md)).

Apple Silicon hosts may additionally run ephemeral macOS pools through Tart. The provider is optional and remains disabled unless both its URL and bearer token are configured. See [docs/macos-runners.md](docs/macos-runners.md) for image preparation, native-agent installation, isolation, and capacity limits.

## Known issues

Last reviewed for v0.2.0. What changed in each release is in the
[changelog](CHANGELOG.md).

- The runner host built into GridOps and fleet machines have separate budgets
  that draw on the same hardware if the host is both. Keep the sum within what
  you want GridOps to use; both budgets are now set in GridOps, and the
  built-in host can be turned off under **Settings → Runner host**
  ([#60](https://github.com/Performant-Labs/gridops/issues/60)).
- API tokens are not rate limited
  ([#19](https://github.com/Performant-Labs/gridops/issues/19)).
- Releases from this repository publish the Linux x64 agent, the macOS agents
  and `install.sh`. The container images, `compose.release.yaml` and
  `env.example` are built only when the repository variable `RELEASE_IMAGES`
  is `true`, and the Linux arm64 agent only when `RELEASE_LINUX_ARM64` is
  `true` ([#80](https://github.com/Performant-Labs/gridops/issues/80)). No
  release has published the images yet, so until one does, the download links
  in [Install](#install) return 404; [run from source](#run-from-source)
  instead.

## Develop

Requirements: Node.js 22+, Rust 1.96+, Docker, and the values from `.env.example`.

Run the services in separate terminals:

```sh
set -a; source .env.local; set +a
cargo run -p gridops-manager
cargo run -p gridops-api
cargo run -p gridops-reconciler
npm run dev
```

The Vite server proxies `/api` and `/auth` to Axum at `127.0.0.1:8080`.

## Verify

```sh
npm run lint
npm test
npm run build
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
sh scripts/test-build-info.sh
docker compose --env-file .env.local config
```

Back up the `gridops-data` volume or use the database backup control in Settings. SQLite runs in WAL mode; the download endpoint uses SQLite's consistent `VACUUM INTO` snapshot operation. Backups contain encrypted GitHub credentials, so treat them as sensitive and retain the matching `GRIDOPS_ENCRYPTION_KEY`; without that key the credentials cannot be recovered.

See [the disaster-recovery guide](docs/disaster-recovery.md) for backup verification, guarded restore steps, and recovery drills.
