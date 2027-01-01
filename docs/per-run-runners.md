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
for example because the Mac its jobs need is out of reach or full. When the
runner is for the built-in host or its Mac, GridOps asks there first, and gives
up the warm runner only once the host has admitted the new one. If the host is
full, only a warm runner of the same kind, Docker or macOS, can make way. Two
exceptions. For the Mac's line for VM slots, an idle runner on a machine leaves
first (see [below](#known-limits)), because its place takes a while to come free
and the turn would be lost. And for a platform that runs both on machines and on
the built-in host, a machine that is up counts as able to start the runner, even
when it is full.

A pool is in the line for the Mac's slots only while it asks for a slot. It also
asks while a place of its own is on its way back for a waiting run, so it keeps
its turn. When its turn comes before the place does, the slot goes to the next
pool and this one starts again at the end. So does a pool that has missed a whole
pass.

If a job for the plain label has waited longer than that run, it gets the place
the warm runner leaves, also when its own runner goes to a machine. If its
machines are full or out of reach and the built-in host can't start it either,
the job keeps its turn and the run behind it goes on. In a pool that mixes fleet
machines with the built-in host there are exceptions, see the
[known limits](#known-limits).

The warm runner also stays when its own machine is paused or has not been heard
from for 45 seconds, since removing it would free nothing. On a machine the
place is free only once the machine has proved the runner gone, and until then
GridOps gives up no other for a start that this place is enough for. While a run
waits that holds for the pool's plain starts too, and on a full machine as in a
full pool. A pool with more runners than its maximum, because that was lowered,
starts none until enough of them are gone.

**A place that comes free is for the run that waits for it.** Until the run has
its place, plain runners behind it start only where another place is left, also
when that leaves the pool short of its minimum for a while. Plain start requests
behind the run that would take its place are withdrawn, and made again later.
Places of runners that are gone but not proven gone don't count as left. If the
built-in host has already replaced such a runner, the pool can hold more than its
maximum in this count. It then gives up its warm runners for the run one after
the other, until the run has a place.

**Where no place can come free, a run waits for none.** That is so when runners
that are stuck, out of sight or idle on a machine that can't clean up hold the
pool's whole maximum (see
[Runners on machines that say nothing](#runners-on-machines-that-say-nothing)).
The run then holds back no plain job in that pool, except on a platform whose
machines all take no work (below), and costs it no warm runner.
It starts in another pool with room, or here once a machine is back.

**A run that can't be served now keeps its turn but holds no place,** so the
jobs behind it go on. The exception is a place that a warm runner on a machine
left for it: that one is kept for half an hour or longer (see
[Known limits](#known-limits)). A start that is refused or put off, because the
Mac's slots are taken for example, stops only the jobs that need the same provider.
So it is with a plain job ahead of a run or behind it, in a pool that also uses the
built-in host: when no runner for it can start now, the jobs for other platforms go
on, and the pool still refills its minimum.
On machines a pool has at most one start request waiting per platform for its
runs, for the run it serves next. When a run with an earlier turn arrives, a
request of a later run that still waits is withdrawn, and asked for again
afterwards. A pool that is
[first on shared machines](fleet-api.md#first-on-shared-machines) and doesn't use
the built-in host has one request waiting for each job of its runs instead, up to its
free places, if it has one platform only. So places that come free between two passes
don't go to other pools. While a plain job of the pool has an
earlier turn than a run, that run asks for one at a time, as elsewhere. When the turns
change, the next pass or early round withdraws the requests that are too early and makes
them again in their turn. A request that can't be served, because the pool was paused, has no
room left for a run or its machines went offline, is withdrawn at once. While a
run waits, for a place or for a machine, the pool also has at most one new plain
start request waiting per platform. On a platform that runs on machines only, no
job behind a run that waits there for its turn or its place, plain or of a later
run, gets or keeps a request, even when another place is left. That also holds
while no machine of the platform takes work: the run's own request is withdrawn
so that another pool can serve it, and when a machine is back the run goes first.
Only while the pool starts nothing at all, because it waits to try again after a
failed start, do plain requests made before stay.
Other platforms and the built-in host go on.

**A runner whose start fails on a machine keeps its turn.** Its replacement
stands where the failed request stood, before every request made after that one.
The same goes for a plain runner while a run's request waits in the pool. A
start that fails every time has its turn three times. Then the next request that
waits is placed, and the run asks again.

**The pool's desired count means its plain runners.** Those for one run come on
top, and all of them together stay within the pool's maximum. The same goes for
the number you give when you scale a pool: a pool scaled to five keeps five plain
runners, within its maximum, however many runs it serves. So a pool can show
more runners online than its desired count, and a job that asks for its run's
label never raises the count.

A runner that is still connecting, or that a job names, is never removed by the
clean-up or to make room, even while it is not shown as busy yet. A machine's
plain runner makes room for a run only once GitHub has shown it online and
without a job for 2 minutes, as for [any other waiting
work](fleet-api.md#domain-relationships) (#405).

**A run and a plain job wait at once.** GitHub may have given the plain job to
any idle runner that could take it, and still show the job as queued. So while a
run waits:

- For the job's first 2 minutes in the queue, every idle runner that could take
  it stays. The 2 minutes count from when GridOps learned that the job is
  queued: from a late webhook or sync, or from the end of a wait for an
  approval, whatever GitHub's own times say.
- After that one such runner stays for each waiting plain job, and the others may
  make room for the run. A machine's runner counts as the one that stays only if
  GitHub showed it online and without a job in the last 5 minutes (or since the
  pass before, if passes are further apart). Until GitHub has shown enough of
  them so, they all stay.
- A runner that GitHub shows offline stays only for a job in its first 2 minutes.
  An older job doesn't keep it. It goes once it has been offline for long enough
  that it can't be connecting any more, by the same limits as for [any other
  waiting work](fleet-api.md#domain-relationships).

This holds when the pool is full and when the machine is. GridOps asks GitHub
about the runners that stay too, within the limits of those questions, so a run
may wait a few passes longer. A job that nobody takes keeps its runner for as
long as it is queued.

**If GitHub gives no answer about a runner, or answers with an error, the runner
stays,** since it may have a job. GridOps asks about it again every minute while
work waits, and asks about the others too: a question that hangs comes last the
next time. If the failures last:

| After | What happens |
| --- | --- |
| 5 minutes | The pool's Events show a warning that names the runner and the error (`runner.github_unanswered`). |
| 10 minutes | The runner's place no longer counts as room for a run, so another pool with the label can take the run's jobs. The Events (`runner.github_unanswered_limit`) and the reconciler's log ("limit reached") say so. |
| GitHub answers again | The place counts as before (`runner.github_answered`). |

- The time runs only while GitHub answers other questions about the same
  installation, or refuses this one (such as `403`). During an outage or a rate
  limit, or while GitHub doesn't accept the App's credentials, it stands still, so
  none of these marks a runner. A restart of the reconciler
  goes on from the last event.
- If GitHub says that the runner's installation is suspended, its place stops
  counting at once.
- After the 10 minutes GridOps asks GitHub, at most once a minute, to remove the
  runner's registration. GitHub refuses that while the runner has a job, so a
  removal proves that it has none, and GridOps then removes the runner: at most
  one per pool and pass, and not while a job that was just queued could still go
  to it. A pass waits at most 5 seconds for that answer. Any other answer keeps the runner, its container and its machine's
  capacity until GitHub answers or somebody [clears it by hand](#clear-a-runner-github-gives-no-answer-about) (#448).

One risk is left: if GitHub hands out a job that has been queued for longer than
2 minutes at just the moment its runner makes room, the job can lose that runner.
When GitHub already shows the runner busy, or a job in GridOps names it, it stays
however long the job has waited.

**Only a pool with autoscaling on starts runners for these jobs**, whether the
setting is on or off. With autoscaling off (manual mode) a pool keeps its fixed
number of runners. Those have the plain label, so they can't take a per-run job.

### Clear a runner GitHub gives no answer about

An idle machine runner that was marked after the 10 minutes, and whose
registration GitHub neither removes nor shows, keeps its container and its
machine's capacity. The likely case is a suspended App installation. GridOps
doesn't ask GitHub to remove a runner without a known GitHub id, such as a
persistent one before its first job, so that one stays too. No job is lost and
no run waits for the place: the cost is the capacity of one runner on that
machine. (#448)

To spot one:

- The pool's settings say under Fleet execution how many places such runners
  hold and since when, for administrators and while the pool runs on machines.
  The API has it as
  [`silentRunners`](fleet-api.md#places-held-by-runners-github-gives-no-answer-about).
- In the runner lists the runner's row is marked "No answer from GitHub · place
  held". Its details say since when.
- The pool's Events show "GitHub gives no answer"
  (`runner.github_unanswered_limit`), with the runner's name and the last error,
  and no later "GitHub answers again" (`runner.github_answered`) for that runner.
- The reconciler's log says "GitHub gives no answer about a fleet runner: limit
  reached", and then about once a minute "GitHub did not remove the registration
  of a fleet runner it gives no answer about; keeping the runner", or that it did
  not say so in time.

To clear it:

1. Check that the runner has no job: its output in GridOps, or the repository's
   Actions page on GitHub. GridOps can't tell.
2. If the installation is suspended, end the suspension if you want the runner
   back. Its place counts again at the next answer.
3. Otherwise use **Delete runner** in the runner's menu. This works while GitHub
   fails, and GridOps tries to remove the registration again later. **It also stops
   a job that is running.**

GridOps does not clear such a runner by itself, because nothing on the machine
proves that it is idle. A runner can have accepted a job from GitHub a moment
before the job's process exists. Freezing the container to look freezes that same
moment: the container looks idle, and stopping it loses the job. A freeze that an
agent's crash leaves behind would also stall a job that does run.

## Known limits

[The check before you switch it on](#switch-it-on) excludes all of these but the
last two groups (#432).
They don't depend on a pool's own `perRunRunners` setting: it is enough that a
job asks for its run's label and the pool carries that label.

**A pool that mixes platforms or hosts.** It has more than one platform, or it
runs on fleet machines and on the built-in host: Linux on machines and macOS on
the built-in Mac, for example, or arm64 machines beside a built-in Docker host on
x64. A pool with exactly one platform, on fleet machines only, has neither of
these limits. The first needs the built-in host beside machines, the second two
platforms.

- **A run on the built-in host can cost an idle runner on a machine and still
  wait for the host.** In a full pool the idle runner's place comes free only when
  its machine has proved it gone, and the host may be full by then. The run keeps
  the place for half an hour the first time, or until the host refuses it for another
  reason than a lack of room. No job behind the run gets the place meanwhile, and a
  start request behind it that would take the place on a machine is withdrawn. If
  another idle runner is left that no job needs, it makes way for the next of those
  jobs instead, and that job's runner starts once its own place is free. A pool keeps
  one place at a time, and none for a plain job: if there is no room for its runner
  by then, the place can go to another job or to the pool's minimum, and the job can
  cost one more idle runner later.
  After that a further idle runner goes for this run only once the host has admitted
  one, and the run keeps that place twice as long as the last one, up to 32 hours. On
  the built-in Docker host, which has no line, that is so from the start. The
  reconciler has the kept place in memory only: after a restart, or when a second
  reconciler has filled the place, the run can cost one more runner. In the second
  case its time goes on and does not start again.
- **The next plain runner may not be for the oldest plain job.** A pool with two
  platforms starts it on the platform that lacks the most runners, not on the one
  of the oldest job. Only prioritised jobs, and those that have waited longer
  than the pool's priority window, go by age there. While a run waits in a pool that
  also uses the built-in host, a job that no idle runner can take gets a runner of
  its own platform and repository instead.

**Two pools with the same label that share a machine** have no common start
order. Each serves its own waiting jobs in order, but when both want the
machine's next place, the younger job of one pool can get it before the older job
of the other.

**A pool of repositories** (#437):

- **A younger plain job can start before a run** in a pool of repositories if no
  machine of the platform may serve the run's repository: that run holds nothing back
  there. If one may, but is full or away, the run keeps its turn, and younger plain
  jobs wait too, also for the platform's other machines.
- **A run can wait for a full machine while another platform has room** in a pool of
  repositories: GridOps picks the platform with the most room, and also counts the room
  of machines that may not serve the run's repository.

**A pool on fleet machines only whose `queueScaleFactor` is above 1.** While older
plain jobs stay queued that nobody takes, a full pool can swap its idle runners for
new ones of the same kind, and a younger run waits as long: a job's second runner
goes before the run. The check doesn't look for it. In a pool that also uses the
built-in host a job's further runners come after the runs.

**These can happen in every pool.** They change no order between waiting jobs for
longer than a moment, so the check doesn't look for them:

- **A free place can stay empty until the next pass,** 30 seconds unless set
  otherwise: after an outage, and in a pool that may use the built-in host. No
  later job may have a request there meanwhile. The place of a finished runner on
  a machine is given on within seconds, in the same order as in a pass
  ([Fleet agent](fleet-agent.md), #426); only a warm runner that has to make way
  for a run goes in a pass.
- **A younger job can go first in a short moment inside a pass,** when a machine
  comes back or a failed start is recorded just between two of its steps.

## Changes for every pool

One thing changes for a pool that serves no per-run label too:

- **The maximum holds with two passes at once.** The statement that records a
  runner checks it, so two reconcilers, or a pass and an action in the web app,
  can't both take the last place. An action that comes too late answers `409`.

Everything else is as it was. In particular an idle GitHub runner on a machine, one that
is online, gives way when a request waits there for a job that the runner can't take, of
its own pool or another, and the runner's own pool has a request waiting too: a pool
that has all the runners it wants makes no room for others. It doesn't give way for a
request that the machine can't take: one that is too large for it, or whose repository
or organization it may not serve. Nor does it while the machine takes no new runners
because its starts keep failing, up to 15 minutes, so a job that then goes there waits
for the room only from that time on.

A waiting job doesn't cost another idle runner while there is room for it on the way
back (#437). That room counts for the requests in the order in which admission tries
them. So a job behind another request, with a job or without, costs a runner of its
own, also when that request could go to another machine. So does one when something
else took the room, or when the machine hasn't proved the first runner gone within five
minutes. The pools take turns, so of two jobs of one pool the second is behind the first
request of every other pool, also a younger one: two such jobs can cost three idle
runners. A job in a full pool can cost a second one when the room is on another machine.

A job whose runner needs the room of several is the exception: it costs an idle runner
in each pass until it fits, as before. Places come back one at a time, and a smaller
request can take each of them first. Once its platform has waited an hour for room,
a machine is held for it, and its places add up until the runner fits
([the rule](fleet-api.md#runners-that-need-more-room-than-comes-free-at-once), #477).

## Runners on machines that say nothing

**A runner covers its run only while GridOps can still hear of it. It holds its
pool's place and its machine's budget until the machine proves it gone. And a
place that has been unusable for ten minutes attracts no more per-run jobs.**

The words:

- **Silent:** the machine's last heartbeat is more than 10 minutes old, by the
  server's clock. One heartbeat ends the silence.
- **Out of reach:** no heartbeat for 45 seconds. The machine gets no new work,
  and nothing is taken from the runners already there.
- **Not proven gone:** the machine has not yet confirmed that the runner is gone
  and can't start later. A runner may exist, whatever GridOps shows for it.
- **Leaving:** the runner is out of service but not proven gone, for less than
  10 minutes, and its machine is not silent. This is normal after every job. The
  10 minutes start again when the machine is first asked to clean up.
  A runner that a job still holds is not leaving, though its row is out of
  service: its place counts like that of a busy runner until the job ends,
  however long that takes, unless the machine is silent.
- **Stuck:** the same, but for 10 minutes or more, or the machine is silent. The
  10 minutes also cover a machine that answers but can't clean up: one that is
  paused, or whose agent is old.
- **Earlier epoch:** the machine was recovered or enrolled again after the runner
  was placed. The runner can't be looked at any more, only cleaned up.
- **Out of sight:** in service on a silent machine, or of an earlier epoch.

What each state counts for. "Before / after" is the 10-minute limit:

| The runner's state | Covers a job of its run | Holds a place against a run | Holds the machine's budget | Leaves the pool room for a per-run job |
|---|---|---|---|---|
| Its request waits for a machine | yes, but see "when a job goes to another pool" | no | no | yes |
| Preparing | yes / no | yes | yes | yes / no |
| Registering | yes / given up | yes / no | yes / no | yes |
| Starting, asked for under 5 minutes ago | yes | yes | yes | yes |
| Running, idle | yes / no | yes | yes | yes / no |
| Running, with a job | no, the job no longer waits | yes | yes | no |
| Running, its job over | no, if ephemeral: it takes no other | yes | yes | yes / no |
| Start not confirmed within 5 minutes | no | yes | yes | yes / no |
| Out of service, not proven gone | no | yes | yes | yes (leaving) / no (stuck, or held by a job) |
| Proven gone | no | no | no | yes |
| Earlier epoch | no, at once | yes | yes | no, at once; once out of service, as in that row |

**Plain runners** count this way only when the question is asked for a per-run
job. For plain jobs they cover, and leave room, as they always did. A plain
runner without a job on a machine that is heard from but can't clean up, such as
a paused one, leaves no room for a per-run job, at once: it can't make way.

**When a job goes to another pool.** At once when no platform of the pool that
runs the job can take work, or the pool's circuit is open and its next attempt
not due. Otherwise when the pool has no room left for a run, so a machine that
fell silent keeps a job from the other pools for at most 10 minutes. Two pools
never both start a runner for one job: each start asks again, over all pools, in
the statement that records it. If the silent runner comes back after that, there
is one runner too many, which the clean-up removes.

A request that only waits for a machine doesn't hold the job in its pool. Once
another pool counts the job and has room for it, that pool makes a request of its
own, and the run waits in both:

- **All its requests stay until each of its waiting jobs has a placed runner.** The
  placement that serves the last job withdraws the requests left over, in the same
  transaction (reason `placed_elsewhere`). A runner that has its job, or has had
  it, counts for no other, also while its machine has still to clean it up.
- **No machine takes a runner that the run has no job for.** If a job was
  cancelled while the request waited, the request is withdrawn instead
  (`run_needs_no_runner`). So a run is never given more placed runners than it has
  jobs waiting.
- **The request keeps its run's turn in its pool,** although another pool counts
  the job by now: a younger run there goes behind it.
- **A pool on the built-in host starts its runner at once,** and is the exception
  to the first point. As it records that runner it withdraws as many requests that
  wait elsewhere as the run has too many, also when another of its jobs still waits.
- **A start that fails gets its replacement in its own pool,** whatever waits in
  others.

Four limits are accepted. The last one also holds in a single pool:

- **The pool that no longer counts the job doesn't ask again.** Its request goes
  when a run with an earlier turn there needs the machine or keeps the place it
  would take, and after 10 minutes without a machine, as any request. From then on the run waits only in the pool
  that counts its job, as a run that never moved does.
- **A broken machine can hold the run, 15 minutes at a time, for as long as its
  starts fail.** Its pool's request is placed there, so the one in the other pool
  goes. If three starts then fail, the machine gets no new runner until the
  failures are 15 minutes old or an operator lifts the pause; then it is tried
  again. Meanwhile the pool still counts the job, though the other pool may have
  room. It ends when the machine works again, is taken offline or is paused. Which
  pool counts a job depends on whether its machines are online and allowed, not on
  how their last starts went: that is judged for each machine when a runner is
  placed. To judge it for every queued job as well would change how each pool's
  jobs are shared out.
- **One job can cost two warm runners,** when it has a start request in both pools:
  each request counts as a job of its own. Both runners can be of the same pool. No job
  waits longer for it, and a pool's minimum comes back when there is room.
- **A run's next job can cost a warm runner although a place is about to come
  back.** In a full pool, a runner that has finished its job but is not cleaned up
  yet covers no other job, and its place doesn't count as coming back. The time
  between is seconds on a healthy machine. No job waits longer for it.

**Meanwhile GridOps may** withdraw a request that waits, give up a runner that
could not be registered within 10 minutes (no start was sent, so none exists),
and start another runner for the run where there is a free place. **It never**
counts a place or a budget as free because time has passed, starts a runner on
the built-in host in place of one not proven gone, or gives up a warm runner on a
machine out of reach. It leaves the idle runner of a silent machine alone.

**When the machine comes back:**

| What it brings | What happens |
|---|---|
| An idle runner whose job was served elsewhere | It covers its run again. With no job waiting it goes after about 2 minutes |
| A runner that took the job itself | It is kept. The other pool's runner is the one too many |
| A runner still connecting | It is not removed. Once connected it is like the first row |
| A preparation that failed, or a start that never arrived | It is given up, and its place is free |
| A start that succeeded after GridOps gave it up | If a job in GridOps names the runner, it stays until that job ends (#421). Otherwise it is cleaned up. Its place is free once the machine has proved it gone |
| A new epoch, with its data | The runner covers nothing. Its row goes and the machine cleans it up |

**Two cases are accepted as they are:**

- **GridOps itself was down for more than 10 minutes.** Every machine looks
  silent until its first heartbeat. The built-in host may then start one extra
  runner per waiting job, within the pool's maximum. It is removed after about 2
  minutes without a job.
- **A machine that is heard from only every 9 minutes** is never silent. If its
  runner lives but can't reach GitHub, its run waits as long as this lasts.

A machine that never comes back, or comes back without its data, can't prove a
running runner gone. That costs its pool one place until an administrator frees
it, see [A runner whose machine never returns](#a-runner-whose-machine-never-returns).
It holds up no run elsewhere.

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
   label out of step 4.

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
3. **Check the pools before you set the variable.** Every pool that carries a label
   in `CI_RUNNER_PER_RUN` must have exactly one enabled platform, on fleet machines
   only (placement `machines`). Check every pool with the label, whatever its state
   and also when its `perRunRunners` is off: it can get such a job too. A pool
   without a platform fails the check. If one pool fails, don't set the variable
   (#432).

   Each of these pools is also organization-wide and has a minimum of 0 (#437).
   The list in step 2 doesn't show the scope, the minimum or the platforms: look
   at `scope`, `minCount` and the pool's fleet platforms as well.

   No two pools that carry the same label in `CI_RUNNER_PER_RUN` share a machine. Each pool serves its own waiting jobs in order; two pools with one
   label that compete for the same machine have no common order. If two of them
   share a machine, the variable is not set.
   For this second check count every pool with the label, paused ones too, and every
   machine the pool may use that isn't retired, also one that is draining, offline or
   busy: those on the platform's machine list, or, for a platform that runs on all
   authorized machines, every machine with its system.

   The [known limits](#known-limits) say why.
4. **Let the workflows ask for the label.** For workflows that read the
   repository variable `CI_RUNNER_PER_RUN`, add the pool label to it. It is a
   list of pool labels separated by spaces, and only jobs on a listed label ask
   for their run's. Start with the merge queue's label, for example
   `self-hosted-linux-queue`, and add `self-hosted-linux-fast` once that works.

While `CI_RUNNER_PER_RUN` is unset, a new GridOps with old workflows and an old
GridOps with new workflows both change nothing. The pool setting alone doesn't
switch these runners off: a job that asks for its run's label gets one whatever
`perRunRunners` says. So there are none only while no job asks for its run's
label, which also means that no workflow writes such a label itself.

**To see that it works,** open a new run's job on GitHub: its runner's labels
are the system labels and `<pool label>--run-<run id>`. In GridOps the waiting
job is under its pool on the Overview and in Queued jobs, as any job is.

### The pool must be ephemeral

A runner for one run is meant to take one job and go, so the setting can't be
on in a pool with a persistent mode. Two places hold a mode: the pool itself,
and its machine platforms (fleet execution). Each way to save a pool answers
`400` when it would bring the two together, and leaves the pool, its platforms and
their targets as they were. (A repository or organization that the refused save
named for the first time can stay in the list of known targets; no pool uses it.)
Refused are:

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
| Its runner is on a machine that stopped answering | As any waiting job; the machine is shown offline | After **10 minutes** without word from the machine the runner no longer counts for the run, and another pool, or another platform of the same pool, starts one. See [Runners on machines that say nothing](#runners-on-machines-that-say-nothing) |
| The pool's last place is held by a runner that is gone but not proven gone | As any waiting job | The machine's proof, normally within a minute. After **10 minutes** without it the job goes to another pool with the label. For a pool pinned to machines it goes there at once when the machine takes no new work, for example because it is offline (#400). If there is none, it waits for the proof, or for an administrator if the [machine never returns](#a-runner-whose-machine-never-returns) |
| Its start request waits in a pool that was then paused or filled up, or whose machines went offline | As any waiting job | The next pass withdraws the request, and another pool with the label can start the runner |
| No room on the machine or the built-in host | The pool is `waiting`, with the reason | Room on it. A start no machine took is given up after 10 minutes and asked for again |
| The label's pool part is wrong, or the number is another run's | "… no pool has it", with the label | A corrected workflow. GridOps never starts a runner for it |
| A webhook got lost | Nothing until the next sync | The periodic GitHub sync finds the job, and the end of its run. A runner may be started for a job that is over but not yet known to be; it goes after about 2 minutes |
| Its runner died, or GitHub put the job back in the queue | As any waiting job | The next pass sees the runner gone and starts another |
| GridOps was restarted while it started the runner | "Runner start lost" in the pool's events | The start is given up after 10 minutes, and another is made |
| An older GridOps runs | Depends on that version | Upgrading it. GitHub fails the job after 24 hours |

The Overview also warns when a job that a pool with autoscaling serves has
waited for more than five minutes. A job only a manual pool matches gets no
warning: the Queued jobs tile counts it as "on a manual pool".

## A runner whose machine never returns

A runner that is `running` on a machine that stops answering, or that comes back
with a new data directory, can't be cleaned: GridOps has no proof that it is
gone. It keeps its place in the pool and its share of the machine's budget, and
no timer frees them. An administrator frees them from the machine's page
(**Unconfirmed jobs**, **Repair**) once the machine is gone for good (#422). The
place is free after the next pass.

The repair is offered for such a runner when its machine has sent no heartbeat
for 10 minutes, or when the runner is from before the machine was recovered or
enrolled again. It is never offered for one that is `running` since then on a
machine that is heard from. The list also shows runners whose start or cleanup
was never confirmed (see [the fleet agent](fleet-agent.md)). If the runner is
still running on the machine, stop it there.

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
