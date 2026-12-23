# Runners for one workflow run

GitHub promises no order between waiting jobs: it gives a free runner any job
whose labels the runner has, so a newer run often starts before an older one.
With per-run runners, GridOps decides. A job asks for a label made of its
pool's label and its own run, and GridOps registers a runner with that label
only. GitHub can then give the runner to no other run, so the order in which
GridOps starts runners is the order in which runs are served. (#409)

## The label

```yaml
runs-on: ${{ format('self-hosted-linux-fast--run-{0}', github.run_id) }}
```

- The form is `<pool label>--run-<run id>`, split at the last `--run-`, upper
  or lower case. The number has no leading zero and must be the run's own id.
- It must be the job's only label, apart from GitHub's system labels
  (`self-hosted`, `linux`, `macos`, `windows`, `x64`, `arm64`, `arm`, `x86`): the
  runner has no other.
- Jobs of one run that ask for the same run label must ask for the same system
  labels, best none. GridOps counts a run's jobs and runners by the run label
  alone, so an idle `x64` runner would count for a job that also asks for
  `arm64`, and that job could wait for ever.
- The pool label is matched as if the job had asked for it: the same pools
  serve the job, with the same host pins, maximums, repository access and
  choose-first or choose-last order.
- All attempts of a run use one label.

The runner's name still starts with the pool's name. A label that breaks these
rules is an ordinary label no pool has, and the job is shown with a missing
label.

## What the pool setting does

`perRunRunners` is a setting of each runner pool, off by default.

| | Off | On |
|---|---|---|
| A job asks for its run's label | It gets a runner for its run | The same |
| Order | By when each job was queued, as for plain labels | By run, below |
| An idle runner whose run has no waiting job | Removed after the pool's idle timeout | Removed after about 2 minutes |
| No job in the queue asks for its run's label | The pool works as it always did | The same |

With the setting on, a pool serves its waiting jobs in this order:

1. runs GitHub started for its merge queue, and anything that has waited
   longer than the pool's priority window (`priorityWaitMinutes`, 10 minutes
   unless set);
2. everything else.

Within each group the run whose jobs have waited longest goes first, and it
gets all its runners before the next run gets one. A job that asks for the
plain label takes its turn by its own age, so neither kind starves the other.
What makes a merge queue run is the event GitHub records, `merge_group`: a
branch named like the queue's gains nothing. The jobs of a re-run are new, so
a re-run counts from when it was started again. The pool's prioritised
repositories have no effect on this order: they only decide which repository
the next plain runner is for.

A run never gets more runners than it has waiting jobs, over all pools and
machines. A pool's minimum stays plain runners, and no runner is kept warm for
a run. When a pool is at its maximum, an idle plain runner that no job needs
makes room for a waiting run, even one of the minimum; the minimum comes back
when there is room. It stays when the pool can't start the run's runner now,
for example because the Mac its jobs need is out of reach or full. A pool with
more runners than its maximum, because that was lowered, starts none until
enough of them are gone.

**A run that can't be served now keeps its turn but holds no place,** so the
jobs behind it go on. A start that is refused or put off, because the Mac's
slots are taken for example, stops only the jobs that need the same provider.
On machines a pool has at most one start request waiting per platform for its
runs, for the run it serves next. When a run with an earlier turn arrives, a
request of a later run that still waits is withdrawn, and asked for again
afterwards. A request that no machine can take, because the pool was paused or
its machines went offline, is withdrawn at once.

**The pool's desired count means its plain runners.** Those for one run come on
top, and all of them together stay within the pool's maximum. The same goes for
the number you give when you scale a pool: a pool scaled to five keeps five plain
runners, within its maximum, however many runs it serves. So a pool can show
more runners online than its desired count, and a job that asks for its run's
label never raises the count.

A runner that is still connecting, or that a job names, is never removed by the
clean-up or to make room, even while it is not shown as busy yet.

**Only a pool with autoscaling on starts runners for these jobs**, whether the
setting is on or off. With autoscaling off (manual mode) a pool keeps its fixed
number of runners. Those have the plain label, so they can't take a per-run job.

## Changes for every pool

Two things change for a pool that serves no per-run label too:

- **A warm runner on a machine is no longer swapped for a cold one.** GridOps
  removes a runner that has been idle for two minutes when work waits for its
  machine. It now does so only for a waiting job that this runner can't take
  itself, and that a start request for this machine, of any pool, would serve.
  Before, a pool's own replacement for a runner that had just finished was
  enough, though no job waited. The idle timeout still brings a pool down to its
  minimum. Which request gets the freed machine is unchanged: the pool's own
  earlier one may come before another pool's.
- **The maximum holds with two passes at once.** The statement that records a
  runner checks it, so two reconcilers, or a pass and an action in the web app,
  can't both take the last place. An action that comes too late answers `409`.

## Switch it on

In this order. An older GridOps starts no runner for such a label, so the
server comes first.

1. **Deploy this version of GridOps.**
2. **Check that every pool that carries the label has autoscaling on, and turn
   the setting on for it.** Several pools can share one label. With a token that
   has `pools:read` and `pools:manage`:

   ```sh
   LABEL=self-hosted-linux-fast
   curl -sS "$GRIDOPS_URL/api/v1/runner-pools?perPage=100" \
     -H "Authorization: Bearer $GRIDOPS_API_TOKEN" |
     jq -r --arg label "$LABEL" '.items[] | select(.labels | index($label)) | .id' |
     while read -r id; do
       curl -sS "$GRIDOPS_URL/api/v1/runner-pools/$id" \
         -H "Authorization: Bearer $GRIDOPS_API_TOKEN" |
         jq -c '{id, name, mode, paused, maxCount, autoscalingEnabled, perRunRunners}'
     done
   ```

   A pool with `"autoscalingEnabled": false` serves plain jobs today and would
   serve no per-run job. Turn its autoscaling on first, in the pool's settings,
   and check its minimum and maximum there: from then on it starts and stops
   runners by its queue. If it has to stay manual, another pool with autoscaling
   must carry the label and have room for all its jobs; if none does, leave the
   label out of step 3.

   A pool with a persistent mode, its own or its machine platforms', is refused
   the setting: see [The pool must be ephemeral](#the-pool-must-be-ephemeral).

   Then for each of those pools:

   ```sh
   curl -sS "$GRIDOPS_URL/api/v1/runner-pools/$POOL_ID" \
     -H "Authorization: Bearer $GRIDOPS_API_TOKEN" |
     jq '.perRunRunners = true
         | if (.repositoryIds | length) == 0 then del(.repositoryIds) else . end' > pool.json
   curl -sS -X PUT "$GRIDOPS_URL/api/v1/runner-pools/$POOL_ID" \
     -H "Authorization: Bearer $GRIDOPS_API_TOKEN" \
     -H 'Content-Type: application/json' -d @pool.json
   # → 200 { "ok": true, "configurationVersion": <unchanged>, "rollingReplacement": false }
   ```

   No runner is replaced. List the pools again: each that should serve these
   jobs shows `"autoscalingEnabled": true` and `"perRunRunners": true`. There is
   no switch for `perRunRunners` in the web app yet.
3. **Let the workflows ask for the label.** For workflows that read the
   repository variable `CI_RUNNER_PER_RUN`, add the pool label to it. It is a
   list of pool labels separated by spaces, and only jobs on a listed label ask
   for their run's. Start with the merge queue's label, for example
   `self-hosted-linux-queue`, and add `self-hosted-linux-fast` once that works.

While `CI_RUNNER_PER_RUN` is unset, a new GridOps with old workflows and an old
GridOps with new workflows both change nothing.

**To see that it works,** open a new run's job on GitHub: its runner's labels
are the system labels and `<pool label>--run-<run id>`. In GridOps the waiting
job is under its pool on the Overview and in Queued jobs, as any job is.

### The pool must be ephemeral

A runner for one run is meant to take one job and go, so the setting can't be
on in a pool with a persistent mode. Two places hold a mode: the pool itself,
and its machine platforms (fleet execution). Each way to save a pool answers
`400` and leaves the pool as it was when it would bring the two together:

- creating a pool with the setting on and `mode` `persistent`;
- turning the setting on while the pool's mode, or that of its machine
  platforms, is persistent;
- making a pool, or its machine platforms, persistent while the setting is on.
  Platforms that are switched off don't count until they are switched on.

> Per-run runners must be ephemeral: set the pool's mode and its platforms' to
> ephemeral, or turn `perRunRunners` off.

A pool that had both before this was refused keeps working, and its other
settings can still be changed. Set its modes to ephemeral, or turn the setting
off; after that the combination is refused there too. This finds such pools:

```sh
sqlite3 -readonly gridops.sqlite "
  SELECT id, name FROM runner_pools pool
   WHERE per_run_runners=1 AND (mode='persistent' OR EXISTS (
     SELECT 1 FROM pool_execution_profiles platform
      WHERE platform.pool_id=pool.id AND platform.enabled=1
        AND platform.archived_at IS NULL AND platform.mode='persistent'));"
```

With the setting **off** nothing changes: a job that asks for its run's label
in a persistent pool still gets a persistent runner registered for that run.

## Switch it off

Exactly the reverse, for one label at a time:

1. Remove the label from `CI_RUNNER_PER_RUN`. New runs ask for the plain label.
2. Let the per-run jobs still waiting finish, or cancel them. Queued jobs in
   GridOps shows their labels. Until they are gone, keep autoscaling on.
3. Turn `perRunRunners` off for every pool that carries the label: step 2
   above, with `false`. Jobs that still wait get their runners all the same.
4. The deployment can stay.

**Never roll GridOps back while `CI_RUNNER_PER_RUN` is set** or per-run jobs
wait. An older version starts nothing for them, and GitHub fails them after
24 hours. To roll back once they are gone, see
[the migration](#the-migration).

## When a job waits

| Why it waits | What GridOps shows | What ends it |
|---|---|---|
| The setting is off | As any waiting job | Nothing to do: it is served in the order jobs were queued |
| Every pool with the label is paused, or its provisioning circuit is open | "… no available pool" on the Overview | Resuming the pool. A pool with an open circuit tries once more every 15 minutes, also when the label's other pools are full; until then the job goes to another pool that has the label and room |
| Only pools with autoscaling off (manual mode) have the label | `manual_pool` in Queued jobs, "Manual pool, no runner started". The run's page says why. The hint in Queued jobs says the job waits for one of the pool's runners to be free; **that is not true for a per-run job:** those runners have the plain label | Turning autoscaling on for one of them. A higher desired count does not help. Otherwise GitHub fails the job after 24 hours |
| The pool is full, or its maximum is 0 | `pool_at_capacity` in Queued jobs | A finished job, or a higher maximum |
| The Mac its jobs need is out of reach | As any waiting job. The pool's other jobs go on | The first pass that reaches the Mac |
| Its runner is on a machine that stopped answering | As any waiting job; the machine is shown offline | After **10 minutes** without word from the machine the runner no longer counts for the run, and another pool, or another platform of the same pool, starts one. The silent runner keeps its place in its own pool. If the machine comes back and the runner has no job, it is removed after about 2 minutes |
| Its start request waits in a pool that was then paused, or whose machines went offline | As any waiting job | The next pass withdraws the request, and another pool with the label can start the runner |
| No room on the machine or the built-in host | The pool is `waiting`, with the reason | Room on it. A start no machine took is given up after 10 minutes and asked for again |
| The label's pool part is wrong, or the number is another run's | "… no pool has it", with the label | A corrected workflow. GridOps never starts a runner for it |
| A webhook got lost | Nothing until the next sync | The periodic GitHub sync finds the job, and the end of its run. A runner may be started for a job that is over but not yet known to be; it goes after about 2 minutes |
| Its runner died, or GitHub put the job back in the queue | As any waiting job | The next pass sees the runner gone and starts another |
| GridOps was restarted while it started the runner | "Runner start lost" in the pool's events | The start is given up after 10 minutes, and another is made |
| An older GridOps runs | Depends on that version | Upgrading it. GitHub fails the job after 24 hours |

The Overview also warns when a job that a pool with autoscaling serves has
waited for more than five minutes. A job only a manual pool matches gets no
warning: the Queued jobs tile counts it as "on a manual pool".

## The migration

Migration `0068` adds three columns and an index: `runner_pools.per_run_runners`,
`runners.target_run_id`, `runners.target_run_label` and
`runners_target_run_idx`. No table is rewritten. Building the index reads
`runners` once; it took 0.03 s on a test table of 200,000 runners.

An older version refuses to start on a database with a migration it does not
know. To go back to one, stop the API and the reconciler, and take the
migration out before you start it:

```sh
sqlite3 gridops.sqlite "
  BEGIN IMMEDIATE;
  DROP INDEX runners_target_run_idx;
  ALTER TABLE runners DROP COLUMN target_run_label;
  ALTER TABLE runners DROP COLUMN target_run_id;
  ALTER TABLE runner_pools DROP COLUMN per_run_runners;
  DELETE FROM _sqlx_migrations WHERE version=68;
  COMMIT;"
```

This rewrites `runners` (0.2 s for 200,000 rows on a test machine), and leaves
the schema as it was before. Per-run runners that still exist then count as
plain ones, so let them finish first. Every pool's setting is off after the next
upgrade.
