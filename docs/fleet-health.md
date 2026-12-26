# The fleet health page

**Fleet → Health** (`/fleet/health`) answers "is the fleet doing its job, and if not, where?" for
the last hour, 24 hours or 7 days. This page says what each number means and what to do when it
drops. The exact formulas are in [design/fleet-health.md](design/fleet-health.md).

## Where to look first

1. **Areas of concern**, worst first. Each says what is wrong, with the numbers, and links to what
   explains it. `critical` needs someone now, `warning` today, `info` is only worth knowing.
2. **The fleet's score**, then the parts under it that lost points. Each says what was measured, the
   target and the points it cost.
3. **The machine table**, worst score first. Open a machine to see its parts, its speed and what it
   spent its time on.

A score of 90 or more is good, 70 to 89 fair, under 70 poor. A part without enough data (fewer than
20 jobs, or no samples) says so and takes no points.

Look at 24 hours for how today went and at 7 days for whether it is getting better. The 1 hour view
holds only the hour in progress, so it moves a lot.

## The fleet's score

| Part | What it means | When it drops |
|---|---|---|
| Queue wait (40) | nine of ten jobs started within this time; full points up to 1 minute, none from 10 | See which pool has the queue. Look for `empty-places`: places that stand empty have a cause it names. If every place is taken, the fleet is too small for that hour: add a machine or raise the pool's maximum, or make the jobs shorter or fewer |
| Start reliability (20) | runners that started, of those GridOps tried to start; only failures of the machine count | Open the machine with the failures and read its recent ones. After several, GridOps stops giving the machine work for a while by itself |
| Infrastructure failures (15) | jobs lost to a machine: its placement failed, or it went silent while the job ran | Look for a machine that lost its power or network. Run the lost jobs again |
| Capacity fit (15) | hours in which a tenth of the jobs waited while the machines were under half busy | The capacity was there and jobs could not use it: check pool maximums, which machines a pool may use, and the CPU a runner reserves |
| Availability (10) | how much of the machines' time they were online, weighted by size | See `host-offline` |

## A machine's score

| Part | What it means | When it drops |
|---|---|---|
| Availability (25) | how much of its time it was online | Check its power, its network and the agent's service ([fleet-agent.md](fleet-agent.md)) |
| Start reliability (25) | as for the fleet, this machine only | Read its recent failures on its page |
| Relative speed (25) | how long it takes for jobs the other machines also run; 1.0 is typical, 2.0 twice as slow | Look at "Slowest job keys". Fewer runners at a time, or more CPU for each, help a crowded machine |
| Headroom (15) | the lower of free disk and free memory of the whole machine | Free up disk, or lower the machine's runner budget |
| Busy share (10) | how much of its CPU budget its jobs reserved; it costs points only while jobs of its own pools waited | Check the machine is active and the pool may use it |

## Machines set aside on purpose

A machine someone drained, paused or put in maintenance is not a fault. It stays on the page as an
`info` concern, "set aside", with whether it is online and when it was last heard from. The hours it
was set aside in do not count for its availability and busy share or for the fleet's. If it went off
while jobs were still running on it, the concern is a warning.

So drain a machine before you switch it off. One switched off without it is an outage. A machine
GridOps quarantined is never "set aside": something is wrong with it.

A laptop that sleeps while it is active counts as offline. Drain it, or give it a CPU budget of 0,
which leaves it without a score.

## Concerns

| Concern | What to do |
|---|---|
| `host-offline` | No sample for 5 minutes. Check power, network and the agent. If it stays off, drain it |
| `host-set-aside` | Nothing, unless it should be back: activate it |
| `start-gate`, `start-failures` | Read the machine's recent failures. The gate opens again by itself |
| `undelivered-commands` | The machine's agent is slow or its connection is bad |
| `disk` | Free up disk space on the machine |
| `io-pressure` | Its disks hold its jobs up: run fewer at a time there |
| `uncertain` | GridOps cannot tell whether a runner still runs. Follow what the concern says |
| `unmatched-jobs` | No pool has the labels the job asks for: correct the workflow or a pool |
| `empty-places` | Jobs wait beside empty places. The concern names the cause |
| `oldest-queued` | See queue wait |
| `pool-over-machines` | The pool's maximum is higher than its machines can hold |
| `host-slow`, `host-idle-while-queued`, `host-score` | See the machine's score above |
| `fleet-component` | See the fleet's score above |
| `category-other` | Many jobs match no category rule. Add one under **Settings → General** |
| `cache-gate…` | A workflow step to change; the concern gives the fix |

## Targets

The targets are the same for every fleet and are listed in
[design/fleet-health.md](design/fleet-health.md#scores).
