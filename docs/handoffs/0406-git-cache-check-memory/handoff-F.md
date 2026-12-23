# Handoff-F: git-cache: check a mirror's history in memory, up to an amount set per host (#406)

**Date:** 2026-12-23
**Branch:** issue-406-git-cache-check-memory
**Issue:** #406

The task called this "Phase 6's work"; the role document makes it F's implementation phase, so that is what was done.

## What was done

- `crates/gridops-host-agent/src/git_cache/memory.rs` (new): the shared amount, a check's directory in memory, the byte
  limit on its pack, the tmpfs check, the available-memory reading, and the removal of leftovers.
- `crates/gridops-host-agent/src/git_cache/store.rs`: `check` tries memory first when an amount is set, then disk;
  `check_pack` takes an optional room.
- `crates/gridops-host-agent/src/git_cache/mod.rs`: T's four `Config` methods, `memory_setting`, and the wiring in `start`.
- `crates/gridops-host-agent/src/main.rs`: reads `GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB`.
- `crates/gridops-host-agent/src/git_cache/maintenance.rs`: `size` is now `pub(super)`.
- `crates/gridops-host-agent/src/probe.rs`: its `/proc/meminfo` line reader is now a function, `meminfo_kib`, used by both.
- `Cargo.toml`, `crates/gridops-host-agent/Cargo.toml`, `Cargo.lock`: `rustix` as a direct dependency, on Linux only.
- `docs/fleet-agent.md`, `CHANGELOG.md`.

## Design decisions

**Approach (first acceptance item).** The check cannot avoid the copy: the pack is the copy, and sharing the mirror's
objects saves no writes and hides the failure of #315 (issue comment 1). So the copy goes in memory.

The brief's four points:

1. **Where.** `/dev/shm`. Each copy gets a new directory with a random name, created with mode 0700; creation fails if
   the name exists. `statfs` must say tmpfs before every use. The agent mounts nothing from `/dev/shm` into a container
   and never passes `--ipc`, so a container sees only its own `/dev/shm`. `RuntimeDirectory=` was the alternative: it
   needs every installed unit changed, and a full `/run` harms the whole host. The shipped unit is unchanged.
2. **The cap.** A check reserves what its copy may take from one shared total, or goes to disk at once. The reservation is
   the size of the mirror's `objects`, an eighth more, and a fixed 96 KB (with 4 KB pages). The pack passes through the
   agent, so the limit is applied before each byte is written: the pack header gives the object count, and the index and
   reverse index entries (32 bytes an object, 40 when the room is over 2 GiB) are subtracted first. Nothing polls.
   `git init` gets `--template=` in memory, so no sample hooks take uncounted space. The disk path's commands are unchanged.
3. **Really free.** Available memory must cover every copy's reservation plus 1 GiB (`MARGIN`). An unreadable value means
   disk. The tmpfs's own free space must cover the copy too.
4. **A memory limit on the unit.** The shipped unit has none. Copies are charged to the agent's cgroup, so the reading is
   the lower of `MemAvailable` and what `memory.max` and `memory.high` leave, on the agent's cgroup and every one above it.
   File cache the kernel can take back is not counted as used. Where cgroup v1 limits memory, the check uses the disk.

**Which result counts.** In memory, a pass counts, and so does a failure in which git names a missing object. Every other
failure (no room, `index-pack` failing, `fsck` killed, a timeout) runs again on disk, and that result counts. This is no
weaker than before: nothing passes without a full check.

**Freeing.** Dropping the copy removes it, which covers a cancelled check and the timeout. In the normal path it is
removed, and waited for, before the disk check starts. If removal fails, its reservation is kept, so the total stays true.

**Leftovers.** Directory names carry a hash of the cache's root, and an agent removes only those with its own. Another
agent run by the same user keeps its live copies, and so does a real agent on a machine where these tests run. The sweep
runs at every start, also with the amount off, which closes the gap T noted.

## Reuse / extend-vs-new

`check` and `check_pack` were extended; there is no second check. `maintenance::size`, `store::lock`, `tree::hex` and the
`/proc/meminfo` reader are reused. The new module holds only what had no home: the memory budget and its cleanup.

## Architecture notes for A

- New private module `git_cache::memory`. `store` depends on it, and it uses `store::lock` and `maintenance::size`.
- New public items: `Config::with_check_memory`, `with_check_memory_dir`, `with_available_memory`,
  `with_check_memory_estimate`, and `git_cache::memory_setting`.
- `rustix` 1.1.5 was in the lock file already; the lock gains one line. The workspace forbids `unsafe`, and it offers a safe `statfs`.
- About 8 production files, over the scope guide of 6. Not split: apart from the wiring it is one module and one function.

## Deviations from spec / wireframe

None.

## Tier 1 self-check (incl. tests now GREEN)

```
cargo fmt --all --check                      clean
cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
                                             clean
GRIDOPS_TEST_REQUIRE_TMPFS=1 cargo test -p gridops-host-agent --lib --test git_cache
  lib:       58 passed; 0 failed; 1 ignored
  git_cache: 78 passed; 0 failed
```

After that run the type `Copy` was renamed `MemoryCopy` and a comment rewrapped. Clippy and the 11 #406 tests were run again
after the rename and passed; the comment came last. The workspace suite was not run, as the brief asks.

The first full run had 5 failures: the estimate left out index entries for loose objects, so tiny mirrors ran out of room
and went to disk. The fixed allowance (`LOOSE_ENTRIES`) fixes that.

Two scratch probes, since deleted, covered what the tests inject:

- A mirror of this repository (12,411 objects): the copy held 68,087,808 bytes, the computed limit was 68,102,919 and the
  reservation 76,677,898.
- The cgroup reader, compiled on its own: right for the real cgroup, a made-up slice and service with limits, and cgroup v1.

## Evidence appendix

`docs/handoffs/0406-git-cache-check-memory/evidence.md`

## Tests that look wrong (for T)

None. Still untested, for T's unit tests: `memory_setting`, `meminfo_kib`, `cgroup_room` (it takes the file's text and a
root directory) and `pass`. The trait `CheckMemory` in the test file can go now.

## Known issues

- Disk writes per check on a CI host are not measured: that needs an installation. The PR should say `Refs #406`.
- The memory limit covers files, not the memory `git` itself uses, which is the same as in a check on disk.
- The kernel can swap a tmpfs out under pressure, which would write part of a copy to disk. The 1 GiB margin makes that unlikely.
- A mirror with several thousand loose objects and little else can still outgrow its reservation. It then runs on disk,
  until the hourly upkeep packs it.

## Files changed

- `CHANGELOG.md`
- `Cargo.lock`
- `Cargo.toml`
- `crates/gridops-host-agent/Cargo.toml`
- `crates/gridops-host-agent/src/git_cache/maintenance.rs`
- `crates/gridops-host-agent/src/git_cache/memory.rs`
- `crates/gridops-host-agent/src/git_cache/mod.rs`
- `crates/gridops-host-agent/src/git_cache/store.rs`
- `crates/gridops-host-agent/src/main.rs`
- `crates/gridops-host-agent/src/probe.rs`
- `docs/fleet-agent.md`
