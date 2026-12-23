# Handoff-F: Phase 6 - Git cache gc only when due and quiet (#413), a work folder's memory peak (#418)

**Date:** 2026-12-23
**Branch:** issue-413-gc-and-peak-use
**Issue:** #413 (and #418)

## What was done

All 16 of T's RED tests pass, and so does the rest of the crate's suite. The `#[ignore]`d real-Docker tests were not run.

Part A (#413), under `crates/gridops-host-agent/src/`:

- `activity.rs`: `Starts`, the in-memory record of runner and job starts; the process's own is `starts()`. "Runner picked up job" writes to it.
- `dispatch.rs`: a guard around each `PrepareEnvironment` and `StartRunner`, until its outcome.
- `git_cache/proxy.rs`: a job's fetch is recorded just before the mirror is asked.
- `git_cache/maintenance.rs`: `upkeep` replaces `pass`. It tidies, evicts, then runs `git gc` on the due mirrors.
- `git_cache/store.rs`: the "refreshed since the last maintenance" set is gone; nothing else read it.
- `git_cache/mod.rs`: module comment only.

Part B (#418), in the same folder:

- `docker/work_in_memory.rs`: the script part that records `memory.peak`, the safe read of it, and the log line.
- `docker.rs`: a runner with its folder in memory gets that script part; Cleanup passes the runner root to `log_use`.
- `package_cache/cargo.rs`: `open_regular` is now `pub(crate)`.

Both: `docs/fleet-agent.md` and `CHANGELOG.md`, a separate section or entry each.

## Design decisions

- **Dropped want refs are remembered in the mirror**, as an empty file `gridops-dropped`, not in memory. T left this open. With memory only, a restart could keep those objects well past the day the brief promises. The file is written before the refs are dropped and removed after a successful `gc`.
- **The bound starts at the pass's first wait**, as the brief says. A pass that collects one mirror at once and then has to wait still has its full 30 minutes.
- **With the lock in hand, a mirror is asked again whether it is due.** It may have been evicted or rebuilt during the wait. This costs one more `git count-objects`, and the logged reason is current.
- **The wait does not poll.** It sleeps on a `tokio::sync::watch` channel or for what is left of the 5 minutes. Only a mirror in use is tried again, every 5 seconds.
- **The runner's script removes what is at the peak file's path before writing.** A job could leave a named pipe there, which would hang the exit, or a link.
- **A readable peak with an unreadable end figure** is added to today's "Could not read" line, at info. The cap is unknown then, so there is no warning.

## Reuse / extend-vs-new

- Extended: the hourly pass, `activity.rs`, `Folder::log_use` and the runner script builder.
- Reused: `tree::touch` for both markers, and `open_regular`, which never waits on a pipe and refuses a swapped file.
- New: `Starts` (the brief asks for it) and `Policy` (the tests need it).
- `github_runner_script(mode, shared)` keeps its signature.

## Architecture notes for A

- `git_cache` now depends on `activity`, as the brief plans. `docker::work_in_memory` now uses `package_cache::cargo::open_regular`.
- Two new empty files in a mirror: `gridops-gc` and `gridops-dropped`. The history check's fingerprint reads neither.
- No new setting, dependency, thread, protocol or schema change.

## Deviations from spec / wireframe

- `package_cache/cargo.rs` is not in the brief's file list for B. Only a function's visibility changed; the alternative was a second copy of it. A and B still share no source file.
- When want refs are dropped, that is logged at info on its own, since the `gc` line no longer follows from it.

## Tier 1 self-check (incl. tests now GREEN)

`cargo test -p gridops-host-agent --locked --no-fail-fast`, exit 0:

```
unittests src/lib.rs   80 passed; 0 failed; 1 ignored
container_job           6 passed    dispatch              14 passed
docker_gitlab          11 passed    docker_pull            4 passed
docker_runtime          5 passed    git_cache             80 passed
go_prefetch             5 passed; 1 ignored
in_memory_tmp           2 passed; 1 ignored
io_probe                3 passed    package_cache         22 passed
playwright_cache       15 passed    playwright_prefetch   15 passed
runner_cache           22 passed    version                1 passed
work_in_memory         14 passed; 0 failed; 7 ignored
```

After that run I changed two log messages, a comment and an import's place in `maintenance.rs`. Then these passed again: `cargo fmt --all -- --check`, clippy with CI's flags for the crate, and the unit tests (`80 passed; 0 failed; 1 ignored`).

Builds followed the operator's limits as relayed to this phase (GREEN, `pressure=0`, 25,000 MB available, load under 30, two jobs), not the looser ones in T's handoff.

The script part was also run on its own with bash 5.3. It kept exit status 7 with a writable folder, with a named pipe at the path, and with the folder missing.

## Evidence appendix

`docs/handoffs/413/evidence.md`

## Tests that look wrong (for T)

- **`the_use_of_the_folder_is_logged_once_with_its_cap_and_warned_of_over_80_percent`** (real Docker, ignored) may now fail. It expects INFO for 20 MiB in a 64 MiB folder. The line now also warns when the runner's memory peak is over 51 MiB, and that peak counts the container's page cache and processes. I did not run it, so this is a risk, not a seen failure.
- The `scaffold` modules in the three unit test files can go, as T planned.

## Known issues

- **A stop during registration ends the script sooner.** With an `EXIT` trap, bash also acts on `SIGTERM` before the script sets its own `TERM` trap. As I understand bash, a runner stopped in those seconds exits at once instead of waiting for Docker's kill. Only in-memory runners are affected. I did not test it.
- **The peak needs cgroup v2 and Linux 5.19.** Elsewhere the line says that it could not be read.
- **Still to do after installing (#413):** disk writes over a day, and fetch times from the mirror. The pull request should say `Refs #413` and `Closes #418`.

## Files changed

- `crates/gridops-host-agent/src/activity.rs`
- `crates/gridops-host-agent/src/dispatch.rs`
- `crates/gridops-host-agent/src/docker.rs`
- `crates/gridops-host-agent/src/docker/work_in_memory.rs`
- `crates/gridops-host-agent/src/git_cache/maintenance.rs`
- `crates/gridops-host-agent/src/git_cache/mod.rs`
- `crates/gridops-host-agent/src/git_cache/proxy.rs`
- `crates/gridops-host-agent/src/git_cache/store.rs`
- `crates/gridops-host-agent/src/package_cache/cargo.rs`
- `docs/fleet-agent.md`
- `CHANGELOG.md`
