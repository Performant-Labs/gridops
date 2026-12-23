# Decision journal: #406

## T (Phase 4, RED) — 2026-12-23T00:39:07-07:00
- **Decided:** Ten integration tests with real git on a real tmpfs, and one for the documented setting. Four `Config` methods are the whole contract; the setting is `GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB`, default 0. A pack found incomplete in memory is not retried on disk unless room ran out. CI sets `GRIDOPS_TEST_REQUIRE_TMPFS`, so a missing tmpfs fails there.
- **Assumed:** No plan or `handoff-A.md` exists at this rigor; the brief is the only source. The setting's name and its MB unit are acceptable to the operator. A CI container's `/dev/shm` is a tmpfs of at least 64 MB.
- **Hedged:** The memory held is sampled every millisecond, so a very short overshoot could be missed; it can never fail a correct design. Parsing, the real `MemAvailable` reading, the default directory, the systemd unit and the docs' text are left to Phase 6. The host measurement needs an installation.
- **Evidence:** `cargo test -p gridops-host-agent --test git_cache`: 67 passed, 11 failed, each on its own assertion. The 11 passed on a throwaway scratch prototype, and five faults put into it each failed their test.
