# Decisions: #413 and #418

## T (Phase 4, RED) - 2026-12-23T09:40:00-07:00
- **Decided:**
  - The pass is `upkeep(&Store, max_bytes, &Policy, &Starts)`; the record of starts is `activity::Starts`, one per process.
  - A warm-up's fetch and routine checks do not count as starts: they repeat every few minutes, so no moment would be quiet.
  - A failed `gc` does not renew the marker.
  - The peak warns strictly over 80% of the cap, like the end figure.
  - One existing test no longer compares the runner's script between memory and disk, since the brief makes them differ.
- **Assumed:**
  - The bound counts from the start of the pass's wait, once for all its due mirrors.
- **Hedged:**
  - The real-Docker test compiles and was not run, as the brief asks.
  - Whether "want refs dropped" survives a restart is left open; the brief does not say.
  - For about 10 minutes two of T's test runs overlapped, so up to four build jobs ran instead of two. The runner script now
    refuses a second run; the results of that round were discarded and repeated.
  - Build limits: runs up to 08:57 MST kept to GREEN and load under 30. The coordinating session then sent looser limits
    (GREEN or YELLOW, load under 40), and the runs after that used those, the final one included.
- **Evidence:**
  - 16 new tests fail on behavior; a scratch prototype passes them; 14 single faults were each caught (`handoff-T-red.md`).

## F (Phase 6) - 2026-12-23T10:00:00-07:00
- **Decided:**
  - "Want refs dropped since the last `gc`" is an empty file in the mirror, `gridops-dropped`, so it survives a restart too.
  - The bound counts from the pass's first wait, and is set only when the pass has to wait.
  - A mirror is asked again whether it is due once its lock is held, so an evicted or rebuilt one is not collected.
  - The runner's script removes what is at the peak file's path before it writes, since the folder is the job's too.
- **Assumed:**
  - A fetch the proxy hands to GitHub before it asks the mirror does not count as a job's fetch through the cache.
- **Hedged:**
  - The real-Docker tests were not run. One existing one may need a new figure (`handoff-F.md`, "Tests that look wrong").
- **Evidence:**
  - `cargo test -p gridops-host-agent`: every test passes, T's 16 included. Clippy and fmt are clean.

## T (Phase 7, GREEN) - 2026-12-23T10:48:00-07:00
- **Decided:**
  - PASS: F's code needs no change.
  - The Phase 4 scaffolds and their macros are gone; no assertion changed.
  - The ignored real-Docker INFO case writes 8 MiB instead of 20, so the runner's peak stays under 80% of its cap.
  - The workspace run, stopped when the machine went YELLOW, was not restarted: the only other crate that depends on the
    host agent had passed, and the unfinished crates do not depend on it.
- **Assumed:**
  - CI runs the whole workspace on the pull request.
- **Hedged:**
  - The real-Docker tests were not run.
  - The second look for quiet with the lock in hand is pinned by no test; only a cross-thread race reaches it.
  - The peak file's link target is opened, never read (`handoff-T-green.md`, advisory 1).
- **Evidence:**
  - Host agent: 299 passed, 0 failed, 10 ignored; clippy and fmt clean; no temporary entries left.
  - Seven faults in F's code were each caught by the test meant for it.

## R (combined review) - 2026-12-23T10:52:00-07:00
- **Decided:**
  - REWORK, production: `memory_peak` must reject what is not a regular file before it opens it, as the brief's "never following
    a link" asks.
  - No parallel path: F extended the objects the brief names. The other three findings are follow-ups (`handoff-R.md`).
- **Assumed:**
  - T-green's results stand; this review ran no build or test.
- **Hedged:**
  - The exposure of finding 1 is small: only a runner that shares the Docker socket gets the script that writes the file.
- **Evidence:**
  - `open_regular` opens before it compares inodes (`crates/gridops-host-agent/src/package_cache/cargo.rs`).

## Finished outside the pipeline - 2026-12-23 12:41 MST

The operator stopped the pipeline run after the review (R, verdict REWORK) and finished #413 and #418 by the lighter route
for small DevOps fixes: fix, all checks on the final commit, one independent review, pull request.

- **Stages that ran:** plan and its review, T-red, F, T-green, R.
- **Stages that did not run:** F's rework round was not finished (its fix for finding 1 was written, its checks never ran), and
  no T-green or R followed it.
- **R's finding 1 (block), fixed:** `memory_peak` returns `None` for what is not a regular file before it opens anything, and
  `open_regular` no longer follows a link swapped in after that check. The Cargo and Composer caches share it.
- **R's finding 2 (warn), fixed:** every "Complete job name" line starts the quiet window, also when the name is the last job's.
  The name is still logged once.
- **R's finding 3 (warn), fixed:** `open_regular` is in `tree.rs`.
- **R's finding 4 (warn), fixed:** the test compares the script with the one of a folder in memory, less the recording.

### Independent review of 2dda023

No blocker. What it found beyond R's four:

- **One try at the bound, fixed:** a mirror in use at the very moment the 30 minutes end was left for an hour. The pass now
  tries for `lock_timeout` (30 s) more, and logs a miss at info.
- **The real-Docker test had not been run:** it is run on the final commit; the result is in the pull request.
- **A pipe put at the peak file's path between `rm` and the write held the container's exit up, fixed:** 5 seconds at most.
- **Two tests could fail on a stalled machine, fixed:** longer windows.
- **Docs, fixed:** only GitHub runners' pickups are seen.
- **The warning at 80% of the memory peak may be frequent, not changed:** the brief asks for it, and the docs say what it counts.
- **A `gc` that always fails is tried every hour, and its `repack` child outlives a timeout, not changed:** as before #413.

### Second look, at 62e2e3c

All of the above confirmed as solved. Three small fixes followed: the docs named the wrong log level for a mirror left for the
next pass, `open_regular`'s comment promised for every system what holds on Linux, and the new test's bound was tight (now 3 s).
