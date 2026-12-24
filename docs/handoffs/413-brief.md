# Host agent: Git cache `git gc` only when due and at a quiet moment (#413), and the peak use of a work folder in memory (#418)

- Title (Conventional Commit): perf(host-agent): run the Git cache's gc only when due and quiet, and log a work folder's peak
- Closes (PR body): #418
- Refs (PR body): #413 (its acceptance has an item measured on a machine after installing)

**Branch:** issue-413-gc-and-peak-use
**Review-rigor:** single-review (chosen by the operator's coordinating session, as for #406 and #414)
**Forward-compat:** N/A (changes existing host-agent files only)
**Design (Phase 3):** N/A (no UI surface)

## Objective

Two independent host-agent changes in one pull request: (A, #413) the Git cache's hourly upkeep keeps its cheap work but runs
`git gc` on a mirror only when enough changed or a longest interval passed, and then only at a quiet moment, up to a bound; (B,
#418) with a pool's work folder in memory (#414), the once-per-job log line reports a peak, not only the use at the job's end.

Read both issues in full: `gh issue view 413 --repo Performant-Labs/gridops` and `gh issue view 418 --repo Performant-Labs/gridops`.
#406 (PR #416) and #414 (PR #417) are merged; both changes build on them.

## Scope (hard limits)

- Only `crates/gridops-host-agent/` (sources and tests), `docs/fleet-agent.md` and `CHANGELOG.md` (an `Unreleased` entry each).
  No API, reconciler, protocol, database, web, `gridops-core` or `fleet/` change. If a part cannot be done inside this, stop
  and say so instead of widening the scope.
- **Keep A and B in disjoint files** (except `docs/fleet-agent.md` and `CHANGELOG.md`, where each has its own section or
  entry), so either can be taken out alone. A: `src/git_cache/` (`maintenance.rs`, `store.rs`, `proxy.rs`, `mod.rs` if
  needed), `src/activity.rs`, `src/dispatch.rs`, `src/output.rs`. B: `src/docker.rs` and `src/docker/work_in_memory.rs`,
  and the work-in-memory test files.
- Existing settings and defaults keep working. No new environment setting is needed for either part.
- The repository is public: no production data, machine names, site addresses or secrets in code, tests, docs or comments.
  Say "a CI host".

## Part A (#413): `git gc` only when due, at a quiet moment

### What stays hourly (unchanged)

The pass every `EVERY` (1 h) still removes leftovers older than `LEFTOVER_AFTER`, drops want refs unserved for
`UNSERVED_FOR`, and evicts least recently used mirrors while the total is over `GRIDOPS_AGENT_GIT_CACHE_MAX_GB`, which counts
the real bytes on disk (`size`). Eviction runs in every pass whether or not any `gc` runs.

### When a mirror is due for `git gc`

Read once per mirror in the pass, with `git count-objects -v` while the pass already holds that mirror's exclusive lock to drop
want refs (milliseconds; no extra lock). A mirror is **due** when either:

1. **Threshold:** `count` (loose objects) is at least **6,700**, or `packs` is at least **50**. These are git's own
   `gc --auto` limits (`gc.auto`, `gc.autoPackLimit`), which the mirrors turn off (`gc.auto=0`) only so that git never starts
   one of its own: they are git's judgement of when a repository has changed enough to be worth a rewrite, and they bound how
   many packs and loose objects a fetch from the mirror searches, so fetches stay as fast. A refresh adds a pack when it
   brings 100 objects or more, else loose objects, so the warm-up's refreshes every few minutes reach the pack limit on a busy
   mirror in hours, not minutes.
2. **Longest interval:** the mirror's last `gc` was **24 hours** ago or more, and there is something to collect: more than
   one pack, any loose object, or want refs dropped since its last `gc`. A day is the issue's own figure: at most one whole
   rewrite of each mirror a day instead of one an hour, and a day's want-ref drops and small packs are collected within it.

A mirror with neither is not collected in that pass, whatever was refreshed. The in-memory "refreshed since the last
maintenance" set (`Store::refreshed`, `take_refreshed`) no longer decides anything; remove it if nothing else reads it.
Dropping stale want refs no longer forces a `gc` by itself: their objects go at the next due one, at most a day later, and
`size` keeps counting them until then.

### The last `gc` survives a restart

Each mirror keeps a marker file, `gridops-gc` (beside `gridops-used`, see `USED_MARKER`), whose modification time is when
its last `gc` finished successfully. A restarted agent reads it, so a restart never resets the 24 hours, however often the
agent restarts. A mirror without the marker (one an older build made, or a new or rebuilt one) gets it with the current time
when a pass first sees it: the 24 hours start once, at the first pass after the upgrade, and a threshold still applies at once.
A marker dated in the future (a clock set back) counts as past the longest interval. The marker is zero bytes, so `size` is
unchanged, and the history check's fingerprint reads only refs and objects, so it does not change it.

### The quiet moment, and the bound

After its cheap work and eviction, the pass collects its due mirrors one at a time. Before each, it waits for a **quiet
moment**: no runner being prepared or started now, and none prepared, started or picking up a job, and no job's fetch through
the cache, in the last **5 minutes** (the first minutes of a job, when its checkout and installs load the disk; the measured
stalls in #413 came within a minute of three job starts). It waits at most **30 minutes** from the first wait of the pass (the
bound); once that has passed, every remaining due mirror of the pass is collected without waiting. 30 minutes keeps a pass,
with a long `gc` of a large mirror after it, inside its hour, so the hourly work keeps its rhythm, and a machine that is never
quiet still gets its upkeep every pass in which a mirror is due.

How the agent knows (an in-memory record, no I/O, no new thread): a small process-wide record in `src/activity.rs` (for
example `Starts`) holds how many runner preparations or starts are running and when the last start-like event happened.

- **A runner being prepared or started:** `dispatch.rs` holds a guard from just before it executes a `PrepareEnvironment`
  or `StartRunner` command until it has its outcome (next to `activity::starting` / `activity::finished`); dropping the
  guard records the time. This covers every runtime, the image pull and the externals copy included.
- **A job that has just started:** `activity::JobLines` already finds "runner picked up job" in the runner's output as it is
  streamed (`output.rs`); it records the time there.
- **A job's fetch through the Git cache:** where the proxy starts answering a job's fetch (the same place that records a job's
  use, `By::Job`), it records the time. A job's checkout is normally its first step.

The wait reads that record only: on a change or a timer for the rest of the 5 minutes; how it wakes is the implementer's
choice, but it does no I/O while it waits.

### The wait holds no lock and delays no fetch

- No mirror lock is held while waiting for a quiet moment.
- To collect, the pass takes the mirror's exclusive lock only when it is free (`try_write_owned`), never by queueing for it:
  a queued writer would make every new fetch of that mirror wait behind it (tokio's `RwLock` is fair). While the lock is
  busy, it tries again a few seconds later, inside the same bound; a mirror that stays busy past the bound is left for the
  next pass and logged at debug.
- With the lock held it checks the quiet moment once more (a job may have started meanwhile); if not quiet and the bound has
  not passed, it lets the lock go and waits again.
- A `gc` that has started is not interrupted. A job's fetch that arrives during it waits as today, at most the request limit
  (`GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS`), then goes to GitHub.
- Log at info, once per `gc`: the mirror, why it was due (threshold with the figures, or the longest interval), and how long
  it waited for a quiet moment or that the bound was reached.

### Tests for A (real git, as the existing `maintenance.rs` test does; small figures through a policy value passed to the pass)

Make the thresholds, longest interval, quiet window, bound and the "is it quiet" source parameters of the pass (a policy
struct with production defaults), so tests use small numbers and a fake quiet source. Each of these is a test:

- A pass with little changed (under both thresholds, marker recent) runs no `gc`: packs and loose objects unchanged, marker
  unchanged.
- A pass over the threshold (loose objects or packs) runs `gc`, and the marker is renewed.
- A pass past the longest interval (marker older than it) runs `gc`; one with the marker missing writes it and runs none.
- A restart keeps the interval: a new `Store` over the same root with a marker older than the interval runs `gc`; with a
  recent marker it does not.
- A pass while a job starts (the quiet source says busy) waits, holds no lock while waiting (a reader can take the mirror's
  shared lock and a fetch is not delayed), and runs `gc` once the bound is reached; when the source turns quiet before the
  bound, it runs then.
- A busy mirror lock is never queued for: with a reader holding the lock past the bound, the pass does not block new readers
  and leaves that `gc` for the next pass.
- Eviction still runs in a pass that skips `gc`.
- The activity record: a `PrepareEnvironment` or `StartRunner` in progress counts as busy and its end starts the window; a
  "Complete job name" line and a job's fetch start the window.
- The existing test (a held mirror is skipped and the next least recently used is evicted) still passes.

## Part B (#418): the peak of a work folder in memory

### The figure, and why

The kernel keeps no peak of a tmpfs's use, and #418 rules out polling. The one high-water mark it keeps for free is the
cgroup's `memory.peak`, and tmpfs pages are charged to the cgroup of the process that writes them. The holder container writes
almost nothing, so its cgroup is no use, and the runner's container has exited before Cleanup, which removes its cgroup with it.
So the runner records its own cgroup's `memory.peak` as it exits, and the agent reads it once at Cleanup:

- Only for a runner whose work folder is in memory (an `Admission` was made), the script the Docker runtime builds
  (`github_runner_script` in `docker.rs`, in its setup part, never `gridops-core`'s `instrumented_runner_script`) sets an
  `EXIT` trap that reads `/sys/fs/cgroup<path>/memory.peak` (with `<path>` from `/proc/self/cgroup`'s `0::` line, so it works
  with a private or a host cgroup namespace) and writes it to `<runner root>/.gridops-memory-peak` (`$GRIDOPS_RUNNER_ROOT`,
  which is the same absolute path on the host). Every error is ignored (`|| true`), so the trap can never change the runner's
  exit status. A runner killed with `SIGKILL` writes nothing.
- At Cleanup, in `log_use` (before the runner root is removed), the agent reads that file from the host: at most 64 bytes,
  never following a link, digits only. Nothing waits and nothing can fail Cleanup: a missing, unreadable or malformed file is
  "could not be read".

**What it over-counts, and what it misses.** `memory.peak` is the most memory the runner's container ever had charged at
once: the work folder's pages that the runner and its job steps wrote, **plus** the processes of the runner and its steps, the
page cache of files read or written on disk, and the in-memory `/tmp` (#394). So it is an upper bound on the folder's peak,
never the folder's own use, and it may be well above it. It misses the folder pages written by containers the job starts
through the Docker socket: those are charged to their own containers. The warning therefore may fire when the folder was not
near its cap; it is not silent when the runner's own processes filled the folder, which #418's case is.

### The log line

Once per job at Cleanup, as now, with both figures; the log never calls `memory.peak` the folder's use:

- info: `The job in <runner> ended with <E> MiB in its work folder in memory, of a cap of <C> MiB; its runner's memory peaked
  at <P> MiB (its processes, page cache, /tmp and the folder together)`.
- warn when the end figure is over 80% of the cap (as now), or the peak is over 80% of the cap: the same figures, and that a
  peak over 80% means the folder **may** have come near its cap, since that figure counts more than the folder; raise the cap
  or take the pool out of `GRIDOPS_AGENT_WORK_IN_MEMORY`.
- When the peak cannot be read: say so plainly in the same line (`its runner's memory peak could not be read`), and warn on the
  end figure alone, as before. When the end figure cannot be read either, keep today's line.

The exact wording is the implementer's, within these rules.

### With the setting off

Nothing changes: no trap in the script, no file, no new line. The tests that pin the Docker arguments and the script with the
feature off must pass unchanged.

### Tests for B

- Stand-in `docker` tests (run in CI, as in `crates/gridops-host-agent/tests/work_in_memory.rs`): with a peak file over 80% of
  the cap and a low end figure, Cleanup warns, naming both figures and never calling the peak the folder's use; with a missing
  or malformed file it logs "could not be read" and warns on the end figure only; Cleanup succeeds in each case.
- The script for an in-memory runner has the trap, and the script with the feature off is byte for byte as before.
- **Real Docker** (`#[ignore]`d, like the file's other real-Docker tests): a runner-like container with a capped tmpfs volume
  fills its folder to over 80% of the cap, empties it and exits; Cleanup's line is a warning. It is written and must compile;
  it is not run on the pipeline host.

## Docs and changelog

- `docs/fleet-agent.md`, "Disk use and upkeep" (Git cache): the hourly pass, when `gc` runs (thresholds, the day), the marker,
  the quiet moment and the bound, and that the wait holds no lock and delays no fetch.
- `docs/fleet-agent.md`, "Work folder in memory" / "What the agent logs": what the line now means (both figures; what the peak
  counts and misses; when it warns; when it cannot be read).
- `CHANGELOG.md` `Unreleased`: one entry for each, with the issue number.

## Acceptance criteria

- [ ] #413: a pass with little changed runs no `gc`; one over the threshold does; one past the longest interval does; one while
      a job starts waits and runs once the bound is reached; eviction still runs in a pass that skips `gc` (tests above).
- [ ] #413: the wait holds no mirror lock and never queues for one; a restart does not reset the longest interval.
- [ ] #413 (after installing, not in this run): agent writes over a day before and after, and fetch times from the mirror no
      worse. This is why the pull request says `Refs #413`.
- [ ] #418: the line gives the peak with the cap and warns over 80% of the cap; a real-Docker test (ignored) shows a job that
      fills its folder over 80% and empties it gets the warning; with the feature off nothing changes.
- [ ] Docs and changelog updated as above. `cargo clippy` and `cargo fmt` clean for the crate.

## Build and test limits on the pipeline host

`CARGO_BUILD_JOBS=2` and `RUST_TEST_THREADS=2` are set; keep them. Never set `CARGO_TARGET_DIR`. No stress or load loops. While
working, run only `cargo test -p gridops-host-agent` (or narrower) for the code touched, and the full configured suite only
where the pipeline requires it. Before each build or test, read `head -4 ~/.machine-state`: start only when it is GREEN with
`pressure=0`, `avail_mb` at least 25000 and `load1` under 30; otherwise wait and check again every minute; on RED stop.

## Handoff locations

T-red writes: `docs/handoffs/413/handoff-T-red.md`
F writes:     `docs/handoffs/413/handoff-F.md`

## Operating rules

- Read the code named here before writing; follow the crate's conventions (doc comments in plain sentences, `anyhow`, the
  `tracing` style of the neighbouring lines).
- Implement against the failing tests authored first; F writes no tests.
- Stage files by explicit path, never `git add .`.
