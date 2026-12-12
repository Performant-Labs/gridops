# Brief: #362, host I/O pressure and disk latency (A/B copy of gridops#352)

Base commit: b1972f3. This story is a copy of gridops#352, filed for the aftersight#3851 rigor measurement; implement #352 exactly as written below.

## Problem
A host whose runners share one disk with Docker and the job workspaces can be saturated on I/O while CPU sits mostly idle. During CI waves we measured disk await of 12–14 ms, util 75–79%, queue depth 32, and I/O PSI `full avg300` of 6–7%. fsync-sensitive tests on that host failed on 1.5–4.4 s timing windows; the same commit passed on two other hosts.

The agent's samples record CPU, memory and free disk, but nothing about I/O, so fleet health could not see this.

## Fix
- Add `/proc/pressure/io` (some/full avg10/avg60/avg300) and per-disk await and util for the disk(s) backing Docker and the runner workspaces to the agent's host samples.
- Show them in the host view.
- Raise a fleet-health concern when I/O pressure stays high (e.g. `full avg300` ≥ 5% for 15 min), naming the host and disk.
- Choose thresholds from measured data and document them.

## Done when
- A loaded host shows its I/O pressure in fleet health.
- A test raises and clears the concern.
- The protocol change follows the server-first deploy order.


The PR closes #362 and #352.
