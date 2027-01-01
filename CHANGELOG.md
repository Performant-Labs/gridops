# Changelog

All notable changes to GridOps are listed here, newest first. Each release has
one section, written in the pull request that bumps the version (see
[Releasing](docs/releasing.md#changelog-and-known-issues)). Pull request numbers
refer to <https://github.com/Performant-Labs/gridops/pulls>.

Known problems in the current release are in the README's
[Known issues](README.md#known-issues).

## Unreleased

### Upgrading

- Migration `0071` adds an empty table, how long each platform has waited for
  room on a machine. No other table changes. A wait counts from the first
  refusal after the upgrade, so no machine is held in the first hour. An older
  version refuses to start on a database that has it: to roll back, stop the API
  and the reconciler and run
  `DROP TABLE fleet_room_waits; DELETE FROM _sqlx_migrations WHERE version=71;`.
  (#477)
- **An installed Tart agent keeps running as a background process until you
  change it.** Run `scripts/install-tart-agent.sh` again on the Mac, or change
  the one value by hand: see
  [An agent installed as a background process](docs/macos-runners.md#an-agent-installed-as-a-background-process).
  A fleet agent installed by hand from `deploy/launchd/` has the same value: see
  [Run as a service](docs/fleet-agent.md#run-as-a-service). (#483)
- Migration `0070` adds a nullable column to runner pools, the size of a pool's
  in-memory `/tmp`. Every pool keeps 1024 MiB until it sets another. An older
  version refuses to start on a database that has it: see
  [In-memory `/tmp`](docs/fleet-agent.md#in-memory-tmp) for how to roll back.
  A save refused for lack of memory now names the field `inMemoryTmpMib`, not
  `inMemoryTmp`. (#502)
- Migration `0069` adds two partial indexes, over the runners that are not
  deleted and over the log streams still open. It reads the whole `runners`
  and `log_streams` tables once and holds the database's write lock while it
  does, so the API's start takes that much longer on a large database.
  Nothing is rewritten or deleted. An older version refuses to start on a
  database that has it: to roll back, stop the API and the reconciler and run
  `DELETE FROM _sqlx_migrations WHERE version=69;`. The indexes stay and the
  older version works with them.
- The `api` and `reconciler` services may now use 2 CPUs each instead of 1.
  Docker refuses to start them on a host with a single CPU: set
  `GRIDOPS_CONTROL_PLANE_CPUS=1` in `.env` there.
- The API's start raises the fleet control plane's protocol maximum to 3
  (#381, #394); it never lowers it, so an API rolled back to an older build still
  negotiates version 1. No migration.
- Migration `0050` adds the fleet health tables (job category rules, the
  hourly job and machine rollups, the recompute list and the score
  snapshots), a nullable `category` on workflow and GitLab jobs, the GitLab
  job's name, project path and start and finish times, and indexes on both
  job tables' `completed_at`. Existing jobs keep their rows and stay
  unclassified; nothing is rebuilt. Timed on a copy of a 3 GB production
  database: under a second. (#197)
- Migration `0052` adds the fleet placement finish queue: the ended
  placements the reconciler still has to finish, queued by triggers when a
  placement ends (#259). It writes nothing to the existing placements, so it
  takes the same time on any database: 1 ms on a synthetic one with 60,000
  placements. After the upgrade the reconciler queues the placements that
  ended earlier and still have work left, 500 placements per short write
  transaction (about 5 ms each), at most 40 batches (20,000 placements) a
  pass, with a 25 ms pause between batches. Until the sweep reaches them,
  those earlier placements wait: a database with 100,000 placements is caught
  up after 5 passes, the first right after the upgrade: about 2 minutes at
  the default 30 s interval.
- Migration `0055` adds a nullable `max_pending_prepares` to fleet hosts: a
  machine's cap on runners prepared but not yet started. It only adds a
  column. Every machine starts at the default of 1, so a machine that took
  several runners at once now prepares them one after another, each placed
  once the previous one's start is issued; raise it per machine where
  prepares are quick. (#318)
- **Upgrade GridOps before its fleet agents.** An agent from this release
  can report a start as failed with the new code `control_plane`, which an
  older GridOps does not accept. Deploy the server first; to roll back,
  roll back the agents first, then the server. (#339)
- Migration `0060` adds an attempt count and a next-attempt time to webhook
  deliveries (a schema change only; the table is not rewritten) and two
  partial indexes of processed deliveries by age. Building each index reads
  the whole `webhook_deliveries` table once, payloads included, so the
  migration takes longer on a database with many large payloads. (#342, #343)
- **Webhook retention now keeps processed payloads 14 days.**
  `webhookRetentionDays` now says how long a *processed* delivery keeps its
  payload; its row is kept 90 days, and a delivery not yet processed is never
  pruned. The default drops from 90 to 14; a stored value is kept as it is.
  No payload is cleared until the API's webhook sweep has run once, so
  deliveries left unprocessed before the upgrade are processed first. The
  database file does not shrink by itself: see
  [docs/webhooks.md](docs/webhooks.md#retention). (#343)
- **Upgrade GridOps before its fleet agents.** An agent from this release
  reports the machine's I/O pressure and disk use with each sample, and an
  older GridOps refuses a sample from a newer agent. Migration `0062` adds
  seven nullable columns to `host_samples` (a schema change only; the table
  is not rewritten). (#352, #363)
- **Migrations `0063` to `0067` can take minutes on a large database.** They
  index the lookups a runner pool's deletion makes, and each holds the write
  lock while it reads its whole table (`fleet_events` and `host_commands` are
  the large ones). The API answers nothing until they are done. Read
  [Upgrade a large database](docs/disaster-recovery.md#upgrade-a-large-database)
  first; it also says how to roll back. (#402)
- A pool that an older version left in `deleting` stays as it is after the
  upgrade: delete it again to finish it. (#402)
- **Retry the revoked GitHub authorizations an older version gave up on.** It
  could not process one from a user with fleet history. After 10 attempts such a
  delivery stays `failed`, also after the upgrade, and that user's sessions and
  API tokens keep working until they expire. On the Webhooks page, retry every
  failed `github_app_authorization` delivery. A dismissed one has no button
  there: `POST /api/v1/webhooks/{delivery_id}/retry` still retries it. One with
  fewer attempts is retried by itself. (#408)
- Migration `0068` adds the per-run setting to runner pools and, to runners, the
  run and label each was registered for, with an index. No table is rewritten;
  the index reads `runners` once (0.03 s for 200,000 rows). **Never roll back
  while workflows ask for per-run labels:** an older version starts no runner
  for them. See [Runners for one workflow
  run](docs/per-run-runners.md#switch-it-off). (#409)
- **Before rolling back** GridOps or an agent to a build from before #394,
  turn `inMemoryTmp` off on every pool that has it on and let the runners
  placed with it finish: the older build cannot read the setting. No
  migration. (#394)
- After a downgrade, a token that holds `timing:read` stops working for all its
  scopes. (#505)

### Added
- **A token can read CI job timing and nothing else.** The new scope
  `timing:read` opens one new route, `GET /api/v1/fleet/job-timing`: for each
  runner pool, how many jobs finished in the last `1h`, `24h` or `7d`, with
  histograms of how long they waited and how long they ran. No other scope
  includes it, so existing tokens gain nothing. No migration. See
  [CI job timing](docs/fleet-api.md#ci-job-timing). (#505)
- **The size of a pool's in-memory `/tmp` is a setting.** It was fixed at 1024
  MiB, so a job that needed more failed with "No space left on device". A pool's
  settings now have **In-memory /tmp** and **/tmp size** under Fleet execution
  (`inMemoryTmp`, which was API only, and the new `inMemoryTmpMib` in its fleet
  profile), up to half of the pool's memory per runner. Runners placed after the
  save get the new size. No agent change. See
  [In-memory `/tmp`](docs/fleet-api.md#in-memory-tmp). (#502)
- **A runner that needs the room of several is placed within a bound.** On full
  machines smaller runners took each place as it came free, and a large one could
  wait without a limit. Once a platform has waited an hour for room, the machine
  closest to fitting is held for it, one in the whole fleet at a time, until it
  has its place. Nothing running is stopped. A runner that waits only for that
  shows the queue reason `machine_held_for_a_larger_request`. No setting and no
  agent change. See [Runners that need more room than comes free at
  once](docs/fleet-api.md#runners-that-need-more-room-than-comes-free-at-once).
  (#477)
- **One pool can go first on the machines it shares with others.** With the new
  `firstOnSharedMachines` in a pool's fleet profile (API only, off by default), a
  place that comes free goes to that pool's waiting runners first, so that merge
  queue jobs don't wait behind long pull request jobs. Nothing running is
  stopped, no place is held empty, and a platform of another pool that got
  no place for an hour gets the next one. No migration and no agent change. Switch it off before a
  rollback. See
  [First on shared machines](docs/fleet-api.md#first-on-shared-machines). (#461)
- A pool that is first on shared machines also gets a place that comes free in
  the middle of a round. It went to an ordinary runner before. (#461)
- A pool that is first on shared machines asks for a machine for each waiting job
  of its runs at once, up to its free places, not for one at a time. One that also
  uses the built-in host, or has several platforms, still asks for one at a time. (#472)
- A pool's maximum can be automatic: the sum of the places on its active
  machines, which follows when a machine joins, drains or gets another budget.
  Off by default; `GET .../capacity` also shows the places per machine. No
  migration. Give such a pool a fixed maximum before a rollback. See
  [Automatic limit](docs/fleet-api.md#automatic-limit). (#461)
- Fleet health and the pool's page warn when jobs wait while places on the
  pool's machines have stood empty for two minutes, with the machine, how many
  places, since when and why: the maximum is too low, refilling takes too long,
  or the machine takes no runners. No migration. See
  [Empty places while jobs wait](docs/fleet-api.md#empty-places-while-jobs-wait).
  (#461)
- **A machine can be renamed.** `PUT /api/v1/fleet/hosts/{host_id}/name`
  (`fleet:operate`) changes the name shown for a machine without a new
  enrollment, and nothing else about it: its jobs go on, its agent needs no
  restart, and the new name stays when the agent reconnects. API only for now.
  No migration and no agent change. See
  [Rename a machine](docs/fleet-agent.md#rename-a-machine). (#459)
- **Runs are served in order, with runners registered for one run.** A job can
  ask for `<pool label>--run-<run id>`. GridOps gives it a runner with that label
  only, so GitHub can't hand the runner to a newer run. With the new pool setting
  `perRunRunners` on, a pool serves merge queue runs and long waits first, then
  the run that has waited longest, and removes a cancelled run's idle runners
  after about 2 minutes. A run never gets more runners than it has waiting jobs,
  over all pools. A run that can't be served now, because its Mac is full or
  away for example, holds up no other job. Off by default, and refused on a pool
  with a persistent mode, its own or its machine platforms' (#420). **Use it only for
  labels whose pools are organization-wide with a minimum of 0, have one platform
  each, on fleet machines, and share no machine** ([known limits](docs/per-run-runners.md#known-limits), #432). See
  [Runners for one workflow run](docs/per-run-runners.md) for how to switch it on, and
  [Changes for every pool](docs/per-run-runners.md#changes-for-every-pool) for
  what changes without it. (#409)
- **The Git cache can check its mirrors in memory.** Each check of a mirror's
  history writes a full copy of it to the machine's disk. Set
  `GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB` and the copies go in memory
  instead, up to that amount for all checks together, and to disk as before
  when one does not fit or the machine is short of memory. Leave the amount
  out of the machine's runner budget. Off by default. See
  [Check mirrors in memory](docs/fleet-agent.md#check-mirrors-in-memory).
  (#406)
- **A pool can keep its runners' `/tmp` in memory.** With `inMemoryTmp` on the
  pool's fleet profile (API only, off by default), its Docker runners on fleet
  machines get a `/tmp` of at most 1 GiB in memory, so throwaway test files
  stay off the machine's disk. It counts toward the runner's own memory limit,
  so the pool needs at least 2048 MiB per runner, and a job that fills it gets
  "No space left on device". An agent without the feature starts the pool's
  runners as before. See [In-memory `/tmp`](docs/fleet-agent.md#in-memory-tmp).
  (#394)
- **A pool can keep its jobs' work folder in memory.** With
  `GRIDOPS_AGENT_WORK_IN_MEMORY=<pool>=<cap MiB>[,…]` on a machine's agent (off
  by default), the checkout and build output of those pools' GitHub runners that
  share the Docker socket stay off the disk. What the runner writes there counts
  toward its memory limit, without swap, and a job that outgrows the cap gets "No
  space left on device". Where the memory or Docker does not allow it, the folder
  is on disk as before and the agent logs why. Turn it off before rolling the
  agent back. See
  [Work folder in memory](docs/fleet-agent.md#work-folder-in-memory). (#414)
- **The log line on a work folder in memory also gives a peak.** Once per job it
  now has the most memory the job's runner used beside what the folder held at the
  end, and it warns when either is over 80% of the cap, so a job that fills its
  folder and empties it again no longer goes unnoticed. The peak counts the
  runner's processes, page cache and in-memory `/tmp` too, so it can warn when the
  folder was not near its cap. See
  [What the agent logs](docs/fleet-agent.md#what-the-agent-logs). (#418)
- **Host caches for container jobs (#391).** A `container:` job can opt in to the machine's package
  cache and Git cache. The agent publishes `<state dir>/container-job/env.sh` and the variables it
  prints; a workflow mounts the package cache and that folder, and runs the script before
  `actions/checkout`. Composer's archives and repository
  metadata are now shared too, in runner containers as well (`COMPOSER_CACHE_FILES_DIR`,
  `COMPOSER_CACHE_REPO_DIR`), and the hourly integrity pass checks them.

- **Prefetch of requested Go versions, per machine.** With
  `GRIDOPS_AGENT_GO_PREFETCH=on` (and the runner cache on), the agent records
  the Go versions each job's `go.mod` and workflows ask for, and fetches the
  ones the tool store lacks from go.dev, checked against go.dev's SHA-256,
  into the store. The next job's `setup-go` finds them in its cache instead of
  downloading them over a slow uplink. (#378)

- **A Git cache for ephemeral runners, per machine.** Set
  `GRIDOPS_AGENT_GIT_CACHE_LISTEN` (for example the docker0 gateway,
  `172.17.0.1:7878`) and the agent's GitHub runner containers send git's
  `https://github.com/` traffic through a git-only proxy on that address.
  The proxy serves `actions/checkout`'s depth-1 fetches from a mirror of the
  repository on the machine, so concurrent jobs no longer each download the
  whole checkout over the machine's uplink. It authenticates with the job's own
  token, checks with GitHub that the token reads the repository before it
  serves anything, stores no credential, and passes everything else to GitHub
  unchanged. `GRIDOPS_AGENT_GIT_CACHE_MAX_GB` (default 20) limits its disk
  use. Off unless set; no workflow change. See
  [Git cache](docs/fleet-agent.md#git-cache). (#297)
- **Shared package cache on a machine.** With `GRIDOPS_AGENT_PACKAGE_CACHE=on`,
  the agent gives every GitHub runner container it creates the host folder
  `<state dir>/package-cache` at `/gridops-cache`, with `npm_config_cache`
  and `CARGO_HOME` pointing into it, so the machine downloads each npm package
  and crate once rather than once per job. `GRIDOPS_HOST_CACHE=on` tells a
  workflow it can skip its own dependency cache. The agent empties the cache
  when it is over `GRIDOPS_AGENT_PACKAGE_CACHE_MAX_GB` (default 30) and no
  runner runs. Off by default; turn it on only where all jobs are trusted to
  the same degree ([Package cache](docs/fleet-agent.md#package-cache)).
  (#298)
- **Verified runner cache on a machine.** With `GRIDOPS_AGENT_RUNNER_CACHE=on`,
  the agent keeps the actions and tool versions its GitHub runner containers
  download, under `<state dir>/runner-cache`. Runners read action archives
  (built with git from exactly the commit they looked up) through
  `ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE`, mounted read-only, and get verified
  copies of stored tools in their own `RUNNER_TOOL_CACHE`; a runner's new tools
  are harvested into the store when it is cleaned up. Every item is checked
  against a recorded SHA-256 before use and every hour, and a mismatch removes
  it rather than breaking the job. Archives unused for 14 days and tools 30 days
  after harvest are evicted, and `GRIDOPS_AGENT_RUNNER_CACHE_MAX_GB` (default 10)
  limits its disk use. Off by default; no workflow change. See
  [Runner cache](docs/fleet-agent.md#runner-cache). (#299)
- **Playwright browser cache on a machine.** With
  `GRIDOPS_AGENT_PLAYWRIGHT_CACHE=on`, each GitHub runner container gets its
  own folder at `/gridops-playwright` with `PLAYWRIGHT_BROWSERS_PATH` pointing
  there. The agent fills it with verified copies of the browsers it keeps
  under `<state dir>/playwright-cache`, and at cleanup stores each browser the
  job finished installing (Playwright's `INSTALLATION_COMPLETE` marker), so
  the machine downloads each browser revision once rather than once per job.
  Every stored browser is checked against a recorded SHA-256 before use and
  every hour, and a mismatch removes it rather than breaking the job. Browsers
  are evicted 30 days after harvest, and
  `GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB` (default 10) limits its disk use.
  It overrides an image's own `PLAYWRIGHT_BROWSERS_PATH`, so a browser the
  image ships is downloaded once more on each machine. Off by default; no
  workflow change. See
  [Playwright browser cache](docs/fleet-agent.md#playwright-browser-cache).
  (#304) Chromium is stored too: Playwright unpacks its `deb.deps` and
  `rpm.deps` readable only by the job's user, so before a harvest the agent
  makes the runner's folder readable with a throwaway container of the
  runner's image. The runner cache's tool harvest gets the same step.
- **Recover a machine with an API token.** A new token scope,
  `fleet:recover`, lets a bot issue a recovery code
  (`POST /api/v1/fleet/hosts/{host_id}/recover`), so a quarantined machine
  comes back with no browser: recover, `gridops-host-agent enroll --replace`,
  approve, activate. No other scope implies it, because the code is a
  credential; the audit row `fleet.host.recovery_issued` names the token.
  `scripts/fleet-enroll-bot.sh` gains `recover <host-id>` and
  `approve --host <host-id>`. The API contract now documents the host's
  `integrity` field (`unverified`, `verified`, `quarantined`) and how it
  differs from `lifecycle` and `enrollment`.
- **Fleet health, the groundwork.** A **Health** page under Machines
  (`/fleet/health`, administrators only) with a section for each part of the
  page, served from a fixed example fleet until the fleet health issues of
  #198 fill them in; `GET /api/v1/fleet/health?window=1h|24h|7d`, which takes a
  `fleet:read` token like the workload chart; and a **Job categories**
  placeholder under **Settings → General**. New GitHub and GitLab jobs get a
  `category` column, and the reconciler keeps 90 days of fleet health
  rollups. See [Fleet health](docs/design/fleet-health.md). (#197)
- **I/O pressure on fleet machines.** On Linux, the agent reports the
  machine's I/O pressure (`/proc/pressure/io`) and the latency and use of the
  disks behind Docker and the runner workspaces. Both show on the machine's
  page and in its **Now** section on **Fleet → Health**, and a machine whose
  I/O pressure stays at 5 % or more for 15 minutes raises an **I/O pressure**
  concern naming the machine and its busiest disk. See
  [Fleet machines](docs/fleet-agent.md#io-pressure). (#352, #363)
- **Runners that keep a place GitHub gives no answer about are easy to see.** The
  pool's page says how many places they hold and since when, the runner's row and
  details mark them, and the pool's Events say it in words, each with the steps to
  clear one by hand. `GET .../capacity` has the count as `silentRunners`. GridOps
  still stops and removes none of them by itself. No migration. See
  [Clear a runner GitHub gives no answer about](docs/per-run-runners.md#clear-a-runner-github-gives-no-answer-about).
  (#448)

### Changed

- **A pool's maximum also holds when two passes run at once.** The statement that
  records a runner checks it. A pool action that finds the last place just taken
  answers `409`. (#409)
- **A pool's desired count means its plain runners.** Runners for one run come on
  top, within the pool's maximum, so a pool that serves such runs can show more
  runners than its desired count. Nothing changes for other pools. (#409)
- **An idle runner makes room for a waiting run although a plain job is queued,
  once that job has waited 2 minutes.** Until then every idle runner that could
  take the job stays; after that one stays for each such job, one that GitHub
  shows online, and a runner that is offline stays for none. The time counts
  from when GridOps learned that the job is queued. A job queued for longer that
  GitHub hands out at just that moment can lose its runner. While no run waits, a
  queued job keeps every machine runner that could take it, as before. No
  migration. (#405, #409)
- **In a pool that mixes fleet machines with the built-in host, a waiting run no
  longer loses its place again and again.** When an idle runner on a machine makes
  way for a run on the built-in host, the run keeps that place for 30 minutes, and
  longer if that was not enough. For the Mac the idle runner leaves before the
  pool's turn comes, and the pool goes on asking for a slot meanwhile. An idle
  runner on the built-in host leaves before one on a machine. A plain job that
  waited longer than the run goes before it. No migration. (#432)
- **A finished runner's slot is refilled within seconds when a request is
  already waiting for it.** A reconciler worker (every second) inspects the
  machine as soon as GitHub reports an ephemeral runner's job done, cleans the
  runner the moment the agent says it is gone, and places the waiting request
  when the agent's `Cleaned` result arrives, instead of after one to three
  30-second passes. Capacity is still released only by `Cleaned`; the pass
  remains the fallback. No migration, no agent change. (#410)
- **A finished runner's replacement is also asked for within seconds when no
  request is waiting.** It used to wait for the next 30-second pass, 16 s at the
  median on a busy host. The reconciler now runs an early round over its pools
  as soon as a place is freed, at most one every 3 seconds: the same rules, order
  and limits as a pass, but it removes no running runner and asks GitHub nothing. Only
  pools that run on fleet machines alone take part; one that may use the built-in
  host waits for the pass as before. No setting, no migration, no agent change.
  (#426)

### Fixed

- **The Tart agent is no longer installed as a background process.** macOS gave it
  so little CPU and disk access that its health check could miss the runner
  manager's 5-second limit, and no macOS runner started on an idle Mac. The
  launchd template now says `Standard`, and the fleet agent's says
  `Interactive`, as its installer already did. (#483)
- A macOS pool that waits because the Tart agent did not answer in time says so
  in its event, with the time limit, instead of "The runner host has no safe
  capacity available". (#483)
- `scripts/fleet-enroll-bot.sh` no longer puts the API token on curl's command
  line, where other users of the machine could read it. (#220)
- A restart of GridOps could keep a healthy machine out of use for 15 minutes:
  the runner starts it broke off counted as the machine's failures and closed
  its start gate. They are still retried, but no longer count, and fleet health
  no longer warns about them. (#493)
- A pool whose maximum GridOps sets itself lost all places of a machine at once
  when that machine started to drain, although its runners still counted. Places
  that came free on the other machines stayed empty while jobs waited. The
  maximum now falls runner by runner. (#492)
- A GitHub runner registration could stay for good when its runner registered
  itself while GitHub was still answering that it knew none: the note to look
  again was deleted together with the older one it had renewed. A note written
  or renewed meanwhile now stays, and the reconciler looks again. (#480)
- A reconciler pass takes less time when many jobs wait: which pools can run a
  waiting job is worked out once for all jobs with the same labels and
  repository, no longer for each job. In production 215 waiting jobs had two
  such kinds; the query took 126 ms before and 5 ms after. No migration. (#486)
- **An idle runner no longer loses a job because GitHub answered its removal with
  an error.** When a pool shrinks, changes, is paused or moves its runners, a runner
  goes only once GitHub removed its registration, which GitHub refuses while a job
  runs, or no longer has it. After an error it stays, and the next pass asks again.
  Pausing a pool or switching off the built-in host waits at most 10 minutes for
  GitHub; then the runner goes with a warning in the pool's Events, unless GridOps
  knows of its job. Deleting a pool or a runner waits for nothing, as before. The
  API's **Pause**, **Scale** and **Reconcile** also keep a runner that GitHub says
  is running a job; they used to remove it. Removals GitHub never answers no longer
  hold up a pass. No migration. See
  [Fleet API](docs/fleet-api.md#when-an-idle-runner-is-removed). (#452)
- **A waiting job costs one warm runner, not one in each pass.** On a full machine a
  job that the idle runners there can't take used to cost one of them every pass
  until the first place was free, so a pool could lose all its warm runners for one
  job. GridOps now counts the room that is on its way back, for the requests in the
  order in which they get it: a job behind another pool's request still costs one more. A job
  whose runner needs more room than one runner frees still costs one in each pass
  until it fits. After a restart a job may cost one more. No migration. (#437)
- **An idle runner that GitHub gives no answer about no longer holds up a waiting
  run without a limit.** After 5 minutes of errors about one runner the pool's
  Events show a warning; after 10 its place no longer counts as room for a run,
  so another pool with the label can take the jobs. Then GridOps
  asks GitHub to remove its registration, which GitHub refuses while a job runs,
  and removes the runner once that is done. Without that waiting work gets no such
  runner's place, and the place counts again as soon as GitHub answers.
  An outage or a rate limit marks no runner. A suspended installation is
  recognised from its status at GitHub and not waited for. A question that hangs
  no longer keeps GridOps from asking about the other runners. No migration. See
  [Per-run runners](docs/per-run-runners.md). (#434)
- **The Git cache warns once about a `git` whose HTTP trace the agent can't
  read.** Its hung connections are not given up after 10 s, and its trace no
  longer goes into the failed-fetch warning. (#404)
- **The I/O readings name the right disk on more machines.** The agent follows
  `data-root` in `/etc/docker/daemon.json` (and warns in its log when it can't
  read the file), finds the disk behind btrfs and overlay folders, and counts a
  work folder that doesn't exist yet as the disk of its nearest parent. The
  **I/O pressure** concern no longer counts 15 minutes across a gap of more than
  two minutes in a machine's samples. See
  [Fleet machines](docs/fleet-agent.md#io-pressure). (#374)
- **Revoking the GitHub authorization ends the user's access, API tokens
  included, and keeps the user.** When a user revokes GridOps' authorization on
  GitHub, GridOps now ends their sessions, deletes their stored GitHub tokens
  and revokes their GridOps API tokens. A bot that uses such a token gets `401`
  at its next request, and signing in again does not bring the token back:
  create a new one. The user's row stays, with their role and history. Before,
  GridOps deleted the user, which failed for anyone the fleet history names and
  read that whole history under the database's write lock, up to ten times. An
  event processed late spares what the user made after signing in again. No
  migration. (#408)
- **The Git cache rewrites a mirror far less often, and not while jobs start.**
  `git gc` ran every hour on each mirror that had changed, which rewrites the
  whole mirror, and could stall the disk as jobs started. It now runs only on a
  mirror with 6,700 loose objects or 50 packs, git's own limits, or once a day
  when there is anything to collect, and waits up to 30 minutes for 5 minutes in
  which no runner or job started. A restart of the agent does not start the day
  again. The size limit is still applied every hour. See
  [Disk use and upkeep](docs/fleet-agent.md#disk-use-and-upkeep). (#413)
- Two pools with one label, each with machines of its own: a workflow run whose
  start request only waits for a machine in one pool gets the free place in the
  other as soon as that one serves its job. Until now the request counted as the
  run's runner, so a plain runner could take the place. Nothing changes while no
  job asks for its run's label. (#439)
- **A fleet runner that is still connecting, or has accepted a job, is no longer
  removed to make room for waiting work (#405).** The wait before a runner may
  give up its place now starts when GitHub first shows it online, not when its
  container started, so a runner that needs minutes to connect keeps its place.
  A runner a job names, or that a queued job it could take (in any repository of
  its organization, for an organization's runner) is waiting for, is kept. A job
  held for an approval, or one that asks only for a GitHub-hosted label, does
  not keep it. A runner that never shows online is still removed after 10
  minutes. As a result an idle runner now frees its place about 2 minutes later
  than before. GridOps asks GitHub about at most 8 runners per pool and pass
  (and waits at most 10 seconds for the answers), and about the same runner at
  most once a minute. Rebalancing takes only `online` or `idle` runners (no
  longer a `paused` or `stopped` one) that have listened for 2 minutes and that
  no open job names. A restart of the reconciler restarts the wait. GitLab and
  Bitbucket fleet runners are removed as before. No migration and no agent
  change.
- **An idle runner is no longer swapped for a replacement that serves no
  waiting job (#405).** A pool at its target on a full machine, whose runner has
  just finished, queues a replacement for it. Until now any queued request
  removed a runner that had been idle for 2 minutes, though no job waited: a
  warm runner went for a cold one, again and again. Now an idle GitHub runner
  gives up its place only when a job waits that this runner cannot take itself,
  and a queued start request on its machine would serve. A request that waits
  only because a machine already prepares as many runners as it may does not
  count, and with several machines the request now names that reason. A runner
  that GitHub shows offline past the limits below still leaves for any request.
  No migration and no agent change.
- **Start requests of runners that are gone no longer hold up their pool (#295).**
  A runner deleted or failed while it waited for a machine left its start request
  behind. Such requests filled every scheduling pass, so the pool's new runners
  were never placed, and a machine that came back spent its room on them. A
  runner's request is now cancelled with it, and those left from before go with
  the first pass after the update, so no clean-up by hand is needed. No migration
  and no agent change.
- **Deleting a pool or a runner while a runner starts no longer leaves its
  container or its CI registration behind (#412).** The start notices that its
  runner is gone and removes both again. A GitHub registration GridOps knows of
  and can't remove at once is noted and tried again until it is gone; only if the
  database can't be written to either does it stay, with an error in the log. A
  runner that GridOps starts from the web app or the API is also no longer left
  half started when the request takes longer than 30 seconds. No migration and no
  agent change.
- A runner that took a job is no longer cleaned up while the job runs. When a
  runner's start was never confirmed (the machine went silent just then), its
  placement went uncertain and its row failed; if the runner had really started
  and taken a job, the cleanup killed the job once the machine was back.
  GridOps now issues no cleanup, with the runtime object or by placement, while
  an open job names the placement's runner. The placement keeps its place and
  its machine's budget until the job has ended. A cleanup held back this way
  is neither logged as a warning nor counted as refused. Its machine takes no
  new work meanwhile, since the placement is still uncertain. It covers the
  jobs of GitHub runners, in every pool. A runner that exited, and one that
  somebody deletes, is cleaned up at once as before. No migration, no agent
  change. (#421)
- **An administrator can release a runner that was lost with its machine.** When
  a machine goes silent for ten minutes, or comes back without its data, a
  runner that was running there held its pool's place and the machine's budget
  for ever. The machine page now lists such a placement, and Repair frees its
  capacity. Nothing is released by itself. The API's `repair` value for it is
  `release_lost`. No migration, no agent change. (#422)

- **Deleting a runner pool with a long history no longer locks the database.**
  The whole history went in one transaction whose foreign-key checks read every
  event and command of the pool's machines once per placement, so every other
  write failed for minutes and machines lost their sessions. It now goes in
  short batches, in a task that goes on when the client goes away; a request
  that has waited 20 seconds is answered `202` with `deleting: true`. An
  interrupted deletion keeps its progress and is finished by deleting the pool
  again. A pool in `deleting` gets no new runners, not even from a reconciler
  pass that was already under way, and refuses edits, pool actions and starting
  its runners. A pool with a start that was retried on another machine could not be
  deleted at all; now it can. The reconciler also prunes agent log lines in
  batches. (#402)
- **The Git cache gives up a hung connection to GitHub after 10 s and tries a
  new one.** On a lossy link some connections hang in the TCP connect or the
  TLS handshake. A fetch into a mirror waited libcurl's 300 s on one, while
  every job that needed it reached the 60 s limit and fetched from GitHub
  itself. It now starts again on a new connection at once, as do the
  authorization check, requests passed through, warm-ups and the GitHub App's
  token; a transfer that is moving is never cut, and no request GitHub may have
  received is sent again. The log says how many connections a fetch into a
  mirror needed. (#401)
- **A repeated Start no longer empties a live runner's folders.** When the
  agent's first look for a runner's container got no answer from Docker, a
  Start sent again for a runner that was running went on as for a new one, and
  on the name conflict that followed it emptied that runner's work folder and
  runner root. A Start now removes only the folders it created itself. (#414)
- **`npm ci` no longer waits 5 minutes on a stalled request in a runner with the package cache.** On
  a lossy link, a request that stalled held the job for npm's default 5 minutes before npm asked
  again, and `npm ci` took 2 to 23 minutes where a warm cache needs seconds. Runners with the package
  cache now get npm settings that give up on a request silent for a minute and ask again up to 4
  times, and keep npm's last 200 debug logs in the cache so the next stall can be read back. (#384)
- **The Git cache serves a partial clone's checkout.** A sparse checkout's
  lazy fetch of thousands of blobs made the cache's `git cat-file` and the
  cache wait on each other's pipes for two minutes, then went to GitHub, where
  a lossy link cut it short and failed the job. The cache now writes git's
  input while it reads the answer, and serves blobs from a shallow or
  unverified mirror, since blobs have no history. A fetch into the mirror
  that fails is tried twice more, its refspecs on `git fetch --stdin`; a fetch
  passed through is held, up to 256 MiB and two answers at once, and asked
  for again when it is cut short or GitHub answers 5xx or 429; and every
  fetch passed through, and a mirror that cannot be read, is a warning.
  (#385)
- **The Git cache no longer sends a history fetch to GitHub while it checks
  its mirror.** A job's fetch of a new commit changed the mirror, and the
  same fetch then went to GitHub while the cache checked the mirror in the
  background; so did the first history fetch after every agent restart. On a
  lossy link that is the failure the cache exists to avoid. The fetch now
  waits for the check (seconds), within the request limit; a passing check
  is recorded in the mirror with a fingerprint, so after a restart an
  unchanged mirror is served at once; and a warm-up that fetches into a
  whole mirror checks it straight away. (#385)

- **Writes that first read no longer fail with `database is locked` under
  concurrent writers.** Creating, revoking and denying API tokens, and the
  reconciler's GitLab job poll and GitHub job sync, read before they wrote
  inside a deferred transaction, so a write another process committed in
  between made theirs fail with `(code: 517) database is locked`. They now
  take the write lock first and wait for the other writer instead. (#376)

- **A newer agent works against an older API.** #363's I/O readings went out
  under protocol version 1, so the API in production refused every inventory
  and heartbeat from a newer agent with a 400, and the host took no work.
  Version 2 now carries them: the agent sends them only when the API
  negotiates 2, and the API negotiates the highest version both speak. An
  opt-in test runs this build's agent against the deployed API binary. Deploy
  the API before agents. (#381)

- **A job can write into a cached tool again.** Since the tool cache stopped
  copying (#365), each stored tool was mounted read-only, so `npm install
  --global` with the cached Node failed with `ENOENT … mkdir
  '<tool cache>/node/<version>/x64/lib/node_modules/…'`, and `pip install`
  into a cached Python's prefix would fail the same way. Each stored tool is
  now mounted through an overlay that Docker makes: the stored tool is its
  read-only lower layer, and the runner's own folder holds what the job
  writes, so the store still stays exactly as harvested. The overlays go
  with the runner, and a tool an overlay still uses is never deleted.
  (#377)

- **The reconciler no longer runs out of memory as the fleet's history
  grows.** Every pass read and finished every fleet placement that had ever
  ended, nearly every placement ever made, so each pass's work and the
  reconciler's memory grew with the history until the kernel killed it at its
  512 MiB limit, every 15 to 60 minutes. A pass now reads only the ended
  placements it has not finished yet. Uncertain placements are still read on
  every pass until they are cleaned, as before, so ones that are never
  cleaned (a start that never succeeded, a machine that never comes back)
  still add up. (#259)
- **Runner starts no longer expire behind slow prepares on a fleet
  machine.** The agent runs one command at a time and took the oldest first,
  so on a machine whose prepares were slow (the lossy host: 9 to 56 s to pull the runner
  image) a start, allowed 30 s, waited behind the prepares queued before it
  and was cancelled undelivered. Commands now go out earliest deadline
  first; a machine holds at most one runner prepared but not yet started
  unless raised (**Budget → Runners preparing at once**, or
  `maxPendingPrepares`), and a runner over it waits with the reason
  `machines_busy_preparing`; the reconciler issues a start within about a
  second of the prepare's result, and after a failed registration waits
  15 s before asking GitHub again; and a prepare pulls the image only when
  the registry has a different one under the tag, using the copy on the
  machine when the registry does not answer within 10 s. Every command that
  expires undelivered is logged, recorded as a `fleet.command.undelivered`
  event, and shown in fleet health on its machine. (#318)
- **A busy GridOps no longer fails runner starts as misconfigured.** When
  GridOps answered an agent's fetch of a runner's registration material with
  a 503 (its database's write lock held by admission), the agent started the
  runner without it, which failed as a permanent `configuration` error: the
  runner was not retried and the pool had to make another. The agent now
  fetches it again (1 s, 2 s, then every 4 s) while 8 s of the start's
  deadline remain. A start whose material never comes fails as
  `control_plane`, which GridOps retries and never counts against the
  machine's start gate. A 4xx is still final at once. (#339)
- **GitHub webhooks are acknowledged first and retried.** The receiver now
  records a delivery and answers 202 at once, and a background task processes
  it; GitHub does not redeliver a delivery whose request was slow or failed.
  A sweep, at startup and every 30 s, processes deliveries left `received`
  (by a full queue or a restart) and retries `failed` ones with a backoff
  (30 s doubling to an hour, 10 attempts), oldest first. The overview alerts
  while deliveries wait. See [docs/webhooks.md](docs/webhooks.md). (#342)
- **Retention no longer deletes unprocessed webhook deliveries.** It deleted
  every delivery older than `webhookRetentionDays`, whatever its status;
  now only processed ones are pruned. (#343)

## 0.2.0 - 2026-11-22

The version was set to 0.2.0 on 2026-11-04 (#120), but that tag was never
published; this release is the first `v0.2.0`, and it carries everything below.

### Upgrading

- Three database migrations run when the services start on the new version:
  `0043` (an attempt number on workflow jobs, so a re-run's earlier attempts
  can be told apart), `0044` (clears the default image stored on a provider a
  pool does not use) and `0045` (an index on jobs without a conclusion). No
  existing table is dropped. (#109, #110, #112)
- Upgrade the API, runner manager and reconciler together. Tart starts now run
  in the reconciler, and the manager reports the slot queue the new Tart host
  card shows. (#106, #113, #115)
- **Reinstall the Tart agent on the Mac** with `scripts/install-tart-agent.sh`.
  `GRIDOPS_TART_MAX_RUNNERS` now defaults to 2 and
  `GRIDOPS_TART_VM_SLOT_WAIT_SECONDS` to 60 (was 180). Re-running the installer
  now keeps the settings of an installed agent unless you pass a variable.
  (#106, #114)
- **The control plane images are built on a Linux runner** (`self-hosted-linux`),
  which needs `linux/arm64` emulation (QEMU) registered once on the Docker host;
  the job checks it first. They are still built only when the repository
  variable `RELEASE_IMAGES` is `true`. (#105)
- **The API no longer starts Tart runners itself.** `POST
  /api/v1/runner-pools` and the pool scale and reconcile calls leave the
  missing Tart runners to the reconciler and say how many in
  `handedToReconciler`. Docker pools start as before. (#119)

- Migration `0047` adds GitLab connections, GitLab jobs and the GitLab
  columns on runners and fleet CI targets. It rebuilds the `fleet_ci_targets`
  and `runners` tables, copying every row. (#150)
- GitLab runners on the built-in runner host need the runner manager's
  `GRIDOPS_RUNNER_DOCKER_SOCKET`; on an enrolled machine, the agent's
  `GRIDOPS_AGENT_DOCKER_SOCKET` and a profile that shares the socket. (#158)
- The API and the reconciler now log any database statement that runs for
  100 ms or more as a WARN on the `sqlx::query` target. If you set `RUST_LOG`,
  include `sqlx::query=warn` to see them. Expect a few at startup while
  migrations run, and from the reconciler's retention deletes; during normal
  agent traffic there should be none. (#179)
- Migration `0048` adds `retired_at` to fleet CI targets. It rebuilds the
  `fleet_ci_targets` table, copying every row; existing targets stay
  unretired. (#183)
- Machines whose Docker runner profiles share the Docker socket need the new
  host agent build so that GitHub `container:` jobs work there. The agent now
  keeps a runner externals cache for each image under
  `/var/lib/gridops-agent/externals` and a runner folder for each runner under
  `/var/lib/gridops-agent/runners`. (#126)
- Migration `0049` adds an index on fleet inventory snapshots' `received_at`.
  The index is built once, when the services start on the new version, while
  the database is locked for writes. Expect a second or two for a 700 MB
  snapshot table. (#152)
- The first reconcile passes after the upgrade delete the backlog of old
  inventory snapshots, at most 20,000 rows a pass. The database file does not
  shrink: SQLite reuses the freed space. To get the space back, `VACUUM` the
  database while GridOps is stopped. (#152)

### Added

- **GitLab CI runners.** Connect a gitlab.com or self-managed GitLab project
  or group under **Settings → Connections**, add it to a runner pool, and
  GridOps creates a one-job GitLab runner for each runner it starts, on Docker
  or in a Tart macOS VM, and deletes it from GitLab afterwards. Pending jobs
  scale pools through the Job events webhook or a pending-jobs poll. Pool
  labels are the runners' tags, and **Run untagged jobs** opts a pool into
  untagged jobs. A GitLab Docker pool may leave its Docker image empty to run
  `gitlab/gitlab-runner:ubuntu-v19.6.0`, and has no runner group. See
  [GitLab runners](docs/gitlab-runners.md). (#150, #153, #157, #158, #160,
  #161, #162, #163, #164, #166, #172)

- **A Tart host card on the Overview**: the Mac's macOS VM slots, who holds
  each one, the slot queue, and the warning when the agent's cap is below the
  slot setting. (#113)
- **The Tart installer test runs in CI** on the macOS runner, when the
  installer, its plist template or the Tart agent change. (#105)
- The manager's health reports `agentMaxRunners` and a `warning` for the Tart
  agent's cap. (#106)

### Changed

- **Old fleet inventory snapshots are deleted.** Snapshots grew without
  bound, by about 27 MB a day on an 8-machine fleet. The reconciler now
  deletes those older than the new `inventorySnapshotRetentionDays` system
  setting (7 days by default, 1 to 3,650; set through `PUT /api/v1/settings`).
  It always keeps the current snapshot of a session that has not ended, and it
  deletes in small batches so that agent requests are not locked out. See
  [Inventory snapshot retention](docs/fleet-api.md#inventory-snapshot-retention).
  (#152)
- Runner pool API: `runnerGroupId` may be left out. A GitHub pool without one
  gets the 400 "Runner group ID must be positive." instead of a
  422. An invalid update sent to a pool that does not exist, or that the caller
  cannot see, is now a 404 instead of a 400. (#172)

- **The Create pool form asks for the Tart base VM** with a hint on how to
  prepare one. (#99)
- **Each provider has its own start lock**, and Docker starts cover the image
  pull, so a slow start on one provider no longer holds up another. (#107)
- **Tart starts run beside the reconciler pass**, and a macOS VM slot that
  frees goes to the head of the line at once. (#115)
- A pool stores no image for a provider it does not use, nor a base VM for a
  native Tart pool, and editing a pool applies the same image agreement check
  as creating one. (#110, #116)

### Fixed

- **GitHub `container:` jobs run on Docker runners that share the Docker
  socket.** Every such job failed at its first JavaScript action with
  `exec: "/__e/node24/bin/node": ... no such file or directory`. The runner's
  `externals` and tool cache existed only inside the runner container, so the
  host's daemon mounted empty folders into the job container. The host agent
  now copies each image's `externals` once, when it prepares the runner. It
  runs the runner from a folder that exists at the same path on the host, and
  keeps the tool cache in the runner's work folder. A prepare that cannot copy
  the `externals` fails, and so does a start whose image has no copy, each
  with the reason in the agent's log. See
  [Docker actions and container jobs](docs/fleet-agent.md#docker-actions-and-container-jobs).
  (#126)
- **A fleet runner that cannot be registered no longer holds its machine's
  capacity forever.** A prepared placement whose runner could not be
  registered with GitHub or GitLab and started (for example, GitHub kept
  answering 409 because a live runner held the name, the App credentials were
  unavailable, or the machine had lost its work authority) was retried every
  pass with its capacity held and its runner counted as starting. After 10
  minutes in `registering` it is now given up: its capacity is released, it
  records a `placement_failed` event with the new reason
  `registration_timed_out` and the last error, and the pool replaces the
  runner. Any registration already made upstream is removed by the usual
  runner cleanup. The failure is not counted against the machine and is not
  retried on another machine. See
  [the fleet API](docs/fleet-api.md). (#130)
- **A GitLab connection used on the fleet can be removed again.** Once the
  fleet's target list had been opened, every GitLab connection had a fleet
  target, and removing the connection was refused for good with "is a CI
  target of the fleet". Removing a connection now retires its fleet targets:
  their machine grants and pool platform links are revoked, they are no longer
  offered for new grants or work, and their fleet history is kept. Removal is
  still refused while a pool uses the connection or a runner registered
  through it is live, and is now also refused, naming the pool, while fleet
  work on its targets is running or queued. See
  [Removing a connection](docs/gitlab-runners.md#removing-a-connection). (#183)
- The GitLab and Bitbucket Tart image scripts
  (`scripts/prepare-tart-gitlab-runner-image.sh`,
  `scripts/prepare-tart-bitbucket-runner-image.sh`) flush the guest's disk
  before stopping the VM, so the runner they install is kept, and check the
  finished image in a fresh clone before reporting success. An image whose
  clone has no runner is deleted, and the script exits non-zero. (#173)
- A Tart GitLab runner whose image has no `gitlab-runner` now fails with the
  exit reason `runner_missing`: its failure reason says to prepare the image
  with `scripts/prepare-tart-gitlab-runner-image.sh`, the pool records an
  error event, and the pool's provisioning failure count and backoff go up,
  where before the pool kept starting VMs and reported each one provisioned.
  (#173)
- **A GitLab connection now needs the `manage_runner` scope.** GitLab 17.1 and
  later refuse to delete a runner without it, so a token with only
  `create_runner` and `read_api` left every runner registered in GitLab.
  Saving a connection, replacing its token and **Verify** now refuse such a
  token, and a runner deletion GitLab refuses shows as a **GitLab runner not
  deleted** warning in the pool's events. The token help now asks for the
  Maintainer role or higher on a project and the Owner role on a group.
  (#171, #174)
- **A GitLab pool on fleet machines now scales up for pending jobs.** Its
  pending GitLab jobs raised the pool's desired count but never counted as
  fleet demand, so a pool with a `min_count` of 0 placed no runner and one
  above 0 never grew past it. Pending jobs the pool owns now place fleet
  runners up to `max_count`, scaled by the queue scale factor, as GitHub jobs
  do. Bitbucket pools are unchanged: GridOps has no queued-job signal for
  Bitbucket, and Bitbucket runners don't run on fleet machines. (#181)
- **A busy database no longer drives agents into a reconnect storm.** An
  agent's command poll, and every heartbeat, read every command the machine
  was ever sent while holding the database's write lock. As the command
  history grew this took several hundred milliseconds per request, the lock
  was never free, other writers timed out and the API answered agents 503.
  These reads now see only a machine's open commands, and the reconciler's
  start retry reads only its machine's events. An agent whose heartbeat or
  inventory refresh gets a 5xx, a 429 or no answer now resends it, unchanged,
  until its observation lease runs out, instead of starting a new session on
  the first failure. (#179)

- **A re-run no longer leaves the earlier attempt's jobs queued or in
  progress**, and the "waiting for over five minutes" alert is confirmed with
  GitHub before it shows. The jobs it closes get their real conclusion. (#33,
  #34, #109, #112)
- **Each Mac VM is counted once** while it starts, and a pool waiting for a
  slot shows as waiting, not failed. (#101, #102, #108)
- The README's banner, CI badge and Install downloads point at this
  repository instead of upstream. (#105)
- A finished start gives its slot lease back before the Tart lock is
  released. (#111)
- A pool blocked by the provisioning circuit leaves the blocked state in the
  same pass as a successful probe. (#118)
- Runners the API asked to start (create, scale, reconcile) can no longer
  start a Tart VM beside the reconciler's own start. (#119)
- A flaky reconciler test no longer races the Tart start. (#117)

## 0.1.5 - 2026-11-03

### Upgrading

- Four database migrations run when the services start on the new version:
  `0039` (the built-in runner host setting), `0040` (`fleet_hosts.deleted_at`,
  for deleting machines), `0041` (three columns on `workload_intents` and
  two indexes, for retrying failed starts) and `0042` (a new table,
  `runner_pool_waits`, for why a pool waits for a macOS VM slot; no existing
  table changes). (#68, #71, #74, #98)
- **The built-in runner host can be turned off, and migration `0039` picks its
  first value.** It stays **on** if anything may still use it: a pool that can
  start Docker runners and has no enabled fleet profile, an enabled fleet
  profile with placement *Machines first* or *Wherever there's room*, or a live
  runner with a container on the host. Otherwise, and on a new install, it
  starts **off**. Change it under **Settings → Runner host** (administrators)
  or with `PUT /api/v1/settings/runner-host`. With it off, nothing starts a
  runner on the host GridOps runs on, idle runners there are removed, and a
  pool with nowhere else to run shows **Cannot run: built-in runner host is
  off**. (#68)
- Upgrade the API, runner manager and reconciler together. The manager now
  treats the built-in host as off until the reconciler or the API sends it the
  setting, which the reconciler does on every pass. (#68)
- The built-in runner host's CPU and memory budget is now set under
  **Settings → Runner host → Budget** or with
  `PUT /api/v1/settings/runner-host/budget`. The manager's
  `GRIDOPS_RUNNER_CPU_BUDGET` and `GRIDOPS_RUNNER_MEMORY_BUDGET_MB` are only the
  fallback for a figure that is not set there; with nothing set, the budget in
  force is unchanged. (#72)
- Optional: `compose.no-docker-socket.yaml` runs the runner manager without
  the Docker socket (`GRIDOPS_MANAGER_DOCKER=off`). The default `compose.yaml`
  keeps the socket, which the built-in host and the fix agent's sandboxes
  need. (#68)
- **Every release now carries the macOS agents** (`gridops-host-agent-macos-arm64`,
  `-macos-x64`, `gridops-tart-agent-macos-arm64`), built on a self-hosted
  macOS ARM64 runner, and is not published without them. Cutting a release
  therefore needs that runner online; the repository variable `RELEASE_MACOS`
  set to exactly `false` is an emergency opt-out that publishes a release
  without a macOS agent. The control plane images and `compose.release.yaml`
  now have their own variable, `RELEASE_IMAGES`, and are built only when it is
  `true`. (#83)
- **Reinstall the Tart agent on the Mac from this version** with
  `scripts/install-tart-agent.sh`. It now reports the macOS VMs other software
  runs, which the runner manager counts against the Mac's slots (an older agent
  is read as "every active runner is a VM"), and the installer writes a `PATH`
  into the launchd agent so Tart finds Softnet. The new agent binary alone
  already fixes the `PATH`; the rest needs the new manager too. (#87, #93, #98)
- Tart runners wait for a free macOS VM slot for up to
  `GRIDOPS_TART_VM_SLOT_WAIT_SECONDS` (default 180, maximum **600**, `0` turns
  the wait off). It is a setting of the Tart agent on the Mac: set it before
  running `scripts/install-tart-agent.sh`, which writes it into the launchd
  agent. The agent and the installer refuse a value above 600, which is the
  most that fits inside the runner manager's 15-minute limit for a Tart runner
  start. With #98 this wait is only a safety net: the runner manager now
  decides who gets a slot before the agent is asked. (#87, #96, #98)
- New setting **Settings → General → macOS VM slots on the Tart host** (`macosVmSlots`, 1 or 2,
  default 2): how many macOS VMs may run on the Tart host at once, counting
  VMs started by other software. Upgrade the API, runner manager and
  reconciler together; the reconciler sends the value to the manager on every
  pass. Raise the Tart agent's own `GRIDOPS_TART_MAX_RUNNERS` (default 1) to 2
  if GridOps should be able to use both slots. (#98)
- Placement failures are counted from this version on; failures from before
  the upgrade are not in the new counts. (#67)
- **A request with an `Authorization: Bearer …` header to a route that needs a
  signed-in user but takes no API token now gets `403 token_not_accepted`**,
  whether or not the token is valid. Before, such routes answered `200` with a
  signed-out body (for example `/api/v1/settings` and `/api/v1/runner-pools`)
  or `401`. A script that sent a token there must use a route that accepts it;
  `docs/fleet-api.md` has a **Who may call what** table for every route. The
  web app itself is not affected. If a reverse proxy forwards a `Bearer`
  header to GridOps on its own, it would now be refused. (#90)
- New optional setting `GRIDOPS_TOKEN_RETIRE_MIN_OFFLINE_MINUTES` (default 15,
  a whole number from 2 to 10080; the API does not start on any other value):
  how long a machine must have been silent before a token may retire it. There
  is no migration, and existing API tokens keep exactly the scopes they have.
  (#90)

### Added

- **Delete a machine** from its page or with
  `DELETE /api/v1/fleet/hosts/{host_id}` (`fleet:operate`): a retired machine,
  or one that never finished enrolling and has not reported in for 90 seconds.
  It disappears from lists, counts and capacity; its history stays. A refusal
  is `409 host_not_deletable` with every reason. The machine read also lists
  other machines with the same hardware (`duplicateHardwareOf`). (#71)
- **A failed runner start is retried on another machine**, at most three
  attempts per runner, with the machines that failed tried last. **A machine
  with three start failures in 15 minutes is set aside** from new placements
  until a start on it succeeds or the failures age out; its state and running
  jobs are unchanged. It shows on the machine page, as a "Not accepting new
  runners" badge on the Fleet page, as `startGate` on the machine read, and
  as `machines_failing_starts` when a runner waits because every machine is
  set aside. (#74)
- An Overview alert, for administrators, naming each machine set aside for
  failing starts and when it will be reconsidered. (#79)
- **Why a placement failed is recorded**: a `placement_failed` fleet event with
  a reason, the runner's failure reason, a "Recent placement failures" section
  on the machine page, an "N failed in the last hour" badge on the Fleet page,
  and `failedPlacementsLastHour` and `recentPlacementFailures` on the machine
  read. (#67)
- **Settings → Preferences → Live updates → Refresh**: 5 seconds, 10 seconds
  (the default, today's timing), 30 seconds, 1 minute or Off, for this browser.
  With Off, live pages show when they were last updated and a Refresh button.
  Job log viewers are not affected. (#82)
- **Queued jobs** in the sidebar (shortcut `g q`); the queued-jobs count badge
  moved there from Workflow runs. (#76)
- A **Prerequisites** section in the release checklist and
  `scripts/release-preflight.sh`, which checks them before a release, including
  a macOS ARM64 machine for the macOS agent build. (#77, #83)
- **Three API token scopes: `pools:read`, `pools:manage` and `fleet:retire`.**
  No scope includes another, and `fleet:operate` grants none of them. Existing
  tokens are unchanged. (#90)
  - With the pool scopes a token lists, reads, creates, edits and removes runner
    pools and reads their events and capacity history, as its owner (who must
    be a system administrator) and with the web form's validation. Pool
    actions (pause, resume, scale, retry, reconcile) stay browser-only.
  - `POST /api/v1/fleet/hosts/{host_id}/retire` takes a token with
    `fleet:retire` only for a machine that is not active, has reported nothing
    for the quiet period above, and has no live placement, unfinished runner or
    pending command. Otherwise it answers `409 host_not_retirable` listing
    every reason. A retire from the browser is unchanged. The audit row names
    the token.
  - Creating, listing and revoking tokens, recovering a machine, rotating a
    credential and the built-in runner host settings stay browser-only.
- A **Who may call what** table in `docs/fleet-api.md` covers every route, and
  tests check it against the router and the OpenAPI file. (#90)
- **GridOps decides who gets a Mac's two macOS VM slots** (phase 1 of #95).
  The runner manager admits a Tart VM start only when a slot is free, counting
  GridOps's running VMs, starts in progress and the VMs other software runs on
  the Mac. Every pool waits in one first-come, first-served line for the Mac,
  and a pool that just got a slot goes to the back, so pools take turns. A
  waiting pool shows **Waiting for a macOS VM slot** with its place in line
  and who holds the slots, on the pool page and as `provisionWaitReason`; the
  runner manager's health shows the slots and the line under
  `providers.tart.vmSlots`. Waiting is not a failure and never counts towards
  the provisioning circuit. The design and the later phases are in
  `docs/design/mac-vm-slots.md`, and `docs/macos-runners.md` has a guide for
  moving another project's macOS CI onto GridOps. (#98)

### Changed

- A queued job that only a manual-mode pool can run is counted as **on a
  manual pool** (the Overview's queued tile, `metrics.queuedManual`, the
  Queued jobs reason "Manual pool, no runner started"), not as having no
  matching pool, and the run page says the pool is in manual mode instead of
  calling it ready. The Overview, the Queued jobs list and the run page now
  use one rule. Closes #63. (#75)
- A queued job asking for a platform no pool runs (for example
  `self-hosted-macos` with only Linux pools) is now flagged with that label in
  the Overview alert, and each Queued jobs row names the labels no pool
  offers (`missingLabels`). Closes #32. (#73)
- A Tart runner whose Mac already runs two macOS VMs waits for a slot instead
  of failing; after the wait it fails with `vm_slot_unavailable` and a clear
  message. Other `tart run` failures now fail as soon as `tart run` exits.
  Fixes #86. (#87) Since #98 the wait's timeout (`vm_slot_unavailable`), like
  a refused admission (`vm_slot_busy`), is deferred and no longer counts as a
  failed start. (#98)
- The runner manager allows a Tart runner start 15 minutes (Docker runner
  starts keep 3), and the Tart agent's slot wait counts from when the start
  request reaches it, clone included. (#96)
- `install.sh`, the CI and release workflows, the Dockerfiles and the Tart
  image scripts retry transient network errors and time out hung steps. A
  wrong version in `install.sh` now fails after about 30 seconds of retries
  instead of at once. (#66)
- Routes that take no API token refuse one with `403 token_not_accepted`
  instead of answering as a signed-out caller; see Upgrading. (#90)

### Fixed

- An agent that reconnects while its Docker engine is unreachable is no longer
  refused with `409 revision_conflict`; a missing runtime identity is not a
  conflict, and the recorded one is kept. Fixes #84. (#85)
- A Tart runner using Softnet networking no longer fails with `softnet not
  found in PATH` when the Tart agent runs under launchd: every `tart` command
  gets a `PATH` that starts with Tart's and Softnet's directories. Fixes #92.
  (#93)
- A Tart runner start that waited for a VM slot no longer ends in an empty
  `408 Request Timeout`: the runner manager's limit now fits the agent's wait,
  so the agent's `503 vm_slot_unavailable` and its message reach the operator,
  and any request the manager does time out answers with a body that says
  what timed out. Fixes #94. (#96)

### Internal

- Release workflow: a watchdog cancels the run when no macOS runner has started
  the macOS job after 60 minutes, and the publish job also runs on a dry run
  and fails rather than publish without a required build. (#83)
- A regression test that a pool keeps a full pool's jobs across reconcile
  ticks (#42). (#70)
- `scripts/test-install-tart-agent.sh` runs the Tart agent installer against
  stand-ins and checks the launchd plist it writes; it is not yet run by CI.
  (#93)
- The Tart agent's end-to-end tests no longer fail now and then with `Text
  file busy` when another test forks while the fake `tart` script is being
  written. (#96, #98)

## 0.1.4 - 2026-11-02

### Upgrading

- Upgrade fleet machines that run the agent as a system service in place, on
  each machine: `curl -fsSL https://<your GridOps>/install.sh | sudo sh`. It
  keeps the old binary as `gridops-host-agent.previous`. Machines with a
  per-user agent run the same command without `sudo`. Agents report their
  version as `0.1.4+build.<number>`. (#48)
- Windows is no longer a release target: `install.ps1`, its route and the
  Windows agent build are gone. (#48)
- Releases from this repository publish the Linux x64 agent and `install.sh`.
  The macOS and Linux arm64 agents, the container images and
  `compose.release.yaml` are built only when the repository variables
  `RELEASE_MACOS` and `RELEASE_LINUX_ARM64` are `true`. (#48)
- The installer and release artifacts now point at this repository. (#37)
- Docker builds need a build number (`scripts/build-info.sh`); a build without
  one fails. (#56)

### Added

- Scoped API tokens for the fleet and operations routes, so scripts and bots
  can work without a browser: an admin API to create, list and revoke tokens,
  an audit entry naming the token for each action, and the time each token
  was last used. (#39)
- **Settings → API tokens** page. (#41)
- An OpenAPI 3.1 specification for `/api/v1/fleet` and `/api/v1/operations`.
  (#46, #54)
- Disk watch: the agent probes disk use, budgets are backfilled for existing
  machines, and the dashboard raises disk alarms. (#40)
- **Queued jobs** page and an Overview panel that list each queued job with its
  repository, workflow, labels, owning pool and how long it has waited. (#57)
- The app version and build number in a bar at the top of every page; the
  build number is also in `/api/health`. (#53, #56)
- A machine's CPU, memory and disk budget can be edited from its page and from
  `PUT /api/v1/fleet/hosts/{id}/budget`. The capacity warning on pool create
  and pool settings now names the built-in runner host. (#61)
- Every Linux runner carries the label `self-hosted-linux` and every macOS
  runner `self-hosted-macos`. (#51)
- An audit event when a fleet execution profile is saved. (#12)
- A release checklist template and the steps to copy it per release. (#58)

### Changed

- Overview tiles now add up: runners are busy, idle, starting or unavailable,
  and queued jobs are waiting for a pool or have no matching pool, with an
  alert naming the missing label. (#59)
- Success rate covers the last 7 days, leaves out skipped and cancelled runs,
  and shows the period and the number of runs. (#47, #50)
- Needs-attention alerts are at the top of Overview. (#1)
- When a pool is full, its queued jobs are given to the next compatible pool
  that has room instead of waiting. (#43)
- The CI runner image was updated past the end of life of its
  `actions-runner` release. (#38)

### Fixed

- The host agent's Docker runtime matches the runner image's requirements.
  (#11)
- Repositories of organization-scoped pools are discovered for polling without
  webhook delivery. (#13)
- Replaced fleet profiles count as stale rather than forbidden, and orphaned
  queued jobs are reaped. (#44)
- A shared Docker work folder and the pool capacity API. (#45)
