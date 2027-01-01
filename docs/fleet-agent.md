# Fleet machines

A fleet machine is any Linux or macOS host you enroll in GridOps. It runs
`gridops-host-agent`, which connects out to GridOps over HTTPS. Nothing
connects in to the machine, except the opt-in [Git cache](#git-cache), which
listens only on an address you choose for the machine's own runner
containers. Pools can then run their GitHub Actions runners on
it, in Docker containers or natively on the host. Scripts and bots can
onboard machines without a browser; see
[the automation guide](fleet-automation.md).

## How it fits together

1. An administrator issues a one-time enrollment code for the repositories the
   machine may serve (**Fleet → Add machine**).
2. The agent enrolls with the code, then reports the machine's capacity and
   runtimes every 30 seconds and heartbeats every 15.
3. An administrator approves the machine, turns on the runtimes it should use,
   and activates it. Approving a repository lets the machine run that
   repository's jobs. Running jobs natively on the host, or sharing the host's
   Docker socket, are separate switches on the machine page.
4. A pool runs on fleet machines once its **Fleet execution** profile is
   enabled (pool settings). The reconciler then places each new runner on a
   machine with room, registers it with GitHub, and the agent starts it.
   Ephemeral runners are cleaned up after their job.

A machine only gets work while it heartbeats: if it goes quiet for 90 seconds
it stops receiving new runners, and work that was never delivered is
cancelled and placed elsewhere.

## Capacity: each machine's budget

A machine's **budget** is the most of it GridOps may fill with runners: CPU,
memory and disk. A new machine starts at 80% of what it reports, which leaves
room for the machine itself. An administrator can change it on the machine's
page (**Budget**) or with `PUT /api/v1/fleet/hosts/{host_id}/budget` (see
[the API guide](fleet-api.md)). It can be set anywhere from just above zero up
to exactly what the machine reports, never above. Lowering it below what
runners already use never stops a running job; nothing new is placed until
there is room again.

### How a machine takes its work

The agent runs one command at a time: it asks GridOps for the next command,
runs it to the end, reports the result, and asks again. Each command has a
deadline, and one the agent can no longer be handed at least 5 seconds before
it is cancelled undelivered. So that a short-lived command is not stuck behind
long ones (#318):

- **Delivery order.** The next command handed out is the one with the
  earliest deadline, then the oldest. A runner's start (allowed 30 s), an
  inspect (25 s) or a cleanup (55 s) goes out ahead of prepares (allowed 20
  minutes) already waiting. A command the agent is running is never taken
  back.
- **Runners preparing at once.** A machine holds at most this many runners
  prepared but not yet started, 1 unless set otherwise on the machine page
  (**Budget → Runners preparing at once**) or with `maxPendingPrepares` in
  `PUT /api/v1/fleet/hosts/{host_id}/budget`. A runner beyond it waits queued
  with the reason `machines_busy_preparing` and is placed as soon as an
  earlier one has its start issued. At 1, a start never waits behind
  another runner's prepare; raise it on a machine whose prepares take only a
  few seconds.
- **Starting.** The reconciler issues a prepared runner's start within about
  a second of the prepare's result, not on its next pass.
- **A finished runner's slot (#410).** A reconciler worker ticks every second
  beside the start worker and refills the slot of an ephemeral runner whose job
  ended, without waiting for the pass's two 30-second turns:
  1. GitHub's `workflow_job` `completed` message is a hint. The API records it
     on the runner (not busy, last job set); within a second the worker asks
     the machine to inspect that runner, and again every 3 seconds, **at most
     10 times for the job** (30 seconds, one pass interval, where the pass's own
     inspect takes over). It never has more than one of its inspects open for a
     runner, adds none while two inspects are open on the machine, and asks no
     machine that holds no work authority.
  2. When the agent answers that the runner is gone and no cleanup was issued,
     the worker issues it (the pass would, within 30 seconds).
  3. When the agent answers `Cleaned`, the worker finishes the placement and
     places the requests that waited for its room.
  4. Then it wakes an **early round (#426)**, which asks for the runners that are
     still missing, so that a pool with no request waiting gets its replacement
     too without waiting for the next pass.

  The message is only a hint: a lost, late, repeated or wrong one changes
  nothing but the time, since only the agent's own answers decide, and the pass
  still finds every finished runner. Capacity is released only by the agent's
  `Cleaned` result, as before.

  An early round goes over all pools in the order of a pass and starts runners by
  the same rules, but it removes none that a machine has taken (a start request
  that waits behind an earlier run is withdrawn, as in a pass) and asks neither
  GitHub nor the runner manager, so it also goes on while the manager does not
  answer and the passes skip their pools. At least 3 seconds lie between two rounds, however many places come
  free, and none runs while a pass goes over the pools. It leaves to the pass:
  - a pool that may use the built-in host (its platforms are not all on machines
    only, and that host is on);
  - a pool whose provisioning circuit is open. One that is paused or pauses after
    a failure starts nothing in a pass either;
  - every pool behind such a one that uses the same machines, while the first one
    is short of runners, or has a job waiting and a place that is not held by a
    busy runner or one that a machine is starting: it must not lose its turn.
- **The runner image.** A prepare pulls the image only when needed. An image
  named by its digest (`…@sha256:…`) that is already on the machine is used
  as it is. Otherwise the agent compares the digest the local copy was pulled
  by (`docker image inspect`, `RepoDigests`) with the one the registry has
  under the tag (`docker buildx imagetools inspect`, or
  `docker manifest inspect -v` where buildx is not installed), and pulls only
  when they differ, so a moved tag (`latest`, a rebuilt CI image) is still
  picked up. When the registry does not answer within 10 seconds, the copy on
  the machine is used; a pull with a copy to fall back on is given 3
  minutes, after which the copy is used. With no copy on the machine the
  image is pulled, as before.

Every command cancelled this way is logged by the API and recorded on its
machine as a `fleet.command.undelivered` event naming its `kind`. Fleet
health shows the last hour's as the concern **commands expired before
delivery** on that machine.

### The host GridOps runs on: the built-in runner host

The machine GridOps itself runs on can start runners two ways, and they are
accounted separately:

- **Built-in runner host.** The runner manager starts runners through Docker on
  its own host. This host is not listed under Machines. Its budget is set under
  **Settings → Runner host → Budget** (see below).
- **As a fleet machine.** Install the agent on that same host like any other
  machine, then approve and activate it. It then has a budget of its own on
  its machine page.

#### The built-in host's budget

Like a machine's budget, it is the most of the host GridOps may fill with
runners, in CPU and memory. An administrator changes it under **Settings →
Runner host → Budget**, or with `PUT /api/v1/settings/runner-host/budget` as a
signed-in administrator (cookie, same origin):

```json
{"cpuMillis": 12000, "memoryMib": 49152}
```

- A figure left out of the request is kept. `null` clears it, and the runner
  manager's own figure applies again.
- A figure must be above zero and no more than the host reports (the manager's
  `availableCpus` and `totalMemoryMb`). So a figure can only be set while the
  manager is reachable and reports its host; clearing one always works.
- The answer carries the stored `budget`, whether it `changed`, whether the
  manager confirmed it (`managerSynced`), and the budget now in force
  (`effective`: `cpuBudget`, `memoryBudgetMb`, `maxRunners`, and `source` per
  figure).
- Each change is recorded in the audit log as
  `settings.builtin_runner_host_budget_changed` with the figures before and
  after. `GET /api/v1/settings` reports it as `settings.builtinRunnerHostBudget`.
- Lowering it below what runners already use never stops a running job. No new
  runner starts on the host until there is room.

The manager's environment is only the fallback for a figure that is not set:
`GRIDOPS_RUNNER_CPU_BUDGET` and `GRIDOPS_RUNNER_MEMORY_BUDGET_MB` if they are
set there, otherwise 95% of the host. Settings → Runner host says where each
figure in force comes from. The runner count follows the budget (one runner per
2 cores and 2 GB) unless `GRIDOPS_MAX_MANAGED_RUNNERS` fixes it. The reconciler
sends the budget to the manager on every pass, as it does the on/off setting.
After a manager restart its own figures apply until then (at most one reconcile
interval), and no built-in runner starts in that time anyway.

If you also enroll this host as a fleet machine, the two budgets are counted
separately. Keep their sum within what you want runners to use. To move the
host's runners onto the fleet path without a gap, lower this budget as you
raise the machine's, then turn the built-in host off.

If the host that runs GridOps should do no CI work (it is usually the slowest
machine and also serves other things), turn the built-in runner host **off**.

#### Turning it off

**Settings → Runner host → Use the built-in runner host** (administrators), or
`PUT /api/v1/settings/runner-host` with `{"builtinHostEnabled": false}` as a
signed-in administrator (cookie, same origin). `GET /api/v1/settings` reports it
as `settings.builtinRunnerHostEnabled`. Each change is recorded in the audit
log as `settings.builtin_runner_host_changed` with the value before and after
and who made it.

With it off:

- The runner manager refuses to start, restart, resume or rebuild a runner on
  its host (HTTP 409, code `builtin_runner_host_disabled`). So do the API's
  rebuild, start, restart and resume actions, and the reconciler never asks.
  The API's scale and reconcile actions start nothing; the reconciler places
  runners on machines.
- Pools run on machines only. A Linux platform ignores a saved placement of
  *Wherever there's room* or *Machines first* (the saved value is kept and
  applies again if you turn the host back on). Saving a pool's fleet settings
  requires **Run on machines** and *Machines only*.
- A pool that uses only Docker and has no fleet execution cannot run. It is
  shown as **Cannot run: built-in runner host is off** (state
  `builtin-host-off`; `cannotRun` on the pool in the API) instead of looking
  healthy and waiting. Giving it fleet execution, or turning the host back on,
  clears this within a reconcile pass.
- Runners already on the host are not restarted. Idle ones are removed and busy
  ones finish their job; nothing replaces them there.
- The built-in host's capacity warning, budget and disk guardrail are not shown.
- A pool that also has the Tart provider keeps starting its Tart (macOS)
  runners, which run on a separate Mac, not on this host. Tart is not covered by
  this setting. Neither are agent sandboxes ("Fix with agent"), which are not
  runners; see [fix-agent.md](fix-agent.md). They still use the manager's
  Docker access on this host.

The manager treats the host as off until GridOps tells it otherwise, which the
reconciler does at the start of every pass (and the API does when you change the
setting). After the manager restarts, a built-in runner start is refused for up
to one reconcile interval (30 seconds by default).

#### What the setting starts as

A fresh install starts with it **off**. An install that already has pools keeps
working: the migration turns it **on** if any of these hold, and **off**
otherwise:

- a pool that uses only or also uses Docker has no enabled fleet execution;
- a pool's enabled fleet execution has placement *Machines first* or *Wherever
  there's room*;
- a live runner has a container on the host.

Check **Settings → Runner host** after upgrading; if it is on and you do not
want it, turn it off there.

#### Running the manager without the Docker socket

By default the manager container mounts `/var/run/docker.sock`. It needs it for
the built-in runner host, **and** for agent sandboxes ("Fix with agent"), so the
mount stays in `compose.yaml`. If the host is off and you do not use "Fix with
agent", drop the socket with the override file:

```sh
docker compose -f compose.yaml -f compose.no-docker-socket.yaml up -d
```

It sets `GRIDOPS_MANAGER_DOCKER=off` and removes the mount (Docker Compose
2.24.4 or newer). The manager then still serves health and the Tart provider,
reports that it has no Docker access under Settings → Runner host, and refuses
anything that would start a container on its host (`docker_unavailable`), even
if the setting is on. That includes every built-in runner, GitLab runners too.
To go back, start the stack without the override.

## Install the agent

**Machines → Add machine** issues the enrollment code and shows the installer
for this GridOps. On Linux or macOS:

```sh
curl -fsSL https://gridops.example.com/install.sh | sh
```

Windows is not supported as a fleet machine.

The installer downloads the agent for the machine's OS and architecture from
the GitHub release matching your GridOps version, and checks its SHA-256. It
then asks for the enrollment code and runs the agent as a user service: a
LaunchAgent on macOS or a systemd user unit on Linux. Docker runners use the image each platform names in
GridOps, so a machine needs no image setup. Other settings are listed at the
top of each script.
Running the installer again upgrades the agent and keeps its settings.

### Upgrade an agent that runs as a system service

A Linux machine set up with the system unit (see [Run as a service](#run-as-a-service))
keeps its binary in `/usr/local/bin` and runs as the `gridops-agent` user. The
installer recognises it: it replaces the binary at the path the unit runs,
keeps the previous one as `gridops-host-agent.previous`, and restarts the
service. It needs root, and it never adds a second per-user agent beside the
system one:

```sh
curl -fsSL https://gridops.example.com/install.sh | sudo sh
```

Run as an ordinary user on such a machine, it stops and tells you to use `sudo`.
To let a releaser, or an agent cutting a release, run the upgrade without a
password, give their login the narrow sudo rule in the release checklist's
[prerequisites](release-checklist-template.md#prerequisites): a root-owned
wrapper that runs this installer from the deployment, and nothing else.
If the service doesn't come back, the installer says so and prints the rename
that restores the previous binary. Your drop-ins (such as the Docker socket
setting) and the agent's enrollment are not touched.

Release binaries (`gridops-host-agent-<linux|macos>-<x64|arm64>`) can
also be downloaded directly from the
[releases page](https://github.com/iamngoni/gridops/releases). To build from
source instead:

```sh
cargo build --release -p gridops-host-agent
```

Check what the machine will report:

```sh
gridops-host-agent probe
```

Docker appears when the agent's user can run `docker`; if it doesn't, `probe`
shows why under `docker_problem`. Native runners appear on macOS and Linux and
download the current GitHub `actions-runner` release on first use.

## Enroll

On the machine, run the agent with no arguments:

```sh
gridops-host-agent
```

It asks for the GridOps address and the one-time code from **Machines → Add
machine**, enrolls the machine, and starts it. The code works once and expires
after 10 minutes. The address is saved, so later runs need no settings. Then
approve the machine in GridOps.

The agent keeps its state in `~/.gridops/host-agent`: the journal with its credential, the saved address, and native
runner files. Only its user can read the journal.

For scripted installs, set `GRIDOPS_FLEET_URL` and `GRIDOPS_ENROLLMENT_CODE`
and run `gridops-host-agent enroll`; nothing is asked.

A reboot or crash doesn't need recovery. When the machine comes back while
its previous session's lease still runs, GridOps holds the new boot off (the
agent logs a `RevisionConflict` and retries) until the previous boot has sent
nothing for 30 seconds, then the new boot takes over. GridOps quarantines the
machine only when the previous session is still heartbeating after a new boot
asked to take over: the same credential running on two machines.

A quarantined machine shows `integrity: "quarantined"` in the API (and
`lifecycle: "paused"`); setting it active again does not clear that. To
recover a machine (after a quarantine or a lost credential):

1. Issue a recovery code: from the machine's page in GridOps, or with an API
   token that holds `fleet:recover`:
   `POST /api/v1/fleet/hosts/{host_id}/recover` with an `Idempotency-Key`
   and `{"expectedRevision": <the host's policyRevision>}`.
2. On the machine, as the agent service's user and with its
   `GRIDOPS_AGENT_STATE_DIR` (`/var/lib/gridops-agent` for the system unit
   above), run
   `GRIDOPS_ENROLLMENT_CODE=<code> gridops-host-agent enroll --replace`, then
   restart the agent service. With another state directory the new
   credential lands where the service never reads it.
3. Approve the machine (`POST .../approve`, `fleet:approve`, with its fresh
   approval evidence).
4. Set it active (`POST .../lifecycle` with `{"lifecycle":"active"}`,
   `fleet:operate`).

The full API sequence, with curl, is in
[the automation guide](fleet-automation.md#recover-a-machine), and
`scripts/fleet-enroll-bot.sh recover <host-id>`, `approve --host <host-id>`
and `activate <host-id>` run steps 1, 3 and 4.

## Rename a machine

`GRIDOPS_AGENT_NAME` names a machine only when it first enrolls. To change the
name later, use an administrator's session or an API token that holds
`fleet:operate`, with the machine's `policyRevision` from
`GET /api/v1/fleet/hosts/{host_id}`:

```sh
curl -sS -X PUT "$GRIDOPS_URL/api/v1/fleet/hosts/$HOST_ID/name" \
  -H "Authorization: Bearer $GRIDOPS_API_TOKEN" -H "Content-Type: application/json" \
  -d '{"name":"Comet","expectedRevision":<policyRevision>}'
```

- The answer is the stored `name` and the new `revision`. A stale
  `expectedRevision` is `409 revision_conflict`: read the machine again.
- Spaces around the name are removed. It must have 1 to 128 characters, no
  control or invisible characters, and must not be the name of another machine that is not
  retired, whatever the case. Otherwise the answer is `400 invalid_request`,
  with the reason in `message`.
- Only the shown name changes, in any lifecycle. The machine's id, credential,
  grants, pools, budget and running jobs stay as they are, and the agent needs
  no restart.
- The name stays when the agent reconnects, reports its inventory or restarts,
  whatever `GRIDOPS_AGENT_NAME` says, and after a recovery with
  `enroll --replace`. A machine that enrolls anew, as a new machine, gets the
  name its agent sends.
- A rename raises the machine's revision, so a recovery code issued before it
  no longer works: issue a new one.
- The machine's events show **Machine renamed**. The stored event and the audit
  entry (`fleet.host.renamed`) hold the old and the new name.

## Run as a service

**macOS** (a LaunchAgent, so native jobs run as your user and Docker Desktop or
OrbStack is reachable): copy `deploy/launchd/dev.gridops.host-agent.plist` to
`~/Library/LaunchAgents/`, replace the `__PLACEHOLDERS__` (binary path, fleet
URL, state directory, a `PATH` that includes your Docker CLI, log file), then:

```sh
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.gridops.host-agent.plist
```

The template's `ProcessType` is `Interactive`, as in the agent that
`scripts/install.sh` installs: native jobs run inside the agent's process, and
macOS must not slow them down. A copy made before #483 says `Background`, which
gives the agent and its native jobs little CPU and slow disk access. To see
which value a machine has:

```sh
plutil -extract ProcessType raw ~/Library/LaunchAgents/dev.gridops.host-agent.plist
```

To change `Background`, while the machine runs no job:

```sh
plutil -replace ProcessType -string Interactive ~/Library/LaunchAgents/dev.gridops.host-agent.plist
plutil -lint ~/Library/LaunchAgents/dev.gridops.host-agent.plist
launchctl bootout gui/$(id -u)/dev.gridops.host-agent
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.gridops.host-agent.plist
```

If the last command reports an error, the agent may still be stopping: wait a
few seconds and run it again. `launchctl kickstart -k` is not enough, because it
does not read the changed file.

**Linux**: install `deploy/systemd/gridops-host-agent.service` to
`/etc/systemd/system/`, set `GRIDOPS_FLEET_URL`, create the `gridops-agent`
user, enroll once as that user, then:

```sh
sudo systemctl enable --now gridops-host-agent
```

## Settings

| Variable | Purpose |
|---|---|
| `GRIDOPS_FLEET_URL` | GridOps address, overriding the one saved at enrollment. Must be HTTPS except on loopback. |
| `GRIDOPS_AGENT_STATE_DIR` | Journal, credential, saved address, native runner files, the Git cache (`git-cache`), the package cache (`package-cache`), the runner cache (`runner-cache`) and the Playwright browser cache (`playwright-cache`) (default `~/.gridops/host-agent`). |
| `GRIDOPS_AGENT_NAME` | Machine name shown in GridOps (default: hostname), used when the machine first enrolls. To change it later, see [Rename a machine](#rename-a-machine). |
| `GRIDOPS_AGENT_DOCKER_NETWORK` | Docker network for runner containers. |
| `GRIDOPS_AGENT_DOCKER_SOCKET` | Host Docker socket (usually `/var/run/docker.sock`) to share with profiles that need Docker-in-job, when the machine's grant allows it. Must be set for the agent to advertise the capability at all; see below. |
| `GRIDOPS_AGENT_HELPER_SOCKET` | Use a separate privileged helper (`gridops-host-agent helper <socket>`) instead of running runtimes in-process. The Git cache, the package cache, the runner cache and the Playwright browser cache do not run with it. |
| `GRIDOPS_AGENT_GIT_CACHE_LISTEN` | Turns on the [Git cache](#git-cache): the address and port it listens on, one the runner containers reach, such as the docker0 gateway `172.17.0.1:7878`. Never `0.0.0.0`. Unset: no cache. |
| `GRIDOPS_AGENT_GIT_CACHE_MAX_GB` | The Git cache's size limit in GB (default 20). Above it, the least recently used mirrors are removed. |
| `GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB` | The memory, in whole MB, that the Git cache's checks of its mirrors may hold together, for the copies they otherwise write to disk (default 0: off, every copy on disk). Leave this amount out of the machine's runner budget. See [Check mirrors in memory](#check-mirrors-in-memory). |
| `GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS` | The longest, in whole seconds, a job's fetch waits for the Git cache to fetch what it lacks from GitHub (default 60, at most 3600). Past it the job's fetch goes to GitHub and the cache's fetch carries on in the background. `0`: a fetch the mirror can't answer at once goes to GitHub at once. See [Git cache](#git-cache). |
| `GRIDOPS_AGENT_GIT_CACHE_WARM_INTERVAL_SECS` | How often, in whole seconds, the Git cache warms each mirror a job used recently (default 180, plus up to a quarter more at random). `0` turns the warm-up off. |
| `GRIDOPS_AGENT_GIT_CACHE_WARM_WINDOW_SECS` | How long, in whole seconds, after a job last used a mirror the Git cache keeps warming it (default 3600). `0` turns the warm-up off. |
| `GRIDOPS_AGENT_GIT_CACHE_APP_ID` | The id of a GitHub App whose token the Git cache's warm-up reads private repositories with. Set it with the next two, or none of them: unset, the warm-up warms public repositories only. See [Warm private repositories](#warm-private-repositories-with-a-github-app). |
| `GRIDOPS_AGENT_GIT_CACHE_APP_INSTALLATION_ID` | The id of that App's installation whose token the warm-up uses (one installation per machine). |
| `GRIDOPS_AGENT_GIT_CACHE_APP_KEY_FILE` | The path of that App's private key (PEM), read once when the agent starts. A path outside the state directory and every job mount, such as `%d/gridops-git-cache-app-key` with systemd's `LoadCredential=`; never the key itself. |
| `GRIDOPS_AGENT_PACKAGE_CACHE` | `on` shares an npm and Cargo cache between the machine's GitHub runner containers; unset or any other value leaves it off. See [Package cache](#package-cache). |
| `GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB` | Size of the package cache above which the agent empties it when no runner runs (default `30`). |
| `GRIDOPS_AGENT_RUNNER_CACHE` | `on` caches action archives and tool versions for the machine's GitHub runner containers, each verified by hash; unset or any other value leaves it off. See [Runner cache](#runner-cache). |
| `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` | Size of the runner cache's action archives and stored tools above which the hourly pass evicts (default `10`). A value that is not a number of GB logs a warning and uses 10; it does not stop the agent. |
| `GRIDOPS_AGENT_GO_PREFETCH` | `on` fetches the Go versions jobs ask for (in their `go.mod` and workflows) into the runner cache's tool store before a job downloads them; unset or any other value leaves it off. Needs `GRIDOPS_AGENT_RUNNER_CACHE=on`: without it, the agent logs a warning and does not prefetch. See [Prefetch of requested Go versions](#prefetch-of-requested-go-versions). |
| `GRIDOPS_AGENT_PLAYWRIGHT_CACHE` | `on` caches the Playwright browsers the machine's GitHub runner containers install, each verified by hash; unset or any other value leaves it off. See [Playwright browser cache](#playwright-browser-cache). |
| `GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB` | Size of the stored browsers above which the hourly pass evicts (default `10`). A value that is not a number of GB logs a warning and uses 10; it does not stop the agent. |
| `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH` | `on` installs the browsers of each new Playwright release into the Playwright browser cache before a job downloads them, of the kinds the cache already holds; unset or any other value leaves it off. Needs `GRIDOPS_AGENT_PLAYWRIGHT_CACHE=on`: without it, the agent logs a warning and does not prefetch. See [Prefetch of new Playwright releases](#prefetch-of-new-playwright-releases). |
| `GRIDOPS_AGENT_WORK_IN_MEMORY` | `<pool>=<cap MiB>[,<pool>=<cap MiB>…]`, for example `merge-queue=2560`: keeps the work folder of each job of those pools in memory, at most that large. Unset or empty: every work folder is on disk. See [Work folder in memory](#work-folder-in-memory). |

Native profiles use the image `native:actions-runner` and must be ephemeral.

### Docker-in-job profiles

A profile that needs the host Docker socket is only placed on a machine when
both of these hold:

1. The agent has `GRIDOPS_AGENT_DOCKER_SOCKET` set. Without it the agent
   reports the socket as unsupported, and GridOps leaves the placement queued
   with the reason `capability_unverified`.
2. The machine's grant in GridOps allows the Docker socket.

On Linux, add the variable with a drop-in so it survives reinstalling the unit
file, then restart the agent:

```sh
sudo systemctl edit gridops-host-agent
# [Service]
# Environment=GRIDOPS_AGENT_DOCKER_SOCKET=/var/run/docker.sock
sudo systemctl daemon-reload && sudo systemctl restart gridops-host-agent
```

Once the agent reconnects, the queued placements should clear on the next
admission pass.

## In-memory `/tmp`

A pool can keep its Docker runners' `/tmp` in memory, so what its jobs write
there stays off the machine's disk. It is a setting of the pool, not of the
agent, and off by default: **In-memory /tmp** in the pool's settings, or
`inMemoryTmp` on its profile (see [the API](fleet-api.md#in-memory-tmp)). The
agent adds one `--tmpfs` for `/tmp` to the runner containers of a pool that has
it on, and creates every other runner as before. Its size is the pool's **/tmp
size** (`inMemoryTmpMib`), 1024 MiB unless the pool sets another.

- **It uses the runner's own memory.** Files in `/tmp` count toward the
  container's `--memory`, not on top of it. Turn it on only for a pool whose
  jobs leave that much of their limit free.
- **Full means "No space left on device".** A job that needs more than the
  size in `/tmp` fails there: raise the pool's size, which may be up to half of
  its memory per runner. `/tmp` has its usual mode (1777), and programs run
  from it; `nosuid` and `nodev` apply.
- **What GridOps writes there counts too**: the runner's diagnostics log and
  job state, and the working folder of a GitLab runner's start script. They
  are small.
- **Files the runner image ships in `/tmp` are hidden**, and `/tmp` is empty
  again when the container restarts.
- **Only the runner container's `/tmp`.** The work folder, and the containers
  a job starts itself (`container:`, `services:`, GitLab job containers), stay
  as they were.
- **Swap.** On a machine with swap, the kernel can still move some of it to
  disk.

**Turning it off:** save the profile with `"inMemoryTmp": false`. Runners placed
after that have `/tmp` on disk; running ones keep theirs until they end.

**Before a rollback** of GridOps or of an agent to a build without this
feature, turn it off on every pool and let the runners placed with it finish.
An older GridOps cannot read such a pool's profile (its work waits with the
reason `invalid_profile`, and it cannot turn the setting off), and an older
agent cannot read the journal of a runner that has it.

A rollback to a GridOps that has this feature but not the size (#502) gives
every pool 1024 MiB again. A pool with less than 2048 MiB of memory per runner
then gets no runners (`invalid_profile`): turn it off there first. The older
version also refuses to start on a database with migration `0070`: stop the API
and the reconciler, and take it out before you start it:

```sh
sqlite3 gridops.sqlite "
  BEGIN IMMEDIATE;
  ALTER TABLE runner_pools DROP COLUMN in_memory_tmp_mib;
  DELETE FROM _sqlx_migrations WHERE version=70;
  COMMIT;"
```

Every pool's size is 1024 MiB after the next upgrade.

## Work folder in memory

A job's work folder (its checkout, `node_modules`, build output) is written to
disk and thrown away minutes later. On a busy CI host it is the largest writer,
and jobs that start together can stall the drive. A pool can keep it in memory
instead (#414). It is off by default, and set on each machine:

```sh
sudo systemctl edit gridops-host-agent
# [Service]
# Environment=GRIDOPS_AGENT_WORK_IN_MEMORY=merge-queue=2560
sudo systemctl daemon-reload && sudo systemctl restart gridops-host-agent
```

The value is a list of `<pool>=<cap in MiB>`, separated by commas:
`merge-queue=2560,web=1024`. With a separate helper
(`GRIDOPS_AGENT_HELPER_SOCKET`), set it for the helper's process, which runs the
containers.

- An entry that is not of that form, has a cap of 0 or has a name no pool can
  have is refused with one warning when the agent starts. The other entries
  still count. A pool named more than once is refused altogether.
- The agent finds a runner's pool in the runner's name, `<pool>-<8 hex digits>`,
  and the whole pool name must match: `linux` never matches `linux-x`.

**Which runners.** Only a GitHub Docker runner that shares the Docker socket
(see [Docker-in-job profiles](#docker-in-job-profiles)), on Linux. A runner
without the socket, a GitLab runner, and native and Tart runners stay as they
are, also when their pool is listed.

**What the job sees.** The same path, owner and mode as on disk. A container it
starts through the socket reads and writes the same files at that path.

### How it works

For each runner the agent has Docker make a volume in memory (`type=tmpfs`)
with the cap as its size, and mounts it in the runner at
`/var/lib/gridops-agent/work/<environment>`. On the host that path is a link to
the volume. One volume per runner, so no job can fill another's.

Docker empties such a volume when the last running container that uses it
exits, and an ephemeral runner exits before its Cleanup. So a second small
container, `gridops-work-<environment>`, holds the volume from Start to Cleanup.
It is made from the runner's image, sleeps, and has no network. Don't remove it
while its runner exists. The memory stays in use until Cleanup, a little longer
than the job.

Cleanup removes the container, the volume and the link. What a crash left is
removed when the agent starts, whether or not the setting is still there.

A job that has the Docker socket can already control every container and volume
of the machine. This adds nothing to that: no volume is shared between jobs or
used again, and Cleanup follows no link a job made.

**Still on disk:** the runner's own folder, what a job writes into a cached
tool, the new tools and the few files Cleanup copies out for the
[runner cache](#runner-cache), and everything a job writes outside its work
folder.

### Memory

- **What the runner writes there counts in its memory limit.** The job's
  processes and its files share it. These runners get no swap, because swap is
  on the same drive.
- **What another container writes there counts in that container's limit**, not
  the runner's: a `container:` or `services:` container, or one the job starts
  through the socket. If it has no limit, only the cap bounds those files, and
  they can go to swap if it may use swap.
- **The processes must keep 1,536 MiB of the limit** after the cap and, when the
  pool has it, the [in-memory `/tmp`](#in-memory-tmp). Otherwise the folder is on
  disk.
- **The host must have the runner's limit plus 2,304 MiB available** when the
  runner starts. The agent takes the host's `MemAvailable` and first subtracts
  the limits of other runners that are still starting; what remains must be
  enough. The 2,304 MiB are for what comes on top of the limit: a test database
  in memory (1,280 MiB) and the Git cache (1,024 MiB).
- That check is made once. A runner that has started fills its limit only as its
  job runs, so also count the worst case yourself: the runners of the machine
  times the limit plus 1,280 MiB, plus 1 GiB. With 5 GiB per runner that is
  51 GiB for 8 runners and 63.5 GiB for 10. If the pool's jobs write to the
  folder from other containers, add the cap for each runner: with 2,560 MiB that
  is 71 GiB for 8 and 88.5 GiB for 10.

### Choosing the cap

**A job that outgrows the cap fails with "No space left on device".** Nothing is
killed, and no other job is affected, but the job does not move to disk part
way. So turn it on only for a pool whose every job type has a measured peak well
under the cap:

| Job type | Highest work folder seen |
|---|---|
| Rust format, lint and tests, as the single job it was until 2026-12-23 | 5,278 MB, still growing |
| OpenCode plugin | 1,866 MB |
| Hook and script tests | 1,586 MB |
| Real-Docker tests | 1,414 MB |
| Typecheck, build and e2e | 1,182 MB |
| Unit tests | 1,175 MB |
| Drift checks | 1,042 MB |
| Web build, lint and tests | 505 MB |

(Sampled every 40 to 80 s on two hosts, so a short peak may be missed.)

- List only pools of **ephemeral** runners. A persistent runner keeps one folder
  for all its jobs, until its Cleanup, so several jobs can fill it together even
  when each stays under the cap.
- To start, use a cap of 2,560 MiB, which is 37% over the largest type that
  would use it, and a runner limit of 5,120 MiB.
- The agent starts a runner before it knows its job. A pool that also takes the
  Rust job (nobody has measured the four it is split into), or any other job
  type nobody measured, must stay on disk until its labels are split.

### What the agent logs

Search the agent's log for `work folder`:

- **At Cleanup**, once per job, two figures and the cap:
  - `ended with <n> MiB in its work folder in memory`: what the folder held when
    the job **ended**. A job that deletes files before it ends used more.
  - `its runner's memory peaked at <n> MiB` (#418): the most memory the runner's
    container ever used. It stands in for the folder's own peak, which Linux does
    not record. It **also counts** the processes of the runner and its steps, the
    page cache of the files they read and wrote, and an in-memory `/tmp`, so it
    can be well above what the folder held. It **misses** what other containers
    wrote to the folder: a `container:` or `services:` container, or one the job
    started through the socket.

  When either is over 80% of the cap the line is a warning: raise the cap or take
  the pool out before a job fails. When only the peak is, the folder *may* have
  come near its cap, or the processes used the memory: compare it with what the
  job writes.

  The runner writes its peak to its own folder as it exits. When it could not (it
  was killed, or the kernel has no `memory.peak`: it needs cgroup v2 and
  Linux 5.19), the line says that the `memory peak could not be read` and warns on
  the first figure alone.
- **At Start**, when a runner's folder is on disk although the setting is there:
  one line with the reason. The runner starts and the job runs in every case.

| The line says | Meaning |
|---|---|
| `does not list its pool` | The pool is not in the setting. Normal for every other pool. |
| `has no usable entry for its pool` | Its entry was refused when the agent started. |
| `its pool is unknown` | The runner's name or registration could not be read. |
| `memory limit` | The caps leave the processes less than 1,536 MiB. |
| `available` | The host is short of memory, or its memory is unknown. |
| `volume`, `mountpoint`, `link` | Docker could not make or mount the volume, or the link could not be made. |
| `create`, `start` | The runner's container failed with the volume. The Start was tried once more on disk. |

### Turning it off

Remove the pool from the setting, or the whole setting for the machine, and
restart the agent. Runners that start after that are on disk. Running ones keep
their folder in memory until their Cleanup, which removes it as before.

**Before a rollback** of the agent to a build without this feature, turn it off
and let the runners that have it finish. An older agent does not remove the
volume, its holding container or the link.

## GitLab runners

GitLab runners run the official `gitlab-runner` image with its Docker
executor: `gitlab-runner run-single` takes one job, then the container exits.
The pool's Docker image is the **runner** image, such as the official
`gitlab/gitlab-runner:ubuntu-v19.6.0`; use an Ubuntu-based tag, since the
container's start script needs `bash` and `curl`. Each job runs in the image
its `.gitlab-ci.yml` names, or a pinned Alpine image when it names none. The runner token is written to the container's stdin, never to its
environment, arguments or `docker inspect`.

The Docker executor starts each job's containers on the host's Docker daemon,
so a GitLab runner needs the host's Docker socket:

- **On an enrolled machine** (fleet), the agent needs
  `GRIDOPS_AGENT_DOCKER_SOCKET`, the machine's grant must allow the Docker
  socket, and the GitLab profile must share it (see Docker-in-job profiles
  above). The agent refuses a GitLab placement whose profile doesn't share
  the socket with a configuration error.
- **On the built-in runner host** (runner manager), the manager needs
  `GRIDOPS_RUNNER_DOCKER_SOCKET`; without it, it refuses GitLab runners. A
  manager started with `compose.no-docker-socket.yaml` starts no runner
  container at all, GitLab runners included.

Before it starts `gitlab-runner`, the container asks GitLab whether it
accepts the token. A refused token is reported as `registration_refused` and
is not retried as is; a GitLab that can't be reached fails the start as a
retryable error. A runner that waits its whole wait timeout without a job
exits and is reported as `idle_expired`; one that ran its job, as
`completed`.

Each runner runs with the Docker executor's cache volumes turned off, so it
leaves none behind, and `gitlab-runner` removes its job containers after each
job. A runner stopped or cleaned up **in the middle of a job** can leave that
job's containers on the host: GridOps does not remove them yet.

## Docker actions and container jobs

A profile that shares the host Docker socket lets jobs use Docker actions and `container:` or
`services:` entries. Those make the runner ask the **host's** Docker daemon to bind-mount paths from the
runner's work folder into another container, so the work folder must exist at the same absolute path on
the host. For these profiles (Docker runtime, socket shared) GridOps therefore gives each runner the
work folder `/var/lib/gridops-agent/work/<environment id>` instead of the default `_work`: the server
writes it into the runner's registration, and the agent creates the folder and mounts it at the same
path. The agent removes it when the runner is cleaned up.

The folder lives under the agent's systemd `StateDirectory` (`/var/lib/gridops-agent`). An agent whose
service user cannot create it there, such as one installed as a user service, fails the runner's start
with a configuration error rather than starting a runner whose Docker actions would fail. Profiles that do
not share the socket are unchanged.

A `container:` job needs two more host paths. The runner mounts its own `externals` folder (where the job
container finds the runner's `node`) and its tool cache into the job container, and the daemon resolves
both on the host too. Inside a runner image they exist only in the runner container, so without the steps
below every such job fails at its first JavaScript action with
`exec: "/__e/node24/bin/node": stat /__e/node24/bin/node: no such file or directory`. For a GitHub runner
whose profile shares the socket, the agent therefore:

- **Prepares an externals cache per image.** When it prepares the runner, after pulling the image, it
  copies the image's runner `externals` (the folder `externals` in the image's working directory) once
  into `/var/lib/gridops-agent/externals/<image id>` (the image ID's hex digits, without `sha256:`).
  Later runners of the same image reuse it. After it fills a new cache it removes the caches of images
  that are no longer on the machine.
- **Runs each runner from a runner root.** Each runner gets `/var/lib/gridops-agent/runners/<environment id>`,
  mounted at the same path. When the runner container starts, it copies the image's runner directory there,
  except `externals`, which is a link to the image's cache, mounted read-only. The runner then registers and
  runs from that folder. The copy is the runner's `bin` and scripts: about 85 MB in 272 files per runner
  start.
- **Keeps the tool cache in the work folder** (`<work folder>/_tool`), not in the image's
  `/opt/hostedtoolcache`. With the [runner cache](#runner-cache) on, the stored tools are mounted
  read-only into it.

The agent removes the runner root with the work folder when the runner is cleaned up. It never removes a
cache that an image on the machine still uses. Each image's cache takes about 600 MB (9,122 files) under
`/var/lib/gridops-agent/externals`.

These sizes are estimates. They were measured from the official runner 2.338.2 release
(`actions-runner-linux-x64-2.338.2.tar.gz`), the release the pool image installs, not from the pool image
itself. An image that adds files to its runner directory copies more on each start, and one that adds files
to `externals` has a larger cache.

If the agent cannot fill the cache, the prepare fails and the agent logs why. This happens when the image
has no working directory, has no `externals` there, or has a link in `externals` that leads outside it,
and when the agent cannot create the folder. A start also fails when the cache of the runner's image is
missing, for example when the image tag moved since the prepare. GridOps retries such a runner as it retries any failed start (see
[When runners fail to start on a machine](#when-runners-fail-to-start-on-a-machine)).

**Upgrading:** hosts that run such runners need the agent build with this change (#126). An older agent
starts them, but their `container:` jobs fail as described above.

## Git cache

Every ephemeral runner downloads its checkout from GitHub for every job. On a
machine with a slow uplink, many runners checking out at once can saturate it
until `actions/checkout` times out. The Git cache keeps one copy of each
repository on the machine and serves the checkouts from it. It is off unless
you turn it on, and needs no workflow change: `actions/checkout` works
unmodified.

### How runners use it

When `GRIDOPS_AGENT_GIT_CACHE_LISTEN` is set, `gridops-host-agent run` listens
there, and every GitHub runner container it creates gets git configuration
through its environment (`GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_n`,
`GIT_CONFIG_VALUE_n`; the image's git must be 2.31 or newer). The runner passes
its environment to its job steps:

- `http.https://github.com/.proxy = http://<listen address>`
- `http.https://github.com/.sslCAInfo = /etc/gridops-git-cache/ca.pem`

Both apply to git's `https://github.com/` URLs only. curl, the GitHub API,
release downloads and LFS objects do not go through the cache. The agent
mounts its CA certificate read-only at `/etc/gridops-git-cache/ca.pem`. It
mounts nothing else: not the CA key and not the mirrors. A runner gets the
cache only if the listener is up when the runner is created. GitLab runners
and native runners never use it. A `container:` job gets it only when its workflow opts in (see
[Host caches for container jobs](#host-caches-for-container-jobs)).

The listener accepts only `CONNECT github.com:443`. It answers TLS with a
`github.com` certificate signed by a CA the agent creates for the machine in
`<state dir>/git-cache` (certificate `ca.pem`, key `ca-key.pem`, readable by
the agent user only).

### What is cached and what passes through

Every fetch shape `actions/checkout` v4 to v7 sends is served from the
machine's mirror of the repository, once GitHub has confirmed the job's token
reads it (see [Security](#security)):

| Checkout input | Its `git fetch` | Served as |
|---|---|---|
| `fetch-depth: 1` (the default) | `--depth=1 origin +<sha>:refs/remotes/origin/<branch>` | `depth-1` |
| `fetch-depth: N` | `--depth=N …` (`deepen N`) | `deepen N` |
| `fetch-depth: 0` | `origin +refs/heads/*:refs/remotes/origin/* +refs/tags/*:refs/tags/*` (no `deepen`) | `full` |
| `fetch-depth: 0` in a workspace that is already shallow | the same with `--unshallow` (`shallow` lines and `deepen 2147483647`) | `unshallow` |
| `git fetch --deepen=N` in a job | `shallow` lines, `deepen N`, `deepen-relative` | `deepen +N` |
| `fetch-tags: true` on checkout v4/v5 | the fetch without `--no-tags` (`include-tag`, tag objects wanted) | `…, tags` |
| `fetch-tags: true` on checkout v6/v7 | the fetch keeps `--no-tags` and adds `+refs/tags/*:refs/tags/*` (tags wanted by name, no `include-tag`) | its depth (`depth-1`, `deepen N` or `full`), with no `, tags` suffix |
| a `pull_request` event | `+<sha>:refs/remotes/pull/<n>/merge`, a want by commit | by its depth |
| `filter: blob:none`, `tree:0`, `blob:limit=<n>` | `--filter=<spec>` | `…, filter <spec>` |
| `sparse-checkout` (checkout sets `filter: blob:none`), and the lazy blob fetches `git checkout` then makes | `--filter=blob:none`; the lazy fetch sends `shallow` lines, `filter blob:none` and blob wants (thousands at once in a large repository), with no `deepen` | `full, filter blob:none`: served from a shallow or unverified mirror that holds the blobs, since blobs have no history |
| `git fetch --shallow-since` in a job | `deepen-since` | `deepen-since` |

- **A mirror holds what jobs asked for.** It starts shallow: while only
  depth-1 fetches reach it, a commit it lacks is fetched with
  `git fetch --depth=1`. The first fetch that needs more history (every shape
  but `depth-1`, with or without tags or a filter) makes it whole, once, with
  `git fetch --unshallow` (or a fetch without `--depth` into a new mirror); that
  fetch downloads the repository's history. It fetches every commit the
  mirror held at depth 1 again with it, so each of them gets its whole history.
  From then on every fetch into the mirror is incremental (no `--depth`), so it
  downloads only what is new, and the mirror stays whole. A fetch needs
  history only for the commits and tags it asks for: one the mirror answers
  with blobs and trees alone, as a partial clone's lazy blob fetch, is served
  as a `depth-1` fetch is, from a shallow mirror and without a check. Blobs it
  lacks are fetched into it by id, as commits are; since a want it lacks may
  be a commit, that fetch makes a shallow mirror whole.
- **History is served only from a verified mirror.** A mirror can look whole
  on disk and still give a client a pack that lacks history (this happened
  when a reachability bitmap written while the mirror was shallow was trusted
  after it went whole). So after every fetch into a whole mirror the cache
  checks the mirror before it serves history from it. The check makes the
  pack a client would get of every commit in the mirror, the way
  `upload-pack` makes it, reads it into a scratch repository and runs
  `git fsck --connectivity-only` there; it takes seconds. A mirror that holds
  a reachability bitmap fails the check whatever its pack. A fetch that needs
  history waits for the check, at most
  `GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS` from its start, then is served
  from the mirror; past the limit it goes to GitHub while the check carries
  on. A warm-up that fetches into a whole mirror checks it at once, so the
  next job finds it verified. `depth-1` fetches need no check and are served
  throughout.
- **A check outlives a restart.** A check that passes writes
  `gridops-verified` into the mirror, holding a fingerprint of what serving
  history relies on: every ref and the object it names, every file in
  `objects/pack` by name (git names a pack by its content), every loose
  object by its id, and its `shallow` file. After the agent restarts, a
  mirror whose fingerprint still matches is served at once, with no check;
  one with any change to its refs, objects or history since (a fetch, a
  repack, `git gc`, an eviction) is checked again first. A fetch into the mirror, and an
  `upload-pack` that fails on it, delete the file.
- **A mirror that fails its check is rebuilt.** The fetch that found it
  broken, and every history fetch until the rebuild is done, goes to GitHub.
  The next history fetch starts the rebuild: a new mirror is made beside the
  old one with a fetch of that job's commits and their whole history (with
  that job's token), checked the same way, and swapped in while nothing else
  uses the mirror. The old one keeps serving `depth-1` fetches until then,
  and is then deleted. A rebuild that fails is tried again by a history fetch
  10 minutes later at the earliest. Commits the old mirror held and the new
  one doesn't are fetched again on their next miss.
- **No reachability bitmaps.** Every mirror's config says to write none and
  use none (`repack.writeBitmaps=false`, `pack.useBitmaps=false`), and the
  cache's `upload-pack` and `git gc` are told the same whatever the config
  says. A bitmap a mirror holds (one written by an earlier build, a pack's or
  a multi-pack-index's) is deleted when the agent starts and when a job first
  uses the mirror. The other indexes git can keep beside a pack cannot go
  stale when a mirror goes from shallow to whole, and are left alone: git
  writes no commit-graph in a shallow repository and reads none there, and a
  mirror never goes back to shallow; a multi-pack-index without a bitmap, a
  `.rev` file and a `.keep` file record where objects are, or that a pack is
  kept, not which objects a commit reaches.
- **A miss is fetched once, and a job waits for it at most the limit.** When
  the mirror lacks a commit (or tag) a job wants, the cache fetches it from
  GitHub into the mirror, with the job's own token, and the job waits, then
  is served. One fetch runs at a time per repository, and concurrent jobs
  wait for it rather than fetch again; that includes a depth-1 job whose
  commit is missing behind a running `--unshallow`, and any job behind a
  warm-up. No job waits on its mirror longer than
  `GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS` (default 60) from the start
  of its fetch, for the fetch it started or another's: past it, the job's
  fetch goes to GitHub at once, as a miss does without the cache, and the
  cache's fetch carries on in the background (for up to an hour), so the
  next job finds the commit in the mirror. When the cache's fetch fails (a
  reset connection, say), every job waiting on it goes to GitHub at once,
  not after the limit, and none starts another fetch. A job whose commit is
  already in the mirror never waits for a fetch. The cache can't answer
  part of a fetch from the mirror and the rest from GitHub: a fetch is one
  request with one answer, so a job past the limit gets all of it from
  GitHub.
  A fetch into the mirror whose transfer stalls (below 1 KB/s for 60 s) is
  given up, as a failed fetch is: the jobs waiting on it go to GitHub at
  once, and a dead connection doesn't hold the repository's fetch for the
  hour a slow but moving one may take. A fetch into the mirror that fails,
  cut short on a lossy link or stalled, is tried twice more, 2 s and then
  8 s later, each attempt under the stall limit and all of them within the
  hour; the jobs waiting on it go to GitHub only when the last fails (or at
  the limit). Its refspecs go to `git fetch --stdin`, so a fetch of
  thousands of blobs fits.
- **A connection that hangs is given up after 10 s.** On a lossy link some
  connections to GitHub hang while they are set up, most in the TLS
  handshake, and a new one usually works at once. The cache gives every
  connection it makes to GitHub 10 s to be set up: the TCP connect, the
  tunnel through the host's proxy if it has one, and the whole TLS
  handshake.
  - A fetch into the mirror, a job's or a warm-up's, starts again at once on
    a new connection, for as long as they keep hanging, up to 5 minutes;
    then that attempt has failed, and the 2 s and 8 s retries above apply.
    When every connection hangs, a waiting job goes to GitHub at the limit.
    Once a connection is set up this no longer applies: a transfer that
    keeps moving is never cut, and one that stalls is the 60 s rule's.
  - The cache's other requests (the authorization check, `info/refs` and
    anything else passed through, a warm-up's listing, the GitHub App's
    token) are asked again on a new connection, three connections per try.
    Only a request that got no connection is: one GitHub may have received
    is not sent again for this. A fetch passed through is tried up to three
    times (below), so it can open nine.

  git has no setting for this, so the cache follows its own `git fetch`
  through git's HTTP trace (`GIT_TRACE_CURL`, without data and with
  credentials redacted), which it reads in memory and never logs or writes
  to a file. git still makes the connection itself, so TLS stays between git
  and GitHub, and `HTTPS_PROXY` and `NO_PROXY` in the agent's environment
  apply as before. A `git` whose trace the cache can't read is not held to
  the 10 s; the agent warns of it once, without quoting the trace.
- **Busy mirrors are kept warm.** Every
  `GRIDOPS_AGENT_GIT_CACHE_WARM_INTERVAL_SECS` (default 180, plus up to a
  quarter more at random), the cache warms each mirror a job used within
  `GRIDOPS_AGENT_GIT_CACHE_WARM_WINDOW_SECS` (default 3600): it asks GitHub
  for the repository's default branch and branches (`ls-refs` for `HEAD` and
  `refs/heads/` only, so no pull request refs), and fetches into the mirror
  the tips it lacks of the default branch and of the branches whose tip a
  job fetched within the window: at depth 1 while the mirror is shallow,
  incrementally once it is whole. A job's fetch then finds the commit there,
  or little to fetch. A warm-up runs only while no other fetch into that
  mirror runs, and a job waits on it as on any fetch, at most the limit. A
  warm-up that fails backs off: the next waits twice as long after each
  failure after the first, up to 30 minutes, and a warm-up that succeeds
  goes back to the interval. A warm-up does not count as a use of the
  mirror, for the window or for eviction. **Without a GitHub App it uses no
  credential** (see [Security](#security)), so it warms only repositories
  GitHub serves without one: a private repository is listed once, refused,
  logged once and not warmed again until the agent restarts (a 401 or 404; a
  403, which GitHub also gives a request over its rate limit, backs off like
  any failure). Its jobs still get the limit. **With a GitHub App**
  ([below](#warm-private-repositories-with-a-github-app)), every warm-up's
  listing and fetch carry the App's token, so private repositories jobs used
  are warmed too; a 401, 403 or 404 to the token backs off like any failure
  and is tried again, never skipped until a restart. The warm-up still warms
  only the mirrors jobs used within the window: the App never adds a
  repository, and never serves a job.
- **Pull request refs.** Checkout fetches `refs/pull/<n>/merge` by its commit,
  so the cache fetches that commit into the mirror on the first miss, like any
  other. GitHub recomputes the merge commit when the base moves; the new one is
  a new commit, fetched on its first miss.
- Ref listings (`info/refs`, `ls-refs`) always go to GitHub, so refs are never
  stale.
- **What passes through.** Everything else goes to GitHub unchanged: pushes,
  LFS, `want-ref` and `deepen-not` (both name a ref, which the mirror does not
  keep, so it would resolve them stale), filters other
  than those above (`sparse:`, `combine:`), arguments or capabilities the
  cache does not know, and any fetch the mirror can't answer: GitHub's
  authorization answer was unclear, the fetch into the mirror failed or took
  longer than the limit, the object is still missing after it (a real miss),
  or the fetch needs history and its mirror's check did not end within the
  limit, failed, or the mirror is being rebuilt. A stale, empty or broken cache gives the same
  result as no cache.
- **A fetch passed through is asked for again.** The cache holds GitHub's
  answer to a fetch it passes through, up to 256 MiB, before it relays it.
  An answer cut short (or one that sends nothing for the stall limit), a 5xx
  and a 429 are asked for again, twice, 2 s and then 8 s later, so a lossy
  link costs the job a short wait instead of the job. Any other answer, a
  4xx refusal included, is relayed as GitHub gave it. An answer over 256 MiB
  is relayed from there on as it comes, and is no longer asked for again if
  it is cut short. At most two answers are held at once, so this costs the
  agent at most 512 MiB; a third fetch passed through meanwhile is relayed as
  it comes, with a warning that it cannot be asked for again. Ref listings and other traffic are passed through as they
  come, never held.

The agent logs one info line per fetch it serves, naming its shape and the
bytes sent (`Git cache: served a full, tags fetch of acme/widgets from its
mirror: 81234 bytes`), and one warning per fetch it passes through, with the
reason (`Git cache: passed a fetch of /acme/widgets/git-upload-pack to GitHub
(the mirror lacks an object asked for after a refresh): 200 OK`, or `(the
mirror's history is not verified yet)`, `(the mirror failed its check and is
being rebuilt)`, `(the mirror's refresh took over the 60s request limit; it
carries on in the background)`, `(the check of the mirror's history took over
the 60s request limit; it carries on in the background)`, `(the mirror could not be read)`), ending
`after <n> attempts` when GitHub's answer was asked for again, or `; its
answer is over the 268435456 byte buffer, …` when it was relayed as it came.
Each answer asked for again is an info line first (`Git cache: GitHub's
answer to a fetch of /acme/widgets/git-upload-pack passed through failed
(attempt 1 of 3); asking again in 2s: <error>`), and one never got is a
warning (`Git cache: cannot get GitHub's answer to a fetch of … passed
through (…) after 3 attempts: <error>`), the job's answer a 502. Ref listings
and other requests are logged at debug. The fetches into the mirror, the
limit, warm-ups, checks and rebuilds are logged too:

- `Git cache: fetched <n> wanted object(s) of acme/widgets into its mirror at
  depth 1 in 2.1s (1 connection attempt)` (info; `incrementally`, `with its
  whole history (unshallow)`; `for a warm-up` when a warm-up fetched them; `(2
  connection attempts)` when the first hung or its fetch failed), and
  `Git cache: refreshing acme/widgets failed after 30.2s: 3 connection
  attempts: <error>` (warning), logged whether or not a job still waits on
  it. Each connection given up is `Git cache: a connection to GitHub for a
  fetch of acme/widgets was not set up within 10s; trying a new one` (info),
  and each attempt before the
  last that fails is `Git cache: fetching <n> object(s) of acme/widgets into
  its mirror failed (attempt 1 of 3); trying again in 2s: <error>` (info);
- `Git cache: cannot read which of <n> wanted object(s) the mirror <path>
  holds: <error>` (warning): the job's fetch goes to GitHub;
- `Git cache: a fetch of acme/widgets waited the 60s request limit for its
  mirror's refresh; passing it to GitHub while the refresh carries on in the
  background (<n> time(s) since the agent started)` (warning), or `… for its
  mirror's upkeep; passing it to GitHub …` when a `git gc` held the mirror;
- `Git cache: collected the garbage of <path> in <s>s (<why>), after waiting
  <n> s for a quiet moment` (info), once per
  [`git gc`](#disk-use-and-upkeep), where `<why>` is `it had <n> loose objects
  and <n> packs` or `its last was <n> h ago`. It ends `without a quiet moment,
  since the pass's 30 min for waiting had passed` when that is so. A mirror left
  for the next pass is logged too (info);
- `Git cache: warmed acme/widgets, <n> commit(s) fetched, in 1.3s (warm-up
  <n> since the agent started)` (info; a warm-up that found the mirror
  current is logged at debug), `Git cache: warming acme/widgets failed after
  0.4s (<n> in a row, <n> since the agent started); the next warm-up in
  <s>s: <error>` (warning), and, once per repository, `Git cache: GitHub
  refuses to list acme/widgets without a credential (401 Unauthorized), so
  its mirror is not warmed until the agent restarts; …` (info, without a
  GitHub App only). With the App, a refusal of its token is that warning,
  its error `GitHub answered 404 Not Found to the App's token`, and a token
  that cannot be minted is too, its error `cannot mint the GitHub App's
  token: GitHub API request failed (<status>): …`. The agent logs `Git
  cache: warm-ups read private repositories with a token of GitHub App
  <id>, installation <id>, held in memory` (info) when the cache starts with
  the App;

- `Git cache: verified the history in the mirror of acme/widgets in 2.4s`
  (info), once a check passes;
- with [memory for checks](#check-mirrors-in-memory) set, `Git cache: checks
  of the mirrors' history use up to 1024 MB of memory, in /dev/shm` (info)
  when the cache starts, or `Git cache: checks of the mirrors' history run on
  disk, not in the 1024 MB of memory set: <why>` (warning). A check that does
  not use the memory is `Git cache: checking the mirror <path> on disk, not in
  memory: <why>` (info), or `Git cache: checking the mirror <path> in memory
  did not finish, so it is checked on disk: <why>` (info) when it began there;
- `Git cache: the mirror <path> is unchanged since its last check, so its
  history is served` (info), for the first history fetch of a mirror after
  the agent restarts, when its fingerprint still matches, or `Git cache: the
  mirror <path> changed since its last check, so it is checked before its
  history is served` (info) when it does not;
- `Git cache: a fetch of acme/widgets waited the 60s request limit for the
  check of its mirror's history; passing it to GitHub while the check carries
  on in the background (<n> time(s) since the agent started)` (warning);
- `Git cache: verifying acme/widgets failed (first missing object <oid>);
  passing its history fetches to GitHub and rebuilding its mirror` (warning),
  or with `(it holds a reachability bitmap, <file>)`;
- `Git cache: rebuilding the mirror of acme/widgets with the whole history of
  <n> wanted object(s)`, then `Git cache: rebuilt and verified the mirror of
  acme/widgets in <s>s` (info), or `Git cache: rebuilding the mirror of
  acme/widgets failed, …` (warning);
- `Git cache: upload-pack on the mirror of acme/widgets failed after it
  started sending (…): <what git said>; its history is checked again before
  it is served` (warning). The job's fetch has failed by then; the mirror is
  checked again before it serves history, and rebuilt if it fails.
- `Git cache: deleted <n> reachability bitmap(s) from the mirror <path>`
  (info).

### Security

- **The cache holds no GitHub credential to serve a job.** `actions/checkout`
  sends the job's token as an `Authorization` header, and the cache serves a
  job with that header and nothing else. Before it serves from a mirror, it asks GitHub whether the
  header can read the repository (`GET info/refs`). A refusal (401, 403 or
  404) is passed back to the job as GitHub gave it. A positive answer is
  remembered for 5 minutes, keyed by a SHA-256 digest of the header and the
  repository. A job therefore never gets a repository from the cache that its
  token cannot read on GitHub.
- A header lives only in memory for its request, or until the fetch into the
  mirror that request started ends (a rebuild included, and a fetch that
  carries on in the background after the request reached the limit; both can
  outlast the request, which itself goes to GitHub). It reaches a `git fetch`
  only through that process's environment, never its arguments or a file, and
  it is never logged. A mirror's check uses no header: it reads only the
  mirror. A warm-up never uses a job's header: no job's token is kept for it.
- **The GitHub App's token, when one is configured, is the warm-up's
  alone.** Without the App settings the warm-up uses no credential. With
  them, the agent mints a token of the App's installation that may only read
  contents (`contents: read`, asked for on every mint), holds it in memory
  only, and renews it before it expires. It reaches the warm-up's listing as
  a request header and its `git fetch` only through that process's
  environment, as a job's header does: never a URL, a file, a mirror's
  config, a credential helper, a child's arguments, a log line or anything a
  job container is given. The part of the cache that serves jobs never sees
  it, and a job's own token still decides what the job may read. The App's
  key is read once, at start, from the file
  `GRIDOPS_AGENT_GIT_CACHE_APP_KEY_FILE` names.
- Listen on a bridge address the runners reach, never on `0.0.0.0`. Any
  address you listen on makes the agent a `github.com` proxy for everything
  that can reach it.
- Mirrors are never mounted into containers, so a job can't read another
  repository's objects. Checkouts are self-contained (no alternates), so
  Docker actions and `container:` jobs that run git on the workspace keep
  working.

### Turn it on

On Linux, add the setting with a drop-in, then restart the agent. Use the
docker0 gateway (`ip -4 addr show docker0`) or the gateway of the network your
runners use:
```sh
sudo systemctl edit gridops-host-agent
# [Service]
# Environment=GRIDOPS_AGENT_GIT_CACHE_LISTEN=172.17.0.1:7878
sudo systemctl daemon-reload && sudo systemctl restart gridops-host-agent
```

The agent logs `Git cache: listening on …` when it starts. If it cannot bind
the address yet (`docker0` not up after a reboot, say), it logs
`Git cache: cannot listen on <address> (<error>); retrying in <n> s` (for each
of the first five attempts, then at most once a minute) and keeps trying, from
1 s doubling to every 60 s, for as long as it runs, logging
`Git cache: listening on …` once it can; runners created meanwhile get no
cache. An unspecified address (`0.0.0.0` or `::`) is refused, since no runner
can reach it: the agent logs an error naming the setting and runs without the
cache, as it does when the cache can't start at all.

- The agent's host needs `git` 2.31 or newer on the agent user's `PATH`.
- A profile with its own Docker network (or `GRIDOPS_AGENT_DOCKER_NETWORK`)
  must be able to reach the listen address. git does not fall back when its
  proxy is unreachable, so a runner that can't reach the address can't check
  out.
- A runner keeps the configuration it was created with. After you change or
  remove the setting, recycle persistent runners. Ephemeral runners pick up the
  change with their next job.
- With `GRIDOPS_AGENT_HELPER_SOCKET` set, the cache does not start (the agent
  logs a warning).

### Warm private repositories with a GitHub App

Without it, the warm-up warms public repositories only. To warm the private
repositories jobs check out on this machine as well, give the agent a GitHub
App installed on them:

1. Create a GitHub App (or use one) with the repository permission
   **Contents: Read-only** and nothing else it needs here. Install it on the
   repositories, or the organisation, whose checkouts this machine's jobs
   make, and note the App's id and the installation's id (the number at the
   end of the installation's settings URL).
2. Generate a private key for the App and put it where only root can read
   it, outside the agent's state directory and every job mount:
   `/etc/gridops-agent/git-cache-app-key.pem`, owned by root, mode `0400`.
3. Add the three settings with a drop-in. systemd's `LoadCredential=` copies
   the key into the service's private credentials directory (`%d`), which
   only the agent's user can read and no job container is given, so the
   agent's user never needs to read the root-only file:

   ```sh
   sudo systemctl edit gridops-host-agent
   # [Service]
   # LoadCredential=gridops-git-cache-app-key:/etc/gridops-agent/git-cache-app-key.pem
   # Environment=GRIDOPS_AGENT_GIT_CACHE_APP_ID=123456
   # Environment=GRIDOPS_AGENT_GIT_CACHE_APP_INSTALLATION_ID=7890123
   # Environment=GRIDOPS_AGENT_GIT_CACHE_APP_KEY_FILE=%d/gridops-git-cache-app-key
   sudo systemctl daemon-reload && sudo systemctl restart gridops-host-agent
   ```

   On macOS, keep the key in a file of its own, mode `0600`, outside the
   state directory, and set the three variables in the LaunchAgent.

The settings are all or nothing. None set: the warm-up warms public
repositories only, and nothing is logged. Only some set, an id that is not a
whole number, or a key file that cannot be read or holds no RSA private key:
the agent logs a warning naming the setting (never the key) and runs the
cache without the App. It never stops the agent.

- The token is of one installation. A repository it does not reach gets 404
  to every warm-up, which backs off (up to every 30 minutes) and logs a
  warning each time; the job's own checkout is unaffected.
- **Not on a machine granted native trust.** Native jobs run as the agent's
  user on the host, so they can read whatever the agent can, the App's key
  included. Configure the App only on machines whose jobs all run in
  containers.

### Disk use and upkeep

Each repository has one bare mirror at
`<state dir>/git-cache/mirrors/github.com/<owner>/<repo>.git`. While it is
shallow, the first fetch of a commit costs about a depth-1 snapshot of the
repository, and a later commit adds only what changed. Once a job needs more
than depth 1, the mirror holds the whole history of what jobs fetched: about the
size of a bare clone of the repository (`git count-objects -vH` in a full clone
shows it as `size-pack`). That is often several times the snapshot, and for a
repository with years of history, large binaries or many branches it can be
much more: size `GRIDOPS_AGENT_GIT_CACHE_MAX_GB` for the whole mirrors of the
repositories a machine builds, not their snapshots. New commits add only what
changed.

Every hour the agent drops the commits and tags no job has fetched (and no
warm-up has fetched) for 7 days
(history they share with newer ones stays) and, while the mirrors
are over `GRIDOPS_AGENT_GIT_CACHE_MAX_GB` (default 20), removes the least
recently used mirror whole. A removed mirror fills again on demand.

**`git gc` runs only when a mirror is due (#413).** It rewrites the whole
mirror, which on a busy CI host is a large write. The hourly pass runs
`git gc --prune=now` (writing no reachability bitmap) on a mirror only when:

- it has at least 6,700 loose objects or 50 packs, the limits git itself uses
  for `git gc --auto`, so a fetch never searches more than that for long; or
- its last `git gc` was 24 hours ago or more and there is something to collect:
  more than one pack, a loose object, or commits dropped since.

Until then, what a dropped commit held stays on disk and counts toward
`GRIDOPS_AGENT_GIT_CACHE_MAX_GB`.

The time of a mirror's last `git gc` is that of an empty file in it,
`gridops-gc`, so restarting the agent does not start the 24 hours again. A
mirror without the file (from an older agent, or new) gets it at the next pass,
and its 24 hours start then. An empty `gridops-dropped` says that commits were
dropped since.

**It waits for a quiet moment.** A `git gc` that is due waits until no runner is
being prepared or started, and none was, no GitHub runner picked up a job and no job
fetched through the cache in the last 5 minutes. That keeps it away from the
checkouts and installs of jobs that are starting. A pass stops waiting
30 minutes after its first wait and collects its due mirrors anyway, so a machine
that is never quiet still gets its upkeep. The wait delays no fetch: it holds no
lock on a mirror, and the pass takes a mirror only when nothing uses it. One
still in use after the 30 minutes gets 30 seconds more, then is left for the next
pass, which the agent logs.

A `git gc` that has started is not interrupted. That repository's jobs wait for
it, at most `GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS`, then go to GitHub; on
a whole mirror it takes longer than on a shallow one.

A check of a whole mirror writes a copy of its pack beside it, in
`<owner>/.verifying-<id>`, and deletes it when it ends (or, with
[memory set for it](#check-mirrors-in-memory), keeps the copy off the disk);
a rebuild makes the new
mirror in `<owner>/.creating-<id>` and moves the old one to
`<owner>/.replaced-<id>` before deleting it. While a rebuild runs, the
repository takes about twice its mirror's size on disk. None of these counts
toward `GRIDOPS_AGENT_GIT_CACHE_MAX_GB`. The hourly upkeep deletes any of them
a crash left, once it is 6 hours old.

### Check mirrors in memory

Each check writes a full copy of the mirror's history, and one follows every
fetch that changes a whole mirror: for a large, busy repository that is
hundreds of MB written to the disk every few minutes. To keep those copies in
memory, set aside an amount for them (Linux only):

```sh
sudo systemctl edit gridops-host-agent
# [Service]
# Environment=GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB=1024
sudo systemctl daemon-reload && sudo systemctl restart gridops-host-agent
```

- **Leave the amount out of the machine's runner budget.** The agent does not
  know how much memory GridOps has promised to runners, so nothing else keeps
  the two apart: lower the memory in the machine's
  [budget](#capacity-each-machines-budget) by this amount.
- **How much.** A check needs about the size of its mirror's `objects` folder
  and an eighth more. The amount is for all checks together: with room for one
  copy, a second check at the same time runs on disk. 1024 is enough for a
  mirror of about 900 MB.
- **Where.** The copy goes in `/dev/shm`, the host's memory file system, in a
  new directory with a random name that only the agent's user can enter. The
  agent checks that it is a tmpfs before each use. It mounts nothing from
  `/dev/shm` into a runner or job container, and a container's own `/dev/shm`
  is not the host's. The systemd unit needs no change.
- **When the disk is used instead.** The check is the same either way, and
  goes to disk at once, without waiting for room, when the copy does not fit
  in what is left of the amount or in `/dev/shm`, or when the machine's
  available memory (`MemAvailable`) is less than the copies need plus 1 GiB. A
  copy that outgrows its room part way is removed, and the check runs again on
  disk. Running out of memory never marks a mirror as broken, rebuilds it or
  fails a job.
- **A memory limit on the agent's service.** The shipped unit sets none. The
  kernel counts the copy as the agent's own memory, so with a `MemoryMax=` or
  `MemoryHigh=` on the unit, or on a slice above it, the agent also keeps
  1 GiB free under that limit and otherwise uses the disk. Set the limit at
  least the amount plus 1 GiB above what the agent uses without it. On a host
  with cgroup v1 the agent does not read the limits and always uses the disk.
- **Turn it off** by removing the setting or setting it to `0`, then
  restarting the agent. A copy that a killed agent left in memory is removed
  when the agent next starts with the Git cache on, whatever this setting is
  then. While the Git cache is off, the copy stays until the machine reboots.

## Package cache

On a machine with a slow uplink, each Docker runner downloads its jobs' npm packages, crates and Composer
archives again, because every runner is a fresh container with empty caches. The package cache shares
them between the machine's runners, so a machine downloads each package once. It is off
unless you turn it on for a machine.

### What is shared

With `GRIDOPS_AGENT_PACKAGE_CACHE=on`, every **GitHub** runner container the agent creates gets:

- The folder `<state dir>/package-cache` (`/var/lib/gridops-agent/package-cache` with the systemd unit),
  mounted read-write at `/gridops-cache`. The agent creates it, with `npm/`, `cargo/`, `composer/files/`
  and `composer/repo/` in it (mode 0755), before each runner starts.
- `npm_config_cache=/gridops-cache/npm`, so `npm ci` and `npm install` use the shared npm cache. A job
  that passes its own `--cache` or sets its own `npm_config_cache` still uses its own; a `cache` line in
  an `.npmrc` does not, because npm ranks environment variables above every `.npmrc`.
- `CARGO_HOME=/gridops-cache/cargo`, so the crates.io index, the crate files, their extracted sources and
  git dependencies are shared. The image's `cargo`, `rustc` and `rustup` stay on `PATH` from the image
  (`/usr/local/cargo/bin` in pl-runner), and the toolchains stay in `RUSTUP_HOME`.
- `COMPOSER_CACHE_FILES_DIR=/gridops-cache/composer/files` and
  `COMPOSER_CACHE_REPO_DIR=/gridops-cache/composer/repo`, so Composer's downloaded archives and its
  repository metadata (from Packagist, packages.drupal.org and the like) are shared. Composer's `vcs/`
  folder, where it keeps a Git mirror of each package installed from source, is not: Composer updates
  those mirrors in place, and two jobs updating one at once can fail on Git's ref locks. It stays in each
  job's own home. Composer keeps its archives under 300 MiB itself (its `cache-files-maxsize`, which no
  variable overrides): about one large project's dependencies. A machine whose jobs need more downloads
  the least recently used again.
- `GRIDOPS_HOST_CACHE=on`, a signal for workflows (see below).
- npm's network and log settings, for a lossy link: `npm_config_fetch_timeout=60000` (a request that
  receives nothing for a minute gives up, not after npm's default 5; it is an idle timeout, so a large
  download that keeps moving is never cut; a request with no answer is asked for again, but npm never
  asks again for a response that goes silent part-way, so that one fails sooner rather than
  differently), `npm_config_fetch_retries=4`,
  `npm_config_fetch_retry_mintimeout=2000` and `npm_config_fetch_retry_maxtimeout=20000` (asked for
  again up to 4 times, 2 s to 20 s apart), and `npm_config_logs_max=200` (npm keeps its last 200 debug
  logs, with each request's timing, in `<state dir>/package-cache/npm/_logs`; its default is 10; the
  agent's own `npm cache verify` keeps the same 200). A job
  that needs other values sets them as command-line flags or as its own `npm_config_*` variables in the
  workflow's `env:`; the same settings in a committed `.npmrc` are overridden by these.

GitLab runners and native runners never get it. No build output is shared: no target directory and no
sccache, because a build folder written by two jobs at once is not safe, and on a slow uplink the
downloads are the cost, not the compile.

The cache is in the runner container, so it serves the steps that run there. The steps of a
`container:` job run in another container, which the runner creates: they get the cache only when the
workflow opts in (see [Host caches for container jobs](#host-caches-for-container-jobs)). Docker actions
never do.

It needs the agent to run its runtimes in-process. With `GRIDOPS_AGENT_HELPER_SOCKET` set, the agent logs
a warning and leaves the cache off.

### Turning it on

On Linux, add the setting with a drop-in, then restart the agent:
```sh
sudo systemctl edit gridops-host-agent
# [Service]
# Environment=GRIDOPS_AGENT_PACKAGE_CACHE=on
# Environment=GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB=30
sudo systemctl daemon-reload && sudo systemctl restart gridops-host-agent
```

Runners started after the restart get the cache. If the agent cannot create the cache's folders (the
state directory is missing or the agent may not write to it), each GitHub runner's start fails with a
configuration error, and the agent logs why: a runner is never started without the cache it was
configured with.

### Concurrent jobs

Several jobs on the machine use the cache at once. npm's cache is content-addressed, written atomically
and checked against the lockfile's `integrity` on every read, so a damaged entry is downloaded again,
never used. Cargo keeps its own lock files (`.package-cache`, `.package-cache-mutate`, `.global-cache`) in
the root of `CARGO_HOME`. That root is shared, and Cargo locks those files with `flock`, which holds across
containers on one host file system. So two jobs download and extract crates one after the other, exactly
as two `cargo` processes on one machine do.

### Trust

Every job on the machine can write to the cache, so one job can plant content that another job then
uses. npm checks integrity on read, but Cargo trusts an extracted source folder that is marked complete.
The hourly [integrity pass](#integrity-pass) evicts a crate whose `.crate` does not match the index, but
it does not compare an extracted folder with its `.crate`, and a job can still plant content between
two passes.
Turn the cache on only on machines whose jobs are all trusted to the same degree. That already holds on a
machine whose profiles share the host Docker socket, because such jobs can reach the whole host.

Moving `CARGO_HOME` also moves what Cargo keeps there besides downloads:

- `cargo install` puts tools in `/gridops-cache/cargo/bin`, which is shared and not on `PATH`.
- `cargo login` writes its `credentials.toml` there, where every later job on the machine can read it.

The cache is made for runner images that run as root, as pl-runner does. In an image that runs its jobs
as another user (GridOps' own CI image ends with `USER runner`), jobs cannot write to the cache's folders,
and Cargo fails on an unwritable `CARGO_HOME`. Don't turn the cache on for machines that run such images.

### Disk and cleanup

Every hour the agent adds up the cache's size. When it is over `GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB`
(default 30) and none of the agent's runner containers is running, the agent empties it: it moves the
folder aside, creates fresh empty `npm/`, `cargo/` and `composer/` folders in its place, and deletes the old files with a
throwaway container from the image of the last runner that used the cache (the files a job wrote belong
to root, so the agent cannot delete them itself). No job loses files mid-use, because a runner's start
waits while the agent checks. The next jobs fill the cache again on demand.

- Every runner container of the agent counts, GitLab runners included. A machine that always runs a
  runner, such as one with a persistent runner, never has its cache emptied.
- Until a runner has used the cache since the agent started, there is no image to empty it with, so the
  agent leaves it as it is.
- If the throwaway container fails, or the agent stops before it finishes, the moved-aside folder
  (`package-cache.emptying-<id>`) stays. The agent deletes it at the first check after a runner has
  used the cache since the agent started, because it needs that runner's image. With the setting turned
  off it is never deleted: remove it by hand with `sudo rm -rf`.

Turning the setting off stops new runners from getting the cache. The folder stays: remove
`<state dir>/package-cache` by hand. Its files belong to root, so use `sudo rm -rf`.

### Integrity pass

Every cached item is checked by hash, and one that fails is removed so the next job downloads it again,
instead of the job breaking or using it. Right after the hourly size check (when that check did not
empty the cache), the agent runs an integrity pass. Like the emptying, it works only while none of the
agent's runner containers is running, from the image of the last runner that used the cache, and it is
skipped until a runner has used the cache since the agent started.

- **Cargo.** Cargo checks a `.crate` against the index only when it downloads it, and uses an extracted
  source folder marked complete as it is. The pass hashes each `registry/cache/<index>/<name>-<version>.crate`
  with SHA-256 and compares it with the checksum Cargo recorded for that version in its index cache
  (`registry/index/<index>/.cache/`). It evicts:
  - a `.crate` whose hash differs (`hash-mismatch`), or for which no checksum can be found
    (`no-checksum`), together with its extracted `registry/src/<index>/<name>-<version>/`;
  - an extracted source folder whose `.crate` is gone (`orphan-src`).

  Cargo then downloads the crate again and checks it against the index and `Cargo.lock`. Every job can
  write to the cache, so the pass never follows a link: a link or another unexpected file at an entry is
  evicted, never read through. The hashing runs while runners may be working; just before deleting, with
  starts held back, the agent checks that no runner is running and hashes the candidates again. One
  throwaway container from the runner image deletes them, each source folder's `.cargo-ok` marker first,
  so a deletion cut short leaves a folder Cargo extracts again.
- **Composer.** Composer checks an archive against the `shasum` in `composer.lock`, but Drupal.org and
  `codeload.github.com` archives usually have an empty one, and it uses its repository metadata as it
  is. The pass checks that each `composer/files/<vendor>/<package>/*.zip` ends with a zip's directory
  record and that each `composer/repo/<repository>/*.json` parses, and evicts one that does not
  (`not-a-zip`, `not-json`), and anything else that is not what Composer writes there
  (`unexpected`): at the vendor, package and repository levels anything but a folder, inside
  them anything but a plain file, a folder or a link included. This catches an archive cut short or damaged, not a planted one (see
  [Trust](#trust)). It follows no link, and deletes the same way as the Cargo half.
- **npm.** `npm ci` already checks every package against the lockfile, but nothing removes damaged or
  unreferenced entries. The pass runs `npm cache verify` on the shared npm cache in a container named
  `gridops-npm-verify-<id>`, which re-hashes every entry, drops corrupt ones and garbage-collects
  unreferenced content. The next `npm ci` downloads anything missing.

A runner's start never waits for the pass for more than a few seconds. The Cargo deletion takes seconds.
A GitHub start that arrives while `npm cache verify` runs **cuts it short**: the agent removes the
verify container (`docker rm -f`) and lets the start go ahead, and the verify runs again at the next
hour. npm writes each cache entry atomically, so a verify cut short leaves the cache valid. A start that
arrives while the pass is under way, before the verify begins, puts the verify off to the next hour in
the same way.

The agent logs each eviction (path, reason, bytes) and a summary at info, and a verify cut short at info.
A failed `npm cache verify` or deletion is logged as a warning with Docker's error; it never stops the
agent, and the pass is tried again the next hour.

### Skipping a workflow's own dependency cache

On a machine with the cache, installs are already served from the machine, and a GitHub Actions cache
save or restore only costs uplink time: on a high-loss link, 13 to 26 minutes per save, against seconds
elsewhere. So a workflow that runs on GridOps gates its own caches off there.

The gate is one step. A detect step copies `GRIDOPS_HOST_CACHE` into `$GITHUB_ENV`, and every cache
step after it in the **same job** reads `env.GRIDOPS_HOST_CACHE` (the variable only exists for the
steps after the one that writes it):

```yaml
- name: Detect the GridOps host package cache
  shell: bash
  run: echo "GRIDOPS_HOST_CACHE=${GRIDOPS_HOST_CACHE:-off}" >> "$GITHUB_ENV"
- uses: actions/setup-node@v6
  with:
    node-version: 22
    cache: ${{ env.GRIDOPS_HOST_CACHE != 'on' && 'npm' || '' }}
    package-manager-cache: ${{ env.GRIDOPS_HOST_CACHE != 'on' }}
- uses: actions/cache@v4
  if: ${{ env.GRIDOPS_HOST_CACHE != 'on' }}
  with:
    path: ~/.cargo
    key: cargo-${{ hashFiles('Cargo.lock') }}
```

- **`cache:`** of `actions/setup-node`, `setup-python`, `setup-java` and `setup-go`: the gated
  expression, or `false`. `setup-go` v4 and later caches when `cache:` is left out, so it needs one.
- **`package-manager-cache:`** of `actions/setup-node`: v5 and later turn it on when it is left out.
  Gate it, or set it to `false`.
- **`if:`** of `actions/cache`, `actions/cache/restore` and `actions/cache/save`: the gate.

A **container job** (`container:` in a workflow) gets `GRIDOPS_HOST_CACHE` only when it opts in to the
host caches: its step that runs `env.sh` is its detect step (see
[Host caches for container jobs](#host-caches-for-container-jobs)). Without it, its detect step writes
`off`, and its caches run as they do elsewhere.

#### The rules

The rules are shared with playbook's checker, which runs them in CI: the canonical copy is playbook's
[`workflow/cache-gate/rules.md`](https://github.com/Performant-Labs/playbook/blob/main/workflow/cache-gate/rules.md),
and GridOps keeps a byte-identical copy, with its fixtures, in `testdata/cache-gate/`. Workflows
(`.github/workflows/*.yml` and `*.yaml`) and composite actions (`.github/actions/**/action.yml` or
`action.yaml`) are parsed as YAML. Steps are counted from 0 within their job, and a composite action's
steps are reported as job `(composite)`.

| Rule | Fires on |
|---|---|
| CG1 | An ungated cache: a setup action's `cache:` that is set, not `false` and not gated; `setup-go` v4+ with no `cache:`; or an `actions/cache` step whose `if:` is not the gate. |
| CG2 | setup-node's package-manager cache left on: v5+ with no `package-manager-cache:` (a ref that is not a version, such as a SHA, counts as the newest), or one that is neither `false` nor gated. |
| CG3 | A gate with no detect step before it in the same job: the gate is always open there. Not applied inside a composite action, which inherits the calling job's environment: its detect step goes in the calling workflow, before the step that uses the action. |

#### The daily scan

Once a day, at a jittered time, the reconciler scans every repository that ran a job on a GridOps runner
in the last 30 days. It reads the files above from the default branch through GitHub's contents API,
one repository at a time, and checks them. It reports on the Fleet health page, in **Areas of concern**:

- each finding is a warning naming the repository, file, job, step and rule, with the rule's fix as its
  detail. It clears at the first scan that no longer finds it.
- a file that is not valid YAML is a warning of its own, with the parser's message.
- a repository the scan could not read (GitHub answered 404 or 403, refused a token, or rate-limited the
  scan) is an info concern, "could not scan", with the reason. It is never taken as a pass. A rate limit
  also stops that day's scan, and the next day's scan starts again.

#### Turning the scan on

There are no settings of its own. The scan uses the GridOps GitHub App the reconciler already holds (its
id and private key, from the runtime secrets or `GITHUB_APP_ID` / `GITHUB_APP_PRIVATE_KEY`). It mints a
token for each repository alone that can only read contents. Each installation must have accepted the
App's **Contents** permission: until it has, its repositories are "could not scan". With no App
credential the scan is off, and the reconciler logs one line saying so each day.

## Host caches for container jobs

A `container:` job's steps run in a container the runner creates itself, so none of the variables or
mounts the agent gives a runner container reach them: `actions/checkout` goes straight to GitHub, and
Composer and npm download everything again. On a high-loss link that costs a container job minutes per
step. A workflow can opt each container job in to the [package cache](#package-cache) and the
[Git cache](#git-cache) of the machine it runs on.

### What the agent publishes

At every start the agent prepares `<state dir>/container-job` (mode 0755) and writes in it:

- `env.sh`, always: a script that prints, one `NAME=value` per line for `$GITHUB_ENV`, the variables
  below. It prints `GRIDOPS_HOST_CACHE=off` when the machine has no package cache.
- `cache.env`, while the package cache is on: exactly the variables a runner container gets with it
  (`npm_config_cache`, `CARGO_HOME`, Composer's two folders, `GRIDOPS_HOST_CACHE=on`, npm's network
  settings).
- `git-cache.env`, `git-cache.address` and `ca.pem`, while the Git cache is configured: git's
  configuration for the listener (the same `GIT_CONFIG_*` a runner container gets, with the CA at
  `/gridops-host/ca.pem`), the listener's address, and its CA certificate. `env.sh` prints the git
  configuration only when the listener accepts a connection within 3 seconds, so a stopped listener
  never fails a checkout: the job then fetches from GitHub.

It removes the files of a cache that is off, so a job never sees a cache the machine no longer has. Jobs
mount the folder read-only, so no job can change what another job's step prints.

### Opting a job in

Add the two volumes and one step **before** `actions/checkout`:

```yaml
jobs:
  test:
    container:
      image: harbor.example/pl-runner:1.70.4
      options: --user root
      volumes:
        - /var/lib/gridops-agent/package-cache:/gridops-cache
        - /var/lib/gridops-agent/container-job:/gridops-host:ro
    steps:
      - name: Use the GridOps host caches
        shell: bash
        run: bash /gridops-host/env.sh >> "$GITHUB_ENV" || echo "GRIDOPS_HOST_CACHE=off" >> "$GITHUB_ENV"
      - uses: actions/checkout@v4
      # ... later steps see the variables
```

- The step is the job's detect step for its own caches (see
  [Skipping a workflow's own dependency cache](#skipping-a-workflows-own-dependency-cache)): gate them
  on `env.GRIDOPS_HOST_CACHE` after it.
- The paths are the systemd unit's state directory. On another runner (a GitHub-hosted one, or a
  machine without the agent) Docker makes the two folders empty, `env.sh` is missing, and the step writes
  `GRIDOPS_HOST_CACHE=off`: the job runs as it does without the opt-in.
- The job's image must have `bash` and must run its steps as root (`--user root`), as for the package
  cache in a runner container. git must be 2.31 or newer.
- A job on a machine where the package cache is off still mounts `package-cache`, which Docker then
  makes as root. When the cache is turned on later, the agent finds a folder it cannot write, moves it
  aside to be emptied, and makes it again.

### What it covers

| Step | With the opt-in |
|---|---|
| `actions/checkout` and later `git fetch` from `https://github.com/` | served from the machine's mirror, after GitHub confirms the job's own token reads the repository, as for a runner container |
| `composer install` | archives (including `codeload.github.com` and Drupal.org zips) and repository metadata from the machine; packages installed from Git source still clone in each job |
| `npm ci`, `npm install` | the machine's npm cache, with npm's network settings |
| Cargo | the machine's Cargo home |

It does not cover setup actions that install a tool (`setup-node`, `setup-php` and the like): a container
job sees an empty tool cache (see [Runner cache](#runner-cache)). Use the tools in the job's image
instead where it has them.

A container job in its own network (one with `services:`) reaches the listener's address on the
machine's Docker bridge (`172.17.0.1` by default) through the host, as a runner container does.

## Runner cache

On a machine with a slow uplink, every GitHub runner container still downloads, in every job, each
action it uses (`actions/checkout`, `actions/setup-node`, ...) and each tool version a setup action
installs (a Node release is about 30 MB), because each runner is a fresh container. The runner cache
keeps both on the machine. It is off unless you turn it on for a machine.

The rule for everything in it: **every cached item is checked against a SHA-256 recorded when it was
made, and one that does not match is removed rather than used.** A job never runs on unverified
content, and never fails over a damaged cache: the runner then downloads what it needs from GitHub
itself, as it would without the cache.

### What is cached

With `GRIDOPS_AGENT_RUNNER_CACHE=on`, every **GitHub** runner container the agent creates gets the two
parts below. GitLab runners and native runners never do. Everything lives under
`<state dir>/runner-cache/` (`/var/lib/gridops-agent/runner-cache` with the systemd unit).

**Action archives.** The runner reads `<owner>_<repo>/<sha>.tar.gz` from the folder named by
`ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE` instead of downloading that action at that commit. The agent
mounts `runner-cache/actions` **read-only** at `/gridops-runner-cache/actions` and sets the variable,
so jobs cannot write to it.

- *What gets cached.* When the agent cleans up a runner, it reads the runner's worker log
  (`_diag/Worker_*.log`). The runner writes a line `Check if action archive '<owner>/<repo>@<sha>'
  already exists in cache directory '...'` for every action it looks up, cached or not, including
  the actions inside composite actions. Each action named there that is not cached yet is queued.
  The log is copied out of the container before it is removed; a runner sharing the Docker socket
  writes it in its runner root on the host, where the agent reads it. The job can write to the log,
  so the read is bounded: at most 16 log files and 64 MiB in all, and the first 256 distinct actions.
- *How an archive is built.* A background worker, one action at a time, fetches exactly that commit
  with git (`git fetch --depth=1 https://github.com/<owner>/<repo>.git <sha>`, anonymously), which
  checks every object against its hash and the commit against the SHA. It then writes
  `git archive --format=tar.gz --prefix=<owner>-<repo>-<sha>/ <sha>`, the layout of GitHub's own
  tarball, records its SHA-256 in `<sha>.tar.gz.sha256`, and puts both in place. A private action
  cannot be fetched anonymously: it is skipped and logged, and its jobs download it as before. A
  build that fails leaves nothing behind.
- *Verify on use.* Before it creates each runner container, the agent hashes every archive and
  compares it with its `.sha256`. An archive that does not match, cannot be read or has no `.sha256`
  is deleted (logged at info), so that runner downloads the action itself; its worker log names the
  action again, which queues a fresh build.

**Tools.** The agent keeps a store of the tool folders setup actions leave behind, one **unit** per
tool, version and architecture: `tools/store/<tool>/<version>/<arch>.unit/` holds `<arch>/` (the
files, in the layout of `@actions/tool-cache`) and the empty `<arch>.complete` marker that
`@actions/tool-cache` checks. Beside it is its manifest `<arch>.unit.sha256`: a first line holding
the SHA-256 of the list that follows, then every folder, every file with its mode and SHA-256, and
every link with the SHA-256 of its target, in `<arch>/`. The marker is not hashed, but a unit without
it fails the check. `<arch>` is named as Node's `os.arch()` names it (`x64`, `arm64`).

- *Per runner, nothing copied.* When the runner starts, each unit of the machine's own architecture
  that has its manifest is mounted at `<tool cache>/<tool>/<version>`, so a setup action finds
  `<version>/<arch>` and `<version>/<arch>.complete` there and uses the cached tool. The mount is an
  **overlay**: the unit is its read-only lower layer, and the runner's own folder
  `tools/overlays/<environment id>/<tool>/<version>/` holds its `upper` and `work` layers. A job can
  write into a cached tool as on GitHub's runners (`npm install --global` with the cached Node, `pip
  install` into the cached Python's prefix), but its writes land in its own upper layer: no job, root
  included, can change the store. Docker makes each overlay as an anonymous volume of its `local`
  driver (`type=overlay`, with `volume-nocopy`), labelled with the runner's environment, so the
  agent needs no privilege of its own; the volumes go with the container (`docker rm -v`). A unit
  whose path an overlay option cannot hold (one with a `,`, `:` or `"`) is bind-mounted read-only
  instead. The tool cache is:
  - for a runner that does not share the Docker socket, its own folder
    `tools/runners/<environment id>`, mounted read-write at `/gridops-runner-cache/tools` and named by
    `RUNNER_TOOL_CACHE` and `AGENT_TOOLSDIRECTORY`;
  - for a runner whose profile shares the Docker socket, its work folder's `_tool`, which already is
    its tool cache: the agent adds no second pair of variables.

  The agent makes the tool cache, each `<tool>/` and each `<tool>/<version>/` mount point itself,
  mode 0777, before it creates the container, so Docker never makes one as root. On the machine
  itself, where the mounts do not exist, they are empty folders with no marker. A **container job**
  (`container:` in a workflow) of a socket-sharing runner gets the work folder from the machine, not
  through the runner's mounts, so it sees only those empty folders: a clean cache miss, and a folder
  it can download into. Its jobs work as without the cache.
- *Another architecture of a stored version.* A job that installs another architecture of a version
  the store has (for example `setup-node` with `architecture: x86` on an x64 machine) writes it into
  its upper layer, so it works, but it is never harvested: it goes with the runner. Units of another
  architecture (`arm64` on an x64 machine, or an `x86` or `amd64` a third-party action named) are
  stored but never mounted: they count against the limit and expire after 30 days.
- *Harvest.* When the agent cleans up a runner, after the container is removed (so no process of the
  job can still write), a throwaway container of the runner's own image first gives everyone read
  access to every file and folder in the runner's tool cache (the job ran as another user, and may
  leave files only that user can read). It follows no link and changes nothing else. The cleanup
  sees the tool cache as the machine does, without the mounts. Each `<tool>/<version>/<arch>` in it
  that has its `.complete` marker, and whose unit the store does not have yet, is copied, while
  hashed, into an agent-owned staging folder, made a unit there with its manifest, and moved into
  the store. An empty mount point has no marker, so it is never taken, and a container job's own
  download of a stored version is not stored again. Harvest never follows a link: it refuses a
  whole entry that holds an absolute link, a link that leads outside the entry, or anything that is
  not a file, folder or link. A job's writes into a mounted unit are in its overlay folder, which
  harvest never reads. Then the runner's folder and its overlay folder are removed, mount points and
  all; the store is never among the folders a cleanup harvests from, makes readable or removes.
- No folder is writable by two running jobs, so jobs never write over each other.
- *A store from before.* An agent that finds tools in the earlier layout
  (`tools/store/<tool>/<version>/<arch>/` beside `<arch>.sha256`) converts them into units when it
  starts, and again at each hourly pass, by renames: nothing is copied. An entry it cannot convert is
  removed.

A runner's own folder and its overlay folder belong to that runner: Cleanup removes them, a failed
start removes them, and the hourly pass removes one that is older than an hour and whose runner has
no container left (a stopped container that still waits for its cleanup keeps it).

### Turning it on

On Linux, add the settings with a drop-in, then restart the agent:
```sh
sudo systemctl edit gridops-host-agent
# [Service]
# Environment=GRIDOPS_AGENT_RUNNER_CACHE=on
# Environment=GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB=10
sudo systemctl daemon-reload && sudo systemctl restart gridops-host-agent
```

Runners started after the restart get the cache. It needs the agent to run its runtimes in-process:
with `GRIDOPS_AGENT_HELPER_SOCKET` set, the agent logs a warning and leaves the cache off. A failure
of the cache (a folder it cannot create, a mount point it cannot make) is logged, and the runner starts without
that part of the cache; it never stops a runner from starting or being cleaned up.

### Integrity and trust

- **Action archives** are verified by construction: git checks the content against the commit SHA
  the runner asked for, so the archive is exactly that commit. Its SHA-256 then guards it on disk.
- **Tools** come from a job: what a setup action wrote into the runner's tool cache. The manifest
  protects a stored tool against damage *after* it was harvested (a disk error, a truncated file, a
  change by hand): such a unit is evicted at the next hourly pass. Jobs cannot write the store (it is
  an overlay's read-only lower layer, or a read-only mount), so that pass is its only re-hash, and a
  Start only lists it. It does not protect against a job
  that planted content in its own tool cache before the harvest; the next runners on the machine get
  that content. This is the same machine-level trust the [package cache](#trust) already accepts:
  turn the cache on only on machines whose jobs are all trusted to the same degree.

### The hourly pass, last use and expiry

Every hour the agent:

- re-hashes every action archive and every stored tool, and evicts those that do not match
  (`hash-mismatch`) or have no `.sha256` or manifest (`no-manifest`). An evicted unit is renamed into
  `runner-cache/evicted/<tool>/<version>/` at once, so no new runner gets it, and its files are
  deleted at a later pass, once no container of the agent (in any state) mounts it and no overlay
  volume of the agent has it as its lower layer: a running job never loses a tool it has. Each pass
  first prunes the agent's overlay volumes that no container uses (`docker volume prune` by the
  label);
- evicts an action archive no runner has looked up for 14 days (`unused`). Each cleanup refreshes
  `<sha>.tar.gz.used` for every action named by a `Check if action archive` line in the runner's
  worker log, cached or not; `.used` is also written when the archive is built. If a runner version
  ever stops writing that line, an archive with no `.used` expires 14 days after it was built
  (`expired`);
- evicts a stored tool **30 days after it was harvested** (`expired`, from its manifest's time).
  Nothing tells the agent that a job read a tool, so tools are not kept by use: a job that still
  needs that version downloads it again, and the next harvest stores it again, verified;
- removes runners' tool folders that no container holds any more, as above;
- applies the size limit (below).

Every eviction is logged at info with the entry, the reason and the bytes freed, followed by one
summary line for the pass.

### Disk use

`GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` (default 10) limits what the pass can evict: `runner-cache/actions/`
and `runner-cache/tools/store/`. Runners' own tool folders, the agent's staging and evicted units still
mounted (`evicted/`) are not counted and never cause an eviction. Over the limit, the pass evicts action archives least recently used first,
then stored tools oldest harvest first, until the cache is under 90% of the limit (`over-cap`). It
never deletes anything outside `runner-cache/`: the Git cache, the package cache and the Playwright
browser cache keep their own limits (`GRIDOPS_AGENT_GIT_CACHE_MAX_GB`,
`GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB`, `GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB`).

The machine's worst case for all the caches is in
[Disk use of the browser cache](#disk-use-of-the-browser-cache).

Turning the setting off stops new runners from getting the cache, and stops the pass. The folder stays:
remove `<state dir>/runner-cache` by hand (`sudo rm -rf`, since a root job may have written into a
runner's tool folder).

### Prefetch of requested Go versions

`actions/setup-go` downloads a Go version the tool store lacks, and on a slow, lossy uplink that
takes 8 to 19 minutes, sometimes longer than the job may run. A job cancelled during that download
stores nothing, so the next job pays again. With `GRIDOPS_AGENT_GO_PREFETCH=on` the agent fetches
the Go versions jobs ask for into the store itself, so the next runners get them mounted and
`setup-go` logs `Found in cache`. It is off by default; with it off nothing changes.

```sh
sudo systemctl edit gridops-host-agent
# [Service]
# Environment=GRIDOPS_AGENT_RUNNER_CACHE=on
# Environment=GRIDOPS_AGENT_GO_PREFETCH=on
sudo systemctl daemon-reload && sudo systemctl restart gridops-host-agent
```

- **What a job asks for.** At Cleanup of a runner that shares the Docker socket (its work folder is
  on the host), the agent reads each checkout `<work folder>/<name>/<name>`: the `go` and
  `toolchain` lines of its `go.mod`, and each literal `go-version:` value in
  `.github/workflows/*.yml` (a `[ ... ]` list on one line counts each value). An expression such as
  `${{ matrix.go }}`, `stable` or a range like `>=1.25` names nothing. The job's own checkout is
  there even when the job was cancelled mid-download. Each version is recorded in
  `runner-cache/go-requests` with when it was last seen, and dropped after 30 days unseen. The read
  is bounded (16 checkouts, 64 workflows each, 256 KB a file); links are never followed.
- **What is fetched.** Every 15 minutes, for each recorded version the store does not satisfy for the
  machine's arch: an exact version (`1.27.1`) needs that version; a minor line (`1.27`, `1.27.x`)
  needs any `1.27.*`, as `setup-go` looks in its cache. Each is resolved against go.dev's release
  list (stable releases only): an exact version to itself, a line to its newest patch, and a line an
  exact version already fetches is not fetched again. The archive comes from Google's download
  server; its size and SHA-256 must match go.dev's list, or nothing is stored. Its `go/` tree is
  stored as the unit `go/<version>/<arch>` through the harvest, like a version a job downloaded,
  so the hourly pass verifies, expires and evicts it like any other.
- **Disk.** Prefetched versions count against `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` like harvested
  ones. A version whose extracted tree (about 4 times its archive) would take the cache past 90% of
  the limit, the level the hourly pass evicts down to, is not fetched: the agent logs a warning and
  tries again in an hour, so it never downloads what the next pass would evict.
- **Failures.** A failed list read, or a failed download of one version, is logged and not tried
  again for an hour. The list is read at most every 6 hours while something is missing, and not at
  all while every request is satisfied.

It needs the runner cache: with `GRIDOPS_AGENT_RUNNER_CACHE` off, or the cache off because
`GRIDOPS_AGENT_HELPER_SOCKET` is set, the agent logs a warning naming the setting and does not
prefetch. A runner that does not share the socket keeps its checkout inside its container, so its
requests are not read; the versions it downloads are still harvested.

### What is not cached, and why

- **Docker images.** Pulled images already stay on the machine, and the agent's prepare reuses the
  copy it has when the registry cannot be reached. A pull-through registry mirror would add a service
  and a second trust path for little gain on a machine that keeps its images.
- **Binaries a workflow downloads itself**, such as a pinned test runner fetched by an install script.
  The place to cache those is the workflow, which already knows the file and usually checks its own
  pinned SHA-256 (as Holler's install script does for `NEXTEST_URL`). Holler's jobs on the lossy host also run on
  Holler's own native runners, not in GridOps containers, so the agent could not serve them anyway.

## Playwright browser cache

A job that runs Playwright tests installs the browser builds its Playwright version needs
(`npx playwright install`): a few hundred MB per job, and about 4 minutes on a machine with a slow
uplink, because each runner is a fresh container. The Playwright browser cache keeps those builds on
the machine. It is off unless you turn it on for a machine.

The same rule as the [runner cache](#runner-cache) applies: **every stored browser is checked against
a SHA-256 recorded when it was stored, and one that does not match is removed rather than used.** A
job never fails over a damaged cache: Playwright then downloads what it needs itself.

### How runners use it

With `GRIDOPS_AGENT_PLAYWRIGHT_CACHE=on`, every **GitHub** runner container the agent creates gets
its own folder, `<state dir>/playwright-cache/runners/<environment id>` (mode 0777, since a job may
run as a non-root user), mounted read-write at `/gridops-playwright`, and
`PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright`. GitLab runners and native runners never do. A runner
whose profile shares the Docker socket gets the same folder and variable.

- *Start.* Besides its own folder, the runner gets each stored browser that has its manifest
  bind-mounted **read-only** at `/gridops-playwright/<browser>-<revision>`. Nothing is copied:
  Prepare writes nothing into the cache, however large the store is. A job, root included, cannot
  change a stored browser through its mount, so no runner can damage the store for the next one.
  The store is verified by the hourly pass instead (see below).
- *The job.* Playwright treats a mounted browser as installed (it has Playwright's own
  `INSTALLATION_COMPLETE` marker) and downloads only the ones it lacks, into the runner's own
  folder, as it would without the cache. Its `DEPENDENCIES_VALIDATED` marker cannot be written into
  a read-only browser; Playwright then checks the host's dependencies at each launch, which is
  harmless.
- *Harvest.* When the agent cleans up the runner, after the container is removed (so no process of
  the job can still write), a throwaway container of the runner's own image first gives everyone
  read access to every file and folder in the runner's folder: the job ran as another user, and
  Playwright unpacks Chromium's `deb.deps` and `rpm.deps` readable only by that user. It follows no
  link and changes nothing else. Then each `<browser>-<revision>` folder in the runner's folder that
  Playwright finished installing (it has Playwright's own `INSTALLATION_COMPLETE` marker) and that the store
  does not have yet is copied, while hashed, into an agent-owned staging folder, its manifest
  written, and both moved into the store. A partial install, with no marker, is never stored, so a
  half-finished download is never reused. Playwright's `DEPENDENCIES_VALIDATED` marker is left out,
  so the next runner, possibly of another image, runs Playwright's own host-dependency check again.
  The empty folders Docker leaves in the runner's folder where it mounted the stored browsers have
  no marker and are never harvested; the store's own folders are never read or changed through
  them. Then the runner's folder is removed, those empty folders included.
- No folder is writable by two running jobs, so concurrent installs never write over each other:
  the only folder a job can write is its runner's own, and every stored browser it shares with
  other runners is read-only.

A runner's own folder belongs to that runner: Cleanup removes it, a failed start removes it, and the
hourly pass removes one that is older than an hour and whose runner has no container left (a
stopped container that still waits for its cleanup keeps it).

**The image's own browsers.** `pl-runner` sets `PLAYWRIGHT_BROWSERS_PATH=/ms-playwright` and ships
browsers there. With the cache on, the agent's `PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright`
overrides it and hides them. So the first job on a machine that needs one of those revisions
downloads it once; after that it comes from the store. With the
[prefetch](#prefetch-of-new-playwright-releases) on, the agent installs a new release's browsers
itself, so for a release it got to first no job downloads them.

### Layout

Everything is under `<state dir>/playwright-cache/` (`/var/lib/gridops-agent/playwright-cache` with
the systemd unit), on one file system, so every move inside it is a rename:

- `store/<browser>-<revision>/`: a stored browser, in Playwright's own layout (`chromium-1228`,
  `chromium_headless_shell-1228`, `firefox-5678`, `webkit-2100`, `ffmpeg-1011`);
- `store/<browser>-<revision>.sha256`: its manifest, in the runner cache's format: a first line holding
  the SHA-256 of the list that follows, then every folder, every file with its mode and SHA-256,
  and every link with the SHA-256 of its target. Its time is when the browser was harvested;
- `runners/<environment id>/`: each runner's own folder;
- `evicted/<browser>-<revision>-<id>/`: a stored browser the hourly pass evicted while a runner may
  still have it mounted, kept until no container of the agent mounts it (see below). It does not
  count against the size limit, so with a long-running persistent runner it can stay for days;
- `prefetch/<check>/`: the folder of a running [prefetch](#prefetch-of-new-playwright-releases)
  check, the only one its container sees, removed when the check ends;
- `staging/` and `removing/`: the agent's own work in progress, never counted or mounted.

### Turning it on

On Linux, add the settings with a drop-in, then restart the agent:
```sh
sudo systemctl edit gridops-host-agent
# [Service]
# Environment=GRIDOPS_AGENT_PLAYWRIGHT_CACHE=on
# Environment=GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB=10
sudo systemctl daemon-reload && sudo systemctl restart gridops-host-agent
```

Runners started after the restart get the cache. It needs the agent to run its runtimes in-process:
with `GRIDOPS_AGENT_HELPER_SOCKET` set, the agent logs a warning and leaves the cache off. It does not
need the runner cache, and has its own hourly pass. A failure of the cache (a folder it cannot create,
a harvest that fails) is logged, and the runner starts without cached browsers; it never stops a
runner from starting or being cleaned up.

### Prefetch of new Playwright releases

When a repository moves to a new Playwright release (Renovate moves to the newest), its browsers
are new revisions the store lacks, and every job that starts before the first one is harvested
downloads them, about 4 minutes each on a slow uplink. With `GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH=on`
the agent installs a new release's browsers into the store itself, so the next runners get them
mounted like any other stored browser. It is off by default; with it off nothing changes.

```sh
sudo systemctl edit gridops-host-agent
# [Service]
# Environment=GRIDOPS_AGENT_PLAYWRIGHT_CACHE=on
# Environment=GRIDOPS_AGENT_PLAYWRIGHT_PREFETCH=on
sudo systemctl daemon-reload && sudo systemctl restart gridops-host-agent
```

It needs the Playwright cache: with `GRIDOPS_AGENT_PLAYWRIGHT_CACHE` off, or the cache off because
`GRIDOPS_AGENT_HELPER_SOCKET` is set, the agent logs a warning naming the setting and does not
prefetch. Nothing in a job's container changes, and no workflow change is needed.

**When.** A check runs when the agent starts, as soon as it knows a runner image, then once a day.
Right after it starts the agent knows no runner image yet; it learns one at the first GitHub
runner's Prepare (or Start), and the start-time check runs at most 30 seconds later. Waiting for
the image is no failure: it is logged once, at info, and nothing backs off. While runners run, the
agent also looks into their Playwright folders every 30 seconds. A `<browser>-<revision>` folder
there that the store lacks, finished or not, is a job downloading a revision; the first time the
agent sees a revision it runs a check at once rather than waiting for the day. Only the jobs that
start before that check finishes still download it. Each revision triggers one check, however many
runners show it. One check runs at a time: a revision seen while one runs starts no second.

**What a check does and downloads.**

1. It takes the kinds of browser the store already holds: `chromium` (for a stored `chromium` or
   `chromium_headless_shell`), `firefox` and `webkit`. A machine whose jobs never used Firefox does
   not get Firefox. `ffmpeg` and other builds add no kind. With none of the three in the store (a
   machine whose jobs have not run Playwright yet), the check ends there.
2. It reads the latest `playwright-core` version from the npm registry
   (`https://registry.npmjs.org/playwright-core/latest`), the version only. A version is accepted
   only if it is made of letters, digits, `.`, `-` and `+` and starts with a digit.
3. It asks Playwright which browser revisions that version needs:
   `npx --yes playwright@<version> install --dry-run <kinds>`, which downloads the `playwright`
   npm package but no browser. Playwright resolves the revisions itself, so they are the ones that
   image's jobs would install.
4. If the store has every folder the dry run names, nothing is installed. Otherwise the same
   container image runs `npx --yes playwright@<version> install <kinds>`, which downloads the
   `playwright` package again (the container has no package cache) and the browsers of those kinds.
5. The install goes through the same harvest as a runner's folder: read access first, then only
   finished installs (`INSTALLATION_COMPLETE`), no absolute link or link out, no special file,
   hashed into staging, manifest written, moved into the store. Then the check's folder is removed.

Prefetched browsers are like harvested ones in every respect: the same manifest, hourly re-hash,
30-day expiry, size limit and eviction.

**The container.** Both runs use a throwaway container of the image of the last GitHub runner
prepared or started with the cache since the agent started, never another image, and never pulled
(`--pull=never`). The image needs `npx` on its `PATH`, as `pl-runner` has. The container has the
network (Docker's default bridge, not `GRIDOPS_AGENT_DOCKER_NETWORK`), runs as the agent's own user
(never root), with every capability dropped, no new privileges, a 2 GB memory limit, and a time limit
of 5 minutes for the dry run and an hour for the install. Its one mount is its own fresh folder
`playwright-cache/prefetch/<check>/`, at `/gridops-playwright`, named by
`PLAYWRIGHT_BROWSERS_PATH`. It gets no Docker socket, no package cache, no other folder of the state
directory, no credential, and no runner label, so the agent never takes it for a runner. It has one
fixed name per machine (`gridops-playwright-prefetch-…`); a leftover of that name is removed before
each run, and a run that times out or fails is removed with `docker rm -f`.

**Failures.** A failed registry read, a container that fails to start, a failed dry run or install,
a dry run whose output names no browser folder, or an install the harvest does not store, is logged
as a warning with the reason. No check of any kind then runs for an hour. A failure never affects
a runner's Prepare, Start or Cleanup, and a partial install is never stored.

**Logs.** Every line starts `Playwright cache:`:

- `prefetch on: …`, once at agent start;
- `no runner image yet, so the prefetch check waits until a GitHub runner is prepared or started`,
  at info, once, when a round finds no runner image to check in;
- `prefetch check (at agent start)`, `(the runner image is now known)`, `(daily)` or `(a runner is
  downloading chromium-1229, which the store lacks)`, when a check starts;
- `the store has every browser Playwright 1.64.0 pins (…), so nothing is installed`;
- `prefetching Playwright 1.64.0's chromium-1229, chromium_headless_shell-1229 in <image>`, then
  the harvest's own `harvested the browser … into the store` and
  `prefetched Playwright 1.64.0's … into the store`;
- `the store holds no Chromium, Firefox or WebKit build, so there is nothing to prefetch`;
- at warn, `prefetch failed, so no check runs for an hour: <reason>`.

### Integrity and trust

The browsers come from a job: what its `npx playwright install` wrote into the runner's folder. With
the prefetch on, they may also come from the agent's own prefetch: what Playwright's official
installer wrote, for the version the agent chose, in a container that sees nothing else; that is
narrower trust than a job's, and it goes through the same harvest. The manifest protects a stored browser against damage *after* it was harvested (a disk error, a truncated
file, a change by hand): the next hourly pass evicts such an entry, and no runner started after that
gets it. Jobs cannot cause that damage, since every runner gets the store read-only. It does not protect against
a job that planted content in its own folder before the harvest; the next runners on the machine get
that content. This is the same machine-level trust the [package cache](#trust) and the runner cache's
tools already accept: turn the cache on only on machines whose jobs are all trusted to the same
degree.

Harvest treats the runner's folder as untrusted. It never follows a link, takes only folders named
`<lowercase letters and _>-<digits>`, takes the `INSTALLATION_COMPLETE` marker only as a regular file,
and refuses a whole install that holds an absolute link, a link that leads outside the install, or
anything that is not a file, folder or link (such as a FIFO).

### The hourly pass and expiry

Every hour the agent:

- re-hashes every stored browser, and evicts those that do not match (`hash-mismatch`) or have no
  manifest (`no-manifest`);
- evicts a stored browser **30 days after it was harvested** (`expired`, from its manifest's time).
  Every runner gets every stored browser mounted, so a mount says nothing about which revision
  a job needed, and browsers are not kept by use: a job that still needs that revision downloads it
  again, and the next harvest stores it again, verified;
- removes runners' folders that no container holds any more, as above;
- applies the size limit (below);
- deletes the evicted browsers that no container of the agent mounts any more.

An eviction never deletes a browser a running job may be using. It takes the browser out of the
store at once (its manifest is deleted, so no runner started after that gets it) and moves its
folder into `evicted/`, where a runner that has it mounted keeps reading it. The pass deletes it
once no container of the agent, in any state, mounts it: a stopped container that still waits for
its cleanup keeps it too. Docker sets the mounts up only when the runner's container starts, so a
runner's start holds off evictions from the moment it lists the store until its container runs.

Every eviction is logged at info with the browser, the reason and the bytes it takes out of the
store, followed by one summary line for the pass. Deleting an evicted browser is logged too, and so
is how many still wait for their runners.

### Disk use of the browser cache

`GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB` (default 10) limits `playwright-cache/store/`. Runners' own
folders, a prefetch check's folder, the agent's staging and evicted browsers still mounted
(`evicted/`) are not counted and never cause an eviction. While a prefetch installs, its folder holds one more copy of the browsers it installs
(one release's set of the stored kinds), until the harvest has stored them and the folder is removed. Over the limit, the pass
evicts the oldest-harvested browsers first until the store is under 90% of the limit (`over-cap`).
It never deletes anything outside `playwright-cache/`.

The machine's worst case for all four caches is the sum of the four limits (20 + 30 + 10 + 10 GB with
the defaults). Neither the runner cache's tool store nor the browser store is copied: runners mount
them read-only, so they add only what each job downloads itself and the evicted tools and browsers
still mounted.

Turning the setting off stops new runners from getting the cache, and stops the pass. The folder stays:
remove `<state dir>/playwright-cache` by hand (`sudo rm -rf`, since a root job may have written into a
runner's folder).

## I/O pressure

A machine whose runners share one disk with Docker and the job workspaces can
be saturated on I/O while its CPU sits mostly idle, and timing-sensitive tests
then fail there and pass elsewhere. With each sample, the agent reports on
Linux:

- **I/O pressure**, from `/proc/pressure/io`: the share of time some task
  (`some`) or every running task (`full`) was stalled on I/O, averaged over
  10 s, 60 s and 300 s. A kernel without pressure stall information (PSI)
  has no such file, and the agent reports none.
- **Disk latency and use** of the whole disks behind Docker's data root
  (`data-root` in `/etc/docker/daemon.json`, else `/var/lib/docker`) and the
  runner workspaces (`/var/lib/gridops-agent/work`), each once: the mean time
  an I/O took (await) and the share of the time the disk was busy (util), from
  `/proc/diskstats`. The rates cover the time since the agent's previous
  reading, at least 5 seconds, so the agent's first sample after it starts has
  none.

The agent looks the disks up once, when it starts; restart it after you install
Docker, move its data root or mount another disk there. A partition counts as
its disk, and an LVM or other device-mapper volume as its `dm-N`. A work folder
that doesn't exist yet counts as the disk of its nearest existing parent; a
Docker data root that doesn't exist adds no disk. A folder on btrfs counts as
the device it is mounted from (one of them, when the filesystem has several),
and one on an overlay as the disk of the overlay's upper folder, when the agent
can see it. A folder in memory (tmpfs) or on the network adds no disk.

The agent's account must be able to read `/etc/docker/daemon.json` to follow
its `data-root`. When it can't, the agent uses the default and says so with a
warning in its log, which never shows what the file holds. A data root given to
`dockerd` on its command line is not followed.

macOS and Windows agents report neither. The values show under **Latest
measurement** on the machine's page and in the machine's **Now** section on
**Fleet → Health**, where a machine whose I/O pressure (`full`, 5-minute
average) stays at 5 % or more for 15 minutes raises an **I/O pressure**
concern naming the machine and its busiest disk. More than two minutes without a
sample in that time raises none: the machine was not measured throughout. I/O
pressure is not the machine's **Pressure** badge: it never stops GridOps placing
work there.

Upgrade GridOps before its agents: an older GridOps refuses a sample from a
newer agent.

## When runners fail to start on a machine

A machine can look healthy and still fail some of the runners placed on it,
for example when its network drops packets and a start can't fetch what it
needs or reach GridOps in time. GridOps records why each placement failed (the
machine page lists the last day's failures) and acts on it in two ways:

- **The runner is started again elsewhere.** When a runner's start fails on a
  machine and GridOps has proof that nothing of it can still start there, the
  runner is replaced by a new one that tries the other machines first. It
  goes back to the same machine only when no other machine can take it. A
  runner gets at most three attempts. Each retry shows on the machine's page
  as **Failed start retried**.
- **A machine that keeps failing is set aside for a while.** After three
  failed starts within 15 minutes with no successful start in between, the
  machine takes no new runners. Its page and the Fleet list say so ("Not
  accepting new runners: 3 start failures in the last 15 minutes") and when it
  will be reconsidered. It is reconsidered when those failures are more than
  15 minutes old, or sooner if a start on it succeeds. Nothing else changes:
  it stays active, keeps its running jobs, and isn't drained or retired. Fix
  the cause (often the machine's network) using the reasons on its page.
  Once it is fixed, an operator can lift the gate at once with **Start
  accepting runners now**, on the machine's page or in the Fleet list
  (`POST /api/v1/fleet/hosts/{host_id}/start-gate/lift`, `fleet:operate`).
  Only failures after the lift count, so if the cause isn't fixed, three new
  failures set the machine aside again. The lift is in the audit log and
  shows on the machine's page as **Start gate lifted**.

Before a start, the agent fetches the runner's registration material from
GridOps. When GridOps can't answer (a 5xx, a timeout or a connection error,
for example while its database is busy), the agent fetches it again after 1 s,
2 s, then every 4 s, for as long as the next fetch still leaves 8 s of the
start's deadline. A 4xx is final at once, and the start fails as a
configuration error, as before. When the material never comes, the start fails
as `control_plane`, retryable: the cause is GridOps's own API, not the
machine, so the runner is started again but the failure never counts towards
setting the machine aside. The agent logs each retry at info and the final
failure once as a warning. GridOps must be upgraded before its agents for
this, since an older GridOps doesn't know `control_plane`.

## Uncertain placements

A placement is **uncertain** when GridOps can't tell whether its runner is
still on the machine. This happens when a command that could have changed it
went unanswered, for example when the agent restarted part way through a
runner's start or cleanup. Fleet health shows one **uncertain** concern per
machine. The concern names each uncertain placement and says that the machine
takes no new work.

- **Only the machine's proof settles it.** The machine keeps its work
  authority, so GridOps sends the placement's cleanup to the agent. When the
  agent answers that the runner is gone (it was cleaned, or was already
  gone), the placement is settled and its capacity is released. Nothing else
  settles it: not the machine's inventory, not the time that has passed, and
  not a cleanup that failed, never arrived or was never answered. Until the
  proof arrives, the placement stays uncertain and listed.
- **The machine takes no new work meanwhile.** It keeps the runners it has,
  but GridOps places and starts no new runner on it. A runner waiting for a
  machine says why: *Every online machine has a placement GridOps can't
  confirm* (`uncertain_placements` in the pool queue). The machine takes work
  again as soon as its last uncertain placement settles, with no extra wait.
- **Jobs go to another pool.** A pool none of whose machines can take a job
  (and which can't run it on the built-in host) doesn't hold on to the job:
  it goes to the next pool that can run it, which scales up for it. Once a
  machine of the first pool can take work again, new jobs go back to it.
- **A recovered machine is no different.** A placement from before the
  machine was recovered or re-enrolled is cleaned up the same way, as long as
  the agent kept its data directory.
- **A start that was never confirmed.** GridOps learns which runtime object
  a runner is only when the agent confirms its start. For a placement whose
  start was never confirmed, GridOps sends a cleanup addressed by the
  placement instead, and the agent works out what to clean from its own
  journal:
  - If its start bound a runner, the agent cleans that runner.
  - If the placement's environment was prepared but no runner was bound, the
    agent asks the runtime for the runner by the environment's name
    (`gridops-<environment>` for Docker). It asks again for every cleanup,
    rather than trust an earlier "can't tell". A runner it finds is cleaned;
    if there is none, nothing of the placement exists, and the agent removes
    what the environment left on the host (a native runner's directory; Docker
    keeps nothing for an environment before its container exists).
  - If no environment was journaled for the placement, nothing of it ever
    ran: a prepare journals its environment before anything runs, and a
    prepare starts nothing. This holds as long as the agent kept its data
    directory; an agent enrolled with a new data directory has lost that
    journal.

  The agent answers that the placement is cleaned only once its runner is
  gone or proven never to have existed, and the placement then settles like
  any cleaned one. While the runtime can't tell (Docker isn't answering yet,
  for example), the agent says so, nothing is released, and the placement
  stays uncertain and listed; GridOps sends the cleanup again within about a
  minute.
  Native runners are looked up the same way. Tart VMs, and an agent that
  reaches its runtimes through the privileged helper socket
  (`GRIDOPS_AGENT_HELPER_SOCKET`), can't look a runner up: a placement there
  whose environment was prepared but whose runner was never bound stays
  uncertain until an administrator repairs it.
- **Older agents.** The cleanup by placement needs an agent built with #331
  (the first release after v0.2.0), which says in its handshake that it
  understands it. GridOps never sends it to an older agent, and logs or
  counts nothing for it: on such a machine a placement whose start was never
  confirmed stays uncertain until an administrator repairs it on the machine
  page (**Unconfirmed jobs**). The repair cancels whatever is still open for
  the placement and releases it on the administrator's word. Upgrade GridOps
  before its agents: an older GridOps refuses the handshake of a newer agent.

**A running job keeps its runner from cleanup (#421).** GridOps issues no
cleanup, of either form, for a placement while an open job names its runner
(by the runner's name, its GitHub id or its current job). A runner whose start
was never confirmed may still have started and taken a job, and cleaning it
up would kill that job. The placement keeps its place in the pool and its
share of the machine's budget until the job has ended, then the next pass
issues the cleanup as usual. This is neither logged as a warning nor counted
on the machine: nothing was asked of it. It covers the jobs of GitHub runners,
in every pool; an unconfirmed GitLab runner is cleaned up as before.

A runner that somebody deletes is stopped at once even if it has a job, as
before: that is an order to stop it. Pausing, scaling or reconciling a pool is
not: a job that turns up on a runner removed that way finishes first. Such a
runner is no longer in the list; to stop it sooner, cancel its workflow run.

While the placement waits it is still uncertain, so its machine takes no new
work for as long as the job runs; before, the cleanup killed the job and freed
the machine at once. A runner whose last inspect reported it gone has exited:
nothing is left to kill, so its cleanup is issued at once as before, whatever
its job record says. GridOps keeps asking the machine about a withheld runner
whose start was confirmed. An unconfirmed one can't be inspected, so it waits
until GridOps hears its job ended. GridOps asks GitHub about an open job it
has heard nothing of for five minutes, at most ten jobs a minute, open jobs of
unfinished runs first and waiting ones before running ones, so the wait is
about five minutes, longer behind a backlog of such jobs. GitHub's answer
(completed, or the job is gone) ends the wait. It does not end while GitHub
can't be asked: no token, or a suspended installation.
What this does not cover is a job GridOps has not heard of yet, for example
when `delete_runner` could not reach GitHub to ask whether the runner is busy.

- **A running placement lost with its machine.** A placement in `running`
  can't be settled by an agent that never comes back, or comes back without
  its data directory (it refuses the cleanup of a placement it has no journal
  of): the repair used to list only `uncertain` placements, and retiring the
  machine is refused while it has placements, so the placement held one place
  of its pool and its share of the machine's budget for good (#422). The
  repair now also takes a `running` placement whose machine has sent no
  heartbeat for 10 minutes, or which belongs to an earlier epoch of the
  machine (it was recovered or re-enrolled). Such a placement is offered on the
  machine page under **Unconfirmed jobs**, even when the machine is not
  otherwise blocked, and repairing it, with the same confirmation, frees its
  place and its budget and fails it. Only an administrator's repair does
  this. GridOps never releases such a placement by itself, never on a machine
  that is heard from in its current epoch, and never by a cleanup addressed by
  the placement. The runner may still exist on the machine and must be stopped
  there. The machine takes no less work while such a placement waits for its
  repair, since it is not `uncertain`.

Each command GridOps could not send to a machine (because the machine was
offline, the placement belonged to an earlier epoch, the command was new work
for a machine that takes none, or it was a cleanup by placement for an agent
that no longer understands one) is logged as a warning naming the placement,
the command and the reason. It is also counted on the machine.

## Exit codes

`run` exits with 3 when GridOps doesn't support this agent version (upgrade the
agent) and 4 when the credential was rejected (recover the machine from its
page in GridOps, then enroll again with the recovery code). A machine that was
deleted from GridOps can't be recovered: its credential stays rejected until
you enroll the computer again with a new code from **Machines → Add machine**,
which creates a new machine.
